# Issue #99 desktop evidence

Each image renders the production `DesktopApp::ui` with a synthetic fixture through egui_kittest's headless WGPU renderer at 1280×800 pixels. It does not use a real vault or show a native operating-system window. The Windows desktop CI job renders them on every run and publishes them as the `desktop-screens-1280x800` artifact; the committed images are copies of that artifact.

## Loaded dashboard at 1280×800, dark theme

![Loaded dashboard with synthetic vault metrics and filenames at 1280×800](issue-99/dashboard-dark-1280x800.png)

## Health screen at 1280×800, dark theme

![Health screen with synthetic checks, indicators and the latest run](issue-99/health-dark-1280x800.png)

## Timeline screen at 1280×800, dark theme

![Timeline screen with filters, paging and synthetic dated and undated events](issue-99/timeline-dark-1280x800.png)

## Accessibility and interaction checks

- The UI contract tests find the Dashboard and Saúde buttons by accessible role and name, and use Tab and Space to reach and activate Saúde.
- The loaded dashboard exposes metric labels, the recent-files heading, and synthetic filenames to the accessibility tree.
- While a read is running, the loading message has the Status role and both actions that would start another read are disabled.
- Tab walks all 25 recent files at 900×620, and the focused row is outlined and scrolled into view.
- Health results are written as text ("OK" or "Atenção"), not signalled by color alone. The focused row's accessible name includes its result. Tab walks the checks, indicators, runs and the not-yet-evaluated note at 900×620 and scrolls the focused row into view.
- Timeline filters are labelled text fields and lists. An unusable date disables "Filtrar" and states why in a Status message. Each event's accessible name includes its kind, date and date origin.
- Tab walks a full timeline page at 900×620 and scrolls the focused event into view.
- Backups and Relatórios list runs and errors as focusable rows whose accessible names carry status, times, counts and warnings; Tab reaches the last error at 900×620. Their 1280×800 renders are in the CI artifact and are not committed.
- Backup routines started from Dashboard or Backups ask for confirmation (focus starts on Cancelar), can be operated by keyboard, and report running and finished states as Status messages. The tests replace the launcher; no real routine runs.
- Configuração is read-only. Each value is a focusable row carrying its name, value and note; long values can be opened and copied; Tab reaches the last row at 900×620. It reads only `config/config.yaml` and whether `config/auth.json` holds a password record, never through a link, and does not look up network or relative source paths. Its 1280×800 render is in the CI artifact and is not committed.
- Saúde also totals the indexed files by their recorded origin.
- Layout is checked at 900×620 and 1280×800. Selected navigation text contrast is checked in light and dark themes.

## Validation limits

The screenshot is a headless render of the app UI, not a capture of the Windows window. A real Windows screen-reader session and Windows system text scaling were not tested. All screenshot values and filenames are synthetic.
