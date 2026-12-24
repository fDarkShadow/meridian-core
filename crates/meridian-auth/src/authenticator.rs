// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::Arc;
use std::time::Duration;

use base64::prelude::{Engine as _, BASE64_URL_SAFE_NO_PAD};
use jsonwebtoken::{decode, decode_header, Algorithm, Validation};
use meridian_engine::EngineError;
use meridian_types::{Actor, TenantId};
use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;
use tracing::debug;

use crate::keys::Keys;
use crate::permission::delegated_by;
use crate::{Permission, Permissions, Roles};

/// Public-key algorithms only: with a shared secret, whoever verifies a token can forge one.
const ALGORITHMS: [Algorithm; 9] = [
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::PS384,
    Algorithm::PS512,
    Algorithm::ES256,
    Algorithm::ES384,
    Algorithm::EdDSA,
];

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    pub issuers: Vec<IssuerConfig>,
    /// `MCP-006`: a server deployed for one tenant refuses the tokens of the others.
    #[serde(default)]
    pub only_tenant: Option<TenantId>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssuerConfig {
    pub issuer: String,
    pub audience: String,
    /// Set when the issuer belongs to one tenant: it cannot speak for another one.
    #[serde(default)]
    pub tenant: Option<TenantId>,
    /// JSON pointers into the claims, for the providers that name them otherwise.
    #[serde(default = "default_tenant_claim")]
    pub tenant_claim: String,
    #[serde(default = "default_roles_claim")]
    pub roles_claim: String,
}

fn default_tenant_claim() -> String {
    "/tenant_id".into()
}

fn default_roles_claim() -> String {
    "/roles".into()
}

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("{0}")]
    Unauthenticated(&'static str),
    #[error("the identity provider cannot be reached: {0}")]
    Provider(String),
    #[error(transparent)]
    Engine(#[from] EngineError),
}

/// The caller of one request. It carries permissions, not roles.
#[derive(Clone, Debug, PartialEq)]
pub struct Principal {
    pub tenant: TenantId,
    pub actor: Actor,
    pub permissions: Permissions,
}

impl Principal {
    pub fn may(&self, permission: Permission) -> bool {
        self.permissions.contains(&permission)
    }

    pub fn is_agent(&self) -> bool {
        matches!(self.actor, Actor::Agent { .. })
    }
}

#[derive(Clone)]
pub struct Authenticator(Arc<Inner>);

struct Inner {
    issuers: Vec<(IssuerConfig, Keys)>,
    only_tenant: Option<TenantId>,
    roles: Roles,
}

impl Authenticator {
    pub fn new(config: AuthConfig, roles: Roles) -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let issuers = config
            .issuers
            .into_iter()
            .map(|issuer| {
                let keys = Keys::new(client.clone(), issuer.issuer.clone());
                (issuer, keys)
            })
            .collect();
        Ok(Self(Arc::new(Inner { issuers, only_tenant: config.only_tenant, roles })))
    }

    pub async fn authenticate(&self, token: &str) -> Result<Principal, AuthError> {
        let refused = AuthError::Unauthenticated;
        let claimed = unverified_issuer(token).ok_or(refused("not a token"))?;
        let (config, keys) = self
            .0
            .issuers
            .iter()
            .find(|(config, _)| config.issuer == claimed)
            .ok_or(refused("unknown issuer"))?;
        let claims = verify(token, config, keys).await?;

        let tenant = claims
            .pointer(&config.tenant_claim)
            .and_then(Value::as_str)
            .and_then(|tenant| tenant.parse().ok())
            .or(config.tenant)
            .ok_or(refused("the token names no tenant"))?;
        if [config.tenant, self.0.only_tenant].into_iter().flatten().any(|only| only != tenant) {
            return Err(refused("the token is for another tenant"));
        }
        let text = |name: &str| claims.get(name).and_then(Value::as_str);
        let user = text("sub").ok_or(refused("the token has no subject"))?.to_string();
        let roles = strings(claims.pointer(&config.roles_claim));
        let (mut permissions, agent_payloads) = self.0.roles.permissions(tenant, &roles).await?;

        // `MCP-007`: an agent has at most what its user may do and what its scopes delegate.
        let mut scopes: Vec<&str> = text("scope").unwrap_or_default().split(' ').collect();
        scopes.retain(|scope| scope.starts_with("mcp:"));
        let delegate = claims.pointer("/act/sub").and_then(Value::as_str);
        let actor = if delegate.is_some() || !scopes.is_empty() {
            let agent = delegate.or(text("azp")).or(text("client_id")).unwrap_or("unknown");
            let delegated: Permissions =
                scopes.iter().flat_map(|scope| delegated_by(scope)).copied().collect();
            permissions.retain(|permission| delegated.contains(permission));
            if !agent_payloads {
                permissions.remove(&Permission::PayloadRead);
            }
            Actor::Agent { agent: agent.to_string(), user }
        } else {
            Actor::User(user)
        };
        Ok(Principal { tenant, actor, permissions })
    }
}

async fn verify(token: &str, config: &IssuerConfig, keys: &Keys) -> Result<Value, AuthError> {
    let refused = AuthError::Unauthenticated;
    let header = decode_header(token).map_err(|_| refused("not a token"))?;
    if !ALGORITHMS.contains(&header.alg) {
        return Err(refused("the algorithm is not allowed"));
    }
    let id = header.kid.ok_or(refused("the token names no key"))?;
    let key =
        keys.get(&id).await.map_err(AuthError::Provider)?.ok_or(refused("unknown signing key"))?;
    let mut validation = Validation::new(header.alg);
    validation.set_issuer(&[&config.issuer]);
    validation.set_audience(&[&config.audience]);
    validation.set_required_spec_claims(&["exp", "iss", "aud"]);
    validation.validate_nbf = true;
    validation.leeway = 30;
    let verified = decode::<Value>(token, &key, &validation).map_err(|e| {
        debug!(error = %e, "refused a token");
        refused("the token is not valid")
    })?;
    Ok(verified.claims)
}

/// Only chooses which issuer has to verify the token.
fn unverified_issuer(token: &str) -> Option<String> {
    let payload = BASE64_URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
    let claims: Value = serde_json::from_slice(&payload).ok()?;
    Some(claims.get("iss")?.as_str()?.to_string())
}

fn strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => {
            items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect()
        }
        Some(Value::String(text)) => text.split(' ').map(str::to_string).collect(),
        _ => Vec::new(),
    }
}
