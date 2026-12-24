#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Florian Schaal
# SPDX-License-Identifier: BUSL-1.1
# Change Date: one year after this version is published. Change License: Apache-2.0.

# Writes the directory of an isolated tenant (INFRA-010). Commit it: Argo CD does the rest.
# Usage: new-tenant.sh <name> [<tenant id>], with the variables of new-secrets.sh
#        The id is that of a tenant that moves from another engine.
set -euo pipefail

name=${1:?the name of the tenant}
id=${2:-$(cat /proc/sys/kernel/random/uuid)}
[[ $name =~ ^[a-z][a-z0-9-]{0,40}[a-z0-9]$ ]] || { echo "$name cannot name a namespace" >&2; exit 1; }
infra=$(cd "$(dirname "$0")/.." && pwd)
directory=$infra/tenants/$name
[ ! -e "$directory" ] || { echo "$directory exists" >&2; exit 1; }

mkdir "$directory"
for file in "$infra"/tenant-template/*; do
  sed "s/@NAME@/$name/g; s/@ID@/$id/g" "$file" > "$directory/$(basename "$file")"
done
"$infra/scripts/new-secrets.sh" engine "$directory" || { rm -r "$directory"; exit 1; }
echo "    - { group: gateway.networking.k8s.io, kind: HTTPRoute, namespace: tenant-$name }" \
  >> "$infra/platform/security/grant.yaml"
echo "$id"
