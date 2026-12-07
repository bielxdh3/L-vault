# Issue #10 Docker E2E

This repeatable engineering check creates a clearly synthetic LocalVault corpus,
runs the installed package through its real CLI, and tests the daily backup
manifest against a SHA-256 pin stored in a separate E: custody directory. It
does not read an owner's vault or accept owner data.

## Run

From this E: worktree in PowerShell:

```powershell
.\tests\run_issue10_docker_e2e.ps1
```

Each invocation creates a unique job directory beneath
`E:\L-vault-issue10-docker-e2e` by default on Windows. It keeps generated
fixtures, the independent custody pin, and sanitized evidence there. An
alternate data root can be passed with `-DataRoot`; on Windows it must remain
on E:.
When `-DataRoot` is omitted on a non-Windows host, the launcher uses that
host's temporary directory. CI runs this E2E on an isolated GitHub-hosted
Ubuntu runner with its runner temporary directory as the data root; Windows
continues to require the repository and output root on E:.
The script copies only `pyproject.toml`, `src/`, and the dedicated runner files
to the temporary build context; the repository's `.git` directory and unrelated
files are not sent to Docker.

The Compose project name is unique to that invocation. Both containers run with
`network_mode: none`, a read-only container root, no Linux capabilities, and no
privilege escalation. Their active synthetic vault lives in one project-scoped
named volume shared by capture and verification. The generated pristine control
uses a separate bind mount that is read-only during verification. Sanitized
evidence and the independent custody pin use separate bind mounts; custody is
read-only during verification. No Docker socket, host credential,
source-vault path, production service, or global Docker cleanup is used. The
launcher removes only that project's containers and named volume in `finally`,
then checks Docker's project labels to confirm no containers or volumes remain.
Generated E: artifacts and Docker's build image/cache remain available for
inspection.

The fixture enables the Gmail API path with a test-only `sitecustomize` adapter
that returns an empty synthetic message page. It does not load credentials or
make a network request; the generated Takeout mail and photos exercise the
normal local import path. Source sync is enabled with an empty source list, so
the backup run has no disabled-source warnings and can be sealed only after
full verification succeeds.

## Replica and incomplete-operation acceptance

The capture phase creates a schema v2 replica with the real `replica` CLI while
the destination is not yet configured for freshness reporting. After it is
configured, `health-check --json` must report replica freshness as unknown
before `verify`; running the full `verify` command must make it current only
when the verified manifest digest equals the replica pointer digest.

The fixture then writes a generated schema v1 replica manifest for the
synthetic catalog into the vault root. A subsequent `daily-backup` must report
that legacy manifest as verified with schema version 1, continue through
catalog capture, and seal a daily backup manifest that passes
`verify-backup-manifest`. This exercises the boundary where replica evidence
must not short-circuit daily capture and sealing.

The verification phase runs three incomplete-operation cases on disposable
copies: a catalog hash mismatch makes `daily-backup` warn without increasing
the sealed-manifest count; a malformed generated Takeout ZIP produces an
`incomplete` import manifest; and a replica run blocked by a generated low
space threshold returns `low_space` without publishing a replica manifest.
The original successful fixture is restored between cases.

## Evidence produced

The capture container runs `localvault init`, places synthetic Takeout photos,
metadata, mail, and attachments in the generated inbox, then runs
`localvault daily-backup` and `localvault verify-backup-manifest`. It writes the
returned run ID, schema version, and digest to
`<job>\custody\issue10-independent-pin.json`, separate from the vault and
SQLite manifest.

The verification container mounts custody read-only and first proves that a
write is rejected. Using fresh copies of the captured fixture for each case, it
runs the actual `verify-backup-manifest` CLI to detect an object modification,
removal, and catalog-path substitution. It also rewrites the manifest payload
and its co-located SQLite digest together in one disposable copy: unpinned
verification can accept that rewritten pair, while verification against the
independent pin must reject it with `manifest_digest_mismatch`.

The unchanged control copy must pass pinned manifest verification before and
after the mutation cases. A pinned read-only `restore-plan` and pinned
`recovery-drill` must also pass. The report requires all three outputs to
reference the same run ID, schema version, and digest as the independent pin;
the drill must pass with at least one selected, copied, and verified object.
The path-free report is saved as
`<job>\evidence\issue10-docker-e2e.json`; it contains the exact
relative launcher command, tested Git head, CLI command labels with expected
and actual exit codes, allowlisted output fields, object IDs and mismatch
reasons, schema compatibility, replica freshness before and after verification,
and outcomes for incomplete backup, import, and replica operations. A failed
daily-backup also records only sanitized report error text; item paths and raw
command output are omitted.
`execution.json` records the
Compose phase exit codes and the post-teardown container and volume checks.

## Latest recorded local attempt

[`issue-10-docker-e2e-evidence.json`](issue-10-docker-e2e-evidence.json)
records the local attempt at commit `df298cf`. Buildx did not produce the
runner image, so neither capture nor verification started. The exact Compose
project teardown completed and confirmed no remaining containers or volumes.
This records command provenance and cleanup only; it does not prove any of the
acceptance scenarios above.

## Post-merge follow-up attempt (2026-12-07)

The follow-up image avoids building the local project wheel because a retained
BuildKit log stopped at the setuptools wheel-build step. One bounded run at
commit `3fa7596f3acedc603237d76e69454e5ea6e98c60` was interrupted after ten
minutes before capture; the launcher did not write its execution summary, so
the requested scenarios remain unproven. The sanitized run record and retained
prior Docker output are in
[`issue-10-docker-followup-evidence.json`](issue-10-docker-followup-evidence.json).
Issue #10 remains open; the independent custody pin and real-vault owner
confirmation remain separate.

Review the retained capture and verification records together. The independent
pin itself is not copied into repository evidence. The repository acceptance
record is a concrete synthetic run and does not satisfy the separate owner
procedure in [Issue #10 backup-manifest acceptance](issue-10-acceptance.md).
