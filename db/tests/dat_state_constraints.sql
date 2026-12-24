-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- DAT-004, DAT-006, DAT-007, DAT-013, LIFE-002 (Test): references cannot hold payloads, running
-- implies a lease, and only one CAS on fan_in_status wins.

BEGIN;

INSERT INTO tenants (id, name) VALUES ('00000000-0000-0000-0000-00000000000a', 'a');
SET LOCAL app.tenant_id = '00000000-0000-0000-0000-00000000000a';
SET LOCAL ROLE meridian_app;

INSERT INTO workflow_irs (tenant_id, hash, ir)
  VALUES (current_tenant_id(), encode(sha256('{}'), 'hex'), '{}');
INSERT INTO workflows (tenant_id, id, name)
  VALUES (current_tenant_id(), '00000000-0000-0000-0000-000000000001', 'w');
INSERT INTO executions (id, tenant_id, workflow_id, version_pin, deadline, input_ref, started_by)
  VALUES ('00000000-0000-0000-0000-0000000000e1', current_tenant_id(),
          '00000000-0000-0000-0000-000000000001', encode(sha256('{}'), 'hex'),
          now() + interval '1 hour', 'obj:a/b', 'user:flo');
INSERT INTO map_state (execution_id, node_id, tenant_id, total_items, remaining_terminal, input_ref)
  VALUES ('00000000-0000-0000-0000-0000000000e1', 'M', current_tenant_id(), 2, 0, 'obj:a/b');

DO $$
DECLARE
  statement text;
  winners int := 0;
  n int;
BEGIN
  FOREACH statement IN ARRAY ARRAY[
    $q$INSERT INTO node_runs (execution_id, node_id, tenant_id, idempotency_key, input_ref)
       VALUES ('00000000-0000-0000-0000-0000000000e1', 'S', current_tenant_id(), repeat('0', 64), '{"inline": "payload"}')$q$,
    $q$INSERT INTO node_runs (execution_id, node_id, tenant_id, idempotency_key, input_ref, status)
       VALUES ('00000000-0000-0000-0000-0000000000e1', 'S', current_tenant_id(), repeat('0', 64), 'obj:a/b', 'running')$q$,
    $q$INSERT INTO connections (tenant_id, name, auth, egress_scope, secret_ref)
       VALUES (current_tenant_id(), 'c', 'bearer', '{api.example.com}', 'sk-live-raw-secret')$q$,
    $q$INSERT INTO workflow_irs (tenant_id, hash, ir)
       VALUES (current_tenant_id(), repeat('0', 64), '{"tampered": true}')$q$,
    $q$INSERT INTO wasm_modules (tenant_id, name, version, hash, object_ref, size_bytes, manifest)
       VALUES (current_tenant_id(), 'n', '1', repeat('0', 64), 'obj:a/b', 1, '{}')$q$
  ] LOOP
    BEGIN
      EXECUTE statement;
      RAISE EXCEPTION 'accepted: %', statement;
    EXCEPTION WHEN check_violation THEN NULL;
    END;
  END LOOP;

  FOR i IN 1..2 LOOP
    UPDATE map_state SET fan_in_status = 'aggregating' WHERE fan_in_status = 'pending';
    GET DIAGNOSTICS n = ROW_COUNT;
    winners := winners + n;
  END LOOP;
  IF winners <> 1 THEN
    RAISE EXCEPTION 'fan-in CAS had % winners', winners;
  END IF;
END
$$;

ROLLBACK;
