// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! Test support: a migrated, throwaway database per test, and nodes to run.

#![allow(clippy::expect_used)]

mod idp;
mod nodes;

use std::path::PathBuf;
use std::str::FromStr;

use sqlx::postgres::{PgConnectOptions, PgConnection, PgPool, PgPoolOptions};
use sqlx::{AssertSqlSafe, Connection, Executor};
use uuid::Uuid;

pub use idp::{IdentityProvider, AUDIENCE};
pub use nodes::{node, wasi_node};

pub struct TestDb {
    pub options: PgConnectOptions,
    /// Connected as the owner, so it bypasses RLS. For setup and assertions only.
    pub admin: PgPool,
}

impl TestDb {
    /// Creates a database on the server of `DATABASE_URL` and applies `db/migrations` to it.
    pub async fn new() -> Self {
        let url = std::env::var("DATABASE_URL")
            .expect("DATABASE_URL must point to a Postgres server (see .env.example)");
        let server = PgConnectOptions::from_str(&url).expect("DATABASE_URL is a Postgres URL");
        let name = format!("test_{}", Uuid::new_v4().simple());
        let mut connection =
            PgConnection::connect_with(&server).await.expect("connect to the test server");
        connection
            .execute(AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .await
            .expect("create the test database");

        let options = server.clone().database(&name);
        let admin = PgPoolOptions::new()
            .max_connections(3)
            .connect_with(options.clone())
            .await
            .expect("connect to the test database");
        // Roles are shared by the whole server: migrations that touch them cannot overlap.
        connection.execute("SELECT pg_advisory_lock(771)").await.expect("lock");
        for migration in migrations() {
            admin.execute(AssertSqlSafe(migration)).await.expect("apply a migration");
        }
        connection.execute("SELECT pg_advisory_unlock(771)").await.expect("unlock");
        Self { options, admin }
    }

    pub async fn tenant(&self, name: &str) -> Uuid {
        sqlx::query_scalar("INSERT INTO tenants (name) VALUES ($1) RETURNING id")
            .bind(name)
            .fetch_one(&self.admin)
            .await
            .expect("create a tenant")
    }
}

fn migrations() -> Vec<String> {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../db/migrations");
    let mut files: Vec<_> = std::fs::read_dir(directory)
        .expect("read db/migrations")
        .map(|entry| entry.expect("read a directory entry").path())
        .filter(|path| path.extension().is_some_and(|e| e == "sql"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let source = std::fs::read_to_string(path).expect("read a migration");
            let (up, _) = source.split_once("-- migrate:down").expect("a dbmate migration");
            up.to_string()
        })
        .collect()
}
