// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

// Key handling is one of the places allowed to unwrap (`SEC-007`).
#![allow(clippy::disallowed_methods)]

use chacha20poly1305::aead::{Aead, Generate, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use meridian_types::Secret;

use crate::{Result, SecretError};

const NONCE_BYTES: usize = 24;

pub fn generate_key() -> Secret<Vec<u8>> {
    Secret::new(Key::generate().to_vec())
}

fn cipher(key: &Secret<Vec<u8>>) -> Result<XChaCha20Poly1305> {
    XChaCha20Poly1305::new_from_slice(key.expose_secret()).map_err(|_| SecretError::Decrypt)
}

/// The nonce, then the ciphertext and its tag. `context` is authenticated, not stored.
pub fn seal(key: &Secret<Vec<u8>>, context: &str, clear: &Secret<Vec<u8>>) -> Result<Vec<u8>> {
    let nonce = XNonce::generate();
    let payload = Payload { msg: clear.expose_secret(), aad: context.as_bytes() };
    let sealed = cipher(key)?.encrypt(&nonce, payload).map_err(|_| SecretError::Decrypt)?;
    Ok([nonce.as_slice(), &sealed].concat())
}

pub fn open(key: &Secret<Vec<u8>>, context: &str, sealed: &[u8]) -> Result<Secret<Vec<u8>>> {
    let (nonce, sealed) = sealed.split_at_checked(NONCE_BYTES).ok_or(SecretError::Decrypt)?;
    let nonce = XNonce::try_from(nonce).map_err(|_| SecretError::Decrypt)?;
    let payload = Payload { msg: sealed, aad: context.as_bytes() };
    let clear = cipher(key)?.decrypt(&nonce, payload).map_err(|_| SecretError::Decrypt)?;
    Ok(Secret::new(clear))
}
