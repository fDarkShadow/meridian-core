// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use meridian_secrets::{Auth, Connection, SecretError};
use meridian_types::{Secret, TenantId};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use time::OffsetDateTime;

use crate::Egress;

/// A token is refreshed this long before it expires.
const MARGIN_SECONDS: i64 = 60;
const MAX_ANSWER_BYTES: usize = 64 << 10;

/// The material behind an `oauth2` connection. With a refresh token the host uses that grant,
/// and the client credentials otherwise.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Tokens {
    #[serde(skip_serializing_if = "Option::is_none")]
    access_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at: Option<i64>,
}

#[derive(Deserialize)]
struct Answer {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
}

#[derive(Debug, Error)]
pub(crate) enum OAuthError {
    #[error(transparent)]
    Secret(#[from] SecretError),
    /// The body of the answer stays out: it can hold a token.
    #[error("the token could not be refreshed: {0}")]
    Refresh(String),
}

impl Tokens {
    fn is_fresh(&self) -> bool {
        self.access_token.is_some()
            && self
                .expires_at
                .is_none_or(|at| at - MARGIN_SECONDS > OffsetDateTime::now_utc().unix_timestamp())
    }
}

impl Egress {
    /// `SEC-013`, `PROTO-010`: gives a valid access token, refreshed if needed. `rejected` is the
    /// token that the provider has just refused.
    pub(crate) async fn access_token(
        &self,
        tenant: TenantId,
        connection: &Connection,
        rejected: Option<&Secret<String>>,
    ) -> Result<Secret<String>, OAuthError> {
        let tokens = self.tokens(tenant, connection).await?;
        if let Some(token) = usable(&tokens, rejected) {
            return Ok(token);
        }
        // Providers accept a refresh token once: one worker refreshes, the others wait and read.
        let _permit = self
            .refreshes
            .acquire()
            .await
            .map_err(|_| OAuthError::Refresh("the worker stops".into()))?;
        let guard = self.connections.lock(tenant, &connection.name).await?;
        let tokens = self.tokens(tenant, connection).await?;
        if let Some(token) = usable(&tokens, rejected) {
            return Ok(token);
        }
        let tokens = self.refresh(connection, tokens).await?;
        let material = serde_json::to_vec(tokens_ref(&tokens))
            .map(Secret::new)
            .map_err(|_| OAuthError::Refresh("the tokens cannot be stored".into()))?;
        self.secrets.store(tenant, connection.secret_ref, material).await?;
        drop(guard);
        usable(&tokens, None)
            .ok_or_else(|| OAuthError::Refresh("the new token has already expired".into()))
    }

    async fn tokens(
        &self,
        tenant: TenantId,
        connection: &Connection,
    ) -> Result<Secret<Tokens>, OAuthError> {
        let reference = connection
            .secret_ref
            .ok_or_else(|| SecretError::NotFound(format!("the secret of `{}`", connection.name)))?;
        let material = self.secrets.resolve(tenant, reference).await?;
        #[allow(clippy::disallowed_methods)]
        let tokens = serde_json::from_slice(material.expose_secret()).map_err(|_| {
            SecretError::Invalid(format!("the secret of `{}` is not a token set", connection.name))
        })?;
        Ok(Secret::new(tokens))
    }

    #[allow(clippy::disallowed_methods)]
    async fn refresh(
        &self,
        connection: &Connection,
        tokens: Secret<Tokens>,
    ) -> Result<Secret<Tokens>, OAuthError> {
        let Auth::OAuth2 { token_url, client_id } = &connection.auth else {
            return Err(OAuthError::Refresh("not an OAuth connection".into()));
        };
        let failed = |reason: &str| OAuthError::Refresh(reason.to_string());
        let url = self.destination(token_url).map_err(|e| failed(&e))?;
        let current = tokens.expose_secret();
        let mut form = vec![("client_id", client_id.as_str())];
        match &current.refresh_token {
            Some(token) => {
                form.extend([("grant_type", "refresh_token"), ("refresh_token", token.as_str())]);
            }
            None => form.push(("grant_type", "client_credentials")),
        }
        if let Some(secret) = &current.client_secret {
            form.push(("client_secret", secret));
        }
        let mut response = self
            .client
            .post(url)
            .form(&form)
            .send()
            .await
            .map_err(|e| failed(&e.without_url().to_string()))?;
        if !response.status().is_success() {
            return Err(failed(&format!("the provider answered {}", response.status())));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| failed("no answer"))? {
            if body.len() + chunk.len() > MAX_ANSWER_BYTES {
                return Err(failed("the answer is too large"));
            }
            body.extend_from_slice(&chunk);
        }
        let answer: Answer =
            serde_json::from_slice(&body).map_err(|_| failed("the answer has no token"))?;
        let now = OffsetDateTime::now_utc().unix_timestamp();
        Ok(Secret::new(Tokens {
            access_token: Some(answer.access_token),
            refresh_token: answer.refresh_token.or_else(|| current.refresh_token.clone()),
            client_secret: current.client_secret.clone(),
            expires_at: answer.expires_in.map(|seconds| now.saturating_add(seconds)),
        }))
    }
}

#[allow(clippy::disallowed_methods)]
fn tokens_ref(tokens: &Secret<Tokens>) -> &Tokens {
    tokens.expose_secret()
}

#[allow(clippy::disallowed_methods)]
fn usable(tokens: &Secret<Tokens>, rejected: Option<&Secret<String>>) -> Option<Secret<String>> {
    let tokens = tokens.expose_secret();
    let token = tokens.access_token.clone().filter(|_| tokens.is_fresh())?;
    let refused = rejected.is_some_and(|rejected| *rejected.expose_secret() == token);
    (!refused).then(|| Secret::new(token))
}
