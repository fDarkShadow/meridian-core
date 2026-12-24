# The SIEM

`DET-004`: one machine, **outside the cluster and in another account of the provider**. Whoever
takes the cluster can stop the alerts, and cannot erase those already sent.

1. Install Wazuh 4.14, all in one: <https://documentation.wazuh.com/4.14/quickstart.html>. Keep its
   dashboard on a private network.
2. Add the rules, and the file to read in `/var/ossec/etc/ossec.conf`:

   ```bash
   install -o root -g wazuh -m 660 meridian_rules.xml /var/ossec/etc/rules/
   install -o vector -g wazuh -m 750 -d /var/ossec/logs/meridian
   ```

   ```xml
   <localfile>
     <log_format>json</log_format>
     <location>/var/ossec/logs/meridian/%Y-%m-%d.json</location>
   </localfile>
   ```

3. Install Vector with `vector.yaml` as `/etc/vector/vector.yaml`, and in `/etc/siem`:
   `tls.crt` and `tls.key` for its name (Let's Encrypt works), and `password`, the one of the
   secret `siem`: `sops infra/platform/security/secrets.enc.yaml` shows it.
4. Open the port 6000 to the addresses of the nodes, and nothing else.
5. Have the alerts of level 12 and more sent by email, in the block `<global>` of `ossec.conf`.

`meridian_rules.xml` gives a level to each event. An intrusion followed by data that leaves within
the hour has the highest one, 15. `infra/scripts/test-detection.sh` replays such events through the
rules.
