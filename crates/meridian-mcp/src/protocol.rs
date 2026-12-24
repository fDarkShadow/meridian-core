// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

/// The version without a handshake.
pub(crate) const CURRENT: &str = "2026-07-28";
/// Versions with a handshake. They cannot carry a question to a person in an answer, so their
/// clients only get the tools that read.
pub(crate) const OLDER: [&str; 2] = ["2025-11-25", "2025-06-18"];

const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const META_SERVER: &str = "io.modelcontextprotocol/serverInfo";

#[derive(Debug, Deserialize)]
pub(crate) struct Request {
    pub jsonrpc: String,
    /// Left out for a notification, which gets no answer.
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, PartialEq)]
pub(crate) struct RpcError {
    status: StatusCode,
    code: i32,
    message: String,
    data: Option<Value>,
}

impl RpcError {
    fn new(status: StatusCode, code: i32, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into(), data: None }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, -32602, message)
    }

    pub fn unparsable() -> Self {
        Self::new(StatusCode::BAD_REQUEST, -32700, "not a JSON-RPC request")
    }

    pub fn unknown_method(method: &str) -> Self {
        Self::new(StatusCode::NOT_FOUND, -32601, format!("unknown method `{method}`"))
    }

    pub fn internal() -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, -32603, "internal error")
    }

    fn header(name: &str) -> Self {
        let message = format!("the header `{name}` is missing or does not match the request");
        Self::new(StatusCode::BAD_REQUEST, -32020, message)
    }

    /// The client cannot ask its user, so nothing that needs a confirmation can happen.
    pub fn needs_elicitation() -> Self {
        let mut error = Self::new(
            StatusCode::BAD_REQUEST,
            -32021,
            "a person has to confirm this tool, and this client cannot ask one",
        );
        error.data = Some(json!({ "requiredCapabilities": { "elicitation": {} } }));
        error
    }

    fn unsupported_version(requested: &str) -> Self {
        let mut error = Self::new(StatusCode::BAD_REQUEST, -32022, "Unsupported protocol version");
        error.data = Some(json!({ "supported": supported(), "requested": requested }));
        error
    }

    pub fn response(self, id: Option<&Value>) -> Response {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let Some(data) = self.data {
            error["data"] = data;
        }
        let body = json!({ "jsonrpc": "2.0", "id": id, "error": error });
        (self.status, Json(body)).into_response()
    }
}

pub(crate) fn supported() -> Vec<&'static str> {
    [CURRENT].into_iter().chain(OLDER).collect()
}

/// What the client speaks, and whether it can put a question to a person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Client {
    pub current: bool,
    pub can_ask: bool,
}

impl Request {
    /// The headers repeat what the body says, for the proxies on the way. They have to agree.
    pub fn client(&self, headers: &HeaderMap) -> Result<Client, RpcError> {
        let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
        let announced = header("mcp-protocol-version");
        let meta = &self.params["_meta"];
        let Some(version) = meta.get(META_VERSION).and_then(Value::as_str) else {
            return match announced {
                Some(version) if OLDER.contains(&version) => {
                    Ok(Client { current: false, can_ask: false })
                }
                None if self.method == "initialize" => {
                    Ok(Client { current: false, can_ask: false })
                }
                Some(CURRENT) => Err(RpcError::invalid(format!("`_meta` needs `{META_VERSION}`"))),
                other => Err(RpcError::unsupported_version(other.unwrap_or("none"))),
            };
        };
        if version != CURRENT {
            return Err(RpcError::unsupported_version(version));
        }
        if announced != Some(version) {
            return Err(RpcError::header("MCP-Protocol-Version"));
        }
        if header("mcp-method") != Some(self.method.as_str()) {
            return Err(RpcError::header("Mcp-Method"));
        }
        if self.method == "tools/call" && header("mcp-name") != self.params["name"].as_str() {
            return Err(RpcError::header("Mcp-Name"));
        }
        let capabilities = meta
            .get(META_CAPABILITIES)
            .and_then(Value::as_object)
            .ok_or_else(|| RpcError::invalid(format!("`_meta` needs `{META_CAPABILITIES}`")))?;
        Ok(Client { current: true, can_ask: capabilities.contains_key("elicitation") })
    }
}

pub(crate) fn server_info() -> Value {
    json!({ "name": "meridian", "title": "Meridian", "version": env!("CARGO_PKG_VERSION") })
}

pub(crate) fn success(id: Option<&Value>, client: Client, mut result: Value) -> Response {
    if client.current {
        if result.get("resultType").is_none() {
            result["resultType"] = json!("complete");
        }
        result["_meta"] = json!({ META_SERVER: server_info() });
    }
    Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
}
