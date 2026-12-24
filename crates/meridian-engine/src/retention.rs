// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::time::Duration;

use meridian_types::{Actor, ExecutionId, ExecutionStatus, TenantId};
use sqlx::PgConnection;
use tracing::warn;
use uuid::Uuid;

use crate::audit::{self, AuditEntry, AuditResult};
use crate::engine::parse_status;
use crate::{Engine, EngineError, Result};

const BATCH: i64 = 500;

/// `OBS-009`: what the class `payload` means. The audit log is never purged.
impl Engine {
    /// Deletes the data of the executions that ended before `older_than`, and the trigger events
    /// received before it. Returns how many of each.
    pub async fn purge_old_payloads(&self, older_than: Duration) -> Result<(u32, u32)> {
        let age = older_than.as_secs_f64();
        let mut tx = self.db.system().await?;
        let executions: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT tenant_id, id FROM executions
             WHERE status <> 'running' AND payloads_purged_at IS NULL
               AND updated_at < now() - make_interval(secs => $1)
             ORDER BY updated_at LIMIT $2",
        )
        .bind(age)
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        let events: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT tenant_id, id FROM trigger_events
             WHERE status <> 'pending' AND received_at < now() - make_interval(secs => $1)
             ORDER BY received_at LIMIT $2",
        )
        .bind(age)
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        drop(tx);
        let mut purged = (0, 0);
        for (tenant, id) in executions {
            match self.purge(TenantId(tenant), ExecutionId(id), None).await {
                Ok(done) => purged.0 += u32::from(done),
                Err(e) => warn!(execution = %id, error = %e, "could not purge"),
            }
        }
        for (tenant, id) in events {
            match self.purge_event(TenantId(tenant), id).await {
                Ok(()) => purged.1 += 1,
                Err(e) => warn!(event = %id, error = %e, "could not purge"),
            }
        }
        Ok(purged)
    }

    /// Answers an erasure request. Returns false when the data was already gone.
    pub async fn erase(&self, tenant: TenantId, id: ExecutionId, actor: &Actor) -> Result<bool> {
        self.purge(tenant, id, Some(actor)).await
    }

    /// The row says that the data is gone only once it is.
    async fn purge(&self, tenant: TenantId, id: ExecutionId, by: Option<&Actor>) -> Result<bool> {
        let mut tx = self.db.tenant(tenant).await?;
        let row: Option<(String, bool)> = sqlx::query_as(
            "SELECT status::text, payloads_purged_at IS NOT NULL FROM executions
             WHERE id = $1 FOR UPDATE",
        )
        .bind(id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let (status, purged) =
            row.ok_or_else(|| EngineError::NotFound(format!("execution {id}")))?;
        if parse_status::<ExecutionStatus>(&status)? == ExecutionStatus::Running {
            return Err(EngineError::Conflict(format!("execution {id} is still running")));
        }
        if purged {
            return Ok(false);
        }
        self.payloads.purge(tenant, id).await?;
        // The event that started the execution holds the same data.
        let events: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM trigger_events WHERE execution_id = $1")
                .bind(id.0)
                .fetch_all(&mut *tx)
                .await?;
        for event in events {
            self.payloads.purge(tenant, ExecutionId(event)).await?;
        }
        forget_causes(&mut tx, id).await?;
        if let Some(actor) = by {
            let entry = AuditEntry {
                actor,
                action: "execution:erase",
                resource: format!("execution:{id}"),
                result: AuditResult::Success,
                motif: None,
                trace_id: None,
            };
            audit::record(&mut tx, tenant, entry).await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn purge_event(&self, tenant: TenantId, id: Uuid) -> Result<()> {
        self.payloads.purge(tenant, ExecutionId(id)).await?;
        let mut tx = self.db.tenant(tenant).await?;
        sqlx::query("DELETE FROM trigger_events WHERE id = $1").bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}

/// The name of an error stays. Its cause is free text, which can quote the data.
async fn forget_causes(connection: &mut PgConnection, id: ExecutionId) -> Result<()> {
    sqlx::query(
        "UPDATE node_runs SET error = jsonb_set(error, '{cause}', '\"purged\"')
         WHERE execution_id = $1 AND error IS NOT NULL",
    )
    .bind(id.0)
    .execute(&mut *connection)
    .await?;
    sqlx::query(
        "UPDATE executions SET payloads_purged_at = now(),
                error = jsonb_set(error, '{cause}', '\"purged\"')
         WHERE id = $1",
    )
    .bind(id.0)
    .execute(connection)
    .await?;
    Ok(())
}
