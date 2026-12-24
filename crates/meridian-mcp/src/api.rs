// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::time::Duration;

use meridian_types::{Secret, TenantId};
use reqwest::{Client, Method, StatusCode};
use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;
use tracing::warn;
use url::Url;

/// The control API, always with the token of the caller.
#[derive(Clone)]
pub(crate) struct ControlApi {
    base: Url,
    client: Client,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Caller {
    pub tenant: TenantId,
    pub actor: String,
    pub agent: bool,
    pub permissions: Vec<String>,
}

#[derive(Debug, Error)]
pub(crate) enum ApiError {
    #[error("{message}")]
    Refused { status: StatusCode, message: String },
    #[error("the control API does not answer")]
    Unavailable,
}

/// A call to make, whose path segments are not encoded yet.
#[derive(Debug)]
pub(crate) struct Call {
    pub method: Method,
    pub path: Vec<String>,
    pub query: Vec<(&'static str, String)>,
    pub body: Option<Value>,
}

impl Call {
    pub fn new(method: Method, path: &[&str]) -> Self {
        let path = path.iter().map(ToString::to_string).collect();
        Self { method, path, query: Vec::new(), body: None }
    }

    pub fn query(mut self, query: Vec<(&'static str, String)>) -> Self {
        self.query = query;
        self
    }

    pub fn body(mut self, body: Value) -> Self {
        self.body = Some(body);
        self
    }
}

impl ControlApi {
    pub fn new(base: Url) -> reqwest::Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self { base, client })
    }

    pub async fn caller(&self, token: &Secret<String>) -> Result<Caller, ApiError> {
        let caller = self.send(token, Call::new(Method::GET, &["me"])).await?;
        serde_json::from_value(caller).map_err(|_| ApiError::Unavailable)
    }

    pub async fn send(&self, token: &Secret<String>, call: Call) -> Result<Value, ApiError> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| ApiError::Unavailable)?
            .pop_if_empty()
            .push("v1")
            .extend(&call.path);
        if !call.query.is_empty() {
            url.query_pairs_mut().extend_pairs(&call.query);
        }
        #[allow(clippy::disallowed_methods)]
        let mut request = self.client.request(call.method, url).bearer_auth(token.expose_secret());
        if let Some(body) = &call.body {
            request = request.header("content-type", "application/json").body(body.to_string());
        }
        let unavailable = |e: reqwest::Error| {
            warn!(error = %e.without_url(), "the control API does not answer");
            ApiError::Unavailable
        };
        let response = request.send().await.map_err(unavailable)?;
        let status = response.status();
        let body = response.bytes().await.map_err(unavailable)?;
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        match status.as_u16() {
            200..=299 => Ok(body),
            400..=499 => {
                let message = body["error"].as_str().unwrap_or("refused").to_string();
                Err(ApiError::Refused { status, message })
            }
            _ => Err(ApiError::Unavailable),
        }
    }
}
