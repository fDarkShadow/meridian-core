// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::HashMap;
use std::sync::Arc;

use futures::stream::{self, StreamExt, TryStreamExt};
use meridian_ir::{canonical_json, content_hash};
use meridian_types::{ExecutionId, TenantId};
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt};
use serde_json::Value;
use uuid::Uuid;

use crate::{EngineError, ModuleRecord, Result};

const PARALLEL_REQUESTS: usize = 32;

/// `DAT-004`: payloads live in the object store, addressed by content under their execution so
/// that purging an execution deletes one prefix.
#[derive(Clone)]
pub struct PayloadStore(Arc<dyn ObjectStore>);

/// The value of an `input_ref` or `output_ref` column.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PayloadRef(String);

impl PayloadRef {
    pub(crate) fn from_column(value: String) -> Self {
        Self(value)
    }

    /// Reads a reference that comes from outside, such as an API response.
    pub fn parse(value: &str) -> Option<Self> {
        let path = value.strip_prefix("obj:payloads/")?;
        (!path.split('/').any(|s| s.is_empty() || s == "." || s == ".."))
            .then(|| Self(value.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn path(&self) -> Path {
        Path::from(self.0.trim_start_matches("obj:"))
    }
}

impl PayloadStore {
    pub fn new(store: Arc<dyn ObjectStore>) -> Self {
        Self(store)
    }

    pub async fn get(&self, reference: &PayloadRef) -> Result<Value> {
        let bytes = self.0.get(&reference.path()).await?.bytes().await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Stores what a trigger received, before any execution exists for it.
    pub async fn put_event(
        &self,
        tenant: TenantId,
        event: Uuid,
        value: &Value,
    ) -> Result<PayloadRef> {
        let mut payloads = Payloads::new(self.clone(), tenant, ExecutionId(event));
        let reference = payloads.put(value);
        payloads.flush().await?;
        Ok(reference)
    }

    pub(crate) async fn put_module(&self, reference: &str, wasm: Vec<u8>) -> Result<()> {
        self.0.put(&PayloadRef(reference.into()).path(), wasm.into()).await?;
        Ok(())
    }

    /// `DAT-013`: the content is checked against the hash that the IR pins.
    pub async fn module(&self, record: &ModuleRecord) -> Result<Vec<u8>> {
        let path = PayloadRef(record.object_ref.clone()).path();
        let wasm = self.0.get(&path).await?.bytes().await?;
        if content_hash(&wasm) != record.hash {
            return Err(EngineError::Corrupt(format!("module {} has other content", record.hash)));
        }
        Ok(wasm.into())
    }

    pub(crate) async fn exists(&self, reference: &PayloadRef) -> Result<bool> {
        match self.0.head(&reference.path()).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn purge(&self, tenant: TenantId, execution: ExecutionId) -> Result<()> {
        let prefix = Path::from(prefix(tenant, execution));
        let objects = self.0.list(Some(&prefix)).map_ok(|object| object.location).boxed();
        self.0.delete_stream(objects).try_collect::<Vec<_>>().await?;
        Ok(())
    }
}

fn prefix(tenant: TenantId, execution: ExecutionId) -> String {
    format!("payloads/{tenant}/{execution}")
}

/// Payloads written by a transaction. They reach the object store before the commit, so a
/// committed reference is never dangling; a rollback only leaves unreferenced objects behind,
/// which the purge of the execution removes.
pub(crate) struct Payloads {
    store: PayloadStore,
    prefix: String,
    known: HashMap<PayloadRef, Value>,
    pending: Vec<(PayloadRef, String)>,
}

impl Payloads {
    pub fn new(store: PayloadStore, tenant: TenantId, execution: ExecutionId) -> Self {
        let prefix = prefix(tenant, execution);
        Self { store, prefix, known: HashMap::new(), pending: Vec::new() }
    }

    pub fn put(&mut self, value: &Value) -> PayloadRef {
        let body = canonical_json(value);
        let hash = content_hash(body.as_bytes());
        let reference = PayloadRef(format!("obj:{}/{hash}", self.prefix));
        if self.known.insert(reference.clone(), value.clone()).is_none() {
            self.pending.push((reference.clone(), body));
        }
        reference
    }

    pub async fn get(&mut self, reference: &PayloadRef) -> Result<Value> {
        if let Some(value) = self.known.get(reference) {
            return Ok(value.clone());
        }
        let value = self.store.get(reference).await?;
        self.known.insert(reference.clone(), value.clone());
        Ok(value)
    }

    pub async fn get_all(&mut self, references: &[PayloadRef]) -> Result<Vec<Value>> {
        let missing: Vec<_> =
            references.iter().filter(|r| !self.known.contains_key(r)).cloned().collect();
        let store = self.store.clone();
        let loaded: Vec<(PayloadRef, Value)> = stream::iter(missing)
            .map(|reference| {
                let store = store.clone();
                async move { store.get(&reference).await.map(|value| (reference, value)) }
            })
            .buffer_unordered(PARALLEL_REQUESTS)
            .try_collect()
            .await?;
        self.known.extend(loaded);
        references
            .iter()
            .map(|r| self.known.get(r).cloned())
            .collect::<Option<_>>()
            .ok_or_else(|| EngineError::Corrupt("a payload disappeared while loading".into()))
    }

    pub async fn flush(&mut self) -> Result<()> {
        let store = &self.store.0;
        stream::iter(std::mem::take(&mut self.pending))
            .map(|(reference, body)| async move {
                store.put(&reference.path(), body.into_bytes().into()).await
            })
            .buffer_unordered(PARALLEL_REQUESTS)
            .try_collect::<Vec<_>>()
            .await?;
        Ok(())
    }
}
