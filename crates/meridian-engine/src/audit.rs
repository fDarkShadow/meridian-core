// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use meridian_types::{Actor, TenantId};
use sqlx::PgConnection;

use crate::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditResult {
    Success,
    Denied,
    Failure,
}

impl AuditResult {
    fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Denied => "denied",
            Self::Failure => "failure",
        }
    }
}

#[derive(Clone, Debug)]
pub struct AuditEntry<'a> {
    pub actor: &'a Actor,
    /// `resource:verb`, such as `execution:kill`.
    pub action: &'a str,
    pub resource: String,
    pub result: AuditResult,
    /// Mandatory for a kill: the schema rejects the entry, and so the action, without it.
    pub motif: Option<&'a str>,
    pub trace_id: Option<&'a str>,
}

/// `OBS-003`: takes the connection of the audited change, so both commit or neither does.
/// The database computes the hash chain (`OBS-002`). The per-tenant lock is held until the end
/// of the transaction: record last.
pub async fn record(
    connection: &mut PgConnection,
    tenant: TenantId,
    entry: AuditEntry<'_>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO audit_log (tenant_id, actor, action, resource, result, motif, trace_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(tenant.0)
    .bind(entry.actor.to_string())
    .bind(entry.action)
    .bind(entry.resource)
    .bind(entry.result.as_str())
    .bind(entry.motif)
    .bind(entry.trace_id)
    .execute(connection)
    .await?;
    Ok(())
}
