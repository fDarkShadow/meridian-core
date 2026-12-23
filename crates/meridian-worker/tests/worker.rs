#![allow(clippy::unwrap_used, clippy::expect_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use meridian_bus::{Bus, BusConfig, Relay};
use meridian_egress::{Egress, EgressConfig};
use meridian_engine::{
    Db, Engine, EngineConfig, PayloadRef, PayloadStore, Reconciler, SignalKeys, StartRequest,
    StopScope,
};
use meridian_runtime::Runtime;
use meridian_secrets::{Auth, Connections, EgressScope, Keyring, NewConnection, PostgresSecrets};
use meridian_testkit::TestDb;
use meridian_types::{Actor, ExecutionId, Secret, TenantId};
use meridian_worker::{Worker, WorkerConfig};
use object_store::memory::InMemory;
use serde_json::{json, Value};
use sqlx::PgPool;
use tokio::sync::watch;
use tokio::task::JoinHandle;

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().unwrap());
static NODE: LazyLock<Vec<u8>> = LazyLock::new(|| meridian_testkit::node("testing"));

const KEYRING: &str =
    r#"{"keys": [{"id": "a", "key": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="}]}"#;

/// Everything that runs in production, in one process.
struct World {
    engine: Engine,
    bus: Bus,
    admin: PgPool,
    tenant: TenantId,
    actor: Actor,
    egress: Egress,
    connections: Connections,
}

impl World {
    async fn new(lease: Duration) -> Self {
        let test = TestDb::new().await;
        let tenant = TenantId(test.tenant("acme").await);
        let db = Db::connect(test.options.clone(), 10).await.unwrap();
        let keys = SignalKeys::new(vec![("k".into(), Secret::new(vec![7; 32]))]).unwrap();
        let config = EngineConfig { lease, ..EngineConfig::new(keys) };
        let engine = Engine::new(db.clone(), PayloadStore::new(Arc::new(InMemory::new())), config);
        let url = std::env::var("NATS_URL").expect("NATS_URL must point to a NATS server");
        let prefix = format!("test-{}", uuid::Uuid::new_v4().simple());
        let bus = Bus::connect(&BusConfig::new(url, prefix)).await.unwrap();

        let secrets = PostgresSecrets::new(db.clone(), Keyring::parse(KEYRING).unwrap());
        let connections = Connections::new(db.clone(), secrets.clone());
        let config = EgressConfig { allow_insecure: true, ..EgressConfig::default() };
        let egress = Egress::new(connections.clone(), Arc::new(secrets), config).unwrap();

        let relay = Relay::new(db, bus.clone());
        let (sender, stop) = watch::channel(false);
        tokio::spawn(async move {
            relay.run(Duration::from_millis(20), stop).await;
            drop(sender);
        });
        let reconciler = Reconciler::new(engine.clone(), Duration::from_secs(60));
        tokio::spawn(async move {
            loop {
                reconciler.sweep().await.unwrap();
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });

        let actor = Actor::User("flo".into());
        let world = Self { engine, bus, admin: test.admin, tenant, actor, egress, connections };
        let schema = json!({"not": {"type": "object", "required": ["forbidden"]}});
        let manifest = json!({"output_schema": schema, "capabilities": ["http"]});
        world
            .engine
            .publish_module(tenant, ("testing", "1"), NODE.clone(), &manifest, &world.actor)
            .await
            .unwrap();
        world
    }

    fn worker(&self, id: &str) -> (watch::Sender<bool>, JoinHandle<()>) {
        let (stop, stopped) = watch::channel(false);
        let config = WorkerConfig { grace: Duration::from_secs(5), ..WorkerConfig::new(id) };
        let (engine, bus, egress) = (self.engine.clone(), self.bus.clone(), self.egress.clone());
        let worker = Worker::new(engine, bus, egress, RUNTIME.clone(), config);
        (stop, tokio::spawn(async move { worker.run(stopped).await.unwrap() }))
    }

    async fn start(&self, state: Value, input: Value) -> ExecutionId {
        let mut fields = json!({"Type": "Task", "Resource": "testing@1", "End": true});
        for (key, value) in state.as_object().unwrap() {
            fields[key] = value.clone();
        }
        self.start_workflow(json!({"StartAt": "S", "States": {"S": fields}}), input).await
    }

    async fn start_workflow(&self, definition: Value, input: Value) -> ExecutionId {
        let deployed = self
            .engine
            .deploy(
                self.tenant,
                "w",
                &definition.to_string(),
                meridian_ir::Format::Json,
                &self.actor,
            )
            .await
            .unwrap();
        let request = StartRequest {
            workflow_id: deployed.workflow_id,
            version: None,
            input: &input,
            actor: &self.actor,
            trace_id: None,
        };
        self.engine.start(self.tenant, request).await.unwrap()
    }

    /// The final status, with the output or the error.
    async fn end(&self, id: ExecutionId) -> (String, Value) {
        for _ in 0..1200 {
            let (status, output, error): (String, Option<String>, Option<Value>) = sqlx::query_as(
                "SELECT status::text, output_ref::text, error FROM executions WHERE id = $1",
            )
            .bind(id.0)
            .fetch_one(&self.admin)
            .await
            .unwrap();
            if status != "running" {
                let value = match output {
                    Some(output) => {
                        let reference = PayloadRef::parse(&output).unwrap();
                        self.engine.payloads().get(&reference).await.unwrap()
                    }
                    None => error.unwrap_or_default(),
                };
                return (status, value);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{id} did not end: {:?}", self.runs(id).await);
    }

    async fn runs(&self, id: ExecutionId) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT format('%s/%s/%s=%s', node_id, iteration_index, attempt, status)
             FROM node_runs WHERE execution_id = $1 ORDER BY node_id, iteration_index, attempt",
        )
        .bind(id.0)
        .fetch_all(&self.admin)
        .await
        .unwrap()
    }

    async fn until_running(&self, id: ExecutionId) {
        while !self.runs(id).await.iter().any(|run| run.ends_with("=running")) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workflow_runs_from_end_to_end() {
    let world = World::new(Duration::from_secs(30)).await;
    let (_a, _b) = (world.worker("a"), world.worker("b"));
    let item = json!({"StartAt": "S", "States": {
        "S": {"Type": "Task", "Resource": "testing@1", "End": true}
    }});
    let map = json!({"StartAt": "M", "States": {
        "M": {"Type": "Map", "Items": "input", "MaxConcurrency": 5, "End": true,
              "ItemProcessor": item}
    }});
    let items: Vec<Value> = (0..30).map(|i| json!(i)).collect();
    let id = world.start_workflow(map, json!(items)).await;
    assert_eq!(world.end(id).await, ("done".into(), json!(items)));
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_of_a_node_become_errors_of_its_state() {
    let world = World::new(Duration::from_secs(30)).await;
    let _worker = world.worker("a");
    let error = async |state: Value, input: Value| {
        let id = world.start(state, input).await;
        world.end(id).await.1["error"].clone()
    };
    let timeout = error(json!({"TimeoutSeconds": 1}), json!({"do": "loop"}));
    let crash = error(json!({}), json!({"do": "panic"}));
    // EXE-006: the output breaks the schema of the manifest.
    let schema = error(json!({}), json!({"forbidden": 1}));
    let call = error(json!({}), json!({"do": "fail"}));
    assert_eq!(timeout.await, "States.Timeout");
    assert_eq!(crash.await, "States.TaskFailed");
    assert_eq!(schema.await, "States.TaskFailed");
    assert_eq!(call.await, "Card.Declined");
}

/// LIFE-006: a node runs for longer than its lease.
#[tokio::test(flavor = "multi_thread")]
async fn a_living_worker_keeps_its_lease() {
    let world = World::new(Duration::from_secs(1)).await;
    let _worker = world.worker("a");
    let id = world.start(json!({"TimeoutSeconds": 3}), json!({"do": "loop"})).await;
    assert_eq!(world.end(id).await.1["error"], "States.Timeout");
    assert_eq!(world.runs(id).await, ["S/0/1=failed"]);
}

/// INV-005, LIFE-002, PROTO-009: the process dies in the middle of a node.
#[tokio::test(flavor = "multi_thread")]
async fn another_worker_takes_over_from_a_dead_one() {
    let world = World::new(Duration::from_secs(1)).await;
    let (_stop, dead) = world.worker("dead");
    let id = world.start(json!({"TimeoutSeconds": 60}), json!({"do": "until-cancelled"})).await;
    world.until_running(id).await;
    dead.abort();
    assert!(dead.await.unwrap_err().is_cancelled());
    let _worker = world.worker("alive");
    for _ in 0..200 {
        if world.runs(id).await == ["S/0/2=running"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(world.runs(id).await, ["S/0/2=running"]);
    world.engine.cancel(world.tenant, id, &world.actor).await.unwrap();
    assert_eq!(world.end(id).await.0, "cancelled");
}

/// LIFE-014, LIFE-015, LIFE-017: the signals reach the node through the bus, long before the
/// next heartbeat.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_is_cancelled_or_killed_while_it_runs() {
    let world = World::new(Duration::from_secs(300)).await;
    let (stop, worker) = world.worker("a");
    let polite = world.start(json!({}), json!({"do": "until-cancelled"})).await;
    world.until_running(polite).await;
    world.engine.cancel(world.tenant, polite, &world.actor).await.unwrap();
    assert_eq!(world.end(polite).await.0, "cancelled");
    assert_eq!(world.runs(polite).await, ["S/0/1=cancelled"]);

    let stuck = world.start(json!({}), json!({"do": "loop"})).await;
    world.until_running(stuck).await;
    world.engine.kill(world.tenant, StopScope::Tenant, &world.actor, "test").await.unwrap();
    assert_eq!(world.end(stuck).await.0, "killed");
    assert_eq!(world.runs(stuck).await, ["S/0/1=interrupted"]);

    // The slot is free: the worker has nothing left to wait for.
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(3), worker).await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_stops_lets_its_nodes_end() {
    let world = World::new(Duration::from_secs(30)).await;
    let (stop, worker) = world.worker("a");
    // The node is compiled for its first run. That time is not what this test is about.
    let first = world.start(json!({}), json!(1)).await;
    world.end(first).await;
    let id = world.start(json!({"TimeoutSeconds": 1}), json!({"do": "loop"})).await;
    world.until_running(id).await;
    stop.send(true).unwrap();
    worker.await.unwrap();
    assert_eq!(world.runs(id).await, ["S/0/1=failed"]);
}

/// PROTO-003, INV-010: from the node to a provider, through the host.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_calls_a_provider_with_a_credential_it_never_sees() {
    let world = World::new(Duration::from_secs(30)).await;
    let _worker = world.worker("a");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let echo = |headers: axum::http::HeaderMap| async move {
        assert_eq!(headers["authorization"], "Bearer hunter2");
        format!("{headers:?}")
    };
    tokio::spawn(async move { axum::serve(listener, axum::Router::new().fallback(echo)).await });
    let connection = NewConnection {
        name: "crm".into(),
        auth: Auth::Bearer,
        egress_scope: EgressScope::new([address.to_string()]).unwrap(),
        secret: Some(Secret::new(b"hunter2".to_vec())),
    };
    world.connections.put(world.tenant, connection, &world.actor).await.unwrap();

    let call = async |url: String| {
        let input = json!({"do": "http", "url": url});
        let id = world.start(json!({"Connection": "crm"}), input).await;
        world.end(id).await.1
    };
    let answer = call(format!("http://{address}/")).await;
    assert_eq!(answer["status"], 200);
    assert!(!answer.to_string().contains("hunter2"));
    let refused = call("http://evil.test/".into()).await;
    assert!(refused["refused"].as_str().unwrap().contains("scope"));
}
