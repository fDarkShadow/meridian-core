-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- migrate:up

ALTER TABLE tenants
  ADD COLUMN max_running_nodes      integer CHECK (max_running_nodes > 0),
  ADD COLUMN max_executions_per_day integer CHECK (max_executions_per_day > 0),
  ADD COLUMN max_map_items          integer CHECK (max_map_items > 0),
  ADD COLUMN max_execution_seconds  integer CHECK (max_execution_seconds > 0);
COMMENT ON COLUMN tenants.max_running_nodes IS
  'DET-008: nodes of the tenant that run at the same time. The engine reads the limits and cannot change them. NULL: only the limits of the platform.';
COMMENT ON COLUMN tenants.max_executions_per_day IS 'DET-008: executions started in the last 24 hours.';
COMMENT ON COLUMN tenants.max_map_items IS 'DET-008: items of one Map.';
COMMENT ON COLUMN tenants.max_execution_seconds IS 'DET-008: longest life of an execution.';

CREATE INDEX executions_recent ON executions (tenant_id, created_at);
CREATE INDEX node_runs_running ON node_runs (tenant_id) WHERE status = 'running';

CREATE TABLE egress_usage (
  tenant_id      uuid        NOT NULL REFERENCES tenants (id),
  hour           timestamptz NOT NULL,
  host           text        NOT NULL,
  calls          bigint      NOT NULL,
  bytes_sent     bigint      NOT NULL,
  bytes_received bigint      NOT NULL,
  PRIMARY KEY (tenant_id, hour, host)
);
COMMENT ON TABLE egress_usage IS
  'DET-001: what the nodes of a tenant sent through the host. Best effort: a crash loses the last seconds.';

CREATE TABLE egress_alerts (
  tenant_id  uuid        NOT NULL REFERENCES tenants (id),
  kind       text        NOT NULL,
  host       text        NOT NULL,
  period     timestamptz NOT NULL,
  observed   bigint      NOT NULL,
  expected   bigint      NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, kind, host, period)
);
COMMENT ON TABLE egress_alerts IS
  'DET-001: anomalies found against the past of the same tenant. One row per kind and period. The audit log carries each of them to the sinks.';

DO $$
BEGIN
  PERFORM enable_tenant_rls('egress_usage');
  PERFORM enable_system_sweep('egress_usage');
  PERFORM enable_tenant_rls('egress_alerts');
END
$$;
GRANT SELECT, INSERT, UPDATE, DELETE ON egress_usage TO meridian_app;
GRANT SELECT, INSERT ON egress_alerts TO meridian_app;

-- migrate:down

DROP TABLE egress_alerts;
DROP TABLE egress_usage;
DROP INDEX node_runs_running;
DROP INDEX executions_recent;
ALTER TABLE tenants
  DROP COLUMN max_running_nodes,
  DROP COLUMN max_executions_per_day,
  DROP COLUMN max_map_items,
  DROP COLUMN max_execution_seconds;
