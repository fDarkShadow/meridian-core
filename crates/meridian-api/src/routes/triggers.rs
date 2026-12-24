// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use meridian_auth::Permission;
use meridian_triggers::{Config, EventRow, NewTrigger, Received, Trigger};
use meridian_types::{Secret, TenantId, WorkflowId};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::state::Caller;
use crate::{Api, ApiError};

pub async fn list(caller: Caller, State(api): State<Api>) -> Result<Json<Vec<Trigger>>, ApiError> {
    api.authorize(&caller, Permission::TriggerRead, "trigger:*").await?;
    Ok(Json(api.triggers.list(caller.principal.tenant).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Put {
    workflow_id: WorkflowId,
    config: Config,
    #[serde(default = "enabled")]
    enabled: bool,
    /// Left out, the current secret stays.
    secret: Option<String>,
}

fn enabled() -> bool {
    true
}

pub async fn put(
    caller: Caller,
    State(api): State<Api>,
    Path(name): Path<String>,
    Json(body): Json<Put>,
) -> Result<Json<Trigger>, ApiError> {
    api.authorize(&caller, Permission::TriggerWrite, format!("trigger:{name}")).await?;
    let new = NewTrigger {
        workflow_id: body.workflow_id,
        config: body.config,
        enabled: body.enabled,
        secret: body.secret.map(|secret| Secret::new(secret.into_bytes())),
    };
    let principal = &caller.principal;
    Ok(Json(api.triggers.put(principal.tenant, &name, new, &principal.actor).await?))
}

pub async fn delete(
    caller: Caller,
    State(api): State<Api>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    api.authorize(&caller, Permission::TriggerWrite, format!("trigger:{name}")).await?;
    let principal = &caller.principal;
    match api.triggers.delete(principal.tenant, &name, &principal.actor).await? {
        true => Ok(StatusCode::NO_CONTENT),
        false => Err(ApiError::not_found(format!("trigger {name}"))),
    }
}

pub async fn events(
    caller: Caller,
    State(api): State<Api>,
    Path(name): Path<String>,
) -> Result<Json<Vec<EventRow>>, ApiError> {
    api.authorize(&caller, Permission::TriggerRead, format!("trigger:{name}")).await?;
    Ok(Json(api.triggers.events(caller.principal.tenant, &name).await?))
}

/// The one route that names its tenant in the path: the caller is a provider without a token.
/// Its signature is what it is allowed by, and it can only store an event.
pub async fn receive(
    State(api): State<Api>,
    Path((tenant, id)): Path<(TenantId, Uuid)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let header = |name: &str| Some(headers.get(name)?.to_str().ok()?.to_string());
    let received = api.triggers.receive(tenant, id, header, &body).await?;
    Ok(Json(json!({ "duplicate": received == Received::Duplicate })))
}
