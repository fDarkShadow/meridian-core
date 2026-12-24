// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use futures::TryStreamExt;
use meridian_types::TenantId;
use uuid::Uuid;

use crate::{Engine, PayloadRef, Result};

const CHECKS: usize = 32;

impl Engine {
    /// `INFRA-011`: the references that lead nowhere, in every tenant. A database restored to a
    /// later point than the objects has some.
    pub async fn missing_objects(&self) -> Result<Vec<(TenantId, String)>> {
        let mut tx = self.db.system().await?;
        let tenants: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM tenants ORDER BY id").fetch_all(&mut *tx).await?;
        drop(tx);
        let mut missing = Vec::new();
        for tenant in tenants.into_iter().map(TenantId) {
            let mut tx = self.db.tenant(tenant).await?;
            let references = sqlx::query_scalar::<_, String>(
                "WITH kept AS (SELECT * FROM executions WHERE payloads_purged_at IS NULL)
                 SELECT input_ref::text FROM kept
                 UNION SELECT output_ref FROM kept WHERE output_ref IS NOT NULL
                 UNION SELECT r.input_ref FROM node_runs r JOIN kept e ON e.id = r.execution_id
                 UNION SELECT r.output_ref FROM node_runs r JOIN kept e ON e.id = r.execution_id
                       WHERE r.output_ref IS NOT NULL
                 UNION SELECT m.input_ref FROM map_state m JOIN kept e ON e.id = m.execution_id
                 UNION SELECT payload_ref FROM trigger_events
                 UNION SELECT object_ref FROM wasm_modules",
            )
            .fetch(&mut *tx);
            let lost: Vec<(TenantId, String)> = references
                .map_err(crate::EngineError::from)
                .map_ok(|reference| async move {
                    let reference = PayloadRef::from_column(reference);
                    let found = self.payloads.exists(&reference).await?;
                    Ok((!found).then(|| (tenant, reference.as_str().to_string())))
                })
                .try_buffer_unordered(CHECKS)
                .try_filter_map(|lost| async move { Ok(lost) })
                .try_collect()
                .await?;
            missing.extend(lost);
        }
        Ok(missing)
    }
}
