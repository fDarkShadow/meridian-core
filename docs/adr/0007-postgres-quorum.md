# 0007 — A commit waits for one of the two Postgres replicas

- **Status:** Proposed, 2026-12-24
- **Amends:** `INFRA-003`

## Context

`INFRA-003` asks for "3 synchronous replicas". Read literally, each commit waits for every
replica, and the loss of one node stops all the writes of the platform until it is back.

## Decision

Postgres has three instances, on three nodes. A commit is acknowledged once it is on the primary
and on **one** of the two replicas (`synchronous: any 1`, `dataDurability: required`).

## Consequences

- Losing one node loses no data and stops nothing.
- Losing the primary and the replica that had the last commits, at the same moment, loses those
  commits. Two nodes in an anti-affinity group should not fail together.
- When two nodes are down, the writes stop instead of continuing without a copy.
- Waiting for both replicas is one number to change in `infra/engine/postgres.yaml`.
