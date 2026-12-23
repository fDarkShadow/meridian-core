-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- DAT-002, DAT-003, DAT-005, DAT-006, DAT-007, DAT-010, DAT-011, DAT-013 (Inspection): primary
-- keys, reserved columns and frozen enum of the v1 schema.

DO $$
DECLARE
  problems text[] := '{}';
  expected record;
  actual text;
BEGIN
  FOR expected IN
    SELECT * FROM (VALUES
      ('node_runs', 'execution_id,node_id,iteration_index,attempt',
        'tenant_id,status,leased_until,owned_by_worker,input_ref,output_ref,created_at,updated_at,retention_class'),
      ('executions', 'id',
        'tenant_id,deadline,version_pin,replay_of,status,created_at,updated_at,retention_class'),
      ('map_state', 'execution_id,node_id', 'tenant_id,fan_in_status,total_items,remaining_terminal'),
      ('connections', 'tenant_id,id', 'egress_scope,secret_ref'),
      ('audit_log', 'tenant_id,seq',
        'prev_hash,hash,actor,motif,resource,action,result,ts,retention_class'),
      ('outbox', 'id', 'payload,created_at,published_at'),
      ('signals', 'execution_id,node_id,iteration_index,attempt',
        'tenant_id,wait_deadline,key_id,expected_payload_shape')
    ) AS t(relation, pk, required)
  LOOP
    SELECT string_agg(a.attname, ',' ORDER BY k.ord) INTO actual
    FROM pg_index i, unnest(i.indkey) WITH ORDINALITY AS k(attnum, ord)
    JOIN pg_attribute a ON a.attnum = k.attnum
    WHERE i.indrelid = expected.relation::regclass AND i.indisprimary AND a.attrelid = i.indrelid;
    IF actual IS DISTINCT FROM expected.pk THEN
      problems := problems || format('%s: primary key is (%s)', expected.relation, actual);
    END IF;
    problems := problems || ARRAY(
      SELECT format('%s: missing column %s', expected.relation, c)
      FROM unnest(string_to_array(expected.required, ',')) AS c
      WHERE NOT EXISTS (SELECT FROM pg_attribute
                        WHERE attrelid = expected.relation::regclass AND attname = c));
  END LOOP;

  IF enum_range(NULL::node_run_status)::text[]
       <> ARRAY['pending', 'running', 'done', 'failed', 'cancelled', 'interrupted', 'killed'] THEN
    problems := problems || 'node_run_status is not the frozen v1 set';
  END IF;

  problems := problems || ARRAY(
    SELECT format('signals.%s looks like a stored token', attname) FROM pg_attribute
    WHERE attrelid = 'signals'::regclass AND attname ~ 'token|signature|hmac|nonce');

  problems := problems || ARRAY(
    SELECT format('%s.%s is bytea', attrelid::regclass, attname) FROM pg_attribute
    WHERE attrelid IN ('wasm_modules'::regclass, 'workflow_irs'::regclass, 'node_runs'::regclass,
                       'executions'::regclass)
      AND atttypid = 'bytea'::regtype);

  IF cardinality(problems) > 0 THEN
    RAISE EXCEPTION E'schema violations:\n%', array_to_string(problems, E'\n');
  END IF;
END
$$;
