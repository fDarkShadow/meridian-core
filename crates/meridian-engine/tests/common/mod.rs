#![allow(dead_code, clippy::unwrap_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::Arc;

use meridian_engine::{
    Assignment, Claim, Db, Dispatch, Engine, EngineConfig, Message, NewModule, Outcome, PayloadRef,
    PayloadStore, Recorded, SignalKeys, StartRequest,
};
use meridian_ir::Format;
use meridian_testkit::TestDb;
use meridian_types::{Actor, ExecutionId, NodeRunKey, Secret, TenantId, WorkflowId};
use object_store::memory::InMemory;
use serde_json::{json, Value};
use sqlx::PgPool;

pub const WORKER: &str = "worker-1";

/// An engine on its own database. Nothing runs in the background: a test decides when each
/// message is delivered.
pub struct World {
    pub engine: Engine,
    pub admin: PgPool,
    pub tenant: TenantId,
    pub actor: Actor,
}

impl World {
    pub async fn new() -> Self {
        Self::with(EngineConfig::new(signal_keys(&["k1"]))).await
    }

    pub async fn with(config: EngineConfig) -> Self {
        let test = TestDb::new().await;
        let tenant = TenantId(test.tenant("acme").await);
        let db = Db::connect(test.options.clone(), 5).await.unwrap();
        let engine = Engine::new(db, PayloadStore::new(Arc::new(InMemory::new())), config);
        let world = Self { engine, admin: test.admin, tenant, actor: Actor::User("flo".into()) };
        world.register("work", "1").await;
        world
    }

    pub async fn register(&self, name: &str, version: &str) {
        let hash = "a".repeat(64);
        let module = NewModule {
            name,
            version,
            hash: &hash,
            object_ref: "obj:modules/a",
            size_bytes: 1,
            manifest: &json!({"output_schema": {}}),
        };
        self.engine.register_module(self.tenant, module, &self.actor).await.unwrap();
    }

    pub async fn deploy(&self, definition: &Value) -> WorkflowId {
        let source = definition.to_string();
        let deployed =
            self.engine.deploy(self.tenant, "w", &source, Format::Json, &self.actor).await;
        deployed.unwrap().workflow_id
    }

    pub async fn start(&self, definition: &Value, input: Value) -> ExecutionId {
        let workflow_id = self.deploy(definition).await;
        self.start_deployed(workflow_id, input).await
    }

    pub async fn start_deployed(&self, workflow_id: WorkflowId, input: Value) -> ExecutionId {
        let request = StartRequest {
            workflow_id,
            version: None,
            input: &input,
            actor: &self.actor,
            trace_id: None,
        };
        self.engine.start(self.tenant, request).await.unwrap()
    }

    /// Takes the messages waiting in the outbox, as the relay would.
    pub async fn dispatches(&self) -> Vec<Dispatch> {
        let rows: Vec<(i64, Value)> = sqlx::query_as(
            "UPDATE outbox SET published_at = now()
             WHERE published_at IS NULL AND subject LIKE 'dispatch.%' RETURNING id, payload",
        )
        .fetch_all(&self.admin)
        .await
        .unwrap();
        let mut rows = rows;
        rows.sort_by_key(|(id, _)| *id);
        rows.into_iter()
            .map(|(_, payload)| match serde_json::from_value(payload).unwrap() {
                Message::Dispatch(dispatch) => dispatch,
                other => panic!("not a dispatch: {other:?}"),
            })
            .collect()
    }

    pub async fn claim(&self, dispatch: &Dispatch) -> Assignment {
        match self.engine.claim(dispatch, WORKER).await.unwrap() {
            Claim::Run(assignment) => *assignment,
            Claim::Later => panic!("{} has to wait", dispatch.key),
            Claim::Discard(reason) => panic!("{} was discarded: {reason}", dispatch.key),
        }
    }

    pub async fn complete(&self, key: &NodeRunKey, outcome: Outcome) -> Recorded {
        self.engine.complete(self.tenant, key, WORKER, outcome).await.unwrap()
    }

    /// Delivers messages until none is left. Returns how many nodes ran.
    pub async fn drain(&self, mut node: impl FnMut(&Assignment) -> Outcome) -> usize {
        let mut ran = 0;
        loop {
            let dispatches = self.dispatches().await;
            if dispatches.is_empty() {
                return ran;
            }
            for dispatch in dispatches {
                let assignment = self.claim(&dispatch).await;
                let outcome = node(&assignment);
                assert_eq!(self.complete(&assignment.key, outcome).await, Recorded::Yes);
                ran += 1;
            }
        }
    }

    pub fn engine_key(&self, execution_id: ExecutionId, node: &str, attempt: u32) -> NodeRunKey {
        NodeRunKey { execution_id, node_id: node.into(), iteration_index: 0, attempt }
    }

    pub async fn status(&self, id: ExecutionId) -> String {
        sqlx::query_scalar("SELECT status::text FROM executions WHERE id = $1")
            .bind(id.0)
            .fetch_one(&self.admin)
            .await
            .unwrap()
    }

    pub async fn output(&self, id: ExecutionId) -> Value {
        let reference: Option<String> =
            sqlx::query_scalar("SELECT output_ref::text FROM executions WHERE id = $1")
                .bind(id.0)
                .fetch_one(&self.admin)
                .await
                .unwrap();
        let reference = PayloadRef::parse(&reference.unwrap()).unwrap();
        self.engine.payloads().get(&reference).await.unwrap()
    }

    pub async fn error(&self, id: ExecutionId) -> Value {
        sqlx::query_scalar("SELECT error FROM executions WHERE id = $1")
            .bind(id.0)
            .fetch_one(&self.admin)
            .await
            .unwrap()
    }

    /// `node/iteration/attempt=status` for every run, in order.
    pub async fn runs(&self, id: ExecutionId) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT format('%s/%s/%s=%s', node_id, iteration_index, attempt, status)
             FROM node_runs WHERE execution_id = $1
             ORDER BY node_id COLLATE \"C\", iteration_index, attempt",
        )
        .bind(id.0)
        .fetch_all(&self.admin)
        .await
        .unwrap()
    }

    pub async fn sql(&self, statement: &'static str, id: ExecutionId) {
        sqlx::query(statement).bind(id.0).execute(&self.admin).await.unwrap();
    }

    pub async fn count(&self, query: &'static str, id: ExecutionId) -> i64 {
        sqlx::query_scalar(query).bind(id.0).fetch_one(&self.admin).await.unwrap()
    }
}

/// Newest first. The same id always gives the same key.
pub fn signal_keys(ids: &[&str]) -> SignalKeys {
    let key = |id: &&str| (id.to_string(), Secret::new(id.repeat(32).into_bytes()));
    SignalKeys::new(ids.iter().map(key).collect()).unwrap()
}

pub fn task(extra: Value) -> Value {
    merge(json!({"Type": "Task", "Resource": "work@1", "End": true}), extra)
}

/// `Next` in `extra` replaces `End`.
pub fn merge(mut state: Value, extra: Value) -> Value {
    let fields = state.as_object_mut().unwrap();
    for (key, value) in extra.as_object().unwrap() {
        if key == "Next" {
            fields.remove("End");
        }
        fields.insert(key.clone(), value.clone());
    }
    state
}

pub fn single(state: Value) -> Value {
    json!({"StartAt": "S", "States": {"S": state}})
}

pub fn ok(value: Value) -> Outcome {
    Outcome::Success(value)
}

pub fn fail(error: &str) -> Outcome {
    Outcome::Failure(meridian_engine::Failure::new(error, "it broke"))
}
