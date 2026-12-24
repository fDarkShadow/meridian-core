// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use meridian_auth::{Permission, Permissions};
use meridian_engine::{AuditRow, TenantSettings};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::state::Caller;
use crate::{Api, ApiError};

pub async fn me(caller: Caller) -> Json<Value> {
    let principal = caller.principal;
    Json(json!({
        "tenant": principal.tenant,
        "actor": principal.actor.to_string(),
        "agent": principal.is_agent(),
        "permissions": principal.permissions,
    }))
}

pub async fn ready(State(api): State<Api>) -> Result<&'static str, ApiError> {
    api.engine.ping().await.map_err(|_| {
        ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "the database does not answer")
    })?;
    Ok("ready")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct After {
    #[serde(default)]
    after: i64,
    #[serde(default = "page")]
    limit: i64,
}

fn page() -> i64 {
    100
}

pub async fn audit(
    caller: Caller,
    State(api): State<Api>,
    Query(query): Query<After>,
) -> Result<Json<Vec<AuditRow>>, ApiError> {
    api.authorize(&caller, Permission::AuditRead, "audit").await?;
    Ok(Json(api.engine.audit_log(caller.principal.tenant, query.after, query.limit).await?))
}

pub async fn verify_audit(caller: Caller, State(api): State<Api>) -> Result<Json<Value>, ApiError> {
    api.authorize(&caller, Permission::AuditRead, "audit").await?;
    let broken = api.engine.first_broken_audit_entry(caller.principal.tenant).await?;
    Ok(Json(json!({ "intact": broken.is_none(), "first_broken_seq": broken })))
}

pub async fn roles(
    caller: Caller,
    State(api): State<Api>,
) -> Result<Json<BTreeMap<String, Vec<String>>>, ApiError> {
    api.authorize(&caller, Permission::TenantRead, "role:*").await?;
    Ok(Json(api.roles.list(caller.principal.tenant).await?))
}

pub async fn set_role(
    caller: Caller,
    State(api): State<Api>,
    Path(role): Path<String>,
    Json(permissions): Json<Permissions>,
) -> Result<StatusCode, ApiError> {
    api.authorize(&caller, Permission::TenantWrite, format!("role:{role}")).await?;
    let principal = &caller.principal;
    api.roles.set(principal.tenant, &role, &permissions, &principal.actor).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn settings(
    caller: Caller,
    State(api): State<Api>,
) -> Result<Json<TenantSettings>, ApiError> {
    api.authorize(&caller, Permission::TenantRead, "settings").await?;
    Ok(Json(api.engine.settings(caller.principal.tenant).await?))
}

pub async fn set_settings(
    caller: Caller,
    State(api): State<Api>,
    Json(settings): Json<TenantSettings>,
) -> Result<StatusCode, ApiError> {
    api.authorize(&caller, Permission::TenantWrite, "settings").await?;
    let principal = &caller.principal;
    api.engine.set_settings(principal.tenant, settings, &principal.actor).await?;
    Ok(StatusCode::NO_CONTENT)
}
