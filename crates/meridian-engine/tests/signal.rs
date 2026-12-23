#![allow(clippy::unwrap_used, clippy::disallowed_methods)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

mod common;

use std::time::Duration;

use common::*;
use meridian_engine::{Engine, EngineConfig, Reconciler, Signaled};
use meridian_types::ExecutionId;
use serde_json::{json, Value};

fn approval() -> Value {
    json!({"StartAt": "Ask", "States": {
        "Ask": {"Type": "Wait", "End": true, "ResultPath": "answer",
                "ResultSelector": {"ok.$": "result.approved"},
                "Signal": {"TimeoutSeconds": 3600, "PayloadShape": {
                    "type": "object", "required": ["approved"],
                    "properties": {"approved": {"type": "boolean"}}}},
                "Catch": [{"ErrorEquals": ["States.Timeout"], "Next": "Late", "ResultPath": "why"}]},
        "Late": {"Type": "Succeed", "OutputPath": "output.why.Error"}
    }})
}

async fn token(world: &World, id: ExecutionId) -> String {
    let key = world.engine_key(id, "Ask", 1);
    let token = world.engine.signal_token(world.tenant, &key).await.unwrap().unwrap();
    token.expose_secret().clone()
}

/// LIFE-020, LIFE-022, LIFE-025
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signal_is_consumed_once_and_its_payload_is_shaped() {
    let world = World::new().await;
    let id = world.start(&approval(), json!({"order": 7})).await;
    let first = token(&world, id).await;
    assert_eq!(first, token(&world, id).await, "recomputed, not stored");

    let refused = world.engine.signal(&first, json!({"approved": "yes"})).await;
    assert!(refused.unwrap_err().to_string().contains("/approved"));

    let send = || world.engine.signal(&first, json!({"approved": true, "noise": 1}));
    let (a, b) = tokio::join!(send(), send());
    let mut results = [a.unwrap() == Signaled::Accepted, b.unwrap() == Signaled::Accepted];
    results.sort_unstable();
    assert_eq!(results, [false, true]);
    assert_eq!(send().await.unwrap(), Signaled::NotWaiting);
    assert_eq!(world.output(id).await, json!({"order": 7, "answer": {"ok": true}}));
}

/// LIFE-019
#[tokio::test]
async fn a_token_opens_one_wait_only() {
    let world = World::new().await;
    let a = world.start(&approval(), json!({})).await;
    let b = world.start(&approval(), json!({})).await;
    let (token_a, token_b) = (token(&world, a).await, token(&world, b).await);
    let (body, _) = token_b.split_once('.').unwrap();
    let (_, signature) = token_a.split_once('.').unwrap();
    for forged in [format!("{body}.{signature}"), format!("{token_a}A"), String::new()] {
        assert!(world.engine.signal(&forged, json!({"approved": true})).await.is_err());
    }
    world.engine.signal(&token_a, json!({"approved": true})).await.unwrap();
    assert_eq!(world.status(a).await, "done");
    assert_eq!(world.status(b).await, "running");
}

/// LIFE-021
#[tokio::test]
async fn an_expired_wait_goes_to_catch() {
    let world = World::new().await;
    let id = world.start(&approval(), json!({})).await;
    let token = token(&world, id).await;
    let expire =
        "UPDATE signals SET wait_deadline = now() - interval '1 s' WHERE execution_id = $1";
    world.sql(expire, id).await;
    let answer = world.engine.signal(&token, json!({"approved": true})).await.unwrap();
    assert_eq!(answer, Signaled::NotWaiting);
    let reconciler = Reconciler::new(world.engine.clone(), Duration::from_secs(60));
    assert_eq!(reconciler.sweep().await.unwrap().expired_signals, 1);
    assert_eq!(world.output(id).await, json!("States.Timeout"));
}

/// LIFE-023
#[tokio::test]
async fn keys_rotate_without_breaking_the_tokens_in_flight() {
    let world = World::new().await;
    let id = world.start(&approval(), json!({})).await;
    let old = token(&world, id).await;
    let rotated = |ids: &[&str]| {
        let config = EngineConfig::new(signal_keys(ids));
        Engine::new(world.engine.db().clone(), world.engine.payloads().clone(), config)
    };
    let answer = json!({"approved": true});
    assert!(rotated(&["k3", "k2"]).signal(&old, answer.clone()).await.is_err(), "k1 is retired");
    let accepted = rotated(&["k2", "k1"]).signal(&old, answer).await.unwrap();
    assert_eq!(accepted, Signaled::Accepted);
}

#[tokio::test]
async fn a_killed_execution_ignores_its_signals() {
    let world = World::new().await;
    let id = world.start(&approval(), json!({})).await;
    let token = token(&world, id).await;
    let scope = meridian_engine::StopScope::Execution(id);
    world.engine.kill(world.tenant, scope, &world.actor, "test").await.unwrap();
    let answer = world.engine.signal(&token, json!({"approved": true})).await.unwrap();
    assert_eq!(answer, Signaled::NotWaiting);
}
