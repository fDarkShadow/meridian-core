# Traceability

Each requirement, its state, and how it was verified (`spec/CONVENTIONS.md`). The pull request that
changes a state changes this file, and `scripts/check-traceability.py` checks in the CI that no
requirement is missing and that the tests and the files named here exist.

- **Done**: the verification that the requirement asks for was made, and it passed.
- **Partial**: a part is missing or was not verified. The last words say which one.
- **Not started**: nothing exists.

| | Requirements |
|---|---|
| Done | 119 |
| Partial | 21 |
| Not started | 1 |

Most of what is partial has one cause: **nothing has run on a real cluster yet**. The manifests are
valid against their schemas and their parts were tried one by one.

`LIC-007`: GitHub does not let an author approve their own pull request. As long as the project has
one maintainer, that person reads the pull request and merges it as administrator, which the
requirement forbids. It takes a second reviewer, or an amendment of the requirement.

## Invariants

| ID | Requirement | State | Verification |
|---|---|---|---|
| INV-001 | Durable / best-effort boundary | Done | Inspection: state, audit, timers and leases are written in transactions (`crates/meridian-engine`); dispatch, live events and logs go through NATS or the standard output, and the reconciler finds what they lose |
| INV-002 | Postgres is the only source of truth | Done | Test: `an_outage_of_the_bus_loses_nothing`; Inspection: every receiver checks Postgres |
| INV-003 | Durability at node boundaries | Done | Test: `an_execution_survives_the_death_of_every_process` kills the real processes in the middle of a node |
| INV-004 | Mandatory internal idempotence | Done | Test: `a_message_delivered_twice_runs_once`, `an_execution_survives_the_death_of_every_process` |
| INV-005 | At-least-once delivery with a reception guard | Done | Test: `a_message_delivered_twice_runs_once`, `a_message_comes_back_until_it_is_acknowledged`, `an_execution_survives_the_death_of_every_process` |
| INV-006 | Closed set of control primitives | Done | Test: `control_primitives_are_a_closed_set`, `a_macro_cannot_smuggle_a_primitive` |
| INV-007 | Secret is a taint-tracked type | Done | Test: compile-fail doctest on `Secret<T>`, and `an_execution_survives_the_death_of_every_process` finds no secret in the logs nor in the audit; Inspection: a lint forbids reading a secret without saying so |
| INV-008 | Guaranteed termination | Done | Test: `failures_of_a_node_become_errors_of_its_state`, `a_map_item_times_out_alone`, `an_execution_survives_the_death_of_every_process` |
| INV-009 | No bypass | Done | Test: `every_route_is_closed_by_default`; Inspection: the MCP server only holds an HTTP client of the same routes |
| INV-010 | Host-mediated egress | Done | Test: `a_call_outside_of_the_scope_does_not_leave`, `a_node_gets_only_what_its_manifest_declares` |
| INV-011 | No automatic compensation | Done | Test: nothing starts after a kill or a cancellation |

## Execution model

| ID | Requirement | State | Verification |
|---|---|---|---|
| EXE-001 | Core implements ASL-equivalent state machine semantics | Done | Test: `a_workflow_runs_to_its_output` |
| EXE-002 | State-machine semantics MUST NOT leak into the GUI | Partial | Inspection: `/v1` only takes definitions; there is no GUI to inspect yet |
| EXE-003 | Closed set of state types | Done | Test: `control_primitives_are_a_closed_set` |
| EXE-004 | Retry/Catch/Timeout are modifiers, not states | Done | Test: `retry_then_catch` |
| EXE-005 | Field-shaping at the state boundary, not per-field edges | Done | Test: field-shaping unit tests of `meridian-ir` |
| EXE-006 | Explicit output schema per node | Done | Test: an output that breaks the declared schema fails the state |
| EXE-007 | Sandboxed, non-Turing-complete expression language | Done | Test: `expressions_are_checked_in_context` |
| EXE-008 | Authoring format compiles to a normalized, content-addressed IR | Done | Test: `yaml_and_json_compile_to_the_same_hash` |
| EXE-009 | YAML footguns MUST be rejected at parse time | Done | Test: anchors, tags, duplicate keys and ambiguous scalars are refused |
| EXE-010 | Item/data model owned by the core | Done | Test: `lineage_pairs_a_run_with_its_item` |

## Data model

| ID | Requirement | State | Verification |
|---|---|---|---|
| DAT-001 | Composite tenant FK and RLS on every tenant-scoped table | Done | Test: `db/tests/dat_001_rls_isolation.sql`, and `db/tests/dat_001_schema_guard.sql` that fails when a table has no RLS |
| DAT-002 | `node_runs` reserved columns | Done | Test: `db/tests/dat_reserved_columns.sql` |
| DAT-003 | `node_runs.status` enum is frozen for v1 | Done | Test: `db/tests/dat_state_constraints.sql` |
| DAT-004 | `input_ref`/`output_ref` are references, never inline blobs | Done | Test: the `object_ref` domain refuses inline content |
| DAT-005 | `executions` reserved columns | Done | Test: `db/tests/dat_reserved_columns.sql` |
| DAT-006 | `map_state` reserved columns | Done | Test: `db/tests/dat_reserved_columns.sql` |
| DAT-007 | `connections` reserved columns | Done | Test: `db/tests/dat_reserved_columns.sql` |
| DAT-008 | `audit_log` is append-only and hash-chained | Done | Test: `db/tests/dat_008_audit_chain.sql` |
| DAT-009 | `outbox` bridges Postgres to NATS | Done | Test: `db/tests/dat_reserved_columns.sql` |
| DAT-010 | `signals` never stores the HITL token | Done | Test: `db/tests/dat_state_constraints.sql` |
| DAT-011 | `retention_class` is present on every flow from v1 | Done | Test: `db/tests/dat_reserved_columns.sql` |
| DAT-012 | `Secret<T>` is a base type, not an add-on | Done | Test: `Secret<T>` has no serialization, so it cannot be stored |
| DAT-013 | Content-addressed IR and WASM modules | Done | Test: `a_resource_is_pinned_to_its_hash` |

## Node protocol

| ID | Requirement | State | Verification |
|---|---|---|---|
| PROTO-001 | A node is an in-process WASM module | Done | Test: `a_workflow_runs_from_end_to_end` |
| PROTO-002 | Standard WIT / Component Model interface | Done | Inspection: `wit/node.wit` |
| PROTO-003 | Host-mediated I/O (no direct network access) | Done | Test: `a_node_calls_a_provider_with_a_credential_it_never_sees` |
| PROTO-004 | Egress refusal outside credential scope | Done | Test: `a_call_outside_of_the_scope_does_not_leave` |
| PROTO-005 | Zero ambient authority via granular WASI capabilities | Done | Test: `a_node_gets_only_what_its_manifest_declares` |
| PROTO-006 | Epoch-based interruption for runaway modules | Done | Test: `an_infinite_loop_is_interrupted_at_its_timeout`, `a_hard_stop_interrupts_code_and_host_calls` |
| PROTO-007 | Per-instance memory limits and single-invocation isolation | Done | Test: `a_crash_stays_in_its_instance` |
| PROTO-008 | Ordered resource cleanup on every exit path | Done | Test: every test of the runtime checks that the host side is closed when the outcome is known |
| PROTO-009 | No OS-level zombies; orphans are resolved logically | Done | Inspection: no code looks at an OS process; `an_expired_lease_is_reclaimed_once` covers orphans |
| PROTO-010 | Node holds only an opaque credential handle | Done | Inspection: the `credential` resource has no operation |

## Secrets and security

| ID | Requirement | State | Verification |
|---|---|---|---|
| SEC-001 | The engine manipulates references only | Done | Test: `no_table_holds_the_secret` |
| SEC-002 | `SecretProvider` interface | Done | Inspection: `SecretProvider` is the only way to resolve a reference |
| SEC-003 | Default backend uses envelope encryption | Done | Test: `the_master_key_rotates_without_encrypting_the_secrets_again`, `a_ciphertext_moved_elsewhere_does_not_open`; Inspection: the key-encryption keys come from a mounted file (ADR 0006) |
| SEC-004 | Vault/OpenBao as an optional backend | Not started | Optional. It fits behind the `SecretProvider` trait |
| SEC-005 | SOPS + age is for platform secrets only, never tenant secrets | Partial | Test: `infra/scripts/validate.sh` encrypts, decrypts and builds with SOPS, age and KSOPS; to check in Argo CD |
| SEC-006 | `Secret<T>` renders `[REDACTED]` | Done | Test: `Display` and `Debug` give `[REDACTED]` |
| SEC-007 | `Secret<T>` unwraps only via the host I/O capability | Done | Test: Clippy refuses `expose_secret` without an explicit exception |
| SEC-008 | Taint is contagious | Done | Test: `taint_propagates_to_derived_values` |
| SEC-009 | Schema-directed redaction for sensitive business fields | Done | Test: `a_sensitive_field_is_masked_for_most_readers` |
| SEC-010 | Full payload capture is opt-in, per-tenant | Done | Test: `the_data_of_a_node_is_exported_only_when_the_tenant_asks` |
| SEC-011 | `egress_scope` is per-credential, present from v1 | Done | Test: `a_call_outside_of_the_scope_does_not_leave` |
| SEC-012 | Output-scanning regex as defense-in-depth | Done | Test: the worker masks known patterns in log lines and errors |
| SEC-013 | Host owns the OAuth refresh flow | Done | Test: `the_host_refreshes_the_token_once_for_everyone` |

## Observability

| ID | Requirement | State | Verification |
|---|---|---|---|
| OBS-001 | Audit log is append-only, hash-chained, attributed | Done | Test: update, delete and truncate of `audit_log` are refused |
| OBS-002 | Hash chain is computed at DB write time | Done | Test: a trigger computes the chain, and `audit_first_broken_seq()` finds a forged row |
| OBS-003 | Audit entry is written in the same transaction as the audited action | Done | Test: a rolled back transition leaves no audit entry |
| OBS-004 | Outbox pattern; no dual-write via a NATS subscriber | Done | Test: `an_outage_of_the_bus_loses_nothing`, `a_message_published_twice_is_delivered_once` |
| OBS-005 | Application logs are best-effort, OpenTelemetry-shaped | Done | Test: `a_line_is_structured_correlated_and_free_of_known_secrets`; Inspection: no log write takes part in a transaction |
| OBS-006 | Pluggable export sinks behind a common interface | Done | Test: `every_sink_gets_the_same_records`, `a_sink_that_was_down_misses_nothing` |
| OBS-007 | Websocket is live-tail only, not a retention sink | Done | Test: `live_events_reach_a_websocket`; Inspection: the route only reads the bus |
| OBS-008 | DAG/execution visualization is derivable via SQL in v1 | Done | Demonstration: `/executions`, `/runs`, `/payloads`, `/definitions` and `/audit` are plain SQL queries, and `/events` is the live part |
| OBS-009 | `retention_class` governs retention per flow | Done | Test: `old_data_is_purged_and_the_history_stays`, `the_data_of_an_execution_is_erased_on_request` |

## Durability and lifecycle

| ID | Requirement | State | Verification |
|---|---|---|---|
| LIFE-001 | Persist-then-ack; resume never re-runs | Done | Test: `another_worker_takes_over_from_a_dead_one` |
| LIFE-002 | `running` is a lease, not a status | Done | Test: `an_expired_lease_is_reclaimed_once` |
| LIFE-003 | Reconciler reads Postgres exclusively | Done | Inspection: the reconciler depends on Postgres only |
| LIFE-004 | Lease reclamation uses compare-and-swap | Done | Test: `an_expired_lease_is_reclaimed_once`, two reconcilers racing |
| LIFE-005 | One reconciler sweep serves three purposes | Done | Test: `crates/meridian-engine/tests/lifecycle.rs` |
| LIFE-006 | Heartbeat is optional; the schema supports it either way | Done | Test: `a_heartbeat_keeps_the_lease` |
| LIFE-007 | Three independent termination bounds | Done | Test: `failures_of_a_node_become_errors_of_its_state` for the node timeout, `a_message_comes_back_until_it_is_acknowledged` for the ack-wait, and the TTL in the tests of the reconciler |
| LIFE-008 | Exceeded TTL is a kill with `motif=ttl_exceeded` | Done | Test: `an_exceeded_ttl_is_a_kill` |
| LIFE-009 | One durable node-run per Map item | Done | Test: `a_map_runs_and_retries_each_item_on_its_own` |
| LIFE-010 | Map concurrency is bounded by a semaphore enforced at dispatch | Done | Test: `a_map_item_times_out_alone` |
| LIFE-011 | Map v1 has an explicit item-count bound | Done | Test: `a_map_refuses_too_many_items` |
| LIFE-012 | Fan-in completion is decided by CAS on `map_state.fan_in_status` | Done | Test: `a_missed_fan_in_is_completed_by_the_reconciler` |
| LIFE-013 | Default Parallel failure policy is "collect" | Done | Test: `a_parallel_waits_for_every_branch_before_failing` |
| LIFE-014 | Cooperative cancellation stops at safe node boundaries | Done | Test: `a_node_is_cancelled_or_killed_while_it_runs` |
| LIFE-015 | Hard interruption uses epoch-interruption and yields `interrupted` | Done | Test: `a_hard_stop_interrupts_code_and_host_calls` |
| LIFE-016 | Operator kill is audited, RBAC-gated, and terminal-non-retryable | Done | Test: `a_refused_kill_is_audited_and_changes_nothing` |
| LIFE-017 | Kill is hierarchical via scoped NATS subject | Done | Test: `cancellations_and_events_are_broadcast` |
| LIFE-018 | No automatic compensation on cancellation or kill | Done | Test: `a_kill_is_terminal_audited_and_not_retried` |
| LIFE-019 | HITL authorization is an HMAC-signed, presigned-style token | Done | Test: `a_token_opens_one_wait_only` |
| LIFE-020 | Signal consumption is idempotent, single-use | Done | Test: `a_signal_is_consumed_once_and_its_payload_is_shaped`, two concurrent answers |
| LIFE-021 | Signal deadline expiry routes to `Catch` | Done | Test: `an_expired_wait_goes_to_catch` |
| LIFE-022 | Zero secret storage; signature is recomputed | Done | Test: the token is recomputed from the row; Inspection: no token column |
| LIFE-023 | Signing key is rotatable via `key_id` | Done | Test: `keys_rotate_without_breaking_the_tokens_in_flight` |
| LIFE-024 | V1 is single-signal, single-waiter | Done | Inspection: one row per wait, no `signal_group` |
| LIFE-025 | HITL payload passes through field-shaping | Done | Test: `a_signal_is_consumed_once_and_its_payload_is_shaped` |
| LIFE-026 | Persist before acking the caller | Done | Test: `an_event_is_stored_before_the_answer_and_starts_later`, `an_event_that_cannot_be_stored_is_not_accepted` |
| LIFE-027 | Webhook deduplication | Done | Test: `a_repeated_delivery_counts_once` |
| LIFE-028 | Replay creates a new linked run, never mutates history | Done | Test: `an_execution_is_replayed_whole_or_from_a_state`, `only_the_items_that_failed_run_again` |
| LIFE-029 | Scheduler is a decoupled, stateless-trigger component | Done | Test: `a_window_fires_once_with_two_schedulers` |

## Infrastructure

| ID | Requirement | State | Verification |
|---|---|---|---|
| INFRA-001 | Portability by reproducibility, not a stretched cluster | Partial | Inspection: everything is in Git except the machines and the data; a rebuild remains to be demonstrated |
| INFRA-002 | Self-managed control plane with 3-node etcd HA | Partial | Inspection: `infra/cluster/kubeadm.yaml`, three control-plane nodes with etcd; to check on the cluster |
| INFRA-003 | Postgres via CloudNativePG, 3 synchronous replicas, hard anti-affinity | Partial | Inspection: `infra/engine/postgres.yaml`, where a commit waits for one of the two replicas (ADR 0007, to accept); to check on the cluster |
| INFRA-004 | WAL archived off-cluster with PITR | Partial | Inspection: `ObjectStore` and `ScheduledBackup` at another provider; a restore remains to be demonstrated |
| INFRA-005 | WASM workloads isolated via taint and nodeAffinity | Partial | Inspection: taint, toleration and required affinity of the workers; to check on the cluster |
| INFRA-006 | QoS classes protect the source of truth on shared nodes | Partial | Inspection: Postgres and etcd are Guaranteed, the workers are Burstable, the kubelet has its reserve; to check on the cluster |
| INFRA-007 | Cilium with WireGuard enabled cluster-wide | Partial | Inspection: `infra/platform/cilium/values.yaml`; to check on the cluster |
| INFRA-008 | Gateway API only, no legacy Ingress | Partial | Inspection: `Gateway`, `ListenerSet` and `HTTPRoute`, no `Ingress`; to check on the cluster |
| INFRA-009 | Deny-all NetworkPolicies by default | Partial | Inspection: `default-deny.yaml` and `infra/engine/network.yaml`; to check on the cluster |
| INFRA-010 | Tenant hard isolation provisions a complete namespaced stack via GitOps | Partial | Test: `infra/scripts/validate.sh` generates a tenant and builds its whole stack; to demonstrate on a cluster |
| INFRA-011 | Continuous WAL streaming for minutes-scale RPO, backups off-cluster | Partial | Test: `a_lost_object_is_found`; Inspection: `infra/BACKUPS.md` and `infra/engine/mirror.yaml`; a restore drill has to measure the real RPO and RTO |
| INFRA-012 | Transactional email via a third-party SMTP API, not an on-cluster mail server | Done | Test: `people_receive_a_link_that_answers`, `an_email_waits_for_the_provider_but_not_for_a_dead_question`, `the_operators_hear_once_about_an_alert`; Inspection: no mail server in the manifests |
| INFRA-013 | Minimum viable topology and additive growth | Partial | Inspection: the anti-affinities need three nodes, and the growth in `infra/README.md` only adds nodes |
| INFRA-014 | Tenant quiesce/migration job reuses hierarchical kill | Done | Test: `a_frozen_tenant_moves_to_another_engine`, `a_move_forgets_no_table`, `db/tests/infra_014_freeze_and_move.sql` |

## Detection

| ID | Requirement | State | Verification |
|---|---|---|---|
| DET-001 | Egress mediation choke point is instrumented for per-tenant anomaly detection | Done | Test: `every_call_is_counted`, `a_burst_is_found_for_the_tenant_that_makes_it` |
| DET-002 | Kernel-level runtime detection via Tetragon | Partial | Inspection: `infra/platform/security/policies.yaml`, valid against the schema of Tetragon 1.8.0; the demonstration needs a real node |
| DET-003 | CrowdSec at the edge with real source IPs | Partial | Test: `infra/scripts/test-detection.sh` bans the attackers in the real CrowdSec, `a_caller_cannot_choose_its_address`; Inspection: PROXY protocol at the load balancer, bouncer at the gateway; not run behind a real load balancer |
| DET-004 | Security telemetry flows to a central SIEM | Partial | Test: Vector sent audit, cluster and object events to a second Vector over TLS, and `test-detection.sh`; not run on a cluster |
| DET-005 | Legitimate-credential abuse is caught by volume/rate anomaly, not destination | Done | Test: `a_slow_leak_to_an_allowed_destination_is_found` |
| DET-006 | At-rest exfiltration detection covers direct data-store access | Partial | Test: `a mass read of a table` in `vector-tests.yaml`, and the rule 110032 of Wazuh; the parts are tested one by one, not together on CloudNativePG |
| DET-007 | Detection baselines are computed per-tenant | Done | Test: `a_burst_is_found_for_the_tenant_that_makes_it`; Inspection: the row-level security limits the query of the baseline to one tenant |
| DET-008 | Free-tier abuse controls | Partial | Test: `a_tenant_starts_a_limited_number_of_executions`, `a_tenant_runs_a_limited_number_of_nodes`, `a_tenant_gets_short_maps_and_short_executions`; a real Keycloak imports the realm that requires a verified email; there is no sign-up yet |

## MCP and authorization

| ID | Requirement | State | Verification |
|---|---|---|---|
| MCP-001 | MCP server is a pure API consumer | Done | Inspection: the server only holds an HTTP client of the control API |
| MCP-002 | MCP server runs inside the tenant's hard-isolated namespace | Partial | Inspection: `infra/components/isolated/mcp.yaml` runs in the namespace of the tenant and reaches only its API; to check on a cluster |
| MCP-003 | Mutating MCP tools require human confirmation | Done | Test: `nothing_changes_until_a_person_confirms`, `a_tool_that_does_not_only_read_asks_a_question` |
| MCP-004 | `execution:kill` via MCP requires the same permission as elsewhere | Done | Test: `an_agent_cannot_do_more_than_its_scopes_and_its_user` |
| MCP-005 | Core stays IdP-agnostic via standard OIDC/OAuth 2.1 | Done | Test: `any_provider_works` |
| MCP-006 | Per-tenant MCP server acts as an OAuth 2.1 Resource Server | Done | Test: `a_token_has_to_be_for_this_tenant_and_for_an_agent` |
| MCP-007 | Agent session token carries a subset of the human's permissions | Done | Test: `an_agent_cannot_do_more_than_its_scopes_and_its_user` |
| MCP-008 | Agent-initiated actions are audited with dual identity | Done | Test: `nothing_changes_until_a_person_confirms` |
| MCP-009 | MCP server holds no ambient authority | Done | Inspection: the server has no credential of its own, only the token of each request |
| MCP-010 | Role-to-permission mapping happens once, in the core | Done | Test: `a_role_means_what_its_tenant_says` |
| MCP-011 | Unmapped IdP role grants zero permissions | Done | Test: `every_route_is_closed_by_default` |
| MCP-012 | Role-to-permission mapping is scoped per-tenant | Done | Test: `a_role_means_what_its_tenant_says` |
| MCP-013 | RBAC is enforced server-side regardless of model requests (BYO model) | Done | Test: `an_agent_cannot_do_more_than_its_scopes_and_its_user` |
| MCP-014 | Data returned to a BYO model never includes secrets; PII is opt-in | Done | Test: `a_model_gets_no_secret_and_personal_data_only_by_choice` |
| MCP-015 | Self-hosted model endpoint is an egress destination | Done | Inspection: the platform never calls a model; a node that does goes through the egress host |

## Licensing

| ID | Requirement | State | Verification |
|---|---|---|---|
| LIC-001 | BSL from day zero, single edition, no feature gating | Done | Inspection: `LICENSE` covers the whole repository, no feature is gated |
| LIC-002 | Additional Use Grant permits every use except competing resale | Done | Inspection: Additional Use Grant in `LICENSE` |
| LIC-003 | Change Date is 1 year after each release, rolling per version | Done | Inspection: Change Date in `LICENSE` and in the headers |
| LIC-004 | Change License is Apache 2.0 | Done | Inspection: Change License in `LICENSE` |
| LIC-005 | CLA required from the first external contributor | Done | Test: the `cla` CI job checks the author against `legal/cla-signatories.txt` |
| LIC-006 | CLA includes an AI-provenance clause | Done | Inspection: provenance clause in `legal/CLA.md` |
| LIC-007 | Every PR receives substantive human review before merge | Partial | Inspection: `main` requires one approval, and its administrator can bypass it; see below |
| LIC-008 | CI runs a license/SCA scan; incompatible copyleft is never introduced | Done | Test: `cargo-deny check` in CI |
| LIC-009 | Every source file carries the standard BSL header | Done | Test: `scripts/license-headers.sh` in CI |
