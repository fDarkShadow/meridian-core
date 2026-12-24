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
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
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

impl From<serde_json::Error> for EngineError {
    fn from(e: serde_json::Error) -> Self {
        Self::Corrupt(format!("invalid JSON at line {}, column {}", e.line(), e.column()))
    }
}
