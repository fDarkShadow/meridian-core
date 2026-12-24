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
mod integrity;
mod limits;
mod outbox;
mod payload;
mod query;
mod reconciler;
mod replay;
mod retention;
mod settings;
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
pub use limits::Limits;
pub use outbox::{CancelSignal, Dispatch, Event, Message, ScheduleWindow, StopMode};
pub use payload::{PayloadRef, PayloadStore};
pub use query::{
    AuditRow, ExecutionFilter, ExecutionRow, NodeRunRow, NodeTypeRow, Payload, SignalRow,
    VersionRow, WorkflowRow,
};
pub use reconciler::{Reconciler, SweepReport};
pub use replay::ReplayScope;
pub use settings::TenantSettings;
pub use signal::{Question, SignalKeys, Signaled};
