# Issue #8 Docker E2E

This dedicated acceptance harness exercises the existing L-Vault semantic
catalog rebuild and search using only generated fixtures. It proves meaning
search across disjoint wording, keeps derived-index damage separate from
archived backup bytes and metadata, and checks Linux access for the index
owner and a different unprivileged UID. The files and people in the corpus
are fictional; the harness never opens an owner vault or credentials.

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
live in one Compose project-scoped named volume that is deleted during teardown.
There is no privileged mode, device, Docker socket mount, or production-service
dependency. The only host bind mount is the read-only public model cache.

The supervisor creates a synthetic vault, SQLite catalog, backup copy, and
backup metadata manifest. The application rebuilds only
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
