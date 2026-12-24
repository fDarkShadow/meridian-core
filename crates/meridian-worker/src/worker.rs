// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use meridian_bus::{Bus, Delivery};
use meridian_egress::Egress;
use meridian_engine::{
    Assignment, Claim, Dispatch, Engine, EngineError, Failure, Heartbeat, Outcome, Recorded,
    Result, StopMode,
};
use meridian_ir::ERROR_TASK_FAILED;
use meridian_runtime::{Ended, Invocation, Limits, Runtime};
use meridian_secrets::{contains_secret, mask_secrets};
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

use crate::host::NodeHost;
use crate::modules::Modules;
use crate::running::{Registration, Running};

const RETRY_DELIVERY: Duration = Duration::from_secs(5);
const RECORD_ATTEMPTS: u32 = 5;

#[derive(Clone, Debug)]
pub struct WorkerConfig {
    /// Written on the lease. It is unique for each process, also after a restart.
    pub id: String,
    pub concurrency: usize,
    /// Ceiling of the memory that a manifest can ask for.
    pub max_memory_bytes: usize,
    /// How long the nodes that run can take to end when the worker stops.
    pub grace: Duration,
}

impl WorkerConfig {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            concurrency: 32,
            max_memory_bytes: 512 << 20,
            grace: Duration::from_secs(25),
        }
    }
}

#[derive(Clone)]
pub struct Worker(Arc<Inner>);

struct Inner {
    engine: Engine,
    bus: Bus,
    egress: Egress,
    runtime: Runtime,
    modules: Modules,
    running: Running,
    config: WorkerConfig,
}

enum Received {
    Handled,
    /// The tenant runs as many nodes as it may.
    Later,
}

impl Worker {
    pub fn new(
        engine: Engine,
        bus: Bus,
        egress: Egress,
        runtime: Runtime,
        config: WorkerConfig,
    ) -> Self {
        let modules = Modules::new(engine.clone(), runtime.clone());
        let running = Running::default();
        Self(Arc::new(Inner { engine, bus, egress, runtime, modules, running, config }))
    }

    /// Takes work until `stop` is true, then lets the running nodes end. What does not end in
    /// time is reclaimed after its lease.
    pub async fn run(&self, mut stop: watch::Receiver<bool>) -> meridian_bus::Result<()> {
        let inner = &self.0;
        let ack_wait = inner.engine.lease();
        let mut dispatches = inner.bus.dispatches(ack_wait, inner.config.concurrency).await?;
        let mut cancellations = inner.bus.cancellations().await?;
        let slots = Arc::new(Semaphore::new(inner.config.concurrency));
        let mut tasks = JoinSet::new();
        info!(worker = inner.config.id, "the worker takes work");
        while !*stop.borrow() {
            tokio::select! {
                _ = stop.changed() => {}
                Some(signal) = cancellations.next() => inner.running.stop(&signal),
                Some(ended) = tasks.join_next() => {
                    if ended.is_err() {
                        warn!("a run panicked; its lease will expire");
                    }
                }
                // The slot comes first: a message is taken when it can start at once.
                Ok((slot, delivery)) = async {
                    let slot = Arc::clone(&slots).acquire_owned().await;
                    let delivery = dispatches.next().await;
                    slot.map(|slot| (slot, delivery))
                } => match delivery {
                    Some(Ok(delivery)) => {
                        let inner = Arc::clone(inner);
                        tasks.spawn(async move {
                            inner.handle(&delivery).await;
                            drop(slot);
                        });
                    }
                    Some(Err(e)) => {
                        warn!(error = %e, "could not receive a dispatch");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    None => break,
                },
            }
        }
        drop(dispatches);
        let drain = async {
            loop {
                tokio::select! {
                    ended = tasks.join_next() => if ended.is_none() { break },
                    Some(signal) = cancellations.next() => inner.running.stop(&signal),
                }
            }
        };
        if tokio::time::timeout(inner.config.grace, drain).await.is_err() {
            warn!(worker = inner.config.id, "some nodes did not end in time");
        }
        Ok(())
    }
}

impl Inner {
    /// `LIFE-001`: the message is acknowledged once its effect is in Postgres.
    async fn handle(&self, delivery: &Delivery<Dispatch>) {
        let acknowledged = match self.process(delivery).await {
            Ok(Received::Handled) => delivery.ack().await,
            Ok(Received::Later) => delivery.retry(RETRY_DELIVERY).await,
            Err(e) => {
                warn!(run = %delivery.item.key, error = %e, "the run could not be processed");
                delivery.retry(RETRY_DELIVERY).await
            }
        };
        if let Err(e) = acknowledged {
            // The message comes back and the reception guard discards it.
            debug!(error = %e, "could not acknowledge");
        }
    }

    async fn process(&self, delivery: &Delivery<Dispatch>) -> Result<Received> {
        let assignment = match self.engine.claim(&delivery.item, &self.config.id).await? {
            Claim::Run(assignment) => *assignment,
            Claim::Discard(reason) => {
                debug!(run = %delivery.item.key, reason, "discarded");
                return Ok(Received::Handled);
            }
            Claim::Later => return Ok(Received::Later),
        };
        let (registration, interrupt) = self.running.register(&assignment);
        let outcome = tokio::select! {
            outcome = self.execute(&assignment, interrupt) => outcome,
            never = self.keep_lease(delivery, &assignment, &registration) => match never {},
        };
        self.record(&assignment, outcome).await?;
        Ok(Received::Handled)
    }

    /// Returns only when the outcome is known and every resource of the node is closed.
    async fn execute(
        &self,
        assignment: &Assignment,
        interrupt: meridian_runtime::Interrupt,
    ) -> Outcome {
        let failure = |cause: String| Outcome::Failure(Failure::new(ERROR_TASK_FAILED, cause));
        let loaded = match self.modules.get(assignment.tenant_id, &assignment.resource).await {
            Ok(loaded) => loaded,
            Err(EngineError::Invalid(cause) | EngineError::NotFound(cause)) => {
                return failure(cause)
            }
            Err(e) => {
                warn!(run = %assignment.key, error = %e, "the node could not be loaded");
                return failure("the node could not be loaded".into());
            }
        };
        let mut limits = Limits { timeout: assignment.timeout, ..Limits::default() };
        if let Some(memory) = loaded.manifest.limits.memory_mib {
            limits.memory_bytes = memory << 20;
        }
        limits.memory_bytes = limits.memory_bytes.min(self.config.max_memory_bytes);
        let invocation = Invocation {
            input: &assignment.input,
            limits: &limits,
            idempotency_key: assignment.idempotency_key.clone(),
            interrupt,
        };
        let host = Box::new(NodeHost::new(assignment, &self.egress));
        match self.runtime.run(&loaded.module, invocation, host).await {
            Ended::Success(output) => match loaded.output.validate(&output) {
                Ok(()) => {
                    // `SEC-012`: the data of the workflow is not altered, but someone has to know.
                    if contains_secret(&output.to_string()) {
                        warn!(run = %assignment.key, "the output looks like it holds a secret");
                    }
                    Outcome::Success(output)
                }
                Err(e) => failure(format!("output: {e}")),
            },
            Ended::Failure { error, cause } => {
                Outcome::Failure(Failure::new(mask_secrets(&error), mask_secrets(&cause)))
            }
            Ended::Cancelled => Outcome::Cancelled,
            Ended::Interrupted => Outcome::Interrupted,
        }
    }

    /// `LIFE-006`: extends the lease and the message while the node runs.
    async fn keep_lease(
        &self,
        delivery: &Delivery<Dispatch>,
        assignment: &Assignment,
        registration: &Registration,
    ) -> std::convert::Infallible {
        loop {
            tokio::time::sleep(assignment.lease / 3).await;
            let beat =
                self.engine.heartbeat(assignment.tenant_id, &assignment.key, &self.config.id);
            match beat.await {
                Ok(Heartbeat::Held) => {}
                Ok(Heartbeat::Cancelled) => registration.stop(StopMode::Cooperative),
                Ok(Heartbeat::Lost) => registration.stop(StopMode::Hard),
                Err(e) => warn!(run = %assignment.key, error = %e, "the heartbeat failed"),
            }
            if let Err(e) = delivery.progress().await {
                debug!(error = %e, "could not extend the message");
            }
        }
    }

    async fn record(&self, assignment: &Assignment, outcome: Outcome) -> Result<()> {
        let mut attempt = 1;
        loop {
            let recorded = self
                .engine
                .complete(assignment.tenant_id, &assignment.key, &self.config.id, outcome.clone())
                .await;
            match recorded {
                Ok(Recorded::Yes) => return Ok(()),
                Ok(Recorded::Stale) => {
                    debug!(run = %assignment.key, "the outcome came too late");
                    return Ok(());
                }
                Err(e) if attempt == RECORD_ATTEMPTS => return Err(e),
                Err(e) => {
                    warn!(run = %assignment.key, error = %e, "the outcome is not recorded yet");
                    tokio::time::sleep(Duration::from_millis(200 << attempt)).await;
                    attempt += 1;
                }
            }
        }
    }
}
