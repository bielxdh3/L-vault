# Issue #99 desktop dashboard evidence

The image renders the production `DesktopApp::ui` with a synthetic dashboard fixture through egui_kittest's headless WGPU renderer at 1280×800 pixels. It does not use a real vault or show a native operating-system window. The Windows desktop CI job renders it on every run and publishes it as the `dashboard-dark-1280x800` artifact; the committed image is a copy of that artifact.

## Loaded dashboard at 1280×800, dark theme

![Loaded dashboard with synthetic vault metrics and filenames at 1280×800](issue-99/dashboard-dark-1280x800.png)

## Accessibility and interaction checks

- The UI contract tests find the Dashboard and Saúde buttons by accessible role and name, and use Tab and Space to reach and activate Saúde.
- The loaded dashboard exposes metric labels, the recent-files heading, and synthetic filenames to the accessibility tree.
- While a read is running, the loading message has the Status role and both actions that would start another read are disabled.
- Tab walks all 25 recent files at 900×620, and the focused row is outlined and scrolled into view.
- Layout is checked at 900×620 and 1280×800. Selected navigation text contrast is checked in light and dark themes.

## Validation limits

The screenshot is a headless render of the app UI, not a capture of the Windows window. A real Windows screen-reader session and Windows system text scaling were not tested. All screenshot values and filenames are synthetic.
