#![allow(clippy::unwrap_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use meridian_egress::{Detector, DetectorConfig};
use meridian_engine::Db;
use meridian_testkit::TestDb;
use sqlx::PgPool;
use uuid::Uuid;

const MIB: i64 = 1 << 20;

struct World {
    detector: Detector,
    admin: PgPool,
    tenant: Uuid,
}

impl World {
    async fn new() -> Self {
        let test = TestDb::new().await;
        let tenant = test.tenant("acme").await;
        let db = Db::connect(test.options.clone(), 3).await.unwrap();
        let detector = Detector::new(db, DetectorConfig::default());
        Self { detector, admin: test.admin, tenant }
    }

    /// The same use for each hour of a period, in hours before now.
    async fn used(&self, tenant: Uuid, host: &str, hours: std::ops::Range<i32>, each: (i64, i64)) {
        sqlx::query(
            "INSERT INTO egress_usage
             SELECT $1, date_trunc('hour', now(), 'UTC') - interval '1 hour' * h, $2, $3, $4, 0
             FROM generate_series($5, $6 - 1) AS h",
        )
        .bind(tenant)
        .bind(host)
        .bind(each.0)
        .bind(each.1)
        .bind(hours.start)
        .bind(hours.end)
        .execute(&self.admin)
        .await
        .unwrap();
    }

    async fn alerts(&self) -> Vec<(Uuid, String, String)> {
        self.detector.sweep().await.unwrap();
        sqlx::query_as("SELECT tenant_id, kind, host FROM egress_alerts ORDER BY kind, tenant_id")
            .fetch_all(&self.admin)
            .await
            .unwrap()
    }
}

/// DET-001, DET-007
#[tokio::test]
async fn a_burst_is_found_for_the_tenant_that_makes_it() {
    let world = World::new().await;
    let big: Uuid = sqlx::query_scalar("INSERT INTO tenants (name) VALUES ('big') RETURNING id")
        .fetch_one(&world.admin)
        .await
        .unwrap();
    // What is usual for one is a hundred times what is usual for the other.
    world.used(big, "api.test", 0..240, (20_000, 200 * MIB)).await;
    world.used(world.tenant, "api.test", 1..240, (200, 2 * MIB)).await;
    assert_eq!(world.alerts().await, []);

    world.used(world.tenant, "api.test", 0..1, (20_000, 200 * MIB)).await;
    let alert = |kind: &str| (world.tenant, kind.to_string(), "*".to_string());
    let expected =
        [alert("rate_day"), alert("rate_hour"), alert("volume_day"), alert("volume_hour")];
    assert_eq!(world.alerts().await, expected[..]);
    assert_eq!(world.alerts().await, expected[..], "an alert is raised once");

    let audited: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT tenant_id, motif FROM audit_log WHERE action = 'egress:anomaly' ORDER BY seq",
    )
    .fetch_all(&world.admin)
    .await
    .unwrap();
    assert_eq!(audited.len(), 4);
    assert!(audited.iter().all(|(tenant, _)| *tenant == world.tenant));
}

/// DET-005
#[tokio::test]
async fn a_slow_leak_to_an_allowed_destination_is_found() {
    let world = World::new().await;
    world.used(world.tenant, "api.test", 24..240, (20, MIB / 10)).await;
    // No hour of it is worth an alert.
    world.used(world.tenant, "api.test", 0..24, (20, 10 * MIB)).await;
    let expected = (world.tenant, "volume_day".to_string(), "*".to_string());
    assert_eq!(world.alerts().await, [expected]);
}

/// DET-001
#[tokio::test]
async fn a_new_destination_is_found_once_the_tenant_has_a_past() {
    let world = World::new().await;
    world.used(world.tenant, "api.test", 0..48, (1, 1)).await;
    world.used(world.tenant, "new.test", 0..1, (1, 1)).await;
    assert_eq!(world.alerts().await, []);
    world.used(world.tenant, "api.test", 48..240, (1, 1)).await;
    let expected = (world.tenant, "new_destination".to_string(), "new.test".to_string());
    assert_eq!(world.alerts().await, [expected]);
}
