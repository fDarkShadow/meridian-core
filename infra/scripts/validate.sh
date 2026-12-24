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
grant=infra/platform/security/grant.yaml
cp "$grant" "$work/grant.yaml"
cleanup() {
  cp "$work/grant.yaml" "$grant"
  rm -rf "$work" "${created[@]}"
}
trap cleanup EXIT

age-keygen -o "$work/key" 2> "$work/recipient"
recipient=$(sed -n 's/^Public key: //p' "$work/recipient")
sed -e "s/^\( *age: \).*/\1$recipient/" -e "s/path_regex: .*/path_regex: enc/" .sops.yaml > "$work/sops.yaml"
export SOPS_CONFIG=$work/sops.yaml SOPS_AGE_KEY_FILE=$work/key
export OFFSITE_ACCESS_KEY_ID=id OFFSITE_SECRET_ACCESS_KEY=key TEM_USER=user TEM_PASSWORD=password

# The catalog below does not know the policies of Tetragon.
tetragon=$(sed -n 's/^ *targetRevision: \([0-9].*\)/v\1/p' infra/argocd/apps/tetragon.yaml)
curl -fsSL "https://raw.githubusercontent.com/cilium/tetragon/$tetragon/pkg/k8s/apis/cilium.io/client/crds/v1alpha1/cilium.io_tracingpolicies.yaml" |
  python3 -c '
import json, sys, yaml
def close(schema):
    if isinstance(schema, dict):
        if "properties" in schema:
            schema.setdefault("additionalProperties", False)
        for value in schema.values():
            close(value)
    elif isinstance(schema, list):
        for value in schema:
            close(value)
schema = yaml.safe_load(sys.stdin)["spec"]["versions"][0]["schema"]["openAPIV3Schema"]
close(schema["properties"]["spec"])
json.dump(schema, sys.stdout)' > "$work/tracingpolicy.json"

schemas='https://raw.githubusercontent.com/datreeio/CRDs-catalog/main/{{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json'
check() {
  kubeconform -strict -summary -kubernetes-version 1.36.0 \
    -schema-location default -schema-location "$schemas" \
    -schema-location "$work/{{.ResourceKind}}.json" "$@"
}

check infra/argocd/root.yaml infra/argocd/apps
example=infra/tenants/validate-$$
created+=("$example")
infra/scripts/new-tenant.sh "${example##*/}" > /dev/null

for dir in infra/platform/{gateway,identity,security} infra/shared infra/tenants/*/; do
  dir=${dir%/}
  echo "$dir"
  if [ -e "$dir/secrets.yaml" ] && [ ! -e "$dir/secrets.enc.yaml" ]; then
    kind=engine
    case $dir in infra/platform/*) kind=${dir##*/} ;; esac
    created+=("$dir/secrets.enc.yaml")
    infra/scripts/new-secrets.sh "$kind" "$dir"
  fi
  kustomize build --enable-alpha-plugins --enable-exec "$dir" > "$work/built.yaml"
  check "$work/built.yaml"
done
