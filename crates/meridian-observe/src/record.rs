// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use meridian_engine::{AuditRow, Event};
use meridian_types::TenantId;
use serde_json::{json, Map, Value};
use time::OffsetDateTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Debug,
    Info,
    Warn,
    Error,
}

impl Severity {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }

    pub(crate) fn number(self) -> u8 {
        match self {
            Self::Debug => 5,
            Self::Info => 9,
            Self::Warn => 13,
            Self::Error => 17,
        }
    }
}

/// The only schema of an exported event: an OpenTelemetry log record.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub time: OffsetDateTime,
    pub severity: Severity,
    pub trace_id: Option<String>,
    pub event_name: String,
    pub body: String,
    pub attributes: Map<String, Value>,
}

/// Leaves out what has no value.
fn attributes<const N: usize>(fields: [(&str, Value); N]) -> Map<String, Value> {
    let known = fields.into_iter().filter(|(_, value)| !value.is_null());
    known.map(|(name, value)| (name.to_string(), value)).collect()
}

impl Record {
    pub fn audit(tenant: TenantId, row: &AuditRow) -> Self {
        Self {
            time: row.ts,
            severity: if row.result == "success" { Severity::Info } else { Severity::Warn },
            trace_id: row.trace_id.clone(),
            event_name: "meridian.audit".into(),
            body: format!("{} {} {}: {}", row.actor, row.action, row.resource, row.result),
            attributes: attributes([
                ("meridian.tenant.id", json!(tenant)),
                ("meridian.audit.seq", json!(row.seq)),
                ("meridian.audit.hash", json!(row.hash)),
                ("meridian.audit.prev_hash", json!(row.prev_hash)),
                ("meridian.audit.actor", json!(row.actor)),
                ("meridian.audit.action", json!(row.action)),
                ("meridian.audit.resource", json!(row.resource)),
                ("meridian.audit.result", json!(row.result)),
                ("meridian.audit.motif", json!(row.motif)),
            ]),
        }
    }

    pub fn event(event: &Event, time: OffsetDateTime) -> Self {
        let failed = ["failed", "killed", "interrupted"].iter().any(|s| event.event.ends_with(s));
        Self {
            time,
            severity: if failed { Severity::Warn } else { Severity::Info },
            trace_id: Some(event.execution_id.0.simple().to_string()),
            event_name: format!("meridian.{}", event.event),
            body: match &event.node_id {
                Some(node) => format!("{} {node}", event.event),
                None => event.event.clone(),
            },
            attributes: attributes([
                ("meridian.tenant.id", json!(event.tenant_id)),
                ("meridian.execution.id", json!(event.execution_id)),
                ("meridian.node.id", json!(event.node_id)),
                ("meridian.node.iteration", json!(event.iteration_index)),
                ("meridian.node.attempt", json!(event.attempt)),
            ]),
        }
    }

    pub(crate) fn json(&self) -> Value {
        let mut record = json!({
            "timeUnixNano": self.time.unix_timestamp_nanos().to_string(),
            "severityNumber": self.severity.number(),
            "severityText": self.severity.text(),
            "eventName": self.event_name,
            "body": any_value(&json!(self.body)),
            "attributes": key_values(&self.attributes),
        });
        if let Some(trace_id) = &self.trace_id {
            record["traceId"] = json!(trace_id);
        }
        record
    }
}

pub(crate) fn key_values(fields: &Map<String, Value>) -> Value {
    fields.iter().map(|(key, value)| json!({ "key": key, "value": any_value(value) })).collect()
}

/// The `AnyValue` of OTLP, where 64-bit integers are strings.
fn any_value(value: &Value) -> Value {
    match value {
        Value::Null => json!({}),
        Value::Bool(b) => json!({ "boolValue": b }),
        Value::Number(n) if n.is_f64() => json!({ "doubleValue": n }),
        Value::Number(n) => json!({ "intValue": n.to_string() }),
        Value::String(s) => json!({ "stringValue": s }),
        Value::Array(items) => {
            json!({ "arrayValue": { "values": items.iter().map(any_value).collect::<Vec<_>>() } })
        }
        Value::Object(fields) => json!({ "kvlistValue": { "values": key_values(fields) } }),
    }
}

/// An `ExportLogsServiceRequest`, which is also a line of the OTLP file format.
pub fn to_otlp(records: &[Record]) -> Value {
    let records: Vec<Value> = records.iter().map(Record::json).collect();
    json!({ "resourceLogs": [{
        "resource": { "attributes": key_values(&attributes([("service.name", json!("meridian"))])) },
        "scopeLogs": [{ "scope": { "name": "meridian" }, "logRecords": records }]
    }]})
}
