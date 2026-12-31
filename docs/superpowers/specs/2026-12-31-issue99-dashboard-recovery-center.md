# Issue #99 Dashboard recovery center

**Status:** worker design for the next bounded issue #99 parity slice.

## Intent

The Python Dashboard shows a recovery center with source-specific freshness, capacity, incomplete runs, synthetic restore tests, and durable restore-drill evidence. The native Dashboard only shows the advisory resilience score, its copy topology, and deductions. Add the existing recovery-center projection to the same bounded native Dashboard read without changing the underlying recovery calculations.

## Goals

- Extend `dashboard-resilience --root <vault>` to include the bounded read-only recovery-center projection already computed by `recovery_dashboard_data(paths(root))`.
- Keep only the fields needed by the Dashboard: freshness states and evidence metadata, gaps, free/minimum space, incomplete runs, the latest synthetic test, and the validated restore-drill summary. Never include raw evidence payloads, file contents, or credentials.
- Parse the extended schema in the native desktop with the existing bounded JSON rules and keep malformed or over-limit payloads non-fatal.
- Display a keyboard-reachable recovery-center disclosure on the native Dashboard with source freshness, capacity, incomplete runs, synthetic-test warning, restore-drill status, gaps, and recent incomplete-run rows.
- Cover the CLI contract, Rust parser, UI labels, and dark/light renders at 1280x800 and 900x620.
- Keep Portuguese desktop copy, concise status/warning text, and no double borders or filler paragraphs.

## Non-goals

- Changing recovery scoring, freshness windows, restore-drill validation, replica verification, or backup workflows.
- Adding new recovery actions or navigation shortcuts that duplicate the existing desktop sidebar.
- Porting the recovery or health engines to Rust, or removing Python.
- Reading or writing a real vault during validation; tests use disposable fixtures.
- Running Cargo, tests, builds, or compilation locally; validate through GitHub CI only.

## Constraints

- Use the existing Typer/JSON command and egui/kittest patterns; add no dependency.
- Preserve payload bounds (10 incomplete runs, 4 gaps, field text limits, no evidence bodies) and reject contradictory `healthy` or `low_space` flags.
- Create one PR referencing issue #99; do not merge, deploy, or release.

## Acceptance

- A fixture-backed CLI test proves the recovery-center JSON fields, low-space and incomplete-run facts, synthetic-test separation, durable restore-drill summary, and sanitized failure details.
- Rust parser tests prove valid recovery data is preserved and malformed, over-limit, old-schema, or contradictory payloads are rejected.
- UI tests prove source states, capacity, gaps, runs, synthetic warnings, and current-evidence behavior at both supported sizes and themes.
- CI is green on the final pushed HEAD, and the authorized `/orcauditor review` has no unresolved findings.