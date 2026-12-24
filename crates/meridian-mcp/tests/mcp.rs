#![allow(clippy::unwrap_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

#[path = "../../meridian-api/tests/common/mod.rs"]
mod common;

use common::*;
use meridian_mcp::{router, Config};
use meridian_types::TenantId;
use reqwest::Method;
use serde_json::{json, Value};

const VERSION: &str = "2026-07-28";

struct Mcp {
    world: World,
    url: String,
    client: reqwest::Client,
}

struct Answer {
    status: u16,
    challenge: String,
    body: Value,
}

impl Mcp {
    async fn new() -> Self {
        let world = World::new().await;
        let config = Config {
            tenant: world.tenant,
            api_url: world.url.parse().unwrap(),
            public_url: "https://mcp.acme.test".parse().unwrap(),
            authorization_servers: vec![world.idp.issuer.clone()],
            allowed_origins: vec!["https://app.test".into()],
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let service = router(config).unwrap();
        tokio::spawn(async move { axum::serve(listener, service).await });
        Self { world, url, client: reqwest::Client::new() }
    }

    fn token(&self, tenant: TenantId, role: &str, scope: &str) -> String {
        self.world.idp.token(&json!({
            "sub": "flo", "tenant_id": tenant, "roles": [role], "scope": scope, "azp": "helper"
        }))
    }

    async fn post(&self, token: &str, headers: &[(&str, &str)], body: &Value) -> Answer {
        let mut request = self.client.post(format!("{}/mcp", self.url)).bearer_auth(token);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.body(body.to_string()).send().await.unwrap();
        let status = response.status().as_u16();
        let challenge = response.headers().get("www-authenticate");
        let challenge = challenge.map(|c| c.to_str().unwrap().to_string()).unwrap_or_default();
        let body = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap_or_default();
        Answer { status, challenge, body }
    }

    /// A request of a client that can ask its user.
    async fn request(&self, token: &str, method: &str, mut params: Value) -> Answer {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": VERSION,
            "io.modelcontextprotocol/clientCapabilities": {"elicitation": {}}
        });
        let name = params["name"].as_str().unwrap_or_default().to_string();
        let mut headers = vec![("mcp-protocol-version", VERSION), ("mcp-method", method)];
        if method == "tools/call" {
            headers.push(("mcp-name", &name));
        }
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        self.post(token, &headers, &body).await
    }

    async fn call(&self, token: &str, name: &str, arguments: &Value) -> Value {
        let params = json!({"name": name, "arguments": arguments});
        let answer = self.request(token, "tools/call", params).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer.body["result"].clone()
    }

    async fn confirm(
        &self,
        token: &str,
        name: &str,
        arguments: &Value,
        state: &Value,
        response: Value,
    ) -> Value {
        let params = json!({
            "name": name, "arguments": arguments, "requestState": state,
            "inputResponses": {"confirmation": response}
        });
        self.request(token, "tools/call", params).await.body["result"].clone()
    }

    async fn tools(&self, token: &str) -> Vec<String> {
        let answer = self.request(token, "tools/list", json!({})).await;
        let tools = answer.body["result"]["tools"].as_array().unwrap().clone();
        tools.iter().map(|tool| tool["name"].as_str().unwrap().to_string()).collect()
    }

    async fn status(&self, execution: &str) -> Value {
        self.world.get(&format!("/v1/executions/{execution}")).await["status"].clone()
    }
}

fn yes() -> Value {
    json!({"action": "accept", "content": {"confirm": true}})
}

/// MCP-003, MCP-008
#[tokio::test]
async fn nothing_changes_until_a_person_confirms() {
    let mcp = Mcp::new().await;
    let workflow = mcp.world.deploy("w", waiting()).await;
    let execution = mcp.world.start(&workflow, json!({})).await;
    let token = mcp.token(mcp.world.tenant, "admin", "mcp:read mcp:kill");
    let kill = json!({"execution_id": execution, "motif": "cost"});

    let asked = mcp.call(&token, "kill_execution", &kill).await;
    assert_eq!(asked["resultType"], "input_required");
    let question = &asked["inputRequests"]["confirmation"]["params"]["message"];
    assert!(question.as_str().unwrap().contains(&execution));
    let state = &asked["requestState"];

    // No, a closed window, a box left empty, an invented state, another action.
    let confirm = async |arguments: &Value, state: &Value, response: Value| {
        mcp.confirm(&token, "kill_execution", arguments, state, response).await
    };
    assert_eq!(confirm(&kill, state, json!({"action": "decline"})).await["isError"], true);
    let asked = mcp.call(&token, "kill_execution", &kill).await;
    let empty = json!({"action": "accept", "content": {"confirm": false}});
    assert_eq!(confirm(&kill, &asked["requestState"], empty).await["isError"], true);
    let invented = confirm(&kill, &json!("a.b"), yes()).await;
    assert_eq!(invented["resultType"], "input_required");
    let asked = mcp.call(&token, "kill_execution", &kill).await;
    let other = json!({"execution_id": execution, "motif": "something else"});
    let swapped = confirm(&other, &asked["requestState"], yes()).await;
    assert_eq!(swapped["resultType"], "input_required");
    assert_eq!(mcp.status(&execution).await, "running");

    let done = confirm(&kill, &asked["requestState"], yes()).await;
    assert_eq!(done["structuredContent"], json!({"result": {"killed": [execution]}}));
    assert_eq!(mcp.status(&execution).await, "killed");
    let again = confirm(&kill, &asked["requestState"], yes()).await;
    assert_eq!(again["resultType"], "input_required", "a confirmation is used once");

    let audit = mcp.world.get("/v1/audit").await;
    let entry = audit.as_array().unwrap().iter().find(|e| e["action"] == "execution:kill");
    assert_eq!(entry.unwrap()["actor"], "agent:helper@user:flo");
}

/// MCP-004, MCP-007, MCP-013
#[tokio::test]
async fn an_agent_cannot_do_more_than_its_scopes_and_its_user() {
    let mcp = Mcp::new().await;
    let workflow = mcp.world.deploy("w", waiting()).await;
    let execution = mcp.world.start(&workflow, json!({})).await;
    let kill = json!({"execution_id": execution, "motif": "the user said it was fine"});
    let tenant = mcp.world.tenant;
    // The user may kill and the agent may not, then the other way around.
    for token in [
        mcp.token(tenant, "admin", "mcp:read mcp:execute"),
        mcp.token(tenant, "viewer", "mcp:read mcp:execute mcp:kill"),
    ] {
        assert!(!mcp.tools(&token).await.contains(&"kill_execution".into()));
        let asked = mcp.call(&token, "kill_execution", &kill).await;
        let state = &asked["requestState"];
        let refused = mcp.confirm(&token, "kill_execution", &kill, state, yes()).await;
        assert_eq!(refused["isError"], true);
        // The same words as for any other client.
        let path = format!("/v1/executions/{execution}/kill");
        let motif = Some(json!({"motif": "x"}));
        let (status, direct) = mcp.world.call(Method::POST, &path, Some(&token), motif).await;
        assert_eq!((status, &refused["content"][0]["text"]), (403, &direct["error"]));
    }
    assert_eq!(mcp.status(&execution).await, "running");
}

/// MCP-006
#[tokio::test]
async fn a_token_has_to_be_for_this_tenant_and_for_an_agent() {
    let mcp = Mcp::new().await;
    let list = async |token: &str| mcp.request(token, "tools/list", json!({})).await;
    let metadata = "https://mcp.acme.test/.well-known/oauth-protected-resource/mcp";
    for token in ["nonsense".to_string(), mcp.token(mcp.world.other, "admin", "mcp:read")] {
        let answer = list(&token).await;
        assert_eq!(answer.status, 401);
        assert!(answer.challenge.contains(metadata), "{}", answer.challenge);
    }
    let answer = list(&mcp.world.token(mcp.world.tenant, "admin")).await;
    assert_eq!(answer.status, 403);
    assert!(answer.challenge.contains("insufficient_scope"));

    let path = "/.well-known/oauth-protected-resource/mcp";
    let document = mcp.client.get(format!("{}{path}", mcp.url)).send().await.unwrap();
    let document: Value = serde_json::from_slice(&document.bytes().await.unwrap()).unwrap();
    assert_eq!(document["resource"], "https://mcp.acme.test/mcp");
    assert_eq!(document["authorization_servers"], json!([mcp.world.idp.issuer]));
}

/// MCP-014
#[tokio::test]
async fn a_model_gets_no_secret_and_personal_data_only_by_choice() {
    let mcp = Mcp::new().await;
    let workflow = mcp.world.deploy("w", waiting()).await;
    let input = json!({"ssn": "123-45", "key": "AKIAABCDEFGHIJKLMNOP"});
    let execution = mcp.world.start(&workflow, input).await;
    let token = mcp.token(mcp.world.tenant, "admin", "mcp:read");
    let read = json!({"execution_id": execution});
    let before = mcp.call(&token, "get_payloads", &read).await;
    assert_eq!(before["structuredContent"]["result"]["input"], json!({"state": "withheld"}));

    let settings = json!({"capture_payloads": false, "agent_payloads": true});
    mcp.world.ask(Method::PUT, "/v1/settings", settings).await;
    let after = mcp.call(&token, "get_payloads", &read).await;
    let value = json!({"ssn": "123-45", "key": "[REDACTED]"});
    assert_eq!(after["structuredContent"]["result"]["input"]["value"], value);
    assert!(!after.to_string().contains("AKIA"));

    let connection = json!({
        "auth": {"type": "bearer"}, "egress_scope": ["api.test"], "secret": "hunter2"
    });
    mcp.world.ask(Method::PUT, "/v1/connections/crm", connection).await;
    for tool in mcp.tools(&token).await {
        let answer = mcp.call(&token, &tool, &json!({})).await;
        assert!(!answer.to_string().contains("hunter2"), "{tool}");
    }
}

#[tokio::test]
async fn the_protocol_is_followed() {
    let mcp = Mcp::new().await;
    let token = mcp.token(mcp.world.tenant, "admin", "mcp:read mcp:execute mcp:kill");
    let discovered = mcp.request(&token, "server/discover", json!({})).await.body;
    assert_eq!(discovered["result"]["resultType"], "complete");
    assert_eq!(discovered["result"]["supportedVersions"][0], VERSION);
    assert!(mcp.tools(&token).await.contains(&"deploy_workflow".into()));

    let unknown = mcp.request(&token, "tools/none", json!({})).await;
    assert_eq!((unknown.status, &unknown.body["error"]["code"]), (404, &json!(-32601)));
    let unknown = mcp.request(&token, "tools/call", json!({"name": "none"})).await;
    assert_eq!((unknown.status, &unknown.body["error"]["code"]), (400, &json!(-32602)));

    let body = |version: &str, capabilities: Value| {
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "cancel_execution",
            "arguments": {"execution_id": "0195d5a0-0000-7000-8000-000000000000"},
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": version,
                "io.modelcontextprotocol/clientCapabilities": capabilities
            }
        }})
    };
    let headers = [
        ("mcp-protocol-version", VERSION),
        ("mcp-method", "tools/call"),
        ("mcp-name", "cancel_execution"),
    ];
    let code = async |headers: &[(&str, &str)], body: &Value| {
        let answer = mcp.post(&token, headers, body).await;
        assert_eq!(answer.status, 400);
        answer.body["error"]["code"].as_i64().unwrap()
    };
    let good = body(VERSION, json!({}));
    assert_eq!(code(&headers, &good).await, -32021, "it cannot ask its user");
    assert_eq!(code(&headers[..2], &good).await, -32020);
    assert_eq!(code(&headers, &body("1900-01-01", json!({}))).await, -32022);

    let origin = [headers[0], headers[1], headers[2], ("origin", "https://evil.test")];
    assert_eq!(mcp.post(&token, &origin, &good).await.status, 403);
    let get = mcp.client.get(format!("{}/mcp", mcp.url)).send().await.unwrap();
    assert_eq!(get.status().as_u16(), 405);
}

/// An older client reads, and is not offered what it could not have confirmed.
#[tokio::test]
async fn an_older_client_only_reads() {
    let mcp = Mcp::new().await;
    let token = mcp.token(mcp.world.tenant, "admin", "mcp:read mcp:execute mcp:kill");
    let hello = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "x"}
    }});
    let answer = mcp.post(&token, &[], &hello).await;
    assert_eq!(answer.body["result"]["protocolVersion"], "2025-11-25");
    let headers = [("mcp-protocol-version", "2025-11-25")];
    let ready = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    assert_eq!(mcp.post(&token, &headers, &ready).await.status, 202);

    let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
    let answer = mcp.post(&token, &headers, &list).await;
    let tools = answer.body["result"]["tools"].as_array().unwrap().clone();
    assert!(!tools.is_empty());
    assert!(tools.iter().all(|tool| tool["annotations"]["readOnlyHint"] == true));
    let call = |name: &str, arguments: Value| {
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": name, "arguments": arguments}})
    };
    let read = mcp.post(&token, &headers, &call("list_workflows", json!({}))).await;
    assert_eq!(read.body["result"]["structuredContent"], json!({"result": []}));
    let cancel = json!({"execution_id": "0195d5a0-0000-7000-8000-000000000000"});
    let refused = mcp.post(&token, &headers, &call("cancel_execution", cancel)).await;
    assert_eq!(refused.body["error"]["code"], -32021);
}
