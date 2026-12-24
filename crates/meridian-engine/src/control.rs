// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use meridian_types::{Actor, ExecutionId, ExecutionStatus, NodeRunStatus, TenantId, WorkflowId};
use sqlx::PgConnection;

use crate::audit::{self, AuditEntry, AuditResult};
use crate::outbox::{enqueue, CancelSignal, Message, StopMode};
use crate::transition::Transition;
use crate::{Engine, EngineError, Result};

/// `LIFE-017`: one execution, every execution of a workflow, or every execution of the tenant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopScope {
    Execution(ExecutionId),
    Workflow(WorkflowId),
    Tenant,
}

impl StopScope {
    fn resource(self, tenant: TenantId) -> String {
        match self {
            Self::Execution(id) => format!("execution:{id}"),
            Self::Workflow(id) => format!("workflow:{id}"),
            Self::Tenant => format!("tenant:{tenant}"),
        }
    }
}

impl Engine {
    /// Kills running executions. The database decides; the signal sent to the workers only makes
    /// it faster, and a worker that misses it has its result refused. Returns what was killed.
    ///
    /// Emitted side effects are never compensated (`LIFE-018`). The caller has checked the
    /// `execution:kill` permission (`LIFE-016`).
    pub async fn kill(
        &self,
        tenant: TenantId,
        scope: StopScope,
        actor: &Actor,
        motif: &str,
    ) -> Result<Vec<ExecutionId>> {
        if motif.trim().is_empty() {
            return Err(EngineError::Invalid("a kill needs a motif".into()));
        }
        let mut tx = self.db.tenant(tenant).await?;
        let killed = self.kill_in(&mut tx, tenant, scope, actor, motif).await?;
        tx.commit().await?;
        Ok(killed)
    }

    pub(crate) async fn kill_in(
        &self,
        connection: &mut PgConnection,
        tenant: TenantId,
        scope: StopScope,
        actor: &Actor,
        motif: &str,
    ) -> Result<Vec<ExecutionId>> {
        let (workflow, execution) = match scope {
            StopScope::Execution(id) => (None, Some(id)),
            StopScope::Workflow(id) => (Some(id), None),
            StopScope::Tenant => (None, None),
        };
        // Always in id order, so that two overlapping kills cannot deadlock.
        let rows: Vec<(uuid::Uuid, uuid::Uuid)> = sqlx::query_as(
            "SELECT id, workflow_id FROM executions
             WHERE status = 'running' AND ($1::uuid IS NULL OR workflow_id = $1)
               AND ($2::uuid IS NULL OR id = $2)
             ORDER BY id FOR NO KEY UPDATE",
        )
        .bind(workflow.map(|id| id.0))
        .bind(execution.map(|id| id.0))
        .fetch_all(&mut *connection)
        .await?;
        let mut killed = Vec::with_capacity(rows.len());
        for (id, workflow_id) in rows {
            let id = ExecutionId(id);
            let mut transition = self
                .lock(connection, tenant, id)
                .await?
                .ok_or_else(|| EngineError::NotFound(format!("execution {id}")))?;
            transition.kill().await?;
            transition.audit(actor, "execution:kill", AuditResult::Success, Some(motif)).await?;
            if let StopScope::Execution(_) = scope {
                let signal = CancelSignal {
                    tenant_id: tenant,
                    workflow_id: Some(WorkflowId(workflow_id)),
                    execution_id: Some(id),
                    mode: StopMode::Hard,
                };
                enqueue(connection, &Message::Cancel(signal)).await?;
            }
            killed.push(id);
        }
        if !matches!(scope, StopScope::Execution(_)) {
            let entry = AuditEntry {
                actor,
                action: "execution:kill",
                resource: scope.resource(tenant),
                result: AuditResult::Success,
                motif: Some(motif),
                trace_id: None,
            };
            audit::record(connection, tenant, entry).await?;
            let signal = CancelSignal {
                tenant_id: tenant,
                workflow_id: workflow,
                execution_id: None,
                mode: StopMode::Hard,
            };
            enqueue(connection, &Message::Cancel(signal)).await?;
        }
        Ok(killed)
    }

    /// `LIFE-014`: asks an execution to stop at its next safe point. Nothing new starts; a node
    /// already running ends by itself. Returns `false` when the execution has already ended.
    pub async fn cancel(&self, tenant: TenantId, id: ExecutionId, actor: &Actor) -> Result<bool> {
        let mut tx = self.db.tenant(tenant).await?;
        let mut transition = self
            .lock(&mut tx, tenant, id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("execution {id}")))?;
        if transition.execution.status.is_terminal() || transition.execution.cancel_requested {
            return Ok(!transition.execution.status.is_terminal());
        }
        sqlx::query("UPDATE executions SET cancel_requested_at = now() WHERE id = $1")
            .bind(id.0)
            .execute(&mut *transition.connection)
            .await?;
        transition.execution.cancel_requested = true;
        let signal = CancelSignal {
            tenant_id: tenant,
            workflow_id: Some(transition.execution.workflow_id),
            execution_id: Some(id),
            mode: StopMode::Cooperative,
        };
        enqueue(transition.connection, &Message::Cancel(signal)).await?;
        transition.run().await?;
        transition.audit(actor, "execution:cancel", AuditResult::Success, None).await?;
        tx.commit().await?;
        Ok(true)
    }
}

impl Transition<'_> {
    /// `LIFE-015`: the outcome of a running node is unknown, so it is `interrupted`.
    async fn kill(&mut self) -> Result<()> {
        self.stop_all("interrupted", NodeRunStatus::Killed).await?;
        self.end(ExecutionStatus::Killed, None, None).await
    }

    /// Ends a cancelled execution once no node is running any more.
    pub(crate) async fn settle_cancellation(&mut self) -> Result<()> {
        let running: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM node_runs WHERE execution_id = $1 AND status = 'running')",
        )
        .bind(self.execution.id.0)
        .fetch_one(&mut *self.connection)
        .await?;
        if running {
            return Ok(());
        }
        self.stop_all("cancelled", NodeRunStatus::Cancelled).await?;
        self.end(ExecutionStatus::Cancelled, None, None).await
    }

    async fn stop_all(&mut self, running: &str, pending: NodeRunStatus) -> Result<()> {
        sqlx::query(
            "UPDATE node_runs
             SET status = CASE status WHEN 'running' THEN $2::node_run_status
                                      ELSE $3::node_run_status END,
                 leased_until = NULL, owned_by_worker = NULL
             WHERE execution_id = $1 AND status IN ('pending', 'running')",
        )
        .bind(self.execution.id.0)
        .bind(running)
        .bind(pending.as_str())
        .execute(&mut *self.connection)
        .await?;
        sqlx::query(
            "UPDATE signals SET status = 'expired' WHERE execution_id = $1 AND status = 'waiting'",
        )
        .bind(self.execution.id.0)
        .execute(&mut *self.connection)
        .await?;
        Ok(())
    }
}
