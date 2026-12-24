// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! Tenant secrets (`spec/04-secrets-security.md`). The engine and the database only ever see
//! references and ciphertext.

mod connection;
mod crypto;
mod keyring;
mod provider;
mod scan;

pub use connection::{Auth, Connection, Connections, EgressScope, NewConnection};
pub use crypto::generate_key;
pub use keyring::Keyring;
pub use provider::{PostgresSecrets, SecretProvider, SecretRef, WrappedKey};
pub use scan::{contains_secret, mask_secrets};

use meridian_engine::EngineError;
use thiserror::Error;

pub type Result<T, E = SecretError> = std::result::Result<T, E>;

#[derive(Debug, Error)]
pub enum SecretError {
    #[error("{0} not found")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
    /// Wrong key, or altered data. The two cannot be told apart.
    #[error("the secret cannot be decrypted")]
    Decrypt,
    #[error(transparent)]
    Engine(#[from] EngineError),
}

impl From<sqlx::Error> for SecretError {
    fn from(e: sqlx::Error) -> Self {
        Self::Engine(e.into())
    }
}
