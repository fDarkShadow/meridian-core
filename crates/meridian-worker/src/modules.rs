// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use meridian_engine::{Engine, EngineError, Result};
use meridian_ir::{PayloadSchema, Resource};
use meridian_runtime::{Capabilities, Module, Runtime};
use meridian_types::TenantId;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::OnceCell;

const MAX_LOADED: usize = 256;

/// What a node type declares about itself.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// `EXE-006`
    pub output_schema: Value,
    /// `PROTO-005`
    #[serde(default)]
    pub capabilities: Capabilities,
    #[serde(default)]
    pub limits: NodeLimits,
    #[serde(default)]
    pub description: String,
}

/// The worker lowers what is above its own limits.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeLimits {
    pub memory_mib: Option<usize>,
}

impl Manifest {
    pub fn parse(value: &Value) -> Result<Self> {
        serde_json::from_value(value.clone())
            .map_err(|e| EngineError::Invalid(format!("manifest: {e}")))
    }
}

pub(crate) struct LoadedModule {
    pub module: Module,
    pub manifest: Manifest,
    pub output: PayloadSchema,
}

type Slot = Arc<OnceCell<Arc<LoadedModule>>>;
type Key = (TenantId, Resource);

/// Each module is compiled once, however many runs ask for it at the same time.
#[derive(Clone)]
pub(crate) struct Modules {
    engine: Engine,
    runtime: Runtime,
    slots: Arc<Mutex<HashMap<Key, Slot>>>,
}

impl Modules {
    pub fn new(engine: Engine, runtime: Runtime) -> Self {
        Self { engine, runtime, slots: Arc::default() }
    }

    pub async fn get(&self, tenant: TenantId, resource: &Resource) -> Result<Arc<LoadedModule>> {
        let slot = {
            let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            if slots.len() >= MAX_LOADED {
                slots.clear();
            }
            Arc::clone(slots.entry((tenant, resource.clone())).or_default())
        };
        slot.get_or_try_init(|| self.load(tenant, resource)).await.cloned()
    }

    async fn load(&self, tenant: TenantId, resource: &Resource) -> Result<Arc<LoadedModule>> {
        let record = self.engine.module(tenant, resource).await?;
        let manifest = Manifest::parse(&record.manifest)?;
        let output = PayloadSchema::new(&manifest.output_schema)
            .map_err(|e| EngineError::Invalid(e.to_string()))?;
        let wasm = self.engine.payloads().module(&record).await?;
        let (runtime, granted) = (self.runtime.clone(), manifest.capabilities.clone());
        let module = tokio::task::spawn_blocking(move || runtime.load(&wasm, &granted))
            .await
            .map_err(|_| EngineError::Invalid("the node could not be compiled".into()))?
            .map_err(|e| EngineError::Invalid(e.to_string()))?;
        Ok(Arc::new(LoadedModule { module, manifest, output }))
    }
}
