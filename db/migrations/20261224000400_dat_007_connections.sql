-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- migrate:up

CREATE TABLE connections (
  tenant_id    uuid        NOT NULL REFERENCES tenants (id),
  id           uuid        NOT NULL DEFAULT gen_random_uuid(),
  name         text        NOT NULL,
  auth         text        NOT NULL CHECK (auth IN ('none', 'bearer', 'basic', 'header', 'oauth2')),
  auth_config  jsonb       NOT NULL DEFAULT '{}',
  egress_scope text[]      NOT NULL,
  secret_ref   text        CHECK (secret_ref ~ '^secret:[0-9a-f-]{36}$'),
  created_at   timestamptz NOT NULL DEFAULT now(),
  updated_at   timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, name),
  CHECK ((auth = 'none') = (secret_ref IS NULL))
);
COMMENT ON COLUMN connections.egress_scope IS
  'SEC-011: hosts this credential may be sent to. Empty means none.';
COMMENT ON COLUMN connections.secret_ref IS 'DAT-007: reference resolved by the SecretProvider.';

CREATE TRIGGER connections_touch BEFORE UPDATE ON connections
  FOR EACH ROW EXECUTE FUNCTION touch_updated_at();
DO $$ BEGIN PERFORM enable_tenant_rls('connections'); END $$;
GRANT SELECT, INSERT, UPDATE, DELETE ON connections TO meridian_app;

-- migrate:down

DROP TABLE connections;
