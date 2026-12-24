// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::time::Duration;

use futures::future::BoxFuture;
use futures::FutureExt;
use meridian_types::Secret;
use serde_json::json;
use thiserror::Error;

const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Error)]
#[error("{0}")]
pub struct MailError(pub String);

/// The text can hold a link that is a right to answer: it has no `Debug`, and is never logged.
pub struct Email {
    pub to: String,
    pub subject: String,
    pub text: String,
}

/// Any provider that takes an email over HTTPS (ADR 0005).
pub trait EmailSender: Send + Sync {
    fn send<'a>(&'a self, email: &'a Email) -> BoxFuture<'a, Result<(), MailError>>;
}

#[derive(Debug)]
pub struct TemConfig {
    /// `https://api.scaleway.com/transactional-email/v1alpha1/regions/fr-par/emails`
    pub endpoint: String,
    pub project_id: String,
    pub secret_key: Secret<String>,
    /// An address of a domain that Scaleway has verified.
    pub from: String,
}

/// Scaleway Transactional Email.
pub struct TemSender {
    config: TemConfig,
    client: reqwest::Client,
}

impl TemSender {
    pub fn new(config: TemConfig) -> Result<Self, MailError> {
        let client = reqwest::Client::builder().timeout(TIMEOUT).build();
        Ok(Self { config, client: client.map_err(|e| MailError(e.to_string()))? })
    }
}

impl EmailSender for TemSender {
    fn send<'a>(&'a self, email: &'a Email) -> BoxFuture<'a, Result<(), MailError>> {
        async move {
            let body = json!({
                "from": {"email": self.config.from, "name": "Meridian"},
                "to": [{"email": email.to}],
                "subject": email.subject,
                "text": email.text,
                "project_id": self.config.project_id,
            });
            let request = self
                .client
                .post(&self.config.endpoint)
                .header("content-type", "application/json")
                .body(body.to_string());
            #[allow(clippy::disallowed_methods)]
            let request = request.header("x-auth-token", self.config.secret_key.expose_secret());
            let response = request.send().await.map_err(|e| MailError(e.to_string()))?;
            // The body of the answer could repeat the email.
            match response.status() {
                status if status.is_success() => Ok(()),
                status => Err(MailError(format!("the provider answered {status}"))),
            }
        }
        .boxed()
    }
}
