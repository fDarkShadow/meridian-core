// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

/// `SEC-012`: a net under the type system, for a secret that a node copied into plain text.
#[allow(clippy::expect_used)]
static KNOWN_SECRETS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
          \b(?:AKIA|ASIA)[0-9A-Z]{16}\b                                  # AWS access key
        | \bgh[pousr]_[A-Za-z0-9]{36,}\b | \bgithub_pat_[A-Za-z0-9_]{50,}\b
        | \bxox[abeoprs]-[A-Za-z0-9-]{10,}                               # Slack
        | \b[rs]k_(?:live|test)_[A-Za-z0-9]{16,}\b                       # Stripe
        | \bsk-[A-Za-z0-9_-]{20,}                                        # Model providers
        | \bAIza[0-9A-Za-z_-]{35}                                        # Google
        | \bglpat-[A-Za-z0-9_-]{20,}                                     # GitLab
        | \beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,} # JWT
        | -----BEGIN\ [A-Z ]*PRIVATE\ KEY-----[^-]*(?:-----END\ [A-Z ]*PRIVATE\ KEY-----)?
        | \bAGE-SECRET-KEY-1[0-9A-Z]{40,}
        | (?i:\b(?:bearer|basic)\ [a-z0-9+/_.=-]{16,})
        ",
    )
    .expect("the pattern is valid")
});

pub fn contains_secret(text: &str) -> bool {
    KNOWN_SECRETS.is_match(text)
}

pub fn mask_secrets(text: &str) -> Cow<'_, str> {
    KNOWN_SECRETS.replace_all(text, "[REDACTED]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_patterns_are_masked_and_the_rest_is_kept() {
        let aws = format!("AKIA{}", "ABCDEFGH01234567");
        let github = format!("ghp_{}", "a".repeat(36));
        let jwt = format!("{0}.{0}.sIgNaTuRe-", "eyJhbGciOiJI");
        for secret in [&aws, &github, &jwt, "Bearer abcdefghijklmnop1234"] {
            assert_eq!(mask_secrets(&format!("key={secret} end")), "key=[REDACTED] end");
        }
        let pem = "-----BEGIN PRIVATE KEY-----\nMIIabc\n-----END PRIVATE KEY-----";
        assert_eq!(mask_secrets(pem), "[REDACTED]");
        let harmless = "order 42 for basic plan, bearer of news, sk-1";
        assert!(!contains_secret(harmless));
        assert_eq!(mask_secrets(harmless), harmless);
    }
}
