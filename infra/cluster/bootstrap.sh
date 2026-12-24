#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Florian Schaal
# SPDX-License-Identifier: BUSL-1.1
# Change Date: one year after this version is published. Change License: Apache-2.0.

# From an empty control plane to GitOps. Argo CD manages everything afterwards, itself included.
# Usage: bootstrap.sh <age private key file>
set -euo pipefail
cd "$(dirname "$0")/.."

age_key=${1:?the file of the age private key}
version_of() { sed -n "s/^ *targetRevision: \([0-9][^ ]*\)$/\1/p" "argocd/apps/$1.yaml"; }

gateway_api=$(sed -n 's/^ *targetRevision: \(v[^ ]*\)$/\1/p' argocd/apps/gateway-api.yaml)
kubectl apply --server-side \
  -k "https://github.com/kubernetes-sigs/gateway-api//config/crd/experimental?ref=$gateway_api"

helm upgrade --install cilium oci://quay.io/cilium/charts/cilium \
  --version "$(version_of cilium)" --namespace kube-system \
  --values platform/cilium/values.yaml --wait

kubectl create namespace argocd --dry-run=client -o yaml | kubectl apply -f -
kubectl -n argocd create secret generic sops-age --from-file=keys.txt="$age_key" \
  --dry-run=client -o yaml | kubectl apply -f -
helm upgrade --install argocd oci://ghcr.io/argoproj/argo-helm/argo-cd \
  --version "$(version_of argocd)" --namespace argocd --values argocd/values.yaml --wait

kubectl apply -f argocd/root.yaml
