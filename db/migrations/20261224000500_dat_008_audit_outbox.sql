-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- migrate:up

CREATE TABLE audit_heads (
  tenant_id uuid       PRIMARY KEY REFERENCES tenants (id),
  seq       bigint     NOT NULL,
  hash      sha256_hex NOT NULL
);
COMMENT ON TABLE audit_heads IS
  'OBS-002: last link of each tenant''s chain. Its row lock serializes audit inserts per tenant.';

CREATE TABLE audit_log (
  tenant_id       uuid            NOT NULL REFERENCES tenants (id),
  seq             bigint          NOT NULL,
  ts              timestamptz     NOT NULL,
  actor           text            NOT NULL,
  action          text            NOT NULL,
  resource        text            NOT NULL,
  result          text            NOT NULL CHECK (result IN ('success', 'denied', 'failure')),
  motif           text            CHECK (btrim(motif) <> ''),
  trace_id        text,
  prev_hash       sha256_hex      NOT NULL,
  hash            sha256_hex      NOT NULL,
  retention_class retention_class NOT NULL DEFAULT 'audit',
  PRIMARY KEY (tenant_id, seq),
  CONSTRAINT audit_log_actor CHECK (
    actor ~ '^(user:[^@]+|agent:[^@]+@user:[^@]+|system:[a-z_-]+|ttl_exceeded)$'),
  CONSTRAINT audit_log_motif_for_kill CHECK (action NOT LIKE '%:kill' OR motif IS NOT NULL)
);
COMMENT ON TABLE audit_log IS
  'DAT-008: append-only, hash-chained per tenant, written in the transaction of the audited action.';

CREATE FUNCTION audit_entry_hash(e audit_log) RETURNS text
  LANGUAGE sql STABLE
  AS $$
  SELECT encode(sha256(convert_to(jsonb_build_array(
    e.prev_hash, e.tenant_id, e.seq, (extract(epoch FROM e.ts) * 1000000)::bigint,
    e.actor, e.action, e.resource, e.result, e.motif, e.trace_id)::text, 'UTF8')), 'hex')
$$;

CREATE FUNCTION audit_log_chain() RETURNS trigger
  LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
  AS $$
DECLARE
  head audit_heads;
BEGIN
  INSERT INTO audit_heads VALUES (NEW.tenant_id, 0, repeat('0', 64)) ON CONFLICT DO NOTHING;
  SELECT * INTO STRICT head FROM audit_heads WHERE tenant_id = NEW.tenant_id FOR UPDATE;
  NEW.seq := head.seq + 1;
  NEW.ts := clock_timestamp();
  NEW.prev_hash := head.hash;
  NEW.hash := audit_entry_hash(NEW);
  UPDATE audit_heads SET seq = NEW.seq, hash = NEW.hash WHERE tenant_id = NEW.tenant_id;
  RETURN NEW;
END
$$;
CREATE TRIGGER audit_log_chain BEFORE INSERT ON audit_log
  FOR EACH ROW EXECUTE FUNCTION audit_log_chain();

CREATE FUNCTION audit_log_is_append_only() RETURNS trigger
  LANGUAGE plpgsql
  AS $$
BEGIN
  RAISE EXCEPTION 'audit_log is append-only' USING ERRCODE = 'insufficient_privilege';
END
$$;
CREATE TRIGGER audit_log_append_only BEFORE UPDATE OR DELETE OR TRUNCATE ON audit_log
  FOR EACH STATEMENT EXECUTE FUNCTION audit_log_is_append_only();

CREATE FUNCTION audit_first_broken_seq() RETURNS bigint
  LANGUAGE sql STABLE
  AS $$
  WITH linked AS (
    SELECT a AS entry, a.seq, a.hash, a.prev_hash,
           lag(a.hash, 1, repeat('0', 64)::sha256_hex) OVER w AS expected_prev,
           row_number() OVER w AS expected_seq
    FROM audit_log a WHERE a.tenant_id = current_tenant_id()
    WINDOW w AS (ORDER BY a.seq)
  ), broken AS (
    SELECT expected_seq AS seq FROM linked
    WHERE seq <> expected_seq OR prev_hash <> expected_prev OR hash <> audit_entry_hash(entry)
    UNION ALL
    SELECT h.seq FROM audit_heads h WHERE h.tenant_id = current_tenant_id()
      AND NOT EXISTS (SELECT FROM linked l WHERE l.seq = h.seq AND l.hash = h.hash)
  )
  SELECT min(seq) FROM broken
$$;
COMMENT ON FUNCTION audit_first_broken_seq() IS
  'OBS-001: verifies the chain of the current tenant. NULL when it is intact.';

CREATE TABLE outbox (
  id           bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  tenant_id    uuid        NOT NULL REFERENCES tenants (id),
  subject      text        NOT NULL,
  message_id   text        NOT NULL,
  payload      jsonb       NOT NULL,
  created_at   timestamptz NOT NULL DEFAULT now(),
  published_at timestamptz
);
COMMENT ON TABLE outbox IS
  'DAT-009: written with the state change, published to NATS afterwards by the relay.';
CREATE INDEX outbox_unpublished ON outbox (id) WHERE published_at IS NULL;
CREATE INDEX outbox_published ON outbox (published_at) WHERE published_at IS NOT NULL;

DO $$
BEGIN
  PERFORM enable_tenant_rls('audit_heads');
  PERFORM enable_tenant_rls('audit_log');
  PERFORM enable_tenant_rls('outbox');
  PERFORM enable_system_sweep('outbox');
END
$$;
CREATE POLICY system_publish ON outbox FOR UPDATE TO meridian_system USING (true) WITH CHECK (true);
CREATE POLICY system_trim ON outbox FOR DELETE TO meridian_system USING (published_at IS NOT NULL);
GRANT SELECT ON audit_heads TO meridian_app;
GRANT SELECT, INSERT ON audit_log TO meridian_app;
GRANT INSERT ON outbox TO meridian_app;
GRANT UPDATE (published_at), DELETE ON outbox TO meridian_system;

-- migrate:down

DROP TABLE outbox;
DROP FUNCTION audit_first_broken_seq();
DROP TABLE audit_log CASCADE;
DROP FUNCTION IF EXISTS audit_entry_hash;
DROP FUNCTION audit_log_chain();
DROP FUNCTION audit_log_is_append_only();
DROP TABLE audit_heads;
