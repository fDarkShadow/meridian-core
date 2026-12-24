#![allow(clippy::unwrap_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

mod common;

use common::*;
use meridian_engine::{EngineError, ReplayScope};
use meridian_types::{Actor, ExecutionId};
use serde_json::{json, Value};

impl World {
    async fn replay(&self, id: ExecutionId, scope: ReplayScope) -> ExecutionId {
        let actor = Actor::User("flo".into());
        self.engine.replay(self.tenant, id, &scope, &actor).await.unwrap()
    }

    /// Everything the original holds, to compare before and after.
    async fn snapshot(&self, id: ExecutionId) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT to_jsonb(e)::text FROM executions e WHERE id = $1
             UNION ALL (SELECT to_jsonb(n)::text FROM node_runs n WHERE execution_id = $1
                        ORDER BY node_id, iteration_index, attempt)
             UNION ALL (SELECT to_jsonb(m)::text FROM map_state m WHERE execution_id = $1
                        ORDER BY node_id)",
        )
        .bind(id.0)
        .fetch_all(&self.admin)
        .await
        .unwrap()
    }

    async fn replay_of(&self, id: ExecutionId) -> Option<uuid::Uuid> {
        sqlx::query_scalar("SELECT replay_of FROM executions WHERE id = $1")
            .bind(id.0)
            .fetch_one(&self.admin)
            .await
            .unwrap()
    }
}

fn chain() -> Value {
    json!({"StartAt": "A", "States": {
        "A": task(json!({"Next": "B", "ResultPath": "a"})),
        "B": task(json!({"Next": "C", "ResultPath": "b"})),
        "C": task(json!({"ResultPath": "c"}))
    }})
}

/// LIFE-028
#[tokio::test]
async fn an_execution_is_replayed_whole_or_from_a_state() {
    let world = World::new().await;
    let id = world.start(&chain(), json!({"order": 7})).await;
    world
        .drain(|a| if a.key.node_id == "B" { fail("Down") } else { ok(json!(a.key.node_id)) })
        .await;
    assert_eq!(world.status(id).await, "failed");
    let before = world.snapshot(id).await;

    let whole = world.replay(id, ReplayScope::Full).await;
    let mut ran = Vec::new();
    world
        .drain(|a| {
            ran.push(a.key.node_id.clone());
            ok(json!("again"))
        })
        .await;
    assert_eq!(ran, ["A", "B", "C"]);
    assert_eq!(world.replay_of(whole).await, Some(id.0));
    let output = json!({"order": 7, "a": "again", "b": "again", "c": "again"});
    assert_eq!(world.output(whole).await, output);

    let rest = world.replay(id, ReplayScope::From { node: "B".into() }).await;
    let mut ran = Vec::new();
    world
        .drain(|a| {
            ran.push((a.key.node_id.clone(), a.input.clone()));
            ok(json!("again"))
        })
        .await;
    assert_eq!(ran[0], ("B".into(), json!({"order": 7, "a": "A"})), "the output of A is reloaded");
    assert_eq!(ran.len(), 2);
    let output = json!({"order": 7, "a": "A", "b": "again", "c": "again"});
    assert_eq!(world.output(rest).await, output);
    assert_eq!(world.snapshot(id).await, before);

    // Replays can be replayed.
    let again = world.replay(rest, ReplayScope::From { node: "C".into() }).await;
    assert_eq!(world.replay_of(again).await, Some(rest.0));
}

/// LIFE-028
#[tokio::test]
async fn only_the_items_that_failed_run_again() {
    let world = World::new().await;
    let each = json!({
        "Type": "Map", "Items": "input.items", "ItemProcessor": single(task(json!({}))),
        "ResultPath": "results", "Next": "Last"
    });
    let definition = json!({"StartAt": "Each", "States": {"Each": each, "Last": task(json!({}))}});
    let id = world.start(&definition, json!({"items": ["a", "b", "c", "d"]})).await;
    let odd = |index: u32| index % 2 == 1;
    world
        .drain(|a| if odd(a.key.iteration_index) { fail("Down") } else { ok(json!("first")) })
        .await;
    assert_eq!(world.status(id).await, "failed");
    let before = world.snapshot(id).await;

    let replay = world.replay(id, ReplayScope::FailedItems).await;
    let mut ran = Vec::new();
    world
        .drain(|a| {
            ran.push((a.key.node_id.clone(), a.key.iteration_index, a.input.clone()));
            ok(if a.key.node_id == "Last" { a.input.clone() } else { json!("second") })
        })
        .await;
    assert_eq!(ran.len(), 3, "{ran:?}");
    assert_eq!(ran[0], ("Each/S".into(), 1, json!("b")));
    assert_eq!(ran[1], ("Each/S".into(), 3, json!("d")));
    let results = json!(["first", "second", "first", "second"]);
    assert_eq!(world.output(replay).await["results"], results);
    assert_eq!(world.snapshot(id).await, before);

    // The replay owns its data.
    world.engine.payloads().purge(world.tenant, id).await.unwrap();
    assert_eq!(world.output(replay).await["results"], results);
}

#[tokio::test]
async fn what_cannot_be_replayed_is_refused() {
    let world = World::new().await;
    let id = world.start(&chain(), json!({})).await;
    let actor = Actor::User("flo".into());
    let replay =
        async |id, scope| world.engine.replay(world.tenant, id, &scope, &actor).await.unwrap_err();
    assert!(matches!(replay(id, ReplayScope::Full).await, EngineError::Conflict(_)), "it runs");
    world.drain(|_| fail("Down")).await;
    let from = |node: &str| ReplayScope::From { node: node.into() };
    assert!(matches!(replay(id, from("C")).await, EngineError::Invalid(_)), "never reached");
    assert!(matches!(replay(id, from("A/B")).await, EngineError::Invalid(_)));
    assert!(matches!(replay(id, ReplayScope::FailedItems).await, EngineError::Invalid(_)));
    let unknown = ExecutionId::generate();
    assert!(matches!(replay(unknown, ReplayScope::Full).await, EngineError::NotFound(_)));
    world.sql("UPDATE executions SET payloads_purged_at = now() WHERE id = $1", id).await;
    assert!(matches!(replay(id, ReplayScope::Full).await, EngineError::Conflict(_)), "purged");
}
