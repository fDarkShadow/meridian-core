// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! NATS JetStream: it announces facts that Postgres already holds, and nothing reads it to learn
//! the truth (`INV-002`).

mod bus;
mod delivery;
mod relay;

pub use bus::{Bus, BusConfig, BusError, Result};
pub use delivery::{Delivery, Dispatches};
pub use relay::Relay;
