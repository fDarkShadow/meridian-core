// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! The control API (`INV-009`): the one way in for the GUI, the CLI, MCP and everything else.
//! Each route states the permission it needs; the tenant comes from the token, never from the
//! request.

mod access;
mod error;
mod routes;
mod state;

pub use error::ApiError;
pub use routes::router;
pub use state::Api;
