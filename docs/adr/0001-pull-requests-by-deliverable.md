# 0001 — Pull requests are grouped by roadmap deliverable

- **Status:** Accepted, 2026-12-23
- **Decided by:** Florian Schaal

## Context

The specification asked for one pull request per requirement. With about 140 requirements, that
means about 140 reviews, many of which cannot be understood alone: a lease column, the
reconciler that reads it and the test that proves it belong together.

## Decision

One pull request covers one deliverable of `spec/11-build-order.md`. Each requirement keeps its
own issue. The pull request lists every requirement it satisfies, with the verification method
used, and closes the matching issues.

## Consequences

- A review covers one coherent behaviour, tests included.
- A requirement that is only partly satisfied stays open, and the pull request says what is
  missing.
- Reverting a requirement alone can take a follow-up commit instead of a plain revert.
