// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! Who calls, and what they may do. Tokens come from any OpenID Connect provider; past this
//! crate, the core knows internal permissions only (`MCP-010`).

mod authenticator;
mod keys;
mod permission;
mod roles;

pub use authenticator::{AuthConfig, AuthError, Authenticator, IssuerConfig, Principal};
pub use permission::{Permission, Permissions};
pub use roles::Roles;
