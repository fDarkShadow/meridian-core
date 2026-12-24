// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! Input: `{"method": "POST", "url": "...", "headers": {}, "body": any}`. Only `url` is needed.
//! A JSON answer is parsed. An answer that is not a success is an error, so that `Retry` and
//! `Catch` see it: `Http.Unavailable` can pass with time, `Http.Rejected` cannot.

use meridian::node::types::Error;
use meridian::node::{control, http};
use serde_json::{json, Map, Value};

wit_bindgen::generate!({ world: "node", path: "../../wit" });

struct HttpRequest;

impl Guest for HttpRequest {
    fn run(input: String) -> Result<String, Failure> {
        let request = Request::parse(&input).map_err(|cause| failure("Http.Input", cause))?;
        let connection = http::connection();
        let response = http::send(&http::Request {
            method: request.method,
            url: request.url,
            headers: request.headers,
            body: request.body,
            credential: connection.as_ref(),
        })
        .map_err(|e| match e {
            http::Error::Refused(reason) => failure("Http.Refused", reason),
            http::Error::Transport(reason) => failure("Http.Unavailable", reason),
            http::Error::TooLarge => failure("Http.TooLarge", "the answer is too large"),
        })?;
        match response.status {
            200..=399 => {
                Ok(json!({"status": response.status, "body": body(&response.body)}).to_string())
            }
            status @ (408 | 425 | 429 | 500..) => {
                Err(failure("Http.Unavailable", format!("status {status}")))
            }
            status => Err(failure("Http.Rejected", format!("status {status}"))),
        }
    }
}

struct Request {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}

impl Request {
    fn parse(input: &str) -> Result<Self, String> {
        let input: Value = serde_json::from_str(input).map_err(|e| e.to_string())?;
        let url = input["url"].as_str().ok_or("`url` is missing")?.to_string();
        let method = input["method"].as_str().unwrap_or("GET").to_uppercase();
        let given = input["headers"].as_object().cloned().unwrap_or_else(Map::new);
        let mut headers = Vec::with_capacity(given.len() + 2);
        for (name, value) in given {
            let value = value.as_str().ok_or_else(|| format!("header `{name}` is not text"))?;
            headers.push((name.to_lowercase(), value.to_string()));
        }
        let mut default = |name: &str, value: String| {
            if !headers.iter().any(|(given, _)| given == name) {
                headers.push((name.into(), value));
            }
        };
        let body = match &input["body"] {
            Value::Null => None,
            Value::String(text) => Some(text.clone().into_bytes()),
            value => {
                default("content-type", "application/json".into());
                Some(value.to_string().into_bytes())
            }
        };
        if !matches!(method.as_str(), "GET" | "HEAD") {
            // The call can be made twice. The provider may know how to recognize it.
            default("idempotency-key", control::idempotency_key());
        }
        Ok(Self { method, url, headers, body })
    }
}

fn body(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(bytes).into_owned()))
}

fn failure(name: &str, cause: impl Into<String>) -> Failure {
    Failure::Error(Error { name: name.into(), cause: cause.into() })
}

export!(HttpRequest);
