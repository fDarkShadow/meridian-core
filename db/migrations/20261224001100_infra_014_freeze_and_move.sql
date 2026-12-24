-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- migrate:up

ALTER TABLE tenants ADD COLUMN frozen_at timestamptz;
COMMENT ON COLUMN tenants.frozen_at IS
  'INFRA-014: nothing starts and nothing changes for this tenant until the platform unfreezes it.';

GRANT SELECT (id, frozen_at) ON tenants TO meridian_system;
CREATE POLICY system_sweep ON tenants FOR SELECT TO meridian_system USING (true);

CREATE FUNCTION refuse_when_frozen() RETURNS trigger
  LANGUAGE plpgsql
  AS $$
DECLARE
  tenant uuid := CASE WHEN TG_OP = 'DELETE' THEN OLD.tenant_id ELSE NEW.tenant_id END;
  frozen timestamptz;
BEGIN
  -- The lock makes a freeze wait for the changes that did not see it.
  SELECT frozen_at INTO frozen FROM tenants WHERE id = tenant FOR SHARE;
  IF frozen IS NOT NULL THEN
    RAISE EXCEPTION 'the tenant is frozen' USING ERRCODE = 'MF001';
  END IF;
  RETURN CASE WHEN TG_OP = 'DELETE' THEN OLD ELSE NEW END;
END
$$;

CREATE TRIGGER executions_frozen BEFORE INSERT ON executions
  FOR EACH ROW EXECUTE FUNCTION refuse_when_frozen();
CREATE TRIGGER trigger_events_frozen BEFORE INSERT ON trigger_events
  FOR EACH ROW EXECUTE FUNCTION refuse_when_frozen();
CREATE TRIGGER workflows_frozen BEFORE INSERT OR UPDATE OR DELETE ON workflows
  FOR EACH ROW EXECUTE FUNCTION refuse_when_frozen();
CREATE TRIGGER workflow_versions_frozen BEFORE INSERT ON workflow_versions
  FOR EACH ROW EXECUTE FUNCTION refuse_when_frozen();
CREATE TRIGGER wasm_modules_frozen BEFORE INSERT ON wasm_modules
  FOR EACH ROW EXECUTE FUNCTION refuse_when_frozen();
CREATE TRIGGER connections_frozen BEFORE INSERT OR UPDATE OR DELETE ON connections
  FOR EACH ROW EXECUTE FUNCTION refuse_when_frozen();
CREATE TRIGGER secrets_frozen BEFORE INSERT OR UPDATE OR DELETE ON secrets
  FOR EACH ROW EXECUTE FUNCTION refuse_when_frozen();
CREATE TRIGGER triggers_frozen BEFORE INSERT OR UPDATE OR DELETE ON triggers
  FOR EACH ROW EXECUTE FUNCTION refuse_when_frozen();
CREATE TRIGGER role_permissions_frozen BEFORE INSERT OR DELETE ON role_permissions
  FOR EACH ROW EXECUTE FUNCTION refuse_when_frozen();

-- A tenant that moves keeps its audit chain. Only the owner of the table can bring one, and
-- `move-tenant` verifies it before it commits.
CREATE OR REPLACE FUNCTION audit_log_chain() RETURNS trigger
  LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
  AS $$
DECLARE
  head audit_heads;
BEGIN
  IF NEW.hash IS NOT NULL AND current_setting('app.moving_tenant', true) = NEW.tenant_id::text
    AND session_user = (
    SELECT pg_get_userbyid(relowner) FROM pg_class WHERE oid = 'audit_log'::regclass)
  THEN
    RETURN NEW;
  END IF;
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

-- migrate:down

CREATE OR REPLACE FUNCTION audit_log_chain() RETURNS trigger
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
DROP TRIGGER role_permissions_frozen ON role_permissions;
DROP TRIGGER triggers_frozen ON triggers;
DROP TRIGGER secrets_frozen ON secrets;
DROP TRIGGER connections_frozen ON connections;
DROP TRIGGER wasm_modules_frozen ON wasm_modules;
DROP TRIGGER workflow_versions_frozen ON workflow_versions;
DROP TRIGGER workflows_frozen ON workflows;
DROP TRIGGER trigger_events_frozen ON trigger_events;
DROP TRIGGER executions_frozen ON executions;
DROP FUNCTION refuse_when_frozen();
DROP POLICY system_sweep ON tenants;
REVOKE SELECT (id, frozen_at) ON tenants FROM meridian_system;
ALTER TABLE tenants DROP COLUMN frozen_at;
