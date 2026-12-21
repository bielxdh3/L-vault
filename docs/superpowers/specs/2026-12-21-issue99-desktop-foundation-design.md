# L-Vault native Windows foundation design

**Date:** 2026-12-21  
**Issue:** [#99](https://github.com/bielxdh3/L-vault/issues/99)  
**Status:** foundation design; the GUI framework recommendation is applied to the initial shell under the task brief's instruction to choose a safe default and proceed.

## Intent

Create the first native Rust desktop foundation for L-Vault without claiming feature parity. The desktop executable will eventually replace the FastAPI/Jinja viewer and the Python runtime, but only after every existing behavior, stored format, safety property, and unattended workflow has a tested Rust equivalent. The current [desktop parity inventory](../../desktop-parity-inventory.md) remains the baseline for that work.

This foundation adds a native window, an accessible navigation model, and the first two read-only screen layouts: Dashboard and Health. It does not connect to a real or synthetic vault and does not show fabricated counts or successful health states.

## Goals

- Build a Windows desktop executable in Rust with no Electron, WebView, browser process, or local HTTP server.
- Keep the initial shell small and testable; compile and run its contract tests in hosted Windows CI.
- Separate presentation, future application services, domain rules, storage adapters, and Windows-specific operations.
- Reuse existing Rust helpers only where their current contracts fit.
- Keep the existing Python application and web viewer available until parity and safe migration are proven.
- Preserve all eleven issue areas and the secondary workflows already mapped by the inventory.

## Non-goals

- Implementing a dashboard data reader, health checks, backup actions, or any other business operation in this foundation.
- Reading, migrating, writing, or inspecting a real vault, credentials, scheduled task, disk, or VSS snapshot.
- Removing Python, FastAPI, templates, static assets, or existing CLI commands.
- Selecting installer/update technology or declaring a performance target before measuring the current baseline.
- Activating the optional Clonezilla/DiskGenius prototype or presenting a data clone as bootable.

## Constraints

- Keep the repository's Apache-2.0 licensing and English documentation conventions.
- Do not add sample metrics that could be mistaken for real vault data.
- Keep destructive clone, restore, replica, and credential paths outside this UI-only foundation.
- Use the current Python modules and route/CLI tests as behavioral evidence during migration, not as a Python runtime dependency of the desktop app.
- Preserve existing standalone Rust crate lockfiles and gates.

## Approaches considered

1. **eframe/egui (recommended and selected for the foundation).** A single Rust crate can create a native Windows window through the native eframe backend, without a browser engine. Its widget tree can expose Windows accessibility through AccessKit, and eframe/egui use permissive MIT or Apache-2.0 licensing. The tradeoff is custom-drawn controls rather than WinUI controls, so the app must deliberately implement Windows keyboard, focus, contrast, scaling, and screen-reader behavior. Pin `eframe` and `egui_kittest` to `0.38.1` in this initial crate and keep web/Wasm entry points out of the product. [eframe 0.38.1](https://docs.rs/crate/eframe/0.38.1) · [egui accessibility guide](https://github.com/emilk/egui/blob/main/docs/accessibility.md) · [egui licenses](https://github.com/emilk/egui/blob/main/Cargo.toml).

2. **Slint.** It has an official Rust API, native desktop support, and Windows-oriented native/Fluent styles. It adds a separate UI language and requires the product to choose and observe one of Slint's available license paths. That is a real maintenance and publication choice for this repository. [Slint desktop](https://slint.dev/desktop) · [Slint licensing FAQ](https://slint.dev/faqs).

3. **WinUI 3 through a C++ or C# bridge.** It provides the strongest alignment with Windows controls and Fluent conventions. Microsoft documents the supported WinUI development paths as C# and C++; bridging the Rust engine into one of those UI hosts adds a second language, interop boundary, and Windows App SDK packaging work. That is larger than this foundation needs. [Microsoft WinUI 3](https://learn.microsoft.com/en-us/windows/apps/winui).

**Recommendation applied:** use eframe/egui for the foundation because the user asked for an all-Rust rewrite and a simple, performant native desktop app, and this route introduces no WebView or additional license-choice workflow. The screen is a native executable with custom-rendered widgets; it is not a promise that every control is a WinUI system control. The owner can revisit this before the feature-by-feature UI migration if Windows-native control fidelity proves more important than the smaller Rust-only boundary.

## Proposed crate and layer structure

```mermaid
flowchart TD
  Desktop[ native/desktop: eframe window and screen presentation ]
  App[ proposed application services and background job contracts ]
  Domain[ proposed domain rules and typed results ]
  Storage[ proposed SQLite, config, manifests, and filesystem adapters ]
  Windows[ existing or future Windows adapters: VSS, disk identity, elevation, scheduler ]
  Integrity[ existing native/integrity crate ]
  Restore[ existing native/restore_selection crate ]
  VSS[ existing native/vss_snapshot helper ]
  Reference[ current Python modules and tests: migration reference only ]
  Desktop --> App
  App --> Domain
  App --> Storage
  App --> Windows
  App --> Integrity
  App --> Restore
  Windows --> VSS
  Reference -. behavior and compatibility evidence .-> Domain
  Reference -. behavior and compatibility evidence .-> Storage
```

- **`native/desktop` (created now):** standalone Cargo package for the executable, eframe application object, screen views, and UI state. It has no dependency on Python or the local web viewer. It stays separate from the existing crates to avoid changing their independent lockfiles and CI commands.
- **Application services (future Rust crate, only when the first operation is ported):** own commands and job lifecycle for backups, imports, verification, restore, and other existing workflows. Long-running work runs outside the UI thread. Progress, cancellation, and terminal results mirror the existing operation where that operation supports them.
- **Domain rules (future module first, crate only when useful):** pure types, validators, and projections. Keep behavior independent from eframe, Python, SQLite, filesystem paths, and Windows APIs.
- **Storage adapters (future Rust modules):** read and write the existing SQLite, config, index, manifest, and backup formats only after fixture-backed compatibility and rollback tests define their contract. Do not initialize or migrate a user's vault from the foundation shell.
- **Windows adapters:** isolate VSS, disk identity/protected-role checks, elevation, and task scheduling. Keep the existing trust and confirmation boundaries when porting those flows.
- **Existing Rust helpers:** use `native/integrity` for its tested read-only hash/catalog contract and `native/restore_selection` for its pure restore-selection contract when their owning operations are migrated. Keep `native/vss_snapshot` behind the authorized clone flow; its README says a live VSS request has not been validated.
- **Python backend reuse:** do not embed, spawn, or require the Python package in the final desktop runtime. Port behavior incrementally from the mapped Python modules, retaining the original implementation and its tests as the compatibility reference until each Rust slice has equivalent fixture-backed contracts. Retire the Python runtime and web viewer only after all issue acceptance gates pass.

## Initial UI

Use the UI-UX Pro Max minimalism direction: clear hierarchy, generous spacing, restrained color, visible keyboard focus, no animation in this shell, and no icon-only navigation. The generated design-system search returned an irrelevant marketing layout, so its page pattern and font recommendations are discarded; the minimalism style match is used only as a visual direction. Keep copy in Portuguese to match the current viewer.

The initial navigation exposes only **Dashboard** and **Saúde**, matching the current `/` and `/control` areas. Both views state that vault data is not loaded. They contain no fabricated counts, success indicators, destructive buttons, or actions that the app cannot perform. Other areas remain in the parity inventory and will enter the UI only with their existing contracts.

Use eframe built-in widgets so controls receive AccessKit roles and names. Add an automated UI contract test that activates Saúde by its accessible button label and verifies the resulting screen. Check layout at the supported initial window size and its minimum size before the first screen implementation is accepted.

## Decisions still open for the owner

- Whether to keep eframe/egui after reviewing the first native screens, or switch to Slint/WinUI before significant feature migration.
- Supported Windows versions and the installer/update mechanism.
- Exact read/write migration rules for SQLite schemas, config files, backup manifests, authentication state, and credentials, including rollback behavior.
- How scheduled operations and the existing CLI commands will remain usable after removing the Python runtime.
- Which archive and email formats require in-process previews, and which native media/codec dependencies are acceptable.
- The final light/dark theme, system font scaling policy, keyboard shortcuts, and real Windows screen-reader acceptance plan.
- Representative large-vault workload and resource baselines before setting numeric performance gates.

## Foundation acceptance

- `native/desktop` builds and its tests pass with locked dependencies on hosted Windows CI.
- Dashboard and Health are keyboard-operable, have named accessible controls, and visibly communicate unavailable data without claiming success.
- The PR retains the current web/Python implementation and all mapped behavior; no real vault or destructive operation is exercised.
- The architecture, selected default, tradeoffs, and open owner decisions are recorded here and referenced from the PR.
