// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! Sends the emails of the platform (`INFRA-012`): the links that let people answer a workflow, and
//! the alerts for its operators.

mod mailer;
mod sender;

pub use mailer::{Mailer, MailerConfig};
pub use sender::{Email, EmailSender, MailError, TemConfig, TemSender};
