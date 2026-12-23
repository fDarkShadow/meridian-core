// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use meridian_engine::{Assignment, CancelSignal, StopMode};
use meridian_runtime::{Interrupt, Interrupter, Stop};
use meridian_types::{NodeRunKey, TenantId, WorkflowId};

/// The nodes that run in this process.
#[derive(Clone, Default)]
pub(crate) struct Running(Arc<Mutex<HashMap<NodeRunKey, Entry>>>);

struct Entry {
    tenant: TenantId,
    workflow: WorkflowId,
    non_interruptible: bool,
    interrupter: Interrupter,
}

/// Removes the entry when the run ends, however it ends.
pub(crate) struct Registration {
    running: Running,
    key: NodeRunKey,
    interrupter: Interrupter,
    non_interruptible: bool,
}

impl Running {
    fn entries(&self) -> MutexGuard<'_, HashMap<NodeRunKey, Entry>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn register(&self, assignment: &Assignment) -> (Registration, Interrupt) {
        let (interrupter, interrupt) = Interrupter::new();
        let entry = Entry {
            tenant: assignment.tenant_id,
            workflow: assignment.workflow_id,
            non_interruptible: assignment.non_interruptible,
            interrupter: interrupter.clone(),
        };
        self.entries().insert(assignment.key.clone(), entry);
        let registration = Registration {
            running: self.clone(),
            key: assignment.key.clone(),
            interrupter,
            non_interruptible: assignment.non_interruptible,
        };
        (registration, interrupt)
    }

    /// `LIFE-017`: stops everything that the signal covers.
    pub fn stop(&self, signal: &CancelSignal) {
        for (key, entry) in self.entries().iter() {
            if signal.covers(entry.tenant, entry.workflow, key.execution_id) {
                stop(&entry.interrupter, signal.mode, entry.non_interruptible);
            }
        }
    }
}

impl Registration {
    pub fn stop(&self, mode: StopMode) {
        stop(&self.interrupter, mode, self.non_interruptible);
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.running.entries().remove(&self.key);
    }
}

/// `LIFE-014`: a non-interruptible node ignores a cancellation, never a kill.
fn stop(interrupter: &Interrupter, mode: StopMode, non_interruptible: bool) {
    match mode {
        StopMode::Hard => interrupter.stop(Stop::Hard),
        StopMode::Cooperative if non_interruptible => {}
        StopMode::Cooperative => interrupter.stop(Stop::Cooperative),
    }
}
