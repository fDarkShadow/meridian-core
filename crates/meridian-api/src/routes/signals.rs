// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use axum::extract::{Query, State};
use axum::response::IntoResponse;
use axum::Json;
use meridian_auth::Permission;
use meridian_engine::{Question, SignalRow, Signaled};
use meridian_types::{ExecutionId, NodeRunKey};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::state::Caller;
use crate::{Api, ApiError};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    execution: Option<ExecutionId>,
}

pub async fn list(
    caller: Caller,
    State(api): State<Api>,
    Query(filter): Query<Filter>,
) -> Result<Json<Vec<SignalRow>>, ApiError> {
    api.authorize(&caller, Permission::ExecutionRead, "signal:*").await?;
    Ok(Json(api.engine.waiting_signals(caller.principal.tenant, filter.execution).await?))
}

/// `LIFE-019`: gives the token that unblocks one wait, to use or to hand to someone.
pub async fn token(
    caller: Caller,
    State(api): State<Api>,
    Json(key): Json<NodeRunKey>,
) -> Result<Json<Value>, ApiError> {
    let resource = format!("execution:{}", key.execution_id);
    api.authorize(&caller, Permission::SignalSend, resource).await?;
    let token = api
        .engine
        .signal_token(caller.principal.tenant, &key)
        .await?
        .ok_or_else(|| ApiError::not_found("a wait for a signal"))?;
    // The answer is the one place where the token leaves.
    #[allow(clippy::disallowed_methods)]
    Ok(Json(json!({ "token": token.expose_secret() })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signal {
    token: String,
    #[serde(default)]
    payload: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Token {
    token: String,
}

/// What the holder of a token is asked.
pub async fn question(
    State(api): State<Api>,
    Json(body): Json<Token>,
) -> Result<Json<Question>, ApiError> {
    let question = api.engine.question(&body.token).await?;
    Ok(Json(question.ok_or_else(|| ApiError::not_found("a wait for this answer"))?))
}

const PAGE_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
                           connect-src 'self'; frame-ancestors 'none'; base-uri 'none'";

/// Where the link of an email leads. The page reads the token from the fragment of the address,
/// which a browser never sends, and answers only when the person presses a button: opening the
/// link, as mail scanners do, changes nothing.
pub async fn page() -> impl IntoResponse {
    let headers = [
        ("content-type", "text/html; charset=utf-8"),
        ("content-security-policy", PAGE_POLICY),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
    ];
    (headers, include_str!("../../assets/answer.html"))
}

pub async fn script() -> impl IntoResponse {
    let content = include_str!("../../assets/answer.js");
    ([("content-type", "text/javascript; charset=utf-8")], content)
}

pub async fn style() -> impl IntoResponse {
    let content = include_str!("../../assets/answer.css");
    ([("content-type", "text/css; charset=utf-8")], content)
}

/// The token is the authorization: whoever holds it can answer, without an account.
pub async fn send(
    State(api): State<Api>,
    Json(body): Json<Signal>,
) -> Result<Json<Value>, ApiError> {
    let signaled = api.engine.signal(&body.token, body.payload).await?;
    Ok(Json(json!({ "accepted": signaled == Signaled::Accepted })))
}
