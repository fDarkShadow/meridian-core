// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

mod connections;
mod events;
mod executions;
mod signals;
mod tenant;
mod triggers;
mod workflows;

use std::time::Duration;

use axum::extract::DefaultBodyLimit;
use axum::http::StatusCode;
use axum::middleware::from_fn;
use axum::routing::{get, post, put};
use axum::Router;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

use crate::access::log_refusals;
use crate::Api;

const MAX_BODY_BYTES: usize = 4 << 20;
const MAX_HOOK_BYTES: usize = 1 << 20;
const MAX_NODE_BYTES: usize = 64 << 20;
const TIMEOUT: Duration = Duration::from_secs(30);

pub fn router(api: Api) -> Router {
    let v1 = Router::new()
        .route("/workflows", get(workflows::list))
        .route("/workflows/validate", post(workflows::validate))
        .route("/workflows/{id}", get(workflows::get).put(workflows::deploy))
        .route("/workflows/{id}/current-version", put(workflows::set_current_version))
        .route("/workflows/{id}/executions", post(executions::start))
        .route("/workflows/{id}/kill", post(executions::kill_workflow))
        .route("/definitions/{hash}", get(workflows::definition))
        .route("/node-types", get(workflows::node_types))
        .route(
            "/node-types/{name}/{version}",
            put(workflows::publish_node_type).layer(DefaultBodyLimit::max(MAX_NODE_BYTES)),
        )
        .route("/executions", get(executions::list))
        .route("/executions/kill", post(executions::kill_tenant))
        .route("/executions/{id}", get(executions::get))
        .route("/executions/{id}/runs", get(executions::runs))
        .route("/executions/{id}/payloads", get(executions::payloads).delete(executions::erase))
        .route("/executions/{id}/events", get(events::execution))
        .route("/events", get(events::tenant))
        .route("/executions/{id}/cancel", post(executions::cancel))
        .route("/executions/{id}/kill", post(executions::kill))
        .route("/executions/{id}/replay", post(executions::replay))
        .route("/signals", get(signals::list).post(signals::send))
        .route("/signals/token", post(signals::token))
        .route("/signals/question", post(signals::question))
        .route("/connections", get(connections::list))
        .route("/connections/{name}", put(connections::put).delete(connections::delete))
        .route("/triggers", get(triggers::list))
        .route("/triggers/{name}", put(triggers::put).delete(triggers::delete))
        .route("/triggers/{name}/events", get(triggers::events))
        .route(
            "/hooks/{tenant}/{id}",
            post(triggers::receive).layer(DefaultBodyLimit::max(MAX_HOOK_BYTES)),
        )
        .route("/audit", get(tenant::audit))
        .route("/audit/verify", get(tenant::verify_audit))
        .route("/roles", get(tenant::roles))
        .route("/roles/{role}", put(tenant::set_role))
        .route("/settings", get(tenant::settings).put(tenant::set_settings))
        .route("/me", get(tenant::me));
    Router::new()
        .nest("/v1", v1)
        .route("/answer", get(signals::page))
        .route("/answer/page.js", get(signals::script))
        .route("/answer/page.css", get(signals::style))
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(tenant::ready))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(TimeoutLayer::with_status_code(StatusCode::REQUEST_TIMEOUT, TIMEOUT))
        .layer(CatchPanicLayer::new())
        .layer(from_fn(log_refusals))
        .layer(TraceLayer::new_for_http())
        .with_state(api)
}
