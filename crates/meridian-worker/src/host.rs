// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use futures::future::BoxFuture;
use futures::FutureExt;
use meridian_egress::{Egress, Session};
use meridian_engine::Assignment;
use meridian_runtime::{Host, HttpError, HttpRequest, HttpResponse, LogLevel};
use meridian_secrets::mask_secrets;
use tracing::{debug, error, info, warn};

/// The host side of one invocation.
pub(crate) struct NodeHost {
    execution: String,
    node: String,
    session: Session,
}

impl NodeHost {
    pub fn new(assignment: &Assignment, egress: &Egress) -> Self {
        Self {
            execution: assignment.key.execution_id.to_string(),
            node: assignment.key.node_id.clone(),
            session: egress.session(assignment.tenant_id, assignment.connection.clone()),
        }
    }
}

impl Host for NodeHost {
    fn log(&mut self, level: LogLevel, message: String) {
        let message = mask_secrets(&message);
        let (execution, node) = (&self.execution, &self.node);
        match level {
            LogLevel::Debug => debug!(execution, node, "{message}"),
            LogLevel::Info => info!(execution, node, "{message}"),
            LogLevel::Warn => warn!(execution, node, "{message}"),
            LogLevel::Error => error!(execution, node, "{message}"),
        }
    }

    fn has_credential(&self) -> bool {
        self.session.has_connection()
    }

    fn send(&mut self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, HttpError>> {
        self.session.send(request).boxed()
    }
}
