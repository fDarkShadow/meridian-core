// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! Runs nodes as WebAssembly components inside the worker process (`spec/03-node-protocol.md`).

mod capability;
mod host;
mod interrupt;
mod runtime;

pub use capability::{Capabilities, Capability};
pub use host::{Host, HttpError, HttpRequest, HttpResponse, LogLevel};
pub use interrupt::{Interrupt, Interrupter, Stop};
pub use runtime::{Ended, Invocation, Limits, Module, Runtime, RuntimeError};
