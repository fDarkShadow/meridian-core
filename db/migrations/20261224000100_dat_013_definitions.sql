-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- migrate:up

CREATE DOMAIN sha256_hex AS text CHECK (VALUE ~ '^[0-9a-f]{64}$');
CREATE DOMAIN object_ref AS text CHECK (VALUE ~ '^obj:[0-9a-zA-Z/_.-]+$' AND length(VALUE) <= 512);
COMMENT ON DOMAIN object_ref IS 'DAT-004: address in the object store, never the payload itself.';

CREATE TYPE retention_class AS ENUM ('audit', 'application', 'payload');
COMMENT ON TYPE retention_class IS
  'DAT-011: audit = years, immutable; application = days; payload = short-lived, purgeable.';

-- Cross-tenant sweeps (reconciler, relay, scheduler) SET LOCAL ROLE to this role. It is granted
-- without INHERIT, so an ordinary engine query never benefits from its policies.
DO $$
BEGIN
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'meridian_system') THEN
    CREATE ROLE meridian_system NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE;
  END IF;
END
$$;
GRANT USAGE ON SCHEMA public TO meridian_system;
GRANT EXECUTE ON FUNCTION current_tenant_id() TO meridian_system;

CREATE FUNCTION enable_system_sweep(target regclass) RETURNS void
  LANGUAGE plpgsql
  AS $$
BEGIN
  EXECUTE format('GRANT SELECT ON %s TO meridian_system', target);
  EXECUTE format('CREATE POLICY system_sweep ON %s FOR SELECT TO meridian_system USING (true)', target);
END
$$;
COMMENT ON FUNCTION enable_system_sweep(regclass) IS
  'Migration helper: lets meridian_system read a table across tenants, never write it.';
REVOKE ALL ON FUNCTION enable_system_sweep(regclass) FROM PUBLIC;

CREATE FUNCTION touch_updated_at() RETURNS trigger
  LANGUAGE plpgsql
  AS $$
BEGIN
  NEW.updated_at := now();
  RETURN NEW;
END
$$;

CREATE TABLE workflow_irs (
  tenant_id  uuid        NOT NULL REFERENCES tenants (id),
  hash       sha256_hex  NOT NULL,
  ir         text        NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, hash),
  CONSTRAINT workflow_irs_hash_matches CHECK (hash = encode(sha256(convert_to(ir, 'UTF8')), 'hex'))
);
COMMENT ON TABLE workflow_irs IS 'DAT-013: compiled IR in canonical JSON, addressed by its hash.';

CREATE TABLE workflows (
  tenant_id       uuid        NOT NULL REFERENCES tenants (id),
  id              uuid        NOT NULL DEFAULT gen_random_uuid(),
  name            text        NOT NULL,
  current_version integer,
  created_at      timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, name)
);

CREATE TABLE workflow_versions (
  tenant_id   uuid        NOT NULL REFERENCES tenants (id),
  workflow_id uuid        NOT NULL,
  version     integer     NOT NULL CHECK (version > 0),
  ir_hash     sha256_hex  NOT NULL,
  created_at  timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, workflow_id, version),
  FOREIGN KEY (tenant_id, workflow_id) REFERENCES workflows (tenant_id, id),
  FOREIGN KEY (tenant_id, ir_hash) REFERENCES workflow_irs (tenant_id, hash)
);
COMMENT ON TABLE workflow_versions IS
  'DAT-013: (workflow, version) -> hash. A rollback repoints workflows.current_version.';

ALTER TABLE workflows ADD FOREIGN KEY (tenant_id, id, current_version)
  REFERENCES workflow_versions (tenant_id, workflow_id, version);

CREATE TABLE wasm_modules (
  tenant_id  uuid        NOT NULL REFERENCES tenants (id),
  name       text        NOT NULL,
  version    text        NOT NULL,
  hash       sha256_hex  NOT NULL,
  object_ref object_ref  NOT NULL,
  size_bytes bigint      NOT NULL CHECK (size_bytes > 0),
  manifest   jsonb       NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, name, version),
  CONSTRAINT wasm_modules_output_schema CHECK (
    coalesce(jsonb_typeof(manifest -> 'output_schema'), '') = 'object')
);
COMMENT ON TABLE wasm_modules IS
  'DAT-013: node type registry, (name, version) -> hash. The blob lives in the object store.';
CREATE INDEX wasm_modules_hash ON wasm_modules (tenant_id, hash);

DO $$
BEGIN
  PERFORM enable_tenant_rls('workflow_irs');
  PERFORM enable_tenant_rls('workflows');
  PERFORM enable_tenant_rls('workflow_versions');
  PERFORM enable_tenant_rls('wasm_modules');
END
$$;
GRANT SELECT, INSERT ON workflow_irs, workflow_versions, wasm_modules TO meridian_app;
GRANT SELECT, INSERT, UPDATE ON workflows TO meridian_app;

-- migrate:down

ALTER TABLE workflows DROP CONSTRAINT workflows_tenant_id_id_current_version_fkey;
DROP TABLE wasm_modules, workflow_versions, workflows, workflow_irs;
DROP FUNCTION touch_updated_at();
DROP FUNCTION enable_system_sweep(regclass);
REVOKE EXECUTE ON FUNCTION current_tenant_id() FROM meridian_system;
REVOKE USAGE ON SCHEMA public FROM meridian_system;
DROP TYPE retention_class;
DROP DOMAIN object_ref;
DROP DOMAIN sha256_hex;
