// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::path::Path;

use base64::prelude::{Engine as _, BASE64_STANDARD};
use meridian_types::Secret;
use serde::Deserialize;

use crate::{Result, SecretError};

pub const KEY_BYTES: usize = 32;

/// Platform keys that rotate, newest first: `{"keys": [{"id": "2026-12", "key": "<base64>"}]}`.
/// The file is mounted by the platform, which decrypts it with SOPS and age (ADR 0006).
#[derive(Debug)]
pub struct Keyring(Vec<(String, Secret<Vec<u8>>)>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    keys: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    key: String,
}

impl Keyring {
    pub fn read(path: &Path) -> Result<Self> {
        let source = std::fs::read_to_string(path)
            .map_err(|e| SecretError::Invalid(format!("{}: {e}", path.display())))?;
        Self::parse(&source).map_err(|e| SecretError::Invalid(format!("{}: {e}", path.display())))
    }

    pub fn parse(source: &str) -> Result<Self> {
        // The parser's own message could quote a key.
        let file: File = serde_json::from_str(source)
            .map_err(|e| SecretError::Invalid(format!("not a keyring, at line {}", e.line())))?;
        let mut keys: Vec<(String, Secret<Vec<u8>>)> = Vec::with_capacity(file.keys.len());
        for Entry { id, key } in file.keys {
            let key = BASE64_STANDARD.decode(key).ok().filter(|key| key.len() == KEY_BYTES);
            let key = key.ok_or_else(|| {
                SecretError::Invalid(format!("key `{id}` is not {KEY_BYTES} bytes in base64"))
            })?;
            if keys.iter().any(|(other, _)| *other == id) {
                return Err(SecretError::Invalid(format!("key `{id}` is defined twice")));
            }
            keys.push((id, Secret::new(key)));
        }
        if keys.is_empty() {
            return Err(SecretError::Invalid("the keyring is empty".into()));
        }
        Ok(Self(keys))
    }

    pub fn newest(&self) -> (&str, &Secret<Vec<u8>>) {
        let (id, key) = &self.0[0];
        (id, key)
    }

    pub fn get(&self, id: &str) -> Option<&Secret<Vec<u8>>> {
        self.0.iter().find(|(other, _)| other == id).map(|(_, key)| key)
    }

    pub fn into_keys(self) -> Vec<(String, Secret<Vec<u8>>)> {
        self.0
    }
}
