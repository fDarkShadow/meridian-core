// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! Durable execution of compiled workflows on Postgres (`spec/06-durability-lifecycle.md`).

mod audit;
mod control;
mod db;
mod definitions;
mod engine;
mod error;
mod fan_out;
mod outbox;
mod payload;
mod reconciler;
mod signal;
mod transition;

pub use audit::{record as record_audit, AuditEntry, AuditResult};
pub use control::StopScope;
pub use db::Db;
pub use definitions::{Deployed, ModuleRecord, NewModule};
pub use engine::{
    Assignment, Claim, Engine, EngineConfig, Failure, Heartbeat, Outcome, Recorded, StartRequest,
};
pub use error::{EngineError, Result};
pub use outbox::{CancelSignal, Dispatch, Event, Message, StopMode};
pub use payload::{PayloadRef, PayloadStore};
pub use reconciler::{Reconciler, SweepReport};
pub use signal::{SignalKeys, Signaled};
