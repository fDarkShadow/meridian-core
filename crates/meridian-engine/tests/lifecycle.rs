#![allow(clippy::unwrap_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

mod common;

use std::time::Duration;

use common::*;
use meridian_engine::{Heartbeat, Outcome, Payload, Reconciler, Recorded, StopScope, SweepReport};
use meridian_types::ExecutionId;
use serde_json::{json, Value};

const EXPIRE_LEASES: &str = "UPDATE node_runs SET leased_until = now() - interval '1 second'
                             WHERE execution_id = $1 AND status = 'running'";

fn reconciler(world: &World) -> Reconciler {
    Reconciler::new(world.engine.clone(), Duration::from_secs(60))
}

async fn kills(world: &World, id: ExecutionId) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "SELECT actor, action, motif FROM audit_log
         WHERE resource = 'execution:' || $1 AND action = 'execution:kill'",
    )
    .bind(id.to_string())
    .fetch_all(&world.admin)
    .await
    .unwrap()
}

/// LIFE-002 to LIFE-004, INV-008 (dead worker): two reconcilers race, one dispatch comes out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_lease_is_reclaimed_once() {
    let world = World::new().await;
    let id = world.start(&single(task(json!({}))), json!("in")).await;
    let first = world.dispatches().await.remove(0);
    let lost = world.claim(&first).await;
    assert_eq!(reconciler(&world).sweep().await.unwrap(), SweepReport::default());

    world.sql(EXPIRE_LEASES, id).await;
    let (a, b) = (reconciler(&world), reconciler(&world));
    let (a, b) = tokio::join!(a.sweep(), b.sweep());
    assert_eq!(a.unwrap().reclaimed + b.unwrap().reclaimed, 1);
    let second = world.dispatches().await;
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].key.attempt, 2);

    // The first worker was only slow. Its result comes too late.
    assert_eq!(world.complete(&first.key, ok(json!("late"))).await, Recorded::Stale);
    let beat = world.engine.heartbeat(world.tenant, &first.key, WORKER).await.unwrap();
    assert_eq!(beat, Heartbeat::Lost);
    let again = world.claim(&second[0]).await;
    assert_eq!(again.idempotency_key, lost.idempotency_key);
    world.complete(&second[0].key, ok(json!("done"))).await;
    assert_eq!(world.output(id).await, json!("done"));
}

/// LIFE-006
#[tokio::test]
async fn a_heartbeat_keeps_the_lease() {
    let world = World::new().await;
    let id = world.start(&single(task(json!({}))), json!({})).await;
    let dispatch = world.dispatches().await.remove(0);
    world.claim(&dispatch).await;
    world.sql(EXPIRE_LEASES, id).await;
    let beat = async |worker| world.engine.heartbeat(world.tenant, &dispatch.key, worker).await;
    assert_eq!(beat(WORKER).await.unwrap(), Heartbeat::Held);
    assert_eq!(beat("thief").await.unwrap(), Heartbeat::Lost);
    assert_eq!(reconciler(&world).sweep().await.unwrap(), SweepReport::default());
}

/// LIFE-007, LIFE-008, INV-008 (blocked workflow)
#[tokio::test]
async fn an_exceeded_ttl_is_a_kill() {
    let world = World::new().await;
    let wait = single(json!({"Type": "Wait", "Seconds": 86400, "End": true}));
    let id = world.start(&wait, json!({})).await;
    world.sql("UPDATE executions SET deadline = now() - interval '1 s' WHERE id = $1", id).await;
    assert_eq!(reconciler(&world).sweep().await.unwrap().killed, 1);
    assert_eq!(world.status(id).await, "killed");
    assert_eq!(world.runs(id).await, ["S/0/1=killed"]);
    let expected = ("ttl_exceeded".into(), "execution:kill".into(), "ttl_exceeded".into());
    assert_eq!(kills(&world, id).await, [expected]);
}

/// LIFE-012 (pull): the push never fired.
#[tokio::test]
async fn a_missed_fan_in_is_completed_by_the_reconciler() {
    let world = World::new().await;
    let map = json!({"Type": "Map", "Items": "input", "End": true,
                     "ItemProcessor": single(task(json!({})))});
    let id = world.start(&single(map), json!([1, 2])).await;
    let dispatches = world.dispatches().await;
    world.claim(&dispatches[0]).await;
    world.complete(&dispatches[0].key, ok(json!("a"))).await;
    // The last item ends, and the process dies before it aggregates.
    world
        .sql(
            "UPDATE node_runs n SET status = 'done', output_ref = d.output_ref
             FROM node_runs d WHERE n.execution_id = $1 AND n.iteration_index = 1
               AND d.execution_id = $1 AND d.iteration_index = 0 AND d.node_id = 'S'",
            id,
        )
        .await;
    world.sql("UPDATE map_state SET remaining_terminal = 0 WHERE execution_id = $1", id).await;
    assert_eq!(world.status(id).await, "running");
    let (a, b) = (reconciler(&world), reconciler(&world));
    let (a, b) = tokio::join!(a.sweep(), b.sweep());
    assert_eq!(a.unwrap().fan_ins + b.unwrap().fan_ins, 1);
    assert_eq!(world.output(id).await, json!(["a", "a"]));
}

/// LIFE-010
#[tokio::test]
async fn a_map_item_times_out_alone() {
    let world = World::new().await;
    let map = json!({"Type": "Map", "Items": "input", "End": true, "MaxConcurrency": 1,
                     "ItemProcessor": single(task(json!({})))});
    let id = world.start(&single(map), json!([1, 2])).await;
    let first = world.dispatches().await.remove(0);
    world.claim(&first).await;
    world.sql("UPDATE node_runs SET timeout_at = now() - interval '1 s' WHERE execution_id = $1 AND timeout_at IS NOT NULL", id).await;
    assert_eq!(reconciler(&world).sweep().await.unwrap().item_timeouts, 1);
    assert_eq!(
        world.runs(id).await,
        ["S/0/1=failed", "S/1/1=pending", "S/S/0/1=interrupted", "S/S/1/1=pending"],
        "the free slot goes to the next item"
    );
    world.drain(|_| ok(json!(null))).await;
    assert_eq!(
        world.error(id).await["cause"],
        "1 of `S` failed: 0 (States.Timeout: the item took too long)"
    );
}

#[tokio::test]
async fn waits_retries_and_lost_messages_resume() {
    let world = World::new().await;
    let definition = json!({"StartAt": "W", "States": {
        "W": {"Type": "Wait", "Seconds": 60, "InputPath": "input.keep", "Next": "T"},
        "T": task(json!({"Retry": [{"ErrorEquals": ["States.ALL"]}]}))
    }});
    let id = world.start(&definition, json!({"keep": 1})).await;
    let sweep = || async { reconciler(&world).sweep().await.unwrap().resumed };
    let due =
        "UPDATE node_runs SET ready_at = now(), dispatched_at = dispatched_at - interval '1 h'
               WHERE execution_id = $1 AND status = 'pending'";
    assert_eq!(sweep().await, 0);
    world.sql(due, id).await;
    assert_eq!(sweep().await, 1);
    assert_eq!(world.dispatches().await.len(), 1, "the wait ended and the task was dispatched");

    // The bus loses that message.
    assert_eq!(sweep().await, 0);
    world.sql(due, id).await;
    assert_eq!(sweep().await, 1);
    let mut inputs = Vec::new();
    world
        .drain(|a| {
            inputs.push(a.input.clone());
            fail("Flaky")
        })
        .await;
    world.sql(due, id).await;
    assert_eq!(sweep().await, 1);
    world.drain(|_| ok(json!("ok"))).await;
    assert_eq!(inputs, [json!(1)]);
    assert_eq!(world.output(id).await, json!("ok"));
}

#[tokio::test]
async fn a_long_chain_of_instant_states_continues_later() {
    let world = World::new().await;
    let mut states = serde_json::Map::new();
    for i in 0..250 {
        let next =
            if i == 249 { json!({"End": true}) } else { json!({"Next": format!("s{}", i + 1)}) };
        states.insert(format!("s{i}"), merge(json!({"Type": "Pass"}), next));
    }
    let id = world.start(&json!({"StartAt": "s0", "States": states}), json!("x")).await;
    for _ in 0..2 {
        assert_eq!(world.status(id).await, "running");
        reconciler(&world).sweep().await.unwrap();
    }
    assert_eq!(world.output(id).await, json!("x"));
}

/// LIFE-015, LIFE-016, LIFE-018
#[tokio::test]
async fn a_kill_is_terminal_audited_and_not_retried() {
    let world = World::new().await;
    let definition = json!({"StartAt": "S", "States": {
        "S": {"Type": "Parallel", "End": true, "Branches": [
            single(task(json!({"Retry": [{"ErrorEquals": ["States.ALL"]}]}))), single(task(json!({})))
        ]}
    }});
    let id = world.start(&definition, json!({})).await;
    let dispatches = world.dispatches().await;
    world.claim(&dispatches[0]).await;

    let kill = |motif: &'static str| {
        world.engine.kill(world.tenant, StopScope::Execution(id), &world.actor, motif)
    };
    assert!(kill(" ").await.is_err(), "the motif is mandatory");
    assert_eq!(kill("runaway cost").await.unwrap(), [id]);
    assert_eq!(world.status(id).await, "killed");
    assert_eq!(
        world.runs(id).await,
        ["S/0/1=killed", "S/1/1=killed", "S/0/S/0/1=interrupted", "S/1/S/0/1=killed"]
    );
    let expected = ("user:flo".into(), "execution:kill".into(), "runaway cost".into());
    assert_eq!(kills(&world, id).await, [expected]);

    assert_eq!(world.complete(&dispatches[0].key, fail("x")).await, Recorded::Stale);
    assert!(kill("again").await.unwrap().is_empty());
    assert_eq!(reconciler(&world).sweep().await.unwrap(), SweepReport::default());
}

/// LIFE-017
#[tokio::test]
async fn a_kill_on_a_workflow_reaches_all_its_executions() {
    let world = World::new().await;
    let workflow = world.deploy(&single(task(json!({})))).await;
    let first = world.start_deployed(workflow, json!({})).await;
    let second = world.start_deployed(workflow, json!({})).await;
    let other = world
        .engine
        .deploy(
            world.tenant,
            "other",
            &single(task(json!({}))).to_string(),
            meridian_ir::Format::Json,
            &world.actor,
        )
        .await
        .unwrap();
    let survivor = world.start_deployed(other.workflow_id, json!({})).await;

    let scope = StopScope::Workflow(workflow);
    let killed = world.engine.kill(world.tenant, scope, &world.actor, "incident").await.unwrap();
    assert_eq!(killed, [first, second]);
    assert_eq!(world.status(survivor).await, "running");
    let signals: Vec<(String, Value)> =
        sqlx::query_as("SELECT subject, payload FROM outbox WHERE subject LIKE 'cancel.%'")
            .fetch_all(&world.admin)
            .await
            .unwrap();
    assert_eq!(signals.len(), 1, "one signal on the prefix");
    assert_eq!(signals[0].0, format!("cancel.{}.{workflow}", world.tenant));
    assert_eq!(signals[0].1["mode"], "hard");

    world.engine.kill(world.tenant, StopScope::Tenant, &world.actor, "incident").await.unwrap();
    assert_eq!(world.status(survivor).await, "killed");
}

/// LIFE-014
#[tokio::test]
async fn a_cancellation_lets_the_running_node_finish() {
    let world = World::new().await;
    let definition = json!({"StartAt": "A", "States": {
        "A": task(json!({"Next": "B"})), "B": task(json!({}))
    }});
    let id = world.start(&definition, json!({})).await;
    let dispatch = world.dispatches().await.remove(0);
    world.claim(&dispatch).await;
    assert!(world.engine.cancel(world.tenant, id, &world.actor).await.unwrap());
    assert_eq!(world.status(id).await, "running");
    let beat = world.engine.heartbeat(world.tenant, &dispatch.key, WORKER).await.unwrap();
    assert_eq!(beat, Heartbeat::Cancelled);
    world.complete(&dispatch.key, ok(json!("kept"))).await;
    assert_eq!(world.status(id).await, "cancelled");
    assert_eq!(world.runs(id).await, ["A/0/1=done"], "B never starts");
    assert!(!world.engine.cancel(world.tenant, id, &world.actor).await.unwrap());

    let id = world.start(&definition, json!({})).await;
    world.engine.cancel(world.tenant, id, &world.actor).await.unwrap();
    assert_eq!(world.status(id).await, "cancelled", "nothing was running");
}

#[tokio::test]
async fn a_cancelled_execution_ends_even_if_its_worker_dies() {
    let world = World::new().await;
    let id = world.start(&single(task(json!({}))), json!({})).await;
    let dispatch = world.dispatches().await.remove(0);
    world.claim(&dispatch).await;
    world.engine.cancel(world.tenant, id, &world.actor).await.unwrap();
    world.sql(EXPIRE_LEASES, id).await;
    reconciler(&world).sweep().await.unwrap();
    assert_eq!(world.status(id).await, "cancelled");
    assert_eq!(world.runs(id).await, ["S/0/1=interrupted"]);

    let id = world.start(&single(task(json!({}))), json!({})).await;
    let dispatch = world.dispatches().await.remove(0);
    world.claim(&dispatch).await;
    world.engine.cancel(world.tenant, id, &world.actor).await.unwrap();
    world.complete(&dispatch.key, Outcome::Cancelled).await;
    assert_eq!(world.runs(id).await, ["S/0/1=cancelled"]);
    assert_eq!(world.status(id).await, "cancelled");
}

/// OBS-009
#[tokio::test]
async fn old_data_is_purged_and_the_history_stays() {
    let world = World::new().await;
    let old = world.start(&single(task(json!({}))), json!({"ssn": "123"})).await;
    world.drain(|_| fail("Down")).await;
    let recent = world.start(&single(task(json!({}))), json!({"n": 1})).await;
    world.drain(|_| ok(json!({"n": 2}))).await;
    let running = world.start(&single(task(json!({}))), json!({})).await;
    sqlx::query("ALTER TABLE executions DISABLE TRIGGER executions_touch")
        .execute(&world.admin)
        .await
        .unwrap();
    for id in [old, running] {
        let statement =
            "UPDATE executions SET updated_at = now() - interval '31 days' WHERE id = $1";
        world.sql(statement, id).await;
    }
    let month = Duration::from_secs(30 * 24 * 3600);
    assert_eq!(world.engine.purge_old_payloads(month).await.unwrap(), (1, 0));
    assert_eq!(world.engine.purge_old_payloads(month).await.unwrap(), (0, 0));

    let details = world.engine.execution(world.tenant, old).await.unwrap();
    assert_eq!(details.status, "failed");
    assert_eq!(details.error.unwrap(), json!({"error": "Down", "cause": "purged"}));
    let (input, _) = world.engine.execution_payloads(world.tenant, old, true).await.unwrap();
    assert_eq!(input, Payload::Missing);
    assert_eq!(world.output(recent).await, json!({"n": 2}));
    assert_eq!(world.engine.first_broken_audit_entry(world.tenant).await.unwrap(), None);
}

/// INFRA-011
#[tokio::test]
async fn a_lost_object_is_found() {
    let world = World::new().await;
    let id = world.start(&single(task(json!({}))), json!({"a": 1})).await;
    let kept = world.start(&single(task(json!({}))), json!({"a": 1})).await;
    let missing = async || {
        let mut missing = world.engine.missing_objects().await.unwrap();
        // The node type of these tests has no component.
        missing.retain(|(_, reference)| reference != "obj:modules/a");
        missing
    };
    assert_eq!(missing().await, []);
    world.engine.payloads().purge(world.tenant, id).await.unwrap();
    let missing = missing().await;
    assert!(!missing.is_empty());
    for (tenant, reference) in missing {
        assert_eq!(tenant, world.tenant);
        assert!(reference.contains(&id.to_string()) && !reference.contains(&kept.to_string()));
    }
}
