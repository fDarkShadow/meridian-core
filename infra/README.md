# Infrastructure

Git describes the whole platform, and Argo CD applies it (ADR 0004). To move to another provider,
create the machines there, run the bootstrap again and restore the data (`INFRA-001`).

| Path | Content |
|---|---|
| `cluster/` | What exists before Argo CD: kubeadm, the audit policy, the bootstrap |
| `argocd/` | One `Application` for each part of the platform, and `root.yaml` that applies them |
| `platform/` | Cilium, the gateway, the identity provider |
| `engine/` | One complete engine: API, workers, Postgres, NATS, RustFS, network policies |
| `shared/` | The engine of the tenants that share one |
| `scripts/` | `new-secrets.sh`, and `validate.sh` that the CI runs |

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
   infra/scripts/new-secrets.sh engine infra/shared
   TEM_USER=… TEM_PASSWORD=… infra/scripts/new-secrets.sh identity infra/platform/identity
   ```

5. Run `infra/cluster/bootstrap.sh <age private key file>`.
6. Point the DNS names at the address of the gateway: `kubectl -n gateway get gateway public`.

## Releases

The CI pushes `core` and `migrations` with the commit as their tag. A release is a commit that
changes both tags, and Argo CD runs the migrations before the new version starts:

```bash
cd infra/engine
kustomize edit set image ghcr.io/fdarkshadow/meridian-core/{core,migrations}=:<commit>
```

## A tenant on the shared engine

Add its name and its identifier to `shared/tenants.yaml`: a job creates it after the migrations.
Its users get the attribute `tenant_id` in the identity provider, and one of its roles.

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
