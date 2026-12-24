// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::BTreeMap;

use hmac::{Hmac, KeyInit, Mac};
use meridian_secrets::SecretProvider;
use meridian_types::{Secret, TenantId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::definitions::{Config, Triggers};
use crate::events::NewEvent;
use crate::{Result, TriggerError};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Webhook {
    pub signature: Signature,
    /// Where the provider puts the identity of the event. Without it, the content identifies it.
    #[serde(default)]
    pub idempotency_header: Option<String>,
    /// How long the same content counts as a repetition.
    #[serde(default = "one_hour")]
    pub debounce_seconds: u32,
    /// Headers to give to the execution, next to the body.
    #[serde(default)]
    pub headers: Vec<String>,
}

fn one_hour() -> u32 {
    3600
}

/// How a call proves where it comes from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Signature {
    /// HMAC-SHA256 of the body, in hexadecimal.
    Hmac {
        header: String,
        /// Such as `sha256=`.
        #[serde(default)]
        prefix: String,
    },
    /// The secret itself.
    Token { header: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Received {
    Accepted(Uuid),
    Duplicate,
}

impl Signature {
    fn header(&self) -> &str {
        match self {
            Self::Hmac { header, .. } | Self::Token { header } => header,
        }
    }

    #[allow(clippy::disallowed_methods)]
    fn verify(&self, given: &str, secret: &Secret<Vec<u8>>, body: &[u8]) -> bool {
        // Comparing two MACs takes the same time wherever they differ.
        let mac = |data: &[u8]| {
            let mac = Hmac::<Sha256>::new_from_slice(secret.expose_secret()).ok()?;
            Some(mac.chain_update(data))
        };
        let expected_and_given = match self {
            Self::Hmac { prefix, .. } => mac(body)
                .zip(given.strip_prefix(prefix.as_str()).and_then(|hex| hex::decode(hex).ok())),
            Self::Token { .. } => mac(secret.expose_secret())
                .zip(mac(given.as_bytes()).map(|mac| mac.finalize().into_bytes().to_vec())),
        };
        expected_and_given.is_some_and(|(expected, given)| expected.verify_slice(&given).is_ok())
    }
}

impl Webhook {
    pub(crate) fn check(&self) -> Result<()> {
        let secret = self.signature.header();
        if secret.is_empty() {
            return Err(TriggerError::Invalid("the signature needs a header".into()));
        }
        if self.headers.iter().any(|header| header.eq_ignore_ascii_case(secret)) {
            return Err(TriggerError::Invalid(format!("`{secret}` cannot reach the execution")));
        }
        Ok(())
    }
}

impl Triggers {
    /// `LIFE-026`: when this returns, the event is stored and its execution will start, whatever
    /// happens to this process. `header` looks a header up without regard for case.
    pub async fn receive(
        &self,
        tenant: TenantId,
        id: Uuid,
        header: impl Fn(&str) -> Option<String>,
        body: &[u8],
    ) -> Result<Received> {
        let mut tx = self.engine.db().tenant(tenant).await?;
        let trigger = self.enabled(&mut tx, id).await?.ok_or(TriggerError::Refused)?;
        drop(tx);
        let (Config::Webhook(webhook), Some(secret_ref)) = (trigger.config, trigger.secret_ref)
        else {
            return Err(TriggerError::Refused);
        };
        let given = header(webhook.signature.header()).ok_or(TriggerError::Refused)?;
        let secret = self.secrets.resolve(tenant, secret_ref).await?;
        if !webhook.signature.verify(&given, &secret, body) {
            return Err(TriggerError::Refused);
        }
        drop(secret);
        let provider_key = webhook.idempotency_header.as_deref().and_then(&header);
        let (dedup_key, window) = match provider_key {
            Some(key) => (format!("key:{}", digest(key.as_bytes())), None),
            None => (format!("content:{}", digest(body)), Some(webhook.debounce_seconds)),
        };
        let headers: BTreeMap<String, String> = webhook
            .headers
            .iter()
            .filter_map(|name| header(name).map(|value| (name.to_ascii_lowercase(), value)))
            .collect();
        let body = serde_json::from_slice(body)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(body).into_owned()));
        let input = json!({ "body": body, "headers": headers });
        let new = NewEvent { trigger_id: id, dedup_key, window, input: &input };
        let mut tx = self.engine.db().tenant(tenant).await?;
        let stored = self.store_event(&mut tx, tenant, new).await?;
        tx.commit().await?;
        Ok(stored.map_or(Received::Duplicate, Received::Accepted))
    }
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signature_is_checked_against_the_body() {
        // RFC 4231, test case 2.
        let secret = Secret::new(b"Jefe".to_vec());
        let body = b"what do ya want for nothing?";
        let mac = "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843";
        let hmac = Signature::Hmac { header: "x-sig".into(), prefix: "sha256=".into() };
        assert!(hmac.verify(&format!("sha256={mac}"), &secret, body));
        assert!(!hmac.verify(mac, &secret, body));
        assert!(!hmac.verify(&format!("sha256={mac}"), &secret, b"something else"));
        assert!(!hmac.verify("sha256=", &secret, body));
        assert!(!hmac.verify("sha256=zz", &secret, body));

        let token = Signature::Token { header: "x-token".into() };
        assert!(token.verify("Jefe", &secret, body));
        assert!(!token.verify("jefe", &secret, body) && !token.verify("", &secret, body));
    }
}
