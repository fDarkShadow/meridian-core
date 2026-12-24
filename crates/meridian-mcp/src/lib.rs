// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! Lets an AI agent use Meridian over the Model Context Protocol. This server is a client of the
//! control API like any other (`MCP-001`): it holds the token of the caller for the time of a
//! request, and nothing else that would let it act (`MCP-009`).

mod api;
mod confirm;
mod protocol;
mod server;
mod tools;

pub use server::{router, Config};
