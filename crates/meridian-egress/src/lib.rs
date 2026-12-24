// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! The single way out of the platform (`INV-010`). A node describes a call; this crate decides
//! whether it leaves, attaches the credential and makes it.

mod address;
mod egress;
mod oauth;
mod usage;

pub use egress::{Egress, EgressConfig, Session};
pub use usage::{Detector, DetectorConfig};
