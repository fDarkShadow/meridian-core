# Infrastructure

Git describes the whole platform, and Argo CD applies it (ADR 0004). To move to another provider,
create the machines there, run the bootstrap again and restore the data (`INFRA-001`).

| Path | Content |
|---|---|
| `cluster/` | What exists before Argo CD: kubeadm, the audit policy, the bootstrap |
| `argocd/` | One `Application` for each part of the platform, and `root.yaml` that applies them |
| `platform/` | Cilium, the gateway, the identity provider, the detection |
| `siem/` | The machine that correlates the alerts, outside the cluster |
| `engine/` | One complete engine: API, workers, Postgres, NATS, RustFS, network policies |
| `shared/` | The engine of the tenants that share one, and those tenants |
| `tenants/` | One directory for each isolated tenant |
| `components/` | The version that runs, and what an isolated tenant adds |
| `BACKUPS.md` | What a disaster costs, and the restore |
| `scripts/` | `new-secrets.sh`, `new-tenant.sh`, and `validate.sh` and `test-detection.sh` that the CI runs |

`meridian.example.com`, the bucket `meridian-backups` and the recipient in `.sops.yaml` are
placeholders to replace before the first deployment.

## First deployment

1. Create three machines in one private network, **in an anti-affinity group of the provider**, so
   that two of them never share a hypervisor (`INFRA-003`). Give each one a disk for etcd that
   nothing else uses. A StorageClass for local or network volumes has to be the default one.
2. Create the platform key with `age-keygen`. Put its public key in `.sops.yaml`. Keep two offline
   copies of the private key: **without it, the secrets are lost, and those in a backup too**
   (ADR 0006).
3. On each machine, copy `cluster/audit-policy.yaml` to `/etc/kubernetes/audit/policy.yaml`,
   `cluster/patches/` to `/etc/kubernetes/patches/`, and an `EncryptionConfiguration` for the
   secrets to `/etc/kubernetes/encryption/config.yaml`. Then run
   `kubeadm init --config cluster/kubeadm.yaml --upload-certs`, and `kubeadm join --control-plane`
   on the two others.
4. Generate the secrets and commit the encrypted files:

   ```bash
   export OFFSITE_ACCESS_KEY_ID=… OFFSITE_SECRET_ACCESS_KEY=…   # a bucket at another provider
   export TEM_USER=… TEM_PASSWORD=…                             # Scaleway TEM: project and key
   infra/scripts/new-secrets.sh engine infra/shared
   infra/scripts/new-secrets.sh identity infra/platform/identity
   infra/scripts/new-secrets.sh security infra/platform/security
   ```

5. Install the machine of the SIEM (`siem/README.md`).
6. Run `infra/cluster/bootstrap.sh <age private key file>`.
7. Point the DNS names at the address of the gateway: `kubectl -n gateway get gateway public`.

## Releases

The CI pushes `core` and `migrations` with the commit as their tag. A release is a commit that
changes both tags, and Argo CD runs the migrations before the new version starts:

```bash
cd infra/components/release
kustomize edit set image ghcr.io/fdarkshadow/meridian-core/{core,migrations}=:<commit>
```

## A tenant on the shared engine

Copy `shared/tenants/example/` with its name and a new identifier, and add the copy to
`shared/kustomization.yaml`: a job creates the tenant after the migrations.
Its users get the attribute `tenant_id` in the identity provider, and one of its roles.

## An isolated tenant

`INFRA-010`: its own namespace, network, Postgres, NATS, RustFS, keys, quota and MCP server.

```bash
infra/scripts/new-tenant.sh acme   # with the variables of the first deployment
git add infra/tenants/acme infra/platform/security/grant.yaml && git commit && git push
```

A tenant that needs machines of its own gets labelled and tainted nodes, and a patch in its
directory that puts its pods there.

## Moving a tenant

`INFRA-014`: from the shared engine to its own, or to another region or provider. The tenant is
stopped during the move, and its running executions are killed.

1. Create the new place with `new-tenant.sh acme <id of the tenant>`, without
   `components/create-tenant` in its `kustomization.yaml`.
2. Write one file for each of the two places. `kubectl port-forward` gives access to Postgres and to
   the object store, and nothing is written on the way:

   ```json
   {
     "owner_database_url_file": "owner-url",
     "objects": { "type": "s3", "endpoint": "http://localhost:9000", "bucket": "meridian",
                  "access_key_id_file": "id", "secret_access_key_file": "key", "allow_http": true },
     "keyring_file": "keyring.json"
   }
   ```

3. Freeze, copy, point the DNS name and the users at the new place, then open it:

   ```bash
   meridian-core freeze-tenant --at from.json --tenant <id> --motif "moves to its own engine"
   meridian-core move-tenant --from from.json --to to.json --tenant <id>
   meridian-core unfreeze-tenant --at to.json --tenant <id>
   ```

The source stays frozen and complete. To go back, unfreeze it instead of the target.

## Detection

`platform/security/` watches from four places, and Vector sends what they see to the SIEM:

| Source | Sees | Does |
|---|---|---|
| Tetragon (`DET-002`) | The kernel: a program, a connection or a debugger that the engine never uses; changes to the files of the nodes | Kills the process in the pods of the engine |
| CrowdSec (`DET-003`) | The refusals of the API and the failed logins, with the address of the client | Bans the address at the gateway |
| Postgres and RustFS (`DET-006`) | Reads and logins that are not those of the engine | Reports |
| The engine (`DET-001`) | Abnormal egress of a tenant, and the audit trail | Reports, and writes to the operators |

- **First deployment.** Tetragon kills from the start. If a pod of the engine never starts, look
  for `program_blocked` in the SIEM, and switch the policy to observation:
  `tetra tracingpolicy set-mode engine-programs monitor`.
- **The bouncer** is a community project that its author does not call ready for production. The
  gateway refuses every request when no replica of it answers. To do without it, remove the filter
  `ExternalAuth` of the three routes.
- **Unban an address:** `kubectl -n security exec deploy/crowdsec-lapi -- cscli decisions delete --ip <ip>`.
- **What it does not see.** Someone who has the password of the engine and also gives its
  application name reads the database without an alert. The network policies leave that possible
  only from a pod of the engine, where Tetragon lets no other program start.

## Growth

Three nodes hold everything at first (`INFRA-013`). Each step only adds machines:

1. **Workers.** They need nodes of their own from the start in production, because the nodes run the
   code of tenants (`INFRA-005`):
   `kubeadm join`, then `kubectl label node <n> workload=wasm` and
   `kubectl taint node <n> workload=wasm:NoSchedule`.
2. **Data.** Join three nodes, then move Postgres, NATS and RustFS one instance at a time: cordon a
   shared node, delete one instance with its volume, and wait until it is in sync.
3. **Control plane.** When nothing else runs there, give the three first nodes back their taint:
   `kubectl taint node <n> node-role.kubernetes.io/control-plane:NoSchedule`.

## Network

A namespace starts closed: `platform/gateway/default-deny.yaml` lets its pods resolve names and
nothing else, and each flow is then opened by name. The namespaces `kube-system`, `argocd`,
`cert-manager`, `cnpg-system` and `security` are outside that rule: they need the API server and the
network of the nodes, and no tenant code runs there.
