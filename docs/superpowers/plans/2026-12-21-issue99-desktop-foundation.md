# L-Vault desktop foundation implementation plan

> **For agentic workers:** Use the inline native execution method for this plan. This worker may not start subagents. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add an accessible, compiling Rust desktop shell for the first Dashboard and Health screens while recording the longer migration architecture.

**Architecture:** Keep `native/desktop` as a standalone eframe package so existing crate lockfiles and CI jobs remain independent. Use a small screen-state model and built-in egui widgets; no storage, Python calls, browser engine, fabricated vault data, or operational commands enter this foundation.

**Tech Stack:** Rust 2024, Rust 1.95 minimum for this package, eframe/egui 0.38.1, egui_kittest 0.38.1, hosted Windows CI.

**Spec:** `docs/superpowers/specs/2026-12-21-issue99-desktop-foundation-design.md`

## Global Constraints

- Issue #99 defines the final migration scope; this foundation does not claim parity.
- Do not add Electron, WebView, an embedded browser, a local web server, or a Python runtime dependency.
- Do not remove the current Python viewer, templates, CLI, or existing Rust crates.
- Do not read or change a real vault, real credentials, scheduled tasks, disks, or VSS snapshots.
- Preserve existing standalone Rust crate lockfiles and CI contracts.
- Use Portuguese copy in the initial screens and do not show synthetic metrics or successful status.
- Reference issue #99 in the PR; do not edit or close it. Do not merge, deploy, or release.
- Every commit must contain exactly one `Co-authored-by: Codex <codex@openai.com>` trailer.
- Push checkpoint commits to `bielxdh3/l99-fundacao` after their applicable validation; create one PR when the foundation slice is complete.

## Review Focus

- Default startup opens Dashboard and Health is the only other active screen; test the initial view and route transition.
- A user without loaded vault data sees an unavailable/empty state with no invented counts or healthy result; assert the visible accessible labels.
- Keyboard activation reaches Saúde by its named native accessibility control; test role, label, and resulting screen.
- Both the initial and minimum window sizes keep Dashboard and Health headings reachable; render through the test harness at both sizes and inspect the final native screen when the runner allows it.
- The first phase exposes no backup, restore, clone, delete, or credential action; assert the navigation/control inventory.

---

### Task 1: Record the foundation design and implementation plan

**Files:**
- Create: `docs/superpowers/specs/2026-12-21-issue99-desktop-foundation-design.md`
- Create: `docs/superpowers/plans/2026-12-21-issue99-desktop-foundation.md`

**Interfaces:**
- Consumes: issue #99 and existing `docs/desktop-parity-inventory.md`.
- Produces: the proposed crate/layer boundary, selected initial GUI default, alternatives, open owner decisions, scope and validation contract for Task 2.

- [x] Write the design with eframe/egui selected for this foundation and record Slint and WinUI 3 tradeoffs.
- [x] Reuse the existing parity inventory as the behavior map; do not duplicate or rewrite it.
- [x] Run `git diff --check`; exit 0 with no whitespace errors.
- [x] Verify each relative Markdown link in the design resolves to a tracked file and both issue links name #99; all local targets exist and both external URLs end in `/issues/99`.
- [x] Commit the verified documentation checkpoint: `d9c947e`.

### Task 2: Add the native desktop shell and Windows CI gate

**Files:**
- Create: `native/desktop/Cargo.toml`
- Create: `native/desktop/Cargo.lock`
- Create: `native/desktop/.gitignore`
- Create: `native/desktop/src/lib.rs`
- Create: `native/desktop/src/main.rs`
- Create: `native/desktop/src/app.rs`
- Create: `native/desktop/tests/ui_contract.rs`
- Modify: `.github/workflows/ci.yml`

**Interfaces:**
- Consumes: the screen and empty-state contract in the design doc.
- Produces: `DesktopApp`, with Dashboard as the default view, a named Dashboard/Health navigation control, and separate views that show no unavailable data as if it were known.

- [x] Add the standalone package manifest and lockfile, then write the UI contract tests. Assert the accessible `Saúde` control switches screens by keyboard, the Dashboard has no loaded data, minimum-size navigation remains reachable, and no unimplemented operations appear.
- [x] Add `main_content_fits_initial_and_minimum_widths`; no accessible container exceeded either the 900px or 1160px viewport, so no width change was needed.
- [x] Add only the minimum compileable empty-view API, then run the UI contract target; navigation/empty-state tests failed because their named controls/headings were missing, and the absence-of-actions test passed.
- [x] Implement the smallest eframe shell and two view layouts with visible keyboard focus and Portuguese copy.
- [x] Run `cargo test --test ui_contract --manifest-path native/desktop/Cargo.toml`; all five UI contract tests passed.
- [x] Run `cargo fmt --check --manifest-path native/desktop/Cargo.toml`; exit 0.
- [x] Run `cargo check --locked --manifest-path native/desktop/Cargo.toml`; exit 0 and the `lvault-desktop` binary was checked.
- [x] Run `cargo test --locked --manifest-path native/desktop/Cargo.toml`; exit 0 with all five UI contract tests passing.
- [x] Add a Windows CI job that checks Rust 1.95+ and runs the same format, locked check, and locked test commands in `native/desktop`.
- [x] Launch the native window; Windows reported the `L-Vault` window title. The available REA capture provider rejected this Windows target as macOS-only, so screenshot review, a real screen reader, system text scaling, and real-vault behavior remain unvalidated.
- [x] Commit the app and CI gate together after local checks pass.

### Task 3: Final exact-head review and publication

**Files:**
- Modify only any files needed to address a concrete review or CI finding.

**Interfaces:**
- Consumes: verified commits from Tasks 1 and 2.
- Produces: one PR referencing #99, with green exact-head CI before the single `/orcauditor review` request.

- [ ] Run `git diff --check`, Rust format/check/test, and a scan of changed files for secrets, private data, or generated artifacts; **Expected:** all commands exit 0 and the scan reports no private material.
- [ ] Push the task branch and create one PR through the configured repository PR wrapper, using `Refs #99` and a `Decisions` section in the body.
- [ ] Verify the published PR body, wait for exact-head CI/CodeQL, request `/orcauditor review` once after CI is green, and address any findings within the review budget.
- [ ] Do not merge, deploy, release, or edit/close issue #99.
