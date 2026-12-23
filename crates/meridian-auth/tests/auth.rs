#![allow(clippy::unwrap_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use meridian_auth::{AuthConfig, Authenticator, IssuerConfig, Permission, Permissions, Roles};
use meridian_engine::Db;
use meridian_testkit::{IdentityProvider, TestDb, AUDIENCE};
use meridian_types::{Actor, TenantId};
use serde_json::{json, Value};

struct World {
    idp: IdentityProvider,
    roles: Roles,
    admin: sqlx::PgPool,
    a: TenantId,
    b: TenantId,
}

impl World {
    async fn new() -> Self {
        let test = TestDb::new().await;
        let a = TenantId(test.tenant("a").await);
        let b = TenantId(test.tenant("b").await);
        let roles = Roles::new(Db::connect(test.options.clone(), 5).await.unwrap());
        let everything: Permissions = Permission::ALL.iter().copied().collect();
        roles.set(a, "admin", &everything, &Actor::System("test")).await.unwrap();
        Self { idp: IdentityProvider::start().await, roles, admin: test.admin, a, b }
    }

    fn issuer(&self) -> IssuerConfig {
        let config = json!({"issuer": self.idp.issuer, "audience": AUDIENCE});
        serde_json::from_value(config).unwrap()
    }

    fn authenticator(&self, issuer: IssuerConfig, only: Option<TenantId>) -> Authenticator {
        let config = AuthConfig { issuers: vec![issuer], only_tenant: only };
        Authenticator::new(config, self.roles.clone()).unwrap()
    }

    fn token(&self, tenant: TenantId, extra: Value) -> String {
        let mut claims = json!({"sub": "flo", "tenant_id": tenant, "roles": ["admin"]});
        for (name, value) in extra.as_object().unwrap() {
            claims[name] = value.clone();
        }
        self.idp.token(&claims)
    }
}

/// MCP-010 to MCP-012
#[tokio::test]
async fn a_role_means_what_its_tenant_says() {
    let world = World::new().await;
    let auth = world.authenticator(world.issuer(), None);
    let in_a = auth.authenticate(&world.token(world.a, json!({}))).await.unwrap();
    assert_eq!(in_a.actor, Actor::User("flo".into()));
    assert!(in_a.may(Permission::ExecutionKill));

    let in_b = auth.authenticate(&world.token(world.b, json!({}))).await.unwrap();
    assert!(in_b.permissions.is_empty(), "`admin` means nothing in b");
    let unmapped = world.token(world.a, json!({"roles": ["Admin", "root", "*"]}));
    assert!(auth.authenticate(&unmapped).await.unwrap().permissions.is_empty());

    sqlx::query("INSERT INTO role_permissions VALUES ($1, 'odd', 'everything')")
        .bind(world.a.0)
        .execute(&world.admin)
        .await
        .unwrap();
    let odd = world.token(world.a, json!({"roles": ["odd"]}));
    assert!(auth.authenticate(&odd).await.unwrap().permissions.is_empty());
}

/// MCP-005: the claims are where the provider puts them, here as Keycloak does.
#[tokio::test]
async fn any_provider_works() {
    let world = World::new().await;
    let issuer = IssuerConfig {
        roles_claim: "/realm_access/roles".into(),
        tenant_claim: "/organization/id".into(),
        ..world.issuer()
    };
    let token = world.idp.token(&json!({
        "sub": "flo", "organization": {"id": world.a}, "realm_access": {"roles": ["admin"]}
    }));
    let principal = world.authenticator(issuer, None).authenticate(&token).await.unwrap();
    assert!(principal.may(Permission::ExecutionKill));
}

/// MCP-006
#[tokio::test]
async fn bad_tokens_are_refused() {
    let world = World::new().await;
    let auth = world.authenticator(world.issuer(), None);
    let other = IdentityProvider::start().await;
    let mut forged = json!({"sub": "flo", "tenant_id": world.a, "iss": world.idp.issuer});
    let foreign_key = other.token(&forged);
    forged["iss"] = json!(other.issuer);
    let good = world.token(world.a, json!({}));
    let unsigned = format!("{}.", good.rsplit_once('.').unwrap().0);
    let cases = [
        ("expired", world.token(world.a, json!({"exp": 1}))),
        ("other audience", world.token(world.a, json!({"aud": "shop"}))),
        ("no tenant", world.token(world.a, json!({"tenant_id": null}))),
        ("not yet valid", world.token(world.a, json!({"nbf": 99_999_999_999_u64}))),
        ("signed by someone else", foreign_key),
        ("unknown issuer", other.token(&forged)),
        ("no signature", unsigned),
        ("garbage", "a.b.c".into()),
    ];
    for (case, token) in cases {
        assert!(auth.authenticate(&token).await.is_err(), "{case}");
    }
    assert!(auth.authenticate(&good).await.is_ok());

    // An issuer or a server of one tenant has no say in another one.
    let own = IssuerConfig { tenant: Some(world.b), ..world.issuer() };
    assert!(world.authenticator(own, None).authenticate(&good).await.is_err());
    let server_of_b = world.authenticator(world.issuer(), Some(world.b));
    assert!(server_of_b.authenticate(&good).await.is_err());
}

/// MCP-007, MCP-008, MCP-014
#[tokio::test]
async fn an_agent_has_a_part_of_what_its_user_has() {
    let world = World::new().await;
    let auth = world.authenticator(world.issuer(), None);
    let agent = async |scope: &str, roles: Value| {
        let claims = json!({"scope": scope, "act": {"sub": "claude"}, "roles": roles});
        auth.authenticate(&world.token(world.a, claims)).await.unwrap()
    };
    let reader = agent("openid mcp:read", json!(["admin"])).await;
    assert_eq!(reader.actor.to_string(), "agent:claude@user:flo");
    assert!(reader.may(Permission::ExecutionRead));
    assert!(!reader.may(Permission::ExecutionStart) && !reader.may(Permission::ExecutionKill));
    assert!(!reader.may(Permission::PayloadRead), "the tenant did not opt in");

    let all = agent("mcp:read mcp:execute mcp:kill", json!(["admin"])).await;
    assert!(all.may(Permission::ExecutionKill) && all.may(Permission::ExecutionStart));
    assert!(!all.may(Permission::ConnectionWrite) && !all.may(Permission::TenantWrite));
    let nobody = agent("mcp:kill", json!(["unknown"])).await;
    assert!(nobody.permissions.is_empty(), "a scope adds nothing to the user");
    assert!(agent("openid", json!(["admin"])).await.permissions.is_empty());

    sqlx::query("UPDATE tenants SET agent_payloads = true").execute(&world.admin).await.unwrap();
    assert!(agent("mcp:read", json!(["admin"])).await.may(Permission::PayloadRead));
}
