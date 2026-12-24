#!/bin/sh
# SPDX-FileCopyrightText: 2026 Florian Schaal
# SPDX-License-Identifier: BUSL-1.1
# Change Date: one year after this version is published. Change License: Apache-2.0.

# In the image of the manager, without its indexer: prints the rule that each event triggers.
set -eu
cp -a /var/ossec/data_tmp/permanent/. /var/ossec/data_tmp/exclusion/. /
install -o root -g wazuh -m 660 /rules.xml /var/ossec/etc/rules/meridian_rules.xml
/var/ossec/bin/wazuh-analysisd -t > /tmp/check 2>&1 || { cat /tmp/check >&2; exit 1; }
/var/ossec/bin/wazuh-db
/var/ossec/bin/wazuh-analysisd 2> /dev/null
while [ ! -S /var/ossec/queue/sockets/logtest ]; do sleep 1; done
sleep 2
/var/ossec/bin/wazuh-logtest < /events.jsonl 2>&1 | sed -n "s/^\tid: '\(.*\)'/\1/p"
