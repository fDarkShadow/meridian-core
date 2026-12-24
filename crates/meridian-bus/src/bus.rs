// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::path::PathBuf;
use std::time::Duration;

use async_nats::jetstream::stream::{Config, RetentionPolicy};
use async_nats::jetstream::{self, message::PublishMessage};
use async_nats::ConnectOptions;
use futures::{Stream, StreamExt};
use meridian_engine::{CancelSignal, EngineError, Event, Message, ScheduleWindow};
use meridian_types::{ExecutionId, Secret, TenantId};
use serde_json::Value;
use thiserror::Error;
use tracing::warn;

pub type Result<T, E = BusError> = std::result::Result<T, E>;

/// JetStream drops a message id seen again within this window.
const DUPLICATE_WINDOW: Duration = Duration::from_secs(300);
/// Cancellations and events matter while they are fresh only.
const NOTIFICATION_AGE: Duration = Duration::from_secs(3600);

#[derive(Debug, Error)]
pub enum BusError {
    #[error("NATS error: {0}")]
    Nats(String),
    #[error(transparent)]
    Engine(#[from] EngineError),
}

impl BusError {
    pub(crate) fn nats(e: impl ToString) -> Self {
        Self::Nats(e.to_string())
    }
}

impl From<sqlx::Error> for BusError {
    fn from(e: sqlx::Error) -> Self {
        Self::Engine(e.into())
    }
}

#[derive(Debug)]
pub struct BusConfig {
    pub url: String,
    /// First token of every subject and stream, so that several deployments can share a server.
    pub prefix: String,
    pub login: Option<(String, Secret<String>)>,
    pub root_certificate: Option<PathBuf>,
    pub replicas: usize,
}

impl BusConfig {
    pub fn new(url: impl Into<String>, prefix: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            prefix: prefix.into(),
            login: None,
            root_certificate: None,
            replicas: 1,
        }
    }
}

#[derive(Clone)]
pub struct Bus {
    client: async_nats::Client,
    pub(crate) jetstream: jetstream::Context,
    pub(crate) prefix: String,
}

impl Bus {
    /// Connects and creates the streams that are missing.
    pub async fn connect(config: &BusConfig) -> Result<Self> {
        let mut options = ConnectOptions::new().name("meridian").retry_on_initial_connect();
        #[allow(clippy::disallowed_methods)]
        if let Some((user, password)) = &config.login {
            options = options.user_and_password(user.clone(), password.expose_secret().clone());
        }
        if let Some(path) = &config.root_certificate {
            options = options.add_root_certificates(path.clone()).require_tls(true);
        }
        let client = options.connect(&config.url).await.map_err(BusError::nats)?;
        let bus = Self {
            jetstream: jetstream::new(client.clone()),
            client,
            prefix: config.prefix.clone(),
        };
        bus.create_streams(config.replicas).await?;
        Ok(bus)
    }

    async fn create_streams(&self, replicas: usize) -> Result<()> {
        let dispatch = Config {
            name: self.dispatch_stream(),
            subjects: vec![self.subject("dispatch.>")],
            retention: RetentionPolicy::WorkQueue,
            duplicate_window: DUPLICATE_WINDOW,
            num_replicas: replicas,
            ..Config::default()
        };
        let notifications = Config {
            name: self.notifications_stream(),
            subjects: vec![self.subject("cancel.>"), self.subject("events.>")],
            max_age: NOTIFICATION_AGE,
            duplicate_window: DUPLICATE_WINDOW,
            num_replicas: replicas,
            ..Config::default()
        };
        let schedules = Config {
            name: self.schedules_stream(),
            subjects: vec![self.subject("schedules.>")],
            retention: RetentionPolicy::WorkQueue,
            max_age: NOTIFICATION_AGE,
            duplicate_window: DUPLICATE_WINDOW,
            num_replicas: replicas,
            ..Config::default()
        };
        for stream in [dispatch, notifications, schedules] {
            self.jetstream.create_or_update_stream(stream).await.map_err(BusError::nats)?;
        }
        Ok(())
    }

    pub(crate) fn dispatch_stream(&self) -> String {
        format!("{}-dispatch", self.prefix)
    }

    pub(crate) fn notifications_stream(&self) -> String {
        format!("{}-notifications", self.prefix)
    }

    pub(crate) fn schedules_stream(&self) -> String {
        format!("{}-schedules", self.prefix)
    }

    /// `LIFE-029`: announces a window as often as needed. The identity of the message makes
    /// the repetitions harmless.
    pub async fn announce(&self, window: ScheduleWindow) -> Result<()> {
        let message = Message::Schedule(window);
        let payload = serde_json::to_value(&message).map_err(BusError::nats)?;
        let ack = self.publish(&message.subject(), &window.message_id(), &payload).await?;
        ack.await.map_err(BusError::nats)?;
        Ok(())
    }

    pub(crate) fn subject(&self, suffix: &str) -> String {
        format!("{}.{suffix}", self.prefix)
    }

    pub(crate) async fn publish(
        &self,
        subject: &str,
        message_id: &str,
        payload: &Value,
    ) -> Result<jetstream::context::PublishAckFuture> {
        let message = PublishMessage::build()
            .message_id(message_id)
            .payload(payload.to_string().into_bytes().into());
        self.jetstream.send_publish(self.subject(subject), message).await.map_err(BusError::nats)
    }

    /// `LIFE-017`: one subscription covers every scope, from one execution to a whole tenant.
    /// Best effort: a worker that misses a signal has its result refused by the database.
    pub async fn cancellations(&self) -> Result<impl Stream<Item = CancelSignal> + Send + Unpin> {
        let messages = self.subscribe("cancel.>").await?;
        Ok(messages.filter_map(|message| {
            std::future::ready(match message {
                Message::Cancel(signal) => Some(signal),
                _ => None,
            })
        }))
    }

    /// Live events of one execution, or of the whole tenant. Nothing is kept or replayed
    /// (`OBS-007`).
    pub async fn events(
        &self,
        tenant: TenantId,
        execution: Option<ExecutionId>,
    ) -> Result<impl Stream<Item = Event> + Send + Unpin> {
        let execution = execution.map_or("*".to_string(), |id| id.to_string());
        let messages = self.subscribe(&format!("events.{tenant}.{execution}")).await?;
        Ok(messages.filter_map(|message| {
            std::future::ready(match message {
                Message::Event(event) => Some(event),
                _ => None,
            })
        }))
    }

    async fn subscribe(&self, suffix: &str) -> Result<impl Stream<Item = Message> + Send + Unpin> {
        let subscriber =
            self.client.subscribe(self.subject(suffix)).await.map_err(BusError::nats)?;
        self.client.flush().await.map_err(BusError::nats)?;
        Ok(subscriber.filter_map(|message| {
            std::future::ready(match serde_json::from_slice(&message.payload) {
                Ok(message) => Some(message),
                Err(_) => {
                    warn!(subject = %message.subject, "ignored a malformed message");
                    None
                }
            })
        }))
    }
}
