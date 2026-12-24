// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::time::Duration;

use meridian_bus::Bus;
use meridian_engine::{Db, ScheduleWindow};
use meridian_types::TenantId;
use sqlx::{Postgres, Transaction};
use time::OffsetDateTime;
use tokio::sync::watch;
use tracing::{info, warn};
use uuid::Uuid;

use crate::{Result, Triggers};

const LEADER_LOCK: i64 = 0x6d65_7269_6469_616e;
const BATCH: i64 = 500;
const ACK_WAIT: Duration = Duration::from_secs(30);

/// `LIFE-029`: announces the windows that are due, and knows nothing else. It keeps no state: a
/// window is announced until the control plane has claimed it.
#[derive(Clone)]
pub struct Scheduler {
    db: Db,
    bus: Bus,
}

impl Scheduler {
    pub fn new(db: Db, bus: Bus) -> Self {
        Self { db, bus }
    }

    /// The leader holds a lock for as long as its connection lives. `None` when another process
    /// leads.
    pub async fn lead(&self) -> Result<Option<Transaction<'static, Postgres>>> {
        let mut tx = self.db.system().await?;
        let elected: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
            .bind(LEADER_LOCK)
            .fetch_one(&mut *tx)
            .await?;
        Ok(elected.then_some(tx))
    }

    /// Announces what is due. Returns how many windows that was.
    pub async fn tick(&self, leader: &mut Transaction<'static, Postgres>) -> Result<usize> {
        let due: Vec<(Uuid, Uuid, OffsetDateTime)> = sqlx::query_as(
            "SELECT tenant_id, id, next_fire_at FROM triggers
             WHERE enabled AND next_fire_at <= clock_timestamp()
               AND tenant_id NOT IN (SELECT id FROM tenants WHERE frozen_at IS NOT NULL)
             ORDER BY next_fire_at LIMIT $1",
        )
        .bind(BATCH)
        .fetch_all(&mut **leader)
        .await?;
        for (tenant, schedule_id, window) in &due {
            let tenant_id = TenantId(*tenant);
            let window = ScheduleWindow { tenant_id, schedule_id: *schedule_id, window: *window };
            self.bus.announce(window).await?;
        }
        Ok(due.len())
    }

    /// Runs until `stop` is true.
    pub async fn run(&self, interval: Duration, mut stop: watch::Receiver<bool>) {
        let mut leader = None;
        while !*stop.borrow() {
            if let Err(e) = self.step(&mut leader).await {
                warn!(error = %e, "the scheduler failed");
                leader = None;
            }
            tokio::select! {
                () = tokio::time::sleep(interval) => {}
                _ = stop.changed() => {}
            }
        }
    }

    async fn step(&self, leader: &mut Option<Transaction<'static, Postgres>>) -> Result<()> {
        if leader.is_none() {
            *leader = self.lead().await?;
            if leader.is_some() {
                info!("this scheduler leads");
            }
        }
        if let Some(leader) = leader {
            self.tick(leader).await?;
        }
        Ok(())
    }
}

impl Triggers {
    /// The control plane side: claims the announced windows, until `stop` is true.
    pub async fn claim_windows(&self, bus: &Bus, mut stop: watch::Receiver<bool>) -> Result<()> {
        let mut windows = bus.schedule_windows(ACK_WAIT).await?;
        while !*stop.borrow() {
            let delivery = tokio::select! {
                delivery = windows.next() => delivery,
                _ = stop.changed() => break,
            };
            let Some(delivery) = delivery.transpose()? else { break };
            match self.fire(delivery.item).await {
                Ok(_) => delivery.ack().await?,
                Err(e) => {
                    warn!(schedule = %delivery.item.schedule_id, error = %e, "could not fire");
                    delivery.retry(Duration::from_secs(5)).await?;
                }
            }
        }
        Ok(())
    }
}
