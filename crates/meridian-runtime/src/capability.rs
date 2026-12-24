// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// `PROTO-005`: what a manifest can ask for. A node that imports anything else does not load.
/// Every node can write log lines and ask whether it is cancelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Capability {
    /// Calls through the host, within the allowed destinations.
    Http,
    /// The WASI interfaces that the runtimes of some languages need. Clocks and random numbers
    /// work. There is no file, no variable and no network behind them.
    Wasi,
}

pub type Capabilities = BTreeSet<Capability>;
