// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::path::Path;

use base64::prelude::{Engine as _, BASE64_STANDARD};
use meridian_auth::{Permission, Roles};
use meridian_engine::Db;
use meridian_secrets::generate_key;
use meridian_types::{Actor, TenantId};
use serde_json::json;
use sqlx::{Connection, PgConnection};
use uuid::Uuid;
use wit_component::ComponentEncoder;

use crate::config::{database_options, Config};
use crate::Result;

pub async fn create_tenant(owner: &Path, id: Uuid, name: &str, admin_role: &str) -> Result<()> {
    let options = database_options(owner)?;
    let mut connection = PgConnection::connect_with(&options).await?;
    sqlx::query("INSERT INTO tenants (id, name) VALUES ($1, $2) ON CONFLICT (id) DO NOTHING")
        .bind(id)
        .bind(name)
        .execute(&mut connection)
        .await?;
    connection.close().await?;
    let roles = Roles::new(Db::connect(options, 1).await?);
    let everything = Permission::ALL.iter().copied().collect();
    roles.set(TenantId(id), admin_role, &everything, &Actor::System("admin")).await?;
    Ok(())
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
