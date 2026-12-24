# Backups and restore

`INFRA-011`. Everything leaves the cluster and the provider, for one bucket at Scaleway.

| What | How | How often |
|---|---|---|
| Postgres | WAL archived by CloudNativePG, and a full backup | Continuously: a segment leaves when it is full, and after 5 minutes at the latest. The backup is daily |
| Objects | `infra/engine/mirror.yaml` copies what is new | Every 5 minutes |
| Cluster, keys | In Git, encrypted with the age key | Each commit |

NATS is not saved: it holds nothing that Postgres does not (`INV-002`).

## What to expect

| | Loss of a node | Loss of the cluster or of the provider |
|---|---|---|
| **RPO**, what is lost | Nothing: a commit is on two instances | 5 to 10 minutes: the oldest of the last WAL segment and the last complete copy of the objects |
| **RTO**, how long it takes | Under a minute, by itself | To measure in the first drill. Goal: 2 hours, most of it to create the machines and copy the objects |

These numbers come from the configuration. **A drill has to measure them before the first customer**,
and again every six months.

## The bucket

- Object lock or versioning, so that a stolen key cannot erase the backups.
- A lifecycle rule that deletes `*/objects/payloads/` after 60 days: 30 days of retention in the
  engine, and 30 days during which Postgres can go back. Never one on `*/objects/modules/`, which
  the workflows still use.
- Data that a tenant had erased stays in the backups until then.

## Restore

1. Build the cluster again as in `README.md`, with the same age key, but stop Argo CD from starting
   the engine: `replicas: 0` on `api`, `control` and `worker` in `components/release`.
2. Read the point that the objects can serve. **A later one would leave rows that refer to objects
   that nobody has:**

   ```bash
   rclone cat offsite:meridian-backups/shared/objects-synced-at     # 2026-12-24T03:05:00Z
   ```

3. Copy the objects back: `rclone copy offsite:meridian-backups/shared/objects source:meridian`.
4. Replace `bootstrap` in the `Cluster` with a recovery, and give the new one another `serverName`,
   so that it does not write over the archive it reads:

   ```yaml
   bootstrap:
     recovery:
       source: before
       database: meridian
       owner: meridian_owner
       recoveryTarget:
         targetTime: "2026-12-24T03:05:00Z"
   externalClusters:
     - name: before
       plugin:
         name: barman-cloud.cloudnative-pg.io
         parameters: { barmanObjectName: offsite, serverName: postgres }
   plugins:
     - name: barman-cloud.cloudnative-pg.io
       isWALArchiver: true
       parameters: { barmanObjectName: offsite, serverName: postgres-2 }
   ```

5. Check that no reference is lost: `meridian-core check-objects --config config.json`. It prints the
   missing objects and fails when there is one.
6. Start the engine again. The executions that were running continue where the database says they
   were: what they did after that point happens again (`INV-005`).

Write in the report of the drill the times of steps 1 to 6, and the difference between the incident
and the restored point.
