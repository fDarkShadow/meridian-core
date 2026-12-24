// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use axum::extract::{Path, State, WebSocketUpgrade};
use axum::response::Response;
use futures::StreamExt;
use meridian_auth::Permission;
use meridian_bus::Bus;
use meridian_types::{ExecutionId, TenantId};
use tracing::debug;

use crate::state::{Caller, WEBSOCKET_PROTOCOL};
use crate::{Api, ApiError};

const PING: Duration = Duration::from_secs(20);
/// The rights of the caller are read again when it reconnects.
const MAX_AGE: Duration = Duration::from_secs(900);

/// `OBS-007`: what happens from now on. The history is in `/executions/{id}/runs`.
pub async fn execution(
    caller: Caller,
    State(api): State<Api>,
    Path(id): Path<ExecutionId>,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    api.authorize(&caller, Permission::ExecutionRead, format!("execution:{id}")).await?;
    api.engine.execution(caller.principal.tenant, id).await?;
    Ok(tail(upgrade, api.bus, caller.principal.tenant, Some(id)))
}

pub async fn tenant(
    caller: Caller,
    State(api): State<Api>,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    api.authorize(&caller, Permission::ExecutionRead, "execution:*").await?;
    Ok(tail(upgrade, api.bus, caller.principal.tenant, None))
}

fn tail(
    upgrade: WebSocketUpgrade,
    bus: Bus,
    tenant: TenantId,
    execution: Option<ExecutionId>,
) -> Response {
    upgrade.max_message_size(1024).protocols([WEBSOCKET_PROTOCOL]).on_upgrade(
        move |socket| async move {
            let forward = forward(socket, bus, tenant, execution);
            let _ = tokio::time::timeout(MAX_AGE, forward).await;
        },
    )
}

async fn forward(
    mut socket: WebSocket,
    bus: Bus,
    tenant: TenantId,
    execution: Option<ExecutionId>,
) {
    let mut events = match bus.events(tenant, execution).await {
        Ok(events) => events,
        Err(e) => return debug!(error = %e, "no live events"),
    };
    // Tells the client that nothing is missed from here.
    if socket.send(Message::text(r#"{"type":"ready"}"#)).await.is_err() {
        return;
    }
    let mut ping = tokio::time::interval(PING);
    loop {
        let message = tokio::select! {
            event = events.next() => match event.map(|event| serde_json::to_string(&event)) {
                Some(Ok(event)) => Message::text(event),
                _ => return,
            },
            _ = ping.tick() => Message::Ping(Default::default()),
            received = socket.recv() => match received {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => continue,
            },
        };
        if socket.send(message).await.is_err() {
            return;
        }
    }
}
