// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use meridian_auth::Permission;
use meridian_secrets::{Auth, Connection, EgressScope, NewConnection};
use meridian_types::Secret;
use serde::Deserialize;

use crate::state::Caller;
use crate::{Api, ApiError};

/// Never the secret, nor its reference.
pub async fn list(
    caller: Caller,
    State(api): State<Api>,
) -> Result<Json<Vec<Connection>>, ApiError> {
    api.authorize(&caller, Permission::ConnectionRead, "connection:*").await?;
    Ok(Json(api.connections.list(caller.principal.tenant).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Put {
    auth: Auth,
    egress_scope: Vec<String>,
    /// Left out, the current secret stays.
    secret: Option<String>,
}

pub async fn put(
    caller: Caller,
    State(api): State<Api>,
    Path(name): Path<String>,
    Json(body): Json<Put>,
) -> Result<Json<Connection>, ApiError> {
    api.authorize(&caller, Permission::ConnectionWrite, format!("connection:{name}")).await?;
    let new = NewConnection {
        name,
        auth: body.auth,
        egress_scope: EgressScope::new(body.egress_scope)?,
        secret: body.secret.map(|secret| Secret::new(secret.into_bytes())),
    };
    let principal = &caller.principal;
    Ok(Json(api.connections.put(principal.tenant, new, &principal.actor).await?))
}

pub async fn delete(
    caller: Caller,
    State(api): State<Api>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    api.authorize(&caller, Permission::ConnectionWrite, format!("connection:{name}")).await?;
    let principal = &caller.principal;
    match api.connections.delete(principal.tenant, &name, &principal.actor).await? {
        true => Ok(StatusCode::NO_CONTENT),
        false => Err(ApiError::not_found(format!("connection {name}"))),
    }
}
