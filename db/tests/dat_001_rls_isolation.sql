-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- DAT-001 (Test): without app.tenant_id, or with another tenant's id, the application role
-- sees zero rows of another tenant's data and cannot write across tenants.

BEGIN;

CREATE TABLE test_parents (
  tenant_id uuid NOT NULL REFERENCES tenants (id),
  id        uuid NOT NULL DEFAULT gen_random_uuid(),
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE test_children (
  tenant_id uuid NOT NULL REFERENCES tenants (id),
  id        uuid NOT NULL DEFAULT gen_random_uuid(),
  parent_id uuid NOT NULL,
  PRIMARY KEY (tenant_id, id),
  FOREIGN KEY (tenant_id, parent_id) REFERENCES test_parents (tenant_id, id)
);
DO $$
BEGIN
  PERFORM enable_tenant_rls('test_parents');
  PERFORM enable_tenant_rls('test_children');
END
$$;
GRANT SELECT, INSERT, UPDATE, DELETE ON test_parents, test_children TO meridian_app;

INSERT INTO tenants (id, name) VALUES
  ('00000000-0000-0000-0000-00000000000a', 'tenant-a'),
  ('00000000-0000-0000-0000-00000000000b', 'tenant-b');

SET LOCAL app.tenant_id = '00000000-0000-0000-0000-00000000000a';
INSERT INTO test_parents (tenant_id, id)
  VALUES ('00000000-0000-0000-0000-00000000000a', '00000000-0000-0000-0000-0000000000a1');
SET LOCAL app.tenant_id = '00000000-0000-0000-0000-00000000000b';
INSERT INTO test_parents (tenant_id, id)
  VALUES ('00000000-0000-0000-0000-00000000000b', '00000000-0000-0000-0000-0000000000b1');

SET LOCAL ROLE meridian_app;

RESET app.tenant_id;
DO $$
BEGIN
  IF (SELECT count(*) FROM tenants) <> 0 THEN
    RAISE EXCEPTION 'tenants visible without app.tenant_id';
  END IF;
  IF (SELECT count(*) FROM test_parents) <> 0 THEN
    RAISE EXCEPTION 'tenant rows visible without app.tenant_id';
  END IF;
END
$$;

SET LOCAL app.tenant_id = '';
DO $$
BEGIN
  IF (SELECT count(*) FROM test_parents) <> 0 THEN
    RAISE EXCEPTION 'tenant rows visible with empty app.tenant_id';
  END IF;
END
$$;

SET LOCAL app.tenant_id = '00000000-0000-0000-0000-00000000000a';
DO $$
BEGIN
  IF (SELECT array_agg(name) FROM tenants) IS DISTINCT FROM ARRAY['tenant-a'] THEN
    RAISE EXCEPTION 'tenant A sees a tenant row other than its own';
  END IF;
  IF (SELECT array_agg(id::text) FROM test_parents)
       IS DISTINCT FROM ARRAY['00000000-0000-0000-0000-0000000000a1'] THEN
    RAISE EXCEPTION 'tenant A sees rows of another tenant';
  END IF;
  IF EXISTS (SELECT FROM test_parents WHERE tenant_id = '00000000-0000-0000-0000-00000000000b') THEN
    RAISE EXCEPTION 'explicit filter on tenant B leaks rows to tenant A';
  END IF;

  UPDATE test_parents SET id = id WHERE tenant_id = '00000000-0000-0000-0000-00000000000b';
  DELETE FROM test_parents WHERE tenant_id = '00000000-0000-0000-0000-00000000000b';

  BEGIN
    INSERT INTO test_parents (tenant_id) VALUES ('00000000-0000-0000-0000-00000000000b');
    RAISE EXCEPTION 'tenant A inserted a row for tenant B';
  EXCEPTION WHEN insufficient_privilege THEN NULL;
  END;

  BEGIN
    INSERT INTO test_children (tenant_id, parent_id)
      VALUES ('00000000-0000-0000-0000-00000000000a', '00000000-0000-0000-0000-0000000000b1');
    RAISE EXCEPTION 'composite FK accepted a reference to another tenant''s parent';
  EXCEPTION WHEN foreign_key_violation THEN NULL;
  END;

  BEGIN
    INSERT INTO tenants (name) VALUES ('rogue');
    RAISE EXCEPTION 'application role created a tenant';
  EXCEPTION WHEN insufficient_privilege THEN NULL;
  END;
END
$$;

RESET ROLE;
SET LOCAL app.tenant_id = '00000000-0000-0000-0000-00000000000b';
DO $$
BEGIN
  IF NOT EXISTS (SELECT FROM test_parents WHERE id = '00000000-0000-0000-0000-0000000000b1') THEN
    RAISE EXCEPTION 'tenant A modified or deleted a row of tenant B';
  END IF;
END
$$;

ROLLBACK;
