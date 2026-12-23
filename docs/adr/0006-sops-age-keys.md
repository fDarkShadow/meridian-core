# 0006 — SOPS and age protect the master key and platform secrets

- **Status:** Accepted, 2026-12-23
- **Decided by:** Florian Schaal
- **Amends:** `SEC-003`, `SEC-005`

## Context

`SEC-003` required the key-encryption key (KEK) to live in a KMS or an HSM. That adds a provider
dependency to a platform meant to be portable, and a paid service from day one.

## Decision

The KEK and the platform secrets are committed to Git encrypted with SOPS, for age recipients.
Argo CD decrypts them at deployment. The engine reads the KEK from a mounted file, never from an
environment variable. Tenant secrets keep envelope encryption: a key per tenant, wrapped by the
KEK.

## Consequences

- Kept: cryptographic isolation per tenant, KEK rotation without re-encrypting secrets, no
  dependency on a cloud provider.
- Lost: the KEK exists in host memory instead of staying inside an HSM, and no provider-side log
  records each use of the key.
- The age private key becomes the root of trust. It is held by the cluster and in one offline
  copy. Losing every copy makes tenant secrets unrecoverable; leaking it exposes the KEK.
- The KEK sits behind an interface, so a KMS can replace it later.
