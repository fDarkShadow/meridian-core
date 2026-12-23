// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::BTreeMap;

use meridian_engine::{record_audit, AuditEntry, AuditResult, Db, EngineError, Result};
use meridian_types::{Actor, TenantId};

use crate::Permissions;

/// The mapper of one tenant (`MCP-012`): roles of its identity provider to permissions.
#[derive(Clone)]
pub struct Roles(Db);

impl Roles {
    pub fn new(db: Db) -> Self {
        Self(db)
    }

    /// `MCP-011`: a role that is not mapped adds nothing.
    pub(crate) async fn permissions(
        &self,
        tenant: TenantId,
        roles: &[String],
    ) -> Result<(Permissions, bool)> {
        let mut tx = self.0.tenant(tenant).await?;
        let agent_payloads: Option<bool> =
            sqlx::query_scalar("SELECT agent_payloads FROM tenants WHERE id = $1")
                .bind(tenant.0)
                .fetch_optional(&mut *tx)
                .await?;
        let permissions: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT permission FROM role_permissions WHERE role = ANY($1)",
        )
        .bind(roles)
        .fetch_all(&mut *tx)
        .await?;
        // A permission that this version does not know gives nothing either.
        let known = permissions.iter().filter_map(|p| p.parse().ok()).collect();
        Ok((known, agent_payloads.unwrap_or(false)))
    }

    pub async fn list(&self, tenant: TenantId) -> Result<BTreeMap<String, Vec<String>>> {
        let mut tx = self.0.tenant(tenant).await?;
        let rows: Vec<(String, Vec<String>)> = sqlx::query_as(
            "SELECT role, array_agg(permission ORDER BY permission) FROM role_permissions
             GROUP BY role",
        )
        .fetch_all(&mut *tx)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Replaces what a role gives. An empty set removes the role.
    pub async fn set(
        &self,
        tenant: TenantId,
        role: &str,
        permissions: &Permissions,
        actor: &Actor,
    ) -> Result<()> {
        if role.trim().is_empty() {
            return Err(EngineError::Invalid("a role needs a name".into()));
        }
        let mut tx = self.0.tenant(tenant).await?;
        sqlx::query("DELETE FROM role_permissions WHERE role = $1")
            .bind(role)
            .execute(&mut *tx)
            .await?;
        let names: Vec<&str> = permissions.iter().map(|p| p.as_str()).collect();
        sqlx::query(
            "INSERT INTO role_permissions (tenant_id, role, permission)
             SELECT $1, $2, unnest($3::text[])",
        )
        .bind(tenant.0)
        .bind(role)
        .bind(names)
        .execute(&mut *tx)
        .await?;
        let entry = AuditEntry {
            actor,
            action: "role:write",
            resource: format!("role:{role}"),
            result: AuditResult::Success,
            motif: None,
            trace_id: None,
        };
        record_audit(&mut tx, tenant, entry).await?;
        tx.commit().await?;
        Ok(())
    }
}
