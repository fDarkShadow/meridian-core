// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use meridian_auth::Permission;
use meridian_engine::{
    ExecutionFilter, ExecutionRow, NodeRunRow, Payload, ReplayScope, StartRequest, StopScope,
};
use meridian_types::{ExecutionId, NodeRunKey, WorkflowId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::state::Caller;
use crate::{Api, ApiError};

fn default_limit() -> i64 {
    50
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    #[serde(default)]
    input: Value,
    version: Option<i32>,
}

pub async fn start(
    caller: Caller,
    State(api): State<Api>,
    Path(workflow_id): Path<WorkflowId>,
    Json(body): Json<Start>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let resource = format!("workflow:{workflow_id}");
    api.authorize(&caller, Permission::ExecutionStart, resource).await?;
    let request = StartRequest {
        workflow_id,
        version: body.version,
        input: &body.input,
        actor: &caller.principal.actor,
        trace_id: caller.trace_id.as_deref(),
    };
    let id = api.engine.start(caller.principal.tenant, request).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListQuery {
    workflow: Option<WorkflowId>,
    status: Option<String>,
    before: Option<ExecutionId>,
    #[serde(default = "default_limit")]
    limit: i64,
}

pub async fn list(
    caller: Caller,
    State(api): State<Api>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Vec<ExecutionRow>>, ApiError> {
    api.authorize(&caller, Permission::ExecutionRead, "execution:*").await?;
    let ListQuery { workflow, status, before, limit } = query;
    let filter = ExecutionFilter { workflow, status, before, limit };
    Ok(Json(api.engine.executions(caller.principal.tenant, &filter).await?))
}

pub async fn get(
    caller: Caller,
    State(api): State<Api>,
    Path(id): Path<ExecutionId>,
) -> Result<Json<ExecutionRow>, ApiError> {
    api.authorize(&caller, Permission::ExecutionRead, format!("execution:{id}")).await?;
    Ok(Json(api.engine.execution(caller.principal.tenant, id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    #[serde(default)]
    offset: i64,
    #[serde(default = "default_limit")]
    limit: i64,
}

pub async fn runs(
    caller: Caller,
    State(api): State<Api>,
    Path(id): Path<ExecutionId>,
    Query(page): Query<Page>,
) -> Result<Json<Vec<NodeRunRow>>, ApiError> {
    api.authorize(&caller, Permission::ExecutionRead, format!("execution:{id}")).await?;
    let runs = api.engine.node_runs(caller.principal.tenant, id, page.offset, page.limit).await?;
    Ok(Json(runs))
}

/// Without a node, the payloads of the execution itself.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Which {
    node: Option<String>,
    #[serde(default)]
    iteration: u32,
    #[serde(default = "first_attempt")]
    attempt: u32,
}

fn first_attempt() -> u32 {
    1
}

#[derive(Serialize)]
pub struct Payloads {
    input: Payload,
    output: Payload,
}

/// `SEC-009`: without `payload:read`, sensitive fields are masked, and what has no schema is
/// withheld.
pub async fn payloads(
    caller: Caller,
    State(api): State<Api>,
    Path(execution_id): Path<ExecutionId>,
    Query(which): Query<Which>,
) -> Result<Json<Payloads>, ApiError> {
    let resource = format!("execution:{execution_id}");
    api.authorize(&caller, Permission::ExecutionRead, resource).await?;
    let (tenant, full) = (caller.principal.tenant, caller.principal.may(Permission::PayloadRead));
    let (input, output) = match which.node {
        Some(node_id) => {
            let Which { iteration, attempt, .. } = which;
            let key = NodeRunKey { execution_id, node_id, iteration_index: iteration, attempt };
            api.engine.node_payloads(tenant, &key, full).await?
        }
        None => api.engine.execution_payloads(tenant, execution_id, full).await?,
    };
    Ok(Json(Payloads { input, output }))
}

/// `OBS-009`: answers an erasure request without waiting for the retention period.
pub async fn erase(
    caller: Caller,
    State(api): State<Api>,
    Path(id): Path<ExecutionId>,
) -> Result<Json<Value>, ApiError> {
    api.authorize(&caller, Permission::PayloadErase, format!("execution:{id}")).await?;
    let principal = &caller.principal;
    let erased = api.engine.erase(principal.tenant, id, &principal.actor).await?;
    Ok(Json(json!({ "erased": erased })))
}

pub async fn cancel(
    caller: Caller,
    State(api): State<Api>,
    Path(id): Path<ExecutionId>,
) -> Result<Json<Value>, ApiError> {
    api.authorize(&caller, Permission::ExecutionCancel, format!("execution:{id}")).await?;
    let principal = &caller.principal;
    let cancelled = api.engine.cancel(principal.tenant, id, &principal.actor).await?;
    Ok(Json(json!({ "cancelled": cancelled })))
}

pub async fn replay(
    caller: Caller,
    State(api): State<Api>,
    Path(id): Path<ExecutionId>,
    Json(scope): Json<ReplayScope>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    api.authorize(&caller, Permission::ExecutionReplay, format!("execution:{id}")).await?;
    let principal = &caller.principal;
    let replay = api.engine.replay(principal.tenant, id, &scope, &principal.actor).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": replay }))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Kill {
    motif: String,
}

pub async fn kill(
    caller: Caller,
    api: State<Api>,
    Path(id): Path<ExecutionId>,
    Json(body): Json<Kill>,
) -> Result<Json<Value>, ApiError> {
    stop(caller, api, StopScope::Execution(id), format!("execution:{id}"), body).await
}

pub async fn kill_workflow(
    caller: Caller,
    api: State<Api>,
    Path(id): Path<WorkflowId>,
    Json(body): Json<Kill>,
) -> Result<Json<Value>, ApiError> {
    stop(caller, api, StopScope::Workflow(id), format!("workflow:{id}"), body).await
}

pub async fn kill_tenant(
    caller: Caller,
    api: State<Api>,
    Json(body): Json<Kill>,
) -> Result<Json<Value>, ApiError> {
    stop(caller, api, StopScope::Tenant, "execution:*".into(), body).await
}

/// `LIFE-016`: one permission for every scope and every interface.
async fn stop(
    caller: Caller,
    State(api): State<Api>,
    scope: StopScope,
    resource: String,
    body: Kill,
) -> Result<Json<Value>, ApiError> {
    api.authorize(&caller, Permission::ExecutionKill, resource).await?;
    let principal = &caller.principal;
    let killed = api.engine.kill(principal.tenant, scope, &principal.actor, &body.motif).await?;
    if let (StopScope::Execution(id), true) = (scope, killed.is_empty()) {
        // Tells an unknown execution from one that has already ended.
        api.engine.execution(principal.tenant, id).await?;
    }
    Ok(Json(json!({ "killed": killed })))
}
