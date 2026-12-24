#![allow(dead_code, clippy::unwrap_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::{Arc, LazyLock};

use meridian_api::{router, Api};
use meridian_auth::{AuthConfig, Authenticator, Permission, Roles};
use meridian_bus::{Bus, BusConfig};
use meridian_engine::{Db, Engine, EngineConfig, PayloadStore, SignalKeys};
use meridian_runtime::Runtime;
use meridian_secrets::{Connections, Keyring, PostgresSecrets};
use meridian_testkit::{IdentityProvider, TestDb, AUDIENCE};
use meridian_triggers::Triggers;
use meridian_types::{Actor, Secret, TenantId};
use object_store::memory::InMemory;
use reqwest::Method;
use serde_json::{json, Value};

pub const KEYRING: &str =
    r#"{"keys": [{"id": "a", "key": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="}]}"#;
static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().unwrap());

pub struct World {
    pub url: String,
    pub idp: IdentityProvider,
    pub api: Api,
    pub admin: sqlx::PgPool,
    pub tenant: TenantId,
    pub other: TenantId,
    client: reqwest::Client,
}

impl World {
    pub async fn new() -> Self {
        let test = TestDb::new().await;
        let tenant = TenantId(test.tenant("acme").await);
        let other = TenantId(test.tenant("other").await);
        let db = Db::connect(test.options.clone(), 8).await.unwrap();
        let keys = SignalKeys::new(vec![("k".into(), Secret::new(vec![7; 32]))]).unwrap();
        let payloads = PayloadStore::new(Arc::new(InMemory::new()));
        let engine = Engine::new(db.clone(), payloads, EngineConfig::new(keys));
        let roles = Roles::new(db.clone());
        let everything = Permission::ALL.iter().copied().collect();
        for tenant in [tenant, other] {
            roles.set(tenant, "admin", &everything, &Actor::System("test")).await.unwrap();
        }
        let viewer = [Permission::WorkflowRead, Permission::ExecutionRead].into();
        roles.set(tenant, "viewer", &viewer, &Actor::System("test")).await.unwrap();
        let idp = IdentityProvider::start().await;
        let config = json!({"issuers": [{"issuer": idp.issuer, "audience": AUDIENCE}]});
        let config: AuthConfig = serde_json::from_value(config).unwrap();
        let secrets = PostgresSecrets::new(db.clone(), Keyring::parse(KEYRING).unwrap());
        let nats = std::env::var("NATS_URL").unwrap();
        let prefix = format!("test-{}", uuid::Uuid::new_v4().simple());
        let bus = Bus::connect(&BusConfig::new(nats, prefix)).await.unwrap();
        let api = Api {
            bus,
            triggers: Triggers::new(engine.clone(), secrets.clone()),
            engine,
            authenticator: Authenticator::new(config, roles.clone()).unwrap(),
            roles,
            connections: Connections::new(db, secrets),
            runtime: RUNTIME.clone(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let service = router(api.clone());
        tokio::spawn(async move { axum::serve(listener, service).await });
        let client = reqwest::Client::new();
        Self { url, idp, api, admin: test.admin, tenant, other, client }
    }

    pub fn token(&self, tenant: TenantId, role: &str) -> String {
        self.idp.token(&json!({"sub": "flo", "tenant_id": tenant, "roles": [role]}))
    }

    pub async fn call(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut request = self.client.request(method, format!("{}{path}", self.url));
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        if let Some(body) = body {
            request = request.header("content-type", "application/json").body(body.to_string());
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        let body = response.bytes().await.unwrap();
        let text = || json!(String::from_utf8_lossy(&body));
        (status, serde_json::from_slice(&body).unwrap_or_else(|_| text()))
    }

    /// As an administrator of the tenant.
    pub async fn ask(&self, method: Method, path: &str, body: Value) -> (u16, Value) {
        let token = self.token(self.tenant, "admin");
        self.call(method, path, Some(&token), Some(body)).await
    }

    pub async fn get(&self, path: &str) -> Value {
        let token = self.token(self.tenant, "admin");
        let (status, body) = self.call(Method::GET, path, Some(&token), None).await;
        assert_eq!(status, 200, "{path}: {body}");
        body
    }

    /// Deploys and gives the id of the workflow.
    pub async fn deploy(&self, name: &str, definition: Value) -> String {
        let (status, body) =
            self.ask(Method::PUT, &format!("/v1/workflows/{name}"), definition).await;
        assert_eq!(status, 200, "{body}");
        body["id"].as_str().unwrap().to_string()
    }

    pub async fn start(&self, workflow: &str, input: Value) -> String {
        let path = format!("/v1/workflows/{workflow}/executions");
        let (status, body) = self.ask(Method::POST, &path, json!({ "input": input })).await;
        assert_eq!(status, 201, "{body}");
        body["id"].as_str().unwrap().to_string()
    }
}

pub fn waiting() -> Value {
    json!({"StartAt": "Ask", "States": {
        "Ask": {"Type": "Macro", "Macro": "Approval", "With": {"TimeoutSeconds": 3600}, "End": true}
    }})
}
