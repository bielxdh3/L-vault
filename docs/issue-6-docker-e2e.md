# Issue #6 Docker E2E

This dedicated Docker acceptance run exercises LocalVault's normal generated Takeout ingest and `daily-backup` path, followed by a bounded restore drill over the generated vault contents. Inputs are deterministic synthetic files only; this does not validate an owner's private vault or count as owner acceptance.

## Run

From the repository root in PowerShell:

```powershell
.\tests\issue_6_docker_e2e\run.ps1
```

The script creates its unique run directory beneath `tests/issue_6_docker_e2e/.runs/`, fingerprints the generated source, and stages only `pyproject.toml`, `src/localvault/`, the issue #6 driver, the fixture helper, and the Dockerfile into a dedicated build context. Each run uses a unique Compose project, image tag, and disposable named workspace volume. The generated source is mounted read-only; the workspace volume holds only that run's generated vault. In `finally`, the runner executes scoped `docker compose down --remove-orphans --rmi local --volumes` and verifies that the project's containers, networks, and volumes are gone before it removes the generated run directory. It never mounts the Docker socket or any owner credentials, private vaults, or production services.

The container has no network (`network_mode: none`), a read-only root filesystem, dropped Linux capabilities, no-new-privileges, bounded CPU/memory/PIDs, and a bounded temporary filesystem. The image build may fetch the declared application dependencies; the runtime is network-isolated.

The generated Gmail Takeout mailbox exercises offline Gmail ingest. The driver stages its generated archive directly in the disposable Takeout inbox without indexing the archive itself, so restore selection contains only canonical vault files. Gmail API access is disabled in the generated vault configuration, so `localvault daily-backup` follows the real CLI path without credentials, OAuth prompts, or production network access. The CLI records its expected warning for disabled Gmail API access; the driver requires that exact warning, a positive import count, and zero failed items. Because that warning prevents sealing a run manifest, the driver calls the real `localvault.recovery.run_restore_drill` function with `synthetic=True` and no manifest link, then verifies every selected item against the generated vault catalog and file contents. This preserves synthetic provenance in the persisted result, which cannot represent owner restore evidence.

The generated archive contains two valid nested photos with the same original name and distinct Takeout metadata, a two-message MBOX with text and binary attachments that repeat filenames with different content, and a generated source archive. Assertions cover the nonzero catalog, file sizes and SHA-256 content, photo and Gmail records, attachment bytes, the persisted synthetic drill result, and matching selected/copied/verified counts. The drill's verification stage checks the temporary restored file hashes and structure; the driver also fingerprints the source backup before and after and verifies that its catalog stayed unchanged. The host runner separately verifies Compose teardown and that the read-only generated source was preserved.

## Evidence

The latest sanitized run report is [issue-6-docker-e2e-evidence.json](issue-6-docker-e2e-evidence.json). It records the actual scoped Docker Compose commands, sanitized command output, Docker versions, generated-data provenance, count/hash/metadata assertions, source preservation, and scoped cleanup. The run remains a synthetic engineering check and does not claim private owner acceptance.
