-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- migrate:up

ALTER TABLE signals ADD COLUMN message text;
COMMENT ON COLUMN signals.message IS 'What the person who answers reads.';

CREATE TYPE email_status AS ENUM ('pending', 'sent', 'failed');

CREATE TABLE emails (
  tenant_id       uuid         NOT NULL REFERENCES tenants (id),
  execution_id    uuid         NOT NULL,
  node_id         text         NOT NULL,
  iteration_index integer      NOT NULL,
  attempt         integer      NOT NULL,
  recipient       text         NOT NULL,
  status          email_status NOT NULL DEFAULT 'pending',
  retry_count     integer      NOT NULL DEFAULT 0,
  retry_at        timestamptz  NOT NULL DEFAULT now(),
  error           text,
  created_at      timestamptz  NOT NULL DEFAULT now(),
  PRIMARY KEY (execution_id, node_id, iteration_index, attempt, recipient),
  FOREIGN KEY (tenant_id, execution_id) REFERENCES executions (tenant_id, id)
);
COMMENT ON TABLE emails IS
  'INFRA-012: who is asked to answer a signal. Written with the signal. The link is not here: it is computed when the email leaves.';
CREATE INDEX emails_pending ON emails (retry_at) WHERE status = 'pending';

ALTER TABLE egress_alerts ADD COLUMN emailed_at timestamptz;
CREATE INDEX egress_alerts_not_emailed ON egress_alerts (created_at) WHERE emailed_at IS NULL;

DO $$
BEGIN
  PERFORM enable_tenant_rls('emails');
  PERFORM enable_system_sweep('emails');
  PERFORM enable_system_sweep('egress_alerts');
END
$$;
GRANT SELECT, INSERT, UPDATE ON emails TO meridian_app;
GRANT UPDATE (emailed_at) ON egress_alerts TO meridian_app;

-- migrate:down

DROP INDEX egress_alerts_not_emailed;
DROP POLICY system_sweep ON egress_alerts;
REVOKE SELECT ON egress_alerts FROM meridian_system;
REVOKE UPDATE (emailed_at) ON egress_alerts FROM meridian_app;
ALTER TABLE egress_alerts DROP COLUMN emailed_at;
DROP TABLE emails;
DROP TYPE email_status;
ALTER TABLE signals DROP COLUMN message;
