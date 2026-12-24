// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use meridian_engine::{record_audit, AuditEntry, AuditResult, Engine, EngineError};
use meridian_secrets::{PostgresSecrets, SecretRef};
use meridian_types::{Actor, Secret, TenantId, WorkflowId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::webhook::Webhook;
use crate::{cron, Result, TriggerError};

const MIN_SECRET_BYTES: usize = 16;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Config {
    Webhook(Webhook),
    Schedule(Schedule),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    /// Five fields: minute, hour, day of the month, month, day of the week.
    pub cron: String,
    #[serde(default = "utc")]
    pub timezone: String,
    /// Given to every execution, next to the time of the window.
    #[serde(default)]
    pub data: Value,
}

fn utc() -> String {
    "UTC".into()
}

impl Config {
    fn kind(&self) -> &'static str {
        match self {
            Self::Webhook(_) => "webhook",
            Self::Schedule(_) => "schedule",
        }
    }
}

#[derive(Debug)]
pub struct NewTrigger {
    pub workflow_id: WorkflowId,
    pub config: Config,
    pub enabled: bool,
    /// What signs the calls of a webhook. Left out, the current one stays.
    pub secret: Option<Secret<Vec<u8>>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Trigger {
    pub id: Uuid,
    pub name: String,
    pub workflow_id: WorkflowId,
    #[serde(flatten)]
    pub config: Config,
    pub enabled: bool,
    #[serde(with = "time::serde::rfc3339::option")]
    pub next_fire_at: Option<OffsetDateTime>,
    #[serde(skip)]
    pub(crate) secret_ref: Option<SecretRef>,
}

const COLUMNS: &str = "id, name, workflow_id, config, enabled, next_fire_at, secret_ref";
type Row = (Uuid, String, Uuid, Value, bool, Option<OffsetDateTime>, Option<String>);

fn trigger(
    (id, name, workflow_id, config, enabled, next_fire_at, secret_ref): Row,
) -> Result<Trigger> {
    Ok(Trigger {
        id,
        config: serde_json::from_value(config).map_err(EngineError::from)?,
        name,
        workflow_id: WorkflowId(workflow_id),
        enabled,
        next_fire_at,
        secret_ref: secret_ref.as_deref().and_then(SecretRef::parse),
    })
}

#[derive(Clone)]
pub struct Triggers {
    pub(crate) engine: Engine,
    pub(crate) secrets: PostgresSecrets,
}

impl Triggers {
    pub fn new(engine: Engine, secrets: PostgresSecrets) -> Self {
        Self { engine, secrets }
    }

    /// Creates the trigger, or replaces the one of that name.
    pub async fn put(
        &self,
        tenant: TenantId,
        name: &str,
        new: NewTrigger,
        actor: &Actor,
    ) -> Result<Trigger> {
        let next_fire_at = match &new.config {
            Config::Schedule(s) => {
                Some(cron::next(&s.cron, &s.timezone, OffsetDateTime::now_utc())?)
            }
            Config::Webhook(webhook) => {
                webhook.check()?;
                None
            }
        };
        let mut tx = self.engine.db().tenant(tenant).await?;
        let known: Option<bool> = sqlx::query_scalar("SELECT true FROM workflows WHERE id = $1")
            .bind(new.workflow_id.0)
            .fetch_optional(&mut *tx)
            .await?;
        if known.is_none() {
            return Err(EngineError::NotFound(format!("workflow {}", new.workflow_id)).into());
        }
        let existing: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT kind::text, secret_ref FROM triggers WHERE name = $1 FOR UPDATE",
        )
        .bind(name)
        .fetch_optional(&mut *tx)
        .await?;
        let old_secret = match existing {
            Some((kind, _)) if kind != new.config.kind() => {
                return Err(TriggerError::Invalid(format!("`{name}` is already a {kind}")))
            }
            Some((_, secret)) => secret.as_deref().and_then(SecretRef::parse),
            None => None,
        };
        let secret_ref = self.secret(&mut tx, tenant, &new, old_secret).await?;
        let row: Row = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "INSERT INTO triggers
               (tenant_id, name, kind, workflow_id, config, secret_ref, enabled, next_fire_at)
             VALUES ($1, $2, $3::trigger_kind, $4, $5, $6, $7, $8)
             ON CONFLICT (tenant_id, name) DO UPDATE
             SET workflow_id = excluded.workflow_id, config = excluded.config,
                 secret_ref = excluded.secret_ref, enabled = excluded.enabled,
                 next_fire_at = excluded.next_fire_at
             RETURNING {COLUMNS}"
        )))
        .bind(tenant.0)
        .bind(name)
        .bind(new.config.kind())
        .bind(new.workflow_id.0)
        .bind(serde_json::to_value(&new.config).map_err(EngineError::from)?)
        .bind(secret_ref.map(|r| r.to_string()))
        .bind(new.enabled)
        .bind(next_fire_at)
        .fetch_one(&mut *tx)
        .await?;
        audit(&mut tx, tenant, actor, "trigger:write", name).await?;
        tx.commit().await?;
        trigger(row)
    }

    async fn secret(
        &self,
        connection: &mut PgConnection,
        tenant: TenantId,
        new: &NewTrigger,
        existing: Option<SecretRef>,
    ) -> Result<Option<SecretRef>> {
        #[allow(clippy::disallowed_methods)]
        let too_short =
            new.secret.as_ref().is_some_and(|s| s.expose_secret().len() < MIN_SECRET_BYTES);
        match (&new.config, &new.secret) {
            (Config::Schedule(_), None) => Ok(None),
            (Config::Schedule(_), Some(_)) => {
                Err(TriggerError::Invalid("a schedule takes no secret".into()))
            }
            (Config::Webhook(_), Some(_)) if too_short => Err(TriggerError::Invalid(format!(
                "the secret of a webhook has at least {MIN_SECRET_BYTES} bytes"
            ))),
            (Config::Webhook(_), Some(secret)) => {
                Ok(Some(self.secrets.store_in(connection, tenant, existing, secret).await?))
            }
            (Config::Webhook(_), None) => existing
                .map(Some)
                .ok_or_else(|| TriggerError::Invalid("a webhook needs a secret".into())),
        }
    }

    pub async fn list(&self, tenant: TenantId) -> Result<Vec<Trigger>> {
        let mut tx = self.engine.db().tenant(tenant).await?;
        let query = format!("SELECT {COLUMNS} FROM triggers ORDER BY name");
        let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(query)).fetch_all(&mut *tx).await?;
        rows.into_iter().map(trigger).collect()
    }

    pub(crate) async fn enabled(
        &self,
        connection: &mut PgConnection,
        id: Uuid,
    ) -> Result<Option<Trigger>> {
        let query = format!("SELECT {COLUMNS} FROM triggers WHERE id = $1 AND enabled");
        let row: Option<Row> =
            sqlx::query_as(sqlx::AssertSqlSafe(query)).bind(id).fetch_optional(connection).await?;
        row.map(trigger).transpose()
    }

    /// The events of the trigger go with it, also those that have not started yet.
    pub async fn delete(&self, tenant: TenantId, name: &str, actor: &Actor) -> Result<bool> {
        let mut tx = self.engine.db().tenant(tenant).await?;
        let deleted: Option<Option<String>> =
            sqlx::query_scalar("DELETE FROM triggers WHERE name = $1 RETURNING secret_ref")
                .bind(name)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(secret_ref) = deleted else { return Ok(false) };
        if let Some(secret) = secret_ref.as_deref().and_then(SecretRef::parse) {
            PostgresSecrets::delete_in(&mut tx, secret).await?;
        }
        audit(&mut tx, tenant, actor, "trigger:delete", name).await?;
        tx.commit().await?;
        Ok(true)
    }
}

async fn audit(
    connection: &mut PgConnection,
    tenant: TenantId,
    actor: &Actor,
    action: &str,
    name: &str,
) -> Result<()> {
    let entry = AuditEntry {
        actor,
        action,
        resource: format!("trigger:{name}"),
        result: AuditResult::Success,
        motif: None,
        trace_id: None,
    };
    Ok(record_audit(connection, tenant, entry).await?)
}
