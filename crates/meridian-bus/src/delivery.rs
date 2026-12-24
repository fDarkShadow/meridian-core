// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::time::Duration;

use async_nats::jetstream::consumer::{pull, AckPolicy};
use async_nats::jetstream::{self, AckKind};
use futures::StreamExt;
use meridian_engine::{Dispatch, Event, Message, ScheduleWindow};
use time::OffsetDateTime;
use tracing::warn;

use crate::{Bus, BusError, Result};

/// Messages shared by the processes that read them.
pub struct Queue<T> {
    messages: pull::Stream,
    pick: fn(Message) -> Option<T>,
}

impl Bus {
    /// The nodes to run. `ack_wait` bounds the time a message stays with a silent worker
    /// (`LIFE-007`).
    pub async fn dispatches(
        &self,
        ack_wait: Duration,
        max_in_flight: usize,
    ) -> Result<Queue<Dispatch>> {
        let pick = |message| match message {
            Message::Dispatch(dispatch) => Some(dispatch),
            _ => None,
        };
        let stream = (self.dispatch_stream(), self.subject("dispatch.>"));
        self.queue(stream, "workers", ack_wait, max_in_flight, pick).await
    }

    /// The windows of the schedules that are due.
    pub async fn schedule_windows(&self, ack_wait: Duration) -> Result<Queue<ScheduleWindow>> {
        let pick = |message| match message {
            Message::Schedule(window) => Some(window),
            _ => None,
        };
        let stream = (self.schedules_stream(), self.subject("schedules.>"));
        self.queue(stream, "triggers", ack_wait, 100, pick).await
    }

    /// Every event, for one named reader that finds where it stopped (`OBS-006`).
    pub async fn event_log(&self, reader: &str, ack_wait: Duration) -> Result<Queue<Event>> {
        let pick = |message| match message {
            Message::Event(event) => Some(event),
            _ => None,
        };
        let stream = (self.notifications_stream(), self.subject("events.>"));
        self.queue(stream, reader, ack_wait, 100, pick).await
    }

    async fn queue<T>(
        &self,
        (stream, subjects): (String, String),
        name: &str,
        ack_wait: Duration,
        max_in_flight: usize,
        pick: fn(Message) -> Option<T>,
    ) -> Result<Queue<T>> {
        let config = pull::Config {
            durable_name: Some(name.into()),
            ack_policy: AckPolicy::Explicit,
            ack_wait,
            filter_subject: subjects,
            // The number of deliveries is not a limit on retries: Postgres counts those.
            max_deliver: -1,
            max_ack_pending: -1,
            ..pull::Config::default()
        };
        let stream = self.jetstream.get_stream(stream).await.map_err(BusError::nats)?;
        let consumer = stream.create_consumer(config).await.map_err(BusError::nats)?;
        let messages = consumer
            .stream()
            .max_messages_per_batch(max_in_flight)
            .messages()
            .await
            .map_err(BusError::nats)?;
        Ok(Queue { messages, pick })
    }
}

impl<T> Queue<T> {
    /// The next message, or `None` when the subscription ended.
    pub async fn next(&mut self) -> Option<Result<Delivery<T>>> {
        loop {
            let message = match self.messages.next().await? {
                Ok(message) => message,
                Err(e) => return Some(Err(BusError::nats(e))),
            };
            if let Some(item) = serde_json::from_slice(&message.payload).ok().and_then(self.pick) {
                return Some(Ok(Delivery { item, message }));
            }
            warn!(subject = %message.subject, "dropped a malformed message");
            if let Err(e) = message.ack_with(AckKind::Term).await {
                warn!(error = %e, "could not drop it");
            }
        }
    }
}

/// A message to acknowledge after its effect is in Postgres, never before (`LIFE-001`).
pub struct Delivery<T> {
    pub item: T,
    message: jetstream::Message,
}

impl<T> Delivery<T> {
    /// When the bus received the message.
    pub fn published(&self) -> OffsetDateTime {
        self.message.info().map_or_else(|_| OffsetDateTime::now_utc(), |info| info.published)
    }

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
