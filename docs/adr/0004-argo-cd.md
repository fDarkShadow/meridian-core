# 0004 — Argo CD drives GitOps

- **Status:** Accepted, 2026-12-23
- **Decided by:** Florian Schaal

## Context

`INFRA-001` and `INFRA-010` require a cluster that can be rebuilt from Git and tenants that are
onboarded by one commit, without naming a tool. Argo CD and Flux both qualify.

## Decision

Argo CD, with an app-of-apps for the platform and an `ApplicationSet` that turns each directory
under `infra/tenants/` into a tenant stack.

## Consequences

- Onboarding a tenant means committing one directory.
- Argo CD has a web interface and its own accounts, which must be secured like any other surface.
