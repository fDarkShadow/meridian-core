#![allow(clippy::unwrap_used, clippy::disallowed_methods)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use base64::prelude::{Engine as _, BASE64_STANDARD};
use meridian_engine::Db;
use meridian_secrets::{
    Auth, Connections, EgressScope, Keyring, NewConnection, PostgresSecrets, SecretProvider,
};
use meridian_testkit::TestDb;
use meridian_types::{Actor, Secret, TenantId};
use sqlx::PgPool;

struct World {
    db: Db,
    admin: PgPool,
    tenant: TenantId,
    other: TenantId,
}

impl World {
    async fn new() -> Self {
        let test = TestDb::new().await;
        let tenant = TenantId(test.tenant("acme").await);
        let other = TenantId(test.tenant("other").await);
        let db = Db::connect(test.options.clone(), 5).await.unwrap();
        Self { db, admin: test.admin, tenant, other }
    }

    /// Newest first. The same id always gives the same key.
    fn secrets(&self, keks: &[&str]) -> PostgresSecrets {
        let keys: Vec<_> = keks
            .iter()
            .map(|id| {
                let key = BASE64_STANDARD.encode([id.as_bytes()[0]; 32]);
                serde_json::json!({ "id": id, "key": key })
            })
            .collect();
        let keyring = serde_json::json!({ "keys": keys }).to_string();
        PostgresSecrets::new(self.db.clone(), Keyring::parse(&keyring).unwrap())
    }

    async fn rows(&self) -> Vec<(i32, Vec<u8>)> {
        sqlx::query_as("SELECT key_version, ciphertext FROM secrets ORDER BY id")
            .fetch_all(&self.admin)
            .await
            .unwrap()
    }
}

fn material(text: &str) -> Secret<Vec<u8>> {
    Secret::new(text.as_bytes().to_vec())
}

/// SEC-003
#[tokio::test]
async fn the_master_key_rotates_without_encrypting_the_secrets_again() {
    let world = World::new().await;
    let old = world.secrets(&["a"]);
    let one = old.store(world.tenant, None, material("one")).await.unwrap();
    old.rotate_tenant_key(world.tenant).await.unwrap();
    let two = old.store(world.tenant, None, material("two")).await.unwrap();
    let before = world.rows().await;
    let mut versions: Vec<i32> = before.iter().map(|(version, _)| *version).collect();
    versions.sort_unstable();
    assert_eq!(versions, [1, 2]);

    assert_eq!(world.secrets(&["b", "a"]).rotate_key_encryption_key().await.unwrap(), 2);
    assert_eq!(world.rows().await, before);
    let new = world.secrets(&["b"]);
    for (reference, text) in [(one, "one"), (two, "two")] {
        let resolved = new.resolve(world.tenant, reference).await.unwrap();
        assert_eq!(resolved.expose_secret(), text.as_bytes());
    }
    assert!(old.resolve(world.tenant, one).await.is_err(), "the old key opens nothing");
}

/// SEC-003: the tenant, the secret and the key version are part of what is authenticated.
#[tokio::test]
async fn a_ciphertext_moved_elsewhere_does_not_open() {
    let world = World::new().await;
    let secrets = world.secrets(&["a"]);
    let mine = secrets.store(world.tenant, None, material("mine")).await.unwrap();
    let theirs = secrets.store(world.other, None, material("theirs")).await.unwrap();
    assert!(secrets.resolve(world.other, mine).await.is_err(), "RLS hides it");

    let swap =
        "UPDATE secrets SET ciphertext = (SELECT ciphertext FROM secrets WHERE tenant_id = $1)
                WHERE tenant_id = $2";
    sqlx::query(swap).bind(world.tenant.0).bind(world.other.0).execute(&world.admin).await.unwrap();
    assert!(secrets.resolve(world.other, theirs).await.is_err());

    let steal = "UPDATE tenant_keys SET wrapped_key =
                   (SELECT wrapped_key FROM tenant_keys WHERE tenant_id = $1) WHERE tenant_id = $2";
    sqlx::query(steal)
        .bind(world.tenant.0)
        .bind(world.other.0)
        .execute(&world.admin)
        .await
        .unwrap();
    assert!(secrets.resolve(world.other, theirs).await.is_err());
}

/// SEC-001
#[tokio::test]
async fn no_table_holds_the_secret() {
    let world = World::new().await;
    let secrets = world.secrets(&["a"]);
    let connections = Connections::new(world.db.clone(), secrets.clone());
    let actor = Actor::User("flo".into());
    let new = |secret: Option<&str>, auth: Auth| NewConnection {
        name: "crm".into(),
        auth,
        egress_scope: EgressScope::new(["api.crm.test"]).unwrap(),
        secret: secret.map(material),
    };
    assert!(connections.put(world.tenant, new(None, Auth::Bearer), &actor).await.is_err());
    let first = connections.put(world.tenant, new(Some("hunter2"), Auth::Bearer), &actor).await;
    let first = first.unwrap();
    assert!(!format!("{first:?}").contains("hunter2"));

    let dump: Vec<String> = sqlx::query_scalar(
        "SELECT query_to_xml(format('SELECT * FROM %s', c.oid::regclass), true, false, '')::text
         FROM pg_class c WHERE relkind = 'r' AND relnamespace = 'public'::regnamespace",
    )
    .fetch_all(&world.admin)
    .await
    .unwrap();
    let hidden = [BASE64_STANDARD.encode("hunter2"), "hunter2".into()];
    assert!(dump.iter().any(|table| table.contains("api.crm.test")));
    assert!(!dump.iter().any(|table| hidden.iter().any(|h| table.contains(h))));

    // Changing the scope keeps the secret; removing the connection removes it.
    let auth = Auth::Header { name: "x-key".into() };
    let second = connections.put(world.tenant, new(None, auth), &actor).await.unwrap();
    assert_eq!((first.id, first.secret_ref), (second.id, second.secret_ref));
    let reference = second.secret_ref.unwrap();
    let resolved = secrets.resolve(world.tenant, reference).await.unwrap();
    assert_eq!(resolved.expose_secret(), b"hunter2");
    assert!(connections.get(world.other, "crm").await.unwrap().is_none());
    assert!(connections.delete(world.tenant, "crm", &actor).await.unwrap());
    assert!(secrets.resolve(world.tenant, reference).await.is_err());
}

#[test]
fn a_bad_keyring_is_refused_without_quoting_it() {
    let short = r#"{"keys": [{"id": "a", "key": "aHVudGVyMg=="}]}"#;
    let twice = format!(
        r#"{{"keys": [{{"id": "a", "key": "{0}"}}, {{"id": "a", "key": "{0}"}}]}}"#,
        BASE64_STANDARD.encode([1; 32])
    );
    for source in [short, &twice, r#"{"keys": []}"#, r#"{"keys": ["hunter2"]}"#] {
        let error = Keyring::parse(source).unwrap_err().to_string();
        assert!(!error.contains("hunter2") && !error.contains("aHVudGVyMg"), "{error}");
    }
}
