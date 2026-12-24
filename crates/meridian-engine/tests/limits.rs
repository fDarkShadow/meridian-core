#![allow(clippy::unwrap_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

mod common;

use common::*;
use meridian_engine::{Claim, EngineError, StartRequest};
use serde_json::json;

async fn limited(column: &str, value: i32) -> World {
    let world = World::new().await;
    let change = format!("UPDATE tenants SET {column} = $1 WHERE id = $2");
    let change = sqlx::query(sqlx::AssertSqlSafe(change)).bind(value).bind(world.tenant.0);
    change.execute(&world.admin).await.unwrap();
    world
}

/// DET-008
#[tokio::test]
async fn a_tenant_starts_a_limited_number_of_executions() {
    let world = limited("max_executions_per_day", 2).await;
    let workflow_id = world.deploy(&single(task(json!({})))).await;
    let input = json!({});
    let start = || {
        let actor = &world.actor;
        let request =
            StartRequest { workflow_id, version: None, input: &input, actor, trace_id: None };
        world.engine.start(world.tenant, request)
    };
    // At the same time, so that each one could believe it is the last allowed one.
    let results = tokio::join!(start(), start(), start(), start());
    let results = [results.0, results.1, results.2, results.3];
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 2);
    let refused = |r: &Result<_, _>| matches!(r, Err(EngineError::LimitReached(_)));
    assert_eq!(results.iter().filter(|r| refused(r)).count(), 2);
    let yesterday = "UPDATE executions SET created_at = now() - interval '25 hours'";
    sqlx::query(yesterday).execute(&world.admin).await.unwrap();
    start().await.unwrap();
}

/// DET-008
#[tokio::test]
async fn a_tenant_runs_a_limited_number_of_nodes() {
    let world = limited("max_running_nodes", 2).await;
    let workflow = world.deploy(&single(task(json!({})))).await;
    for _ in 0..4 {
        world.start_deployed(workflow, json!({})).await;
    }
    let dispatches = world.dispatches().await;
    let claims = tokio::join!(
        world.engine.claim(&dispatches[0], WORKER),
        world.engine.claim(&dispatches[1], WORKER),
        world.engine.claim(&dispatches[2], WORKER),
        world.engine.claim(&dispatches[3], WORKER),
    );
    let claims = [claims.0, claims.1, claims.2, claims.3].map(Result::unwrap);
    assert_eq!(claims.iter().filter(|c| matches!(c, Claim::Run(_))).count(), 2);
    let later = claims.iter().position(|c| *c == Claim::Later).unwrap();
    let running = claims.iter().find_map(|c| match c {
        Claim::Run(assignment) => Some(assignment.key.clone()),
        _ => None,
    });
    world.complete(&running.unwrap(), ok(json!(1))).await;
    world.claim(&dispatches[later]).await;
}

/// DET-008
#[tokio::test]
async fn a_tenant_gets_short_maps_and_short_executions() {
    let world = limited("max_map_items", 2).await;
    let map = json!({"Type": "Map", "Items": "input", "ItemProcessor": single(task(json!({}))),
                     "End": true});
    let allowed = world.start(&single(map.clone()), json!([1, 2])).await;
    let refused = world.start(&single(map), json!([1, 2, 3])).await;
    assert_eq!(world.status(allowed).await, "running");
    assert_eq!(world.status(refused).await, "failed");

    let world = limited("max_execution_seconds", 60).await;
    let id = world.start(&single(task(json!({}))), json!({})).await;
    let short: bool = sqlx::query_scalar(
        "SELECT deadline <= created_at + interval '60 s' FROM executions WHERE id = $1",
    )
    .bind(id.0)
    .fetch_one(&world.admin)
    .await
    .unwrap();
    assert!(short);
}

#[tokio::test]
async fn a_tenant_cannot_raise_its_own_limits() {
    let world = limited("max_running_nodes", 2).await;
    let mut tx = world.engine.db().tenant(world.tenant).await.unwrap();
    let raise = sqlx::query("UPDATE tenants SET max_running_nodes = NULL").execute(&mut *tx).await;
    assert!(raise.unwrap_err().to_string().contains("permission denied"));
}
