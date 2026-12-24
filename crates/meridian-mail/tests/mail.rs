#![allow(clippy::unwrap_used, clippy::disallowed_methods)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use meridian_engine::{Db, Engine, EngineConfig, PayloadStore, SignalKeys, Signaled, StartRequest};
use meridian_ir::Format;
use meridian_mail::{Mailer, MailerConfig, TemConfig, TemSender};
use meridian_testkit::TestDb;
use meridian_types::{Actor, ExecutionId, Secret, TenantId};
use object_store::memory::InMemory;
use serde_json::{json, Value};

/// The key and the body of each request.
type Emails = Vec<(String, Value)>;

/// What the provider got, and what it answers.
#[derive(Clone)]
struct Provider(Arc<Mutex<(Emails, StatusCode)>>);

impl Provider {
    async fn receive(
        State(this): State<Self>,
        headers: HeaderMap,
        body: Json<Value>,
    ) -> StatusCode {
        let mut state = this.0.lock().unwrap();
        let key = headers["x-auth-token"].to_str().unwrap().to_string();
        state.0.push((key, body.0));
        state.1
    }

    fn answers(&self, status: StatusCode) {
        self.0.lock().unwrap().1 = status;
    }

    fn emails(&self) -> Emails {
        self.0.lock().unwrap().0.clone()
    }
}

struct World {
    test: TestDb,
    engine: Engine,
    tenant: TenantId,
    provider: Provider,
    mailer: Mailer,
}

impl World {
    async fn new() -> Self {
        let test = TestDb::new().await;
        let tenant = TenantId(test.tenant("acme").await);
        let db = Db::connect(test.options.clone(), 10).await.unwrap();
        let keys = SignalKeys::new(vec![("k".into(), Secret::new(vec![7; 32]))]).unwrap();
        let payloads = PayloadStore::new(Arc::new(InMemory::new()));
        let engine = Engine::new(db, payloads, EngineConfig::new(keys));

        let provider = Provider(Arc::new(Mutex::new((Vec::new(), StatusCode::OK))));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/emails", listener.local_addr().unwrap());
        let router = Router::new().route("/emails", post(Provider::receive));
        let router = router.with_state(provider.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        let sender = TemSender::new(TemConfig {
            endpoint,
            project_id: "project".into(),
            secret_key: Secret::new("tem-key".into()),
            from: "no-reply@meridian.example".into(),
        })
        .unwrap();
        let config = MailerConfig {
            answer_url: "https://api.example/answer".into(),
            operators: vec!["ops@meridian.example".into()],
        };
        let mailer = Mailer::new(engine.clone(), Arc::new(sender), config);
        Self { test, engine, tenant, provider, mailer }
    }

    async fn ask(&self) -> ExecutionId {
        let definition = json!({"StartAt": "Ask", "States": {
            "Ask": {"Type": "Macro", "Macro": "Approval", "End": true, "With": {
                "TimeoutSeconds": 3600, "Message": "Ship order 7?",
                "Notify": ["a@example.com", "b@example.com"]}}
        }});
        let (definition, actor) = (definition.to_string(), Actor::User("flo".into()));
        let deployed = self.engine.deploy(self.tenant, "ship", &definition, Format::Json, &actor);
        let deployed = deployed.await.unwrap();
        let request = StartRequest {
            workflow_id: deployed.workflow_id,
            version: None,
            input: &json!({}),
            actor: &actor,
            trace_id: None,
        };
        self.engine.start(self.tenant, request).await.unwrap()
    }

    async fn statuses(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT status::text FROM emails ORDER BY recipient")
            .fetch_all(&self.test.admin)
            .await
            .unwrap()
    }
}

fn token(email: &Value) -> String {
    let text = email["text"].as_str().unwrap();
    let link = text.lines().find(|line| line.starts_with("https://api.example/answer#")).unwrap();
    link.split_once('#').unwrap().1.to_string()
}

/// INFRA-012, LIFE-019
#[tokio::test]
async fn people_receive_a_link_that_answers() {
    let world = World::new().await;
    world.ask().await;
    let (a, b) = tokio::join!(world.mailer.send_pending(), world.mailer.send_pending());
    assert_eq!(a.unwrap() + b.unwrap(), 2, "each address once, with two mailers");
    assert_eq!(world.mailer.send_pending().await.unwrap(), 0);

    let emails = world.provider.emails();
    let mut to: Vec<_> = emails.iter().map(|(_, email)| email["to"][0]["email"].clone()).collect();
    to.sort_by_key(ToString::to_string);
    assert_eq!(to, ["a@example.com", "b@example.com"]);
    let (key, email) = &emails[0];
    assert_eq!(key, "tem-key");
    assert_eq!(email["subject"], "Your answer is needed: ship");
    assert!(email["text"].as_str().unwrap().starts_with("Ship order 7?"));

    let token = token(email);
    let question = world.engine.question(&token).await.unwrap().unwrap();
    assert_eq!(question.message.as_deref(), Some("Ship order 7?"));
    let answer = world.engine.signal(&token, json!({"approved": true})).await.unwrap();
    assert_eq!(answer, Signaled::Accepted);
    assert_eq!(world.engine.question(&token).await.unwrap(), None);
    let stored = "SELECT count(*) FROM emails e WHERE to_jsonb(e)::text LIKE '%' || $1 || '%'";
    let stored: i64 =
        sqlx::query_scalar(stored).bind(&token).fetch_one(&world.test.admin).await.unwrap();
    assert_eq!(stored, 0, "LIFE-022: the link is not stored");
}

/// INFRA-012
#[tokio::test]
async fn an_email_waits_for_the_provider_but_not_for_a_dead_question() {
    let world = World::new().await;
    let execution = world.ask().await;
    world.provider.answers(StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(world.mailer.send_pending().await.unwrap(), 0);
    assert_eq!(world.statuses().await, ["pending", "pending"]);
    world.provider.answers(StatusCode::OK);
    assert_eq!(world.mailer.send_pending().await.unwrap(), 0, "it waits before it tries again");

    let later = "UPDATE emails SET retry_at = now() WHERE recipient = 'a@example.com'";
    sqlx::query(later).execute(&world.test.admin).await.unwrap();
    assert_eq!(world.mailer.send_pending().await.unwrap(), 1);

    let scope = meridian_engine::StopScope::Execution(execution);
    world.engine.kill(world.tenant, scope, &Actor::System("test"), "test").await.unwrap();
    sqlx::query("UPDATE emails SET retry_at = now()").execute(&world.test.admin).await.unwrap();
    assert_eq!(world.mailer.send_pending().await.unwrap(), 0);
    assert_eq!(world.statuses().await, ["sent", "failed"]);
}

/// INFRA-012, DET-001
#[tokio::test]
async fn the_operators_hear_once_about_an_alert() {
    let world = World::new().await;
    sqlx::query(
        "INSERT INTO egress_alerts (tenant_id, kind, host, period, observed, expected)
         VALUES ($1, 'rate_hour', 'api.example', now(), 9000, 10)",
    )
    .bind(world.tenant.0)
    .execute(&world.test.admin)
    .await
    .unwrap();
    world.provider.answers(StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(world.mailer.send_pending().await.unwrap(), 0);
    world.provider.answers(StatusCode::OK);
    assert_eq!(world.mailer.send_pending().await.unwrap(), 1);
    assert_eq!(world.mailer.send_pending().await.unwrap(), 0);
    let (_, email) = world.provider.emails().pop().unwrap();
    assert_eq!(email["to"][0]["email"], "ops@meridian.example");
    assert!(email["text"].as_str().unwrap().contains("Observed: 9000"));
}
