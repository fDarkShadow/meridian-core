#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Florian Schaal
# SPDX-License-Identifier: BUSL-1.1
# Change Date: one year after this version is published. Change License: Apache-2.0.

# Usage: check-cla.sh <github-login> <signatories-file>
set -euo pipefail

login=$1
signatories=$2

if [[ $login == "dependabot[bot]" ]]; then
  exit 0
fi
if grep -v '^#' "$signatories" | grep -qixF -- "$login"; then
  exit 0
fi
echo "$login has not signed the contributor license agreement: see legal/CLA.md" >&2
exit 1
