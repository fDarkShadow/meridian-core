#![allow(clippy::unwrap_used, clippy::expect_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::Arc;
use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use meridian_bus::{Bus, BusConfig};
use meridian_engine::{Db, Engine, EngineConfig, PayloadStore, ScheduleWindow, SignalKeys};
use meridian_secrets::{Keyring, PostgresSecrets};
use meridian_testkit::TestDb;
use meridian_triggers::{Config, NewTrigger, Received, Scheduler, TriggerError, Triggers};
use meridian_types::{Actor, Secret, TenantId, WorkflowId};
use object_store::memory::InMemory;
use serde_json::{json, Value};
use tokio::sync::watch;
use uuid::Uuid;

const KEYRING: &str =
    r#"{"keys": [{"id": "a", "key": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="}]}"#;
const SECRET: &str = "a long enough secret";

struct World {
    triggers: Triggers,
    db: Db,
    admin: sqlx::PgPool,
    tenant: TenantId,
    workflow: WorkflowId,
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
        let secrets = PostgresSecrets::new(db.clone(), Keyring::parse(KEYRING).unwrap());
        let actor = Actor::User("flo".into());
        let definition =
            json!({"StartAt": "S", "States": {"S": {"Type": "Pass", "End": true}}}).to_string();
        let deployed = engine
            .deploy(tenant, "w", &definition, meridian_ir::Format::Json, &actor)
            .await
            .unwrap();
        let triggers = Triggers::new(engine, secrets);
        let workflow = deployed.workflow_id;
        Self { triggers, db, admin: test.admin, tenant, workflow, actor }
    }

    async fn put(&self, config: Value, secret: Option<&str>) -> Result<Uuid, TriggerError> {
        let new = NewTrigger {
            workflow_id: self.workflow,
            config: serde_json::from_value::<Config>(config).unwrap(),
            enabled: true,
            secret: secret.map(|s| Secret::new(s.as_bytes().to_vec())),
        };
        Ok(self.triggers.put(self.tenant, "t", new, &self.actor).await?.id)
    }

    async fn webhook(&self, extra: Value) -> Uuid {
        let mut config = json!({
            "kind": "webhook",
            "signature": {"type": "hmac", "header": "X-Signature", "prefix": "sha256="},
        });
        config.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        self.put(config, Some(SECRET)).await.unwrap()
    }

    async fn deliver(
        &self,
        id: Uuid,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Result<Received, TriggerError> {
        let mac = Hmac::<sha2::Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
        let mac = mac.chain_update(body).finalize().into_bytes();
        let signature = format!("sha256={}", hex::encode(mac));
        let header = |name: &str| {
            let all = headers.iter().copied().chain([("x-signature", signature.as_str())]);
            all.into_iter()
                .find(|(known, _)| known.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.to_string())
        };
        self.triggers.receive(self.tenant, id, header, body.as_bytes()).await
    }

    async fn count(&self, table: &'static str) -> i64 {
        let query = sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}"));
        sqlx::query_scalar(query).fetch_one(&self.admin).await.unwrap()
    }

    /// Makes the schedule due one minute ago.
    async fn make_due(&self, id: Uuid) -> ScheduleWindow {
        let window = sqlx::query_scalar(
            "UPDATE triggers SET next_fire_at = date_trunc('minute', now()) - interval '1 minute'
             WHERE id = $1 RETURNING next_fire_at",
        )
        .bind(id)
        .fetch_one(&self.admin)
        .await
        .unwrap();
        ScheduleWindow { tenant_id: self.tenant, schedule_id: id, window }
    }
}

/// LIFE-026
#[tokio::test]
async fn an_event_is_stored_before_the_answer_and_starts_later() {
    let world = World::new().await;
    let id = world.webhook(json!({"headers": ["X-Event"]})).await;
    let received = world.deliver(id, &[("x-event", "push")], r#"{"ref": "main"}"#).await.unwrap();
    assert!(matches!(received, Received::Accepted(_)));
    assert_eq!((world.count("trigger_events").await, world.count("executions").await), (1, 0));

    // Several processes, one execution.
    let (a, b) = tokio::join!(world.triggers.start_pending(), world.triggers.start_pending());
    a.unwrap();
    b.unwrap();
    assert_eq!(world.count("executions").await, 1);
    let events = world.triggers.events(world.tenant, "t").await.unwrap();
    assert_eq!(events[0].status, "started");
    let started_by: String = sqlx::query_scalar("SELECT started_by FROM executions")
        .fetch_one(&world.admin)
        .await
        .unwrap();
    assert_eq!(started_by, "system:webhook");
    assert_eq!(world.triggers.start_pending().await.unwrap(), 0);
}

/// LIFE-026: nothing is accepted that is not stored.
#[tokio::test]
async fn an_event_that_cannot_be_stored_is_not_accepted() {
    let world = World::new().await;
    let id = world.webhook(json!({})).await;
    sqlx::query("REVOKE INSERT ON trigger_events FROM meridian_app")
        .execute(&world.admin)
        .await
        .unwrap();
    assert!(world.deliver(id, &[], "{}").await.is_err());
    sqlx::query("GRANT INSERT ON trigger_events TO meridian_app")
        .execute(&world.admin)
        .await
        .unwrap();
    assert!(matches!(world.deliver(id, &[], "{}").await.unwrap(), Received::Accepted(_)));
}

/// LIFE-027
#[tokio::test]
async fn a_repeated_delivery_counts_once() {
    let world = World::new().await;
    let id = world.webhook(json!({"idempotency_header": "X-Delivery"})).await;
    let first = [("x-delivery", "1")];
    let (a, b) = tokio::join!(world.deliver(id, &first, "{}"), world.deliver(id, &first, "{}"));
    let duplicates = [a.unwrap(), b.unwrap()].iter().filter(|r| **r == Received::Duplicate).count();
    assert_eq!(duplicates, 1);
    // The same content under another identity is another event.
    assert_ne!(world.deliver(id, &[("x-delivery", "2")], "{}").await.unwrap(), Received::Duplicate);

    // Without an identity, the content decides, for a while.
    assert_ne!(world.deliver(id, &[], "[1]").await.unwrap(), Received::Duplicate);
    assert_eq!(world.deliver(id, &[], "[1]").await.unwrap(), Received::Duplicate);
    sqlx::query("UPDATE trigger_events SET received_at = now() - interval '2 hours'")
        .execute(&world.admin)
        .await
        .unwrap();
    assert_ne!(world.deliver(id, &[], "[1]").await.unwrap(), Received::Duplicate);
    assert_eq!(world.deliver(id, &first, "{}").await.unwrap(), Received::Duplicate);
}

#[tokio::test]
async fn a_call_that_is_not_signed_is_refused() {
    let world = World::new().await;
    let id = world.webhook(json!({})).await;
    let refused = |result| matches!(result, Err(TriggerError::Refused));
    assert!(refused(world.deliver(id, &[("x-signature", "sha256=00")], "{}").await));
    assert!(refused(world.triggers.receive(world.tenant, id, |_| None, b"{}").await));
    assert!(refused(world.deliver(Uuid::new_v4(), &[], "{}").await));
    let stranger = TenantId::generate();
    assert!(refused(world.triggers.receive(stranger, id, |_| None, b"{}").await));
    assert_eq!(world.count("trigger_events").await, 0);
}

#[tokio::test]
async fn a_trigger_is_checked_when_it_is_written() {
    let world = World::new().await;
    let signature = json!({"type": "token", "header": "X-Token"});
    let webhook = json!({"kind": "webhook", "signature": signature});
    assert!(world.put(webhook.clone(), None).await.is_err(), "no secret");
    assert!(world.put(webhook.clone(), Some("short")).await.is_err());
    let leaking = json!({"kind": "webhook", "signature": signature, "headers": ["x-token"]});
    assert!(world.put(leaking, Some(SECRET)).await.is_err());
    let id = world.put(webhook.clone(), Some(SECRET)).await.unwrap();
    assert_eq!(world.put(webhook, None).await.unwrap(), id, "the secret stays");
    let schedule = json!({"kind": "schedule", "cron": "* * * * *"});
    assert!(world.put(schedule, None).await.is_err(), "another kind under the same name");
    assert!(world.triggers.delete(world.tenant, "t", &world.actor).await.unwrap());
    assert_eq!(world.count("secrets").await, 0);
    let schedule = json!({"kind": "schedule", "cron": "nope"});
    assert!(world.put(schedule, None).await.is_err());
}

/// LIFE-029
#[tokio::test]
async fn a_window_fires_once_with_two_schedulers() {
    let world = World::new().await;
    let url = std::env::var("NATS_URL").expect("NATS_URL must point to a NATS server");
    let prefix = format!("test-{}", Uuid::new_v4().simple());
    let bus = Bus::connect(&BusConfig::new(&*url, &*prefix)).await.unwrap();
    let schedule = json!({"kind": "schedule", "cron": "0 0 1 1 *", "data": {"report": "sales"}});
    let id = world.put(schedule, None).await.unwrap();
    let due = world.make_due(id).await;

    let (one, two) = (
        Scheduler::new(world.db.clone(), bus.clone()),
        Scheduler::new(world.db.clone(), bus.clone()),
    );
    let mut leader = one.lead().await.unwrap().unwrap();
    assert!(two.lead().await.unwrap().is_none(), "one leads");
    assert_eq!(one.tick(&mut leader).await.unwrap(), 1);
    leader.rollback().await.unwrap();
    // The next leader announces the window again: nobody has claimed it.
    let mut leader = two.lead().await.unwrap().unwrap();
    assert_eq!(two.tick(&mut leader).await.unwrap(), 1);

    let (stop, stopped) = watch::channel(false);
    let claims = (world.triggers.clone(), world.triggers.clone());
    let (first, second) = (bus.clone(), bus.clone());
    let other = stopped.clone();
    let consumers = (
        tokio::spawn(async move { claims.0.claim_windows(&first, stopped).await }),
        tokio::spawn(async move { claims.1.claim_windows(&second, other).await }),
    );
    for _ in 0..100 {
        if world.count("trigger_events").await > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(two.tick(&mut leader).await.unwrap(), 0, "the schedule moved on");
    assert!(!world.triggers.fire(due).await.unwrap(), "a late message changes nothing");
    stop.send(true).unwrap();
    consumers.0.await.unwrap().unwrap();
    consumers.1.await.unwrap().unwrap();

    world.triggers.start_pending().await.unwrap();
    assert_eq!((world.count("trigger_events").await, world.count("executions").await), (1, 1));
    let jetstream = async_nats::jetstream::new(async_nats::connect(url).await.unwrap());
    for stream in ["dispatch", "notifications", "schedules"] {
        jetstream.delete_stream(format!("{prefix}-{stream}")).await.unwrap();
    }
}

#[tokio::test]
async fn an_event_waits_for_its_workflow_to_work_again() {
    let world = World::new().await;
    let id = world.webhook(json!({})).await;
    world.deliver(id, &[], "{}").await.unwrap();
    sqlx::query("REVOKE INSERT ON executions FROM meridian_app")
        .execute(&world.admin)
        .await
        .unwrap();
    world.triggers.start_pending().await.unwrap();
    let events = world.triggers.events(world.tenant, "t").await.unwrap();
    assert!(events[0].status == "pending" && events[0].error.is_some());
    sqlx::query("GRANT INSERT ON executions TO meridian_app").execute(&world.admin).await.unwrap();
    sqlx::query("UPDATE trigger_events SET retry_at = now()").execute(&world.admin).await.unwrap();
    world.triggers.start_pending().await.unwrap();
    assert_eq!(world.count("executions").await, 1);
}
