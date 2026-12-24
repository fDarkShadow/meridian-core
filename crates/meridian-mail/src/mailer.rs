// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::Arc;
use std::time::Duration;

use meridian_engine::{Engine, EngineError, Result};
use meridian_types::{ExecutionId, NodeRunKey, TenantId};
use sqlx::PgConnection;
use tokio::sync::watch;
use tracing::warn;
use uuid::Uuid;

use crate::{Email, EmailSender, MailError};

const BATCH: i64 = 100;

#[derive(Clone, Debug)]
pub struct MailerConfig {
    /// The page where people answer, such as `https://api.example.com/answer`.
    pub answer_url: String,
    /// Who hears about abnormal egress (`DET-001`).
    pub operators: Vec<String>,
}

/// Sends what is waiting in the database. An email can leave twice after a crash, and is never
/// forgotten.
#[derive(Clone)]
pub struct Mailer {
    engine: Engine,
    sender: Arc<dyn EmailSender>,
    config: MailerConfig,
}

#[derive(sqlx::FromRow)]
struct Pending {
    tenant_id: Uuid,
    execution_id: Uuid,
    node_id: String,
    iteration_index: i32,
    attempt: i32,
    recipient: String,
}

#[derive(sqlx::FromRow)]
struct Alert {
    tenant_id: Uuid,
    kind: String,
    host: String,
    period: time::OffsetDateTime,
    observed: i64,
    expected: i64,
}

impl Mailer {
    pub fn new(engine: Engine, sender: Arc<dyn EmailSender>, config: MailerConfig) -> Self {
        Self { engine, sender, config }
    }

    /// Returns how many emails left.
    pub async fn send_pending(&self) -> Result<usize> {
        let mut tx = self.engine.db().system().await?;
        let pending: Vec<Pending> = sqlx::query_as(
            "SELECT tenant_id, execution_id, node_id, iteration_index, attempt, recipient
             FROM emails WHERE status = 'pending' AND retry_at <= now()
             ORDER BY retry_at LIMIT $1",
        )
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        let alerts: Vec<Alert> = sqlx::query_as(
            "SELECT tenant_id, kind, host, period, observed, expected FROM egress_alerts
             WHERE emailed_at IS NULL AND created_at > now() - interval '1 day'
             ORDER BY created_at LIMIT $1",
        )
        .bind(if self.config.operators.is_empty() { 0 } else { BATCH })
        .fetch_all(&mut *tx)
        .await?;
        drop(tx);
        let mut sent = 0;
        for email in &pending {
            sent += usize::from(self.ask(email).await?);
        }
        for alert in &alerts {
            sent += self.warn_operators(alert).await?;
        }
        Ok(sent)
    }

    async fn ask(&self, email: &Pending) -> Result<bool> {
        let tenant = TenantId(email.tenant_id);
        let mut tx = self.engine.db().tenant(tenant).await?;
        // Another mailer has it, or has sent it.
        let locked = sqlx::query(
            "SELECT FROM emails WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3
               AND attempt = $4 AND recipient = $5 AND status = 'pending'
             FOR UPDATE SKIP LOCKED",
        );
        if bind(locked, email).fetch_optional(&mut *tx).await?.is_none() {
            return Ok(false);
        }
        let sent = match self.question(tenant, email).await? {
            Some(message) => match self.sender.send(&message).await {
                Ok(()) => {
                    finish(&mut tx, email, "sent", None).await?;
                    true
                }
                Err(e) => {
                    postpone(&mut tx, email, &e).await?;
                    false
                }
            },
            None => {
                finish(&mut tx, email, "failed", Some("nothing waits for an answer")).await?;
                false
            }
        };
        tx.commit().await?;
        Ok(sent)
    }

    #[allow(clippy::disallowed_methods)]
    async fn question(&self, tenant: TenantId, email: &Pending) -> Result<Option<Email>> {
        let key = NodeRunKey {
            execution_id: ExecutionId(email.execution_id),
            node_id: email.node_id.clone(),
            iteration_index: email.iteration_index.cast_unsigned(),
            attempt: email.attempt.cast_unsigned(),
        };
        let Some(token) = self.engine.signal_token(tenant, &key).await? else { return Ok(None) };
        let token = token.expose_secret();
        let Some(question) = self.engine.question(token).await? else { return Ok(None) };
        let until = question.wait_deadline;
        let text = format!(
            "{}\n\nAnswer here before {} {:02}:{:02} UTC:\n{}#{token}\n\nWhoever has this link can \
             answer: do not forward it.\n",
            question.message.as_deref().unwrap_or("A workflow waits for your answer."),
            until.date(),
            until.hour(),
            until.minute(),
            self.config.answer_url,
        );
        let subject = format!("Your answer is needed: {}", one_line(&question.workflow));
        Ok(Some(Email { to: email.recipient.clone(), subject, text }))
    }

    async fn warn_operators(&self, alert: &Alert) -> Result<usize> {
        let mut tx = self.engine.db().tenant(TenantId(alert.tenant_id)).await?;
        let claimed = sqlx::query(
            "UPDATE egress_alerts SET emailed_at = now()
             WHERE kind = $1 AND host = $2 AND period = $3 AND emailed_at IS NULL",
        )
        .bind(&alert.kind)
        .bind(&alert.host)
        .bind(alert.period)
        .execute(&mut *tx)
        .await?;
        if claimed.rows_affected() == 0 {
            return Ok(0);
        }
        let Alert { tenant_id, kind, host, observed, expected, .. } = alert;
        let to = if host.is_empty() { "all destinations" } else { host };
        let text = format!(
            "Tenant: {tenant_id}\nAlert: {kind}\nDestination: {to}\nObserved: {observed}\n\
             Usual: {expected}\n\nNothing was blocked. The audit log of the tenant has the details.\n"
        );
        for operator in &self.config.operators {
            let subject = format!("Abnormal egress: {kind}");
            let email = Email { to: operator.clone(), subject, text: text.clone() };
            if let Err(e) = self.sender.send(&email).await {
                warn!(error = %e, "could not send an alert");
                // The rollback leaves the alert for the next turn.
                return Ok(0);
            }
        }
        tx.commit().await?;
        Ok(self.config.operators.len())
    }

    /// Runs until `stop` is true.
    pub async fn run(&self, interval: Duration, mut stop: watch::Receiver<bool>) {
        while !*stop.borrow() {
            if let Err(e) = self.send_pending().await {
                warn!(error = %e, "the mailer failed");
            }
            tokio::select! {
                () = tokio::time::sleep(interval) => {}
                _ = stop.changed() => {}
            }
        }
    }
}

type Query<'q> = sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>;

fn bind<'q>(query: Query<'q>, email: &'q Pending) -> Query<'q> {
    query
        .bind(email.execution_id)
        .bind(&email.node_id)
        .bind(email.iteration_index)
        .bind(email.attempt)
        .bind(&email.recipient)
}

async fn finish(
    connection: &mut PgConnection,
    email: &Pending,
    status: &str,
    error: Option<&str>,
) -> Result<(), EngineError> {
    let update = sqlx::query(
        "UPDATE emails SET status = $6::email_status, error = $7
         WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3 AND attempt = $4
           AND recipient = $5",
    );
    bind(update, email).bind(status).bind(error).execute(connection).await?;
    Ok(())
}

/// Tries again for about a day, then gives up.
async fn postpone(
    connection: &mut PgConnection,
    email: &Pending,
    error: &MailError,
) -> Result<(), EngineError> {
    warn!(execution = %email.execution_id, %error, "could not send an email");
    let update = sqlx::query(
        "UPDATE emails SET retry_count = retry_count + 1, error = $6,
                retry_at = now() + least(interval '1 hour',
                                         interval '10 seconds' * 2 ^ least(retry_count, 12)),
                status = CASE WHEN retry_count >= 30 THEN 'failed'
                              ELSE 'pending' END::email_status
         WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3 AND attempt = $4
           AND recipient = $5",
    );
    bind(update, email).bind(error.to_string()).execute(connection).await?;
    Ok(())
}

fn one_line(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(150).collect()
}
