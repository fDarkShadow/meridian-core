-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- INFRA-014 (Test): a frozen tenant accepts no change, the others still do, and only the owner of
-- the schema can bring an audit chain.

BEGIN;

INSERT INTO tenants (id, name, frozen_at) VALUES
  ('00000000-0000-0000-0000-00000000000a', 'a', now()),
  ('00000000-0000-0000-0000-00000000000b', 'b', NULL);
CREATE ROLE infra_014_engine LOGIN IN ROLE meridian_app;
SET LOCAL SESSION AUTHORIZATION infra_014_engine;

SET LOCAL app.tenant_id = '00000000-0000-0000-0000-00000000000a';
DO $$
BEGIN
  BEGIN
    INSERT INTO workflows (tenant_id, name) VALUES (current_tenant_id(), 'w');
    RAISE EXCEPTION 'a frozen tenant changed';
  EXCEPTION WHEN SQLSTATE 'MF001' THEN NULL;
  END;
  BEGIN
    UPDATE tenants SET frozen_at = NULL;
    RAISE EXCEPTION 'the engine unfroze a tenant';
  EXCEPTION WHEN insufficient_privilege THEN NULL;
  END;
END
$$;

SET LOCAL app.tenant_id = '00000000-0000-0000-0000-00000000000b';
SET LOCAL app.moving_tenant = '00000000-0000-0000-0000-00000000000b';
INSERT INTO workflows (tenant_id, name) VALUES (current_tenant_id(), 'w');
INSERT INTO audit_log (tenant_id, actor, action, resource, result, seq, ts, prev_hash, hash)
  VALUES (current_tenant_id(), 'user:flo', 'workflow:write', 'workflow:w', 'success',
          999, 'epoch', repeat('f', 64), repeat('f', 64));
DO $$
BEGIN
  IF (SELECT seq FROM audit_log) <> 1 OR audit_first_broken_seq() IS NOT NULL THEN
    RAISE EXCEPTION 'the engine wrote its own audit chain';
  END IF;
END
$$;

ROLLBACK;
