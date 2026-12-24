#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Florian Schaal
# SPDX-License-Identifier: BUSL-1.1
# Change Date: one year after this version is published. Change License: Apache-2.0.

# Generates the secrets of an engine, of the identity provider or of the detection, and encrypts
# them for the recipient of .sops.yaml. Nothing is written in clear.
# Usage: new-secrets.sh engine|identity|security <dir>, with these variables for the two first:
#        OFFSITE_ACCESS_KEY_ID and OFFSITE_SECRET_ACCESS_KEY, for the bucket of the backups
#        TEM_PASSWORD, a secret key that can send emails, and TEM_USER, the project it belongs to
set -euo pipefail

kind=${1:?engine, identity or security}
target=${2:?the directory of the kustomization}/secrets.enc.yaml
[ "$kind" = security ] ||
  : "${OFFSITE_ACCESS_KEY_ID:?}" "${OFFSITE_SECRET_ACCESS_KEY:?}" "${TEM_USER:?}" "${TEM_PASSWORD:?}"
[ ! -e "$target" ] || { echo "$target exists. Change it with: sops $target" >&2; exit 1; }

password() { openssl rand -hex 24; }
keyring() { printf '{"keys":[{"id":"%s","key":"%s"}]}' "$(date +%Y-%m-%d)" "$(openssl rand -base64 32)"; }
# secret <name> <type> <key> <value>…
secret() {
  printf -- '---\napiVersion: v1\nkind: Secret\nmetadata:\n  name: %s\ntype: %s\nstringData:\n' "$1" "$2"
  shift 2
  while [ $# -gt 0 ]; do
    printf "  %s: '%s'\n" "$1" "${2//\'/\'\'}"
    shift 2
  done
}

offsite() {
  secret offsite Opaque \
    access-key-id "$OFFSITE_ACCESS_KEY_ID" secret-access-key "$OFFSITE_SECRET_ACCESS_KEY"
}

engine() {
  local database nats s3_id s3_key
  database=$(password) nats=$(password) s3_id=$(openssl rand -hex 10) s3_key=$(password)
  offsite
  secret postgres-engine kubernetes.io/basic-auth username meridian_engine password "$database"
  secret nats Opaque password "$nats"
  secret objects Opaque RUSTFS_ACCESS_KEY "$s3_id" RUSTFS_SECRET_KEY "$s3_key"
  secret engine Opaque \
    database-url "postgres://meridian_engine:$database@postgres-rw/meridian?sslmode=verify-full&sslrootcert=/run/secrets/meridian/postgres-ca.crt" \
    nats-password "$nats" s3-access-key-id "$s3_id" s3-secret-access-key "$s3_key" \
    tem-secret-key "$TEM_PASSWORD" \
    keyring.json "$(keyring)" signal-keys.json "$(keyring)"
}

identity() {
  offsite
  secret keycloak Opaque \
    KC_BOOTSTRAP_ADMIN_USERNAME admin KC_BOOTSTRAP_ADMIN_PASSWORD "$(password)" \
    TEM_USER "$TEM_USER" TEM_PASSWORD "$TEM_PASSWORD"
}

security() {
  secret crowdsec Opaque \
    lapi-secret "$(openssl rand -hex 40)" registration-token "$(openssl rand -hex 30)" \
    bouncer-key "$(password)"
  secret siem Opaque password "$(password)"
}

case $kind in
  engine | identity | security) ;;
  *) echo "engine, identity or security" >&2; exit 1 ;;
esac
encrypted=$("$kind" | sops encrypt --input-type yaml --output-type yaml --filename-override "$target" /dev/stdin)
printf '%s\n' "$encrypted" > "$target"
