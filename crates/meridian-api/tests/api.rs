#![allow(clippy::unwrap_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

mod common;

use base64::prelude::{Engine as _, BASE64_STANDARD};
use common::*;
use futures::StreamExt;
use meridian_bus::Relay;
use meridian_engine::{Dispatch, Outcome};
use meridian_types::NodeRunKey;
use reqwest::Method;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[tokio::test]
async fn a_workflow_is_deployed_run_and_approved_through_the_api() {
    let world = World::new().await;
    let workflow = world.deploy("order", waiting()).await;
    let execution = world.start(&workflow, json!({"order": 7})).await;
    let details = world.get(&format!("/v1/executions/{execution}")).await;
    assert_eq!(
        (&details["status"], &details["started_by"]),
        (&json!("running"), &json!("user:flo"))
    );

    let signals = world.get(&format!("/v1/signals?execution={execution}")).await;
    let key = json!({
        "execution_id": execution, "node_id": signals[0]["node_id"],
        "iteration_index": signals[0]["iteration_index"], "attempt": signals[0]["attempt"]
    });
    let (_, body) = world.ask(Method::POST, "/v1/signals/token", key).await;
    let question = json!({"token": body["token"]});
    let ask = || world.call(Method::POST, "/v1/signals/question", None, Some(question.clone()));
    let (status, asked) = ask().await;
    assert_eq!((status, &asked["workflow"]), (200, &json!("order")));
    // Whoever holds the token answers, without an account.
    let answer = json!({"token": body["token"], "payload": {"approved": true}});
    let (status, body) = world.call(Method::POST, "/v1/signals", None, Some(answer.clone())).await;
    assert_eq!((status, body), (200, json!({"accepted": true})));
    let (_, body) = world.call(Method::POST, "/v1/signals", None, Some(answer)).await;
    assert_eq!(body, json!({"accepted": false}));
    assert_eq!(ask().await.0, 404);

    assert_eq!(world.get(&format!("/v1/executions/{execution}")).await["status"], "done");
    let payloads = world.get(&format!("/v1/executions/{execution}/payloads")).await;
    let output = json!({"order": 7, "approval": {"approved": true}});
    assert_eq!(payloads["output"], json!({"state": "full", "value": output}));
    let runs = world.get(&format!("/v1/executions/{execution}/runs")).await;
    assert_eq!(runs.as_array().unwrap().len(), 3);
    assert_eq!(world.get("/v1/executions?status=running").await, json!([]));
    assert_eq!(world.get("/v1/audit/verify").await["intact"], true);
}

/// Every route, without a token and with a role that gives nothing.
#[tokio::test]
async fn every_route_is_closed_by_default() {
    let world = World::new().await;
    let id = "0195d5a0-0000-7000-8000-000000000000";
    let motif = json!({"motif": "x"});
    let key = json!({"execution_id": id, "node_id": "S", "iteration_index": 0, "attempt": 1});
    let routes: Vec<(Method, String, Option<Value>)> = vec![
        (Method::GET, "/v1/workflows".into(), None),
        (Method::POST, "/v1/workflows/validate".into(), Some(json!({}))),
        (Method::GET, format!("/v1/workflows/{id}"), None),
        (Method::PUT, "/v1/workflows/w".into(), Some(json!({}))),
        (Method::PUT, format!("/v1/workflows/{id}/current-version"), Some(json!({"version": 1}))),
        (Method::POST, format!("/v1/workflows/{id}/executions"), Some(json!({}))),
        (Method::POST, format!("/v1/workflows/{id}/kill"), Some(motif.clone())),
        (Method::GET, "/v1/definitions/abc".into(), None),
        (Method::GET, "/v1/node-types".into(), None),
        (Method::PUT, "/v1/node-types/a/1".into(), Some(json!({"manifest": {}, "component": ""}))),
        (Method::GET, "/v1/executions".into(), None),
        (Method::POST, "/v1/executions/kill".into(), Some(motif.clone())),
        (Method::GET, format!("/v1/executions/{id}"), None),
        (Method::GET, format!("/v1/executions/{id}/runs"), None),
        (Method::GET, format!("/v1/executions/{id}/payloads"), None),
        (Method::DELETE, format!("/v1/executions/{id}/payloads"), None),
        (Method::POST, format!("/v1/executions/{id}/cancel"), None),
        (Method::POST, format!("/v1/executions/{id}/kill"), Some(motif)),
        (Method::POST, format!("/v1/executions/{id}/replay"), Some(json!({"scope": "full"}))),
        (Method::GET, "/v1/signals".into(), None),
        (Method::POST, "/v1/signals/token".into(), Some(key)),
        (Method::GET, "/v1/connections".into(), None),
        (
            Method::PUT,
            "/v1/connections/a".into(),
            Some(json!({"auth": {"type": "none"}, "egress_scope": []})),
        ),
        (Method::DELETE, "/v1/connections/a".into(), None),
        (Method::GET, "/v1/triggers".into(), None),
        (
            Method::PUT,
            "/v1/triggers/a".into(),
            Some(json!({"workflow_id": id, "config": {"kind": "schedule", "cron": ""}})),
        ),
        (Method::DELETE, "/v1/triggers/a".into(), None),
        (Method::GET, "/v1/triggers/a/events".into(), None),
        (Method::GET, "/v1/audit".into(), None),
        (Method::GET, "/v1/audit/verify".into(), None),
        (Method::GET, "/v1/roles".into(), None),
        (Method::PUT, "/v1/roles/a".into(), Some(json!([]))),
        (Method::GET, "/v1/settings".into(), None),
        (
            Method::PUT,
            "/v1/settings".into(),
            Some(json!({"capture_payloads": true, "agent_payloads": true})),
        ),
    ];
    let nobody = world.token(world.tenant, "unmapped");
    for (method, path, body) in routes {
        let (status, answer) = world.call(method.clone(), &path, None, body.clone()).await;
        assert_eq!(status, 401, "{method} {path}: {answer}");
        let (status, answer) = world.call(method.clone(), &path, Some(&nobody), body).await;
        assert_eq!(status, 403, "{method} {path}: {answer}");
    }
}

/// LIFE-016, OBS-003
#[tokio::test]
async fn a_refused_kill_is_audited_and_changes_nothing() {
    let world = World::new().await;
    let workflow = world.deploy("w", waiting()).await;
    let execution = world.start(&workflow, json!({})).await;
    let kill = format!("/v1/executions/{execution}/kill");
    let viewer = world.token(world.tenant, "viewer");
    let motif = json!({"motif": "cost"});
    let (status, _) = world.call(Method::POST, &kill, Some(&viewer), Some(motif.clone())).await;
    assert_eq!(status, 403);
    assert_eq!(world.get(&format!("/v1/executions/{execution}")).await["status"], "running");

    // The same id does not exist for the administrator of another tenant.
    let stranger = world.token(world.other, "admin");
    let (status, _) = world.call(Method::POST, &kill, Some(&stranger), Some(motif.clone())).await;
    assert_eq!(status, 404);

    let (status, body) = world.ask(Method::POST, &kill, motif).await;
    assert_eq!((status, body), (200, json!({"killed": [execution]})));
    let audit = world.get("/v1/audit").await;
    let replay = format!("/v1/executions/{execution}/replay");
    let (status, body) = world.ask(Method::POST, &replay, json!({"scope": "full"})).await;
    assert_eq!(status, 201, "{body}");
    let details = world.get(&format!("/v1/executions/{}", body["id"].as_str().unwrap())).await;
    assert_eq!(details["replay_of"], execution);
    let kills: Vec<_> = audit
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["action"] == "execution:kill")
        .map(|entry| (entry["result"].clone(), entry["motif"].clone()))
        .collect();
    let expected = [("denied", "missing permission"), ("success", "cost")];
    assert_eq!(kills, expected.map(|(result, motif)| (json!(result), json!(motif))));
}

/// SEC-009
#[tokio::test]
async fn payloads_follow_the_rights_of_the_reader() {
    let world = World::new().await;
    let workflow = world.deploy("w", waiting()).await;
    let execution = world.start(&workflow, json!({"ssn": "123"})).await;
    let viewer = world.token(world.tenant, "viewer");
    let path = format!("/v1/executions/{execution}/payloads");
    let (_, body) = world.call(Method::GET, &path, Some(&viewer), None).await;
    assert_eq!(body, json!({"input": {"state": "withheld"}, "output": {"state": "missing"}}));
    assert_eq!(world.get(&path).await["input"]["value"], json!({"ssn": "123"}));
}

/// SEC-009
#[tokio::test]
async fn a_sensitive_field_is_masked_for_most_readers() {
    let world = World::new().await;
    let schema = json!({"properties": {"ssn": {"sensitive": true}}});
    let body = json!({
        "manifest": {"output_schema": schema, "capabilities": ["http"]},
        "component": BASE64_STANDARD.encode(meridian_testkit::node("testing")),
    });
    let (status, answer) = world.ask(Method::PUT, "/v1/node-types/testing/1", body).await;
    assert_eq!(status, 200, "{answer}");
    let task = json!({"StartAt": "S", "States": {
        "S": {"Type": "Task", "Resource": "testing@1", "End": true}
    }});
    let workflow = world.deploy("w", task).await;
    let execution = world.start(&workflow, json!({})).await;

    let key = NodeRunKey {
        execution_id: execution.parse().unwrap(),
        node_id: "S".into(),
        iteration_index: 0,
        attempt: 1,
    };
    let dispatch = Dispatch { tenant_id: world.tenant, key };
    let engine = &world.api.engine;
    engine.claim(&dispatch, "worker").await.unwrap();
    let output = json!({"ssn": "123", "city": "Lyon"});
    let outcome = Outcome::Success(output.clone());
    engine.complete(world.tenant, &dispatch.key, "worker", outcome).await.unwrap();

    let path = format!("/v1/executions/{execution}/payloads?node=S");
    let viewer = world.token(world.tenant, "viewer");
    let (_, body) = world.call(Method::GET, &path, Some(&viewer), None).await;
    assert_eq!(body["output"]["state"], "redacted");
    assert_eq!(body["output"]["value"]["city"], "Lyon");
    assert!(!body.to_string().contains("123"), "{body}");
    assert_eq!(world.get(&path).await["output"]["value"], output);
}

/// OBS-007
#[tokio::test]
async fn live_events_reach_a_websocket() {
    let world = World::new().await;
    let workflow = world.deploy("w", waiting()).await;
    let execution = world.start(&workflow, json!({})).await;
    let connect = async |tenant, role: &str| {
        let token = world.token(tenant, role);
        let url = format!("{}/v1/executions/{execution}/events", world.url.replace("http", "ws"));
        let mut request = url.into_client_request().unwrap();
        let protocol = format!("meridian.v1, {token}").parse().unwrap();
        request.headers_mut().insert("sec-websocket-protocol", protocol);
        tokio_tungstenite::connect_async(request).await
    };
    assert!(connect(world.tenant, "unmapped").await.is_err());
    assert!(connect(world.other, "admin").await.is_err());

    let (mut socket, _) = connect(world.tenant, "viewer").await.unwrap();
    let mut next = async || loop {
        let message = socket.next().await.unwrap().unwrap();
        if let Ok(text) = message.to_text() {
            if !text.is_empty() {
                return serde_json::from_str::<Value>(text).unwrap();
            }
        }
    };
    assert_eq!(next().await, json!({"type": "ready"}));
    let kill = format!("/v1/executions/{execution}/kill");
    world.ask(Method::POST, &kill, json!({"motif": "test"})).await;
    let relay = Relay::new(world.api.engine.db().clone(), world.api.bus.clone());
    relay.publish_pending().await.unwrap();
    while next().await["event"] != "execution.killed" {}
}

/// OBS-009
#[tokio::test]
async fn the_data_of_an_execution_is_erased_on_request() {
    let world = World::new().await;
    let workflow = world.deploy("w", waiting()).await;
    let execution = world.start(&workflow, json!({"ssn": "123"})).await;
    let path = format!("/v1/executions/{execution}/payloads");
    assert_eq!(world.ask(Method::DELETE, &path, json!(null)).await.0, 409, "it runs");
    let kill = format!("/v1/executions/{execution}/kill");
    world.ask(Method::POST, &kill, json!({"motif": "test"})).await;
    let (status, body) = world.ask(Method::DELETE, &path, json!(null)).await;
    assert_eq!((status, body), (200, json!({"erased": true})));
    let missing = json!({"state": "missing"});
    assert_eq!(world.get(&path).await, json!({"input": missing, "output": missing}));
    let audit = world.get("/v1/audit").await;
    assert!(audit.as_array().unwrap().iter().any(|e| e["action"] == "execution:erase"));
}

/// LIFE-026
#[tokio::test]
async fn a_provider_calls_a_webhook_without_an_account() {
    let world = World::new().await;
    let workflow = world.deploy("w", waiting()).await;
    let signature = json!({"type": "token", "header": "X-Token"});
    let body = json!({
        "workflow_id": workflow, "secret": "a long enough secret",
        "config": {"kind": "webhook", "signature": signature},
    });
    let (status, trigger) = world.ask(Method::PUT, "/v1/triggers/hook", body).await;
    assert_eq!(status, 200, "{trigger}");
    assert!(!trigger.to_string().contains("secret"));

    let url =
        format!("{}/v1/hooks/{}/{}", world.url, world.tenant, trigger["id"].as_str().unwrap());
    let call = async |token: &str| {
        let request = reqwest::Client::new().post(&url).header("x-token", token).body("{}");
        request.send().await.unwrap().status().as_u16()
    };
    assert_eq!(call("wrong").await, 403);
    assert_eq!(call("a long enough secret").await, 200);
    let events = world.get("/v1/triggers/hook/events").await;
    assert_eq!((events.as_array().unwrap().len(), &events[0]["status"]), (1, &json!("pending")));
}

/// SEC-001
#[tokio::test]
async fn a_connection_never_shows_its_secret() {
    let world = World::new().await;
    let body =
        json!({"auth": {"type": "bearer"}, "egress_scope": ["api.crm.test"], "secret": "hunter2"});
    let (status, answer) = world.ask(Method::PUT, "/v1/connections/crm", body).await;
    assert_eq!(status, 200, "{answer}");
    let listed = world.get("/v1/connections").await;
    assert_eq!(listed[0]["egress_scope"], json!(["api.crm.test"]));
    for body in [answer, listed] {
        assert!(!body.to_string().contains("secret") && !body.to_string().contains("hunter2"));
    }
    let wide = json!({"auth": {"type": "none"}, "egress_scope": ["*"]});
    assert_eq!(world.ask(Method::PUT, "/v1/connections/x", wide).await.0, 422);
}

#[tokio::test]
async fn node_types_are_checked_when_they_are_published() {
    let world = World::new().await;
    let component = BASE64_STANDARD.encode(meridian_testkit::node("testing"));
    let publish = async |manifest: Value, component: &str| {
        let body = json!({"manifest": manifest, "component": component});
        world.ask(Method::PUT, "/v1/node-types/testing/1", body).await
    };
    let good = json!({"output_schema": {}, "capabilities": ["http"]});
    let (status, body) = publish(json!({"output_schema": {}}), &component).await;
    assert!(status == 422 && body["error"].as_str().unwrap().contains("http"), "{body}");
    assert_eq!(publish(json!({"capabilities": ["http"]}), &component).await.0, 422);
    assert_eq!(publish(json!({"output_schema": {}, "capabilities": ["root"]}), "").await.0, 422);
    assert_eq!(publish(good.clone(), "AAAA").await.0, 422);
    assert_eq!(publish(good.clone(), &component).await.0, 200);
    assert_eq!(publish(good, &component).await.0, 409, "a version is immutable");

    let task = json!({"StartAt": "S", "States": {
        "S": {"Type": "Task", "Resource": "testing@1", "End": true}
    }});
    let (status, body) = world.ask(Method::POST, "/v1/workflows/validate", task).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = world.ask(Method::PUT, "/v1/workflows/bad", json!({"StartAt": "x"})).await;
    assert_eq!(status, 422, "{body}");
}
