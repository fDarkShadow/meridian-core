// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use futures::future::BoxFuture;
use wasmtime::component::{Resource, ResourceTable};
use wasmtime::ResourceLimiter;
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

use crate::interrupt::{Interrupt, Stop};

pub(crate) mod bindings {
    wasmtime::component::bindgen!({
        world: "node",
        path: "../../wit",
        imports: { default: async | trappable },
        exports: { default: async },
        with: { "meridian:node/http.credential": super::Credential },
    });
}

use bindings::meridian::node::{control, http, log, types};

/// `PROTO-010`: all that a node gets of a credential.
pub struct Credential;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

/// `PROTO-003`: a call that a node describes and that the host makes, or refuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// The node asks for the credential of its state.
    pub with_credential: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HttpError {
    Refused(String),
    Transport(String),
    TooLarge,
}

/// What the host does for one invocation. It is dropped, with everything it holds open, before
/// the outcome is returned (`PROTO-008`).
pub trait Host: Send + 'static {
    fn log(&mut self, level: LogLevel, message: String);

    /// Whether the state names a connection.
    fn has_credential(&self) -> bool {
        false
    }

    fn send(&mut self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, HttpError>>;
}

pub(crate) struct State {
    pub host: Box<dyn Host>,
    pub interrupt: Interrupt,
    pub idempotency_key: String,
    pub memory_bytes: usize,
    pub out_of_memory: bool,
    pub log_lines_left: u32,
    pub log_line_bytes: usize,
    pub wasi: WasiCtx,
    pub table: ResourceTable,
}

impl ResourceLimiter for State {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.memory_bytes {
            self.out_of_memory = true;
            wasmtime::bail!("the node needs more memory than its limit");
        }
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(desired <= 100_000)
    }
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView { ctx: &mut self.wasi, table: &mut self.table }
    }
}

impl types::Host for State {}

impl log::Host for State {
    async fn write(&mut self, level: log::Level, mut message: String) -> wasmtime::Result<()> {
        if self.log_lines_left == 0 {
            return Ok(());
        }
        self.log_lines_left -= 1;
        let end = message.floor_char_boundary(self.log_line_bytes);
        message.truncate(end);
        let level = match level {
            log::Level::Debug => LogLevel::Debug,
            log::Level::Info => LogLevel::Info,
            log::Level::Warn => LogLevel::Warn,
            log::Level::Error => LogLevel::Error,
        };
        self.host.log(level, message);
        Ok(())
    }
}

impl control::Host for State {
    async fn cancelled(&mut self) -> wasmtime::Result<bool> {
        Ok(self.interrupt.get() != Stop::No)
    }

    async fn idempotency_key(&mut self) -> wasmtime::Result<String> {
        Ok(self.idempotency_key.clone())
    }
}

impl http::HostCredential for State {
    async fn drop(&mut self, credential: Resource<Credential>) -> wasmtime::Result<()> {
        self.table.delete(credential)?;
        Ok(())
    }
}

impl http::Host for State {
    async fn connection(&mut self) -> wasmtime::Result<Option<Resource<Credential>>> {
        Ok(match self.host.has_credential() {
            true => Some(self.table.push(Credential)?),
            false => None,
        })
    }

    async fn send(
        &mut self,
        request: http::Request,
    ) -> wasmtime::Result<Result<http::Response, http::Error>> {
        let with_credential = match &request.credential {
            Some(credential) => {
                self.table.get(credential)?;
                true
            }
            None => false,
        };
        let request = HttpRequest {
            method: request.method,
            url: request.url,
            headers: request.headers,
            body: request.body,
            with_credential,
        };
        Ok(match self.host.send(request).await {
            Ok(HttpResponse { status, headers, body }) => {
                Ok(http::Response { status, headers, body })
            }
            Err(HttpError::Refused(reason)) => Err(http::Error::Refused(reason)),
            Err(HttpError::Transport(reason)) => Err(http::Error::Transport(reason)),
            Err(HttpError::TooLarge) => Err(http::Error::TooLarge),
        })
    }
}
