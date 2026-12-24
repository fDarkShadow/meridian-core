-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- migrate:up

CREATE TYPE trigger_kind AS ENUM ('webhook', 'schedule');

CREATE TABLE triggers (
  tenant_id    uuid         NOT NULL REFERENCES tenants (id),
  id           uuid         NOT NULL DEFAULT gen_random_uuid(),
  name         text         NOT NULL,
  kind         trigger_kind NOT NULL,
  workflow_id  uuid         NOT NULL,
  config       jsonb        NOT NULL,
  secret_ref   text         CHECK (secret_ref ~ '^secret:[0-9a-f-]{36}$'),
  enabled      boolean      NOT NULL DEFAULT true,
  next_fire_at timestamptz,
  created_at   timestamptz  NOT NULL DEFAULT now(),
  updated_at   timestamptz  NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, name),
  FOREIGN KEY (tenant_id, workflow_id) REFERENCES workflows (tenant_id, id),
  CHECK ((kind = 'webhook') = (secret_ref IS NOT NULL)),
  CHECK (kind = 'schedule' OR next_fire_at IS NULL)
);
COMMENT ON COLUMN triggers.next_fire_at IS
  'LIFE-029: the window to fire next. Moving it forward is the claim on that window.';
CREATE INDEX triggers_due ON triggers (next_fire_at) WHERE enabled AND next_fire_at IS NOT NULL;
CREATE TRIGGER triggers_touch BEFORE UPDATE ON triggers
  FOR EACH ROW EXECUTE FUNCTION touch_updated_at();

CREATE TYPE trigger_event_status AS ENUM ('pending', 'started', 'failed');

CREATE TABLE trigger_events (
  tenant_id       uuid                 NOT NULL REFERENCES tenants (id),
  id              uuid                 NOT NULL,
  trigger_id      uuid                 NOT NULL,
  dedup_key       text                 NOT NULL,
  status          trigger_event_status NOT NULL DEFAULT 'pending',
  payload_ref     object_ref           NOT NULL,
  execution_id    uuid,
  error           text,
  retry_count     integer              NOT NULL DEFAULT 0,
  retry_at        timestamptz          NOT NULL DEFAULT now(),
  retention_class retention_class      NOT NULL DEFAULT 'payload',
  received_at     timestamptz          NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  FOREIGN KEY (tenant_id, trigger_id) REFERENCES triggers (tenant_id, id) ON DELETE CASCADE,
  FOREIGN KEY (tenant_id, execution_id) REFERENCES executions (tenant_id, id),
  CHECK ((status = 'started') = (execution_id IS NOT NULL))
);
COMMENT ON TABLE trigger_events IS
  'LIFE-026: what a trigger received, stored before the caller gets its answer.';
CREATE INDEX trigger_events_dedup
  ON trigger_events (tenant_id, trigger_id, dedup_key, received_at DESC);
CREATE INDEX trigger_events_pending ON trigger_events (retry_at) WHERE status = 'pending';

DO $$
BEGIN
  PERFORM enable_tenant_rls('triggers');
  PERFORM enable_system_sweep('triggers');
  PERFORM enable_tenant_rls('trigger_events');
  PERFORM enable_system_sweep('trigger_events');
END
$$;
GRANT SELECT, INSERT, UPDATE, DELETE ON triggers TO meridian_app;
GRANT SELECT, INSERT, UPDATE ON trigger_events TO meridian_app;

-- migrate:down

DROP TABLE trigger_events;
DROP TYPE trigger_event_status;
DROP TABLE triggers;
DROP TYPE trigger_kind;
