// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::time::Duration;

use meridian_engine::{EngineError, PayloadRef, ScheduleWindow, StartRequest};
use meridian_types::{Actor, ExecutionId, TenantId, WorkflowId};
use serde::Serialize;
use serde_json::{json, Value};
use sqlx::{FromRow, PgConnection};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;
use tokio::sync::watch;
use tracing::warn;
use uuid::Uuid;

use crate::definitions::{Config, Triggers};
use crate::{cron, Result};

const BATCH: i64 = 100;
const MAX_LISTED: i64 = 200;

pub(crate) struct NewEvent<'a> {
    pub trigger_id: Uuid,
    pub dedup_key: String,
    /// In seconds. Without it, the key is good for as long as the event is kept.
    pub window: Option<u32>,
    pub input: &'a Value,
}

#[derive(Clone, Debug, Serialize, FromRow)]
pub struct EventRow {
    pub id: Uuid,
    pub status: String,
    pub execution_id: Option<Uuid>,
    pub error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub received_at: OffsetDateTime,
}

impl Triggers {
    /// `LIFE-027`: `None` when the event is already there. The lock on the key makes two
    /// deliveries that arrive together wait for each other.
    pub(crate) async fn store_event(
        &self,
        connection: &mut PgConnection,
        tenant: TenantId,
        new: NewEvent<'_>,
    ) -> Result<Option<Uuid>> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("{}/{}", new.trigger_id, new.dedup_key))
            .execute(&mut *connection)
            .await?;
        let known: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM trigger_events
               WHERE trigger_id = $1 AND dedup_key = $2
                 AND ($3::float8 IS NULL OR received_at > now() - make_interval(secs => $3)))",
        )
        .bind(new.trigger_id)
        .bind(&new.dedup_key)
        .bind(new.window.map(f64::from))
        .fetch_one(&mut *connection)
        .await?;
        if known {
            return Ok(None);
        }
        let id = Uuid::now_v7();
        let payload = self.engine.payloads().put_event(tenant, id, new.input).await?;
        sqlx::query(
            "INSERT INTO trigger_events (tenant_id, id, trigger_id, dedup_key, payload_ref)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(tenant.0)
        .bind(id)
        .bind(new.trigger_id)
        .bind(&new.dedup_key)
        .bind(payload.as_str())
        .execute(&mut *connection)
        .await?;
        Ok(Some(id))
    }

    /// `LIFE-029`: claims a window by moving the schedule to the next one, in the transaction
    /// that stores the event. Windows missed during an outage are not caught up one by one.
    /// Returns false when the window was already claimed.
    pub async fn fire(&self, due: ScheduleWindow) -> Result<bool> {
        let tenant = due.tenant_id;
        let mut tx = self.engine.db().tenant(tenant).await?;
        sqlx::query("SELECT FROM triggers WHERE id = $1 FOR UPDATE")
            .bind(due.schedule_id)
            .execute(&mut *tx)
            .await?;
        let trigger = self.enabled(&mut tx, due.schedule_id).await?;
        let Some(trigger) = trigger.filter(|t| t.next_fire_at == Some(due.window)) else {
            return Ok(false);
        };
        let Config::Schedule(schedule) = trigger.config else { return Ok(false) };
        let now: OffsetDateTime = sqlx::query_scalar("SELECT now()").fetch_one(&mut *tx).await?;
        if due.window > now {
            return Ok(false);
        }
        let next = cron::next(&schedule.cron, &schedule.timezone, now)?;
        let window = due.window.format(&Rfc3339).unwrap_or_default();
        let input = json!({ "scheduled_at": window, "data": schedule.data });
        let dedup_key = format!("window:{}", due.window.unix_timestamp());
        let new = NewEvent { trigger_id: trigger.id, dedup_key, window: None, input: &input };
        let stored = self.store_event(&mut tx, tenant, new).await?;
        sqlx::query("UPDATE triggers SET next_fire_at = $2 WHERE id = $1")
            .bind(trigger.id)
            .bind(next)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(stored.is_some())
    }

    /// Starts the executions of the events that wait for one. Returns how many it looked at.
    pub async fn start_pending(&self) -> Result<usize> {
        let mut tx = self.engine.db().system().await?;
        let pending: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT tenant_id, id FROM trigger_events
             WHERE status = 'pending' AND retry_at <= now()
               AND tenant_id NOT IN (SELECT id FROM tenants WHERE frozen_at IS NOT NULL)
             ORDER BY retry_at LIMIT $1",
        )
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        drop(tx);
        for (tenant, event) in &pending {
            let tenant = TenantId(*tenant);
            if let Err(e) = self.start_event(tenant, *event).await {
                warn!(%event, error = %e, "a trigger could not start its workflow");
                self.postpone(tenant, *event, &e.to_string()).await?;
            }
        }
        Ok(pending.len())
    }

    /// The execution and the end of the event commit together, so there is one execution however
    /// many processes try.
    async fn start_event(&self, tenant: TenantId, event: Uuid) -> Result<Option<ExecutionId>> {
        let mut tx = self.engine.db().tenant(tenant).await?;
        let row: Option<(Uuid, String, String)> = sqlx::query_as(
            "SELECT t.workflow_id, t.kind::text, e.payload_ref::text
             FROM trigger_events e JOIN triggers t
               ON t.tenant_id = e.tenant_id AND t.id = e.trigger_id
             WHERE e.id = $1 AND e.status = 'pending' FOR UPDATE OF e SKIP LOCKED",
        )
        .bind(event)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((workflow_id, kind, payload)) = row else { return Ok(None) };
        let payload = PayloadRef::parse(&payload)
            .ok_or_else(|| EngineError::Corrupt(format!("the payload of event {event}")))?;
        let input = self.engine.payloads().get(&payload).await?;
        let actor = Actor::System(if kind == "webhook" { "webhook" } else { "scheduler" });
        let request = StartRequest {
            workflow_id: WorkflowId(workflow_id),
            version: None,
            input: &input,
            actor: &actor,
            trace_id: None,
        };
        let execution = self.engine.start_in(&mut tx, tenant, request).await?;
        sqlx::query(
            "UPDATE trigger_events SET status = 'started', execution_id = $2, error = NULL
             WHERE id = $1",
        )
        .bind(event)
        .bind(execution.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(execution))
    }

    /// Tries again for about a day, then gives up.
    async fn postpone(&self, tenant: TenantId, event: Uuid, error: &str) -> Result<()> {
        let mut tx = self.engine.db().tenant(tenant).await?;
        sqlx::query(
            "UPDATE trigger_events SET retry_count = retry_count + 1, error = $2,
                    retry_at = now() + least(interval '1 hour',
                                             interval '1 second' * 2 ^ least(retry_count, 12)),
                    status = CASE WHEN retry_count >= 34 THEN 'failed'
                                  ELSE 'pending' END::trigger_event_status
             WHERE id = $1 AND status = 'pending'",
        )
        .bind(event)
        .bind(error)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn events(&self, tenant: TenantId, name: &str) -> Result<Vec<EventRow>> {
        let mut tx = self.engine.db().tenant(tenant).await?;
        Ok(sqlx::query_as(
            "SELECT e.id, e.status::text AS status, e.execution_id, e.error, e.received_at
             FROM trigger_events e JOIN triggers t
               ON t.tenant_id = e.tenant_id AND t.id = e.trigger_id
             WHERE t.name = $1 ORDER BY e.received_at DESC LIMIT $2",
        )
        .bind(name)
        .bind(MAX_LISTED)
        .fetch_all(&mut *tx)
        .await?)
    }

    /// Runs until `stop` is true.
    pub async fn run(&self, interval: Duration, mut stop: watch::Receiver<bool>) {
        while !*stop.borrow() {
            match self.start_pending().await {
                Ok(started) if started as i64 == BATCH => continue,
                Ok(_) => {}
                Err(e) => warn!(error = %e, "could not look for events"),
            }
            tokio::select! {
                () = tokio::time::sleep(interval) => {}
                _ = stop.changed() => {}
            }
        }
    }
}
