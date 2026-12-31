# Issue #99 Dashboard recovery center Implementation Plan

> **For agentic workers:** Use the current worker directly; subagents are prohibited for this task. Steps use checkbox syntax for tracking.

**Goal:** Restore the Dashboard recovery center evidence on the native desktop.

**Architecture:** Extend the bounded `dashboard-resilience` Typer JSON payload with the recovery-center projection from `recovery_dashboard_data`, parse it in the existing `resilience.rs` boundary, and render it in a keyboard-reachable disclosure in `resilience_view.rs`.

**Tech Stack:** Python 3.12, Typer, JSON, Rust 2024, eframe/egui; no new dependency.

**Spec:** `docs/superpowers/specs/2026-12-31-issue99-dashboard-recovery-center.md`

## Global Constraints

- Reuse `recovery_dashboard_data` and existing recovery calculations; do not duplicate or change formulas.
- Keep the payload read-only and bounded; exclude raw evidence objects, file contents, and credentials.
- Do not run Cargo, tests, builds, or compilation locally; use CI only.
- Keep the issue #99 reference; do not touch issue #18 or merge, deploy, or release.
- Each AI-authored commit has exactly one `Co-authored-by: DeepSeek V4.1 Flash 1214 <noreply@deepseek.com>` trailer.
- Request `/orcauditor review` only after the final push.

## Review Focus

- Missing, malformed, old-schema, contradictory, or over-limit recovery payloads must be rejected without crashing the Dashboard.
- Synthetic recovery tests must never be presented as real restore evidence.
- Freshness states, gaps, capacity, incomplete runs, and restore-drill status must match the Python source of truth.
- The disclosure must remain keyboard reachable and readable at 900x620 and 1280x800 in light and dark themes.

---

### Task 1: Extend the read-only recovery-center JSON contract

**Files:**
- Modify: `src/localvault/cli.py`
- Test: `tests/test_viewer_ux.py`

**Interfaces:**
- Produces schema 2 of `dashboard-resilience --root <vault>` with a required `recovery` object containing freshness sources/gaps, filesystem capacity, minimum free GB, stale run count, incomplete runs, latest synthetic test, and restore-drill summary.

- [x] Update the existing CLI schema assertion and add fixture-backed tests for recovery evidence, low space, incomplete runs, synthetic separation, and sanitized failure details.
- [x] Serialize only the allowlisted recovery fields without raw evidence bodies or secrets.
- [ ] Confirm the Python test job passes in hosted CI.

### Task 2: Parse and render the recovery center in the native desktop

**Files:**
- Modify: `native/desktop/src/resilience.rs`
- Modify: `native/desktop/src/app/resilience_view.rs`
- Modify: `native/desktop/src/app.rs`
- Test: unit tests in the modified modules

**Interfaces:**
- Adds `RecoveryData` fields to `ResilienceData` and validates source states, gaps, capacity consistency, run limits, and text lengths.
- Renders `Centro de recuperação · Evidências atuais|Requer atenção` with freshness, capacity, incomplete runs, restore-drill, synthetic-test, and gap details inside a bounded scroll area.

- [x] Extend `parse_resilience_payload_preserves_component_and_copy_values` and `parse_resilience_payload_preserves_empty_topology`; expand `rejects_incomplete_resilience_payload` with recovery mutations.
- [x] Add UI tests for recovery-center content, synthetic warning, collapsed state, and current-evidence state.
- [x] Add `dashboard_recovery_center_has_a_1280_pixel_render` covering dark/light themes at 1280x800 and 900x620.
- [ ] Confirm the full desktop test and screenshot jobs pass in hosted CI.

### Task 3: Update evidence documentation

**Files:**
- Modify: `docs/desktop-evidence/issue-99.md`

- [ ] Document the recovery-center accessibility checks, synthetic-test separation, and CI artifact renders.
- [ ] Inspect the complete diff and scan changed files for secrets, real paths, private data, or generated artifacts.
- [ ] Create one PR referencing #99; verify the published body.
- [ ] After the final push, post `/orcauditor review` on the PR.
- [ ] Verify review readback and CI; fix any concrete finding with a focused test and repeat the review after the corrective push.
- [ ] Finish without merging.