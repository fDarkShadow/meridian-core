// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{header, StatusCode};
use meridian_auth::{Authenticator, Permission, Principal, Roles};
use meridian_bus::Bus;
use meridian_engine::{record_audit, AuditEntry, AuditResult, Engine};
use meridian_runtime::Runtime;
use meridian_secrets::Connections;
use meridian_triggers::Triggers;

use crate::ApiError;

#[derive(Clone)]
pub struct Api {
    pub engine: Engine,
    pub bus: Bus,
    pub authenticator: Authenticator,
    pub roles: Roles,
    pub connections: Connections,
    pub triggers: Triggers,
    pub runtime: Runtime,
}

impl Api {
    /// Refuses, and leaves a trace of it, unless the caller has the permission.
    pub(crate) async fn authorize(
        &self,
        caller: &Caller,
        permission: Permission,
        resource: impl Into<String>,
    ) -> Result<(), ApiError> {
        let principal = &caller.principal;
        if principal.may(permission) {
            return Ok(());
        }
        let entry = AuditEntry {
            actor: &principal.actor,
            action: permission.as_str(),
            resource: resource.into(),
            result: AuditResult::Denied,
            motif: Some("missing permission"),
            trace_id: caller.trace_id.as_deref(),
        };
        let mut tx = self.engine.db().tenant(principal.tenant).await?;
        record_audit(&mut tx, principal.tenant, entry).await?;
        tx.commit().await.map_err(meridian_engine::EngineError::from)?;
        Err(ApiError::new(StatusCode::FORBIDDEN, format!("`{permission}` is needed")))
    }
}

/// A browser cannot add a header to a websocket: the token then follows this protocol name.
pub(crate) const WEBSOCKET_PROTOCOL: &str = "meridian.v1";

fn bearer_token(parts: &Parts) -> Option<&str> {
    let header = |name| parts.headers.get(name).and_then(|value| value.to_str().ok());
    header(header::AUTHORIZATION).and_then(|value| value.strip_prefix("Bearer ")).or_else(|| {
        header(header::SEC_WEBSOCKET_PROTOCOL)?.strip_prefix(WEBSOCKET_PROTOCOL)?.strip_prefix(", ")
    })
}

/// The authenticated caller of a request.
pub(crate) struct Caller {
    pub principal: Principal,
    pub trace_id: Option<String>,
}

impl FromRequestParts<Api> for Caller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, api: &Api) -> Result<Self, ApiError> {
        let token = bearer_token(parts)
            .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "a bearer token is needed"))?;
        let principal = api.authenticator.authenticate(token).await?;
        let trace_id = parts
            .headers
            .get("traceparent")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split('-').nth(1))
            .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_string);
        Ok(Self { principal, trace_id })
    }
}
