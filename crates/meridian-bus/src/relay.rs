// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::time::Duration;

use futures::future::join_all;
use meridian_engine::Db;
use serde_json::Value;
use tokio::sync::watch;
use tracing::warn;

use crate::{Bus, Result};

const BATCH: i64 = 500;
const MAX_BACKOFF: Duration = Duration::from_secs(10);

/// `OBS-004`: publishes the outbox. NATS can be down for as long as it wants: the messages wait
/// in Postgres. A message can be published twice, never zero times.
#[derive(Clone)]
pub struct Relay {
    db: Db,
    bus: Bus,
}

impl Relay {
    pub fn new(db: Db, bus: Bus) -> Self {
        Self { db, bus }
    }

    /// Publishes what is waiting. Several relays share the work. Returns how many were published.
    pub async fn publish_pending(&self) -> Result<usize> {
        let mut tx = self.db.system().await?;
        let rows: Vec<(i64, String, String, Value)> = sqlx::query_as(
            "SELECT id, subject, message_id, payload FROM outbox WHERE published_at IS NULL
             ORDER BY id LIMIT $1 FOR UPDATE SKIP LOCKED",
        )
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        if rows.is_empty() {
            return Ok(0);
        }
        let mut sent = Vec::with_capacity(rows.len());
        for (id, subject, message_id, payload) in &rows {
            match self.bus.publish(subject, message_id, payload).await {
                Ok(ack) => sent.push(async move { ack.await.map(|_| *id) }),
                Err(e) => {
                    warn!(error = %e, "could not publish");
                    break;
                }
            }
        }
        let acknowledged: Vec<i64> = join_all(sent).await.into_iter().flatten().collect();
        sqlx::query("UPDATE outbox SET published_at = now() WHERE id = ANY($1)")
            .bind(&acknowledged)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(acknowledged.len())
    }

    /// Deletes what was published long ago. The outbox is a buffer, not a history.
    pub async fn trim(&self, older_than: Duration) -> Result<u64> {
        let mut tx = self.db.system().await?;
        let deleted = sqlx::query(
            "DELETE FROM outbox WHERE published_at < now() - make_interval(secs => $1)",
        )
        .bind(older_than.as_secs_f64())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(deleted.rows_affected())
    }

    /// Runs until `stop` is true.
    pub async fn run(&self, interval: Duration, mut stop: watch::Receiver<bool>) {
        let mut pause = interval;
        while !*stop.borrow() {
            match self.publish_pending().await {
                Ok(0) => pause = interval,
                Ok(_) => {
                    pause = interval;
                    continue;
                }
                Err(e) => {
                    warn!(error = %e, "the outbox relay failed");
                    pause = (pause * 2).min(MAX_BACKOFF);
                }
            }
            tokio::select! {
                () = tokio::time::sleep(pause) => {}
                _ = stop.changed() => {}
            }
        }
    }
}
