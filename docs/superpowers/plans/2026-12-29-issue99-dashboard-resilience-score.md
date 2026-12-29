# Issue #99 Dashboard resilience score Implementation Plan

> **For agentic workers:** Use the current worker directly; subagents are prohibited for this task. Steps use checkbox syntax for tracking.

**Goal:** Restore the existing advisory backup resilience score and its evidence details on the native Dashboard.

**Architecture:** Add a bounded read-only Typer JSON command over the existing scorer/topology projection. Load it asynchronously in a focused native Dashboard view using the existing command and egui/accessibility patterns.

**Tech Stack:** Python 3.12, Typer, JSON, Rust 2024, eframe/egui; no new dependency.

**Spec:** `docs/superpowers/specs/2026-12-29-issue99-dashboard-resilience-score.md`

## Global Constraints

- Keep the formula and evidence semantics from `backup_score.py` and `backup_topology.py`.
- Read the vault and replica evidence only; preserve path containment and malformed-input handling.
- Keep the score explicitly advisory and do not infer physical independence from paths.
- Do not run Cargo, tests, builds, or compilation locally; use CI only.
- Keep the issue #99 reference; do not touch issue #18 or merge, deploy, or release.
- Each AI-authored commit has exactly one `Co-authored-by: Codex <codex@openai.com>` trailer.
- Push coherent checkpoints to the issue branch; request `/orcauditor review` only after the final push.

## Review Focus

- Missing, malformed, duplicate, or over-limit `backup_topology.copies` input must remain non-fatal and must not attach evidence to rejected entries.
- Unknown or future-dated evidence must not earn freshness, reachability, or integrity points.
- Copies sharing a failure domain must count once, regardless of path or media label.
- Replica and restore evidence must preserve the current verification and freshness gates.
- Score and evidence text must remain understandable and keyboard reachable at the existing supported Dashboard sizes.

---

### Task 1: Expose a read-only score JSON contract

**Files:**
- Modify: `src/localvault/cli.py`
- Test: `tests/test_viewer_ux.py`

**Interfaces:**
- Produces `dashboard-resilience --root <vault>` with one JSON object containing schema version, score, component totals, copy rows, topology errors, deductions, and the advisory note.
- Calls existing `recovery_dashboard_data(paths(root))`; it does not create or modify vault files.

- [x] Extend `test_dashboard_scores_explicit_copy_domains_and_shows_their_evidence` to assert CLI score `33`, topology `26/30`, backup evidence `7/20`, restore evidence `0/50`, both declared copies, a restore deduction, and no password/auth-path leakage.
- [x] Commit and push this test-first checkpoint; hosted CI run 576 confirmed the expected missing-command failure with 897 passed and 6 skipped.
- [x] Add the read-only command and JSON serialization without duplicating the scorer.
- [x] Push the command checkpoint and confirm the new CLI test passes in hosted CI: run 577 Windows Python 3.12 finished with 898 passed, 6 skipped, and 1 warning.

### Task 2: Load and parse the score in the native desktop

**Files:**
- Create: `native/desktop/src/resilience.rs`
- Modify: `native/desktop/src/lib.rs`
- Test: `native/desktop/src/resilience.rs` unit tests

**Interfaces:**
- Produces `read_resilience(program: &Path, root: &Path) -> Result<ResilienceData, String>` and validates the schema, score components, copy rows, configuration errors, and deduction fields.
- Uses the existing short read-only command capture path and does not log output in the vault.

- [x] Add `parse_resilience_payload_preserves_component_and_copy_values`, `parse_resilience_payload_preserves_empty_topology`, and `rejects_incomplete_resilience_payload` for valid, empty, malformed, unexpected-schema, and missing-field payloads.
- [x] Add a compiling default parser stub so hosted CI reports behavior assertion failures rather than compile errors.
- [x] Push the parser test-first checkpoint; run 578 Rust desktop tests reported 217 passed and exactly the 3 new parser tests failed against the default result.
- [x] Implement bounded JSON parsing and preserve score/evidence values without interpreting paths or secrets.
- [x] Push the parser checkpoint and confirm the Rust contract tests pass: CI run 581 passed the desktop tests and all other required jobs; CodeQL run 590 passed.

### Task 3: Render the Dashboard score and evidence

**Files:**
- Create: `native/desktop/src/app/resilience_view.rs`
- Modify: `native/desktop/src/app.rs`
- Test: `native/desktop/src/app/resilience_view.rs` and Dashboard render test in `native/desktop/src/app.rs`

**Interfaces:**
- Consumes `ResilienceData` from the off-thread CLI reader.
- Renders an expandable, keyboard-reachable advisory section with score, components, copy evidence, configuration errors, and deductions.

- [x] Add `dashboard_resilience_exposes_score_topology_errors_and_deductions` for the score, component totals, empty topology, configuration errors, and deduction text.
- [x] Add `dashboard_resilience_has_a_1280_pixel_render`, included by the current CI screenshot filter, for 1280x800 and 900x620.
- [x] Confirm the UI tests fail in hosted CI before implementation: run 583 passed 219 tests and reported the four expected new dashboard/UI contract failures.
- [x] Implement the compact Portuguese presentation using existing focusable controls and no new visual style.
- [ ] Push and confirm the full required CI and CodeQL checks pass on the candidate HEAD.

### Task 4: Publish and close the review gate

**Files:**
- Modify only files already in this feature slice.

- [ ] Inspect the complete diff and scan changed files for secrets, real paths, private data, or generated artifacts.
- [ ] Create one PR referencing #99 through `E:\CodexGlobal\bin\codex-pr.ps1`; verify the published body.
- [ ] Keep issue #99 updated with the active PR and validation state.
- [ ] After the final push, post `/orcauditor review` on the PR.
- [ ] Verify review readback and CI; fix any concrete finding with a focused test and repeat the review after the corrective push.
- [ ] Finish without merging.
