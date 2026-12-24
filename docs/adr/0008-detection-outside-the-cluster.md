# 0008 — The alerts are correlated outside the cluster

- **Status:** Proposed, 2026-12-24
- **Concerns:** `DET-003`, `DET-004`

## Context

`DET-004` asks for a central SIEM without saying where. `DET-003` asks for a CrowdSec bouncer at the
ingress, and CrowdSec publishes none for the gateway of Cilium.

## Decision

- Wazuh runs on one machine outside the cluster, in another account of the provider. The cluster
  can add alerts to it and can neither read nor erase them.
- The bouncer is `kdwils/envoy-proxy-bouncer`, a community project under the MIT license, called by
  the gateway through the external authorization of the Gateway API.
- CrowdSec does not send the addresses of attackers to its publisher.

## Consequences

- An intruder who takes the cluster cannot erase the alerts already sent. The price is one more
  machine, installed by hand.
- The author of the bouncer does not call it ready for production. The gateway asks it before each
  request and refuses when nothing answers, so it runs twice. It can be removed without touching
  the rest.
- Without sharing, the platform does not receive the public list of known attackers either.
