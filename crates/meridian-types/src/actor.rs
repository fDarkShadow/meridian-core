// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::fmt;

/// `DAT-008`: who performed an audited action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Actor {
    User(String),
    /// `MCP-008`: an agent always acts on behalf of a user.
    Agent {
        agent: String,
        user: String,
    },
    System(&'static str),
    TtlExceeded,
}

impl fmt::Display for Actor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `@` separates the two identities, so it cannot appear inside one of them.
        let clean = |id: &str| id.replace('@', "%40");
        match self {
            Self::User(user) => write!(f, "user:{}", clean(user)),
            Self::Agent { agent, user } => {
                write!(f, "agent:{}@user:{}", clean(agent), clean(user))
            }
            Self::System(component) => write!(f, "system:{component}"),
            Self::TtlExceeded => f.write_str("ttl_exceeded"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_identity_cannot_forge_another() {
        let user = Actor::User("x@user:admin".into());
        assert_eq!(user.to_string(), "user:x%40user:admin");
        let agent = Actor::Agent { agent: "claude".into(), user: "flo@example.com".into() };
        assert_eq!(agent.to_string(), "agent:claude@user:flo%40example.com");
    }
}
