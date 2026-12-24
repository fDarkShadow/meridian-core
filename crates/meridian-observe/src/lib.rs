// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! What leaves the platform to be observed. Every event has one shape, the OpenTelemetry log
//! record, and any number of sinks (`OBS-005`, `OBS-006`).

mod exporter;
mod logs;
mod record;
mod sink;

pub use exporter::Exporter;
pub use logs::JsonLogs;
pub use record::{to_otlp, Record, Severity};
pub use sink::{FileSink, ObjectSink, OtlpSink, Sink, SinkError, SyslogSink};
