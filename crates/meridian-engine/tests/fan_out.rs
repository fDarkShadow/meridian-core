#![allow(clippy::unwrap_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

mod common;

use common::*;
use serde_json::{json, Value};

fn map(extra: Value) -> Value {
    single(merge(
        json!({"Type": "Map", "Items": "input.items", "ItemProcessor": single(task(json!({}))), "End": true}),
        extra,
    ))
}

fn parallel(branches: &[Value], extra: Value) -> Value {
    single(merge(json!({"Type": "Parallel", "Branches": branches, "End": true}), extra))
}

/// LIFE-009
#[tokio::test]
async fn a_map_runs_and_retries_each_item_on_its_own() {
    let world = World::new().await;
    let id = world
        .start(
            &map(json!({
                "ItemSelector": {"n.$": "item.value", "i.$": "item.index", "k.$": "input.k"},
                "ItemProcessor": single(task(json!({"Retry": [{"ErrorEquals": ["States.ALL"]}]}))),
                "ResultPath": "results"
            })),
            json!({"items": [10, 20, 30], "k": "x"}),
        )
        .await;
    world
        .drain(|a| {
            let i = a.key.iteration_index;
            assert_eq!(a.input, json!({"n": (i + 1) * 10, "i": i, "k": "x"}));
            if i == 1 {
                fail("Flaky")
            } else {
                ok(json!(i))
            }
        })
        .await;
    assert_eq!(
        world.runs(id).await,
        [
            "S/0/1=done",
            "S/1/1=pending",
            "S/2/1=done",
            "S/S/0/1=done",
            "S/S/1/1=failed",
            "S/S/1/2=pending",
            "S/S/2/1=done"
        ]
    );
    world.sql("UPDATE node_runs SET ready_at = now() WHERE execution_id = $1", id).await;
    let key = world.engine_key(id, "S/S", 2);
    let key = meridian_types::NodeRunKey { iteration_index: 1, ..key };
    world.claim(&meridian_engine::Dispatch { tenant_id: world.tenant, key: key.clone() }).await;
    world.complete(&key, ok(json!("second try"))).await;
    assert_eq!(world.output(id).await["results"], json!([0, "second try", 2]));
}

/// LIFE-010
#[tokio::test]
async fn map_concurrency_is_bounded() {
    let world = World::new().await;
    let id =
        world.start(&map(json!({"MaxConcurrency": 2})), json!({"items": [0, 1, 2, 3, 4]})).await;
    let mut in_flight = world.dispatches().await;
    let mut order = Vec::new();
    while !in_flight.is_empty() {
        assert!(in_flight.len() <= 2, "{} items at once", in_flight.len());
        let dispatch = in_flight.remove(0);
        order.push(dispatch.key.iteration_index);
        world.claim(&dispatch).await;
        world.complete(&dispatch.key, ok(json!(null))).await;
        in_flight.extend(world.dispatches().await);
    }
    assert_eq!(order, [0, 1, 2, 3, 4]);
    assert_eq!(world.status(id).await, "done");
}

/// LIFE-011
#[tokio::test]
async fn a_map_refuses_too_many_items() {
    let world = World::new().await;
    let id = world.start(&map(json!({"MaxItems": 2})), json!({"items": [1, 2, 3]})).await;
    assert_eq!(world.status(id).await, "failed");
    assert_eq!(world.error(id).await["error"], "States.ItemLimitExceeded");

    let id = world.start(&map(json!({})), json!({"items": []})).await;
    assert_eq!(world.output(id).await, json!([]));
    let id = world.start(&map(json!({})), json!({"items": 3})).await;
    assert_eq!(world.error(id).await["error"], "States.Runtime");
}

/// LIFE-012 (push): completions race, one aggregates.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_completions_aggregate_once() {
    let world = World::new().await;
    let items: Vec<u32> = (0..12).collect();
    let id = world
        .start(
            &json!({"StartAt": "M", "States": {
                "M": merge(map(json!({"MaxConcurrency": 12}))["States"]["S"].clone(), json!({"Next": "After"})),
                "After": task(json!({}))
            }}),
            json!({"items": items}),
        )
        .await;
    let dispatches = world.dispatches().await;
    assert_eq!(dispatches.len(), 12);
    for dispatch in &dispatches {
        world.claim(dispatch).await;
    }
    let completions = dispatches.iter().map(|d| {
        let (engine, tenant, key) = (world.engine.clone(), world.tenant, d.key.clone());
        tokio::spawn(async move {
            let result = ok(json!(key.iteration_index));
            engine.complete(tenant, &key, WORKER, result).await.unwrap()
        })
    });
    for completion in completions.collect::<Vec<_>>() {
        completion.await.unwrap();
    }
    let after = world.dispatches().await;
    assert_eq!(after.len(), 1);
    assert_eq!(world.claim(&after[0]).await.input, json!(items));
    world.complete(&after[0].key, ok(json!("end"))).await;
    assert_eq!(world.status(id).await, "done");
}

/// LIFE-013
#[tokio::test]
async fn a_parallel_waits_for_every_branch_before_failing() {
    let world = World::new().await;
    let branch = single(task(json!({})));
    let definition = parallel(&[branch.clone(), branch.clone(), branch.clone()], json!({}));
    let id = world.start(&definition, json!({})).await;
    let dispatches = world.dispatches().await;
    for dispatch in &dispatches {
        world.claim(dispatch).await;
    }
    world.complete(&dispatches[1].key, fail("Boom")).await;
    assert_eq!(world.status(id).await, "running");
    world.complete(&dispatches[0].key, ok(json!(0))).await;
    world.complete(&dispatches[2].key, ok(json!(2))).await;
    assert_eq!(world.status(id).await, "failed");
    let error = world.error(id).await;
    assert_eq!(error["error"], "States.BranchFailed");
    assert_eq!(error["cause"], "1 of `S` failed: 1 (Boom: it broke)");

    let fail_fast = parallel(&[branch.clone(), branch], json!({"FailFast": true}));
    let id = world.start(&fail_fast, json!({})).await;
    let dispatches = world.dispatches().await;
    world.claim(&dispatches[0]).await;
    world.claim(&dispatches[1]).await;
    world.complete(&dispatches[1].key, fail("Boom")).await;
    assert_eq!(world.status(id).await, "failed");
    assert_eq!(
        world.runs(id).await,
        ["S/0/1=cancelled", "S/1/1=failed", "S/0/S/0/1=interrupted", "S/1/S/0/1=failed"]
    );
    let late = world.complete(&dispatches[0].key, ok(json!(0))).await;
    assert_eq!(late, meridian_engine::Recorded::Stale);
}

#[tokio::test]
async fn fan_outs_nest_and_catch() {
    let world = World::new().await;
    let fails = single(json!({"Type": "Fail", "Error": "Nope"}));
    let id = world
        .start(
            &parallel(
                &[
                    map(json!({"ItemProcessor": single(json!({
                        "Type": "Pass", "Parameters": {"i.$": "item.index"}, "End": true}))})),
                    json!({"StartAt": "P", "States": {
                        "P": {"Type": "Parallel", "Branches": [fails], "FailFast": true, "End": true,
                              "Catch": [{"ErrorEquals": ["States.BranchFailed"], "Next": "Saved"}]},
                        "Saved": {"Type": "Pass", "Result": "saved", "End": true}
                    }}),
                ],
                json!({}),
            ),
            json!({"items": ["a", "b"]}),
        )
        .await;
    assert_eq!(world.output(id).await, json!([[{"i": 0}, {"i": 1}], "saved"]));
}

/// INV-008: a fail-fast ends branches that have not started yet.
#[tokio::test]
async fn fail_fast_prevents_later_branches_from_starting() {
    let world = World::new().await;
    let id = world
        .start(
            &parallel(
                &[single(json!({"Type": "Fail", "Error": "Nope"})), single(task(json!({})))],
                json!({"FailFast": true}),
            ),
            json!({}),
        )
        .await;
    assert_eq!(world.status(id).await, "failed");
    let unfinished = "SELECT count(*) FROM node_runs
                      WHERE execution_id = $1 AND status IN ('pending', 'running')";
    assert_eq!(world.count(unfinished, id).await, 0);
}
