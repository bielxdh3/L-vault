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

Object lookup is confined to the managed storage roots. POSIX opens each
component relative to its parent descriptor with no-follow flags. Windows
uses directory-relative native handles from a drive root, rejects reparse
points, and checks the final handle attributes and normalized path. Unsupported
opening or path forms (including Windows UNC) fail closed, with no pathname
fallback. This is not a filesystem snapshot: the operator still controls the
vault directory, and the seal does not pin objects after verification ends.
Other backup operations and portable verification are outside v1.
