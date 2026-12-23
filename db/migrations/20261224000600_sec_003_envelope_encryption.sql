-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- migrate:up

CREATE TABLE tenant_keys (
  tenant_id   uuid        NOT NULL REFERENCES tenants (id),
  version     integer     NOT NULL CHECK (version > 0),
  kek_id      text        NOT NULL,
  wrapped_key bytea       NOT NULL,
  created_at  timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, version)
);
COMMENT ON TABLE tenant_keys IS
  'SEC-003: data-encryption keys, each encrypted by the key-encryption key named in kek_id.';

CREATE TABLE secrets (
  tenant_id   uuid        NOT NULL REFERENCES tenants (id),
  id          uuid        NOT NULL,
  key_version integer     NOT NULL,
  ciphertext  bytea       NOT NULL,
  created_at  timestamptz NOT NULL DEFAULT now(),
  updated_at  timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  FOREIGN KEY (tenant_id, key_version) REFERENCES tenant_keys (tenant_id, version)
);
COMMENT ON COLUMN secrets.ciphertext IS
  'SEC-003: nonce and XChaCha20-Poly1305 output. The tenant, the secret and the key version are authenticated.';
CREATE TRIGGER secrets_touch BEFORE UPDATE ON secrets
  FOR EACH ROW EXECUTE FUNCTION touch_updated_at();

DO $$
BEGIN
  PERFORM enable_tenant_rls('tenant_keys');
  PERFORM enable_tenant_rls('secrets');
END
$$;
GRANT SELECT, INSERT ON tenant_keys TO meridian_app;
GRANT UPDATE (kek_id, wrapped_key) ON tenant_keys TO meridian_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON secrets TO meridian_app;

-- The rotation looks for the keys to wrap again. It does not see them.
GRANT SELECT (tenant_id, version, kek_id) ON tenant_keys TO meridian_system;
CREATE POLICY system_sweep ON tenant_keys FOR SELECT TO meridian_system USING (true);

-- migrate:down

DROP TABLE secrets;
DROP TABLE tenant_keys;
