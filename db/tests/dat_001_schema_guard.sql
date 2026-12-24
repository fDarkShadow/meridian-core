-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- DAT-001 (Test): every table in the schema is either tenant-scoped, with forced RLS, the
-- tenant_isolation policy, a FK to tenants and tenant_id in every FK to another tenant-scoped
-- table, or explicitly listed below as global.

DO $$
DECLARE
  global_tables CONSTANT text[] := ARRAY['schema_migrations', 'tenants'];
  problems text[] := '{}';
  t record;
BEGIN
  FOR t IN
    SELECT c.oid, c.relname, c.relrowsecurity, c.relforcerowsecurity,
           EXISTS (SELECT FROM pg_attribute a
                   WHERE a.attrelid = c.oid AND a.attname = 'tenant_id' AND NOT a.attisdropped) AS scoped
    FROM pg_class c
    WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p')
  LOOP
    IF t.relname = 'tenants' THEN
      IF NOT (t.relrowsecurity AND t.relforcerowsecurity) THEN
        problems := problems || 'tenants: RLS not enabled and forced';
      END IF;
      CONTINUE;
    END IF;

    IF NOT t.scoped THEN
      IF NOT t.relname = ANY (global_tables) THEN
        problems := problems || format('%s: no tenant_id and not declared global', t.relname);
      END IF;
      CONTINUE;
    END IF;

    IF NOT (t.relrowsecurity AND t.relforcerowsecurity) THEN
      problems := problems || format('%s: RLS not enabled and forced', t.relname);
    END IF;
    IF NOT EXISTS (SELECT FROM pg_policy p WHERE p.polrelid = t.oid AND p.polname = 'tenant_isolation') THEN
      problems := problems || format('%s: missing tenant_isolation policy', t.relname);
    END IF;
    IF NOT EXISTS (
      SELECT FROM pg_constraint k
      JOIN pg_attribute a ON a.attrelid = k.conrelid AND a.attnum = k.conkey[1]
      WHERE k.contype = 'f' AND k.conrelid = t.oid AND k.confrelid = 'tenants'::regclass
        AND cardinality(k.conkey) = 1 AND a.attname = 'tenant_id'
    ) THEN
      problems := problems || format('%s: tenant_id does not reference tenants(id)', t.relname);
    END IF;

    problems := problems || ARRAY(
      SELECT format('%s: FK %s to tenant-scoped %s does not pair tenant_id', t.relname, k.conname, k.confrelid::regclass)
      FROM pg_constraint k
      WHERE k.contype = 'f' AND k.conrelid = t.oid AND k.confrelid <> 'tenants'::regclass
        AND EXISTS (SELECT FROM pg_attribute a
                    WHERE a.attrelid = k.confrelid AND a.attname = 'tenant_id' AND NOT a.attisdropped)
        AND NOT EXISTS (
          SELECT FROM unnest(k.conkey, k.confkey) AS pair(src, dst)
          JOIN pg_attribute sa ON sa.attrelid = k.conrelid AND sa.attnum = pair.src
          JOIN pg_attribute da ON da.attrelid = k.confrelid AND da.attnum = pair.dst
          WHERE sa.attname = 'tenant_id' AND da.attname = 'tenant_id'
        )
    );
  END LOOP;

  IF EXISTS (SELECT FROM pg_roles WHERE rolname = 'meridian_app' AND (rolsuper OR rolbypassrls)) THEN
    problems := problems || 'meridian_app can bypass RLS';
  END IF;

  IF cardinality(problems) > 0 THEN
    RAISE EXCEPTION E'DAT-001 violations:\n%', array_to_string(problems, E'\n');
  END IF;
END
$$;
