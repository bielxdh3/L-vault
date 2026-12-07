# Restore-drill acceptance

This procedure lets the vault owner verify issue #6 against an actual configured vault. Repository tests use disposable synthetic data; their results do not prove that an owner’s real backup can be restored. Keep issue #6 open until the owner has completed and reviewed the real-vault run.

## Owner run

1. Use the Localvault environment and vault root that contain the backup to be checked. Do not copy private backup data or the vault to this PR.
2. Choose bounded values: `--sample-size` from 1 to 1000 and `--max-bytes` from 1 to 10737418240. The example uses 20 files and a 1 GiB ceiling.
3. Identify an existing completed daily-backup run for the real backup being checked. Keep its run ID and source details private. Do not use a generated Docker or test-fixture run as provenance.
4. Run a one-time drill without `--frequency`; a frequency gate can return `not_due` without performing a restore. Pin it to the identified run with `--backup-run-id`.

```powershell
$backupRunId = 123 # replace with the existing real daily-backup run ID
localvault recovery-drill --root "<vault-root>" --backup-run-id $backupRunId --sample-size 20 --max-bytes 1073741824
```

The command selects only objects linked to that verified backup manifest, creates a fresh temporary restore destination, verifies the restored sample, removes the temporary data, and writes durable evidence under `<vault-root>\reports\restore-drills`. It does not overwrite the source objects. Its stdout is a path-free summary, but includes the backup run ID; redact that value before sharing. The durable JSON contains selected-item details and failure paths; keep it local to the owner’s vault and do not attach or paste it into an issue, PR, or chat.

Accept the run only when all of these are true:

- `status` is `passed` and `evidence_persisted` is `true`.
- `preflight`, `restore`, `verification`, and `cleanup` are all `passed`.
- `selected_count` is greater than zero and equals both `copied_count` and `verified_count`.
- `failures` is empty.
- The persisted record has `fixture.synthetic: false`, `fixture.real_backup: true`, `evidence.synthetic: false`, and `evidence.backup_manifest.status: "verified"`; its manifest run ID matches the pre-identified run.
- `stages.cleanup.temporary_data_removed` is `true`.
- The Disaster Recovery Center shows the persisted result as real restore evidence. Synthetic recovery-test evidence must remain unknown and earn no restore credit.

If a run fails, retain the full evidence privately. For a shared report, provide only the UTC run time, LocalVault build/revision if available, status, stage names, counts, whether the manifest was verified, and allowlisted file classes from the command summary; omit the vault path, backup run ID, manifest, sample names, hashes, raw errors, and screenshots that could expose them. A `not_due` result is not an acceptance run.

## Provenance and independent verification

The `synthetic` and `real_backup` fields are mode markers set by the command; alone they do not establish where the selected objects came from. The owner must attest that the pre-existing, identified daily-backup run represents the actual configured backup source. If the run is unlinked, its manifest is not verified, or the owner cannot make that attestation, classify the result as a real-vault drill only and keep issue #6 open for real-backup acceptance.

An independent verifier can review the persisted JSON locally with the owner, without copying the file or accessing backup objects. Check the acceptance fields above, confirm the manifest ID matches the owner’s pre-identified run, and confirm the Disaster Recovery Center labels the result real. Record only the sanitized values listed above and label source provenance `owner-attested`; do not claim the verifier independently inspected private backup contents. Record the LocalVault revision/build used for the run (for a source checkout, `git rev-parse HEAD`). If no revision/build can be identified, mark implementation provenance unverified and withhold independent sufficiency sign-off. Otherwise, confirm that revision uses a fresh temporary destination and removes it after verification.

## Acceptance evidence matrix

Reviewed against `origin/main` at `a473aea1138f2752bbb335f263e73c4aea7a049d`. The earlier [issue #6 matrix](https://github.com/bielxdh3/L-vault/issues/6#issuecomment-7438425066) was checked against that current base; the links below point to the corresponding source and regression coverage in this checkout.

| # | Issue #6 criterion | Current engineering evidence | Status |
| --- | --- | --- | --- |
| 1 | Never overwrite original/source data | [`run_restore_drill` uses a fresh temporary destination](../src/localvault/recovery.py#L282-L301); [the fixture test compares source bytes and checks temporary cleanup](../tests/test_recovery.py#L674-L695). | Delivered; synthetic fixture-tested |
| 2 | Success requires a material restore and verification | [Preflight, copied counts, restored hashes, and structure are checked before success](../src/localvault/recovery.py#L361-L426); the [fixture test asserts copied and verified counts](../tests/test_recovery.py#L674-L695). | Delivered in code; real-backup proof is owner-only and pending |
| 3 | Failures name the stage/file class and partial failure cannot appear green | [Each stage contributes to the final status and failures retain stage/file class](../src/localvault/recovery.py#L361-L446); [restore-item and verification failure tests](../tests/test_recovery.py#L325-L379) and [dashboard sanitization test](../tests/test_viewer_ux.py#L318-L335). | Delivered; synthetic fixture-tested |
| 4 | The same policy/seed can reproduce the selected sample | [The selected sample records its deterministic index order and policy](../src/localvault/recovery.py#L753-L770); [repeated runs assert identical selection](../tests/test_recovery.py#L674-L695). Manifest pinning is separate issue #10 scope. | Delivered; synthetic fixture-tested |
| 5 | Frequency and sample size are configurable and bounded | [CLI limits and frequency options](../src/localvault/cli.py#L701-L730), [weekly schedule defaults off](../src/localvault/config.py#L90-L93), [schedule bounds/opt-in regression](../tests/test_scheduler.py#L55-L85), and [recovery bounds/frequency regressions](../tests/test_recovery.py#L808-L849). | Delivered; synthetic fixture-tested |
| 6 | Synthetic-only tests are clearly distinguished from real-backup restore | [Persisted evidence records synthetic/real provenance](../src/localvault/recovery.py#L450-L483); [the dashboard accepts only durable real markers](../src/localvault/viewer.py#L264-L310); [both synthetic pass and failure remain unknown](../tests/test_viewer_ux.py#L302-L316). | Engineering delivered; owner real-vault acceptance pending |

The matrix establishes engineering coverage, not live-vault acceptance. The owner’s successful real-vault run and review of its private evidence remain outstanding. The optional manifest verification and pinning implementation belongs to issue #10; this procedure uses the existing pin to bind the owner’s proof and does not change that implementation.
