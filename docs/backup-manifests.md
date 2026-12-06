# Daily backup manifests, version 1

A successful, non-dry-run `daily-backup` with a full catalog verification
inserts one sealed manifest in SQLite, in the same transaction that finalizes
the run. If catalog membership, paths, sources, hashes or sizes change after the
verification snapshot, the run warns and receives no seal. Failed, warning and
dry runs have no seal. Older runs are not backfilled.
This is evidence about the entire verified catalog at the end of the run,
not a list of imports, a physical backup or a second restore catalog.

The v1 payload is UTF-8 JSON with sorted keys and no insignificant whitespace.
It records the run ID, operation, start/end times and the objects sorted by
catalog ID, with logical IDs/paths, byte sizes and SHA-256 hashes. No raw
filesystem paths, user filenames, source metadata, credentials or payloads are
included. The SHA-256 of the exact canonical JSON is stored alongside it.

Use `localvault verify-backup-manifest --root <VAULT_ROOT> <RUN_ID>`. The
result identifies the verified evidence by run ID, schema version and digest,
and lists deterministic mismatch reasons by catalog ID. Verification does
not modify catalog rows or stored objects; SQLite may manage WAL/SHM sidecars.
An optional
`--sha256 <DIGEST>` supplies a trusted digest recorded separately. Without a
trusted digest, a party that can rewrite both the seal and its digest can replace
the evidence; this is not a signature. Verification checks the current
catalog's hash and size against the seal and verifies the resolved object
through the opened handle. Before reporting success it rechecks the seal and
the recorded catalog rows in a fresh read snapshot. It does not treat newly
added catalog IDs as part of an older backup. These checks can detect
persistent catalog changes during verification, but are not an atomic view
of the database and filesystem.

The Issue #10 evidence matrix and owner-only real-vault acceptance procedure
are in [backup-manifest acceptance](issue-10-acceptance.md).

## Import operation manifests, version 1

Each non-dry import run stores a canonical manifest in `import_manifests`.
Membership comes only from the operation's explicit `import_run_objects`
associations, recorded with the file write, and the manifest snapshots each
object's catalog ID, size, hash and source type. It does not scan the current
global catalog to infer membership. Objects use logical IDs such as
`objects/42`; host paths and filenames are omitted. Existing imports are not
backfilled.

Already-known duplicates and other skipped inputs are not objects captured by
that run. Their duplicate and failure totals remain in the operation counts, so
a successful duplicate-only import can have a completed manifest with an empty
object set. If a duplicate Gmail message causes a missing derived catalog file
to be materialized, that new file is still associated with the run. Warning or
failed runs receive `incomplete` status and retain only
the objects associated before the issue; only a run with status `ok` is marked
`completed`. Dry runs do not create import manifests.

The manifest digest is stored alongside its canonical JSON in the same local
SQLite database, and a short digest reference is included in the operation
report. `localvault.import_manifest_verifier.verify_import_manifest` verifies
the manifest payload, expected digest, and schema without opening SQLite. When
the caller supplies object bytes keyed by manifest object ID, it also checks
the recorded sizes and SHA-256 values; resolving those IDs to storage remains
the caller's responsibility. Retain the expected digest separately when it
must be trusted independently. This verifier is not a signature or hash chain,
and does not authenticate a database whose payload and digest were both
rewritten.

Object lookup is confined to the managed storage roots. POSIX opens each
component relative to its parent descriptor with no-follow flags. Windows
uses directory-relative native handles from a drive root, rejects reparse
points, and checks the final handle attributes and normalized path. Unsupported
opening or path forms (including Windows UNC) fail closed, with no pathname
fallback. This is not a filesystem snapshot: the operator still controls the
vault directory, and the seal does not pin objects after verification ends.
The daily-backup verifier applies only to `backup_manifests`; import manifests
have a separate operation-specific object set and are not part of that seal.
Other backup operations and portable verification remain outside the daily
backup verifier.

## Restore from an exact daily-backup manifest

`restore` and `restore-plan` accept `--backup-run-id <RUN_ID>` to bind a restore
to one successful daily-backup manifest. Planning verifies that manifest and
restores only its recorded object IDs. The plan and resulting restore manifest
record the run ID, schema version, digest, and source object ID for each item.
Execution verifies the same digest and object set again before copying, so a
changed manifest or object aborts the restore. The existing unpinned restore
behavior is unchanged when the option is omitted; replica restores continue to
record their exact replica manifest independently.

This reference ties the restore to the manifest found in the same local
SQLite database. It is not an independent authenticity anchor; retain the
digest separately when that guarantee is required. Real-vault restore
acceptance remains a manual owner check; automated tests use disposable
synthetic vault fixtures only.

## Restore drills pinned to a daily-backup manifest

`recovery-drill --backup-run-id <RUN_ID>` verifies the selected successful
daily-backup manifest and passes that run ID through restore planning and
execution. The drill restores only object IDs in that manifest, and rechecks
the same manifest digest before copying. Its durable evidence records the run
ID, schema version, and digest under `evidence.backup_manifest` with status
`verified`. A missing, invalid, or changed manifest fails preflight; the drill
does not silently fall back to the live catalog. Drills without this option
remain compatible and explicitly report `evidence.backup_manifest.status` as
`unlinked`; older evidence without this field is treated as legacy unlinked
evidence. Unlinked drills do not claim that they validated a backup manifest.
