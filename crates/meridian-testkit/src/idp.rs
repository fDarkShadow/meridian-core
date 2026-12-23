// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::time::{SystemTime, UNIX_EPOCH};

use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use axum::{Json, Router};
use base64::prelude::{Engine as _, BASE64_URL_SAFE_NO_PAD};
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use serde_json::{json, Value};

pub const AUDIENCE: &str = "meridian";

/// An OpenID Connect provider with nothing but the standard discovery document and its keys.
pub struct IdentityProvider {
    pub issuer: String,
    key: EncodingKey,
}

impl IdentityProvider {
    pub async fn start() -> Self {
        let document = Ed25519KeyPair::generate_pkcs8(&aws_lc_rs::rand::SystemRandom::new())
            .expect("generate a key");
        let pair = Ed25519KeyPair::from_pkcs8(document.as_ref()).expect("read the key");
        let x = BASE64_URL_SAFE_NO_PAD.encode(pair.public_key().as_ref());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listen");
        let issuer = format!("http://{}", listener.local_addr().expect("the address"));
        let discovery = json!({"issuer": issuer, "jwks_uri": format!("{issuer}/keys")});
        let jwk = json!({"kty": "OKP", "crv": "Ed25519", "alg": "EdDSA", "kid": "k1", "x": x});
        let keys = json!({ "keys": [jwk] });
        let answer = |body: Value| axum::routing::get(move || std::future::ready(Json(body)));
        let router = Router::new()
            .route("/.well-known/openid-configuration", answer(discovery))
            .route("/keys", answer(keys));
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self { issuer, key: EncodingKey::from_ed_der(document.as_ref()) }
    }

    /// A valid token, unless `claims` replaces what makes it valid.
    pub fn token(&self, claims: &Value) -> String {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("the clock").as_secs();
        let mut all = json!({"iss": self.issuer, "aud": AUDIENCE, "exp": now + 600, "iat": now});
        for (name, value) in claims.as_object().expect("claims are an object") {
            all[name] = value.clone();
        }
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some("k1".into());
        encode(&header, &all, &self.key).expect("sign the token")
    }
}
