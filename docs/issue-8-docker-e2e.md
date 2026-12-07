# Issue #8 Docker E2E

This dedicated acceptance harness exercises the existing L-Vault semantic
catalog rebuild and search using only generated fixtures. It proves meaning
search across disjoint wording, keeps derived-index damage separate from
archived backup bytes and metadata, and checks Linux access for the index
owner and a different unprivileged UID. The files and people in the corpus
are fictional; the harness never opens an owner vault or credentials.

The owner's real-archive relevance check and sanitized aggregate reporting
procedure are in [Issue #8 private-vault relevance acceptance](issue-8-relevance-acceptance.md).
The Docker evidence below remains synthetic and does not satisfy that gate.

## Reproduce

From the repository root in PowerShell, run:

```powershell
& .\tests\issue8\run-e2e.ps1
```

`fetch-model.ps1` downloads the public model assets into the ignored,
issue-specific `tests/issue8/.runtime/model` directory on E: and checks every
file against [model-manifest.json](../tests/issue8/model-manifest.json).
`run-e2e.ps1` builds a uniquely named Compose project, runs it, captures output,
and always runs `docker compose down --remove-orphans --volumes` scoped to that
project. It then checks that no container or volume carrying that project label
remains. JSON output, build/run logs, and teardown evidence remain in that
run's ignored E: directory under `tests/issue8/.runtime/runs/`. No global
Docker cleanup is used.

## Isolation and data boundaries

Compose attaches the inference container to `network_mode: none`, makes the
container root filesystem read-only, drops all capabilities except the three
needed by the fixture supervisor to set disposable fixture ownership and
switch UIDs, and enables `no-new-privileges`. The inference adapter uses the
local ONNX and tokenizer files with the CPU provider; its process has no
network interface. The generated vault, catalog, backups, and derived index
live in a bounded 256 MiB tmpfs at `/run-data` with root-owned mode `0711`.
Non-root UIDs can traverse known child paths but cannot list or create at the
mount root. The container removes its temporary files when it exits. This
keeps runtime SQLite and fixture I/O off Docker Desktop's named-volume path.
There is no privileged mode, device, Docker socket mount, or production-service
dependency. The only host bind mount is the read-only public model cache.

The supervisor creates a synthetic vault, SQLite catalog, backup copy, and
backup metadata manifest in the disposable tmpfs. The application rebuilds only
`/run-data/vaultroot/index/semantic/text.sqlite` and its SQLite sidecars. It never
receives a backup path as its index destination. Before and after each index
operation, the test reads every generated backup file, checks its bytes against
the synthetic source and metadata manifest, and records SHA-256, size, mode,
modification time, exact manifest bytes, and catalog rows. A corrupt index is
removed only from the disposable volume before a full rebuild verifies recovery.

## Model and generated corpus

The small English sentence-embedding model is
`sentence-transformers/all-MiniLM-L6-v2`, pinned to revision
`8b3219a92973c328a8e22fadcfa821b5dc75636a`. The Hugging Face model page
identifies its license as Apache-2.0 and publishes the ONNX weights at that
revision: [model revision and license](https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2/tree/8b3219a92973c328a8e22fadcfa821b5dc75636a).
All downloaded model/tokenizer files have fixed SHA-256 values in
`tests/issue8/model-manifest.json`; the model is not committed.

The 12-record synthetic corpus covers a clinic cold-chain outage, photo
recovery from a failed device, and stored-content integrity checks, plus three
unrelated decoys. Three predeclared concept queries use wording with no shared
tokens with their expected source texts and require vector evidence. A fourth
query deliberately shares terms and requires hybrid evidence. Expected top-k
source IDs are recorded before inference in `tests/issue8/corpus.json`.

## Extended rebuild and processor acceptance

The same offline container runs an 8,192-row synthetic rebuild with one vector
between vectorless groups. It records calls to the vectorless staging-scan
helper and requires zero calls; the actual mixed-vector SQLite rebuild must
publish all 8,192 rows and retain vector dimension 2.

A second 8,192-row rebuild is interrupted after 65 input records. With the
current 64-row batch limit, exactly 64 rows must be checkpointed while the
previous complete index remains searchable. Replaying the identical input
must publish all 8,192 rows and clear staging. No production batch-size setting
is changed by the scenario.

Generated image, audio, and unsupported binary fixtures exercise OCR-only and
transcription-only configurations separately, with semantic embeddings off
for OCR and enabled for the transcription branch using the pinned local model.
The extractor processes are deterministic in-container stubs, so this checks
the processor routing and archive boundary without claiming OCR or speech-model
quality. Unsupported binary media must report `unsupported` before either
processor is invoked.

## Linux permission scope

The scenario runs the application as UID 10001 and checks the effective Linux
owner/mode and actual read/list access for the index directory, SQLite file,
and live `-wal` / `-shm` sidecars. The distinct UID 10002 attempts to list the
directory and open each file while the sidecars are held open; every attempt
must fail with `PermissionError`. Expected modes are `0700` for the directory
and `0600` for each index file and sidecar.

These observations apply to the Linux filesystem inside Docker Desktop's Linux
VM, including the Linux permission view of the dedicated E: bind mount. They
do not inspect or prove Windows NTFS ACLs, Windows user/group access, or host
directory sharing policy. No Windows ACL is changed by this test; host ACL
acceptance remains a separate native-Windows check.

## Actual Docker result

The default Windows host-bind runner was executed on commit `7f38c6a37be7d6575c821f9455fbb66d75fa9556`, after merging current `main` at `ebe2e1e7d47bfe3e4f244dbd9866a555af1f24a0`. Docker Client/Server 29.9.2 and Compose 5.6.1 were used; the image build, scenario, and teardown each exited 0. All four pinned public model files matched `model-manifest.json`, and inference ran offline with `network_mode: none`.

- The four semantic queries returned their expected top-three source sets; result order is not fixed. Corrupt-index recovery and deleted-index rebuild both succeeded.
- All 12 synthetic backup files and catalog rows remained unchanged across five checkpoints. UID 10001 had access to the index directory (`0700`) and SQLite/WAL/SHM files (`0600`); UID 10002 was denied access to all four paths.
- Scoped teardown exited 0 and verified zero project containers and volumes. The run used the checked-in read-only host bind for the public model cache.

The later commit `346d0a9a7e5130031745a1ca2a16a1a9be2fcbe7` only removed an extra trailing blank line from `tests/issue8/test_contract.py`; no Docker harness or scenario source changed after the run. The run summary and logs remain in the ignored issue-specific runtime directory on the test machine.

## Owner follow-up after PR #79 (2026-12-07)

The follow-up command was `& .\tests\issue8\run-e2e.ps1` at main
`46bad47790d0e739ed830c0a897b88f59f9d8ee6`. The runner now streams Docker
output to the console and appends it to the build/scenario log as each line is
received, so a later Buildx wait can be located without waiting for process
exit. The inspected but unmerged `eb80b8f80f6e041dafbb94d11304c8e03eea0ace`
`COPY --chmod=0555` change was not needed for the failure observed here: this
attempt stopped before Docker was invoked.

The checked-in model manifest pins
`sentence-transformers/all-MiniLM-L6-v2` revision
`8b3219a92973c328a8e22fadcfa821b5dc75636a`. The downloaded `model.onnx` and
`tokenizer.json` matched their manifest SHA-256 values. The subsequent request
for `tokenizer_config.json` returned `Internal Error - We're working hard to
fix this as soon as possible!`; the runner exited before Docker version
collection, image build, or scenario execution. No Buildx or 8,192-row resume
result was produced by this attempt.

The failed fetch created no Compose resources. A query scoped to run
`f92d00175a8a4631b89de7c86f965892` verified zero project containers and zero
project volumes. No owner vault, private data, credentials, real OCR engine, or
transcription engine was used. Docker acceptance of the 8,192-row scale/resume,
independent processor controls, and unsupported-media cases remains pending;
private-vault relevance and Windows NTFS ACL review remain owner-only checks.

## Independent verifier run after runtime I/O isolation (2026-12-07)

The one follow-up run used the working tree based on `fb914d58b29614f7117c4c98b4909281c8ec48b8` (main after PRs #82 and #84). Its tracked change was committed unchanged immediately afterward as `37e27d88d13bb6d3273282a06cb9fe7ee7ae830c`; the runner summary therefore records the base SHA. The command was `& .\tests\issue8\run-e2e.ps1`, using Docker Client/Server 29.9.2 and Compose 5.6.1.

Before the Docker run, `python -m pytest tests/issue8/test_contract.py -q` with `PYTHONPATH=src` passed all 8 contract tests, and `git diff --check` passed.

All four assets from the pinned public model revision matched their manifest SHA-256 values, so the existing cache was used without another Hugging Face fetch. The run used generated synthetic fixtures only, with offline inference, a read-only model bind, and the new bounded `/run-data` tmpfs; it used no owner vault, credentials, ports, or production resources.

The image build and scenario both exited 0. The four concept/hybrid queries returned their expected source sets; corruption and deletion recovery succeeded. The 8,192-row rebuild and resume passed with a 64-row maximum batch, a 64-row interruption checkpoint, preservation of the previous index, and no remaining staging rows. Independent OCR/transcription controls and unsupported-media handling passed. The 12 synthetic backup files, metadata, and catalog rows remained unchanged, and the Linux permission probe denied UID 10002 access to the index paths.

Scoped teardown exited 0 and verified zero project containers and volumes. The run summary and streamed output remain in the ignored `tests/issue8/.runtime/runs/c83bee767eaa48ba8d7d7393b0cb4bdb/` directory. Private-vault relevance and Windows NTFS ACL behavior remain owner-only checks; this Docker run does not close issue #8.

## Owner run with tmpfs root access checks (2026-12-07)

The independent probe on merged PR #86 found `/run-data` at Docker's default
mode `1777`, where UID 10002 could list and create at the tmpfs root. An initial
`0755` follow-up still allowed root listing, so it was superseded. The final
configuration and in-container checks are commit
`ef969d35ce06d69e133dd19e78f49a397ab1ffdb`.

The command `& .\tests\issue8\run-e2e.ps1` ran on that exact HEAD. Docker
Client/Server was `29.9.2/29.9.2`; Compose was `5.6.1`. The four public model
files matched the pinned manifest, the image build exited 0, and scenario
output was `{"status":"passed"}`. The permission evidence reported:

```json
{
  "tmpfs_root": {
    "uid": 0,
    "mode": "0711",
    "intended_uid": 10001,
    "intended_uid_traverse": true,
    "intended_uid_list": false,
    "intended_uid_create": false
  },
  "denied_uid": 10002,
  "unprivileged_denied": {
    "tmpfs_root_list": true,
    "tmpfs_root_create": true,
    "semantic": true,
    "text.sqlite": true,
    "text.sqlite-wal": true,
    "text.sqlite-shm": true
  }
}
```

UID 10001 retained access to its index directory (`0700`) and SQLite/WAL/SHM
files (`0600`). The four semantic queries, corruption/deletion recovery,
8,192-row rebuild and resume (64-row maximum batch and checkpoint), independent
processor controls, and unsupported-media handling passed. All 12 synthetic
backup files, metadata, and catalog rows remained unchanged; inference ran
offline with no network interface.

The scoped teardown command exited 0. It emitted `No resource found to remove`
warnings; the runner's post-teardown checks exited 0 and reported zero
project-labeled containers and volumes. The summary and full streamed output
remain in the ignored `tests/issue8/.runtime/runs/2250a9f7066a4ed8936a47c2d319c89a/`
directory. This run used synthetic fixtures and no owner vault. The permission
evidence applies only to the Linux filesystem inside Docker's VM; it does not
establish Windows NTFS ACL behavior or private-vault relevance. Issue #8
remains open pending those owner-only checks and the remaining acceptance.
