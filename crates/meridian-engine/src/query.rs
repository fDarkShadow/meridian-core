// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use meridian_ir::{mask_fields, redact, sensitive_names, Ir, Kind, NodePath};
use meridian_types::{ExecutionId, NodeRunKey, TenantId, WorkflowId};
use serde::Serialize;
use serde_json::Value;
use sqlx::FromRow;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Engine, EngineError, PayloadRef, Result};

const MAX_PAGE: i64 = 200;

#[derive(Clone, Debug, Serialize, FromRow)]
pub struct WorkflowRow {
    pub id: Uuid,
    pub name: String,
    pub current_version: Option<i32>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Clone, Debug, Serialize, FromRow)]
pub struct VersionRow {
    pub version: i32,
    pub ir_hash: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Clone, Debug, Serialize, FromRow)]
pub struct NodeTypeRow {
    pub name: String,
    pub version: String,
    pub hash: String,
    pub size_bytes: i64,
    pub manifest: Value,
}

#[derive(Clone, Debug, Serialize, FromRow)]
pub struct ExecutionRow {
    pub id: Uuid,
    pub workflow_id: Uuid,
    pub ir_hash: String,
    pub replay_of: Option<Uuid>,
    pub status: String,
    pub started_by: String,
    pub error: Option<Value>,
    #[serde(with = "time::serde::rfc3339")]
    pub deadline: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub cancel_requested_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Clone, Debug, Serialize, FromRow)]
pub struct NodeRunRow {
    pub node_id: String,
    pub iteration_index: i32,
    pub attempt: i32,
    pub status: String,
    pub retry_count: i32,
    pub error: Option<Value>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub ready_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub started_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Clone, Debug, Serialize, FromRow)]
pub struct SignalRow {
    pub execution_id: Uuid,
    pub node_id: String,
    pub iteration_index: i32,
    pub attempt: i32,
    pub expected_payload_shape: Value,
    #[serde(with = "time::serde::rfc3339")]
    pub wait_deadline: OffsetDateTime,
}

#[derive(Clone, Debug, Serialize, FromRow)]
pub struct AuditRow {
    pub seq: i64,
    #[serde(with = "time::serde::rfc3339")]
    pub ts: OffsetDateTime,
    pub actor: String,
    pub action: String,
    pub resource: String,
    pub result: String,
    pub motif: Option<String>,
    pub trace_id: Option<String>,
    pub prev_hash: String,
    pub hash: String,
}

#[derive(Clone, Debug, Default)]
pub struct ExecutionFilter {
    pub workflow: Option<WorkflowId>,
    pub status: Option<String>,
    /// Older than this one: the last id of the previous page.
    pub before: Option<ExecutionId>,
    pub limit: i64,
}

/// `SEC-009`: what a reader gets of the data of a run.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub enum Payload {
    Full(Value),
    /// The fields that the node type marks as sensitive are masked.
    Redacted(Value),
    /// No schema says what is sensitive here.
    Withheld,
    Missing,
}

fn page(limit: i64) -> i64 {
    limit.clamp(1, MAX_PAGE)
}

const EXECUTION: &str =
    "SELECT id, workflow_id, version_pin::text AS ir_hash, replay_of, status::text AS status,
            started_by, error, deadline, cancel_requested_at, created_at, updated_at
     FROM executions";

/// Reads for the interfaces. Every one of them is under the row security of its tenant.
impl Engine {
    pub async fn workflows(&self, tenant: TenantId) -> Result<Vec<WorkflowRow>> {
        let mut tx = self.db.tenant(tenant).await?;
        Ok(sqlx::query_as(
            "SELECT id, name, current_version, created_at FROM workflows ORDER BY name",
        )
        .fetch_all(&mut *tx)
        .await?)
    }

    pub async fn workflow(&self, tenant: TenantId, id: WorkflowId) -> Result<WorkflowRow> {
        let mut tx = self.db.tenant(tenant).await?;
        sqlx::query_as("SELECT id, name, current_version, created_at FROM workflows WHERE id = $1")
            .bind(id.0)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("workflow {id}")))
    }

    pub async fn versions(&self, tenant: TenantId, id: WorkflowId) -> Result<Vec<VersionRow>> {
        let mut tx = self.db.tenant(tenant).await?;
        Ok(sqlx::query_as(
            "SELECT version, ir_hash::text AS ir_hash, created_at FROM workflow_versions
             WHERE workflow_id = $1 ORDER BY version DESC",
        )
        .bind(id.0)
        .fetch_all(&mut *tx)
        .await?)
    }

    pub async fn ir_by_hash(&self, tenant: TenantId, hash: &str) -> Result<std::sync::Arc<Ir>> {
        let mut tx = self.db.tenant(tenant).await?;
        self.ir(&mut tx, tenant, hash).await
    }

    pub async fn node_types(&self, tenant: TenantId) -> Result<Vec<NodeTypeRow>> {
        let mut tx = self.db.tenant(tenant).await?;
        Ok(sqlx::query_as(
            "SELECT name, version, hash::text AS hash, size_bytes, manifest FROM wasm_modules
             ORDER BY name, created_at DESC",
        )
        .fetch_all(&mut *tx)
        .await?)
    }

    pub async fn executions(
        &self,
        tenant: TenantId,
        filter: &ExecutionFilter,
    ) -> Result<Vec<ExecutionRow>> {
        let mut tx = self.db.tenant(tenant).await?;
        // Execution ids are UUIDv7: their order is the order of creation.
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "{EXECUTION} WHERE ($1::uuid IS NULL OR workflow_id = $1)
               AND ($2::text IS NULL OR status::text = $2) AND ($3::uuid IS NULL OR id < $3)
             ORDER BY id DESC LIMIT $4"
        )))
        .bind(filter.workflow.map(|id| id.0))
        .bind(&filter.status)
        .bind(filter.before.map(|id| id.0))
        .bind(page(filter.limit))
        .fetch_all(&mut *tx)
        .await?)
    }

    pub async fn execution(&self, tenant: TenantId, id: ExecutionId) -> Result<ExecutionRow> {
        let mut tx = self.db.tenant(tenant).await?;
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{EXECUTION} WHERE id = $1")))
            .bind(id.0)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("execution {id}")))
    }

    pub async fn node_runs(
        &self,
        tenant: TenantId,
        id: ExecutionId,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<NodeRunRow>> {
        let mut tx = self.db.tenant(tenant).await?;
        Ok(sqlx::query_as(
            "SELECT node_id, iteration_index, attempt, status::text AS status, retry_count, error,
                    ready_at, started_at, created_at, updated_at
             FROM node_runs WHERE execution_id = $1
             ORDER BY created_at, node_id, iteration_index, attempt OFFSET $2 LIMIT $3",
        )
        .bind(id.0)
        .bind(offset.max(0))
        .bind(page(limit))
        .fetch_all(&mut *tx)
        .await?)
    }

    /// The waits of the tenant that a signal can still unblock.
    pub async fn waiting_signals(
        &self,
        tenant: TenantId,
        execution: Option<ExecutionId>,
    ) -> Result<Vec<SignalRow>> {
        let mut tx = self.db.tenant(tenant).await?;
        Ok(sqlx::query_as(
            "SELECT execution_id, node_id, iteration_index, attempt, expected_payload_shape,
                    wait_deadline
             FROM signals WHERE status = 'waiting' AND wait_deadline > now()
               AND ($1::uuid IS NULL OR execution_id = $1)
             ORDER BY wait_deadline LIMIT $2",
        )
        .bind(execution.map(|id| id.0))
        .bind(MAX_PAGE)
        .fetch_all(&mut *tx)
        .await?)
    }

    pub async fn audit_log(
        &self,
        tenant: TenantId,
        after: i64,
        limit: i64,
    ) -> Result<Vec<AuditRow>> {
        let mut tx = self.db.tenant(tenant).await?;
        Ok(sqlx::query_as(
            "SELECT seq, ts, actor, action, resource, result, motif, trace_id,
                    prev_hash::text AS prev_hash, hash::text AS hash
             FROM audit_log WHERE seq > $1 ORDER BY seq LIMIT $2",
        )
        .bind(after)
        .bind(page(limit))
        .fetch_all(&mut *tx)
        .await?)
    }

    /// The first entry whose hash does not follow from the previous ones, if any.
    pub async fn first_broken_audit_entry(&self, tenant: TenantId) -> Result<Option<i64>> {
        let mut tx = self.db.tenant(tenant).await?;
        Ok(sqlx::query_scalar("SELECT audit_first_broken_seq()").fetch_one(&mut *tx).await?)
    }

    /// The input and the output of an execution. They have no schema, so a reader without the
    /// right to read payloads gets nothing of them.
    pub async fn execution_payloads(
        &self,
        tenant: TenantId,
        id: ExecutionId,
        full: bool,
    ) -> Result<(Payload, Payload)> {
        let mut tx = self.db.tenant(tenant).await?;
        let (input, output, purged): (String, Option<String>, bool) = sqlx::query_as(
            "SELECT input_ref::text, output_ref::text, payloads_purged_at IS NOT NULL
             FROM executions WHERE id = $1",
        )
        .bind(id.0)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| EngineError::NotFound(format!("execution {id}")))?;
        drop(tx);
        Ok((
            self.read(Some(input), purged, full, None).await?,
            self.read(output, purged, full, None).await?,
        ))
    }

    /// The input and the output of one run.
    pub async fn node_payloads(
        &self,
        tenant: TenantId,
        key: &NodeRunKey,
        full: bool,
    ) -> Result<(Payload, Payload)> {
        let mut tx = self.db.tenant(tenant).await?;
        let (input, output, hash, purged): (String, Option<String>, String, bool) = sqlx::query_as(
            "SELECT n.input_ref::text, n.output_ref::text, e.version_pin::text,
                        e.payloads_purged_at IS NOT NULL
                 FROM node_runs n JOIN executions e ON e.id = n.execution_id
                 WHERE n.execution_id = $1 AND n.node_id = $2 AND n.iteration_index = $3
                   AND n.attempt = $4",
        )
        .bind(key.execution_id.0)
        .bind(&key.node_id)
        .bind(key.iteration_index.cast_signed())
        .bind(key.attempt.cast_signed())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| EngineError::NotFound(format!("run {key}")))?;
        let ir = self.ir(&mut tx, tenant, &hash).await?;
        drop(tx);
        let schema = match ir.locate(&NodePath::new(&*key.node_id)).map(|l| l.state) {
            // The schema describes the output of the node, before the state shapes it.
            Some(state) if state.shaping == meridian_ir::Shaping::default() => match &state.kind {
                Kind::Task(task) => {
                    let module = self.module(tenant, &task.resource).await?;
                    module.manifest.get("output_schema").cloned()
                }
                _ => None,
            },
            _ => None,
        };
        Ok((
            self.read(Some(input), purged, full, None).await?,
            self.read(output, purged, full, schema.as_ref()).await?,
        ))
    }

    /// `SEC-010`: the data of a run for an export, when the tenant asked for it. A field that is
    /// sensitive in the output of one node stays masked in the input of the next ones.
    pub async fn captured_payloads(
        &self,
        tenant: TenantId,
        key: &NodeRunKey,
    ) -> Result<Option<(Payload, Payload)>> {
        if !self.settings(tenant).await?.capture_payloads {
            return Ok(None);
        }
        let mut tx = self.db.tenant(tenant).await?;
        let schemas: Vec<Value> =
            sqlx::query_scalar("SELECT manifest -> 'output_schema' FROM wasm_modules")
                .fetch_all(&mut *tx)
                .await?;
        drop(tx);
        let names: Option<Vec<_>> = schemas.iter().map(sensitive_names).collect();
        let Some(names) = names.map(|names| names.into_iter().flatten().collect()) else {
            return Ok(Some((Payload::Withheld, Payload::Withheld)));
        };
        let (input, output) = self.node_payloads(tenant, key, true).await?;
        let mask = |payload| match payload {
            Payload::Full(value) => Payload::Redacted(mask_fields(&names, &value)),
            other => other,
        };
        Ok(Some((mask(input), mask(output))))
    }

    async fn read(
        &self,
        reference: Option<String>,
        purged: bool,
        full: bool,
        schema: Option<&Value>,
    ) -> Result<Payload> {
        let Some(reference) = reference.filter(|_| !purged) else { return Ok(Payload::Missing) };
        let reference = PayloadRef::from_column(reference);
        Ok(match (full, schema) {
            (true, _) => Payload::Full(self.payloads.get(&reference).await?),
            (false, Some(schema)) => {
                Payload::Redacted(redact(schema, &self.payloads.get(&reference).await?))
            }
            (false, None) => Payload::Withheld,
        })
    }
}
