#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Florian Schaal
# SPDX-License-Identifier: BUSL-1.1
# Change Date: one year after this version is published. Change License: Apache-2.0.

# Builds every kustomization as Argo CD does and checks it against the schemas. Secrets that do not
# exist yet are generated for a throwaway key, and removed.
set -euo pipefail
cd "$(dirname "$0")/../.."

work=$(mktemp -d)
created=()
cleanup() { rm -rf "$work" "${created[@]}"; }
trap cleanup EXIT

age-keygen -o "$work/key" 2> "$work/recipient"
recipient=$(sed -n 's/^Public key: //p' "$work/recipient")
sed -e "s/^\( *age: \).*/\1$recipient/" -e "s/path_regex: .*/path_regex: enc/" .sops.yaml > "$work/sops.yaml"
export SOPS_CONFIG=$work/sops.yaml SOPS_AGE_KEY_FILE=$work/key
export OFFSITE_ACCESS_KEY_ID=id OFFSITE_SECRET_ACCESS_KEY=key TEM_USER=user TEM_PASSWORD=password

schemas='https://raw.githubusercontent.com/datreeio/CRDs-catalog/main/{{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json'
check() {
  kubeconform -strict -summary -kubernetes-version 1.36.0 \
    -schema-location default -schema-location "$schemas" "$@"
}

check infra/argocd/root.yaml infra/argocd/apps
example=infra/tenants/validate-$$
created+=("$example")
infra/scripts/new-tenant.sh "${example##*/}" > /dev/null

for dir in infra/platform/gateway infra/platform/identity infra/shared infra/tenants/*/; do
  dir=${dir%/}
  echo "$dir"
  if [ -e "$dir/secrets.yaml" ] && [ ! -e "$dir/secrets.enc.yaml" ]; then
    kind=engine
    [ "$dir" != infra/platform/identity ] || kind=identity
    created+=("$dir/secrets.enc.yaml")
    infra/scripts/new-secrets.sh "$kind" "$dir"
  fi
  kustomize build --enable-alpha-plugins --enable-exec "$dir" > "$work/built.yaml"
  check "$work/built.yaml"
done
