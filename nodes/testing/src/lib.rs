// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! A node that misbehaves on demand, for the tests of the runtime.

use meridian::node::types::Error;
use meridian::node::{control, http, log};
use serde_json::{json, Value};

wit_bindgen::generate!({ world: "node", path: "../../wit" });

struct Testing;

impl Guest for Testing {
    fn run(input: String) -> Result<String, Failure> {
        let input: Value = serde_json::from_str(&input).expect("the host sends JSON");
        let output = match input["do"].as_str().unwrap_or("echo") {
            "echo" => input,
            "panic" => panic!("on purpose"),
            "loop" => loop {
                std::hint::black_box(0);
            },
            "allocate" => {
                let mut blocks = Vec::new();
                loop {
                    blocks.push(std::hint::black_box(vec![1u8; 1 << 20]));
                }
            }
            "fail" => {
                return Err(Failure::Error(Error {
                    name: "Card.Declined".into(),
                    cause: "no funds".into(),
                }))
            }
            "log" => {
                for line in 0..input["lines"].as_u64().unwrap_or(1) {
                    log::write(log::Level::Info, &format!("line {line}"));
                }
                Value::Null
            }
            "until-cancelled" => {
                while !control::cancelled() {}
                return Err(Failure::Cancelled);
            }
            "key" => json!(control::idempotency_key()),
            "not-json" => return Ok("{".into()),
            "http" => call(&input),
            "socket" => match std::net::TcpStream::connect(input["to"].as_str().unwrap_or("")) {
                Ok(_) => json!("connected"),
                Err(e) => json!({ "error": e.to_string() }),
            },
            "environment" => json!({
                "variables": std::env::vars().count(),
                "files": std::fs::read_dir("/").map_or(0, |entries| entries.count()),
            }),
            other => panic!("unknown behavior {other}"),
        };
        Ok(output.to_string())
    }
}

fn call(input: &Value) -> Value {
    let connection = http::connection();
    let credential = connection.as_ref().filter(|_| input["anonymous"] != true);
    let response = http::send(&http::Request {
        method: input["method"].as_str().unwrap_or("GET").into(),
        url: input["url"].as_str().unwrap_or_default().into(),
        headers: vec![],
        body: input["body"].as_str().map(|body| body.as_bytes().to_vec()),
        credential,
    });
    match response {
        Ok(response) => json!({
            "status": response.status,
            "body": String::from_utf8_lossy(&response.body),
        }),
        Err(http::Error::Refused(reason)) => json!({ "refused": reason }),
        Err(http::Error::Transport(reason)) => json!({ "transport": reason }),
        Err(http::Error::TooLarge) => json!("too large"),
    }
}

export!(Testing);
