// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use meridian_types::{ExecutionId, NodeRunKey, TenantId, WorkflowId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

/// `INV-002`: a message announces a fact that Postgres already holds. It carries identities and
/// statuses, never payloads.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Dispatch(Dispatch),
    Cancel(CancelSignal),
    Event(Event),
    Schedule(ScheduleWindow),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dispatch {
    pub tenant_id: TenantId,
    pub key: NodeRunKey,
}

/// `LIFE-029`: a schedule is due. Postgres says so as well, until the window is claimed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleWindow {
    pub tenant_id: TenantId,
    pub schedule_id: Uuid,
    #[serde(with = "time::serde::timestamp")]
    pub window: OffsetDateTime,
}

impl ScheduleWindow {
    /// The same for every announcement of the window.
    pub fn message_id(&self) -> String {
        format!("{}@{}", self.schedule_id, self.window.unix_timestamp())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopMode {
    /// `LIFE-014`: stop at the next safe point.
    Cooperative,
    /// `LIFE-015`: stop now.
    Hard,
}

/// `LIFE-017`: a missing level means everything below the previous one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelSignal {
    pub tenant_id: TenantId,
    pub workflow_id: Option<WorkflowId>,
    pub execution_id: Option<ExecutionId>,
    pub mode: StopMode,
}

impl CancelSignal {
    pub fn covers(&self, tenant: TenantId, workflow: WorkflowId, execution: ExecutionId) -> bool {
        self.tenant_id == tenant
            && self.workflow_id.is_none_or(|id| id == workflow)
            && self.execution_id.is_none_or(|id| id == execution)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub tenant_id: TenantId,
    pub execution_id: ExecutionId,
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration_index: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

impl Message {
    pub fn tenant_id(&self) -> TenantId {
        match self {
            Self::Dispatch(m) => m.tenant_id,
            Self::Cancel(m) => m.tenant_id,
            Self::Event(m) => m.tenant_id,
            Self::Schedule(m) => m.tenant_id,
        }
    }

    pub fn subject(&self) -> String {
        match self {
            Self::Dispatch(m) => format!("dispatch.{}", m.tenant_id),
            Self::Cancel(m) => {
                let mut subject = format!("cancel.{}", m.tenant_id);
                if let Some(workflow) = m.workflow_id {
                    subject.push_str(&format!(".{workflow}"));
                    if let Some(execution) = m.execution_id {
                        subject.push_str(&format!(".{execution}"));
                    }
                }
                subject
            }
            Self::Schedule(m) => format!("schedules.{}", m.tenant_id),
            Self::Event(m) => format!("events.{}.{}", m.tenant_id, m.execution_id),
        }
    }
}

/// `OBS-004`: called in the transaction of the state change. The relay publishes afterwards.
pub(crate) async fn enqueue(connection: &mut PgConnection, message: &Message) -> Result<()> {
    sqlx::query(
        "INSERT INTO outbox (tenant_id, subject, message_id, payload)
         VALUES ($1, $2, gen_random_uuid()::text, $3)",
    )
    .bind(message.tenant_id().0)
    .bind(message.subject())
    .bind(serde_json::to_value(message)?)
    .execute(connection)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kill_on_a_prefix_covers_everything_below_it() {
        let (tenant, workflow, execution) =
            (TenantId::generate(), WorkflowId::generate(), ExecutionId::generate());
        let mut signal = CancelSignal {
            tenant_id: tenant,
            workflow_id: Some(workflow),
            execution_id: None,
            mode: StopMode::Hard,
        };
        assert_eq!(Message::Cancel(signal).subject(), format!("cancel.{tenant}.{workflow}"));
        assert!(signal.covers(tenant, workflow, execution));
        assert!(!signal.covers(tenant, WorkflowId::generate(), execution));
        signal.execution_id = Some(ExecutionId::generate());
        assert!(!signal.covers(tenant, workflow, execution));
    }
}
