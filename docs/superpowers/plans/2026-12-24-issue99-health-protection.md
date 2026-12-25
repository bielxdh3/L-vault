# Saúde: restore drill, replica and Windows task

Part of #99. Read-only: nothing in the vault is written or run.

- `native/desktop/src/protection.rs`: newest restore-drill record (as `recovery_freshness.py`, 90 days), replica manifest pointer (status and date only, never claimed verified) and the `<prefix> Daily Backup` task from `schtasks /query`.
- `health.rs`: two checks added (drill, task); `app.rs`: replica row, re-read when Saúde is opened, three retries of a partial read.
- Rules: no links followed, no network paths, fixed arguments to the system tool, YAML anchors and deep nesting refused in records.
- Not included: verifying replica files, the Restore screen and the clone.
