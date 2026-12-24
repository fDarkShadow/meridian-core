#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Florian Schaal
# SPDX-License-Identifier: BUSL-1.1
# Change Date: one year after this version is published. Change License: Apache-2.0.

# Usage: license-headers.sh [--fix]   Checks, or adds, the BSL header in every source file.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

lines=(
  "SPDX-FileCopyrightText: 2026 Florian Schaal"
  "SPDX-License-Identifier: BUSL-1.1"
  "Change Date: one year after this version is published. Change License: Apache-2.0."
)

prefix_of() {
  case $1 in
    *.rs | *.wit) echo "//" ;;
    *.sql) echo "--" ;;
    *) echo "#" ;;
  esac
}

missing=0
while IFS= read -r file; do
  prefix=$(prefix_of "$file")
  header=$(printf -- "$prefix %s\n" "${lines[@]}")
  # A shebang or a Dockerfile syntax directive has to stay on the first line.
  first=$(head -n 1 "$file")
  offset=0
  [[ $first == '#!'* || $first == '# syntax='* ]] && offset=1
  if [[ $(tail -n +$((offset + 1)) "$file" | head -n 3) == "$header" ]]; then
    continue
  fi
  if [[ ${1:-} == --fix ]]; then
    { head -n "$offset" "$file"; echo "$header"; echo; tail -n +$((offset + 1)) "$file"; } > "$file.tmp"
    cat "$file.tmp" > "$file"
    rm "$file.tmp"
  else
    echo "missing BSL header: $file" >&2
    missing=1
  fi
done < <(git ls-files --cached --others --exclude-standard -- \
  '*.rs' '*.wit' '*.sql' '*.sh' '*.hcl' '*.Dockerfile' '*.toml' '*.yml' '*.yaml' \
  ':!:*.sops.yaml')

if ((missing)); then
  echo "run scripts/license-headers.sh --fix" >&2
  exit 1
fi
