// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::VecDeque;
use std::sync::Arc;

use meridian_ir::{
    apply_result, effective_input, error_matches, output, ExpressionError, Ir, Kind, Located,
    NodePath, Scope, State, Step as Enclosing, ERROR_NO_CHOICE,
};
use meridian_types::{
    Actor, ExecutionId, ExecutionStatus, NodeRunKey, NodeRunStatus, TenantId, WorkflowId,
};
use serde_json::{json, Value};
use sqlx::PgConnection;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::audit::{self, AuditEntry, AuditResult};
use crate::outbox::{enqueue, Dispatch, Event, Message};
use crate::payload::{PayloadRef, Payloads};
use crate::{Engine, EngineError, Failure, Result};

/// States without I/O run inside the transaction that reaches them. Past this many, the rest is
/// left to the reconciler so that no transaction grows without limit.
const MAX_INSTANT_STATES: u32 = 100;

pub(crate) struct Execution {
    pub tenant_id: TenantId,
    pub id: ExecutionId,
    pub workflow_id: WorkflowId,
    pub status: ExecutionStatus,
    pub cancel_requested: bool,
    pub started_at: OffsetDateTime,
}

/// A visit of a state. A fan-out has no row of its own in `node_runs`: `attempt` is then `None`.
#[derive(Clone, Debug)]
pub(crate) struct Run {
    pub node: NodePath,
    pub iteration: u32,
    pub attempt: Option<u32>,
    pub retry_count: u32,
    pub input_ref: PayloadRef,
}

#[derive(Debug)]
pub(crate) enum Step {
    Enter {
        node: NodePath,
        iteration: u32,
        input_ref: PayloadRef,
    },
    /// Runs a state without I/O whose row already exists.
    Resume {
        run: Run,
    },
    Completed {
        run: Run,
        result: Value,
    },
    Failed {
        run: Run,
        failure: Failure,
    },
    Stopped {
        run: Run,
        status: NodeRunStatus,
    },
    /// The innermost scope around `node` ended.
    ScopeEnded {
        node: NodePath,
        iteration: u32,
        outcome: Result<PayloadRef, Failure>,
    },
}

/// Moves one locked execution forward inside one transaction.
pub(crate) struct Transition<'a> {
    pub engine: &'a Engine,
    pub connection: &'a mut PgConnection,
    pub execution: Execution,
    pub ir: Arc<Ir>,
    pub payloads: Payloads,
    /// What a replay keeps of the original fan-out (`LIFE-028`).
    pub kept: Vec<(u32, PayloadRef)>,
    steps: VecDeque<Step>,
    instant_states: u32,
}

enum Instant {
    Next { output: Value, next: Option<String> },
    Fail(Failure),
}

impl<'a> Transition<'a> {
    pub fn new(
        engine: &'a Engine,
        connection: &'a mut PgConnection,
        execution: Execution,
        ir: Arc<Ir>,
        payloads: Payloads,
    ) -> Self {
        let steps = VecDeque::new();
        let kept = Vec::new();
        Self { engine, connection, execution, ir, payloads, kept, steps, instant_states: 0 }
    }

    pub fn push(&mut self, step: Step) {
        self.steps.push_back(step);
    }

    pub fn enter_root(&mut self, input: &Value) {
        let node = NodePath::new(&*self.ir.start_at);
        self.enter_at(node, input);
    }

    pub fn enter_at(&mut self, node: NodePath, input: &Value) {
        let input_ref = self.payloads.put(input);
        self.push(Step::Enter { node, iteration: 0, input_ref });
    }

    /// Runs until every path waits for something outside, then writes the payloads. The caller
    /// commits.
    pub async fn run(&mut self) -> Result<()> {
        while let Some(step) = self.steps.pop_front() {
            if self.execution.status.is_terminal() {
                break;
            }
            match step {
                Step::Enter { node, iteration, input_ref } => {
                    if !self.execution.cancel_requested {
                        self.enter(node, iteration, input_ref).await?;
                    }
                }
                Step::Resume { run } => self.instant(run).await?,
                Step::Completed { run, result } => self.completed(run, result).await?,
                Step::Failed { run, failure } => self.failed(run, failure).await?,
                Step::Stopped { run, status } => {
                    self.close(&run, status, None, None).await?;
                }
                Step::ScopeEnded { node, iteration, outcome } => {
                    self.scope_ended(&node, iteration, outcome).await?;
                }
            }
        }
        if self.execution.cancel_requested && !self.execution.status.is_terminal() {
            self.settle_cancellation().await?;
        }
        self.payloads.flush().await
    }

    pub fn scope(&self, located: &Located<'_>, iteration: u32, input: &Value) -> Scope {
        let execution = json!({
            "id": self.execution.id,
            "workflow_id": self.execution.workflow_id,
            "started_at": self.execution.started_at.format(&Rfc3339).unwrap_or_default(),
        });
        let scope = Scope::new(input).with("execution", execution);
        match located.enclosing.iter().any(|s| matches!(s, Enclosing::Item { .. })) {
            true => scope.with("item", json!({ "index": iteration })),
            false => scope,
        }
    }

    async fn enter(&mut self, node: NodePath, iteration: u32, input_ref: PayloadRef) -> Result<()> {
        let ir = Arc::clone(&self.ir);
        let located = ir.locate(&node).ok_or_else(|| EngineError::unknown_node(&node))?;
        if !self.scope_is_open(&located, iteration).await? {
            return Ok(());
        }
        let mut run = Run { node, iteration, attempt: None, retry_count: 0, input_ref };
        if matches!(located.state.kind, Kind::Parallel(_) | Kind::Map(_)) {
            return self.fan_out(run, &located).await;
        }
        run.attempt = Some(self.next_attempt(&run).await?);
        match &located.state.kind {
            Kind::Task(_) => {
                self.insert(&run, Some(0.0)).await?;
                self.dispatch(&run).await
            }
            Kind::Wait(wait) => self.wait(run, &located, wait).await,
            _ => {
                self.insert(&run, Some(0.0)).await?;
                self.instant_states += 1;
                if self.instant_states > MAX_INSTANT_STATES {
                    return Ok(());
                }
                self.instant(run).await
            }
        }
    }

    async fn next_attempt(&mut self, run: &Run) -> Result<u32> {
        let attempt: i32 = sqlx::query_scalar(
            "SELECT coalesce(max(attempt), 0) + 1 FROM node_runs
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3",
        )
        .bind(self.execution.id.0)
        .bind(run.node.as_str())
        .bind(run.iteration.cast_signed())
        .fetch_one(&mut *self.connection)
        .await?;
        Ok(attempt.cast_unsigned())
    }

    /// Adds a pending run, ready after `delay` seconds, or never by itself.
    pub async fn insert(&mut self, run: &Run, delay: Option<f64>) -> Result<()> {
        let key = run.key(self.execution.id).ok_or_else(|| no_row(run))?;
        sqlx::query(
            "INSERT INTO node_runs (tenant_id, execution_id, node_id, iteration_index, attempt,
                                    retry_count, input_ref, ready_at, idempotency_key)
             VALUES ($1, $2, $3, $4, $5, $6, $7, now() + make_interval(secs => $8),
                     encode(sha256(convert_to($9, 'UTF8')), 'hex'))",
        )
        .bind(self.execution.tenant_id.0)
        .bind(self.execution.id.0)
        .bind(run.node.as_str())
        .bind(run.iteration.cast_signed())
        .bind(key.attempt.cast_signed())
        .bind(run.retry_count.cast_signed())
        .bind(run.input_ref.as_str())
        .bind(delay)
        .bind(key.to_string())
        .execute(&mut *self.connection)
        .await?;
        Ok(())
    }

    /// Hands a pending run to the bus, through the outbox.
    pub async fn dispatch(&mut self, run: &Run) -> Result<()> {
        let key = run.key(self.execution.id).ok_or_else(|| no_row(run))?;
        sqlx::query(
            "UPDATE node_runs SET dispatched_at = now()
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3 AND attempt = $4",
        )
        .bind(key.execution_id.0)
        .bind(&key.node_id)
        .bind(key.iteration_index.cast_signed())
        .bind(key.attempt.cast_signed())
        .execute(&mut *self.connection)
        .await?;
        let dispatch = Dispatch { tenant_id: self.execution.tenant_id, key };
        enqueue(self.connection, &Message::Dispatch(dispatch)).await
    }

    async fn wait(
        &mut self,
        run: Run,
        located: &Located<'_>,
        wait: &meridian_ir::Wait,
    ) -> Result<()> {
        if let Some(signal) = &wait.signal {
            return self.wait_for_signal(&run, signal).await;
        }
        let delay = match (wait.seconds, wait.until, &wait.until_path) {
            (Some(seconds), ..) => Ok(f64::from(seconds)),
            (_, Some(until), _) => Ok(seconds_until(until)),
            (_, _, Some(path)) => {
                let input = self.payloads.get(&run.input_ref).await?;
                path.evaluate(&self.scope(located, run.iteration, &input))
                    .map_err(Failure::runtime)
                    .and_then(|value| {
                        value
                            .as_str()
                            .and_then(|text| OffsetDateTime::parse(text, &Rfc3339).ok())
                            .map(seconds_until)
                            .ok_or_else(|| Failure::runtime("`UntilPath` is not a timestamp"))
                    })
            }
            _ => return Err(EngineError::Corrupt(format!("`{}` waits for nothing", run.node))),
        };
        self.insert(&run, Some(delay.as_ref().map_or(0.0, |d| d.max(0.0)))).await?;
        if let Err(failure) = delay {
            self.push(Step::Failed { run, failure });
        }
        Ok(())
    }

    /// Runs a state that has no I/O.
    async fn instant(&mut self, run: Run) -> Result<()> {
        let ir = Arc::clone(&self.ir);
        let located = ir.locate(&run.node).ok_or_else(|| EngineError::unknown_node(&run.node))?;
        let input = self.payloads.get(&run.input_ref).await?;
        let scope = self.scope(&located, run.iteration, &input);
        match evaluate_instant(located.state, &scope) {
            Ok(Instant::Next { output, next }) => {
                let output_ref = self.payloads.put(&output);
                self.close(&run, NodeRunStatus::Done, Some(&output_ref), None).await?;
                self.proceed(run.node, run.iteration, next, output_ref);
            }
            Ok(Instant::Fail(failure)) => {
                self.close(&run, NodeRunStatus::Failed, None, Some(&failure)).await?;
                let Run { node, iteration, .. } = run;
                self.push(Step::ScopeEnded { node, iteration, outcome: Err(failure) });
            }
            Err(failure) => self.push(Step::Failed { run, failure }),
        }
        Ok(())
    }

    async fn completed(&mut self, run: Run, result: Value) -> Result<()> {
        let ir = Arc::clone(&self.ir);
        let located = ir.locate(&run.node).ok_or_else(|| EngineError::unknown_node(&run.node))?;
        let input = self.payloads.get(&run.input_ref).await?;
        let scope = self.scope(&located, run.iteration, &input);
        match output(&located.state.shaping, &scope, result) {
            Ok(output) => {
                let output_ref = self.payloads.put(&output);
                self.close(&run, NodeRunStatus::Done, Some(&output_ref), None).await?;
                let next = located.state.transition.next.clone();
                self.proceed(run.node, run.iteration, next, output_ref);
            }
            Err(e) => self.push(Step::Failed { run, failure: Failure::runtime(e) }),
        }
        Ok(())
    }

    fn proceed(
        &mut self,
        node: NodePath,
        iteration: u32,
        next: Option<String>,
        output: PayloadRef,
    ) {
        self.push(match next {
            Some(next) => Step::Enter { node: node.sibling(&next), iteration, input_ref: output },
            None => Step::ScopeEnded { node, iteration, outcome: Ok(output) },
        });
    }

    /// `Retry`, then `Catch`, then the failure ends the scope.
    async fn failed(&mut self, run: Run, failure: Failure) -> Result<()> {
        self.close(&run, NodeRunStatus::Failed, None, Some(&failure)).await?;
        if self.execution.cancel_requested {
            return Ok(());
        }
        let ir = Arc::clone(&self.ir);
        let state = ir.locate(&run.node).ok_or_else(|| EngineError::unknown_node(&run.node))?.state;

        let retrier =
            state.retriers().iter().find(|r| error_matches(&r.error_equals, &failure.error));
        if let (Some(retrier), Some(attempt)) = (retrier, run.attempt) {
            if run.retry_count < retrier.max_attempts {
                let delay = retrier.delay_seconds(run.retry_count);
                let retry =
                    Run { attempt: Some(attempt + 1), retry_count: run.retry_count + 1, ..run };
                return self.insert(&retry, Some(delay)).await;
            }
        }

        let catcher =
            state.catchers().iter().find(|c| error_matches(&c.error_equals, &failure.error));
        if let Some(catcher) = catcher {
            let input = self.payloads.get(&run.input_ref).await?;
            let error = json!({ "Error": failure.error, "Cause": failure.cause });
            let input_ref = self.payloads.put(&apply_result(&catcher.result_path, input, error));
            self.proceed(run.node, run.iteration, Some(catcher.next.clone()), input_ref);
            return Ok(());
        }
        let Run { node, iteration, .. } = run;
        self.push(Step::ScopeEnded { node, iteration, outcome: Err(failure) });
        Ok(())
    }

    async fn scope_ended(
        &mut self,
        node: &NodePath,
        iteration: u32,
        outcome: Result<PayloadRef, Failure>,
    ) -> Result<()> {
        let ir = Arc::clone(&self.ir);
        let located = ir.locate(node).ok_or_else(|| EngineError::unknown_node(node))?;
        match located.enclosing.last() {
            None => self.finish(outcome).await,
            Some(Enclosing::Branch { fan_out, index }) => {
                self.child_ended(fan_out, *index, outcome).await
            }
            Some(Enclosing::Item { fan_out }) => {
                self.child_ended(fan_out, iteration, outcome).await
            }
        }
    }

    async fn finish(&mut self, outcome: Result<PayloadRef, Failure>) -> Result<()> {
        let (status, result) = match &outcome {
            Ok(_) => (ExecutionStatus::Done, AuditResult::Success),
            Err(_) => (ExecutionStatus::Failed, AuditResult::Failure),
        };
        let error = outcome.as_ref().err().map(serde_json::to_value).transpose()?;
        self.end(status, outcome.as_ref().ok(), error).await?;
        self.audit(&Actor::System("engine"), "execution:finish", result, None).await
    }

    pub async fn end(
        &mut self,
        status: ExecutionStatus,
        output_ref: Option<&PayloadRef>,
        error: Option<Value>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE executions SET status = $2::execution_status, output_ref = $3, error = $4
             WHERE id = $1",
        )
        .bind(self.execution.id.0)
        .bind(status.as_str())
        .bind(output_ref.map(PayloadRef::as_str))
        .bind(error)
        .execute(&mut *self.connection)
        .await?;
        self.execution.status = status;
        self.emit(&format!("execution.{status}"), None).await
    }

    pub async fn audit(
        &mut self,
        actor: &Actor,
        action: &str,
        result: AuditResult,
        motif: Option<&str>,
    ) -> Result<()> {
        let resource = format!("execution:{}", self.execution.id);
        // An execution is its own trace: its id is a valid trace id (`OBS-005`).
        let trace_id = self.execution.id.0.simple().to_string();
        let trace_id = Some(trace_id.as_str());
        let entry = AuditEntry { actor, action, resource, result, motif, trace_id };
        audit::record(self.connection, self.execution.tenant_id, entry).await
    }

    pub async fn close(
        &mut self,
        run: &Run,
        status: NodeRunStatus,
        output_ref: Option<&PayloadRef>,
        failure: Option<&Failure>,
    ) -> Result<()> {
        let Some(key) = run.key(self.execution.id) else { return Ok(()) };
        let updated = sqlx::query(
            "UPDATE node_runs
             SET status = $5::node_run_status, output_ref = $6, error = $7, leased_until = NULL,
                 owned_by_worker = NULL, started_at = coalesce(started_at, now())
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3 AND attempt = $4
               AND status IN ('pending', 'running')",
        )
        .bind(key.execution_id.0)
        .bind(&key.node_id)
        .bind(key.iteration_index.cast_signed())
        .bind(key.attempt.cast_signed())
        .bind(status.as_str())
        .bind(output_ref.map(PayloadRef::as_str))
        .bind(failure.map(serde_json::to_value).transpose()?)
        .execute(&mut *self.connection)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(EngineError::Corrupt(format!("run {key} ended twice")));
        }
        self.emit_node(&format!("node.{status}"), &key).await
    }

    /// The run, its status, and whether it is due.
    pub async fn load_run(
        &mut self,
        key: &NodeRunKey,
    ) -> Result<Option<(Run, NodeRunStatus, bool)>> {
        let row: Option<(String, i32, String, bool)> = sqlx::query_as(
            "SELECT status::text, retry_count, input_ref::text, coalesce(ready_at <= now(), false)
             FROM node_runs
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3 AND attempt = $4",
        )
        .bind(key.execution_id.0)
        .bind(&key.node_id)
        .bind(key.iteration_index.cast_signed())
        .bind(key.attempt.cast_signed())
        .fetch_optional(&mut *self.connection)
        .await?;
        let Some((status, retry_count, input_ref, due)) = row else { return Ok(None) };
        let run = Run {
            node: NodePath::new(&*key.node_id),
            iteration: key.iteration_index,
            attempt: Some(key.attempt),
            retry_count: retry_count.cast_unsigned(),
            input_ref: PayloadRef::from_column(input_ref),
        };
        Ok(Some((run, crate::engine::parse_status(&status)?, due)))
    }

    pub async fn emit_node(&mut self, event: &str, key: &NodeRunKey) -> Result<()> {
        self.emit(event, Some(key)).await
    }

    async fn emit(&mut self, event: &str, key: Option<&NodeRunKey>) -> Result<()> {
        let event = Event {
            tenant_id: self.execution.tenant_id,
            execution_id: self.execution.id,
            event: event.to_string(),
            node_id: key.map(|k| k.node_id.clone()),
            iteration_index: key.map(|k| k.iteration_index),
            attempt: key.map(|k| k.attempt),
            detail: None,
        };
        enqueue(self.connection, &Message::Event(event)).await
    }
}

fn no_row(run: &Run) -> EngineError {
    EngineError::Corrupt(format!("`{}` has no row", run.node))
}

fn seconds_until(at: OffsetDateTime) -> f64 {
    (at - OffsetDateTime::now_utc()).as_seconds_f64()
}

fn evaluate_instant(state: &State, scope: &Scope) -> Result<Instant, Failure> {
    let shaped = |result: Value| output(&state.shaping, scope, result).map_err(Failure::runtime);
    let input = || -> Result<Value, ExpressionError> { effective_input(&state.shaping, scope) };
    let input = || input().map_err(Failure::runtime);
    match &state.kind {
        Kind::Pass(pass) => {
            let result = match &pass.result {
                Some(result) => result.clone(),
                None => input()?,
            };
            Ok(Instant::Next { output: shaped(result)?, next: state.transition.next.clone() })
        }
        Kind::Succeed(_) => Ok(Instant::Next { output: shaped(input()?)?, next: None }),
        Kind::Choice(choice) => {
            let input = input()?;
            let inner = scope.clone().with("input", input.clone());
            let mut next = choice.default.clone();
            for rule in &choice.choices {
                if rule.condition.evaluate_bool(&inner).map_err(Failure::runtime)? {
                    next = Some(rule.next.clone());
                    break;
                }
            }
            match next {
                Some(next) => Ok(Instant::Next { output: shaped(input)?, next: Some(next) }),
                None => Err(Failure::new(ERROR_NO_CHOICE, "no rule matched and no `Default`")),
            }
        }
        Kind::Fail(fail) => Ok(Instant::Fail(Failure::new(&*fail.error, &*fail.cause))),
        Kind::Task(_) | Kind::Wait(_) | Kind::Parallel(_) | Kind::Map(_) => {
            Err(Failure::runtime("this state is not instantaneous"))
        }
    }
}
