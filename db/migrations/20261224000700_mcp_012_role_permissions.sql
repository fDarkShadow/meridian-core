-- SPDX-FileCopyrightText: 2026 Florian Schaal
-- SPDX-License-Identifier: BUSL-1.1
-- Change Date: one year after this version is published. Change License: Apache-2.0.

-- migrate:up

ALTER TABLE tenants
  ADD COLUMN capture_payloads boolean NOT NULL DEFAULT false,
  ADD COLUMN agent_payloads   boolean NOT NULL DEFAULT false;
COMMENT ON COLUMN tenants.capture_payloads IS
  'SEC-010: exports the inputs and outputs of the nodes. Off unless the tenant asks for it.';
COMMENT ON COLUMN tenants.agent_payloads IS
  'MCP-014: lets an agent, and so its model, read data that can be personal. Off by default.';
GRANT UPDATE (capture_payloads, agent_payloads) ON tenants TO meridian_app;

CREATE TABLE role_permissions (
  tenant_id  uuid NOT NULL REFERENCES tenants (id),
  role       text NOT NULL,
  permission text NOT NULL,
  PRIMARY KEY (tenant_id, role, permission)
);
COMMENT ON TABLE role_permissions IS
  'MCP-010 to MCP-012: what a role of the identity provider means in this tenant. A role without a row gives nothing.';
DO $$ BEGIN PERFORM enable_tenant_rls('role_permissions'); END $$;
GRANT SELECT, INSERT, DELETE ON role_permissions TO meridian_app;

-- migrate:down

DROP TABLE role_permissions;
ALTER TABLE tenants DROP COLUMN capture_payloads, DROP COLUMN agent_payloads;
