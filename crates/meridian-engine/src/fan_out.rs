// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::Arc;

use meridian_ir::{
    effective_input, item_input, Kind, Located, NodePath, Step as Enclosing, ERROR_BRANCH_FAILED,
    ERROR_TOO_MANY_ITEMS,
};
use meridian_types::NodeRunStatus;

use crate::payload::PayloadRef;
use crate::transition::{Run, Step, Transition};
use crate::{EngineError, Failure, Limits, Result};

/// `Map` and `Parallel`. Each item or branch has one durable container run in `node_runs`:
/// `node_id` is the fan-out and `iteration_index` the item (`LIFE-009`). It is `pending` while
/// its own states run, then holds their output. `map_state` counts what is left.
impl Transition<'_> {
    pub(crate) async fn fan_out(&mut self, run: Run, located: &Located<'_>) -> Result<()> {
        let raw = self.payloads.get(&run.input_ref).await?;
        let scope = self.scope(located, run.iteration, &raw);
        let input = match effective_input(&located.state.shaping, &scope) {
            Ok(input) => input,
            Err(e) => {
                self.push(Step::Failed { run, failure: Failure::runtime(e) });
                return Ok(());
            }
        };
        let (children, concurrency) = match &located.state.kind {
            Kind::Parallel(parallel) => {
                let input_ref = self.payloads.put(&input);
                let count = parallel.branches.len();
                (vec![input_ref; count], count)
            }
            Kind::Map(map) => {
                let scope = scope.with("input", input);
                let limits = Limits::read(self.connection, self.execution.tenant_id).await?;
                let allowed = limits.max_map_items.map_or(u32::MAX, i32::cast_unsigned);
                match self.map_inputs(map, allowed.min(map.max_items), &scope) {
                    Ok(inputs) => (inputs, map.max_concurrency as usize),
                    Err(failure) => {
                        self.push(Step::Failed { run, failure });
                        return Ok(());
                    }
                }
            }
            _ => return Err(EngineError::Corrupt(format!("`{}` is not a fan-out", run.node))),
        };

        let total = i32::try_from(children.len())
            .map_err(|_| EngineError::Invalid("too many children".into()))?;
        sqlx::query(
            "INSERT INTO map_state
               (tenant_id, execution_id, node_id, total_items, remaining_terminal, input_ref)
             VALUES ($1, $2, $3, $4, $4, $5)",
        )
        .bind(self.execution.tenant_id.0)
        .bind(self.execution.id.0)
        .bind(run.node.as_str())
        .bind(total)
        .bind(run.input_ref.as_str())
        .execute(&mut *self.connection)
        .await?;
        let references: Vec<&str> = children.iter().map(PayloadRef::as_str).collect();
        sqlx::query(
            "INSERT INTO node_runs
               (tenant_id, execution_id, node_id, iteration_index, input_ref, idempotency_key)
             SELECT $1, $2, $3, i - 1, ref,
                    encode(sha256(convert_to($2 || ':' || $3 || ':' || i - 1, 'UTF8')), 'hex')
             FROM unnest($4::text[]) WITH ORDINALITY AS child(ref, i)",
        )
        .bind(self.execution.tenant_id.0)
        .bind(self.execution.id.0)
        .bind(run.node.as_str())
        .bind(references)
        .execute(&mut *self.connection)
        .await?;
        if self.keep_children(&run.node).await? == total {
            self.fan_in(&run.node).await?;
            return Ok(());
        }
        for _ in 0..concurrency.min(children.len()) {
            self.start_next_child(&run.node, located).await?;
        }
        Ok(())
    }

    /// Closes the children that a replay does not run again. Returns how many.
    async fn keep_children(&mut self, fan_out: &NodePath) -> Result<i32> {
        let kept = std::mem::take(&mut self.kept);
        let (indexes, outputs): (Vec<i32>, Vec<&str>) =
            kept.iter().map(|(index, output)| (index.cast_signed(), output.as_str())).unzip();
        let closed: i32 = sqlx::query_scalar(
            "WITH closed AS (
               UPDATE node_runs n SET status = 'done', output_ref = kept.output_ref,
                      dispatched_at = now(), started_at = now()
               FROM unnest($3::int[], $4::text[]) AS kept(iteration_index, output_ref)
               WHERE n.execution_id = $1 AND n.node_id = $2
                 AND n.iteration_index = kept.iteration_index
               RETURNING n.iteration_index)
             SELECT count(*)::int FROM closed",
        )
        .bind(self.execution.id.0)
        .bind(fan_out.as_str())
        .bind(indexes)
        .bind(outputs)
        .fetch_one(&mut *self.connection)
        .await?;
        sqlx::query(
            "UPDATE map_state SET remaining_terminal = remaining_terminal - $3
             WHERE execution_id = $1 AND node_id = $2",
        )
        .bind(self.execution.id.0)
        .bind(fan_out.as_str())
        .bind(closed)
        .execute(&mut *self.connection)
        .await?;
        Ok(closed)
    }

    fn map_inputs(
        &mut self,
        map: &meridian_ir::Map,
        max_items: u32,
        scope: &meridian_ir::Scope,
    ) -> Result<Vec<PayloadRef>, Failure> {
        let items = map.items.evaluate(scope).map_err(Failure::runtime)?;
        let serde_json::Value::Array(items) = items else {
            return Err(Failure::runtime("`Items` is not a list"));
        };
        if items.len() > max_items as usize {
            return Err(Failure::new(
                ERROR_TOO_MANY_ITEMS,
                format!("{} items, at most {} allowed: paginate", items.len(), max_items),
            ));
        }
        (0..)
            .zip(items)
            .map(|(index, value)| {
                item_input(map.item_selector.as_ref(), scope, index, value)
                    .map(|input| self.payloads.put(&input))
                    .map_err(Failure::runtime)
            })
            .collect()
    }

    /// `LIFE-010`: a child starts only when a slot is free: at the beginning, then each time
    /// another one ends.
    async fn start_next_child(&mut self, fan_out: &NodePath, located: &Located<'_>) -> Result<()> {
        let timeout = match &located.state.kind {
            Kind::Map(map) => Some(f64::from(map.item_timeout_seconds)),
            _ => None,
        };
        let row: Option<(i32, String)> = sqlx::query_as(
            "UPDATE node_runs
             SET dispatched_at = now(), started_at = now(),
                 timeout_at = now() + make_interval(secs => $3)
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = (
               SELECT min(iteration_index) FROM node_runs
               WHERE execution_id = $1 AND node_id = $2 AND status = 'pending'
                 AND dispatched_at IS NULL)
             RETURNING iteration_index, input_ref::text",
        )
        .bind(self.execution.id.0)
        .bind(fan_out.as_str())
        .bind(timeout)
        .fetch_optional(&mut *self.connection)
        .await?;
        let Some((index, input_ref)) = row else { return Ok(()) };
        let input_ref = PayloadRef::from_column(input_ref);
        let index = index.cast_unsigned();
        let (node, iteration) = match &located.state.kind {
            Kind::Map(map) => (fan_out.in_item(&map.item_processor.start_at), index),
            Kind::Parallel(parallel) => {
                let branch = &parallel.branches[index as usize];
                (fan_out.in_branch(index as usize, &branch.start_at), 0)
            }
            _ => return Err(EngineError::Corrupt(format!("`{fan_out}` is not a fan-out"))),
        };
        self.push(Step::Enter { node, iteration, input_ref });
        Ok(())
    }

    /// Whether the innermost scope around a state is still open. A fail-fast or a timeout can
    /// close it while one of its states was about to start.
    pub(crate) async fn scope_is_open(
        &mut self,
        located: &Located<'_>,
        iteration: u32,
    ) -> Result<bool> {
        let (fan_out, index) = match located.enclosing.last() {
            None => return Ok(true),
            Some(Enclosing::Branch { fan_out, index }) => (fan_out, *index),
            Some(Enclosing::Item { fan_out }) => (fan_out, iteration),
        };
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM node_runs
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3
               AND status = 'pending')",
        )
        .bind(self.execution.id.0)
        .bind(fan_out.as_str())
        .bind(index.cast_signed())
        .fetch_one(&mut *self.connection)
        .await?)
    }

    pub(crate) async fn child_ended(
        &mut self,
        fan_out: &NodePath,
        index: u32,
        outcome: Result<PayloadRef, Failure>,
    ) -> Result<()> {
        let ir = Arc::clone(&self.ir);
        let located = ir.locate(fan_out).ok_or_else(|| EngineError::unknown_node(fan_out))?;
        let status = if outcome.is_ok() { NodeRunStatus::Done } else { NodeRunStatus::Failed };
        let closed = sqlx::query(
            "UPDATE node_runs SET status = $4::node_run_status, output_ref = $5, error = $6
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3
               AND status = 'pending'",
        )
        .bind(self.execution.id.0)
        .bind(fan_out.as_str())
        .bind(index.cast_signed())
        .bind(status.as_str())
        .bind(outcome.as_ref().ok().map(PayloadRef::as_str))
        .bind(outcome.as_ref().err().map(serde_json::to_value).transpose()?)
        .execute(&mut *self.connection)
        .await?;
        if closed.rows_affected() == 0 {
            return Ok(());
        }
        let remaining: i32 = sqlx::query_scalar(
            "UPDATE map_state SET remaining_terminal = remaining_terminal - 1
             WHERE execution_id = $1 AND node_id = $2 RETURNING remaining_terminal",
        )
        .bind(self.execution.id.0)
        .bind(fan_out.as_str())
        .fetch_one(&mut *self.connection)
        .await?;

        let fail_fast = match &located.state.kind {
            Kind::Map(map) => map.fail_fast,
            Kind::Parallel(parallel) => parallel.fail_fast,
            _ => false,
        };
        if outcome.is_err() && fail_fast {
            self.stop_below(fan_out, None).await?;
            self.fan_in(fan_out).await?;
            return Ok(());
        }
        if remaining == 0 {
            self.fan_in(fan_out).await?;
            return Ok(());
        }
        self.start_next_child(fan_out, &located).await
    }

    /// `LIFE-012`: the compare-and-swap elects one aggregator. Called by the last child to end
    /// (push) and by the reconciler (pull).
    pub(crate) async fn fan_in(&mut self, fan_out: &NodePath) -> Result<bool> {
        let won: Option<String> = sqlx::query_scalar(
            "UPDATE map_state SET fan_in_status = 'aggregating'
             WHERE execution_id = $1 AND node_id = $2 AND fan_in_status = 'pending'
               AND remaining_terminal = 0
             RETURNING input_ref::text",
        )
        .bind(self.execution.id.0)
        .bind(fan_out.as_str())
        .fetch_optional(&mut *self.connection)
        .await?;
        let Some(input_ref) = won else { return Ok(false) };
        let run = Run {
            node: fan_out.clone(),
            iteration: 0,
            attempt: None,
            retry_count: 0,
            input_ref: PayloadRef::from_column(input_ref),
        };
        let children: Vec<(i32, Option<String>, Option<serde_json::Value>)> = sqlx::query_as(
            "SELECT iteration_index, output_ref::text, error FROM node_runs
             WHERE execution_id = $1 AND node_id = $2 ORDER BY iteration_index",
        )
        .bind(self.execution.id.0)
        .bind(fan_out.as_str())
        .fetch_all(&mut *self.connection)
        .await?;
        let mut outputs = Vec::with_capacity(children.len());
        let mut failures = Vec::new();
        for (index, output_ref, error) in children {
            match (output_ref, error) {
                (Some(output_ref), _) => outputs.push(PayloadRef::from_column(output_ref)),
                (None, Some(error)) => {
                    let failure: Failure = serde_json::from_value(error)?;
                    failures.push(format!("{index} ({}: {})", failure.error, failure.cause));
                }
                (None, None) => {}
            }
        }
        if failures.is_empty() {
            let result = self.payloads.get_all(&outputs).await?.into();
            self.push(Step::Completed { run, result });
        } else {
            let shown = failures.iter().take(10).cloned().collect::<Vec<_>>().join(", ");
            let cause = format!("{} of `{fan_out}` failed: {shown}", failures.len());
            let failure = Failure::new(ERROR_BRANCH_FAILED, cause);
            self.push(Step::Failed { run, failure });
        }
        Ok(true)
    }

    /// Ends every run below a fan-out, or below one of its items. A running node may have
    /// started a side effect, hence `interrupted` (`LIFE-015`).
    pub(crate) async fn stop_below(&mut self, fan_out: &NodePath, item: Option<u32>) -> Result<()> {
        sqlx::query(
            "UPDATE node_runs
             SET status = CASE status WHEN 'running' THEN 'interrupted'::node_run_status
                                      ELSE 'cancelled' END,
                 leased_until = NULL, owned_by_worker = NULL
             WHERE execution_id = $1 AND status IN ('pending', 'running')
               AND ((node_id = $2 AND $3::int IS NULL) OR starts_with(node_id, $2 || '/'))
               AND ($3::int IS NULL OR iteration_index = $3)",
        )
        .bind(self.execution.id.0)
        .bind(fan_out.as_str())
        .bind(item.map(u32::cast_signed))
        .execute(&mut *self.connection)
        .await?;
        if item.is_none() {
            sqlx::query(
                "UPDATE map_state
                 SET remaining_terminal = 0,
                     fan_in_status = CASE WHEN node_id = $2 THEN fan_in_status
                                          ELSE 'aggregating' END
                 WHERE execution_id = $1
                   AND (node_id = $2 OR starts_with(node_id, $2 || '/'))",
            )
            .bind(self.execution.id.0)
            .bind(fan_out.as_str())
            .execute(&mut *self.connection)
            .await?;
        }
        sqlx::query(
            "UPDATE signals SET status = 'expired'
             WHERE execution_id = $1 AND status = 'waiting' AND starts_with(node_id, $2 || '/')
               AND ($3::int IS NULL OR iteration_index = $3)",
        )
        .bind(self.execution.id.0)
        .bind(fan_out.as_str())
        .bind(item.map(u32::cast_signed))
        .execute(&mut *self.connection)
        .await?;
        Ok(())
    }
}
