// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::time::Duration;

use meridian_ir::{ERROR_TASK_FAILED, ERROR_TIMEOUT};
use serde_json::Value;
use thiserror::Error;
use tokio::time::Instant;
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, Trap, UpdateDeadline};
use wasmtime_wasi::WasiCtxBuilder;

use crate::host::bindings::meridian::node::{control, http, log, types};
use crate::host::bindings::NodePre;
use crate::host::State;
use crate::interrupt::Stop;
use crate::{Capabilities, Capability, Host, Interrupt};

/// How often a running node gives its thread back and checks whether it must stop.
const TICK: Duration = Duration::from_millis(10);

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("the WebAssembly runtime cannot start: {0}")]
    Setup(String),
    /// Not a component, or it imports something its manifest does not declare.
    #[error("the node cannot load: {0}")]
    Load(String),
}

#[derive(Clone, Debug)]
pub struct Limits {
    pub timeout: Duration,
    pub memory_bytes: usize,
    pub output_bytes: usize,
    pub log_lines: u32,
    pub log_line_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(60),
            memory_bytes: 128 << 20,
            output_bytes: 4 << 20,
            log_lines: 1000,
            log_line_bytes: 8 << 10,
        }
    }
}

/// A node compiled to machine code and linked to the capabilities of its manifest. Every
/// invocation gets a new instance (`PROTO-007`).
#[derive(Clone)]
pub struct Module(NodePre<State>);

pub struct Invocation<'a> {
    pub input: &'a Value,
    pub limits: &'a Limits,
    pub idempotency_key: String,
    pub interrupt: Interrupt,
}

#[derive(Debug, PartialEq)]
pub enum Ended {
    Success(Value),
    Failure {
        error: String,
        cause: String,
    },
    Cancelled,
    /// A hard stop. A call may have been in flight.
    Interrupted,
}

impl Ended {
    fn failure(error: &str, cause: impl Into<String>) -> Self {
        Self::Failure { error: error.into(), cause: cause.into() }
    }
}

/// One per worker process.
#[derive(Clone)]
pub struct Runtime(Engine);

impl Runtime {
    pub fn new() -> Result<Self, RuntimeError> {
        let mut config = Config::new();
        config.epoch_interruption(true).wasm_component_model(true);
        let engine = Engine::new(&config).map_err(|e| RuntimeError::Setup(e.to_string()))?;
        let weak = engine.weak();
        // A thread, not a task: it has to tick even when every task is busy in a node.
        std::thread::Builder::new()
            .name("wasm-epoch".into())
            .spawn(move || {
                while let Some(engine) = weak.upgrade() {
                    engine.increment_epoch();
                    drop(engine);
                    std::thread::sleep(TICK);
                }
            })
            .map_err(|e| RuntimeError::Setup(e.to_string()))?;
        Ok(Self(engine))
    }

    /// Slow: it compiles. Call it once for each content hash, outside of the async threads.
    pub fn load(&self, wasm: &[u8], granted: &Capabilities) -> Result<Module, RuntimeError> {
        let load = |e: wasmtime::Error| RuntimeError::Load(format!("{e:#}"));
        let component = Component::from_binary(&self.0, wasm).map_err(load)?;
        let linker = self.linker(granted).map_err(load)?;
        let instance = linker.instantiate_pre(&component).map_err(load)?;
        NodePre::new(instance).map(Module).map_err(load)
    }

    fn linker(&self, granted: &Capabilities) -> wasmtime::Result<Linker<State>> {
        let mut linker = Linker::new(&self.0);
        types::add_to_linker::<_, HasSelf<State>>(&mut linker, |state| state)?;
        log::add_to_linker::<_, HasSelf<State>>(&mut linker, |state| state)?;
        control::add_to_linker::<_, HasSelf<State>>(&mut linker, |state| state)?;
        for capability in granted {
            match capability {
                Capability::Http => {
                    http::add_to_linker::<_, HasSelf<State>>(&mut linker, |state| state)?;
                }
                Capability::Wasi => wasmtime_wasi::p2::add_to_linker_async(&mut linker)?,
            }
        }
        Ok(linker)
    }

    /// Runs a node until it returns, crashes, or has to stop. A crash is an outcome: it never
    /// reaches the worker.
    pub async fn run(
        &self,
        module: &Module,
        invocation: Invocation<'_>,
        host: Box<dyn Host>,
    ) -> Ended {
        let Invocation { input, limits, idempotency_key, interrupt } = invocation;
        let deadline = Instant::now() + limits.timeout;
        let state = State {
            host,
            interrupt: interrupt.clone(),
            idempotency_key,
            memory_bytes: limits.memory_bytes,
            out_of_memory: false,
            log_lines_left: limits.log_lines,
            log_line_bytes: limits.log_line_bytes,
            wasi: WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
        };
        let mut store = Store::new(&self.0, state);
        store.limiter(|state| state);
        store.set_epoch_deadline(1);
        // `PROTO-006`: one mechanism for the timeout and for the kill.
        let watched = interrupt.clone();
        store.epoch_deadline_callback(move |_| {
            Ok(match Instant::now() >= deadline || watched.get() == Stop::Hard {
                true => UpdateDeadline::Interrupt,
                false => UpdateDeadline::Yield(1),
            })
        });

        let mut stopped = interrupt.clone();
        let result = {
            let call = async {
                let node = module.0.instantiate_async(&mut store).await?;
                node.call_run(&mut store, &input.to_string()).await
            };
            // The epoch stops WebAssembly code; these stop a node that waits for the host.
            tokio::select! {
                result = call => Some(result),
                () = tokio::time::sleep_until(deadline) => None,
                () = stopped.hard() => None,
            }
        };
        let out_of_memory = store.data().out_of_memory;
        // `PROTO-008`: the outside world is closed before anyone records the outcome.
        drop(store);

        match result {
            Some(Ok(Ok(output))) => parse_output(&output, limits),
            Some(Ok(Err(types::Failure::Cancelled))) => Ended::Cancelled,
            Some(Ok(Err(types::Failure::Error(e)))) => Ended::failure(&e.name, e.cause),
            Some(Err(_)) if out_of_memory => {
                Ended::failure("Node.OutOfMemory", "the node used more memory than its limit")
            }
            _ if interrupt.get() == Stop::Hard => Ended::Interrupted,
            Some(Err(e)) if e.downcast_ref::<Trap>() != Some(&Trap::Interrupt) => {
                // The trap only: the message of a host error could quote data.
                let cause = e.downcast_ref::<Trap>().map_or_else(
                    || "the node broke the protocol".to_string(),
                    |trap| format!("the node crashed: {trap}"),
                );
                Ended::failure(ERROR_TASK_FAILED, cause)
            }
            _ => Ended::failure(ERROR_TIMEOUT, "the node took too long"),
        }
    }
}

fn parse_output(output: &str, limits: &Limits) -> Ended {
    if output.len() > limits.output_bytes {
        let cause = format!("the output is larger than {} bytes", limits.output_bytes);
        return Ended::failure(ERROR_TASK_FAILED, cause);
    }
    match serde_json::from_str(output) {
        Ok(value) => Ended::Success(value),
        Err(_) => Ended::failure(ERROR_TASK_FAILED, "the output is not JSON"),
    }
}
