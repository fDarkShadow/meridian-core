// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use meridian_types::TenantId;
use sqlx::{FromRow, PgConnection};

use crate::{EngineError, Result};

/// `DET-008`: what a tenant is allowed, on top of the bounds of the platform. The operator sets
/// it with the login that owns the schema.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, FromRow)]
pub struct Limits {
    pub max_running_nodes: Option<i32>,
    pub max_executions_per_day: Option<i32>,
    pub max_map_items: Option<i32>,
    pub max_execution_seconds: Option<i32>,
}

impl Limits {
    pub const FREE: Self = Self {
        max_running_nodes: Some(5),
        max_executions_per_day: Some(500),
        max_map_items: Some(100),
        max_execution_seconds: Some(3600),
    };

    pub(crate) async fn read(connection: &mut PgConnection, tenant: TenantId) -> Result<Self> {
        Ok(sqlx::query_as(
            "SELECT max_running_nodes, max_executions_per_day, max_map_items, max_execution_seconds
             FROM tenants WHERE id = $1",
        )
        .bind(tenant.0)
        .fetch_optional(connection)
        .await?
        .unwrap_or_default())
    }

    pub(crate) async fn check_volume(
        &self,
        connection: &mut PgConnection,
        tenant: TenantId,
    ) -> Result<()> {
        let Some(limit) = self.max_executions_per_day else { return Ok(()) };
        take_turn(connection, tenant).await?;
        let started: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM executions
             WHERE tenant_id = $1 AND created_at > now() - interval '1 day'",
        )
        .bind(tenant.0)
        .fetch_one(connection)
        .await?;
        if started >= i64::from(limit) {
            return Err(EngineError::LimitReached(format!("{limit} executions in 24 hours")));
        }
        Ok(())
    }

    pub(crate) async fn has_free_slot(
        &self,
        connection: &mut PgConnection,
        tenant: TenantId,
    ) -> Result<bool> {
        let Some(limit) = self.max_running_nodes else { return Ok(true) };
        take_turn(connection, tenant).await?;
        let running: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM node_runs
             WHERE tenant_id = $1 AND status = 'running' AND owned_by_worker IS NOT NULL",
        )
        .bind(tenant.0)
        .fetch_one(connection)
        .await?;
        Ok(running < i64::from(limit))
    }
}

/// Two transactions that count at the same time would both find the last free place.
async fn take_turn(connection: &mut PgConnection, tenant: TenantId) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('limits:' || $1::text, 0))")
        .bind(tenant.0)
        .execute(connection)
        .await?;
    Ok(())
}
