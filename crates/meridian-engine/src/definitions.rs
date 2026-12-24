// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::HashMap;

use meridian_ir::{
    content_hash, CompileError, CompiledIr, Draft, Format, Macros, NodeType, PayloadSchema,
    Resource,
};
use meridian_types::{Actor, TenantId, WorkflowId};
use serde_json::Value;
use sqlx::PgConnection;

use crate::audit::{self, AuditEntry, AuditResult};
use crate::{Engine, EngineError, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deployed {
    pub workflow_id: WorkflowId,
    pub version: i32,
    pub ir_hash: String,
}

/// A node type to register. The blob is already in the object store.
#[derive(Clone, Debug)]
pub struct NewModule<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub hash: &'a str,
    pub object_ref: &'a str,
    pub size_bytes: i64,
    pub manifest: &'a Value,
}

/// A registered node type, as a worker needs it.
#[derive(Clone, Debug, PartialEq)]
pub struct ModuleRecord {
    pub hash: String,
    pub object_ref: String,
    pub manifest: Value,
}

impl From<CompileError> for EngineError {
    fn from(e: CompileError) -> Self {
        Self::Invalid(e.to_string())
    }
}

impl Engine {
    /// Compiles without storing anything.
    pub async fn validate(
        &self,
        tenant: TenantId,
        source: &str,
        format: Format,
    ) -> Result<CompiledIr> {
        let mut tx = self.db.tenant(tenant).await?;
        compile(&mut tx, source, format).await
    }

    /// Compiles a definition, stores its IR under its hash and makes it the current version of
    /// the workflow `name`. Deploying the current definition again changes nothing.
    pub async fn deploy(
        &self,
        tenant: TenantId,
        name: &str,
        source: &str,
        format: Format,
        actor: &Actor,
    ) -> Result<Deployed> {
        let mut tx = self.db.tenant(tenant).await?;
        let compiled = compile(&mut tx, source, format).await?;
        sqlx::query(
            "INSERT INTO workflow_irs (tenant_id, hash, ir) VALUES ($1, $2, $3)
             ON CONFLICT DO NOTHING",
        )
        .bind(tenant.0)
        .bind(&compiled.hash)
        .bind(&compiled.canonical)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO workflows (tenant_id, name) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(tenant.0)
        .bind(name)
        .execute(&mut *tx)
        .await?;
        let (id, current, current_hash): (uuid::Uuid, i32, Option<String>) = sqlx::query_as(
            "SELECT w.id, (SELECT coalesce(max(version), 0) FROM workflow_versions v
                           WHERE v.workflow_id = w.id),
                    (SELECT ir_hash::text FROM workflow_versions v
                     WHERE v.workflow_id = w.id AND v.version = w.current_version)
             FROM workflows w WHERE w.name = $1 FOR UPDATE",
        )
        .bind(name)
        .fetch_one(&mut *tx)
        .await?;
        let workflow_id = WorkflowId(id);
        if current_hash.as_deref() == Some(&*compiled.hash) {
            return Ok(Deployed { workflow_id, version: current, ir_hash: compiled.hash });
        }
        let version = current + 1;
        sqlx::query(
            "INSERT INTO workflow_versions (tenant_id, workflow_id, version, ir_hash)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(tenant.0)
        .bind(id)
        .bind(version)
        .bind(&compiled.hash)
        .execute(&mut *tx)
        .await?;
        point_to(&mut tx, tenant, workflow_id, version, "workflow:deploy", actor).await?;
        tx.commit().await?;
        Ok(Deployed { workflow_id, version, ir_hash: compiled.hash })
    }

    /// `DAT-013`: a rollback only moves a pointer.
    pub async fn set_current_version(
        &self,
        tenant: TenantId,
        workflow: WorkflowId,
        version: i32,
        actor: &Actor,
    ) -> Result<()> {
        let mut tx = self.db.tenant(tenant).await?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM workflow_versions WHERE workflow_id = $1 AND version = $2)",
        )
        .bind(workflow.0)
        .bind(version)
        .fetch_one(&mut *tx)
        .await?;
        if !exists {
            return Err(EngineError::NotFound(format!("version {version} of workflow {workflow}")));
        }
        point_to(&mut tx, tenant, workflow, version, "workflow:rollback", actor).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Stores the content of a node type, then registers it.
    pub async fn publish_module(
        &self,
        tenant: TenantId,
        (name, version): (&str, &str),
        wasm: Vec<u8>,
        manifest: &Value,
        actor: &Actor,
    ) -> Result<String> {
        let hash = content_hash(&wasm);
        let object_ref = format!("obj:modules/{tenant}/{hash}");
        let size_bytes = i64::try_from(wasm.len()).unwrap_or(i64::MAX);
        self.payloads.put_module(&object_ref, wasm).await?;
        let module =
            NewModule { name, version, hash: &hash, object_ref: &object_ref, size_bytes, manifest };
        self.register_module(tenant, module, actor).await?;
        Ok(hash)
    }

    pub async fn module(&self, tenant: TenantId, resource: &Resource) -> Result<ModuleRecord> {
        let mut tx = self.db.tenant(tenant).await?;
        let row: Option<(String, String, Value)> = sqlx::query_as(
            "SELECT hash::text, object_ref::text, manifest FROM wasm_modules
             WHERE name = $1 AND version = $2 AND hash = $3",
        )
        .bind(&resource.name)
        .bind(&resource.version)
        .bind(&resource.hash)
        .fetch_optional(&mut *tx)
        .await?;
        row.map(|(hash, object_ref, manifest)| ModuleRecord { hash, object_ref, manifest })
            .ok_or_else(|| {
                EngineError::NotFound(format!("node type {}@{}", resource.name, resource.version))
            })
    }

    /// `EXE-006`: a node type without an output schema is refused.
    pub async fn register_module(
        &self,
        tenant: TenantId,
        module: NewModule<'_>,
        actor: &Actor,
    ) -> Result<()> {
        let schema = module.manifest.get("output_schema").unwrap_or(&Value::Null);
        PayloadSchema::new(schema)
            .map_err(|e| EngineError::Invalid(format!("output_schema: {e}")))?;
        let mut tx = self.db.tenant(tenant).await?;
        let inserted = sqlx::query(
            "INSERT INTO wasm_modules
               (tenant_id, name, version, hash, object_ref, size_bytes, manifest)
             VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
        )
        .bind(tenant.0)
        .bind(module.name)
        .bind(module.version)
        .bind(module.hash)
        .bind(module.object_ref)
        .bind(module.size_bytes)
        .bind(module.manifest)
        .execute(&mut *tx)
        .await?;
        let id = format!("{}@{}", module.name, module.version);
        if inserted.rows_affected() == 0 {
            return Err(EngineError::Conflict(format!(
                "node type {id} exists: versions are immutable"
            )));
        }
        let entry = AuditEntry {
            actor,
            action: "module:register",
            resource: format!("module:{id}"),
            result: AuditResult::Success,
            motif: None,
            trace_id: None,
        };
        audit::record(&mut tx, tenant, entry).await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn compile(
    connection: &mut PgConnection,
    source: &str,
    format: Format,
) -> Result<CompiledIr> {
    let draft = Draft::parse(source, format, &Macros::default())?;
    let mut registry = HashMap::new();
    for (name, version) in draft.resources() {
        let row: Option<(String, Value)> = sqlx::query_as(
            "SELECT hash::text, manifest -> 'output_schema' FROM wasm_modules
             WHERE name = $1 AND version = $2",
        )
        .bind(&name)
        .bind(&version)
        .fetch_optional(&mut *connection)
        .await?;
        if let Some((hash, output_schema)) = row {
            registry.insert((name, version), NodeType { hash, output_schema });
        }
    }
    Ok(draft.compile(&registry)?)
}

async fn point_to(
    connection: &mut PgConnection,
    tenant: TenantId,
    workflow: WorkflowId,
    version: i32,
    action: &str,
    actor: &Actor,
) -> Result<()> {
    sqlx::query("UPDATE workflows SET current_version = $2 WHERE id = $1")
        .bind(workflow.0)
        .bind(version)
        .execute(&mut *connection)
        .await?;
    let entry = AuditEntry {
        actor,
        action,
        resource: format!("workflow:{workflow}@{version}"),
        result: AuditResult::Success,
        motif: None,
        trace_id: None,
    };
    audit::record(connection, tenant, entry).await
}
