// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use meridian_ir::NodePath;
use meridian_types::{Actor, ExecutionId, ExecutionStatus, TenantId, WorkflowId};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;

use crate::audit::{self, AuditEntry, AuditResult};
use crate::engine::{parse_status, NewExecution};
use crate::payload::PayloadRef;
use crate::{Engine, EngineError, Result};

/// `LIFE-028`: what runs again. The rest is taken from the original execution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReplayScope {
    /// The whole workflow, with the same input.
    Full,
    /// This state and the ones after it. Its input holds what the states before it produced.
    From { node: String },
    /// The items or branches that did not succeed, then the states after them.
    FailedItems,
}

struct Original {
    workflow_id: WorkflowId,
    ir_hash: String,
    input_ref: PayloadRef,
}

struct Plan {
    /// Where to enter. The start of the workflow by default.
    node: Option<NodePath>,
    input_ref: PayloadRef,
    kept: Vec<(u32, PayloadRef)>,
}

impl Engine {
    /// Starts a new execution of the same version, linked to the original by `replay_of`. The
    /// original does not change.
    pub async fn replay(
        &self,
        tenant: TenantId,
        original_id: ExecutionId,
        scope: &ReplayScope,
        actor: &Actor,
    ) -> Result<ExecutionId> {
        let mut tx = self.db.tenant(tenant).await?;
        let original = replayable(&mut tx, original_id).await?;
        let plan = match scope {
            ReplayScope::Full => {
                Plan { node: None, input_ref: original.input_ref, kept: Vec::new() }
            }
            ReplayScope::From { node } => from_node(&mut tx, original_id, node).await?,
            ReplayScope::FailedItems => failed_items(&mut tx, original_id).await?,
        };
        let input = self.payloads.get(&plan.input_ref).await?;
        let new = NewExecution {
            workflow_id: original.workflow_id,
            ir_hash: original.ir_hash,
            replay_of: Some(original_id),
            actor,
        };
        let mut transition = self.create(&mut tx, tenant, new, &input).await?;
        // Purging the original must not take anything from its replay, hence the copies.
        let references: Vec<_> = plan.kept.iter().map(|(_, output)| output.clone()).collect();
        let outputs = transition.payloads.get_all(&references).await?;
        for ((index, _), output) in plan.kept.into_iter().zip(&outputs) {
            let output = transition.payloads.put(output);
            transition.kept.push((index, output));
        }
        match plan.node {
            Some(node) => transition.enter_at(node, &input),
            None => transition.enter_root(&input),
        }
        transition.run().await?;
        let id = transition.execution.id;
        let entry = AuditEntry {
            actor,
            action: "execution:replay",
            resource: format!("execution:{id}"),
            result: AuditResult::Success,
            motif: Some(&format!("replay of {original_id}")),
            trace_id: None,
        };
        audit::record(transition.connection, tenant, entry).await?;
        tx.commit().await?;
        Ok(id)
    }
}

async fn replayable(connection: &mut PgConnection, id: ExecutionId) -> Result<Original> {
    let row: Option<(uuid::Uuid, String, String, String, bool)> = sqlx::query_as(
        "SELECT workflow_id, version_pin::text, input_ref::text, status::text,
                payloads_purged_at IS NOT NULL
         FROM executions WHERE id = $1 FOR SHARE",
    )
    .bind(id.0)
    .fetch_optional(connection)
    .await?;
    let (workflow_id, ir_hash, input_ref, status, purged) =
        row.ok_or_else(|| EngineError::NotFound(format!("execution {id}")))?;
    if parse_status::<ExecutionStatus>(&status)? == ExecutionStatus::Running {
        return Err(EngineError::Conflict(format!("execution {id} is still running")));
    }
    if purged {
        return Err(EngineError::Conflict(format!("the data of execution {id} was purged")));
    }
    let input_ref = PayloadRef::from_column(input_ref);
    Ok(Original { workflow_id: WorkflowId(workflow_id), ir_hash, input_ref })
}

async fn from_node(connection: &mut PgConnection, id: ExecutionId, node: &str) -> Result<Plan> {
    if node.contains('/') {
        return Err(EngineError::Invalid(format!(
            "`{node}` is inside a `Map` or a `Parallel`: replay from that state instead"
        )));
    }
    // A fan-out keeps its input in `map_state`: its rows in `node_runs` are its items.
    let input_ref: Option<String> = sqlx::query_scalar(
        "SELECT input_ref::text FROM (
           SELECT input_ref, 0 AS attempt FROM map_state WHERE execution_id = $1 AND node_id = $2
           UNION ALL
           SELECT input_ref, attempt FROM node_runs WHERE execution_id = $1 AND node_id = $2
             AND NOT EXISTS (SELECT FROM map_state WHERE execution_id = $1 AND node_id = $2)
         ) AS visit ORDER BY attempt DESC LIMIT 1",
    )
    .bind(id.0)
    .bind(node)
    .fetch_optional(connection)
    .await?;
    let input_ref = input_ref
        .ok_or_else(|| EngineError::Invalid(format!("execution {id} never reached `{node}`")))?;
    Ok(Plan {
        node: Some(NodePath::new(node)),
        input_ref: PayloadRef::from_column(input_ref),
        kept: Vec::new(),
    })
}

async fn failed_items(connection: &mut PgConnection, id: ExecutionId) -> Result<Plan> {
    let fan_out: Option<(String, String)> = sqlx::query_as(
        "SELECT m.node_id, m.input_ref::text FROM map_state m
         WHERE m.execution_id = $1 AND strpos(m.node_id, '/') = 0
           AND EXISTS (SELECT FROM node_runs n WHERE n.execution_id = m.execution_id
                         AND n.node_id = m.node_id AND n.status <> 'done')
         ORDER BY m.created_at DESC LIMIT 1",
    )
    .bind(id.0)
    .fetch_optional(&mut *connection)
    .await?;
    let (node, input_ref) =
        fan_out.ok_or_else(|| EngineError::Invalid(format!("no item of execution {id} failed")))?;
    let kept: Vec<(i32, String)> = sqlx::query_as(
        "SELECT iteration_index, output_ref::text FROM node_runs
         WHERE execution_id = $1 AND node_id = $2 AND status = 'done' ORDER BY iteration_index",
    )
    .bind(id.0)
    .bind(&node)
    .fetch_all(connection)
    .await?;
    let kept = kept
        .into_iter()
        .map(|(index, output)| (index.cast_unsigned(), PayloadRef::from_column(output)))
        .collect();
    Ok(Plan {
        node: Some(NodePath::new(node)),
        input_ref: PayloadRef::from_column(input_ref),
        kept,
    })
}
