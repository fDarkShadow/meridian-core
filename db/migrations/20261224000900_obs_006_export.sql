-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- migrate:up

CREATE TABLE export_cursors (
  tenant_id  uuid        NOT NULL REFERENCES tenants (id),
  sink       text        NOT NULL,
  seq        bigint      NOT NULL DEFAULT 0,
  updated_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, sink)
);
COMMENT ON TABLE export_cursors IS
  'OBS-006: last audit entry that each sink has received. An entry can be exported twice, never zero times.';
CREATE TRIGGER export_cursors_touch BEFORE UPDATE ON export_cursors
  FOR EACH ROW EXECUTE FUNCTION touch_updated_at();

CREATE INDEX trigger_events_age ON trigger_events (received_at) WHERE status <> 'pending';

DO $$
BEGIN
  PERFORM enable_tenant_rls('export_cursors');
  PERFORM enable_system_sweep('export_cursors');
  PERFORM enable_system_sweep('audit_heads');
END
$$;
GRANT SELECT, INSERT, UPDATE ON export_cursors TO meridian_app;
GRANT DELETE ON trigger_events TO meridian_app;

-- migrate:down

REVOKE DELETE ON trigger_events FROM meridian_app;
DROP POLICY system_sweep ON audit_heads;
REVOKE SELECT ON audit_heads FROM meridian_system;
DROP INDEX trigger_events_age;
DROP TABLE export_cursors;
