// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::time::Duration;

use async_nats::jetstream::consumer::{pull, AckPolicy};
use async_nats::jetstream::{self, AckKind};
use futures::StreamExt;
use meridian_engine::{Dispatch, Message};
use tracing::warn;

use crate::{Bus, BusError, Result};

/// The queue shared by every worker.
pub struct Dispatches(pull::Stream);

impl Bus {
    /// `ack_wait` bounds the time a message stays with a silent worker (`LIFE-007`).
    pub async fn dispatches(&self, ack_wait: Duration, max_in_flight: usize) -> Result<Dispatches> {
        let config = pull::Config {
            durable_name: Some("workers".into()),
            ack_policy: AckPolicy::Explicit,
            ack_wait,
            // The number of deliveries is not a limit on retries: Postgres counts those.
            max_deliver: -1,
            max_ack_pending: -1,
            ..pull::Config::default()
        };
        let stream =
            self.jetstream.get_stream(self.dispatch_stream()).await.map_err(BusError::nats)?;
        let consumer = stream.create_consumer(config).await.map_err(BusError::nats)?;
        let messages = consumer
            .stream()
            .max_messages_per_batch(max_in_flight)
            .messages()
            .await
            .map_err(BusError::nats)?;
        Ok(Dispatches(messages))
    }
}

impl Dispatches {
    /// The next message, or `None` when the subscription ended.
    pub async fn next(&mut self) -> Option<Result<Delivery>> {
        loop {
            let message = match self.0.next().await? {
                Ok(message) => message,
                Err(e) => return Some(Err(BusError::nats(e))),
            };
            match serde_json::from_slice(&message.payload) {
                Ok(Message::Dispatch(dispatch)) => return Some(Ok(Delivery { dispatch, message })),
                _ => {
                    warn!(subject = %message.subject, "dropped a malformed dispatch");
                    if let Err(e) = message.ack_with(AckKind::Term).await {
                        warn!(error = %e, "could not drop it");
                    }
                }
            }
        }
    }
}

/// A dispatch to acknowledge after the result is in Postgres, never before (`LIFE-001`).
pub struct Delivery {
    pub dispatch: Dispatch,
    message: jetstream::Message,
}

impl Delivery {
    pub async fn ack(&self) -> Result<()> {
        self.message.ack().await.map_err(BusError::nats)
    }

    /// Asks for another delivery later.
    pub async fn retry(&self, after: Duration) -> Result<()> {
        self.message.ack_with(AckKind::Nak(Some(after))).await.map_err(BusError::nats)
    }

    /// Starts `ack_wait` again: the node is still running.
    pub async fn progress(&self) -> Result<()> {
        self.message.ack_with(AckKind::Progress).await.map_err(BusError::nats)
    }
}
