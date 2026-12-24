// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! The real processes, killed at the worst moment.

#![allow(clippy::unwrap_used, clippy::zombie_processes)]

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::{Json, Router};
use base64::prelude::{Engine as _, BASE64_STANDARD};
use meridian_testkit::{node, IdentityProvider, TestDb, AUDIENCE};
use reqwest::Method;
use serde_json::{json, Value};
use uuid::Uuid;

const BINARY: &str = env!("CARGO_BIN_EXE_meridian-core");
const SECRET: &str = "hunter2-hunter2";

struct Process(Child);

impl Process {
    /// Ends as the platform ends a pod.
    async fn terminate(&mut self) -> bool {
        let id = self.0.id().to_string();
        assert!(Command::new("kill").args(["-TERM", &id]).status().unwrap().success());
        for _ in 0..300 {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status.success();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct World {
    directory: PathBuf,
    url: String,
    idp: IdentityProvider,
    tenant: Uuid,
    client: reqwest::Client,
}

async fn login(test: &TestDb, creates_tenants: bool) -> reqwest::Url {
    let name = format!("login_{}", Uuid::new_v4().simple());
    let run = async |sql: String| {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&test.admin).await.unwrap();
    };
    run(format!("CREATE ROLE {name} LOGIN PASSWORD 'login' IN ROLE meridian_app")).await;
    if creates_tenants {
        run(format!("GRANT SELECT, INSERT, UPDATE ON tenants TO {name}")).await;
    } else {
        run(format!("GRANT meridian_system TO {name}")).await;
    }
    let mut url: reqwest::Url = std::env::var("DATABASE_URL").unwrap().parse().unwrap();
    url.set_path(test.options.get_database().unwrap());
    url.set_username(&name).unwrap();
    url.set_password(Some("login")).unwrap();
    url
}

impl World {
    async fn new() -> Self {
        let test = TestDb::new().await;
        let idp = IdentityProvider::start().await;
        let directory = std::env::temp_dir().join(format!("meridian-{}", Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let file = |name: &str, content: &str| {
            let path = directory.join(name);
            std::fs::write(&path, content).unwrap();
            path
        };
        // Logins with no more rights than in production, where neither is a superuser.
        let (owner, engine) = (login(&test, true).await, login(&test, false).await);
        let keyring = Command::new(BINARY).args(["new-keyring", "--id", "a"]).output().unwrap();
        let keyring = String::from_utf8(keyring.stdout).unwrap();
        let config = json!({
            "listen": "127.0.0.1:0",
            "database": {"url_file": file("database", engine.as_str()), "max_connections": 8},
            "nats": {
                "url": std::env::var("NATS_URL").unwrap(),
                "prefix": format!("test-{}", Uuid::new_v4().simple()),
            },
            "objects": {"type": "directory", "path": directory.join("objects")},
            "keyring_file": file("keyring", &keyring),
            "signal_keys_file": file("signals", &keyring),
            "auth": {"issuers": [{"issuer": idp.issuer, "audience": AUDIENCE}]},
            "worker": {"lease_seconds": 3, "allow_insecure_egress": true},
            "sinks": [
                {"name": "file", "to": {"type": "file", "path": directory.join("audit.jsonl")}},
            ],
        });
        file("owner", owner.as_str());
        let mut world = Self {
            directory,
            url: String::new(),
            idp,
            tenant: Uuid::now_v7(),
            client: reqwest::Client::new(),
        };
        let port = {
            let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            free.local_addr().unwrap().port()
        };
        world.url = format!("http://127.0.0.1:{port}");
        let mut api = config.clone();
        api["listen"] = json!(format!("127.0.0.1:{port}"));
        std::fs::write(world.directory.join("api.json"), api.to_string()).unwrap();
        std::fs::write(world.directory.join("worker.json"), config.to_string()).unwrap();
        world
    }

    fn create_tenant(&self) {
        let created = Command::new(BINARY)
            .args(["create-tenant", "--name", "acme", "--admin-role", "admin"])
            .args(["--id", &self.tenant.to_string(), "--owner-database-url-file"])
            .arg(self.directory.join("owner"))
            .output()
            .unwrap();
        assert!(created.status.success(), "{}", String::from_utf8_lossy(&created.stderr));
        assert_eq!(String::from_utf8(created.stdout).unwrap().trim(), self.tenant.to_string());
    }

    fn start(&self, config: &str, roles: &str) -> Process {
        let logs = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.directory.join("logs"))
            .unwrap();
        let child = Command::new(BINARY)
            .args(["serve", "--roles", roles, "--config"])
            .arg(self.directory.join(config))
            .env("MERIDIAN_LOG", "debug")
            .stdout(Stdio::null())
            .stderr(logs)
            .spawn();
        Process(child.unwrap())
    }

    async fn ask(&self, method: Method, path: &str, body: Value) -> Value {
        let claims = json!({"sub": "flo", "tenant_id": self.tenant, "roles": ["admin"]});
        let request = self.client.request(method, format!("{}{path}", self.url));
        let request = request.bearer_auth(self.idp.token(&claims));
        let request = request.header("content-type", "application/json").body(body.to_string());
        let response = request.send().await.unwrap();
        let status = response.status();
        let body = response.bytes().await.unwrap();
        assert!(status.is_success(), "{path}: {}", String::from_utf8_lossy(&body));
        serde_json::from_slice(&body).unwrap_or_default()
    }

    async fn ready(&self) {
        for _ in 0..300 {
            if let Ok(response) = self.client.get(format!("{}/readyz", self.url)).send().await {
                assert!(response.status().is_success());
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("not ready: {}", self.story());
    }

    /// The warnings and what the processes said about themselves.
    fn story(&self) -> String {
        let logs = self.read("logs");
        let told = |line: &&str| !line.contains("\"DEBUG\"") && !line.contains("async_nats");
        logs.lines().filter(told).collect::<Vec<_>>().join("\n")
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.directory.join(name)).unwrap_or_default()
    }
}

/// What the outside world received: the item, the idempotency key and the credential.
type Received = Arc<Mutex<Vec<(u64, String, String)>>>;

/// Never answers the first call for the item 2.
async fn provider(received: Received) -> String {
    async fn call(
        State(received): State<Received>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        let item = body["item"].as_u64().unwrap();
        let header = |name: &str| headers[name].to_str().unwrap().to_string();
        let first = {
            let mut received = received.lock().unwrap();
            let first = received.iter().all(|(other, ..)| *other != item);
            received.push((item, header("idempotency-key"), header("authorization")));
            first
        };
        if item == 2 && first {
            std::future::pending::<()>().await;
        }
        Json(json!({"done": item}))
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(call).with_state(received);
    tokio::spawn(async move { axum::serve(listener, router).await });
    url
}

/// INV-003, INV-004, INV-005, INV-007, INV-008
#[tokio::test]
async fn an_execution_survives_the_death_of_every_process() {
    let world = World::new().await;
    world.create_tenant();
    world.create_tenant();
    let received = Received::default();
    let provider = provider(Arc::clone(&received)).await;
    let control = "api,reconciler,relay,scheduler,triggers,exporter,detector,janitor";
    let mut api = world.start("api.json", control);
    let mut worker = world.start("worker.json", "worker");
    world.ready().await;

    let manifest: Value =
        serde_json::from_str(include_str!("../../../nodes/http-request/manifest.json")).unwrap();
    let component = BASE64_STANDARD.encode(node("http-request"));
    let module = json!({"manifest": manifest, "component": component});
    world.ask(Method::PUT, "/v1/node-types/http-request/1.0.0", module).await;
    let host = provider.strip_prefix("http://").unwrap();
    let connection = json!({"auth": {"type": "bearer"}, "egress_scope": [host], "secret": SECRET});
    world.ask(Method::PUT, "/v1/connections/provider", connection).await;
    let definition = json!({"StartAt": "Each", "States": {"Each": {
        "Type": "Map", "Items": "input.items", "End": true,
        "ItemProcessor": {"StartAt": "Call", "States": {"Call": {
            "Type": "Task", "Resource": "http-request@1.0.0", "Connection": "provider",
            "Parameters": {
                "method": "POST", "url": provider, "body": {"item.$": "input"}
            },
            "Retry": [{"ErrorEquals": ["States.ALL"], "IntervalSeconds": 1, "MaxAttempts": 3}],
            "End": true
        }}}
    }}});
    let workflow = world.ask(Method::PUT, "/v1/workflows/w", definition).await;
    let path = format!("/v1/workflows/{}/executions", workflow["id"].as_str().unwrap());
    let execution = world.ask(Method::POST, &path, json!({"input": {"items": [1, 2, 3]}})).await;
    let execution = format!("/v1/executions/{}", execution["id"].as_str().unwrap());

    let hanging = || received.lock().unwrap().iter().any(|(item, ..)| *item == 2);
    for _ in 0..600 {
        if hanging() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(hanging(), "{}", world.story());
    worker.0.kill().unwrap();
    api.0.kill().unwrap();
    api.0.wait().unwrap();
    let mut api = world.start("api.json", control);
    let mut worker = world.start("worker.json", "worker");
    world.ready().await;

    let mut status = json!(null);
    for _ in 0..600 {
        status = world.ask(Method::GET, &execution, json!(null)).await["status"].clone();
        if status != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(status, "done", "{}", world.story());
    let output = world.ask(Method::GET, &format!("{execution}/payloads"), json!(null)).await;
    let done: Vec<_> = output["output"]["value"].as_array().unwrap().iter().collect();
    assert_eq!(done.iter().map(|d| &d["body"]["done"]).collect::<Vec<_>>(), [1, 2, 3]);

    let received = received.lock().unwrap().clone();
    let keys = |item: u64| -> Vec<_> {
        received.iter().filter(|(other, ..)| *other == item).map(|(_, key, _)| key).collect()
    };
    assert!(keys(2).len() >= 2);
    assert!(keys(2).windows(2).all(|pair| pair[0] == pair[1]), "the provider can recognize it");
    assert_ne!(keys(1)[0], keys(3)[0]);
    assert!(received.iter().all(|(_, _, credential)| *credential == format!("Bearer {SECRET}")));

    assert!(api.terminate().await, "{}", world.story());
    assert!(worker.terminate().await, "{}", world.story());
    let (logs, audit) = (world.read("logs"), world.read("audit.jsonl"));
    assert!(audit.contains("execution:start"), "{audit}");
    for text in [logs, audit] {
        assert!(!text.contains(SECRET) && !text.contains(":login@"));
    }
    std::fs::remove_dir_all(&world.directory).unwrap();
}
