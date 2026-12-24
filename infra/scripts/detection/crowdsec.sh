#!/bin/sh
# SPDX-FileCopyrightText: 2026 Florian Schaal
# SPDX-License-Identifier: BUSL-1.1
# Change Date: one year after this version is published. Change License: Apache-2.0.

# In the image of CrowdSec: replays logs, and prints who does what.
set -eu
cp -r /staging/etc/crowdsec /etc/
cd /etc/crowdsec
rm -rf parsers/s00-raw/* parsers/s01-parse/* scenarios postoverflows
mkdir -p /var/lib/crowdsec/data parsers/s00-raw parsers/s01-parse
cp /test/cri-logs.yaml parsers/s00-raw/
cp /test/parsers/* parsers/s01-parse/
cp -r /test/scenarios scenarios
cscli machines add test --auto --force > /dev/null 2>&1
for log in /test/*.log; do
  timeout -k 2 -s INT 20 crowdsec -c config.yaml -dsn "file://$log" -type containerd \
    -label "program:$(basename "$log" .log)" > /tmp/out 2>&1 || true
  sed -n "s/.*msg=\"Ip \(\S*\) performed '\(\S*\)'.*/\1 \2/p" /tmp/out
done
