# Issue #10 backup-manifest acceptance

This page reconciles Issue #10's acceptance criteria with the implementation
and synthetic regression evidence on the PR base. It also gives the owner a
repeatable procedure for validating one real vault and backup. Synthetic tests
do not complete the owner gate.

## acceptance matrix

| Issue #10 criterion | Engineering evidence on the PR base | Acceptance state |
| --- | --- | --- |
| Detect post-hoc modification, removal, or substitution of recorded backup objects | Daily seals verify the canonical payload, catalog metadata, and opened object bytes in [`backup_manifest.py`](../src/localvault/backup_manifest.py). Synthetic regressions cover a completed seal, object mismatch, and manifest tampering in [`test_backup_manifests.py`](../tests/test_backup_manifests.py); replica and portable-import verification are covered by [`test_replica.py`](../tests/test_replica.py) and [`test_import_manifest_verifier.py`](../tests/test_import_manifest_verifier.py). | Engineering delivered; real-vault confirmation pending. |
| Deterministic verification with actionable mismatch evidence | Daily and replica verifiers return stable mismatch reasons and object identifiers; the portable importer checks deterministic mismatch evidence in [`test_import_manifest_verifier.py`](../tests/test_import_manifest_verifier.py). | Engineering delivered; real-vault confirmation pending. |
| Schema/version changes preserve verification of older manifests | The daily and import readers validate their supported schema versions; replica v1 compatibility after v2 is covered in [`test_replica.py`](../tests/test_replica.py) and the issue #10 Docker E2E. No later daily or import version has shipped yet. | Delivered for versions introduced to date. |
| Partial/incomplete operations are never labeled complete immutable sets | Daily backup partial, dry, and failed runs remain unsealed in [`test_backup_manifests.py`](../tests/test_backup_manifests.py); import incomplete runs and replica publication have corresponding regression coverage in [`test_import_manifests.py`](../tests/test_import_manifests.py) and [`test_replica.py`](../tests/test_replica.py). The issue #10 Docker E2E also exercises incomplete daily backup, import, and replica operations with synthetic data. | Engineering delivered; owner/manual confirmation remains separate. |
| Restore/recovery evidence can reference the exact manifest/version used | A pinned restore records run ID, schema version, and digest, then rejects a changed source before copying in [`test_restore.py`](../tests/test_restore.py). A pinned recovery drill persists the same identity and rejects unverifiable manifests in [`test_recovery.py`](../tests/test_recovery.py). | Engineering delivered; owner drill pending. |
| Manifests do not become a second mutable source of backup truth | [`backup-manifests.md`](backup-manifests.md) documents that the daily seal is evidence over the existing catalog and that restore membership remains bound to its object IDs. The digest stored beside the payload in SQLite cannot independently authenticate a database whose payload and digest were both rewritten. | Engineering boundary documented; independent digest custody and owner confirmation pending. |

The current-main matrix was first recorded in [the Issue #10 acceptance
comment](https://github.com/bielxdh3/L-vault/issues/10#issuecomment-7438402544).
That comment is historical evidence; the paths and tests above identify the
implementation exercised by this branch.

PR #80's recorded local Docker attempt is attached as
[`issue-10-docker-e2e-evidence.json`](issue-10-docker-e2e-evidence.json). It
stopped before fixture capture and is not a passing acceptance run; schema
compatibility, replica freshness, and incomplete-operation Docker scenarios
remain unproven until the bounded harness completes successfully.

## owner acceptance procedure

Run this procedure against the owner's real vault and a completed daily-backup
run. Do not substitute the synthetic recovery test. Do not place the trusted
digest in the same vault or SQLite database as the manifest it protects.

1. Choose a successful daily-backup `RUN_ID`. Retrieve its expected SHA-256
   from a custody record that is independently controlled from the vault and
   its SQLite database. The record must bind the run ID, schema version, and
   digest. Read the digest from that record before querying the manifest.
2. If no digest was retained independently for this run, establish a new trust
   point: run `verify-backup-manifest` without `--sha256`, record its returned
   digest and run ID in the independent custody system, read that record back,
   then continue below. This establishes trust from the capture time; it does
   not prove the manifest was unchanged before the digest was captured.
3. Verify the seal against the independently held digest:

   ```powershell
   localvault verify-backup-manifest --root <VAULT_ROOT> <RUN_ID> --sha256 <TRUSTED_SHA256>
   ```

   Require exit code `0` and JSON fields `status: "ok"`, the selected
   `run_id`, `schema_version: 1`, and `sha256` equal to the custody record. A
   mismatch, missing seal, or other nonzero exit fails this acceptance attempt;
   do not continue to restore from that run.
4. Produce a read-only restore plan pinned to the same run:

   ```powershell
   localvault restore-plan --root <VAULT_ROOT> --destination <STAGING_DESTINATION> --backup-run-id <RUN_ID>
   ```

   Require a non-rejected plan whose `backup_manifest.run_id`,
   `backup_manifest.schema_version`, and `backup_manifest.sha256` match the
   same custody record. If any field differs, stop. `restore-plan` does not
   write the destination.
5. Run the bounded real-vault drill pinned to that run:

   ```powershell
   localvault recovery-drill --root <VAULT_ROOT> --backup-run-id <RUN_ID>
   ```

   Require top-level `status: "passed"`; `backup_manifest.status:
   "verified"`; the same run ID, schema version, and SHA-256 as the custody
   record; and passing preflight, restore, and verification stages. Confirm at
   least one object was selected and verified. If this backup has no eligible
   objects, report the drill as not accepted and select an appropriate
   successful backup run.
6. Record the command date, run ID, schema version, the fact that the trusted
   digest matched, and the drill result in the owner-controlled acceptance
   record. Keep the digest in its independent custody system. Do not attach
   vault data, object names, raw paths, or private logs to the repository or
   public issue.

If the drill or any digest comparison fails, leave the owner gate pending and
investigate the specific mismatch before another acceptance attempt. A
successful synthetic fixture run is regression evidence only; it is not proof
that the owner's vault, access controls, backup, or independent custody passed.

The isolated synthetic Docker reproduction and sanitized evidence are described
in [Issue #10 Docker E2E](issue-10-docker-e2e.md).
