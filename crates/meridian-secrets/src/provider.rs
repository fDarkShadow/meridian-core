// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::fmt;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::FutureExt;
use meridian_engine::Db;
use meridian_types::{Secret, TenantId};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::{crypto, Keyring, Result, SecretError};

/// `SEC-001`: the only form of a secret in the database, the IR and the logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SecretRef(Uuid);

impl SecretRef {
    pub fn parse(text: &str) -> Option<Self> {
        text.strip_prefix("secret:")?.parse().ok().map(Self)
    }
}

impl fmt::Display for SecretRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "secret:{}", self.0)
    }
}

/// `SEC-002`: where secrets are kept is a detail behind this interface.
pub trait SecretProvider: Send + Sync + 'static {
    /// The material lives in memory for as long as the caller keeps it: use it, then drop it.
    fn resolve(
        &self,
        tenant: TenantId,
        reference: SecretRef,
    ) -> BoxFuture<'_, Result<Secret<Vec<u8>>>>;

    /// Creates the secret, or replaces its material (`SEC-013`).
    fn store(
        &self,
        tenant: TenantId,
        reference: Option<SecretRef>,
        material: Secret<Vec<u8>>,
    ) -> BoxFuture<'_, Result<SecretRef>>;

    fn delete(&self, tenant: TenantId, reference: SecretRef) -> BoxFuture<'_, Result<()>>;
}

/// `SEC-003`: envelope encryption in Postgres. A key per tenant encrypts the secrets; the
/// key-encryption key encrypts the keys of the tenants.
#[derive(Clone)]
pub struct PostgresSecrets {
    db: Db,
    keyring: Arc<Keyring>,
}

fn key_context(tenant: TenantId, version: i32, kek_id: &str) -> String {
    format!("meridian/tenant-key/1\n{tenant}\n{version}\n{kek_id}")
}

fn secret_context(tenant: TenantId, id: Uuid, key_version: i32) -> String {
    format!("meridian/secret/1\n{tenant}\n{id}\n{key_version}")
}

fn unwrap_key(
    keyring: &Keyring,
    tenant: TenantId,
    version: i32,
    kek_id: &str,
    wrapped: &[u8],
) -> Result<Secret<Vec<u8>>> {
    let kek = keyring.get(kek_id).ok_or_else(|| {
        SecretError::Invalid(format!("the keyring has no key-encryption key `{kek_id}`"))
    })?;
    crypto::open(kek, &key_context(tenant, version, kek_id), wrapped)
}

/// The key of a tenant, as stored in `tenant_keys`.
#[derive(Clone, Debug)]
pub struct WrappedKey {
    pub version: i32,
    pub kek_id: String,
    pub wrapped: Vec<u8>,
}

impl WrappedKey {
    /// Wraps the key again, for a platform that has another keyring.
    pub fn rewrap(&self, tenant: TenantId, from: &Keyring, to: &Keyring) -> Result<Self> {
        let key = unwrap_key(from, tenant, self.version, &self.kek_id, &self.wrapped)?;
        let (kek_id, kek) = to.newest();
        let wrapped = crypto::seal(kek, &key_context(tenant, self.version, kek_id), &key)?;
        Ok(Self { version: self.version, kek_id: kek_id.into(), wrapped })
    }
}

impl PostgresSecrets {
    pub fn new(db: Db, keyring: Keyring) -> Self {
        Self { db, keyring: Arc::new(keyring) }
    }

    fn unwrap_key(
        &self,
        tenant: TenantId,
        version: i32,
        kek_id: &str,
        wrapped: &[u8],
    ) -> Result<Secret<Vec<u8>>> {
        unwrap_key(&self.keyring, tenant, version, kek_id, wrapped)
    }

    /// The newest key of the tenant, created on first use.
    async fn current_key(
        &self,
        connection: &mut PgConnection,
        tenant: TenantId,
    ) -> Result<(i32, Secret<Vec<u8>>)> {
        let newest = "SELECT version, kek_id, wrapped_key FROM tenant_keys
                      ORDER BY version DESC LIMIT 1";
        let mut row: Option<(i32, String, Vec<u8>)> =
            sqlx::query_as(newest).fetch_optional(&mut *connection).await?;
        if row.is_none() {
            self.add_key(connection, tenant, 1).await?;
            row = sqlx::query_as(newest).fetch_optional(&mut *connection).await?;
        }
        let (version, kek_id, wrapped) =
            row.ok_or_else(|| SecretError::NotFound(format!("the key of tenant {tenant}")))?;
        Ok((version, self.unwrap_key(tenant, version, &kek_id, &wrapped)?))
    }

    async fn add_key(
        &self,
        connection: &mut PgConnection,
        tenant: TenantId,
        version: i32,
    ) -> Result<()> {
        let (kek_id, kek) = self.keyring.newest();
        let context = key_context(tenant, version, kek_id);
        sqlx::query(
            "INSERT INTO tenant_keys (tenant_id, version, kek_id, wrapped_key)
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(tenant.0)
        .bind(version)
        .bind(kek_id)
        .bind(crypto::seal(kek, &context, &crypto::generate_key())?)
        .execute(connection)
        .await?;
        Ok(())
    }

    /// Wraps the keys of every tenant with the newest key-encryption key. No secret is encrypted
    /// again, and the old key can leave the keyring afterwards. Returns how many keys changed.
    pub async fn rotate_key_encryption_key(&self) -> Result<u64> {
        let (newest_id, _) = self.keyring.newest();
        let mut tx = self.db.system().await?;
        let stale: Vec<(Uuid, i32)> =
            sqlx::query_as("SELECT tenant_id, version FROM tenant_keys WHERE kek_id <> $1")
                .bind(newest_id)
                .fetch_all(&mut *tx)
                .await?;
        drop(tx);
        let mut rotated = 0;
        for (tenant, version) in stale {
            let tenant = TenantId(tenant);
            let mut tx = self.db.tenant(tenant).await?;
            let (kek_id, wrapped): (String, Vec<u8>) = sqlx::query_as(
                "SELECT kek_id, wrapped_key FROM tenant_keys WHERE version = $1 FOR UPDATE",
            )
            .bind(version)
            .fetch_one(&mut *tx)
            .await?;
            let old = WrappedKey { version, kek_id, wrapped };
            let new = old.rewrap(tenant, &self.keyring, &self.keyring)?;
            rotated += sqlx::query(
                "UPDATE tenant_keys SET kek_id = $2, wrapped_key = $3 WHERE version = $1",
            )
            .bind(version)
            .bind(new.kek_id)
            .bind(new.wrapped)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            tx.commit().await?;
        }
        Ok(rotated)
    }

    /// Gives a tenant a new key. It encrypts what is written from now on; the previous keys stay
    /// for what they encrypted.
    pub async fn rotate_tenant_key(&self, tenant: TenantId) -> Result<()> {
        let mut tx = self.db.tenant(tenant).await?;
        let (version, _) = self.current_key(&mut tx, tenant).await?;
        self.add_key(&mut tx, tenant, version + 1).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn store_in(
        &self,
        connection: &mut PgConnection,
        tenant: TenantId,
        reference: Option<SecretRef>,
        material: &Secret<Vec<u8>>,
    ) -> Result<SecretRef> {
        let (version, key) = self.current_key(connection, tenant).await?;
        let SecretRef(id) = reference.unwrap_or_else(|| SecretRef(Uuid::new_v4()));
        let sealed = crypto::seal(&key, &secret_context(tenant, id, version), material)?;
        sqlx::query(
            "INSERT INTO secrets (tenant_id, id, key_version, ciphertext) VALUES ($1, $2, $3, $4)
             ON CONFLICT (tenant_id, id)
             DO UPDATE SET key_version = excluded.key_version, ciphertext = excluded.ciphertext",
        )
        .bind(tenant.0)
        .bind(id)
        .bind(version)
        .bind(sealed)
        .execute(connection)
        .await?;
        Ok(SecretRef(id))
    }

    pub async fn delete_in(connection: &mut PgConnection, reference: SecretRef) -> Result<()> {
        sqlx::query("DELETE FROM secrets WHERE id = $1")
            .bind(reference.0)
            .execute(connection)
            .await?;
        Ok(())
    }
}

impl SecretProvider for PostgresSecrets {
    fn resolve(
        &self,
        tenant: TenantId,
        reference: SecretRef,
    ) -> BoxFuture<'_, Result<Secret<Vec<u8>>>> {
        async move {
            let mut tx = self.db.tenant(tenant).await?;
            let row: Option<(i32, Vec<u8>, String, Vec<u8>)> = sqlx::query_as(
                "SELECT s.key_version, s.ciphertext, k.kek_id, k.wrapped_key FROM secrets s
                 JOIN tenant_keys k ON k.tenant_id = s.tenant_id AND k.version = s.key_version
                 WHERE s.id = $1",
            )
            .bind(reference.0)
            .fetch_optional(&mut *tx)
            .await?;
            let (version, sealed, kek_id, wrapped) =
                row.ok_or_else(|| SecretError::NotFound(reference.to_string()))?;
            let key = self.unwrap_key(tenant, version, &kek_id, &wrapped)?;
            crypto::open(&key, &secret_context(tenant, reference.0, version), &sealed)
        }
        .boxed()
    }

    fn store(
        &self,
        tenant: TenantId,
        reference: Option<SecretRef>,
        material: Secret<Vec<u8>>,
    ) -> BoxFuture<'_, Result<SecretRef>> {
        async move {
            let mut tx = self.db.tenant(tenant).await?;
            let reference = self.store_in(&mut tx, tenant, reference, &material).await?;
            tx.commit().await?;
            Ok(reference)
        }
        .boxed()
    }

    fn delete(&self, tenant: TenantId, reference: SecretRef) -> BoxFuture<'_, Result<()>> {
        async move {
            let mut tx = self.db.tenant(tenant).await?;
            Self::delete_in(&mut tx, reference).await?;
            tx.commit().await?;
            Ok(())
        }
        .boxed()
    }
}
