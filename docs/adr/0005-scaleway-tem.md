# 0005 — Scaleway TEM sends transactional email

- **Status:** Accepted, 2026-12-23
- **Decided by:** Florian Schaal

## Context

`INFRA-012` requires a third-party API for transactional email and gave Postmark, Resend and TEM
as examples.

## Decision

Scaleway Transactional Email, called over its HTTPS API. It is operated in France, like the rest
of the platform.

## Consequences

- The API sits behind an `EmailSender` interface, so another provider can replace it.
- The sending domain needs SPF, DKIM and DMARC records before the first email.
