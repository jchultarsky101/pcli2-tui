# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Clicking a folder's marker in the tree expands or collapses it; expanding also
  shows the folder's assets.
- Clicking anywhere else on a folder's row shows its assets, as `Enter` does,
  without expanding it. Clicking the folder already shown leaves the grid alone.

### Changed
- The folder tree's expand/collapse markers are now `[+]`/`[-]` instead of
  `▸`/`▾`, which were hard to see and hard to click.
- Opening several folders in quick succession skips the listings still waiting
  that a later one has replaced.

### Fixed
- The mouse no longer reaches the panes behind the sign-in modal or the
  environment, theme and file pickers.

## [0.4.0] - 2026-12-28

### Added
- Sign in from the TUI. When the credentials are missing or were refused — a
  fresh machine, an expired login, or a rotated client secret — a sign-in modal
  opens by itself and asks for the client ID and client secret. It performs the
  same steps `pcli2 auth login` does (the same token exchange, the same
  credential store, in the same order), so the credentials are only stored once
  the auth server has accepted them and a mistyped secret never replaces a
  working one; on success the TUI reconnects with the fresh credentials. The
  client secret is masked as you type and never reaches the screen in the clear.
  A fresh setup no longer dead-ends at the command line.
- `l` on the error overlay opens the sign-in modal, for the mid-session case of
  a rotated secret the running connection cannot pick up on its own. The failure
  stays in state, so `r` still retries it once the modal is dismissed.
- The environment picker signs in on the spot: settling on an environment with no
  stored credentials opens the sign-in modal over the picker's lists (targeting
  that environment) instead of showing a message to retry past.

## [0.3.0] - 2026-12-28

### Added
- Upload / download from the TUI. `o` streams the selected asset — from the
  folder grid or the open search results window, the same asset context as
  `d`/`m` — to the download directory. PCLI2 writes it atomically (a `.part`
  file renamed into place only once it has arrived whole), so a large model is
  never held in memory and a failed transfer leaves no half-written file. A
  download never overwrites a file already in the download directory — or one a
  transfer in flight is writing — so the name is numbered (`model (1).step`,
  `model (2).step`, …) instead.
- `u` opens a file picker that browses the local filesystem; Enter on a file
  uploads it into the folder whose assets are shown in the grid. The worker
  resolves the folder's path with PCLI2's own helper — the same one the CLI's
  create command uses — so the asset lands exactly where the `pcli2` command-line
  tool would have put it. A folder must be open first (the tenant root is not a
  folder the picker can name), and an upload whose name is already an asset in
  that folder is refused with the picker still open: the TUI never replaces or
  deletes existing assets. A successful upload refreshes the folder's listing so
  the new asset appears.
- The download directory is the TUI's own setting — `download_dir` in its config
  file — defaulting to the platform's download directory. A leading `~` is
  expanded, and an unset or empty value falls back to the platform's directory.
- Downloads and uploads are retryable: a failure opens the error overlay and `r`
  re-sends the last failed transfer, asset and destination and all.

## [0.2.0] - 2026-12-28

### Added
- Theming: `t` opens a theme picker that lists the built-in colour themes —
  `default`, `nord`, `gruvbox`, and `tokyo-night`. The theme under the cursor is
  previewed live: the whole screen, the picker included, wears it as the cursor
  moves. Enter keeps the previewed theme and remembers it for the next run; Esc
  puts the theme back; `q` quits. A theme is a set of named *roles* — the focused
  pane, the folder you are in, an asset's processing status — so every theme
  keeps the same roles and only the hues change: colour stays reserved for
  meaning, and a status can never wear the wrong colour whatever palette is on.
- The TUI's own config file, beside PCLI2's: the chosen theme is remembered in a
  `config.yml` in a `pcli2-tui` directory (`~/Library/Application Support/pcli2-tui/`
  on macOS; set `PCLI2_TUI_CONFIG_DIR` to point somewhere else), written the way
  PCLI2's own is — YAML, creating the directory when it is not there yet. A
  missing, unparseable, or unrecognised theme is not an error: the default theme
  is used, so the UI always has a palette.

### Changed
- The UI renders with the theme it is wearing instead of a fixed palette: every
  colour is a theme role (accent, muted, danger, warning, success, badge), so a
  different palette keeps every one of them and only changes the hues. The
  default theme is the palette the UI shipped with, so a missing or unknown
  theme renders exactly as before.

## [0.1.0] - 2026-12-28

### Added
- Two-pane folder/asset browser TUI: a navigable folder tree (expand/collapse,
  active-folder selection) on the left and the selected folder's asset grid on
  the right. Vim-style keybindings with arrow aliases, built on
  ratatui/crossterm. All API calls go through the PCLI2 library and reuse its
  configuration and credential store.
- A breadcrumb line under the header that always shows the path of the folder
  under the tree cursor, truncating from the left when it outgrows the line.
- Connected folder tree: `├─`/`└─` connectors with `│` guide lines, expand
  indicators (`▾`/`▸`), and the folder whose assets are shown highlighted in
  the accent colour.
- Pagination for long folder lists: `PgUp`/`PgDn` page by one screenful (the
  page size follows the terminal height), a position counter in the tree pane
  title, and a scrollbar that appears only when the tree overflows its pane.
- Semantic status colours for asset processing state (finished green, in-flight
  yellow, error red, everything else quiet grey).
- The asset pane is a sortable grid — Name · Assembly · Type · Status · Created
  · Updated · UUID. `s` cycles the sort column and `S` reverses the direction;
  the active column is marked `▲`/`▼` in the header. The assembly badge (`⚙`)
  has its own column and the UUID column shows the asset's full identifier.
  Sorting is client-side (the data is already loaded), so it is instant. The
  Type column shows the file extension taken from the name (the API's own
  `file_type` is near-constant), and Created/Updated show the date part of the
  ISO timestamp while sorting on the full timestamp keeps the order
  chronological. There is no Size column: the API never reports one for assets
  on this tenant.
- Horizontal scrolling for the asset grid: when the columns do not fit the pane,
  `←`/`→` shift the visible window (a horizontal scrollbar shows the position)
  instead of squeezing the columns. The Name column stays frozen at the left
  edge while the rest scroll, so every row stays identifiable.
- An activity spinner (braille dots) that animates in the header and the panes
  while an API request is in flight, from the moment it is sent until the
  response is rendered.
- A modal error overlay: when an API call fails, a red-bordered panel opens by
  itself naming the failure ("Listing assets failed"), showing the whole
  message word-wrapped (never truncated), the folder it happened in, and the
  keys that dismiss (`esc`) or retry (`r`) it. The background panes fade back.
  Dismissing leaves a header chip (`✗ Listing assets failed · e to view`) so
  the failure is never silently lost; `e` reopens the overlay. The worker's
  startup sequence is retryable, so a network blip — or signing in with
  `pcli2 auth login` in another shell and pressing `r` — recovers without
  restarting the TUI. A pane whose listing failed says `— load failed —`
  instead of pretending to be empty.
- Tenant-wide text search: `/` opens a floating input box (every key types into
  the query; Enter searches, Esc cancels), and the matches open in a floating
  results window — a grid that is a superset of the folder's asset list
  (Name · Path · Assembly · Type · Status · Created · Updated · UUID, the Name
  column frozen, horizontal scroll when the window is too narrow) in the API's
  relevance order. The Path column grows to the longest match's path — capped,
  with an ellipsis beyond the cap — so full paths display instead of being
  silently clipped. The window says `(more)` when the limit cut the result set
  short, `r` runs the query again, and Esc closes it back to the folder view. A
  failed search opens the error overlay on top of the window and `r` retries it;
  the window says `— search failed —` instead of pretending to have no matches.
- Details popup and clipboard copy: `d` opens a centred panel with the selected
  asset's every field — Name, UUID, Path, Assembly, Type, Status, Created,
  Updated, one per line, the full path never truncated (it wraps when it
  outgrows the terminal). It opens from the asset grid or from an open search
  results window; `y` copies the same text to the system clipboard and the
  status line reports the outcome; Esc closes it.
- Geometric part-to-part search: `m` opens a similarity threshold box for the
  selected asset (pre-filled with 80, the CLI's own default; Enter searches,
  Esc cancels, a threshold outside 0–100 or not a number says so and keeps the
  box open). The tenant's parts that match it at least that closely open in the
  results window — the search grid plus a Similarity column, titled with what
  the matches are similar *to*. `r` runs it again, and a failed geometric
  search opens the error overlay and retries like a text search does.
- Resizable panes: `[`/`]` move the divider between the folder tree and the
  asset grid one step at a time (10%–90%, neither pane squeezed out). Mouse
  hit-testing follows the divider, so clicks keep landing where the panes are
  drawn.
- `d` and `m` work from either pane: the folder grid's selection is on screen
  whichever pane has focus, so the details popup and the geometric threshold
  box open from the tree pane too. Pressing either with nothing under the
  cursor says so in the status line instead of the press going unanswered,
  and the folder panes' and the search results window's footers hint at both
  keys.
- Sortable search results: the results window sorts with the same keys and
  markers as the folder grid — `s` cycles the column, `S` reverses, and the
  active column wears `▲`/`▼`. The search grid's cycle adds Path, and the
  geometric one adds Similarity. Each run starts in the API's own order
  (relevance for a text search, similarity for a geometric one) — the sort is
  a view of the results on screen, not a standing preference.
- Help pane: `?` opens a floating panel listing every key in the app, grouped
  by where it works — global, folder tree, asset grid, search results, the
  input boxes, the details popup, the error overlay, and the mouse. It is
  modal over everything but the error overlay: `?` or Esc closes it, q quits,
  and it opens from the details popup and the search results window too. In
  the input boxes `?` types itself, like every other key.
- Environment and tenant picker: `E` opens a modal picker that walks the
  configured environments and then the tenants of the one you settle on (the
  remembered tenant starts under the cursor, marked `· current`). Enter selects
  or switches, Esc walks back a stage or closes. Switching writes the active
  environment and tenant back to PCLI2's config file and reconnects the session
  on a clean folder view, so the choice persists for `pcli2` and the next TUI
  run. When no tenant is configured, the picker opens by itself at startup
  instead of failing; a failed tenant listing says so inside the picker rather
  than over it. The help pane and the footer hint at the keys.
- Mouse support: a click focuses the pane it lands in and selects that row, the
  wheel scrolls the pane under the pointer, and a touchpad's horizontal swipe
  scrolls the asset grid.
- `Shift+Tab` switches panes in reverse (with two panes, the same toggle as
  `Tab`).
- `scripts/tui_screen.py`: development aid that drives the TUI through a PTY and
  reconstructs the rendered screen (requires `pyte`).
- Project scaffolding: dual MIT / Apache-2.0 licensing, CI, contribution guide.
- `examples/smoke.rs`: read-only check that drives the PCLI2 library end to end
  (configuration, credentials, tenant, folder hierarchy, asset listing).
- Managing environments from the environment picker: `a` opens a step-by-step
  add wizard — the name, then the API, UI, and auth base URLs, each pre-filled
  with PCLI2's own defaults so Enter accepts them as they are — and `d` opens a
  delete confirmation for the environment under the cursor, which says when that
  one is the active environment and its selection will be cleared. Both write
  through PCLI2's own atomic save: adding puts the new environment in the
  configuration and under the picker's cursor (the active selection is untouched
  until a deliberate Enter), and removing takes one out — clearing the active
  selection and reopening the picker when the one removed was the active
  environment. The name is validated as it is typed (non-empty and not taken),
  and the footer and help pane hint at the keys.
- One-line installers for every release, built with
  [cargo-dist](https://github.com/axodotdev/cargo-dist): a shell installer for
  macOS (Apple Silicon), a PowerShell installer and an MSI for Windows, and a
  Homebrew formula (`brew install jchultarsky101/pcli2-tui/pcli2-tui`). The
  installers place the binary — and an updater that keeps it current — in
  Cargo's bin directory, like PCLI2. `pcli2-tui --version` reports the version.

### Changed
- The header title is now the project's display name, `PCLI2 TUI`, with dim
  middot separators between the environment and tenant, and the footer's key
  hints are styled (bold keys, quiet actions) so they read at a glance. The pane
  titles are consistent (` Folders 1 / 211 `, ` Assets /Ralph · 1 / 35 `).

### Fixed
- Mouse clicks on a scrolled pane select the row actually under the pointer. The
  folder tree and asset grid auto-scroll to their selection and record where they
  scrolled to, but the hit-testing ignored that offset, so clicking a visible row
  in a scrolled list resolved to the wrong row (often the top of the list). The
  widgets' scroll state is now kept across frames and added to the click's row
  before clamping.
- The details popup and the other modals no longer dismiss the search results
  window underneath them. The overlays were drawn in one exclusive chain, so
  opening `d` (or `m`, or `?`) over the open window skipped the window entirely
  and it looked dismissed. The search window (and the input box) are now views
  drawn under the popups, which float over them — the same way the folder grid
  stays on screen behind a popup — so `d`/`y` read the row under the cursor in
  the window that is actually open.
- Removing the active environment no longer ends in a misleading "access token
  not found" connection error: the startup sequence now checks whether there is a
  tenant to connect to before building a client, so a configuration with no
  active tenant — right after the active environment was removed, for instance —
  reopens the environment picker instead. The first run benefits too: with no
  configuration yet, the picker opens (ready to add an environment) rather than
  a connection error to retry past.