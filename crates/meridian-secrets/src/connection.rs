// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::BTreeSet;

use meridian_engine::{record_audit, AuditEntry, AuditResult, Db};
use meridian_types::{Actor, Secret, TenantId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::{PostgresSecrets, Result, SecretError, SecretRef};

/// How the host attaches the credential to a call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Auth {
    None,
    /// `Authorization: Bearer <secret>`
    Bearer,
    /// The secret is `user:password`.
    Basic,
    /// The secret is the value of this header.
    Header {
        name: String,
    },
    /// `SEC-013`: the secret holds the tokens, which the host refreshes.
    OAuth2 {
        token_url: String,
        client_id: String,
    },
}

impl Auth {
    fn kind(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Bearer => "bearer",
            Self::Basic => "basic",
            Self::Header { .. } => "header",
            Self::OAuth2 { .. } => "oauth2",
        }
    }
}

/// `SEC-011`: the hosts that one credential may be sent to. `api.example.com` is exact and
/// `*.example.com` covers every subdomain. A port can follow; it is 443 otherwise.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EgressScope(BTreeSet<String>);

impl EgressScope {
    pub fn new(patterns: impl IntoIterator<Item = impl AsRef<str>>) -> Result<Self> {
        patterns
            .into_iter()
            .map(|pattern| {
                let pattern = pattern.as_ref().to_ascii_lowercase();
                let (host, port) = split_port(&pattern);
                let host = host.strip_prefix("*.").unwrap_or(host);
                let labels = host.split('.').all(|label| {
                    !label.is_empty()
                        && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                });
                // `*.com` would cover the whole internet under one name.
                let wide = pattern.starts_with('*') && !host.contains('.');
                match labels && !wide && port.is_some() {
                    true => Ok(pattern),
                    false => Err(SecretError::Invalid(format!("`{pattern}` is not a host"))),
                }
            })
            .collect::<Result<_>>()
            .map(Self)
    }

    pub fn allows(&self, host: &str, port: u16) -> bool {
        let host = host.to_ascii_lowercase();
        self.0.iter().any(|pattern| {
            let (allowed, allowed_port) = split_port(pattern);
            allowed_port == Some(port)
                && match allowed.strip_prefix("*") {
                    Some(suffix) => host.len() > suffix.len() && host.ends_with(suffix),
                    None => host == allowed,
                }
        })
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

fn split_port(pattern: &str) -> (&str, Option<u16>) {
    match pattern.split_once(':') {
        Some((host, port)) => (host, port.parse().ok()),
        None => (pattern, Some(443)),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Connection {
    pub id: Uuid,
    pub name: String,
    pub auth: Auth,
    pub egress_scope: EgressScope,
    #[serde(skip)]
    pub secret_ref: Option<SecretRef>,
}

#[derive(Debug)]
pub struct NewConnection {
    pub name: String,
    pub auth: Auth,
    pub egress_scope: EgressScope,
    pub secret: Option<Secret<Vec<u8>>>,
}

type Row = (Uuid, String, Value, Vec<String>, Option<String>);

fn connection((id, name, auth, scope, secret_ref): Row) -> Result<Connection> {
    let corrupt = |_| SecretError::Invalid(format!("connection `{name}` is corrupt"));
    Ok(Connection {
        id,
        auth: serde_json::from_value(auth).map_err(corrupt)?,
        egress_scope: EgressScope::new(scope)?,
        secret_ref: secret_ref.as_deref().and_then(SecretRef::parse),
        name,
    })
}

/// The connections of the tenants (`DAT-007`).
#[derive(Clone)]
pub struct Connections {
    db: Db,
    secrets: PostgresSecrets,
}

impl Connections {
    pub fn new(db: Db, secrets: PostgresSecrets) -> Self {
        Self { db, secrets }
    }

    /// Creates the connection, or replaces the one of that name. The secret, the connection and
    /// the audit entry commit together.
    pub async fn put(
        &self,
        tenant: TenantId,
        new: NewConnection,
        actor: &Actor,
    ) -> Result<Connection> {
        let mut tx = self.db.tenant(tenant).await?;
        let existing: Option<Option<String>> =
            sqlx::query_scalar("SELECT secret_ref FROM connections WHERE name = $1 FOR UPDATE")
                .bind(&new.name)
                .fetch_optional(&mut *tx)
                .await?;
        let existing = existing.flatten().as_deref().and_then(SecretRef::parse);
        let secret_ref = match (&new.auth, &new.secret) {
            (Auth::None, None) => None,
            (Auth::None, Some(_)) => {
                return Err(SecretError::Invalid("`none` takes no secret".into()))
            }
            (_, Some(secret)) => {
                Some(self.secrets.store_in(&mut tx, tenant, existing, secret).await?)
            }
            (_, None) => Some(existing.ok_or_else(|| {
                SecretError::Invalid(format!("`{}` needs a secret", new.auth.kind()))
            })?),
        };
        let auth = serde_json::to_value(&new.auth)
            .map_err(|_| SecretError::Invalid("the authentication cannot be stored".into()))?;
        let scope: Vec<&String> = new.egress_scope.0.iter().collect();
        let row: Row = sqlx::query_as(
            "INSERT INTO connections (tenant_id, name, auth, auth_config, egress_scope, secret_ref)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (tenant_id, name) DO UPDATE
             SET auth = excluded.auth, auth_config = excluded.auth_config,
                 egress_scope = excluded.egress_scope, secret_ref = excluded.secret_ref
             RETURNING id, name, auth_config, egress_scope, secret_ref",
        )
        .bind(tenant.0)
        .bind(&new.name)
        .bind(new.auth.kind())
        .bind(auth)
        .bind(scope)
        .bind(secret_ref.map(|r| r.to_string()))
        .fetch_one(&mut *tx)
        .await?;
        if let (Some(old), None) = (existing, secret_ref) {
            PostgresSecrets::delete_in(&mut tx, old).await?;
        }
        audit(&mut tx, tenant, actor, "connection:write", &new.name).await?;
        tx.commit().await?;
        connection(row)
    }

    pub async fn get(&self, tenant: TenantId, name: &str) -> Result<Option<Connection>> {
        let mut tx = self.db.tenant(tenant).await?;
        let row: Option<Row> = sqlx::query_as(
            "SELECT id, name, auth_config, egress_scope, secret_ref FROM connections
             WHERE name = $1",
        )
        .bind(name)
        .fetch_optional(&mut *tx)
        .await?;
        row.map(connection).transpose()
    }

    /// Holds the connection until the transaction ends, so that one worker at a time refreshes
    /// its token.
    pub async fn lock(
        &self,
        tenant: TenantId,
        name: &str,
    ) -> Result<Transaction<'static, Postgres>> {
        let mut tx = self.db.tenant(tenant).await?;
        sqlx::query("SELECT FROM connections WHERE name = $1 FOR UPDATE")
            .bind(name)
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }

    pub async fn list(&self, tenant: TenantId) -> Result<Vec<Connection>> {
        let mut tx = self.db.tenant(tenant).await?;
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, name, auth_config, egress_scope, secret_ref FROM connections ORDER BY name",
        )
        .fetch_all(&mut *tx)
        .await?;
        rows.into_iter().map(connection).collect()
    }

    pub async fn delete(&self, tenant: TenantId, name: &str, actor: &Actor) -> Result<bool> {
        let mut tx = self.db.tenant(tenant).await?;
        let deleted: Option<Option<String>> =
            sqlx::query_scalar("DELETE FROM connections WHERE name = $1 RETURNING secret_ref")
                .bind(name)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(secret_ref) = deleted else { return Ok(false) };
        if let Some(secret) = secret_ref.as_deref().and_then(SecretRef::parse) {
            PostgresSecrets::delete_in(&mut tx, secret).await?;
        }
        audit(&mut tx, tenant, actor, "connection:delete", name).await?;
        tx.commit().await?;
        Ok(true)
    }
}

async fn audit(
    connection: &mut sqlx::PgConnection,
    tenant: TenantId,
    actor: &Actor,
    action: &str,
    name: &str,
) -> Result<()> {
    let entry = AuditEntry {
        actor,
        action,
        resource: format!("connection:{name}"),
        result: AuditResult::Success,
        motif: None,
        trace_id: None,
    };
    Ok(record_audit(connection, tenant, entry).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_matches_whole_labels_and_the_port() {
        let scope = EgressScope::new(["api.example.com", "*.shop.test", "local.test:8080"]);
        let scope = scope.unwrap();
        for (host, port) in [("API.example.com", 443), ("eu.shop.test", 443), ("local.test", 8080)]
        {
            assert!(scope.allows(host, port), "{host}:{port}");
        }
        for (host, port) in [
            ("api.example.com", 80),
            ("evil-api.example.com", 443),
            ("api.example.com.evil.test", 443),
            ("shop.test", 443),
            ("evilshop.test", 443),
            ("local.test", 443),
        ] {
            assert!(!scope.allows(host, port), "{host}:{port}");
        }
    }

    #[test]
    fn a_scope_names_hosts_only() {
        for bad in ["*", "*.com", "https://a.test", "a.test/x", "a..b", "a.test:x", "", "a@b.test"]
        {
            assert!(EgressScope::new([bad]).is_err(), "{bad}");
        }
    }
}
