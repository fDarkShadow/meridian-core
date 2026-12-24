// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use meridian_ir::NodePath;
use thiserror::Error;

pub type Result<T, E = EngineError> = std::result::Result<T, E>;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("{0} not found")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Invalid(String),
    /// `DET-008`
    #[error("limit reached: {0}")]
    LimitReached(String),
    /// `INFRA-014`: the platform moves this tenant.
    #[error("the tenant is frozen: try again later")]
    Frozen,
    #[error("database error: {0}")]
    Database(#[source] sqlx::Error),
    #[error("object store error: {0}")]
    ObjectStore(#[from] object_store::Error),
    /// The stored state contradicts itself. Never expected.
    #[error("corrupt state: {0}")]
    Corrupt(String),
}

impl EngineError {
    pub(crate) fn unknown_node(node: &NodePath) -> Self {
        Self::Corrupt(format!("node `{node}` is not in the pinned IR"))
    }
}

impl From<sqlx::Error> for EngineError {
    fn from(e: sqlx::Error) -> Self {
        match e.as_database_error().and_then(|e| e.code()).as_deref() {
            // Raised by the function refuse_when_frozen().
            Some("MF001") => Self::Frozen,
            _ => Self::Database(e),
        }
    }
}

impl From<serde_json::Error> for EngineError {
    fn from(e: serde_json::Error) -> Self {
        Self::Corrupt(format!("invalid JSON at line {}, column {}", e.line(), e.column()))
    }
}
