// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::time::Duration;

use meridian_types::TenantId;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::{Executor, Postgres, Transaction};

use crate::Result;

/// The only way to reach Postgres. A transaction belongs to one tenant, under RLS, or to the
/// cross-tenant sweeps, which read state but cannot write it.
#[derive(Clone)]
pub struct Db(PgPool);

impl Db {
    pub async fn connect(options: PgConnectOptions, max_connections: u32) -> Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .acquire_timeout(Duration::from_secs(10))
            // A login role that owns the schema or bypasses RLS loses that power here.
            .after_connect(|connection, _| {
                Box::pin(async move {
                    connection.execute("SET ROLE meridian_app").await?;
                    connection.execute("SET idle_in_transaction_session_timeout = '60s'").await?;
                    Ok(())
                })
            })
            .connect_with(options)
            .await?;
        Ok(Self(pool))
    }

    pub async fn tenant(&self, tenant: TenantId) -> Result<Transaction<'static, Postgres>> {
        let mut tx = self.0.begin().await?;
        sqlx::query("SELECT set_config('app.tenant_id', $1, true)")
            .bind(tenant.to_string())
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }

    pub async fn system(&self) -> Result<Transaction<'static, Postgres>> {
        let mut tx = self.0.begin().await?;
        tx.execute("SET LOCAL ROLE meridian_system").await?;
        Ok(tx)
    }
}
