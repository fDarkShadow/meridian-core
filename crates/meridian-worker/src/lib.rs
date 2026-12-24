// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! The host process that runs nodes: it takes a dispatch, claims it, runs the node and records
//! the outcome. Postgres decides at every step, so a worker can die at any moment.

mod host;
mod modules;
mod running;
mod worker;

pub use modules::{Manifest, NodeLimits};
pub use worker::{Worker, WorkerConfig};
