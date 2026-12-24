// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use meridian_engine::{record_audit, AuditEntry, AuditResult, Db, Result};
use meridian_types::{Actor, TenantId};
use tracing::warn;
use uuid::Uuid;

/// A tenant that calls more hosts than this between two writes gets them counted together.
const MAX_HOSTS: usize = 1000;
const OTHERS: &str = "(others)";

#[derive(Clone, Copy, Debug, Default)]
struct Counts {
    calls: i64,
    sent: i64,
    received: i64,
}

/// `DET-001`: counts what goes through the only way out.
#[derive(Clone, Default)]
pub(crate) struct Usage(Arc<Mutex<HashMap<TenantId, HashMap<String, Counts>>>>);

impl Usage {
    pub fn add(&self, tenant: TenantId, host: &str, sent: usize, received: usize) {
        let mut tenants = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let hosts = tenants.entry(tenant).or_default();
        let known = hosts.contains_key(host) || hosts.len() < MAX_HOSTS;
        let counts = hosts.entry(if known { host } else { OTHERS }.to_string()).or_default();
        counts.calls += 1;
        counts.sent += i64::try_from(sent).unwrap_or(i64::MAX);
        counts.received += i64::try_from(received).unwrap_or(i64::MAX);
    }

    /// Best effort: what cannot be written is lost.
    pub async fn write(&self, db: &Db) -> Result<()> {
        let tenants = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        for (tenant, hosts) in tenants {
            let mut hosts: Vec<_> = hosts.into_iter().collect();
            // The same order for every worker: two of them cannot wait for each other.
            hosts.sort_by(|(a, _), (b, _)| a.cmp(b));
            let column = |f: fn(&Counts) -> i64| hosts.iter().map(|(_, c)| f(c)).collect();
            let (calls, sent, received): (Vec<_>, Vec<_>, Vec<_>) =
                (column(|c| c.calls), column(|c| c.sent), column(|c| c.received));
            let names: Vec<&str> = hosts.iter().map(|(host, _)| host.as_str()).collect();
            let mut tx = db.tenant(tenant).await?;
            sqlx::query(
                "INSERT INTO egress_usage AS u
                   (tenant_id, hour, host, calls, bytes_sent, bytes_received)
                 SELECT $1, date_trunc('hour', now(), 'UTC'), *
                 FROM unnest($2::text[], $3::bigint[], $4::bigint[], $5::bigint[])
                 ON CONFLICT (tenant_id, hour, host) DO UPDATE
                 SET calls = u.calls + excluded.calls,
                     bytes_sent = u.bytes_sent + excluded.bytes_sent,
                     bytes_received = u.bytes_received + excluded.bytes_received",
            )
            .bind(tenant.0)
            .bind(names)
            .bind(calls)
            .bind(sent)
            .bind(received)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        Ok(())
    }
}

/// `DET-005`, `DET-007`: compares a tenant with its own past, never with the others. The
/// destinations are all allowed ones: only the amount or the novelty gives an abuse away.
///
/// The row-level security limits each query to one tenant. A period is abnormal when it passes a
/// floor, three times the mean, and the mean plus six standard deviations. The last 24 hours are
/// compared with whole days, so what leaves slowly shows too.
const FIND: &str = "
WITH past AS (
  SELECT hour, host, calls, bytes_sent FROM egress_usage
  WHERE hour >= now() - interval '30 days'
), hours AS (
  SELECT hour, sum(calls) AS calls, sum(bytes_sent) AS sent FROM past
  WHERE hour < now() - interval '1 day' GROUP BY hour
), days AS (
  SELECT floor(extract(epoch FROM now() - hour) / 86400) AS day,
         sum(calls) AS calls, sum(bytes_sent) AS sent
  FROM past WHERE hour < now() - interval '1 day' GROUP BY 1
), windows AS (
  SELECT 'hour' AS name, date_trunc('hour', now(), 'UTC') AS period,
         sum(calls) AS calls, sum(bytes_sent) AS sent
  FROM past WHERE hour = date_trunc('hour', now(), 'UTC')
  UNION ALL
  SELECT 'day', date_trunc('day', now(), 'UTC'), sum(calls), sum(bytes_sent)
  FROM past WHERE hour >= now() - interval '1 day'
), baselines AS (
  SELECT 'hour' AS name, avg(calls) AS calls, stddev_pop(calls) AS calls_spread,
         avg(sent) AS sent, stddev_pop(sent) AS sent_spread FROM hours
  UNION ALL
  SELECT 'day', avg(calls), stddev_pop(calls), avg(sent), stddev_pop(sent) FROM days
), measures AS (
  SELECT 'volume_' || w.name AS kind, w.period, w.sent AS observed, coalesce(b.sent, 0) AS mean,
         coalesce(b.sent_spread, 0) AS spread, $1::bigint AS floor
  FROM windows w JOIN baselines b USING (name)
  UNION ALL
  SELECT 'rate_' || w.name, w.period, w.calls, coalesce(b.calls, 0),
         coalesce(b.calls_spread, 0), $2::bigint
  FROM windows w JOIN baselines b USING (name)
), found AS (
  SELECT kind, '*' AS host, period, observed, mean AS expected FROM measures
  WHERE observed > greatest(floor, 3 * mean, mean + 6 * spread)
  UNION ALL
  SELECT 'new_destination', host, min(date_trunc('day', hour, 'UTC')), sum(calls), 0
  FROM past GROUP BY host
  HAVING min(hour) >= now() - interval '1 day'
     AND (SELECT count(*) FROM days) >= 7
)
INSERT INTO egress_alerts (tenant_id, kind, host, period, observed, expected)
SELECT current_tenant_id(), kind, host, period, observed::bigint, expected::bigint FROM found
ON CONFLICT DO NOTHING
RETURNING kind, host, observed, expected";

#[derive(Clone, Copy, Debug)]
pub struct DetectorConfig {
    /// Under these amounts in one period, nothing is abnormal, whatever the past.
    pub min_bytes: i64,
    pub min_calls: i64,
}

impl Default for DetectorConfig {
    fn default() -> Self {
        Self { min_bytes: 50 << 20, min_calls: 5000 }
    }
}

#[derive(Clone)]
pub struct Detector {
    db: Db,
    config: DetectorConfig,
}

impl Detector {
    pub fn new(db: Db, config: DetectorConfig) -> Self {
        Self { db, config }
    }

    /// Looks at the tenants that called something today. Returns how many alerts it raised.
    pub async fn sweep(&self) -> Result<usize> {
        let mut tx = self.db.system().await?;
        let tenants: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT tenant_id FROM egress_usage WHERE hour >= now() - interval '1 day'",
        )
        .fetch_all(&mut *tx)
        .await?;
        drop(tx);
        let mut raised = 0;
        for tenant in tenants {
            raised += self.inspect(TenantId(tenant)).await?;
        }
        Ok(raised)
    }

    async fn inspect(&self, tenant: TenantId) -> Result<usize> {
        let mut tx = self.db.tenant(tenant).await?;
        sqlx::query("DELETE FROM egress_usage WHERE hour < now() - interval '31 days'")
            .execute(&mut *tx)
            .await?;
        let found: Vec<(String, String, i64, i64)> = sqlx::query_as(FIND)
            .bind(self.config.min_bytes)
            .bind(self.config.min_calls)
            .fetch_all(&mut *tx)
            .await?;
        for (kind, host, observed, expected) in &found {
            warn!(%tenant, kind, host, observed, expected, "abnormal egress");
            // The audit log is what reaches the sinks, and so the SIEM, without a loss.
            let motif = format!("{kind}: {observed}, usually {expected}");
            let entry = AuditEntry {
                actor: &Actor::System("detector"),
                action: "egress:anomaly",
                resource: format!("host:{host}"),
                result: AuditResult::Failure,
                motif: Some(&motif),
                trace_id: None,
            };
            record_audit(&mut tx, tenant, entry).await?;
        }
        tx.commit().await?;
        Ok(found.len())
    }
}
