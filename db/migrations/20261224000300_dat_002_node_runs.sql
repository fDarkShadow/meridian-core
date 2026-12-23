-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- migrate:up

CREATE TYPE node_run_status AS ENUM
  ('pending', 'running', 'done', 'failed', 'cancelled', 'interrupted', 'killed');
COMMENT ON TYPE node_run_status IS 'DAT-003: frozen for v1. killed is never retried automatically.';

CREATE TABLE node_runs (
  execution_id    uuid            NOT NULL,
  node_id         text            NOT NULL,
  iteration_index integer         NOT NULL DEFAULT 0 CHECK (iteration_index >= 0),
  attempt         integer         NOT NULL DEFAULT 1 CHECK (attempt >= 1),
  tenant_id       uuid            NOT NULL REFERENCES tenants (id),
  status          node_run_status NOT NULL DEFAULT 'pending',
  leased_until    timestamptz,
  owned_by_worker text,
  retry_count     integer         NOT NULL DEFAULT 0 CHECK (retry_count >= 0),
  ready_at        timestamptz,
  dispatched_at   timestamptz,
  timeout_at      timestamptz,
  input_ref       object_ref      NOT NULL,
  output_ref      object_ref,
  error           jsonb,
  idempotency_key sha256_hex      NOT NULL,
  retention_class retention_class NOT NULL DEFAULT 'payload',
  started_at      timestamptz,
  created_at      timestamptz     NOT NULL DEFAULT now(),
  updated_at      timestamptz     NOT NULL DEFAULT now(),
  PRIMARY KEY (execution_id, node_id, iteration_index, attempt),
  FOREIGN KEY (tenant_id, execution_id) REFERENCES executions (tenant_id, id),
  CONSTRAINT node_runs_running_is_a_lease CHECK (
    (status = 'running') = (leased_until IS NOT NULL AND owned_by_worker IS NOT NULL))
);
COMMENT ON COLUMN node_runs.retry_count IS
  'Retries consumed by the current visit. attempt also grows on lease reclaim and on loops.';
COMMENT ON COLUMN node_runs.ready_at IS
  'A pending run may start from this time. NULL: it waits for its children, a signal or a slot.';
COMMENT ON COLUMN node_runs.dispatched_at IS 'Last time the run was handed to the bus.';
COMMENT ON COLUMN node_runs.idempotency_key IS
  'INV-005: derived from the first key of the run and kept across lease reclaims.';
COMMENT ON COLUMN node_runs.timeout_at IS 'Deadline of a composite run (a Map item).';

CREATE INDEX node_runs_expired_leases ON node_runs (leased_until) WHERE status = 'running';
CREATE INDEX node_runs_due ON node_runs (ready_at) WHERE status = 'pending' AND ready_at IS NOT NULL;
CREATE INDEX node_runs_timeouts ON node_runs (timeout_at)
  WHERE status = 'pending' AND timeout_at IS NOT NULL;

CREATE TRIGGER node_runs_touch BEFORE UPDATE ON node_runs
  FOR EACH ROW EXECUTE FUNCTION touch_updated_at();

DO $$
BEGIN
  PERFORM enable_tenant_rls('node_runs');
  PERFORM enable_system_sweep('node_runs');
END
$$;
GRANT SELECT, INSERT, UPDATE ON node_runs TO meridian_app;

CREATE TYPE fan_in_status AS ENUM ('pending', 'aggregating');

CREATE TABLE map_state (
  execution_id       uuid          NOT NULL,
  node_id            text          NOT NULL,
  tenant_id          uuid          NOT NULL REFERENCES tenants (id),
  fan_in_status      fan_in_status NOT NULL DEFAULT 'pending',
  total_items        integer       NOT NULL CHECK (total_items >= 0),
  remaining_terminal integer       NOT NULL,
  input_ref          object_ref    NOT NULL,
  created_at         timestamptz   NOT NULL DEFAULT now(),
  PRIMARY KEY (execution_id, node_id),
  FOREIGN KEY (tenant_id, execution_id) REFERENCES executions (tenant_id, id),
  CHECK (remaining_terminal BETWEEN 0 AND total_items)
);
COMMENT ON TABLE map_state IS
  'DAT-006: one row per Map or Parallel. The CAS on fan_in_status elects the only aggregator.';
CREATE INDEX map_state_missed_fan_in ON map_state (execution_id)
  WHERE fan_in_status = 'pending' AND remaining_terminal = 0;

DO $$
BEGIN
  PERFORM enable_tenant_rls('map_state');
  PERFORM enable_system_sweep('map_state');
END
$$;
GRANT SELECT, INSERT, UPDATE ON map_state TO meridian_app;

CREATE TYPE signal_status AS ENUM ('waiting', 'signaled', 'expired');

CREATE TABLE signals (
  execution_id           uuid          NOT NULL,
  node_id                text          NOT NULL,
  iteration_index        integer       NOT NULL,
  attempt                integer       NOT NULL,
  tenant_id              uuid          NOT NULL REFERENCES tenants (id),
  status                 signal_status NOT NULL DEFAULT 'waiting',
  wait_deadline          timestamptz   NOT NULL,
  key_id                 text          NOT NULL,
  expected_payload_shape jsonb         NOT NULL,
  created_at             timestamptz   NOT NULL DEFAULT now(),
  PRIMARY KEY (execution_id, node_id, iteration_index, attempt),
  FOREIGN KEY (tenant_id, execution_id) REFERENCES executions (tenant_id, id)
);
COMMENT ON TABLE signals IS
  'DAT-010: the token is never stored. It is recomputed from this row and the signing key.';
CREATE INDEX signals_expired ON signals (wait_deadline) WHERE status = 'waiting';

DO $$
BEGIN
  PERFORM enable_tenant_rls('signals');
  PERFORM enable_system_sweep('signals');
END
$$;
GRANT SELECT, INSERT, UPDATE ON signals TO meridian_app;

-- migrate:down

DROP TABLE signals;
DROP TYPE signal_status;
DROP TABLE map_state;
DROP TYPE fan_in_status;
DROP TABLE node_runs;
DROP TYPE node_run_status;
