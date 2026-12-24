#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Florian Schaal
# SPDX-License-Identifier: BUSL-1.1
# Change Date: one year after this version is published. Change License: Apache-2.0.

# Replays attacks through the real rules: CrowdSec (DET-003), Vector (DET-004), Wazuh (DET-006).
set -euo pipefail
cd "$(dirname "$0")/../platform/security"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
detection=$PWD/../../scripts/detection siem=$PWD/../../siem
expect() { diff <(printf '%s\n' "${@:2}") - || { echo "$1 does not see what it should" >&2; exit 1; }; }

vector=timberio/vector:$(sed -n 's/.*tag: \([0-9.]*\)-.*/\1/p' values/vector.yaml)-alpine
mkdir "$work/siem"
echo test | tee "$work/siem/"{password,tls.crt,tls.key} > /dev/null
docker run --rm -v "$PWD:/c:ro" -v "$work/siem:/etc/siem:ro" "$vector" \
  test /c/vector.yaml /c/vector-tests.yaml
docker run --rm -v "$siem:/c:ro" -v "$work/siem:/etc/siem:ro" "$vector" \
  validate --no-environment /c/vector.yaml

docker run --rm -v "$siem/meridian_rules.xml:/rules.xml:ro" \
  -v "$detection/events.jsonl:/events.jsonl:ro" -v "$detection/wazuh.sh:/test.sh:ro" \
  --entrypoint sh wazuh/wazuh-manager:4.14.12 /test.sh |
  expect Wazuh 110011 110033 110100 110031 110080 110100 110061 110051
echo "Wazuh: every event has its rule"

python3 - values/crowdsec.yaml "$work" <<'PYTHON'
import json, pathlib, sys, yaml

config = yaml.safe_load(open(sys.argv[1]))["config"]
work = pathlib.Path(sys.argv[2])
for kind, files in (("parsers", config["parsers"]["s01-parse"]), ("scenarios", config["scenarios"])):
    (work / kind).mkdir()
    for name, content in files.items():
        (work / kind / name).write_text(content)

def refused(second, client, status):
    fields = {"client": client, "method": "GET", "path": "/v1/me"}
    attributes = [{"key": k, "value": {"stringValue": v}} for k, v in fields.items()]
    attributes.append({"key": "status", "value": {"intValue": str(status)}})
    line = {"body": {"stringValue": "refused"}, "attributes": attributes}
    return f"2026-01-01T00:00:{second:02}.1Z stderr F {json.dumps(line)}\n"

def login(second):
    return (f'2026-01-01T00:00:{second:02}.1Z stdout F 2026-01-01 00:00:{second:02},100 WARN  '
            '[org.keycloak.events] (executor-thread-1) type="LOGIN_ERROR", realmName="meridian", '
            'clientId="gui", userId="null", ipAddress="203.0.113.4", error="user_not_found"\n')

(work / "meridian.log").write_text("".join(
    [refused(i, "203.0.113.1", 401) for i in range(30)]
    + [refused(i, "203.0.113.2", 401) for i in range(5)]
    + [refused(i // 50, "203.0.113.3", 429) for i in range(300)]))
(work / "keycloak.log").write_text("".join(login(i) for i in range(15)))
PYTHON
curl -fsSL -o "$work/cri-logs.yaml" \
  https://raw.githubusercontent.com/crowdsecurity/hub/master/parsers/s00-raw/crowdsecurity/cri-logs.yaml
docker run --rm -v "$work:/test:ro" -v "$detection/crowdsec.sh:/test.sh:ro" \
  --entrypoint sh crowdsecurity/crowdsec:v1.8.3 /test.sh |
  expect CrowdSec "203.0.113.4 meridian/logins" "203.0.113.1 meridian/credentials" \
    "203.0.113.3 meridian/flood"
echo "CrowdSec: bans the three attackers, and not the mistake"
