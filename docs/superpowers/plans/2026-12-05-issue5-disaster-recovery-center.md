# Issue #5 Disaster Recovery Center Implementation Plan

> **For agentic workers:** Use `superpowers:executing-plans` to implement this plan task-by-task. The assigned worker is implementing inline; do not dispatch helper agents.

**Goal:** Complete Issue #5's recovery overview on the existing root dashboard.

**Architecture:** Add a small dashboard view model that reuses `health_snapshot()` freshness and filesystem metrics, the existing advisory score, and read-only `backup_runs` queries. Render four separate evidence states in a compact summary, with run details and score deductions available on demand.

**Tech Stack:** Python, FastAPI, Jinja2, SQLite, existing CSS.

**Spec:** `docs/superpowers/specs/2026-12-05-issue5-disaster-recovery-center-design.md`

## Global Constraints

- Keep the existing `/` dashboard route and navigation; do not add a route, schema, dependency, or external control plane.
- Do not infer physical failure domains or copy locations.
- Unknown, stale, failed, and incomplete evidence must remain visibly distinct from healthy evidence.
- A synthetic recovery test is not a durable restore drill.
- GET remains read-only; preserve current backup POST and restore planning/execution boundaries.
- Use text as well as color for status, and keep detailed evidence behind native disclosure controls.

## Review Focus

- Invalid UTF-8 or unavailable replica manifests keep the dashboard available and the replica state unknown/unavailable.
- Missing, future, or malformed source timestamps never become current.
- Synthetic recovery output remains separate from durable restore evidence.
- Running, warning, failed, and interrupted runs are shown without offering unsafe repair actions.
- Low-space status includes its configured threshold and does not disappear in the compact view.
- The recovery overview links to backups, health, replica, and restore planning.

---

### Task 1: Complete the root dashboard recovery overview

**Files:**
- Modify: `src/localvault/viewer.py`
- Modify: `src/localvault/templates/dashboard.html`
- Modify: `src/localvault/static/styles.css`
- Test: `tests/test_viewer_ux.py`

**Interfaces:**
- Consumes: `health.health_snapshot(p)` returning `metrics.recovery_freshness.sources` for `daily_backup`, `full_verification`, `replica`, and `restore_drill`, plus `metrics.filesystem` and `metrics.stale_interrupted_run_count`.
- Produces: `recovery_dashboard_data(p: VaultPaths) -> dict[str, Any]` with `freshness`, `filesystem`, `minimum_free_gb`, `stale_interrupted_run_count`, `incomplete_runs`, and `latest_synthetic_test` keys; `None` means no synthetic test is recorded.

- [x] **Step 1: Write a failing dashboard contract test.** Add `test_dashboard_shows_independent_recovery_sources_and_capacity` using a real initialized test vault, current successful daily-backup and full-verification runs with a matching daily manifest, and a v2 replica status fixture whose verifier digest matches its manifest digest. Set `safety.minimum_free_gb` above the host's available disk space so the capacity warning branch is exercised. Assert:

```python
assert response.status_code == 200
assert "Backup diario de Gmail, fotos e Takeout" in response.text
assert "Verificacao integral" in response.text
assert "Replica" in response.text
assert "Teste de restauracao real" in response.text
assert "backup_runs + backup_manifests.run_id" in response.text
assert finished_at in response.text
assert "idade:" in response.text.casefold() and " dias" in response.text.casefold()
assert "Espaco livre" in response.text
assert "Minimo configurado" in response.text
assert "Abaixo do minimo configurado" in response.text
assert "Sem evidencia duravel de restauracao" in response.text
for href in ("/backups", "/control", "/replica", "/restore"):
    assert f'href="{href}"' in response.text
```

- [x] **Step 2: Run the test to verify the expected failure.**

Run: `$env:PYTHONPATH='src'; python -m pytest -q tests/test_viewer_ux.py::test_dashboard_shows_independent_recovery_sources_and_capacity`

Expected: FAIL because the root dashboard does not render the health freshness contract or capacity evidence.

- [x] **Step 3: Write a failing operational-state test.** Add `test_dashboard_separates_incomplete_runs_and_synthetic_restore_tests` with `running`, `warning`, `failed`, and `interrupted` backup runs plus a synthetic recovery run. Assert:

```python
assert "failed" in response.text
assert "interrupted" in response.text
assert "warning" in response.text
assert "running" in response.text
assert synthetic_finished_at in response.text
assert "teste sintetico" in response.text.casefold()
assert "Sem evidencia duravel de restauracao" in response.text
```

- [x] **Step 4: Run the test to verify the expected failure.**

Run: `$env:PYTHONPATH='src'; python -m pytest -q tests/test_viewer_ux.py::test_dashboard_separates_incomplete_runs_and_synthetic_restore_tests`

Expected: FAIL because the dashboard has no incomplete-run or synthetic-test evidence disclosure.

- [x] **Step 5: Implement `recovery_dashboard_data(p: VaultPaths) -> dict[str, Any]` in `src/localvault/viewer.py`.** Reuse `health_snapshot(p)`; query the newest 10 runs in `running`, `warning`, `failed`, or `interrupted` states selecting only ID, source, mode, status, timestamps, and failed count; query the newest `source='synthetic' AND mode='recovery'` row selecting the same safe summary fields. Keep the existing score evaluator and replica status contract; do not synthesize failure-domain metadata.

- [x] **Step 6: Render the compact overview and on-demand evidence.** Replace the hardcoded recovery bullets in `dashboard.html` with distinct summaries for the Gmail/Photos/Takeout daily backup, full verification, replica, restore drill, capacity, and flagged runs. Show source timestamps and age; show missing timestamps explicitly. Add direct links to `/backups`, `/control`, `/replica`, and `/restore`. Keep machine-readable reasons, score deductions, latest synthetic test, and run details in `<details>`. Add only the responsive layout rules needed to `styles.css`; preserve existing navigation and action forms.

- [x] **Step 7: Run both dashboard contract tests and verify they pass.**

Run: `$env:PYTHONPATH='src'; python -m pytest -q tests/test_viewer_ux.py::test_dashboard_shows_independent_recovery_sources_and_capacity tests/test_viewer_ux.py::test_dashboard_separates_incomplete_runs_and_synthetic_restore_tests`

Expected: PASS.

- [x] **Step 8: Run focused regression tests.**

Run: `$env:PYTHONPATH='src'; python -m pytest -q tests/test_viewer_ux.py tests/test_recovery_freshness.py tests/test_health.py`

Expected: PASS, including the existing invalid-UTF-8 and no-GET-side-effect coverage.

- [x] **Step 9: Run final qualification.**

Run: `$env:PYTHONPATH='src'; python -m pytest -q`

Expected: full suite passes; report any failure by name.

- [x] **Step 10: Run whitespace validation.**

Run: `git diff --check`

Expected: clean.

- [x] **Step 11: Commit the complete task.** Use one coherent commit with exactly one `Co-authored-by: Codex <codex@openai.com>` trailer; verify the final commit message contains exactly one trailer.
