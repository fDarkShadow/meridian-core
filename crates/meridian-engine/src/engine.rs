// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use meridian_ir::{CompiledIr, Ir, Kind, NodePath, Resource, ERROR_RUNTIME};
use meridian_types::{
    Actor, ExecutionId, ExecutionStatus, NodeRunKey, NodeRunStatus, TenantId, WorkflowId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgConnection;

use crate::audit::{self, AuditEntry, AuditResult};
use crate::outbox::Dispatch;
use crate::signal::SignalKeys;
use crate::transition::{Execution, Run, Step, Transition};
use crate::{Db, EngineError, Limits, PayloadStore, Result};

#[derive(Clone, Debug)]
pub struct EngineConfig {
    /// `LIFE-006`: a worker extends its lease by this much at each heartbeat.
    pub lease: Duration,
    pub signal_keys: SignalKeys,
}

impl EngineConfig {
    pub fn new(signal_keys: SignalKeys) -> Self {
        Self { lease: Duration::from_secs(30), signal_keys }
    }
}

/// Interprets compiled workflows. It holds no state of its own: every method is one transaction
/// that reads Postgres, moves one execution forward and commits, so it can be driven step by
/// step from any persisted state.
#[derive(Clone)]
pub struct Engine {
    pub(crate) db: Db,
    pub(crate) payloads: PayloadStore,
    pub(crate) config: EngineConfig,
    irs: Arc<Mutex<IrCache>>,
}

type IrCache = HashMap<(TenantId, String), Arc<Ir>>;

#[derive(Clone, Debug)]
pub struct StartRequest<'a> {
    pub workflow_id: WorkflowId,
    /// The current version by default.
    pub version: Option<i32>,
    pub input: &'a Value,
    pub actor: &'a Actor,
    pub trace_id: Option<&'a str>,
}

/// Why a node or an execution failed. `cause` is shown to users.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub error: String,
    pub cause: String,
}

impl Failure {
    pub fn new(error: impl Into<String>, cause: impl Into<String>) -> Self {
        Self { error: error.into(), cause: cause.into() }
    }

    pub(crate) fn runtime(cause: impl ToString) -> Self {
        Self::new(ERROR_RUNTIME, cause.to_string())
    }
}

/// How a node ended, as reported by the worker that ran it.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Success(Value),
    Failure(Failure),
    /// Stopped at a safe point, with nothing in flight (`LIFE-014`).
    Cancelled,
    /// Stopped by force: a side effect may have happened (`LIFE-015`).
    Interrupted,
}

#[derive(Debug, PartialEq)]
pub enum Claim {
    Run(Box<Assignment>),
    /// `INV-005`: nothing to do for this message. Acknowledge it.
    Discard(&'static str),
    /// `DET-008`: the tenant already runs as many nodes as it may. Deliver the message again.
    Later,
}

/// Everything a worker needs to run a node.
#[derive(Clone, Debug, PartialEq)]
pub struct Assignment {
    pub tenant_id: TenantId,
    pub workflow_id: WorkflowId,
    pub key: NodeRunKey,
    pub resource: Resource,
    pub input: Value,
    pub timeout: Duration,
    pub connection: Option<String>,
    pub non_interruptible: bool,
    /// `INV-005`: the same for every delivery of this run, to pass on to providers.
    pub idempotency_key: String,
    pub lease: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heartbeat {
    Held,
    /// Held, and a cancellation is asked (`LIFE-014`).
    Cancelled,
    /// Reclaimed or killed. The worker stops the node.
    Lost,
}

/// Whether a completion was recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorded {
    Yes,
    /// The run was already terminal, reclaimed or killed: this result is ignored.
    Stale,
}

impl Engine {
    pub fn new(db: Db, payloads: PayloadStore, config: EngineConfig) -> Self {
        Self { db, payloads, config, irs: Arc::default() }
    }

    pub fn db(&self) -> &Db {
        &self.db
    }

    pub fn payloads(&self) -> &PayloadStore {
        &self.payloads
    }

    pub fn lease(&self) -> Duration {
        self.config.lease
    }

    pub async fn start(&self, tenant: TenantId, request: StartRequest<'_>) -> Result<ExecutionId> {
        let mut tx = self.db.tenant(tenant).await?;
        let id = self.start_in(&mut tx, tenant, request).await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Starts an execution inside a caller's transaction, so that a trigger and the execution it
    /// starts commit together.
    pub async fn start_in(
        &self,
        connection: &mut PgConnection,
        tenant: TenantId,
        request: StartRequest<'_>,
    ) -> Result<ExecutionId> {
        let hash: Option<String> = sqlx::query_scalar(
            "SELECT v.ir_hash::text FROM workflows w
             JOIN workflow_versions v ON v.tenant_id = w.tenant_id AND v.workflow_id = w.id
               AND v.version = coalesce($2, w.current_version)
             WHERE w.id = $1",
        )
        .bind(request.workflow_id.0)
        .bind(request.version)
        .fetch_optional(&mut *connection)
        .await?;
        let hash = hash.ok_or_else(|| {
            EngineError::NotFound(format!("a version of workflow {}", request.workflow_id))
        })?;
        let new = NewExecution {
            workflow_id: request.workflow_id,
            ir_hash: hash,
            replay_of: None,
            actor: request.actor,
        };
        let mut transition = self.create(connection, tenant, new, request.input).await?;
        transition.enter_root(request.input);
        transition.run().await?;
        let entry = AuditEntry {
            actor: request.actor,
            action: "execution:start",
            resource: format!("execution:{}", transition.execution.id),
            result: AuditResult::Success,
            motif: None,
            trace_id: request.trace_id,
        };
        audit::record(transition.connection, tenant, entry).await?;
        Ok(transition.execution.id)
    }

    pub(crate) async fn create<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        tenant: TenantId,
        new: NewExecution<'_>,
        input: &Value,
    ) -> Result<Transition<'a>> {
        let limits = Limits::read(connection, tenant).await?;
        limits.check_volume(connection, tenant).await?;
        let ir = self.ir(connection, tenant, &new.ir_hash).await?;
        let seconds = limits.max_execution_seconds.map_or(f64::INFINITY, f64::from);
        let id = ExecutionId::generate();
        let mut payloads = crate::payload::Payloads::new(self.payloads.clone(), tenant, id);
        let input_ref = payloads.put(input);
        let started_at = sqlx::query_scalar(
            "INSERT INTO executions
               (id, tenant_id, workflow_id, version_pin, replay_of, deadline, input_ref, started_by)
             VALUES ($1, $2, $3, $4, $5, now() + make_interval(secs => $6), $7, $8)
             RETURNING created_at",
        )
        .bind(id.0)
        .bind(tenant.0)
        .bind(new.workflow_id.0)
        .bind(&new.ir_hash)
        .bind(new.replay_of.map(|id| id.0))
        .bind(f64::from(ir.timeout_seconds).min(seconds))
        .bind(input_ref.as_str())
        .bind(new.actor.to_string())
        .fetch_one(&mut *connection)
        .await?;
        let execution = Execution {
            tenant_id: tenant,
            id,
            workflow_id: new.workflow_id,
            status: ExecutionStatus::Running,
            cancel_requested: false,
            started_at,
        };
        Ok(Transition::new(self, connection, execution, ir, payloads))
    }

    /// The reception guard (`INV-005`), then the lease (`LIFE-002`).
    pub async fn claim(&self, dispatch: &Dispatch, worker: &str) -> Result<Claim> {
        let mut tx = self.db.tenant(dispatch.tenant_id).await?;
        let key = &dispatch.key;
        let Some(mut transition) = self.lock(&mut tx, dispatch.tenant_id, key.execution_id).await?
        else {
            return Ok(Claim::Discard("unknown execution"));
        };
        if transition.execution.status.is_terminal() || transition.execution.cancel_requested {
            return Ok(Claim::Discard("the execution is ending"));
        }
        let Some((run, status, due)) = transition.load_run(key).await? else {
            return Ok(Claim::Discard("superseded by another attempt"));
        };
        match status {
            NodeRunStatus::Pending if due => {}
            NodeRunStatus::Pending => return Ok(Claim::Discard("not due yet")),
            NodeRunStatus::Running => return Ok(Claim::Discard("already running")),
            _ => return Ok(Claim::Discard("already terminal")),
        }
        let limits = Limits::read(transition.connection, dispatch.tenant_id).await?;
        if !limits.has_free_slot(transition.connection, dispatch.tenant_id).await? {
            return Ok(Claim::Later);
        }

        let node = NodePath::new(&*key.node_id);
        let ir = Arc::clone(&transition.ir);
        let located = ir.locate(&node).ok_or_else(|| EngineError::unknown_node(&node))?;
        let Kind::Task(task) = &located.state.kind else {
            return Err(EngineError::Corrupt(format!("`{node}` was dispatched but is no Task")));
        };
        let raw_input = transition.payloads.get(&run.input_ref).await?;
        let scope = transition.scope(&located, key.iteration_index, &raw_input);
        let input = match meridian_ir::effective_input(&located.state.shaping, &scope) {
            Ok(input) => input,
            Err(e) => {
                transition.push(Step::Failed { run, failure: Failure::runtime(e) });
                transition.run().await?;
                tx.commit().await?;
                return Ok(Claim::Discard("its input could not be computed"));
            }
        };
        let idempotency_key = sqlx::query_scalar(
            "UPDATE node_runs
             SET status = 'running', owned_by_worker = $5, started_at = now(),
                 leased_until = now() + make_interval(secs => $6)
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3 AND attempt = $4
             RETURNING idempotency_key",
        )
        .bind(key.execution_id.0)
        .bind(&key.node_id)
        .bind(key.iteration_index.cast_signed())
        .bind(key.attempt.cast_signed())
        .bind(worker)
        .bind(self.config.lease.as_secs_f64())
        .fetch_one(&mut *transition.connection)
        .await?;
        transition.emit_node("node.running", key).await?;
        let workflow_id = transition.execution.workflow_id;
        let assignment = Assignment {
            tenant_id: dispatch.tenant_id,
            workflow_id,
            key: key.clone(),
            resource: task.resource.clone(),
            input,
            timeout: Duration::from_secs(task.timeout_seconds.into()),
            connection: task.connection.clone(),
            non_interruptible: task.non_interruptible,
            idempotency_key,
            lease: self.config.lease,
        };
        tx.commit().await?;
        Ok(Claim::Run(Box::new(assignment)))
    }

    /// Extends the lease, and tells what the execution became. A worker that missed a signal of
    /// the bus learns it here.
    pub async fn heartbeat(
        &self,
        tenant: TenantId,
        key: &NodeRunKey,
        worker: &str,
    ) -> Result<Heartbeat> {
        let mut tx = self.db.tenant(tenant).await?;
        let cancelled: Option<bool> = sqlx::query_scalar(
            "UPDATE node_runs SET leased_until = now() + make_interval(secs => $6)
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3 AND attempt = $4
               AND status = 'running' AND owned_by_worker = $5
             RETURNING (SELECT cancel_requested_at IS NOT NULL FROM executions WHERE id = $1)",
        )
        .bind(key.execution_id.0)
        .bind(&key.node_id)
        .bind(key.iteration_index.cast_signed())
        .bind(key.attempt.cast_signed())
        .bind(worker)
        .bind(self.config.lease.as_secs_f64())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(match cancelled {
            Some(false) => Heartbeat::Held,
            Some(true) => Heartbeat::Cancelled,
            None => Heartbeat::Lost,
        })
    }

    /// `LIFE-001`: records the result and the new frontier in one transaction. The worker
    /// acknowledges the message once this returns.
    pub async fn complete(
        &self,
        tenant: TenantId,
        key: &NodeRunKey,
        worker: &str,
        outcome: Outcome,
    ) -> Result<Recorded> {
        let mut tx = self.db.tenant(tenant).await?;
        let Some(mut transition) = self.lock(&mut tx, tenant, key.execution_id).await? else {
            return Ok(Recorded::Stale);
        };
        let owned: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM node_runs
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3 AND attempt = $4
               AND status = 'running' AND owned_by_worker = $5)",
        )
        .bind(key.execution_id.0)
        .bind(&key.node_id)
        .bind(key.iteration_index.cast_signed())
        .bind(key.attempt.cast_signed())
        .bind(worker)
        .fetch_one(&mut *transition.connection)
        .await?;
        let run = match transition.load_run(key).await? {
            Some((run, ..)) if owned => run,
            _ => return Ok(Recorded::Stale),
        };
        transition.push(match outcome {
            Outcome::Success(result) => Step::Completed { run, result },
            Outcome::Failure(failure) => Step::Failed { run, failure },
            Outcome::Cancelled => Step::Stopped { run, status: NodeRunStatus::Cancelled },
            Outcome::Interrupted => Step::Stopped { run, status: NodeRunStatus::Interrupted },
        });
        transition.run().await?;
        tx.commit().await?;
        Ok(Recorded::Yes)
    }

    /// Locks an execution. Every transition of one execution is serialized by this row lock,
    /// which is what makes completions, kills and reclaims safe against each other.
    pub(crate) async fn lock<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        tenant: TenantId,
        id: ExecutionId,
    ) -> Result<Option<Transition<'a>>> {
        let row: Option<(uuid::Uuid, String, String, bool, time::OffsetDateTime)> = sqlx::query_as(
            "SELECT workflow_id, version_pin::text, status::text,
                    cancel_requested_at IS NOT NULL, created_at
             FROM executions WHERE id = $1 FOR NO KEY UPDATE",
        )
        .bind(id.0)
        .fetch_optional(&mut *connection)
        .await?;
        let Some((workflow_id, version_pin, status, cancel_requested, started_at)) = row else {
            return Ok(None);
        };
        let ir = self.ir(connection, tenant, &version_pin).await?;
        let execution = Execution {
            tenant_id: tenant,
            id,
            workflow_id: WorkflowId(workflow_id),
            status: parse_status(&status)?,
            cancel_requested,
            started_at,
        };
        let payloads = crate::payload::Payloads::new(self.payloads.clone(), tenant, id);
        Ok(Some(Transition::new(self, connection, execution, ir, payloads)))
    }

    pub(crate) async fn ir(
        &self,
        connection: &mut PgConnection,
        tenant: TenantId,
        hash: &str,
    ) -> Result<Arc<Ir>> {
        let cache_key = (tenant, hash.to_string());
        let cached = |irs: &Mutex<IrCache>| {
            irs.lock().unwrap_or_else(PoisonError::into_inner).get(&cache_key).cloned()
        };
        if let Some(ir) = cached(&self.irs) {
            return Ok(ir);
        }
        // The table checks the content against the hash on every write.
        let canonical: String = sqlx::query_scalar("SELECT ir FROM workflow_irs WHERE hash = $1")
            .bind(hash)
            .fetch_optional(connection)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("IR {hash}")))?;
        let ir = Arc::new(CompiledIr::load(&canonical)?);
        let mut irs = self.irs.lock().unwrap_or_else(PoisonError::into_inner);
        if irs.len() >= 1000 {
            irs.clear();
        }
        irs.insert(cache_key, Arc::clone(&ir));
        Ok(ir)
    }
}

pub(crate) struct NewExecution<'a> {
    pub workflow_id: WorkflowId,
    pub ir_hash: String,
    pub replay_of: Option<ExecutionId>,
    pub actor: &'a Actor,
}

pub(crate) fn parse_status<T: std::str::FromStr>(text: &str) -> Result<T>
where
    T::Err: ToString,
{
    text.parse().map_err(|e: T::Err| EngineError::Corrupt(e.to_string()))
}

impl Run {
    pub(crate) fn key(&self, execution_id: ExecutionId) -> Option<NodeRunKey> {
        Some(NodeRunKey {
            execution_id,
            node_id: self.node.to_string(),
            iteration_index: self.iteration,
            attempt: self.attempt?,
        })
    }
}
