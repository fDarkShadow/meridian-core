// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use meridian_types::{Actor, TenantId};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

use crate::audit::{self, AuditEntry, AuditResult};
use crate::{Engine, EngineError, Result};

/// What a tenant has to ask for: both are off by default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, FromRow)]
#[serde(deny_unknown_fields)]
pub struct TenantSettings {
    /// `SEC-010`: exports the inputs and outputs of the nodes.
    pub capture_payloads: bool,
    /// `MCP-014`: lets an agent read data that can be personal.
    pub agent_payloads: bool,
}

impl Engine {
    pub async fn settings(&self, tenant: TenantId) -> Result<TenantSettings> {
        let mut tx = self.db.tenant(tenant).await?;
        sqlx::query_as("SELECT capture_payloads, agent_payloads FROM tenants WHERE id = $1")
            .bind(tenant.0)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("tenant {tenant}")))
    }

    pub async fn set_settings(
        &self,
        tenant: TenantId,
        settings: TenantSettings,
        actor: &Actor,
    ) -> Result<()> {
        let mut tx = self.db.tenant(tenant).await?;
        sqlx::query("UPDATE tenants SET capture_payloads = $2, agent_payloads = $3 WHERE id = $1")
            .bind(tenant.0)
            .bind(settings.capture_payloads)
            .bind(settings.agent_payloads)
            .execute(&mut *tx)
            .await?;
        let entry = AuditEntry {
            actor,
            action: "tenant:settings",
            resource: format!("tenant:{tenant}"),
            result: AuditResult::Success,
            motif: None,
            trace_id: None,
        };
        audit::record(&mut tx, tenant, entry).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn ping(&self) -> Result<()> {
        let mut tx = self.db.system().await?;
        sqlx::query("SELECT 1").execute(&mut *tx).await?;
        Ok(())
    }
}
