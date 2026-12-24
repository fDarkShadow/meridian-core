// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::path::Path;

use base64::prelude::{Engine as _, BASE64_STANDARD};
use meridian_auth::{Permission, Roles};
use meridian_engine::{Db, Limits};
use meridian_secrets::generate_key;
use meridian_types::{Actor, TenantId};
use serde_json::json;
use sqlx::{Connection, PgConnection};
use uuid::Uuid;
use wit_component::ComponentEncoder;

use crate::config::{database_options, Config};
use crate::Result;

/// `DET-008`
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum Plan {
    /// Only the limits of the platform.
    Standard,
    Free,
}

pub async fn create_tenant(
    owner: &Path,
    id: Uuid,
    name: &str,
    admin_role: &str,
    plan: Plan,
) -> Result<()> {
    let limits = match plan {
        Plan::Standard => Limits::default(),
        Plan::Free => Limits::FREE,
    };
    let options = database_options(owner)?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let mut tx = connection.begin().await?;
    // The row-level security applies to the owner of the schema too.
    sqlx::query("SELECT set_config('app.tenant_id', $1, true)")
        .bind(id.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO tenants (id, name, max_running_nodes, max_executions_per_day, max_map_items,
                              max_execution_seconds)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (id) DO UPDATE
         SET max_running_nodes = excluded.max_running_nodes,
             max_executions_per_day = excluded.max_executions_per_day,
             max_map_items = excluded.max_map_items,
             max_execution_seconds = excluded.max_execution_seconds",
    )
    .bind(id)
    .bind(name)
    .bind(limits.max_running_nodes)
    .bind(limits.max_executions_per_day)
    .bind(limits.max_map_items)
    .bind(limits.max_execution_seconds)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    connection.close().await?;
    let roles = Roles::new(Db::connect(options, 1).await?);
    let everything = Permission::ALL.iter().copied().collect();
    roles.set(TenantId(id), admin_role, &everything, &Actor::System("admin")).await?;
    Ok(())
}

/// `INFRA-011`
pub async fn check_objects(config: &Config) -> Result<()> {
    let missing = config.engine(config.db().await?)?.missing_objects().await?;
    for (tenant, reference) in &missing {
        println!("{tenant} {reference}");
    }
    match missing.len() {
        0 => Ok(()),
        count => Err(format!("{count} objects are missing").into()),
    }
}

pub async fn rotate_keys(config: &Config) -> Result<u64> {
    Ok(config.secrets(config.db().await?)?.rotate_key_encryption_key().await?)
}

#[allow(clippy::disallowed_methods)]
pub fn new_keyring(id: &str) -> String {
    let key = BASE64_STANDARD.encode(generate_key().expose_secret());
    json!({"keys": [{"id": id, "key": key}]}).to_string()
}

pub fn pack_node(module: &Path, component: &Path) -> Result<()> {
    let module = std::fs::read(module)?;
    let packed = ComponentEncoder::default().module(&module)?.validate(true).encode()?;
    std::fs::write(component, packed)?;
    Ok(())
}
