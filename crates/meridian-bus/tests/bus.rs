#![allow(clippy::unwrap_used, clippy::expect_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use meridian_bus::{Bus, BusConfig, Relay};
use meridian_engine::{
    Claim, Db, Engine, EngineConfig, NewModule, Outcome, PayloadStore, Recorded, SignalKeys,
    StartRequest, StopMode, StopScope,
};
use meridian_testkit::TestDb;
use meridian_types::{Actor, ExecutionId, Secret, TenantId};
use object_store::memory::InMemory;
use serde_json::json;
use sqlx::PgPool;

struct World {
    engine: Engine,
    relay: Relay,
    bus: Bus,
    prefix: String,
    admin: PgPool,
    tenant: TenantId,
    actor: Actor,
}

impl World {
    async fn new() -> Self {
        let test = TestDb::new().await;
        let tenant = TenantId(test.tenant("acme").await);
        let db = Db::connect(test.options.clone(), 5).await.unwrap();
        let keys = SignalKeys::new(vec![("k".into(), Secret::new(vec![7; 32]))]).unwrap();
        let payloads = PayloadStore::new(Arc::new(InMemory::new()));
        let engine = Engine::new(db.clone(), payloads, EngineConfig::new(keys));
        let url = std::env::var("NATS_URL").expect("NATS_URL must point to a NATS server");
        let prefix = format!("test-{}", uuid::Uuid::new_v4().simple());
        let bus = Bus::connect(&BusConfig::new(url, &*prefix)).await.unwrap();
        let relay = Relay::new(db, bus.clone());
        Self {
            engine,
            relay,
            bus,
            prefix,
            admin: test.admin,
            tenant,
            actor: Actor::User("flo".into()),
        }
    }

    async fn start(&self) -> ExecutionId {
        let hash = "a".repeat(64);
        let module = NewModule {
            name: "work",
            version: "1",
            hash: &hash,
            object_ref: "obj:modules/a",
            size_bytes: 1,
            manifest: &json!({"output_schema": {}}),
        };
        self.engine.register_module(self.tenant, module, &self.actor).await.unwrap();
        let definition = json!({"StartAt": "S", "States": {
            "S": {"Type": "Task", "Resource": "work@1", "End": true}
        }});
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
            input: &json!({}),
            actor: &self.actor,
            trace_id: None,
        };
        self.engine.start(self.tenant, request).await.unwrap()
    }

    async fn delete_streams(&self) {
        let client = async_nats::connect(std::env::var("NATS_URL").unwrap()).await.unwrap();
        let jetstream = async_nats::jetstream::new(client);
        for stream in ["dispatch", "notifications"] {
            jetstream.delete_stream(format!("{}-{stream}", self.prefix)).await.unwrap();
        }
    }

    async fn unpublished(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM outbox WHERE published_at IS NULL")
            .fetch_one(&self.admin)
            .await
            .unwrap()
    }
}

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future).await.unwrap()
}

/// LIFE-001, INV-005: a worker dies before it acknowledges. The second delivery does nothing.
#[tokio::test]
async fn a_message_comes_back_until_it_is_acknowledged() {
    let world = World::new().await;
    let id = world.start().await;
    assert!(world.relay.publish_pending().await.unwrap() > 0);
    assert_eq!(world.unpublished().await, 0);

    let mut dispatches = world.bus.dispatches(Duration::from_secs(1), 10).await.unwrap();
    let first = within(dispatches.next()).await.unwrap().unwrap();
    assert_eq!(first.dispatch.key.execution_id, id);
    let claim = world.engine.claim(&first.dispatch, "w1").await.unwrap();
    assert!(matches!(claim, Claim::Run(_)));
    let recorded = world
        .engine
        .complete(world.tenant, &first.dispatch.key, "w1", Outcome::Success(json!(1)))
        .await;
    assert_eq!(recorded.unwrap(), Recorded::Yes);
    drop(first);

    let second = within(dispatches.next()).await.unwrap().unwrap();
    let claim = world.engine.claim(&second.dispatch, "w2").await.unwrap();
    assert!(matches!(claim, Claim::Discard(_)));
    second.ack().await.unwrap();
    let third = tokio::time::timeout(Duration::from_secs(2), dispatches.next()).await;
    assert!(third.is_err(), "acknowledged messages do not come back");
}

/// A relay that dies after publishing publishes again, and JetStream drops the copy.
#[tokio::test]
async fn a_message_published_twice_is_delivered_once() {
    let world = World::new().await;
    world.start().await;
    world.relay.publish_pending().await.unwrap();
    sqlx::query("UPDATE outbox SET published_at = NULL").execute(&world.admin).await.unwrap();
    world.relay.publish_pending().await.unwrap();
    let mut dispatches = world.bus.dispatches(Duration::from_secs(30), 10).await.unwrap();
    within(dispatches.next()).await.unwrap().unwrap().ack().await.unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(1), dispatches.next()).await.is_err());
}

/// LIFE-014, LIFE-015, LIFE-017: every worker hears a signal, whatever its scope.
#[tokio::test]
async fn cancellations_and_events_are_broadcast() {
    let world = World::new().await;
    let id = world.start().await;
    let mut a = world.bus.cancellations().await.unwrap();
    let mut b = world.bus.cancellations().await.unwrap();
    let mut events = world.bus.events(world.tenant, Some(id)).await.unwrap();
    let mut others = world.bus.events(world.tenant, Some(ExecutionId::generate())).await.unwrap();
    world.engine.kill(world.tenant, StopScope::Tenant, &world.actor, "test").await.unwrap();
    world.relay.publish_pending().await.unwrap();
    for stream in [&mut a, &mut b] {
        let signal = within(stream.next()).await.unwrap();
        assert_eq!((signal.tenant_id, signal.mode), (world.tenant, StopMode::Hard));
        assert_eq!((signal.workflow_id, signal.execution_id), (None, None));
    }
    assert_eq!(within(events.next()).await.unwrap().event, "execution.killed");
    assert!(tokio::time::timeout(Duration::from_millis(300), others.next()).await.is_err());
}

/// OBS-004, INV-002: the bus is unreachable. The execution starts anyway and nothing is lost.
#[tokio::test]
async fn an_outage_of_the_bus_loses_nothing() {
    let world = World::new().await;
    // Without its streams, NATS accepts nothing.
    world.delete_streams().await;
    world.start().await;
    let waiting = world.unpublished().await;
    assert!(waiting > 0);
    assert_eq!(world.relay.publish_pending().await.unwrap_or(0), 0);
    assert_eq!(world.unpublished().await, waiting);
}

#[tokio::test]
async fn old_messages_are_trimmed_once_published() {
    let world = World::new().await;
    world.start().await;
    assert_eq!(world.relay.trim(Duration::ZERO).await.unwrap(), 0);
    let published = world.relay.publish_pending().await.unwrap();
    assert_eq!(world.relay.trim(Duration::ZERO).await.unwrap(), published as u64);
}
