// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stop {
    #[default]
    No,
    /// `LIFE-014`: the node is told, and stops where it is safe.
    Cooperative,
    /// `LIFE-015`: the node stops now, wherever it is.
    Hard,
}

/// The side that asks a node to stop.
#[derive(Clone, Debug)]
pub struct Interrupter(watch::Sender<Stop>);

/// The side that listens.
#[derive(Clone, Debug)]
pub struct Interrupt(watch::Receiver<Stop>);

impl Interrupter {
    pub fn new() -> (Self, Interrupt) {
        let (sender, receiver) = watch::channel(Stop::No);
        (Self(sender), Interrupt(receiver))
    }

    /// A hard stop is never downgraded.
    pub fn stop(&self, stop: Stop) {
        self.0.send_if_modified(|current| {
            let stronger = stop > *current;
            *current = stop.max(*current);
            stronger
        });
    }
}

impl Interrupt {
    pub fn get(&self) -> Stop {
        *self.0.borrow()
    }

    /// Returns when a hard stop is asked, or never.
    pub async fn hard(&mut self) {
        if self.0.wait_for(|stop| *stop == Stop::Hard).await.is_err() {
            std::future::pending().await
        }
    }
}
