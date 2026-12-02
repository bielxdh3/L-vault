# L-Vault #5 Source Freshness Recovery Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a read-only recovery freshness projection that reports current, stale, unknown, and failed evidence without treating a successful daily run alone as a verified capture.

**Architecture:** Keep policy evaluation pure in `recovery_freshness.py`; collect only existing run, optional capture-manifest, and replica status metadata from the existing health adapter. The #10 manifest remains owned by its existing draft PR; this slice checks only the matching run ID and does not parse, create, or verify manifests.

**Tech Stack:** Python 3.12, standard-library `datetime` and `sqlite3`, pytest, existing L-Vault adapters.

**Spec:** GitHub issue #5 and the dispatched source-freshness recovery task.

## Global Constraints

- Use disposable synthetic fixtures only; never inspect or mutate a real vault, backup, recovery source, or production data.
- Do not execute or claim a restore drill.
- Keep the projection read-only, source-specific, timestamped, and least-privilege.
- Do not duplicate #10 manifest behavior or alter PR #32 or the #7/#8 deliveries.
- Use existing dependencies only; no services, environment setup, installs, merge, or force-push.
- Commit and publish only the verified task branch; draft PR creation uses the configured Codex PR helper.

## Approaches

- **Chosen:** Add a pure evaluator and attach its projection to the existing health snapshot, using existing database and replica adapters. This is the smallest route and does not add a vault file scan.
- **Not chosen:** Add another manifest writer or verifier. That would overlap #10 and PR #32.
- **Not chosen:** Add new filesystem discovery or a dashboard workflow. The task needs freshness reporting from existing evidence, not another live-data path.

## Review Focus

- A positive `daily_backup` run without its matching capture-manifest row must be `missing` and keep the health summary out of `ok`; test this first.
- Missing, malformed, or timezone-naive timestamps must remain `unknown`; cover each in synthetic fixtures.
- Explicit failed or partial evidence must be `failed`; a future timestamp must not qualify as current.
- Expired daily-backup and restore evidence must use their separate 30-day and 90-day windows; test just beyond each limit.
- A completed replica without a freshness timestamp must remain `unknown`; a restore source without a durable record is `missing`. Exercise both adapter inputs.
- A successful synthetic recovery test must be labeled `synthetic` and cannot establish real restore points; the real restore status remains `unknown`.

---

### Task 1: Source-specific recovery freshness projection

**Files:**
- Create: `src/localvault/recovery_freshness.py`
- Modify: `src/localvault/health.py`
- Test: `tests/test_recovery_freshness.py`
- Plan: `docs/superpowers/plans/2026-12-01-lv5-source-freshness-recovery.md`

**Interfaces:**
- Consumes: the latest `localvault/daily_backup` run, the presence state of its matching `backup_manifests.run_id`, the latest `vault/verify_full` run, and the existing `replica_status` projection.
- Produces: `recovery_freshness_snapshot(...)`, returning a per-source status, evidence source, timestamp, policy window, reason, and aggregate `healthy` flag. Daily backup and verification freshness are 30 days; restore-drill freshness is 90 days, following the maintained #9 decision.

- [x] **Step 1: Write the failing daily-backup evidence test.** Add `test_daily_backup_success_without_capture_manifest_is_missing_and_not_healthy` using a temporary synthetic vault and a successful `daily_backup` row with no matching manifest.
- [x] **Step 2: Run the focused test and verify the expected behavioral failure.** Run `python -m pytest -q tests/test_recovery_freshness.py::test_daily_backup_success_without_capture_manifest_is_missing_and_not_healthy`; it failed at the expected missing projection assertion on the original source.
- [x] **Step 3: Implement the pure evaluator and health projection.** Added strict timezone-aware parsing, separate 30/90-day policies, evidence-state distinctions, and a read-only lookup of only the matching manifest row. A replica without a timestamp remains `unknown`; restore evidence without a durable record is `missing`; synthetic recovery-test output cannot qualify as real restore evidence.
- [x] **Step 4: Add the remaining RED cases and run them.** Covered current and stale captures, failed and in-progress runs, invalid/naive/future timestamps, full-verification independence, completed replicas without timestamps, absent restore evidence, and successful synthetic recovery output that leaves real recovery unknown. Each expected state comes from literal disposable fixtures.
- [x] **Step 5: Run focused checks.** `PYTHONPATH=src python -m pytest -q tests/test_recovery_freshness.py tests/test_health_metrics.py tests/test_replica.py` passed (33 tests); `PYTHONPATH=src python -m compileall -q src tests` completed successfully.
- [x] **Step 6: Run the bounded project suite.** `PYTHONPATH=src python -m pytest -q` passed (453 passed, 1 skipped); the repository's disposable recovery-command test also ran as part of the required suite. No live vault or backup data was used.
- [x] **Step 7: Review and commit the coherent increment.** Reviewed the updated diff for scope, privacy, and data-flow boundaries; each task-branch commit carries exactly one `Co-authored-by: Codex <codex@openai.com>` trailer.
