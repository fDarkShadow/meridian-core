// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::Arc;

use base64::prelude::{Engine as _, BASE64_URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use meridian_ir::{PayloadSchema, SignalWait, ERROR_TIMEOUT};
use meridian_types::{Actor, NodeRunKey, NodeRunStatus, Secret, TenantId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use time::OffsetDateTime;

use crate::audit::AuditResult;
use crate::transition::{Run, Step, Transition};
use crate::{Engine, EngineError, Failure, Result};

const MIN_KEY_BYTES: usize = 32;

/// `LIFE-023`: the newest key signs, the older ones still verify. Drop a key to revoke the
/// tokens it signed.
#[derive(Clone, Debug)]
pub struct SignalKeys(Arc<[(String, Secret<Vec<u8>>)]>);

impl SignalKeys {
    /// Newest first.
    #[allow(clippy::disallowed_methods)]
    pub fn new(keys: Vec<(String, Secret<Vec<u8>>)>) -> Result<Self> {
        if keys.is_empty() {
            return Err(EngineError::Invalid("at least one signing key is needed".into()));
        }
        for (index, (id, key)) in keys.iter().enumerate() {
            if key.expose_secret().len() < MIN_KEY_BYTES {
                let problem = format!("signing key `{id}` is shorter than {MIN_KEY_BYTES} bytes");
                return Err(EngineError::Invalid(problem));
            }
            if keys[..index].iter().any(|(other, _)| other == id) {
                return Err(EngineError::Invalid(format!("signing key `{id}` is defined twice")));
            }
        }
        Ok(Self(keys.into()))
    }

    fn newest(&self) -> &str {
        &self.0[0].0
    }

    #[allow(clippy::disallowed_methods)]
    fn mac(&self, claims: &Claims) -> Result<Option<Hmac<Sha256>>> {
        let Some((_, key)) = self.0.iter().find(|(id, _)| *id == claims.key_id) else {
            return Ok(None);
        };
        let mut mac = Hmac::<Sha256>::new_from_slice(key.expose_secret())
            .map_err(|e| EngineError::Invalid(e.to_string()))?;
        mac.update(b"meridian.signal.v1\n");
        mac.update(&serde_json::to_vec(claims)?);
        Ok(Some(mac))
    }

    fn sign(&self, claims: &Claims) -> Result<Option<Secret<String>>> {
        let Some(mac) = self.mac(claims)? else { return Ok(None) };
        let body = BASE64_URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims)?);
        let signature = BASE64_URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        Ok(Some(Secret::new(format!("{body}.{signature}"))))
    }

    fn verify(&self, token: &str) -> Option<Claims> {
        let (body, signature) = token.split_once('.')?;
        let claims: Claims =
            serde_json::from_slice(&BASE64_URL_SAFE_NO_PAD.decode(body).ok()?).ok()?;
        let signature = BASE64_URL_SAFE_NO_PAD.decode(signature).ok()?;
        self.mac(&claims).ok()??.verify_slice(&signature).ok()?;
        Some(claims)
    }
}

/// `LIFE-019`. Everything here comes from the `signals` row (`LIFE-022`). The attempt is the
/// nonce: two visits of the same state never share a token.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claims {
    tenant_id: TenantId,
    #[serde(flatten)]
    key: NodeRunKey,
    expires_at_micros: i64,
    key_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signaled {
    Accepted,
    /// `LIFE-020`: already used, expired, or no longer awaited. Nothing happened.
    NotWaiting,
}

#[derive(Clone, Debug, PartialEq, Serialize, sqlx::FromRow)]
pub struct Question {
    pub workflow: String,
    pub message: Option<String>,
    pub expected_payload_shape: Value,
    #[serde(with = "time::serde::rfc3339")]
    pub wait_deadline: OffsetDateTime,
}

fn micros(at: OffsetDateTime) -> i64 {
    at.unix_timestamp() * 1_000_000 + i64::from(at.microsecond())
}

impl Engine {
    /// The token that unblocks a wait, or `None` when nothing waits there. Handing it out is
    /// handing out the right to answer: the caller has checked who asks.
    pub async fn signal_token(
        &self,
        tenant: TenantId,
        key: &NodeRunKey,
    ) -> Result<Option<Secret<String>>> {
        let mut tx = self.db.tenant(tenant).await?;
        let row: Option<(OffsetDateTime, String)> = sqlx::query_as(
            "SELECT wait_deadline, key_id FROM signals
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3 AND attempt = $4
               AND status = 'waiting' AND wait_deadline > now()",
        )
        .bind(key.execution_id.0)
        .bind(&key.node_id)
        .bind(key.iteration_index.cast_signed())
        .bind(key.attempt.cast_signed())
        .fetch_optional(&mut *tx)
        .await?;
        let Some((deadline, key_id)) = row else { return Ok(None) };
        self.config.signal_keys.sign(&Claims {
            tenant_id: tenant,
            key: key.clone(),
            expires_at_micros: micros(deadline),
            key_id,
        })
    }

    /// What the holder of a token has to answer, or `None` when nothing waits any more.
    pub async fn question(&self, token: &str) -> Result<Option<Question>> {
        let claims = self.claims(token)?;
        let mut tx = self.db.tenant(claims.tenant_id).await?;
        let key = &claims.key;
        let question: Option<Question> = sqlx::query_as(
            "SELECT s.message, s.expected_payload_shape, s.wait_deadline, w.name AS workflow
             FROM signals s
             JOIN executions e ON e.tenant_id = s.tenant_id AND e.id = s.execution_id
             JOIN workflows w ON w.tenant_id = e.tenant_id AND w.id = e.workflow_id
             WHERE s.execution_id = $1 AND s.node_id = $2 AND s.iteration_index = $3
               AND s.attempt = $4 AND s.key_id = $5
               AND s.status = 'waiting' AND s.wait_deadline > now() AND e.status = 'running'",
        )
        .bind(key.execution_id.0)
        .bind(&key.node_id)
        .bind(key.iteration_index.cast_signed())
        .bind(key.attempt.cast_signed())
        .bind(&claims.key_id)
        .fetch_optional(&mut *tx)
        .await?;
        Ok(question.filter(|q| micros(q.wait_deadline) == claims.expires_at_micros))
    }

    fn claims(&self, token: &str) -> Result<Claims> {
        let claims = self.config.signal_keys.verify(token);
        claims.ok_or_else(|| EngineError::Invalid("invalid signal token".into()))
    }

    /// Unblocks the wait that `token` designates. A payload of the wrong shape is refused without
    /// consuming the token.
    pub async fn signal(&self, token: &str, payload: Value) -> Result<Signaled> {
        let claims = self.claims(token)?;
        let mut tx = self.db.tenant(claims.tenant_id).await?;
        let key = &claims.key;
        let Some(mut transition) =
            self.lock_running(&mut tx, claims.tenant_id, key.execution_id).await?
        else {
            return Ok(Signaled::NotWaiting);
        };
        let row: Option<(OffsetDateTime, String, Value)> = sqlx::query_as(
            "SELECT wait_deadline, key_id, expected_payload_shape FROM signals
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3 AND attempt = $4
               AND status = 'waiting' AND wait_deadline > now()",
        )
        .bind(key.execution_id.0)
        .bind(&key.node_id)
        .bind(key.iteration_index.cast_signed())
        .bind(key.attempt.cast_signed())
        .fetch_optional(&mut *transition.connection)
        .await?;
        let Some((deadline, key_id, shape)) = row else { return Ok(Signaled::NotWaiting) };
        if transition.execution.cancel_requested
            || micros(deadline) != claims.expires_at_micros
            || key_id != claims.key_id
        {
            return Ok(Signaled::NotWaiting);
        }
        PayloadSchema::new(&shape)
            .and_then(|shape| shape.validate(&payload))
            .map_err(|e| EngineError::Invalid(e.to_string()))?;

        let Some(run) = transition.consume_signal(key, "signaled").await? else {
            return Ok(Signaled::NotWaiting);
        };
        transition.push(Step::Completed { run, result: payload });
        transition.run().await?;
        let holder = Actor::System("signal-token");
        transition.audit(&holder, "execution:signal", AuditResult::Success, None).await?;
        tx.commit().await?;
        Ok(Signaled::Accepted)
    }

    /// `LIFE-021`: an exceeded deadline is a timeout, which `Catch` can route.
    pub(crate) async fn expire_signal(&self, tenant: TenantId, key: &NodeRunKey) -> Result<bool> {
        let mut tx = self.db.tenant(tenant).await?;
        let Some(mut transition) = self.lock_running(&mut tx, tenant, key.execution_id).await?
        else {
            return Ok(false);
        };
        let Some(run) = transition.consume_signal(key, "expired").await? else {
            return Ok(false);
        };
        let failure = Failure::new(ERROR_TIMEOUT, "no signal came before the deadline");
        transition.push(Step::Failed { run, failure });
        transition.run().await?;
        tx.commit().await?;
        Ok(true)
    }
}

impl Transition<'_> {
    pub(crate) async fn wait_for_signal(&mut self, run: &Run, wait: &SignalWait) -> Result<()> {
        self.insert(run, None).await?;
        let key = run
            .key(self.execution.id)
            .ok_or_else(|| EngineError::Corrupt(format!("`{}` has no row", run.node)))?;
        sqlx::query(
            "INSERT INTO signals (tenant_id, execution_id, node_id, iteration_index, attempt,
                                  wait_deadline, key_id, expected_payload_shape, message)
             VALUES ($1, $2, $3, $4, $5, now() + make_interval(secs => $6), $7, $8, $9)",
        )
        .bind(self.execution.tenant_id.0)
        .bind(key.execution_id.0)
        .bind(&key.node_id)
        .bind(key.iteration_index.cast_signed())
        .bind(key.attempt.cast_signed())
        .bind(f64::from(wait.timeout_seconds))
        .bind(self.engine.config.signal_keys.newest())
        .bind(&wait.payload_shape)
        .bind(&wait.message)
        .execute(&mut *self.connection)
        .await?;
        if !wait.notify.is_empty() {
            sqlx::query(
                "INSERT INTO emails (tenant_id, execution_id, node_id, iteration_index, attempt,
                                     recipient)
                 SELECT $1, $2, $3, $4, $5, unnest($6::text[])",
            )
            .bind(self.execution.tenant_id.0)
            .bind(key.execution_id.0)
            .bind(&key.node_id)
            .bind(key.iteration_index.cast_signed())
            .bind(key.attempt.cast_signed())
            .bind(&wait.notify)
            .execute(&mut *self.connection)
            .await?;
        }
        self.emit_node("node.waiting", &key).await
    }

    /// `LIFE-020`: the compare-and-swap that elects the one signal, or the timeout.
    async fn consume_signal(
        &mut self,
        key: &NodeRunKey,
        status: &'static str,
    ) -> Result<Option<Run>> {
        let updated = sqlx::query(
            "UPDATE signals SET status = $5::signal_status
             WHERE execution_id = $1 AND node_id = $2 AND iteration_index = $3 AND attempt = $4
               AND status = 'waiting'",
        )
        .bind(key.execution_id.0)
        .bind(&key.node_id)
        .bind(key.iteration_index.cast_signed())
        .bind(key.attempt.cast_signed())
        .bind(status)
        .execute(&mut *self.connection)
        .await?;
        if updated.rows_affected() == 0 {
            return Ok(None);
        }
        match self.load_run(key).await? {
            Some((run, NodeRunStatus::Pending, _)) => Ok(Some(run)),
            _ => Err(EngineError::Corrupt(format!("{key} waits for a signal but is not pending"))),
        }
    }
}
