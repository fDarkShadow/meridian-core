-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- DAT-008, OBS-001, OBS-002 (Test): the application role cannot rewrite history, the database
-- computes the chain, and tampering is detected.

BEGIN;

INSERT INTO tenants (id, name) VALUES ('00000000-0000-0000-0000-00000000000a', 'a');
SET LOCAL app.tenant_id = '00000000-0000-0000-0000-00000000000a';
SET LOCAL ROLE meridian_app;

INSERT INTO audit_log (tenant_id, actor, action, resource, result, motif, seq, ts, prev_hash, hash)
  SELECT current_tenant_id(), 'user:flo', 'execution:kill', 'execution:' || i, 'success', 'test',
         999, 'epoch', repeat('f', 64), repeat('f', 64)
  FROM generate_series(1, 3) AS i;

DO $$
DECLARE
  statement text;
BEGIN
  IF (SELECT array_agg(seq ORDER BY seq) FROM audit_log) <> ARRAY[1, 2, 3]::bigint[] THEN
    RAISE EXCEPTION 'the caller chose the sequence';
  END IF;
  IF audit_first_broken_seq() IS NOT NULL THEN
    RAISE EXCEPTION 'a fresh chain does not verify';
  END IF;
  FOREACH statement IN ARRAY ARRAY[
    'UPDATE audit_log SET motif = ''x''', 'DELETE FROM audit_log', 'TRUNCATE audit_log',
    'UPDATE audit_heads SET seq = 0', 'DELETE FROM audit_heads'
  ] LOOP
    BEGIN
      EXECUTE statement;
      RAISE EXCEPTION 'accepted: %', statement;
    EXCEPTION WHEN insufficient_privilege THEN NULL;
    END;
  END LOOP;
  BEGIN
    INSERT INTO audit_log (tenant_id, actor, action, resource, result)
      VALUES (current_tenant_id(), 'user:flo', 'execution:kill', 'execution:1', 'success');
    RAISE EXCEPTION 'a kill without motif was accepted';
  EXCEPTION WHEN check_violation THEN NULL;
  END;
END
$$;

RESET ROLE;
DO $$
BEGIN
  BEGIN
    DELETE FROM audit_log;
    RAISE EXCEPTION 'the owner deleted audit entries';
  EXCEPTION WHEN insufficient_privilege THEN NULL;
  END;
END
$$;

ALTER TABLE audit_log DISABLE TRIGGER audit_log_append_only;
UPDATE audit_log SET actor = 'user:someone-else' WHERE seq = 2;
DO $$
BEGIN
  IF audit_first_broken_seq() IS DISTINCT FROM 2 THEN
    RAISE EXCEPTION 'an edited entry went unnoticed';
  END IF;
END
$$;
UPDATE audit_log SET actor = 'user:flo' WHERE seq = 2;
DELETE FROM audit_log WHERE seq = 3;
DO $$
BEGIN
  IF audit_first_broken_seq() IS DISTINCT FROM 3 THEN
    RAISE EXCEPTION 'a truncated tail went unnoticed';
  END IF;
END
$$;

ROLLBACK;
