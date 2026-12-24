// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::FutureExt;
use meridian_types::Secret;
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt};
use sha2::{Digest, Sha256};
use thiserror::Error;
use time::format_description::well_known::Rfc3339;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use crate::record::{to_otlp, Record, Severity};

const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Error)]
#[error("{0}")]
pub struct SinkError(String);

impl SinkError {
    fn new(e: impl ToString) -> Self {
        Self(e.to_string())
    }
}

/// `OBS-006`: a place to send records to. It returns once the batch is delivered: the caller
/// sends it again after an error, so a sink can see a record twice.
pub trait Sink: Send + Sync + 'static {
    /// Stable: the position of the export is kept under this name.
    fn name(&self) -> &str;
    fn export<'a>(&'a self, records: &'a [Record]) -> BoxFuture<'a, Result<(), SinkError>>;
}

/// One OTLP request per line.
pub struct FileSink {
    name: String,
    path: PathBuf,
}

impl FileSink {
    pub fn new(name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self { name: name.into(), path: path.into() }
    }
}

impl Sink for FileSink {
    fn name(&self) -> &str {
        &self.name
    }

    fn export<'a>(&'a self, records: &'a [Record]) -> BoxFuture<'a, Result<(), SinkError>> {
        async move {
            let mut options = tokio::fs::OpenOptions::new();
            let file = options.create(true).append(true).open(&self.path);
            let mut file = file.await.map_err(SinkError::new)?;
            let line = format!("{}\n", to_otlp(records));
            file.write_all(line.as_bytes()).await.map_err(SinkError::new)?;
            file.sync_data().await.map_err(SinkError::new)
        }
        .boxed()
    }
}

/// S3 and the like: one object per batch, by day.
pub struct ObjectSink {
    name: String,
    store: Arc<dyn ObjectStore>,
}

impl ObjectSink {
    pub fn new(name: impl Into<String>, store: Arc<dyn ObjectStore>) -> Self {
        Self { name: name.into(), store }
    }
}

impl Sink for ObjectSink {
    fn name(&self) -> &str {
        &self.name
    }

    fn export<'a>(&'a self, records: &'a [Record]) -> BoxFuture<'a, Result<(), SinkError>> {
        async move {
            let Some(first) = records.first() else { return Ok(()) };
            let body = format!("{}\n", to_otlp(records));
            // The name comes from the content: sending a batch again replaces it.
            let hash = hex::encode(Sha256::digest(&body));
            let (day, time) = (first.time.date(), first.time.unix_timestamp());
            let path = Path::from(format!("{day}/{time}-{}.jsonl", &hash[..16]));
            self.store.put(&path, body.into()).await.map_err(SinkError::new)?;
            Ok(())
        }
        .boxed()
    }
}

/// RFC 5424 messages over TCP, framed as in RFC 6587.
pub struct SyslogSink {
    name: String,
    address: String,
}

impl SyslogSink {
    pub fn new(name: impl Into<String>, address: impl Into<String>) -> Self {
        Self { name: name.into(), address: address.into() }
    }
}

fn syslog(record: &Record) -> String {
    let severity = match record.severity {
        Severity::Error => 3,
        Severity::Warn => 4,
        Severity::Info => 6,
        Severity::Debug => 7,
    };
    // Facility 13 is the audit log.
    let priority = 13 * 8 + severity;
    let time = record.time.format(&Rfc3339).unwrap_or_else(|_| "-".into());
    let message = format!("<{priority}>1 {time} - meridian - - - {}", record.json());
    format!("{} {message}", message.len())
}

impl Sink for SyslogSink {
    fn name(&self) -> &str {
        &self.name
    }

    fn export<'a>(&'a self, records: &'a [Record]) -> BoxFuture<'a, Result<(), SinkError>> {
        let send = async move {
            let mut stream = TcpStream::connect(&self.address).await.map_err(SinkError::new)?;
            let frames: String = records.iter().map(syslog).collect();
            stream.write_all(frames.as_bytes()).await.map_err(SinkError::new)?;
            stream.shutdown().await.map_err(SinkError::new)
        };
        async move {
            tokio::time::timeout(TIMEOUT, send).await.map_err(|_| SinkError::new("timeout"))?
        }
        .boxed()
    }
}

/// An OpenTelemetry collector, over HTTP with JSON.
pub struct OtlpSink {
    name: String,
    endpoint: String,
    authorization: Option<Secret<String>>,
    client: reqwest::Client,
}

impl OtlpSink {
    /// `endpoint` is the whole address, such as `https://collector:4318/v1/logs`.
    pub fn new(
        name: impl Into<String>,
        endpoint: impl Into<String>,
        authorization: Option<Secret<String>>,
    ) -> Result<Self, SinkError> {
        let client = reqwest::Client::builder().timeout(TIMEOUT).build().map_err(SinkError::new)?;
        Ok(Self { name: name.into(), endpoint: endpoint.into(), authorization, client })
    }
}

impl Sink for OtlpSink {
    fn name(&self) -> &str {
        &self.name
    }

    fn export<'a>(&'a self, records: &'a [Record]) -> BoxFuture<'a, Result<(), SinkError>> {
        async move {
            let mut request = self
                .client
                .post(&self.endpoint)
                .header("content-type", "application/json")
                .body(to_otlp(records).to_string());
            #[allow(clippy::disallowed_methods)]
            if let Some(authorization) = &self.authorization {
                request = request.header("authorization", authorization.expose_secret());
            }
            let response = request.send().await.map_err(SinkError::new)?;
            response.error_for_status().map_err(SinkError::new)?;
            Ok(())
        }
        .boxed()
    }
}
