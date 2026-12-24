// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! What starts executions without a person: webhooks and schedules. An event is stored first and
//! starts its execution afterwards, once (`LIFE-026`, `LIFE-027`, `LIFE-029`).

mod cron;
mod definitions;
mod events;
mod scheduler;
mod webhook;

use meridian_bus::BusError;
use meridian_engine::EngineError;
use meridian_secrets::SecretError;
use thiserror::Error;

pub use definitions::{Config, NewTrigger, Schedule, Trigger, Triggers};
pub use events::EventRow;
pub use scheduler::Scheduler;
pub use webhook::{Received, Signature, Webhook};

pub type Result<T, E = TriggerError> = std::result::Result<T, E>;

#[derive(Debug, Error)]
pub enum TriggerError {
    #[error("{0}")]
    Invalid(String),
    /// Unknown, disabled or wrongly signed: the caller is not told which.
    #[error("the webhook is refused")]
    Refused,
    #[error(transparent)]
    Engine(#[from] EngineError),
    #[error(transparent)]
    Secret(#[from] SecretError),
    #[error(transparent)]
    Bus(#[from] BusError),
}

impl From<sqlx::Error> for TriggerError {
    fn from(e: sqlx::Error) -> Self {
        Self::Engine(e.into())
    }
}
