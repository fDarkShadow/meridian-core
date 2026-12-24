# Database

Migrations are managed by [dbmate](https://github.com/amacneil/dbmate) against Postgres 18.
Schema documentation is generated from the live schema by [tbls](https://github.com/k1LoW/tbls)
into `docs/db/`.

Every table and column here must satisfy `spec/02-data-model.md` — in particular, the reserved
columns marked 🔒 are non-negotiable from the first migration that creates their table
(`DAT-001`…`DAT-013`). Keep one migration per table or per inseparable
group of tables.

## Commands (via Taskfile)

| Command | Effect |
|---|---|
| `task db:new -- <name>` | Create a new timestamped migration file in `db/migrations/` |
| `task db:up` | Apply pending migrations |
| `task db:down` | Roll back the last migration |
| `task db:status` | Show migration status |
| `task db:dump` | Dump the current schema to `db/schema.sql` |
| `task db:test` | Run the SQL tests in `db/tests/` against the migrated database |
| `task db:docs` | Regenerate `docs/db/` from the live schema via tbls |
| `task db:docs:check` | Fail if committed docs have drifted from the live schema |

`DATABASE_URL` is read from `.env` (copy `.env.example`). `task setup` starts Postgres via
`docker-compose.yml` and applies migrations.

## Tenant isolation (DAT-001)

- Every tenant-scoped table has a `tenant_id uuid NOT NULL REFERENCES tenants (id)`, and every
  foreign key to another tenant-scoped table pairs `tenant_id` with `tenant_id`
  (`FOREIGN KEY (tenant_id, x_id) REFERENCES x (tenant_id, id)`).
- Every tenant-scoped table goes through `SELECT enable_tenant_rls('<table>')` in the migration
  that creates it. That enables and forces RLS and adds the `tenant_isolation` policy keyed on
  `SET LOCAL app.tenant_id`; unset means zero rows.
- A table without `tenant_id` must be added to the allowlist in
  `db/tests/dat_001_schema_guard.sql`, which fails CI otherwise.
- The engine connects as a member of `meridian_app`. Superusers and `BYPASSRLS` roles
  ignore RLS, so never run engine queries as the migration role.

## Roles

| Role | Purpose |
|---|---|
| `meridian_app` | Every engine query. Subject to RLS, one tenant per transaction. |
| `meridian_system` | Cross-tenant sweeps: reconciler, outbox relay, scheduler. Reads state, never writes it. |

The login role of the engine is created at deployment:

```sql
GRANT meridian_app TO meridian_engine;
GRANT meridian_system TO meridian_engine WITH INHERIT FALSE, SET TRUE;
```

Without `INHERIT FALSE`, the sweep policies would apply to every query and break tenant isolation.
