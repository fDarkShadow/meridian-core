-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- DAT-001 (Test): meridian_system reads across tenants but cannot write state, and a role that
-- may switch to it gains nothing until it does.

BEGIN;

CREATE ROLE test_login NOLOGIN;
GRANT meridian_app TO test_login;
GRANT meridian_system TO test_login WITH INHERIT FALSE, SET TRUE;
GRANT SELECT ON outbox TO test_login;
INSERT INTO tenants (id, name) VALUES ('00000000-0000-0000-0000-00000000000a', 'a');
INSERT INTO outbox (tenant_id, subject, message_id, payload)
  VALUES ('00000000-0000-0000-0000-00000000000a', 's', 'm', '{}');

SET LOCAL ROLE test_login;
DO $$
BEGIN
  IF EXISTS (SELECT FROM outbox) THEN
    RAISE EXCEPTION 'the login role reads across tenants without SET ROLE';
  END IF;
END
$$;
RESET ROLE;

SET LOCAL ROLE meridian_system;
DO $$
BEGIN
  IF NOT EXISTS (SELECT FROM outbox) THEN
    RAISE EXCEPTION 'meridian_system cannot sweep the outbox';
  END IF;
  DELETE FROM outbox;
  IF NOT EXISTS (SELECT FROM outbox) THEN
    RAISE EXCEPTION 'meridian_system deletes a message that is not published';
  END IF;
  UPDATE outbox SET published_at = now();
  DELETE FROM outbox;
  IF EXISTS (SELECT FROM outbox) THEN
    RAISE EXCEPTION 'meridian_system cannot trim the outbox';
  END IF;
  BEGIN
    UPDATE node_runs SET status = 'done';
    RAISE EXCEPTION 'meridian_system can write execution state';
  EXCEPTION WHEN insufficient_privilege THEN NULL;
  END;
END
$$;

ROLLBACK;
