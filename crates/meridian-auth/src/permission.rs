// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

macro_rules! permissions {
    ($($(#[$meta:meta])* $variant:ident = $text:literal),+ $(,)?) => {
        /// `MCP-010`: the only vocabulary of the authorization decisions.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum Permission { $($(#[$meta])* #[serde(rename = $text)] $variant),+ }

        impl Permission {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
        }

        impl FromStr for Permission {
            type Err = String;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($text => Ok(Self::$variant),)+
                    _ => Err(format!("unknown permission `{s}`")),
                }
            }
        }
    };
}

permissions! {
    WorkflowRead = "workflow:read",
    WorkflowWrite = "workflow:write",
    ExecutionRead = "execution:read",
    /// The inputs and outputs, which can hold personal data.
    PayloadRead = "payload:read",
    PayloadErase = "payload:erase",
    ExecutionStart = "execution:start",
    ExecutionCancel = "execution:cancel",
    ExecutionKill = "execution:kill",
    ExecutionReplay = "execution:replay",
    SignalSend = "signal:send",
    ConnectionRead = "connection:read",
    ConnectionWrite = "connection:write",
    ModuleRead = "module:read",
    ModuleWrite = "module:write",
    TriggerRead = "trigger:read",
    TriggerWrite = "trigger:write",
    AuditRead = "audit:read",
    TenantRead = "tenant:read",
    TenantWrite = "tenant:write",
}

pub type Permissions = BTreeSet<Permission>;

impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `MCP-007`: the most that a scope lets an agent use of what its user may do. Credentials,
/// node types and access rights are out of reach whatever the scope.
pub(crate) fn delegated_by(scope: &str) -> &'static [Permission] {
    use Permission as P;
    match scope {
        "mcp:read" => &[
            P::WorkflowRead,
            P::ExecutionRead,
            P::PayloadRead,
            P::ConnectionRead,
            P::ModuleRead,
            P::TriggerRead,
            P::AuditRead,
        ],
        "mcp:execute" => &[
            P::WorkflowWrite,
            P::ExecutionStart,
            P::ExecutionCancel,
            P::ExecutionReplay,
            P::SignalSend,
        ],
        "mcp:kill" => &[P::ExecutionKill],
        _ => &[],
    }
}
