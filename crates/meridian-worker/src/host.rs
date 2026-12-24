// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use futures::future::BoxFuture;
use futures::FutureExt;
use meridian_engine::Assignment;
use meridian_runtime::{Host, HttpError, HttpRequest, HttpResponse, LogLevel};
use tracing::{debug, error, info, warn};

/// The host side of one invocation.
pub(crate) struct NodeHost {
    execution: String,
    node: String,
    connection: Option<String>,
}

impl NodeHost {
    pub fn new(assignment: &Assignment) -> Self {
        Self {
            execution: assignment.key.execution_id.to_string(),
            node: assignment.key.node_id.clone(),
            connection: assignment.connection.clone(),
        }
    }
}

impl Host for NodeHost {
    fn log(&mut self, level: LogLevel, message: String) {
        let (execution, node) = (&self.execution, &self.node);
        match level {
            LogLevel::Debug => debug!(execution, node, "{message}"),
            LogLevel::Info => info!(execution, node, "{message}"),
            LogLevel::Warn => warn!(execution, node, "{message}"),
            LogLevel::Error => error!(execution, node, "{message}"),
        }
    }

    fn has_credential(&self) -> bool {
        self.connection.is_some()
    }

    fn send(&mut self, _request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, HttpError>> {
        async { Err(HttpError::Refused("this worker makes no outgoing call".into())) }.boxed()
    }
}
