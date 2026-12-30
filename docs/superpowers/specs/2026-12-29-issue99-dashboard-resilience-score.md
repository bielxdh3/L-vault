# Issue #99 Dashboard resilience score

**Status:** worker design for the next bounded issue #99 parity slice.

## Intent

The current Python Dashboard displays an advisory backup resilience score, its explicit copy topology, evidence status, and score deductions. The native Dashboard does not. Add that existing behavior to the Rust desktop so the feature is useful without claiming that a score guarantees recovery.

## Goals

- Expose the existing score and topology projection from `src/localvault/backup_score.py`, `src/localvault/backup_topology.py`, and `src/localvault/viewer.py` through a bounded read-only CLI JSON command.
- Load that result asynchronously in the native desktop through its existing local command boundary.
- Display the score, its three component totals, declared copy evidence, configuration errors, and actionable deductions on the native Dashboard.
- Preserve the Python behavior for bounded and malformed topology input, unknown evidence, shared failure domains, and future or stale timestamps by reusing the existing tested calculation.
- Keep the UI keyboard accessible and use the existing visual system and Portuguese copy.

## Non-goals

- Changing the score formula, its evidence rules, backup workflows, replica verification behavior, or restore behavior.
- Adding a new backup destination, inferring copy independence from paths, or changing the existing Python viewer.
- Porting the score engine, replica verifier, or restore evidence reader to Rust.
- Removing Python or completing the remaining issue #99 migration areas.
- Reading or writing real vault data during validation; tests use disposable fixtures.

## Constraints

- Use existing Typer/JSON and egui/app command patterns; add no dependency.
- Keep the command read-only and emit only score/evidence fields needed by the Dashboard; never include credentials or raw file contents.
- Preserve the `backup_topology.copies` limit of 20, field allowlist, text bounds, duplicate-ID rejection, and unknown evidence semantics.
- Treat the score as advisory and expose its limitations in the UI.
- Do not run Cargo, tests, builds, or compilation on this PC. Validate through GitHub CI only.
- Create one PR referencing issue #99; do not merge, deploy, or release.

## Approach

Add a read-only CLI command that calls the existing `recovery_dashboard_data` calculation and serializes a bounded score/topology payload. The desktop loads the result off the UI thread and renders it in an accessible Dashboard disclosure. This reuses the source of truth already used by the web Dashboard and matches the recent merged desktop slices, which preserve existing CLI/provider boundaries while adding native screens.

## Acceptance

- Existing Python score/topology tests remain the formula oracle; a fixture-backed CLI test proves the JSON contract, and Rust parser/UI tests prove the native consumer behavior.
- The Dashboard shows the advisory score, component totals, explicit copy evidence, topology errors, and score deductions without asserting recoverability.
- UI contract tests cover accessible names and the captured Dashboard state at both existing supported sizes in the existing CI screenshot artifact.
- CI is green on the final pushed HEAD, and the authorized `/orcauditor review` has no unresolved findings.
- No local Cargo, build, test, or compilation command is run.
