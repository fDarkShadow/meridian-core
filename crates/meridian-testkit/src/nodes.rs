// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::path::PathBuf;
use std::process::Command;

use wit_component::ComponentEncoder;

/// Builds a node of `nodes/` that uses nothing but the interfaces of `wit/node.wit`.
pub fn node(name: &str) -> Vec<u8> {
    let module = build(name, "wasm32-unknown-unknown");
    ComponentEncoder::default()
        .module(&module)
        .and_then(|encoder| encoder.validate(true).encode())
        .expect("make a component")
}

/// The same with the WASI imports of the Rust standard library.
pub fn wasi_node(name: &str) -> Vec<u8> {
    build(name, "wasm32-wasip2")
}

fn build(name: &str, target: &str) -> Vec<u8> {
    let nodes = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../nodes");
    let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args(["build", "--quiet", "--release", "--locked", "--target", target, "-p", name])
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("RUSTFLAGS")
        .current_dir(&nodes)
        .status()
        .expect("run cargo");
    assert!(status.success(), "could not build the node `{name}`");
    let file = format!("target/{target}/release/{}.wasm", name.replace('-', "_"));
    std::fs::read(nodes.join(file)).expect("read the module")
}
