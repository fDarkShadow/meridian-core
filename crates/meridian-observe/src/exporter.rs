// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::Arc;
use std::time::Duration;

use futures::future::join_all;
use meridian_bus::Bus;
use meridian_engine::{Engine, EngineError, Event, Payload};
use meridian_secrets::mask_secrets;
use meridian_types::{NodeRunKey, TenantId};
use tokio::sync::watch;
use tracing::warn;
use uuid::Uuid;

use crate::{Record, Sink};

const TENANTS: i64 = 100;
const BATCH: i64 = 500;
const EVENTS: usize = 200;
const FLUSH: Duration = Duration::from_secs(1);
const ACK_WAIT: Duration = Duration::from_secs(60);

/// Sends the audit log and the events to every sink. Each sink has its own position, so a slow
/// or a new one changes nothing for the others.
#[derive(Clone)]
pub struct Exporter {
    engine: Engine,
    sinks: Vec<Arc<dyn Sink>>,
}

type Error = Box<dyn std::error::Error + Send + Sync>;

impl Exporter {
    pub fn new(engine: Engine, sinks: Vec<Arc<dyn Sink>>) -> Self {
        Self { engine, sinks }
    }

    /// Reads the audit log from Postgres, where the position of each sink is too: nothing is
    /// skipped. Returns how many entries were exported.
    pub async fn export_audit(&self, sink: &dyn Sink) -> Result<usize, Error> {
        let mut tx = self.engine.db().system().await?;
        let behind: Vec<Uuid> = sqlx::query_scalar(
            "SELECT h.tenant_id FROM audit_heads h
             LEFT JOIN export_cursors c ON c.tenant_id = h.tenant_id AND c.sink = $1
             WHERE h.seq > coalesce(c.seq, 0) ORDER BY c.updated_at NULLS FIRST LIMIT $2",
        )
        .bind(sink.name())
        .bind(TENANTS)
        .fetch_all(&mut *tx)
        .await?;
        drop(tx);
        let mut exported = 0;
        for tenant in behind {
            exported += self.export_tenant(TenantId(tenant), sink).await?;
        }
        Ok(exported)
    }

    async fn export_tenant(&self, tenant: TenantId, sink: &dyn Sink) -> Result<usize, Error> {
        let mut tx = self.engine.db().tenant(tenant).await?;
        sqlx::query(
            "INSERT INTO export_cursors (tenant_id, sink) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(tenant.0)
        .bind(sink.name())
        .execute(&mut *tx)
        .await?;
        let seq: Option<i64> = sqlx::query_scalar(
            "SELECT seq FROM export_cursors WHERE sink = $1 FOR UPDATE SKIP LOCKED",
        )
        .bind(sink.name())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(seq) = seq else { return Ok(0) };
        let rows = self.engine.audit_log(tenant, seq, BATCH).await?;
        let Some(last) = rows.last() else { return Ok(0) };
        let records: Vec<Record> = rows.iter().map(|row| Record::audit(tenant, row)).collect();
        sink.export(&records).await?;
        sqlx::query("UPDATE export_cursors SET seq = $2 WHERE sink = $1")
            .bind(sink.name())
            .bind(last.seq)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(rows.len())
    }

    /// Best effort (`INV-001`): the bus keeps an event for an hour.
    async fn export_events(
        &self,
        bus: &Bus,
        sink: &dyn Sink,
        stop: &mut watch::Receiver<bool>,
    ) -> Result<(), Error> {
        let reader = format!("export-{}", sink.name());
        let mut events = bus.event_log(&reader, ACK_WAIT).await?;
        while !*stop.borrow() {
            let mut batch = Vec::new();
            let full = async {
                while batch.len() < EVENTS {
                    match events.next().await {
                        Some(Ok(delivery)) => batch.push(delivery),
                        Some(Err(e)) => return Err(Error::from(e)),
                        None => return Err("the subscription ended".into()),
                    }
                }
                Ok(())
            };
            let received = tokio::select! {
                received = tokio::time::timeout(FLUSH, full) => received.unwrap_or(Ok(())),
                _ = stop.changed() => Ok(()),
            };
            if !batch.is_empty() {
                let mut records = Vec::with_capacity(batch.len());
                for delivery in &batch {
                    records.push(self.describe(&delivery.item, delivery.published()).await);
                }
                sink.export(&records).await?;
                for delivery in &batch {
                    delivery.ack().await?;
                }
            }
            received?;
        }
        Ok(())
    }

    async fn describe(&self, event: &Event, published: time::OffsetDateTime) -> Record {
        let mut record = Record::event(event, published);
        match self.captured(event).await {
            Ok(Some(payloads)) => {
                for (name, payload) in payloads {
                    if let Payload::Redacted(value) = payload {
                        let text = mask_secrets(&value.to_string()).into_owned();
                        record.attributes.insert(name.into(), text.into());
                    }
                }
            }
            Ok(None) | Err(EngineError::NotFound(_)) => {}
            Err(e) => warn!(execution = %event.execution_id, error = %e, "nothing captured"),
        }
        record
    }

    async fn captured(
        &self,
        event: &Event,
    ) -> Result<Option<[(&'static str, Payload); 2]>, EngineError> {
        let ended = matches!(event.event.as_str(), "node.done" | "node.failed");
        let (true, Some(node_id), Some(iteration_index), Some(attempt)) =
            (ended, &event.node_id, event.iteration_index, event.attempt)
        else {
            return Ok(None);
        };
        let key = NodeRunKey {
            execution_id: event.execution_id,
            node_id: node_id.clone(),
            iteration_index,
            attempt,
        };
        let captured = self.engine.captured_payloads(event.tenant_id, &key).await?;
        Ok(captured.map(|(input, output)| {
            [("meridian.node.input", input), ("meridian.node.output", output)]
        }))
    }

    /// Runs until `stop` is true.
    pub async fn run(&self, bus: &Bus, interval: Duration, stop: watch::Receiver<bool>) {
        let loops = self.sinks.iter().map(|sink| {
            let (audit, events) = (stop.clone(), stop.clone());
            async move {
                tokio::join!(
                    self.audit_loop(sink.as_ref(), interval, audit),
                    self.event_loop(bus, sink.as_ref(), interval, events),
                )
            }
        });
        join_all(loops).await;
    }

    async fn audit_loop(
        &self,
        sink: &dyn Sink,
        interval: Duration,
        mut stop: watch::Receiver<bool>,
    ) {
        while !*stop.borrow() {
            match self.export_audit(sink).await {
                Ok(0) => {}
                Ok(_) => continue,
                Err(e) => warn!(sink = sink.name(), error = %e, "could not export the audit log"),
            }
            pause(interval, &mut stop).await;
        }
    }

    async fn event_loop(
        &self,
        bus: &Bus,
        sink: &dyn Sink,
        interval: Duration,
        mut stop: watch::Receiver<bool>,
    ) {
        while !*stop.borrow() {
            if let Err(e) = self.export_events(bus, sink, &mut stop).await {
                warn!(sink = sink.name(), error = %e, "could not export events");
                pause(interval, &mut stop).await;
            }
        }
    }
}

async fn pause(interval: Duration, stop: &mut watch::Receiver<bool>) {
    tokio::select! {
        () = tokio::time::sleep(interval) => {}
        _ = stop.changed() => {}
    }
}
