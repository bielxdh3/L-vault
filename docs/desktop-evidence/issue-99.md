# Issue #99 desktop evidence

Each image renders the production `DesktopApp::ui` with a synthetic fixture through egui_kittest's headless WGPU renderer at 1280×800 pixels, or at 900×620 where noted. It does not use a real vault or show a native operating-system window. The Windows desktop CI job renders them on every run and publishes them as the `desktop-screens-1280x800` artifact; the committed images are copies of that artifact.

## Loaded dashboard at 1280×800, dark theme

![Loaded dashboard with synthetic vault metrics and filenames at 1280×800](issue-99/dashboard-dark-1280x800.png)

## Health screen at 1280×800, dark theme

![Health screen with synthetic checks, indicators and the latest run](issue-99/health-dark-1280x800.png)

## Timeline screen at 1280×800, dark theme

![Timeline screen with filters, paging, open actions and synthetic dated and undated events](issue-99/timeline-dark-1280x800.png)

## Timeline archived copy disclosure at 1280×800, dark theme

![Timeline with the archived copy disclosure expanded and its open action](issue-99/timeline-copy-dark-1280x800.png)

## Message opened from the timeline at 1280×800, dark theme

![Synthetic message detail with the return action to the timeline](issue-99/timeline-message-dark-1280x800.png)

## Accessibility and interaction checks

- The UI contract tests find the Dashboard and Saúde buttons by accessible role and name, and use Tab and Space to reach and activate Saúde.
- The loaded dashboard exposes metric labels, the recent-files heading, and synthetic filenames to the accessibility tree.
- While a read is running, the loading message has the Status role and both actions that would start another read are disabled.
- Tab walks all 25 recent files at 900×620, and the focused row is outlined and scrolled into view.
- Health results are written as text ("OK" or "Atenção"), not signalled by color alone. The focused row's accessible name includes its result. Tab walks the checks, indicators, runs and the not-yet-evaluated note at 900×620 and scrolls the focused row into view.
- Timeline filters are labelled text fields and lists. An unusable date disables "Filtrar" and states why in a Status message. Each event's accessible name includes its name, kind and date, without technical date evidence fields. Events and archived copies have named open actions that read the target's SQLite row id directly (even when the Gmail `gmail_id` differs or the photo is not on the loaded gallery page), open the matching Photos or Gmail detail with a "Voltar para a linha do tempo" action, keep the filters and page, and return keyboard focus to the event or to the copy with its disclosure reopened. Back that opens from the gallery or message list keeps its existing behavior.
- Tab walks a full timeline page, including its open actions, at 900×620 and scrolls the focused event into view.
- Backups and Relatórios list runs and errors as focusable rows whose accessible names carry status, times, counts and warnings; Tab reaches the last error at 900×620. Their 1280×800 renders are in the CI artifact and are not committed.
- Backup routines started from Dashboard or Backups ask for confirmation (focus starts on Cancelar), can be operated by keyboard, and report running and finished states as Status messages. The tests replace the launcher; no real routine runs.
- Gmail searches by text, sender, date range and attachments, pages of 20, and opens a message view. Message content is shown as plain text only (no HTML rendering, no remote loading); files are read and offered only from inside the vault folder; "Mostrar na pasta" selects the file in Explorer and never opens or runs it. Only the first 32 MiB of a message file are read; the screen says when the file was cut or could not be read, instead of saying the message has no text. Date filtering and ordering use the parsed `Date` header. A message can be deleted from its list row or its message view after a short confirmation: only the local copy is deleted (`delete-file`), with its stored text, HTML and unshared attachments; shared files remain. The Gmail upkeep commands (`gmail-dedupe-audit`, `rename-gmail-files`, `gmail-repair-runs`) are in Manutenção. Its renders, including the list delete confirmation (`gmail-delete-dark` and `delete-confirm-dark`), are in the CI artifact and are not committed.
- Configuração is read-only for the status rows and editable for the supported fields; the OAuth form (`Configurar OAuth do Gmail`) writes `config/google_oauth_client_secret.json` through `write-gmail-oauth --from-stdin`, keeps the secret in a hidden field and passes it only on standard input, and clears it after a failed save. Each value is a focusable row carrying its name, value and note; long values can be opened and copied; Tab reaches the last row at 900×620. It reads only `config/config.yaml` and whether `config/auth.json` holds a password record, never through a link, and does not look up network or relative source paths. Its 1280×800 render is in the CI artifact and is not committed.
- Saúde also totals the indexed files by their recorded origin.
- The Dashboard recovery center is a keyboard-reachable disclosure whose header carries the overall state (`Evidências atuais` or `Requer atenção`). It reports one short plain-Portuguese freshness row per item (daily backup, full verification, replica, real restore drill): never-run items show only the name and situation, and items with a run show the name, situation and date, without placeholder fields, raw evidence-source names, reason codes or duplicate gap rows; free/minimum space with a low-space warning; incomplete or flagged runs with translated source, mode and status labels; stale interruptions; the latest synthetic recovery test, explicitly not restore evidence; and the validated restore-drill result, with failure stages in plain Portuguese. Synthetic restoration is never shown as real restoration, and a failed or absent durable drill remains explicit. Source freshness, gaps, capacity and runs come from the same `recovery_dashboard_data` projection used by the web Dashboard. At 900×620, Tab reaches every recovery row and scrolls the focused row into view, while the recent-files heading and the start of that list stay inside the window.
- Clone de dados shows the optional legacy section only when legacy clone is enabled by configuration. When shown, its buttons are disabled while a legacy read or the first-party clone is running, show a loading Status message, and present plain Portuguese factual rows without filler text or the word "legado" in button labels. The tests replace the command line; parsers are checked against synthetic JSON and text without raw codes, filenames or paths, and both enabled and disabled states render in the CI artifact.
- Layout is checked at 900×620 and 1280×800. Selected navigation text contrast is checked in light and dark themes.
- Manutenção lists the command-line routines for integrity, source intake (including `Importar inbox`, the web panel's `ingest-all`), Gmail upkeep, media indexing and scheduled tasks. Each one asks for confirmation (focus starts on Cancelar), then shows the exit status and the last lines of its log. Installing scheduled tasks needs the app to be run as administrator. The tests replace the command line; no real routine or task registration runs. Its renders are in the CI artifact and are not committed.
- "Criar cofre" is in the shared header after "Abrir cofre" in the keyboard order; the window shell shows the folder picker. Choosing a folder asks for confirmation with Cancel focused, creates the vault with `init`, and opens it only after success. Errors are shown as a Status message and can be dismissed. Cancelar and Fechar return focus to "Criar cofre". "Buscar no conteúdo" is in Fotos e vídeos, focuses its query field, disables "Buscar" while empty or running, announces progress, and lists plain results, empty results or a short failure message. Enter keeps focus in the query field, "Voltar para fotos" returns focus to "Buscar no conteúdo", and Tab reaches each result title and scrolls it into view. A disabled or unprepared index is shown as such instead of as no results; Configuração can enable text indexing for that guidance.

## Dashboard file actions (CI artifact only)

- `dashboard-delete-confirm-dark` renders the Dashboard with a loaded synthetic vault and recent file, after asking to delete it. Cancel is focused and the delete command has not run.
- `dashboard-open-warning-dark` renders the Dashboard with a disposable fixture vault after requesting to open a generic file. Cancel is focused; no plaintext copy is created and the default-app handler is not called.
- Both states are captured at 1280×800 and 900×620. Their screenshots are published in the CI artifact and are not committed.

## Dashboard recovery center (CI artifact only)

- `dashboard-recovery-dark` and `dashboard-recovery-light` render the Dashboard with the synthetic recovery center expanded at 1280×800 and 900×620.
- The fixture shows concise freshness rows (no placeholders or ages): one current source, missing verification, a failed replica, a failed real restore drill with the failure stage in Portuguese, low space, incomplete runs with translated labels, no separate gap rows, and a synthetic recovery test warning.
- The renders are published in the CI artifact and are not committed.

## Data Clone (CI artifact only)

- `data-clone-dark` renders the native screen with a synthetic vault and synthetic source, target, and protected-disk labels.
- The view shows the readiness check and the typed confirmation requirement. It does not run the provider or touch a physical disk.
- Both 1280×800 and 900×620 renders are published in the CI artifact and are not committed.

## Legacy clone section (CI artifact only)

- `legacy-clone-disabled-dark` renders Clone de dados at 1280×800 and 900×620 with legacy clone disabled by configuration, the default. The legacy section is not shown.
- `legacy-clone-enabled-dark` renders the section at both sizes when legacy clone is enabled by configuration. It has no filler sentence and no filler status rows; it offers only the read-only actions that return useful facts through `disk-clone-status`, `disk-clone-check` and `disk-clone-artifact-status`, with plain labels that do not say "legado" and never offers a clone action.
- Results are plain Portuguese factual rows with no raw state codes, command output, filenames or private paths. Filler rows (`Execução real`, `Inicialização física testada`) are not produced; results of a requested action always show, including failures and absent items. The tests replace the command line; the Rust parsers are unit-tested with bounded synthetic JSON and text fixtures, and the CLI commands are unchanged.
- The renders are published in the CI artifact and are not committed. Legacy clone remains optional and is not bootability evidence.

## Vault creation and content search (CI artifact only)

- `create-vault-confirm-dark` and `create-vault-confirm-light` render the shared header after choosing a folder for "Criar cofre". Cancel is focused and the command line has not run yet. Confirming runs `init --root <folder>`, which creates the vault folders, configuration and empty index while keeping any existing configuration. The desktop flow does not set the web panel password. The tests replace the command line; no real vault is created.
- `create-vault-error-dark` and `create-vault-error-light` render the dismissible creation failure.
- `semantic-search-dark` and `semantic-search-light` render "Buscar no conteúdo" inside Fotos e vídeos with synthetic plain-text results. A query runs `semantic-search --root <folder> --top-k 10 -- <query>` through the command line, with an empty or oversized query never sent. Results show only a file or message title, its kind and a snippet; source references, scores and technical fields are not shown. Local text indexing is opt-in, so with the default configuration there is no index and no embedding download or credentials are used; the command reports whether the index is ready, missing, disabled or unreadable, and the screen says when the index is disabled, not yet prepared or unreadable instead of reporting no results. Configuração can enable local text indexing, and Manutenção's "Atualizar o índice de busca" prepares the index, discarding a corrupt or incompatible derived index before rebuilding it. The tests replace the command line; the JSON contract is also parsed and bounded in unit tests.
- `semantic-search-empty`, `semantic-search-error`, `semantic-search-disabled`, `semantic-search-missing` and `semantic-search-unavailable` render those states in dark and light.
- All vault creation and content search states are captured at 1280×800 and 900×620. Their screenshots are published in the CI artifact and are not committed.

## Validation limits

The screenshot is a headless render of the app UI, not a capture of the Windows window. A real Windows screen-reader session and Windows system text scaling were not tested. All screenshot values and filenames are synthetic.
