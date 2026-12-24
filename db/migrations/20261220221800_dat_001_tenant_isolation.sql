-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- migrate:up

-- Superusers and BYPASSRLS roles ignore RLS: the engine MUST connect as a member of
-- meridian_app, never as the database owner.

DO $$
BEGIN
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'meridian_app') THEN
    CREATE ROLE meridian_app NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE;
  END IF;
END
$$;

GRANT USAGE ON SCHEMA public TO meridian_app;

CREATE FUNCTION current_tenant_id() RETURNS uuid
  LANGUAGE sql STABLE PARALLEL SAFE
  AS $$ SELECT nullif(current_setting('app.tenant_id', true), '')::uuid $$;

COMMENT ON FUNCTION current_tenant_id() IS
  'DAT-001: tenant of the current transaction (SET LOCAL app.tenant_id), NULL when unset.';

REVOKE ALL ON FUNCTION current_tenant_id() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION current_tenant_id() TO meridian_app;

CREATE FUNCTION enable_tenant_rls(target regclass, tenant_column name DEFAULT 'tenant_id')
  RETURNS void
  LANGUAGE plpgsql
  AS $$
BEGIN
  EXECUTE format('ALTER TABLE %s ENABLE ROW LEVEL SECURITY', target);
  EXECUTE format('ALTER TABLE %s FORCE ROW LEVEL SECURITY', target);
  EXECUTE format(
    'CREATE POLICY tenant_isolation ON %s USING (%I = current_tenant_id()) WITH CHECK (%I = current_tenant_id())',
    target, tenant_column, tenant_column);
END
$$;

COMMENT ON FUNCTION enable_tenant_rls(regclass, name) IS
  'DAT-001: migration helper. Every tenant-scoped table MUST be passed through it.';

REVOKE ALL ON FUNCTION enable_tenant_rls(regclass, name) FROM PUBLIC;

CREATE TABLE tenants (
  id         uuid        PRIMARY KEY DEFAULT gen_random_uuid(),
  name       text        NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now()
);

COMMENT ON TABLE tenants IS
  'DAT-001: tenant registry. Root of every tenant_id foreign key; a tenant sees only its own row.';

SELECT enable_tenant_rls('tenants', 'id');

GRANT SELECT ON tenants TO meridian_app;

-- migrate:down

DROP TABLE tenants;
DROP FUNCTION enable_tenant_rls(regclass, name);
DROP FUNCTION current_tenant_id();
REVOKE USAGE ON SCHEMA public FROM meridian_app;
