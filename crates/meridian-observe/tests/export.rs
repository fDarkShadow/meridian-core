#![allow(clippy::unwrap_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use futures::future::BoxFuture;
use futures::{FutureExt, TryStreamExt};
use meridian_bus::{Bus, BusConfig, Relay};
use meridian_engine::{
    record_audit, AuditEntry, AuditResult, Db, Dispatch, Engine, EngineConfig, NewModule, Outcome,
    PayloadStore, SignalKeys, StartRequest, TenantSettings,
};
use meridian_observe::{
    to_otlp, Exporter, FileSink, ObjectSink, OtlpSink, Record, Sink, SinkError, SyslogSink,
};
use meridian_testkit::TestDb;
use meridian_types::{Actor, NodeRunKey, Secret, TenantId};
use object_store::memory::InMemory;
use object_store::{ObjectStore, ObjectStoreExt};
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

/// The authorization and the body that the collector got.
type Received = Arc<Mutex<Option<(String, Value)>>>;

struct World {
    engine: Engine,
    db: Db,
    tenant: TenantId,
    actor: Actor,
}

impl World {
    async fn new() -> Self {
        let test = TestDb::new().await;
        let tenant = TenantId(test.tenant("acme").await);
        let db = Db::connect(test.options.clone(), 10).await.unwrap();
        let keys = SignalKeys::new(vec![("k".into(), Secret::new(vec![7; 32]))]).unwrap();
        let payloads = PayloadStore::new(Arc::new(InMemory::new()));
        let engine = Engine::new(db.clone(), payloads, EngineConfig::new(keys));
        Self { engine, db, tenant, actor: Actor::User("flo".into()) }
    }

    async fn audit(&self, resource: &str) {
        let mut tx = self.db.tenant(self.tenant).await.unwrap();
        let entry = AuditEntry {
            actor: &self.actor,
            action: "workflow:write",
            resource: resource.into(),
            result: AuditResult::Success,
            motif: None,
            trace_id: None,
        };
        record_audit(&mut tx, self.tenant, entry).await.unwrap();
        tx.commit().await.unwrap();
    }
}

/// Keeps what it gets, and fails when it is told to.
#[derive(Default)]
struct Memory {
    records: Mutex<Vec<Record>>,
    down: Mutex<bool>,
}

impl Memory {
    fn attribute(&self, name: &str) -> Vec<Value> {
        let records = self.records.lock().unwrap();
        records.iter().filter_map(|r| r.attributes.get(name).cloned()).collect()
    }
}

impl Sink for Memory {
    fn name(&self) -> &str {
        "memory"
    }

    fn export<'a>(&'a self, records: &'a [Record]) -> BoxFuture<'a, Result<(), SinkError>> {
        async move {
            if *self.down.lock().unwrap() {
                return SyslogSink::new("down", "127.0.0.1:1").export(records).await;
            }
            self.records.lock().unwrap().extend_from_slice(records);
            Ok(())
        }
        .boxed()
    }
}

/// OBS-006
#[tokio::test]
async fn a_sink_that_was_down_misses_nothing() {
    let world = World::new().await;
    let sink = Arc::new(Memory::default());
    let exporter = Exporter::new(world.engine.clone(), vec![sink.clone()]);
    world.audit("a").await;
    assert_eq!(exporter.export_audit(sink.as_ref()).await.unwrap(), 1);
    *sink.down.lock().unwrap() = true;
    world.audit("b").await;
    assert!(exporter.export_audit(sink.as_ref()).await.is_err());
    world.audit("c").await;
    *sink.down.lock().unwrap() = false;
    assert_eq!(exporter.export_audit(sink.as_ref()).await.unwrap(), 2);
    assert_eq!(exporter.export_audit(sink.as_ref()).await.unwrap(), 0);
    assert_eq!(sink.attribute("meridian.audit.seq"), [json!(1), json!(2), json!(3)]);
}

/// OBS-006: one interface, one schema.
#[tokio::test]
async fn every_sink_gets_the_same_records() {
    let world = World::new().await;
    world.audit("workflow:order").await;
    let rows = world.engine.audit_log(world.tenant, 0, 10).await.unwrap();
    let records: Vec<Record> = rows.iter().map(|row| Record::audit(world.tenant, row)).collect();
    let expected = to_otlp(&records);
    let record = expected["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0].clone();
    assert_eq!(record["body"]["stringValue"], "user:flo workflow:write workflow:order: success");

    let path = std::env::temp_dir().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    FileSink::new("file", &path).export(&records).await.unwrap();
    let line: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(line, expected);

    let store = Arc::new(InMemory::new());
    let sink = ObjectSink::new("s3", store.clone());
    sink.export(&records).await.unwrap();
    sink.export(&records).await.unwrap();
    let objects: Vec<_> = store.list(None).try_collect().await.unwrap();
    assert_eq!(objects.len(), 1, "a batch sent again replaces itself");
    let body = store.get(&objects[0].location).await.unwrap().bytes().await.unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), expected);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sink = SyslogSink::new("syslog", listener.local_addr().unwrap().to_string());
    let received = async {
        let mut text = String::new();
        listener.accept().await.unwrap().0.read_to_string(&mut text).await.unwrap();
        text
    };
    let (sent, received) = tokio::join!(sink.export(&records), received);
    sent.unwrap();
    let (length, message) = received.split_once(' ').unwrap();
    assert_eq!(length.parse::<usize>().unwrap(), message.len());
    assert!(message.starts_with("<110>1 "), "{message}");
    let (_, json) = message.split_once(" - meridian - - - ").unwrap();
    assert_eq!(serde_json::from_str::<Value>(json).unwrap(), record);

    let received = Received::default();
    let collector =
        Router::new()
            .route(
                "/v1/logs",
                post(
                    |State(received): State<Received>,
                     headers: HeaderMap,
                     Json(body): Json<Value>| async move {
                        let authorization = headers["authorization"].to_str().unwrap().to_string();
                        *received.lock().unwrap() = Some((authorization, body));
                    },
                ),
            )
            .with_state(received.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1/logs", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, collector).await });
    let token = Some(Secret::new("Bearer t".to_string()));
    OtlpSink::new("otlp", endpoint, token).unwrap().export(&records).await.unwrap();
    assert_eq!(received.lock().unwrap().take(), Some(("Bearer t".into(), expected)));
}

/// SEC-009, SEC-010
#[tokio::test]
async fn the_data_of_a_node_is_exported_only_when_the_tenant_asks() {
    let world = World::new().await;
    let prefix = format!("test-{}", uuid::Uuid::new_v4().simple());
    let url = std::env::var("NATS_URL").unwrap();
    let bus = Bus::connect(&BusConfig::new(&*url, &*prefix)).await.unwrap();
    let relay = Relay::new(world.db.clone(), bus.clone());
    let sink = Arc::new(Memory::default());
    let exporter = Exporter::new(world.engine.clone(), vec![sink.clone()]);
    let (stop, stopped) = watch::channel(false);
    let task = {
        let bus = bus.clone();
        tokio::spawn(async move { exporter.run(&bus, Duration::from_millis(50), stopped).await })
    };

    let hash = "a".repeat(64);
    let module = NewModule {
        name: "work",
        version: "1",
        hash: &hash,
        object_ref: "obj:modules/a",
        size_bytes: 1,
        manifest: &json!({"output_schema": {"properties": {"ssn": {"sensitive": true}}}}),
    };
    world.engine.register_module(world.tenant, module, &world.actor).await.unwrap();
    let state = json!({"Type": "Task", "Resource": "work@1", "End": true});
    let definition = json!({"StartAt": "S", "States": {"S": state}}).to_string();
    let deployed = world
        .engine
        .deploy(world.tenant, "w", &definition, meridian_ir::Format::Json, &world.actor)
        .await
        .unwrap();
    let run = async || {
        let request = StartRequest {
            workflow_id: deployed.workflow_id,
            version: None,
            input: &json!({"ssn": "123-45", "city": "Lyon"}),
            actor: &world.actor,
            trace_id: None,
        };
        let execution_id = world.engine.start(world.tenant, request).await.unwrap();
        let key = NodeRunKey { execution_id, node_id: "S".into(), iteration_index: 0, attempt: 1 };
        let dispatch = Dispatch { tenant_id: world.tenant, key };
        world.engine.claim(&dispatch, "w").await.unwrap();
        let output = Outcome::Success(json!({"ssn": "123-45", "n": 1}));
        world.engine.complete(world.tenant, &dispatch.key, "w", output).await.unwrap();
        while relay.publish_pending().await.unwrap() > 0 {}
        let id = json!(execution_id);
        for _ in 0..200 {
            let done = sink.records.lock().unwrap().iter().any(|r| {
                r.event_name == "meridian.execution.done"
                    && r.attributes["meridian.execution.id"] == id
            });
            if done {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the events were not exported");
    };

    run().await;
    assert!(sink.attribute("meridian.node.output").is_empty());
    let settings = TenantSettings { capture_payloads: true, agent_payloads: false };
    world.engine.set_settings(world.tenant, settings, &world.actor).await.unwrap();
    run().await;
    assert_eq!(sink.attribute("meridian.node.output"), [r#"{"n":1,"ssn":"[REDACTED]"}"#]);
    let input = r#"{"city":"Lyon","ssn":"[REDACTED]"}"#;
    assert_eq!(sink.attribute("meridian.node.input"), [input]);

    stop.send(true).unwrap();
    task.await.unwrap();
    let jetstream = async_nats::jetstream::new(async_nats::connect(url).await.unwrap());
    for stream in ["dispatch", "notifications", "schedules"] {
        jetstream.delete_stream(format!("{prefix}-{stream}")).await.unwrap();
    }
}
