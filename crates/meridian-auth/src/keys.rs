// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::DecodingKey;
use serde::Deserialize;
use tokio::sync::Mutex;

const FRESH: Duration = Duration::from_secs(3600);
/// Between two downloads that an unknown key id causes.
const PAUSE: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    jwks_uri: String,
}

/// The signing keys of one issuer, found through the standard discovery document (`MCP-005`).
pub(crate) struct Keys {
    client: reqwest::Client,
    issuer: String,
    cached: Mutex<Option<Cached>>,
}

struct Cached {
    keys: HashMap<String, Arc<DecodingKey>>,
    at: Instant,
}

impl Keys {
    pub fn new(client: reqwest::Client, issuer: String) -> Self {
        Self { client, issuer, cached: Mutex::new(None) }
    }

    /// `None` when the issuer has no such key.
    pub async fn get(&self, id: &str) -> Result<Option<Arc<DecodingKey>>, String> {
        let mut cached = self.cached.lock().await;
        if let Some(cache) = cached.as_ref() {
            let known = cache.keys.get(id).cloned();
            let age = cache.at.elapsed();
            if age < PAUSE || (known.is_some() && age < FRESH) {
                return Ok(known);
            }
        }
        match self.download().await {
            Ok(keys) => {
                let key = keys.get(id).cloned();
                *cached = Some(Cached { keys, at: Instant::now() });
                Ok(key)
            }
            // The provider is down: the keys that are known stay good.
            Err(e) => match cached.as_ref().and_then(|cache| cache.keys.get(id)) {
                Some(key) => Ok(Some(Arc::clone(key))),
                None => Err(e),
            },
        }
    }

    async fn download(&self) -> Result<HashMap<String, Arc<DecodingKey>>, String> {
        let base = self.issuer.trim_end_matches('/');
        let url = format!("{base}/.well-known/openid-configuration");
        let discovery: Discovery = self.fetch(&url).await?;
        if discovery.issuer != self.issuer {
            return Err(format!("{url} describes another issuer"));
        }
        let set: JwkSet = self.fetch(&discovery.jwks_uri).await?;
        Ok(set
            .keys
            .iter()
            .filter_map(|jwk| {
                let id = jwk.common.key_id.clone()?;
                Some((id, Arc::new(DecodingKey::from_jwk(jwk).ok()?)))
            })
            .collect())
    }

    async fn fetch<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T, String> {
        let response = self.client.get(url).send().await.map_err(|e| e.to_string())?;
        let response = response.error_for_status().map_err(|e| e.to_string())?;
        let body = response.bytes().await.map_err(|e| e.to_string())?;
        serde_json::from_slice(&body).map_err(|e| format!("{url}: {e}"))
    }
}
