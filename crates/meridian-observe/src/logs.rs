// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::fmt;
use std::io::Write;
use std::sync::Mutex;

use meridian_secrets::mask_secrets;
use serde_json::{json, Map, Value};
use time::OffsetDateTime;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

use crate::record::{Record, Severity};

/// `OBS-005`: diagnostic logs, one OpenTelemetry record per line. A line that cannot be written
/// is lost, and nothing waits for it.
pub struct JsonLogs<W>(Mutex<W>);

impl<W: Write + Send + 'static> JsonLogs<W> {
    pub fn new(writer: W) -> Self {
        Self(Mutex::new(writer))
    }
}

#[derive(Clone, Default)]
struct Fields(Map<String, Value>);

impl Visit for Fields {
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.insert(field.name().into(), value.into());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().into(), value.into());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.insert(field.name().into(), value.into());
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.insert(field.name().into(), value.into());
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().into(), mask_secrets(value).into());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.record_str(field, &format!("{value:?}"));
    }
}

/// The trace of the caller, or the execution, whose id is a valid trace id.
fn trace_id(fields: &Map<String, Value>) -> Option<String> {
    let text = |name: &str| fields.get(name).and_then(Value::as_str);
    let id = text("trace_id").or_else(|| text("execution"))?.replace('-', "");
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then_some(id)
}

impl<S, W> Layer<S> for JsonLogs<W>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: Write + Send + 'static,
{
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, context: Context<'_, S>) {
        let Some(span) = context.span(id) else { return };
        let mut fields = Fields::default();
        attributes.record(&mut fields);
        span.extensions_mut().insert(fields);
    }

    fn on_event(&self, event: &Event<'_>, context: Context<'_, S>) {
        let mut fields = Fields::default();
        for span in context.event_scope(event).into_iter().flatten().collect::<Vec<_>>() {
            if let Some(Fields(outer)) = span.extensions().get::<Fields>() {
                for (name, value) in outer {
                    fields.0.entry(name).or_insert_with(|| value.clone());
                }
            }
        }
        event.record(&mut fields);
        let mut attributes = fields.0;
        let body = match attributes.remove("message") {
            Some(Value::String(message)) => message,
            _ => String::new(),
        };
        let record = Record {
            time: OffsetDateTime::now_utc(),
            severity: match *event.metadata().level() {
                Level::ERROR => Severity::Error,
                Level::WARN => Severity::Warn,
                Level::INFO => Severity::Info,
                _ => Severity::Debug,
            },
            trace_id: trace_id(&attributes),
            event_name: "log".into(),
            body,
            attributes: {
                attributes.insert("code.namespace".into(), json!(event.metadata().target()));
                attributes
            },
        };
        // In one write: several processes can share the file.
        let line = format!("{}\n", record.json());
        if let Ok(mut writer) = self.0.lock() {
            let _ = writer.write_all(line.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tracing_subscriber::prelude::*;

    use super::*;

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_line_is_structured_correlated_and_free_of_known_secrets() {
        let buffer = Buffer::default();
        let subscriber = tracing_subscriber::registry().with(JsonLogs::new(buffer.clone()));
        tracing::subscriber::with_default(subscriber, || {
            let execution = "0195d5a0-0000-7000-8000-000000000000";
            let _span = tracing::info_span!("run", execution, node = "outer").entered();
            tracing::warn!(node = "S", count = 3, "token AKIAABCDEFGHIJKLMNOP refused");
        });
        let line: Value = serde_json::from_slice(&buffer.0.lock().unwrap()).unwrap();
        assert_eq!(line["traceId"], "0195d5a0000070008000000000000000");
        assert_eq!((&line["severityText"], &line["severityNumber"]), (&json!("WARN"), &json!(13)));
        assert_eq!(line["body"]["stringValue"], "token [REDACTED] refused");
        let attributes = line["attributes"].as_array().unwrap();
        assert!(attributes.contains(&json!({"key": "node", "value": {"stringValue": "S"}})));
        assert!(attributes.contains(&json!({"key": "count", "value": {"intValue": "3"}})));
    }
}
