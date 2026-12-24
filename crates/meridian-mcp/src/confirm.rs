// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use aws_lc_rs::rand;
use base64::prelude::{Engine as _, BASE64_URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use time::OffsetDateTime;
use uuid::Uuid;

const VALID_SECONDS: i64 = 300;

/// `MCP-003`: proves that a confirmation answers a question that this process asked, to this
/// caller, about this very action. It is good for one use. The key and the uses live in memory:
/// after a restart, or on another replica, the question is asked again.
pub(crate) struct Confirmations {
    key: [u8; 32],
    used: Mutex<HashMap<Uuid, i64>>,
}

#[derive(Serialize, Deserialize)]
struct State {
    id: Uuid,
    expires: i64,
}

impl Confirmations {
    pub fn new() -> Result<Self, &'static str> {
        let mut key = [0; 32];
        rand::fill(&mut key).map_err(|_| "no randomness")?;
        Ok(Self { key, used: Mutex::default() })
    }

    fn mac(
        &self,
        state: &str,
        caller: &str,
        tool: &str,
        arguments: &Value,
    ) -> Option<Hmac<Sha256>> {
        let mac = Hmac::<Sha256>::new_from_slice(&self.key).ok()?;
        let action = serde_json::to_vec(&(state, caller, tool, arguments)).ok()?;
        Some(mac.chain_update(action))
    }

    pub fn ask(&self, caller: &str, tool: &str, arguments: &Value) -> Option<String> {
        let expires = OffsetDateTime::now_utc().unix_timestamp() + VALID_SECONDS;
        let state = serde_json::to_vec(&State { id: Uuid::new_v4(), expires }).ok()?;
        let state = BASE64_URL_SAFE_NO_PAD.encode(state);
        let mac = self.mac(&state, caller, tool, arguments)?.finalize().into_bytes();
        Some(format!("{state}.{}", BASE64_URL_SAFE_NO_PAD.encode(mac)))
    }

    pub fn accept(&self, given: &str, caller: &str, tool: &str, arguments: &Value) -> bool {
        self.verify(given, caller, tool, arguments).is_some()
    }

    fn verify(&self, given: &str, caller: &str, tool: &str, arguments: &Value) -> Option<()> {
        let (state, mac) = given.split_once('.')?;
        let mac = BASE64_URL_SAFE_NO_PAD.decode(mac).ok()?;
        self.mac(state, caller, tool, arguments)?.verify_slice(&mac).ok()?;
        let state: State =
            serde_json::from_slice(&BASE64_URL_SAFE_NO_PAD.decode(state).ok()?).ok()?;
        let now = OffsetDateTime::now_utc().unix_timestamp();
        if state.expires < now {
            return None;
        }
        let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        used.retain(|_, expires| *expires >= now);
        used.insert(state.id, state.expires).is_none().then_some(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_confirmation_is_for_one_action_of_one_caller_once() {
        let confirmations = Confirmations::new().unwrap();
        let arguments = json!({"execution_id": "a"});
        let state = confirmations.ask("agent:x@user:flo", "kill", &arguments).unwrap();
        let accept =
            |caller, tool, arguments: &Value| confirmations.accept(&state, caller, tool, arguments);
        assert!(!accept("agent:x@user:eve", "kill", &arguments));
        assert!(!accept("agent:x@user:flo", "cancel", &arguments));
        assert!(!accept("agent:x@user:flo", "kill", &json!({"execution_id": "b"})));
        assert!(!confirmations.accept("x.y", "agent:x@user:flo", "kill", &arguments));
        assert!(accept("agent:x@user:flo", "kill", &arguments));
        assert!(!accept("agent:x@user:flo", "kill", &arguments), "a second use");
        let other = Confirmations::new().unwrap();
        assert!(!other.accept(&state, "agent:x@user:flo", "kill", &arguments));
    }
}
