#![allow(clippy::unwrap_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

mod common;

use common::*;
use meridian_engine::{Claim, Recorded};
use serde_json::json;

#[tokio::test]
async fn a_workflow_runs_to_its_output() {
    let world = World::new().await;
    let id = world
        .start(
            &json!({"StartAt": "Price", "States": {
                "Price": task(json!({
                    "Parameters": {"id.$": "input.id"},
                    "ResultSelector": {"amount.$": "result.cents / 100"},
                    "ResultPath": "price",
                    "Next": "Decide"
                })),
                "Decide": {"Type": "Choice",
                    "Choices": [{"Condition": "input.price.amount > 10", "Next": "Expensive"}],
                    "Default": "Cheap"},
                "Expensive": {"Type": "Pass", "Parameters": {"big": true, "id.$": "input.id"}, "End": true},
                "Cheap": {"Type": "Succeed"}
            }}),
            json!({"id": 7}),
        )
        .await;
    let ran = world
        .drain(|a| {
            assert_eq!(a.input, json!({"id": 7}));
            ok(json!({"cents": 1500}))
        })
        .await;
    assert_eq!(ran, 1);
    assert_eq!(world.status(id).await, "done");
    assert_eq!(world.output(id).await, json!({"big": true, "id": 7}));
    assert_eq!(world.runs(id).await, ["Decide/0/1=done", "Expensive/0/1=done", "Price/0/1=done"]);
}

/// INV-004, INV-005, LIFE-001
#[tokio::test]
async fn a_message_delivered_twice_runs_once() {
    let world = World::new().await;
    let id = world.start(&single(task(json!({}))), json!({})).await;
    let dispatch = world.dispatches().await.remove(0);
    let assignment = world.claim(&dispatch).await;

    let while_running = world.engine.claim(&dispatch, "worker-2").await.unwrap();
    assert_eq!(while_running, Claim::Discard("already running"));

    assert_eq!(world.complete(&assignment.key, ok(json!(1))).await, Recorded::Yes);
    // The worker dies here, before it acknowledges: the bus delivers the message again.
    let redelivered = world.engine.claim(&dispatch, "worker-2").await.unwrap();
    assert_eq!(redelivered, Claim::Discard("the execution is ending"));
    assert_eq!(world.complete(&assignment.key, ok(json!(2))).await, Recorded::Stale);
    assert_eq!(world.output(id).await, json!(1));
}

/// INV-003: a crash in the middle of a node leaves no trace of a result, and the crash between
/// two nodes loses nothing.
#[tokio::test]
async fn state_is_consistent_between_nodes() {
    let world = World::new().await;
    let id = world
        .start(
            &json!({"StartAt": "A", "States": {
                "A": task(json!({"Next": "B"})), "B": task(json!({}))
            }}),
            json!(0),
        )
        .await;
    let a = world.dispatches().await.remove(0);
    world.claim(&a).await;
    assert_eq!(world.runs(id).await, ["A/0/1=running"]);
    assert!(world.dispatches().await.is_empty());

    world.complete(&a.key, ok(json!("from A"))).await;
    assert_eq!(world.runs(id).await, ["A/0/1=done", "B/0/1=pending"]);
    let b = world.dispatches().await.remove(0);
    let stale = world.engine.claim(&a, WORKER).await.unwrap();
    assert_eq!(stale, Claim::Discard("already terminal"));
    assert_eq!(world.claim(&b).await.input, json!("from A"));
}

/// OBS-003, OBS-004: the state, its audit entry and its message commit together.
#[tokio::test]
async fn an_aborted_transition_leaves_nothing_behind() {
    let world = World::new().await;
    let id = world.start(&single(task(json!({}))), json!({})).await;
    let dispatch = world.dispatches().await.remove(0);
    world.claim(&dispatch).await;
    let audited = "SELECT count(*) FROM audit_log WHERE resource = 'execution:' || $1::text";
    assert_eq!(world.count(audited, id).await, 1);

    sqlx::query("ALTER TABLE audit_log ADD CONSTRAINT crash CHECK (action <> 'execution:finish')")
        .execute(&world.admin)
        .await
        .unwrap();
    let result = world.engine.complete(world.tenant, &dispatch.key, WORKER, ok(json!(1))).await;
    assert!(result.is_err());
    assert_eq!(world.status(id).await, "running");
    assert_eq!(world.runs(id).await, ["S/0/1=running"]);
    let finished = "SELECT count(*) FROM outbox
                    WHERE payload ->> 'event' = 'execution.done' AND $1::uuid IS NOT NULL";
    assert_eq!(world.count(finished, id).await, 0);

    sqlx::query("ALTER TABLE audit_log DROP CONSTRAINT crash").execute(&world.admin).await.unwrap();
    assert_eq!(world.complete(&dispatch.key, ok(json!(1))).await, Recorded::Yes);
    assert_eq!(world.count(audited, id).await, 2);
    assert_eq!(world.count(finished, id).await, 1);
}

#[tokio::test]
async fn retry_then_catch() {
    let world = World::new().await;
    let id = world
        .start(
            &json!({"StartAt": "S", "States": {
                "S": task(json!({
                    "Retry": [{"ErrorEquals": ["Flaky"], "MaxAttempts": 1}],
                    "Catch": [{"ErrorEquals": ["States.ALL"], "Next": "Rescue", "ResultPath": "failure"}]
                })),
                "Rescue": {"Type": "Succeed"}
            }}),
            json!({"order": 1}),
        )
        .await;
    world.drain(|_| fail("Flaky")).await;
    assert_eq!(world.runs(id).await, ["S/0/1=failed", "S/0/2=pending"]);

    let retry = world.dispatches().await;
    assert!(retry.is_empty(), "the retry waits for its backoff");
    world.sql("UPDATE node_runs SET ready_at = now() WHERE execution_id = $1", id).await;
    let key = world.engine_key(id, "S", 2);
    let dispatch = meridian_engine::Dispatch { tenant_id: world.tenant, key: key.clone() };
    world.claim(&dispatch).await;
    world.complete(&key, fail("Flaky")).await;
    assert_eq!(
        world.runs(id).await,
        ["Rescue/0/1=done", "S/0/1=failed", "S/0/2=failed"],
        "one retry only"
    );
    assert_eq!(
        world.output(id).await,
        json!({"order": 1, "failure": {"Error": "Flaky", "Cause": "it broke"}})
    );
}

#[tokio::test]
async fn an_uncaught_failure_fails_the_execution() {
    let world = World::new().await;
    let id = world.start(&single(task(json!({}))), json!({})).await;
    world.drain(|_| fail("Boom")).await;
    assert_eq!(world.status(id).await, "failed");
    assert_eq!(world.error(id).await["error"], "Boom");

    let bad_input = single(task(json!({"Parameters": {"x.$": "input.missing"}})));
    let id = world.start(&bad_input, json!({})).await;
    let dispatch = world.dispatches().await.remove(0);
    let claim = world.engine.claim(&dispatch, WORKER).await.unwrap();
    assert_eq!(claim, Claim::Discard("its input could not be computed"));
    assert_eq!(world.status(id).await, "failed");
    assert_eq!(world.error(id).await["error"], "States.Runtime");
}

/// EXE-008, DAT-005: an execution keeps the version it started with.
#[tokio::test]
async fn an_execution_is_pinned_to_its_version() {
    let world = World::new().await;
    let two_steps = json!({"StartAt": "A", "States": {
        "A": task(json!({"Next": "B"})),
        "B": {"Type": "Pass", "Result": "old", "End": true}
    }});
    let id = world.start(&two_steps, json!({})).await;
    let mut changed = two_steps.clone();
    changed["States"]["B"]["Result"] = json!("new");
    world.deploy(&changed).await;
    world.drain(|_| ok(json!(null))).await;
    assert_eq!(world.output(id).await, json!("old"));

    let workflow = world.deploy(&changed).await;
    let id = world.start_deployed(workflow, json!({})).await;
    world.drain(|_| ok(json!(null))).await;
    assert_eq!(world.output(id).await, json!("new"));
    world.engine.set_current_version(world.tenant, workflow, 1, &world.actor).await.unwrap();
    let id = world.start_deployed(workflow, json!({})).await;
    world.drain(|_| ok(json!(null))).await;
    assert_eq!(world.output(id).await, json!("old"));
}

#[tokio::test]
async fn a_loop_keeps_one_row_per_visit() {
    let world = World::new().await;
    let id = world
        .start(
            &json!({"StartAt": "Poll", "States": {
                "Poll": task(json!({"Next": "Ready"})),
                "Ready": {"Type": "Choice", "Default": "Poll",
                          "Choices": [{"Condition": "input >= 3", "Next": "Done"}]},
                "Done": {"Type": "Succeed"}
            }}),
            json!(0),
        )
        .await;
    world.drain(|a| ok(json!(a.input.as_i64().unwrap() + 1))).await;
    assert_eq!(world.output(id).await, json!(3));
    assert_eq!(
        world.runs(id).await[1..],
        [
            "Poll/0/1=done",
            "Poll/0/2=done",
            "Poll/0/3=done",
            "Ready/0/1=done",
            "Ready/0/2=done",
            "Ready/0/3=done"
        ]
    );
}

/// DAT-001 at the engine level.
#[tokio::test]
async fn a_tenant_cannot_touch_another_ones_execution() {
    let world = World::new().await;
    world.start(&single(task(json!({}))), json!({})).await;
    let mut dispatch = world.dispatches().await.remove(0);
    dispatch.tenant_id = meridian_types::TenantId::generate();
    let claim = world.engine.claim(&dispatch, WORKER).await.unwrap();
    assert_eq!(claim, Claim::Discard("unknown execution"));
}
