// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::Json;
use base64::prelude::{Engine as _, BASE64_STANDARD};
use meridian_auth::Permission;
use meridian_engine::{NodeTypeRow, VersionRow, WorkflowRow};
use meridian_ir::{Format, PayloadSchema};
use meridian_types::WorkflowId;
use meridian_worker::Manifest;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::state::Caller;
use crate::{Api, ApiError};

type Answer<T> = Result<Json<T>, ApiError>;

pub async fn list(caller: Caller, State(api): State<Api>) -> Answer<Vec<WorkflowRow>> {
    api.authorize(&caller, Permission::WorkflowRead, "workflow:*").await?;
    Ok(Json(api.engine.workflows(caller.principal.tenant).await?))
}

#[derive(Serialize)]
pub struct WorkflowDetails {
    #[serde(flatten)]
    workflow: WorkflowRow,
    versions: Vec<VersionRow>,
}

pub async fn get(
    caller: Caller,
    State(api): State<Api>,
    Path(id): Path<WorkflowId>,
) -> Answer<WorkflowDetails> {
    api.authorize(&caller, Permission::WorkflowRead, format!("workflow:{id}")).await?;
    let tenant = caller.principal.tenant;
    let workflow = api.engine.workflow(tenant, id).await?;
    Ok(Json(WorkflowDetails { workflow, versions: api.engine.versions(tenant, id).await? }))
}

fn format(headers: &HeaderMap) -> Format {
    let kind = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
    match kind.contains("yaml") {
        true => Format::Yaml,
        false => Format::Json,
    }
}

/// Compiles and stores nothing.
pub async fn validate(
    caller: Caller,
    State(api): State<Api>,
    headers: HeaderMap,
    source: String,
) -> Answer<Value> {
    api.authorize(&caller, Permission::WorkflowRead, "workflow:*").await?;
    let tenant = caller.principal.tenant;
    let compiled = api.engine.validate(tenant, &source, format(&headers)).await?;
    Ok(Json(json!({ "ir_hash": compiled.hash, "ir": compiled.ir })))
}

/// The path holds the name here, since the first deployment creates the workflow.
pub async fn deploy(
    caller: Caller,
    State(api): State<Api>,
    Path(name): Path<String>,
    headers: HeaderMap,
    source: String,
) -> Answer<Value> {
    api.authorize(&caller, Permission::WorkflowWrite, format!("workflow:{name}")).await?;
    if name.trim().is_empty() || name.len() > 200 {
        return Err(ApiError::invalid("the name of the workflow is empty or too long"));
    }
    let principal = &caller.principal;
    let deployed = api
        .engine
        .deploy(principal.tenant, &name, &source, format(&headers), &principal.actor)
        .await?;
    Ok(Json(json!({
        "id": deployed.workflow_id, "version": deployed.version, "ir_hash": deployed.ir_hash
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CurrentVersion {
    version: i32,
}

pub async fn set_current_version(
    caller: Caller,
    State(api): State<Api>,
    Path(id): Path<WorkflowId>,
    Json(body): Json<CurrentVersion>,
) -> Result<StatusCode, ApiError> {
    api.authorize(&caller, Permission::WorkflowWrite, format!("workflow:{id}")).await?;
    let principal = &caller.principal;
    api.engine.set_current_version(principal.tenant, id, body.version, &principal.actor).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn definition(
    caller: Caller,
    State(api): State<Api>,
    Path(hash): Path<String>,
) -> Answer<Value> {
    api.authorize(&caller, Permission::WorkflowRead, format!("definition:{hash}")).await?;
    let ir = api.engine.ir_by_hash(caller.principal.tenant, &hash).await?;
    Ok(Json(json!(*ir)))
}

pub async fn node_types(caller: Caller, State(api): State<Api>) -> Answer<Vec<NodeTypeRow>> {
    api.authorize(&caller, Permission::ModuleRead, "node-type:*").await?;
    Ok(Json(api.engine.node_types(caller.principal.tenant).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewNodeType {
    manifest: Value,
    /// The component, in base64.
    component: String,
}

/// A node type that cannot load is refused here rather than at its first run.
pub async fn publish_node_type(
    caller: Caller,
    State(api): State<Api>,
    Path((name, version)): Path<(String, String)>,
    Json(body): Json<NewNodeType>,
) -> Answer<Value> {
    let id = format!("node-type:{name}@{version}");
    api.authorize(&caller, Permission::ModuleWrite, id).await?;
    let manifest = Manifest::parse(&body.manifest)?;
    PayloadSchema::new(&manifest.output_schema)
        .map_err(|e| ApiError::invalid(format!("output_schema: {e}")))?;
    let component = BASE64_STANDARD
        .decode(body.component)
        .map_err(|_| ApiError::invalid("`component` is not base64"))?;
    let (runtime, granted) = (api.runtime.clone(), manifest.capabilities);
    let component =
        tokio::task::spawn_blocking(move || runtime.load(&component, &granted).map(|_| component))
            .await
            .map_err(|_| ApiError::invalid("the node cannot be compiled"))?
            .map_err(|e| ApiError::invalid(e.to_string()))?;
    let principal = &caller.principal;
    let hash = api
        .engine
        .publish_module(
            principal.tenant,
            (&name, &version),
            component,
            &body.manifest,
            &principal.actor,
        )
        .await?;
    Ok(Json(json!({ "hash": hash })))
}
