// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! `INFRA-014`: a cold move. The tenant is frozen, copied with everything it owns, then unfrozen at
//! its new place.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::{StreamExt, TryStreamExt};
use meridian_engine::{
    record_audit, AuditEntry, AuditResult, Db, Engine, EngineConfig, PayloadStore, SignalKeys,
    StopScope,
};
use meridian_secrets::{generate_key, Keyring, WrappedKey};
use meridian_types::{Actor, TenantId};
use object_store::{ObjectStore, ObjectStoreExt};
use serde::Deserialize;
use serde_json::Value;
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Postgres, Transaction};

use crate::config::{database_options, read, ObjectsConfig};
use crate::Result;

const ACTOR: Actor = Actor::System("admin");
const QUIET_WITHIN: Duration = Duration::from_secs(120);
const BATCH: i64 = 500;
const COPIES: usize = 8;

/// Every table that belongs to a tenant, in the order of the foreign keys. The outbox stays: it is
/// empty once the tenant is quiet.
const TABLES: [(&str, &str); 20] = [
    ("workflow_irs", "hash"),
    ("workflows", "id"),
    ("workflow_versions", "workflow_id, version"),
    ("wasm_modules", "name, version"),
    ("tenant_keys", "version"),
    ("secrets", "id"),
    ("connections", "name"),
    ("role_permissions", "role, permission"),
    // A replay comes after what it replays.
    ("executions", "created_at, id"),
    ("node_runs", "execution_id, node_id, iteration_index, attempt"),
    ("map_state", "execution_id, node_id"),
    ("signals", "execution_id, node_id, iteration_index, attempt"),
    ("emails", "execution_id, node_id, iteration_index, attempt, recipient"),
    ("triggers", "id"),
    ("trigger_events", "id"),
    ("export_cursors", "sink"),
    ("egress_usage", "hour, host"),
    ("egress_alerts", "kind, host, period"),
    ("audit_heads", "tenant_id"),
    ("audit_log", "seq"),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlaceConfig {
    owner_database_url_file: PathBuf,
    objects: ObjectsConfig,
    keyring_file: PathBuf,
}

/// What a tenant leaves or reaches: the database, the objects and the keys of one engine.
pub struct Place {
    database: PgConnectOptions,
    objects: Arc<dyn ObjectStore>,
    keyring: Keyring,
}

impl Place {
    pub async fn open(path: &Path) -> Result<Self> {
        let config: PlaceConfig = read(path)?;
        Ok(Self {
            database: database_options(&config.owner_database_url_file)?,
            objects: config.objects.open()?,
            keyring: Keyring::read(&config.keyring_file)?,
        })
    }

    async fn connect(&self) -> Result<PgConnection> {
        Ok(PgConnection::connect_with(&self.database).await?)
    }

    /// Refuses the starts and the changes, then kills what runs (`LIFE-017`). Returns once nothing
    /// is left to publish, or fails and leaves the tenant frozen.
    pub async fn freeze(&self, tenant: TenantId, motif: &str) -> Result<()> {
        let mut connection = self.connect().await?;
        let mut tx = begin(&mut connection, tenant).await?;
        let found =
            sqlx::query("UPDATE tenants SET frozen_at = coalesce(frozen_at, now()) WHERE id = $1")
                .bind(tenant.0)
                .execute(&mut *tx)
                .await?;
        if found.rows_affected() == 0 {
            return Err(format!("tenant {tenant} not found").into());
        }
        audit(&mut tx, tenant, "tenant:freeze", Some(motif)).await?;
        tx.commit().await?;

        // A kill signs nothing.
        let keys = SignalKeys::new(vec![("unused".into(), generate_key())])?;
        let db = Db::connect(self.database.clone(), 1).await?;
        let objects = PayloadStore::new(Arc::clone(&self.objects));
        let engine = Engine::new(db, objects, EngineConfig::new(keys));
        engine.kill(tenant, StopScope::Tenant, &ACTOR, motif).await?;

        let quiet = async {
            while !self.is_quiet(&mut connection, tenant).await? {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Ok(())
        };
        tokio::time::timeout(QUIET_WITHIN, quiet).await.unwrap_or_else(|_| {
            Err("the relay did not publish the last messages of the tenant: is it running?".into())
        })
    }

    async fn is_quiet(&self, connection: &mut PgConnection, tenant: TenantId) -> Result<bool> {
        let mut tx = begin(connection, tenant).await?;
        Ok(is_quiet(&mut tx, tenant).await?)
    }

    pub async fn unfreeze(&self, tenant: TenantId) -> Result<()> {
        let mut connection = self.connect().await?;
        let mut tx = begin(&mut connection, tenant).await?;
        sqlx::query("UPDATE tenants SET frozen_at = NULL WHERE id = $1")
            .bind(tenant.0)
            .execute(&mut *tx)
            .await?;
        audit(&mut tx, tenant, "tenant:unfreeze", None).await?;
        Ok(tx.commit().await?)
    }

    /// Returns how many rows and objects were copied. The source is only read: it stays frozen,
    /// and complete.
    pub async fn move_tenant(&self, to: &Self, tenant: TenantId) -> Result<String> {
        let (mut source, mut target) = (self.connect().await?, to.connect().await?);
        let mut source =
            source.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY").await?;
        enter(&mut source, tenant).await?;
        let mut target = begin(&mut target, tenant).await?;
        sqlx::query("SELECT set_config('app.moving_tenant', $1, true)")
            .bind(tenant.0.to_string())
            .execute(&mut *target)
            .await?;
        let known: bool = sqlx::query_scalar("SELECT EXISTS (SELECT FROM tenants WHERE id = $1)")
            .bind(tenant.0)
            .fetch_one(&mut *target)
            .await?;
        if known {
            return Err("the tenant already exists there".into());
        }

        let frozen: Option<bool> =
            sqlx::query_scalar("SELECT frozen_at IS NOT NULL FROM tenants WHERE id = $1")
                .bind(tenant.0)
                .fetch_optional(&mut *source)
                .await?;
        if frozen != Some(true) || !is_quiet(&mut source, tenant).await? {
            return Err("freeze the tenant first".into());
        }
        let columns = "SELECT array_agg(concat_ws(' ', table_name, column_name, udt_name)
                                        ORDER BY table_name, column_name)
                       FROM information_schema.columns WHERE table_schema = 'public'";
        let columns: (Vec<String>, Vec<String>) = (
            sqlx::query_scalar(columns).fetch_one(&mut *source).await?,
            sqlx::query_scalar(columns).fetch_one(&mut *target).await?,
        );
        if columns.0 != columns.1 {
            return Err("the two engines must run the same version".into());
        }

        // The objects first: a reference that is committed always leads somewhere.
        let objects = self.copy_objects(to, tenant).await?;
        let mut rows = 0;
        copy(&mut source, &mut target, "tenants", "id", tenant, |tenant| {
            tenant["frozen_at"] = Value::Null;
            Ok(())
        })
        .await?;
        for (table, order) in TABLES {
            rows += copy(&mut source, &mut target, table, order, tenant, |row| {
                match table {
                    // The version does not exist yet.
                    "workflows" => row["current_version"] = Value::Null,
                    "tenant_keys" => self.rewrap(to, tenant, row)?,
                    _ => {}
                }
                Ok(())
            })
            .await?;
        }
        set_current_versions(&mut source, &mut target, tenant).await?;
        let broken: Option<i64> =
            sqlx::query_scalar("SELECT audit_first_broken_seq()").fetch_one(&mut *target).await?;
        if let Some(seq) = broken {
            return Err(format!("the audit chain is broken at entry {seq}").into());
        }
        audit(&mut target, tenant, "tenant:move", None).await?;
        sqlx::query("UPDATE tenants SET frozen_at = now() WHERE id = $1")
            .bind(tenant.0)
            .execute(&mut *target)
            .await?;
        target.commit().await?;
        Ok(format!("{rows} rows, {objects} objects"))
    }

    fn rewrap(&self, to: &Self, tenant: TenantId, row: &mut Value) -> Result<()> {
        #[derive(Deserialize)]
        struct Row {
            version: i32,
            kek_id: String,
            wrapped_key: String,
        }
        let stored = Row::deserialize(&*row)?;
        let wrapped = stored.wrapped_key.strip_prefix("\\x").and_then(from_hex);
        let wrapped = wrapped.ok_or("a wrapped key is not in hexadecimal")?;
        let key = WrappedKey { version: stored.version, kek_id: stored.kek_id, wrapped };
        let key = key.rewrap(tenant, &self.keyring, &to.keyring)?;
        row["kek_id"] = key.kek_id.into();
        let digits: String = key.wrapped.iter().map(|byte| format!("{byte:02x}")).collect();
        row["wrapped_key"] = format!("\\x{digits}").into();
        Ok(())
    }

    async fn copy_objects(&self, to: &Self, tenant: TenantId) -> Result<usize> {
        let mut copied = 0;
        for kind in ["modules", "payloads"] {
            let prefix = object_store::path::Path::from(format!("{kind}/{tenant}"));
            copied += self
                .objects
                .list(Some(&prefix))
                .map(|object| async {
                    let path = object?.location;
                    let content = self.objects.get(&path).await?.bytes().await?;
                    to.objects.put(&path, content.into()).await
                })
                .buffer_unordered(COPIES)
                .try_fold(0, |count, _| async move { Ok(count + 1) })
                .await?;
        }
        Ok(copied)
    }
}

async fn begin(
    connection: &mut PgConnection,
    tenant: TenantId,
) -> Result<Transaction<'_, Postgres>> {
    let mut tx = connection.begin().await?;
    enter(&mut tx, tenant).await?;
    Ok(tx)
}

/// The owner of the schema is under the row-level security too.
async fn enter(connection: &mut PgConnection, tenant: TenantId) -> Result<()> {
    sqlx::query("SELECT set_config('app.tenant_id', $1, true)")
        .bind(tenant.0.to_string())
        .execute(connection)
        .await?;
    Ok(())
}

async fn is_quiet(connection: &mut PgConnection, tenant: TenantId) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT FROM executions WHERE tenant_id = $1 AND status = 'running')
            AND NOT EXISTS (SELECT FROM outbox WHERE tenant_id = $1 AND published_at IS NULL)",
    )
    .bind(tenant.0)
    .fetch_one(connection)
    .await
}

async fn audit(
    connection: &mut PgConnection,
    tenant: TenantId,
    action: &str,
    motif: Option<&str>,
) -> Result<()> {
    let resource = format!("tenant:{tenant}");
    let result = AuditResult::Success;
    let entry = AuditEntry { actor: &ACTOR, action, resource, result, motif, trace_id: None };
    Ok(record_audit(connection, tenant, entry).await?)
}

async fn copy(
    source: &mut PgConnection,
    target: &mut PgConnection,
    table: &str,
    order: &str,
    tenant: TenantId,
    change: impl Fn(&mut Value) -> Result<()>,
) -> Result<u64> {
    let key = if table == "tenants" { "id" } else { "tenant_id" };
    let read = format!(
        "DECLARE rows CURSOR FOR SELECT to_jsonb(t) FROM {table} t WHERE {key} = $1 ORDER BY {order}"
    );
    let write =
        format!("INSERT INTO {table} SELECT * FROM jsonb_populate_recordset(NULL::{table}, $1)");
    sqlx::query(AssertSqlSafe(read)).bind(tenant.0).execute(&mut *source).await?;
    let mut copied = 0;
    loop {
        let mut rows: Vec<Value> =
            sqlx::query_scalar(AssertSqlSafe(format!("FETCH {BATCH} FROM rows")))
                .fetch_all(&mut *source)
                .await?;
        if rows.is_empty() {
            break;
        }
        rows.iter_mut().try_for_each(&change)?;
        let written = sqlx::query(AssertSqlSafe(write.as_str())).bind(Value::Array(rows));
        copied += written.execute(&mut *target).await?.rows_affected();
    }
    sqlx::query("CLOSE rows").execute(source).await?;
    Ok(copied)
}

async fn set_current_versions(
    source: &mut PgConnection,
    target: &mut PgConnection,
    tenant: TenantId,
) -> Result<()> {
    let versions: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_agg(jsonb_build_object('id', id, 'version', current_version))
         FROM workflows WHERE tenant_id = $1 AND current_version IS NOT NULL",
    )
    .bind(tenant.0)
    .fetch_one(source)
    .await?;
    sqlx::query(
        "UPDATE workflows w SET current_version = v.version
         FROM jsonb_to_recordset($2) AS v(id uuid, version integer)
         WHERE w.tenant_id = $1 AND w.id = v.id",
    )
    .bind(tenant.0)
    .bind(versions.unwrap_or(Value::Array(Vec::new())))
    .execute(target)
    .await?;
    Ok(())
}

fn from_hex(digits: &str) -> Option<Vec<u8>> {
    let byte = |pair: &[u8]| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok();
    digits.as_bytes().chunks(2).map(byte).collect()
}
