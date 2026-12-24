// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::time::Duration;

use meridian_ir::{Kind, NodePath, ERROR_TIMEOUT};
use meridian_types::{Actor, ExecutionId, NodeRunKey, NodeRunStatus, TenantId};
use sqlx::{Postgres, Transaction};
use time::OffsetDateTime;
use tracing::error;
use uuid::Uuid;

use crate::control::StopScope;
use crate::outbox::{enqueue, Dispatch, Message};
use crate::transition::{Step, Transition};
use crate::{Engine, EngineError, Failure, Result};

/// Rows handled by one pass of each query. The next pass takes the rest.
const BATCH: i64 = 500;

/// `LIFE-005`: the slow, state-global safety net. One sweep covers expired leases, missed
/// fan-ins and exceeded bounds, and starts what is due.
///
/// It reads Postgres only (`LIFE-003`). Every finding is checked again under the lock of its
/// execution before anything changes, so any number of reconcilers can run at once.
#[derive(Clone)]
pub struct Reconciler {
    engine: Engine,
    /// A dispatched run that no worker claimed for this long is dispatched again: its message
    /// was lost, or the bus was down.
    redispatch_after: Duration,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub reclaimed: u32,
    pub fan_ins: u32,
    pub killed: u32,
    pub item_timeouts: u32,
    pub expired_signals: u32,
    pub resumed: u32,
    /// Findings that could not be handled. They come back at the next sweep.
    pub errors: u32,
}

type RunRow = (Uuid, Uuid, String, i32, i32);

fn key((_, execution, node_id, iteration, attempt): &RunRow) -> NodeRunKey {
    NodeRunKey {
        execution_id: ExecutionId(*execution),
        node_id: node_id.clone(),
        iteration_index: iteration.cast_unsigned(),
        attempt: attempt.cast_unsigned(),
    }
}

impl SweepReport {
    fn count(&mut self, field: fn(&mut Self) -> &mut u32, result: Result<bool>) {
        match result {
            Ok(true) => *field(self) += 1,
            // Another reconciler or a worker got there first.
            Ok(false) => {}
            Err(e) => {
                error!(error = %e, "the reconciler could not handle a finding");
                self.errors += 1;
            }
        }
    }
}

impl Reconciler {
    pub fn new(engine: Engine, redispatch_after: Duration) -> Self {
        Self { engine, redispatch_after }
    }

    pub async fn sweep(&self) -> Result<SweepReport> {
        let mut report = SweepReport::default();
        self.sweep_deadlines(&mut report).await?;
        self.sweep_leases(&mut report).await?;
        self.sweep_fan_ins(&mut report).await?;
        self.sweep_item_timeouts(&mut report).await?;
        self.sweep_signals(&mut report).await?;
        self.sweep_due(&mut report).await?;
        Ok(report)
    }

    async fn sweep_deadlines(&self, report: &mut SweepReport) -> Result<()> {
        let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT tenant_id, id FROM executions
             WHERE status = 'running' AND deadline < now() ORDER BY deadline LIMIT $1",
        )
        .bind(BATCH)
        .fetch_all(&mut *self.engine.db.system().await?)
        .await?;
        for (tenant, id) in rows {
            let result = self.engine.expire(TenantId(tenant), ExecutionId(id)).await;
            report.count(|r| &mut r.killed, result);
        }
        Ok(())
    }

    async fn sweep_leases(&self, report: &mut SweepReport) -> Result<()> {
        let rows: Vec<(Uuid, Uuid, String, i32, i32, OffsetDateTime)> = sqlx::query_as(
            "SELECT tenant_id, execution_id, node_id, iteration_index, attempt, leased_until
             FROM node_runs WHERE status = 'running' AND leased_until < now()
             ORDER BY leased_until LIMIT $1",
        )
        .bind(BATCH)
        .fetch_all(&mut *self.engine.db.system().await?)
        .await?;
        for (tenant, execution, node, iteration, attempt, leased_until) in rows {
            let key = key(&(tenant, execution, node, iteration, attempt));
            let result = self.engine.reclaim(TenantId(tenant), &key, leased_until).await;
            report.count(|r| &mut r.reclaimed, result);
        }
        Ok(())
    }

    async fn sweep_fan_ins(&self, report: &mut SweepReport) -> Result<()> {
        let rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
            "SELECT m.tenant_id, m.execution_id, m.node_id
             FROM map_state m JOIN executions e ON e.id = m.execution_id
             WHERE m.fan_in_status = 'pending' AND m.remaining_terminal = 0
               AND e.status = 'running' LIMIT $1",
        )
        .bind(BATCH)
        .fetch_all(&mut *self.engine.db.system().await?)
        .await?;
        for (tenant, execution, node) in rows {
            let (tenant, execution) = (TenantId(tenant), ExecutionId(execution));
            let result = self.engine.complete_fan_in(tenant, execution, &NodePath::new(node)).await;
            report.count(|r| &mut r.fan_ins, result);
        }
        Ok(())
    }

    async fn sweep_item_timeouts(&self, report: &mut SweepReport) -> Result<()> {
        let rows: Vec<RunRow> = sqlx::query_as(
            "SELECT tenant_id, execution_id, node_id, iteration_index, attempt FROM node_runs
             WHERE status = 'pending' AND timeout_at < now() ORDER BY timeout_at LIMIT $1",
        )
        .bind(BATCH)
        .fetch_all(&mut *self.engine.db.system().await?)
        .await?;
        for row in rows {
            let result = self.engine.expire_item(TenantId(row.0), &key(&row)).await;
            report.count(|r| &mut r.item_timeouts, result);
        }
        Ok(())
    }

    async fn sweep_signals(&self, report: &mut SweepReport) -> Result<()> {
        let rows: Vec<RunRow> = sqlx::query_as(
            "SELECT tenant_id, execution_id, node_id, iteration_index, attempt FROM signals
             WHERE status = 'waiting' AND wait_deadline < now() ORDER BY wait_deadline LIMIT $1",
        )
        .bind(BATCH)
        .fetch_all(&mut *self.engine.db.system().await?)
        .await?;
        for row in rows {
            let result = self.engine.expire_signal(TenantId(row.0), &key(&row)).await;
            report.count(|r| &mut r.expired_signals, result);
        }
        Ok(())
    }

    async fn sweep_due(&self, report: &mut SweepReport) -> Result<()> {
        let rows: Vec<RunRow> = sqlx::query_as(
            "SELECT tenant_id, execution_id, node_id, iteration_index, attempt FROM node_runs
             WHERE status = 'pending' AND ready_at <= now()
               AND (dispatched_at IS NULL OR dispatched_at < now() - make_interval(secs => $2))
             ORDER BY ready_at LIMIT $1",
        )
        .bind(BATCH)
        .bind(self.redispatch_after.as_secs_f64())
        .fetch_all(&mut *self.engine.db.system().await?)
        .await?;
        for row in rows {
            let result =
                self.engine.resume(TenantId(row.0), &key(&row), self.redispatch_after).await;
            report.count(|r| &mut r.resumed, result);
        }
        Ok(())
    }
}

impl Engine {
    pub(crate) async fn lock_running<'a>(
        &'a self,
        tx: &'a mut Transaction<'static, Postgres>,
        tenant: TenantId,
        id: ExecutionId,
    ) -> Result<Option<Transition<'a>>> {
        let transition = self.lock(tx, tenant, id).await?;
        Ok(transition.filter(|t| !t.execution.status.is_terminal()))
    }

    /// `LIFE-008`: an exceeded TTL is an ordinary kill.
    async fn expire(&self, tenant: TenantId, id: ExecutionId) -> Result<bool> {
        let mut tx = self.db.tenant(tenant).await?;
        let scope = StopScope::Execution(id);
        let killed =
            self.kill_in(&mut tx, tenant, scope, &Actor::TtlExceeded, "ttl_exceeded").await?;
        tx.commit().await?;
        Ok(!killed.is_empty())
    }

    /// `LIFE-004`: the compare-and-swap on the lease that was read elects one reclaimer, and only
    /// the winner dispatches.
    pub(crate) async fn reclaim(
        &self,
        tenant: TenantId,
        key: &NodeRunKey,
        leased_until: OffsetDateTime,
    ) -> Result<bool> {
        let mut tx = self.db.tenant(tenant).await?;
        let Some(mut transition) = self.lock_running(&mut tx, tenant, key.execution_id).await?
        else {
            return Ok(false);
        };
        let ending = transition.execution.cancel_requested;
        // A lost node of a cancelled execution is not started again: its effect stays uncertain.
        let updated = sqlx::query(if ending {
            "UPDATE node_runs
             SET status = 'interrupted', leased_until = NULL, owned_by_worker = NULL
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3 AND attempt = $4
               AND status = 'running' AND leased_until = $5"
        } else {
            "UPDATE node_runs
             SET status = 'pending', attempt = attempt + 1, leased_until = NULL,
                 owned_by_worker = NULL, ready_at = now(), dispatched_at = now()
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3 AND attempt = $4
               AND status = 'running' AND leased_until = $5"
        })
        .bind(key.execution_id.0)
        .bind(&key.node_id)
        .bind(key.iteration_index.cast_signed())
        .bind(key.attempt.cast_signed())
        .bind(leased_until)
        .execute(&mut *transition.connection)
        .await?;
        if updated.rows_affected() == 0 {
            return Ok(false);
        }
        if ending {
            transition.emit_node("node.interrupted", key).await?;
            transition.run().await?;
        } else {
            transition.emit_node("node.reclaimed", key).await?;
            let key = NodeRunKey { attempt: key.attempt + 1, ..key.clone() };
            let dispatch = Dispatch { tenant_id: tenant, key };
            enqueue(transition.connection, &Message::Dispatch(dispatch)).await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// `LIFE-012` (pull): finishes a fan-out whose last child ended without aggregating.
    async fn complete_fan_in(
        &self,
        tenant: TenantId,
        id: ExecutionId,
        node: &NodePath,
    ) -> Result<bool> {
        let mut tx = self.db.tenant(tenant).await?;
        let Some(mut transition) = self.lock_running(&mut tx, tenant, id).await? else {
            return Ok(false);
        };
        let won = transition.fan_in(node).await?;
        transition.run().await?;
        tx.commit().await?;
        Ok(won)
    }

    /// `LIFE-010`: the timeout of one `Map` item, however many states it goes through.
    async fn expire_item(&self, tenant: TenantId, key: &NodeRunKey) -> Result<bool> {
        let mut tx = self.db.tenant(tenant).await?;
        let Some(mut transition) = self.lock_running(&mut tx, tenant, key.execution_id).await?
        else {
            return Ok(false);
        };
        if !matches!(transition.load_run(key).await?, Some((_, NodeRunStatus::Pending, _))) {
            return Ok(false);
        }
        let node = NodePath::new(&*key.node_id);
        transition.stop_below(&node, Some(key.iteration_index)).await?;
        let failure = Failure::new(ERROR_TIMEOUT, "the item took too long");
        transition.child_ended(&node, key.iteration_index, Err(failure)).await?;
        transition.run().await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Starts a run whose time has come: a retry after its backoff, the end of a `Wait`, a state
    /// left over by a long transaction, or a dispatch whose message was lost.
    async fn resume(
        &self,
        tenant: TenantId,
        key: &NodeRunKey,
        redispatch_after: Duration,
    ) -> Result<bool> {
        let mut tx = self.db.tenant(tenant).await?;
        let Some(mut transition) = self.lock_running(&mut tx, tenant, key.execution_id).await?
        else {
            return Ok(false);
        };
        let Some((run, NodeRunStatus::Pending, true)) = transition.load_run(key).await? else {
            return Ok(false);
        };
        let ir = std::sync::Arc::clone(&transition.ir);
        let located = ir.locate(&run.node).ok_or_else(|| EngineError::unknown_node(&run.node))?;
        match &located.state.kind {
            Kind::Task(_) => {
                if transition.dispatched_within(key, redispatch_after).await? {
                    return Ok(false);
                }
                transition.dispatch(&run).await?;
            }
            Kind::Wait(_) => {
                let raw = transition.payloads.get(&run.input_ref).await?;
                let scope = transition.scope(&located, run.iteration, &raw);
                transition.push(
                    match meridian_ir::effective_input(&located.state.shaping, &scope) {
                        Ok(result) => Step::Completed { run, result },
                        Err(e) => Step::Failed { run, failure: Failure::runtime(e) },
                    },
                );
            }
            _ => transition.push(Step::Resume { run }),
        }
        transition.run().await?;
        tx.commit().await?;
        Ok(true)
    }
}

impl Transition<'_> {
    async fn dispatched_within(&mut self, key: &NodeRunKey, delay: Duration) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT coalesce(dispatched_at >= now() - make_interval(secs => $5), false)
             FROM node_runs
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3 AND attempt = $4",
        )
        .bind(key.execution_id.0)
        .bind(&key.node_id)
        .bind(key.iteration_index.cast_signed())
        .bind(key.attempt.cast_signed())
        .bind(delay.as_secs_f64())
        .fetch_one(&mut *self.connection)
        .await?)
    }
}
