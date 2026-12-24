-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- migrate:up

CREATE TYPE execution_status AS ENUM ('running', 'done', 'failed', 'cancelled', 'killed');

CREATE TABLE executions (
  id                  uuid             PRIMARY KEY DEFAULT gen_random_uuid(),
  tenant_id           uuid             NOT NULL REFERENCES tenants (id),
  workflow_id         uuid             NOT NULL,
  version_pin         sha256_hex       NOT NULL,
  replay_of           uuid,
  deadline            timestamptz      NOT NULL,
  status              execution_status NOT NULL DEFAULT 'running',
  cancel_requested_at timestamptz,
  input_ref           object_ref       NOT NULL,
  output_ref          object_ref,
  error               jsonb,
  started_by          text             NOT NULL,
  retention_class     retention_class  NOT NULL DEFAULT 'payload',
  payloads_purged_at  timestamptz,
  created_at          timestamptz      NOT NULL DEFAULT now(),
  updated_at          timestamptz      NOT NULL DEFAULT now(),
  UNIQUE (tenant_id, id),
  FOREIGN KEY (tenant_id, workflow_id) REFERENCES workflows (tenant_id, id),
  FOREIGN KEY (tenant_id, version_pin) REFERENCES workflow_irs (tenant_id, hash),
  FOREIGN KEY (tenant_id, replay_of) REFERENCES executions (tenant_id, id)
);
COMMENT ON COLUMN executions.deadline IS 'INV-008: execution TTL. Mandatory, so every execution ends.';
COMMENT ON COLUMN executions.version_pin IS 'DAT-005: IR hash this execution started with, for its whole life.';

CREATE INDEX executions_running_deadline ON executions (deadline) WHERE status = 'running';
CREATE INDEX executions_by_workflow ON executions (tenant_id, workflow_id, created_at DESC);
CREATE INDEX executions_unpurged ON executions (updated_at)
  WHERE status <> 'running' AND payloads_purged_at IS NULL;

CREATE TRIGGER executions_touch BEFORE UPDATE ON executions
  FOR EACH ROW EXECUTE FUNCTION touch_updated_at();

DO $$
BEGIN
  PERFORM enable_tenant_rls('executions');
  PERFORM enable_system_sweep('executions');
END
$$;
GRANT SELECT, INSERT, UPDATE ON executions TO meridian_app;

-- migrate:down

DROP TABLE executions;
DROP TYPE execution_status;
