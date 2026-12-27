# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Two-pane folder/asset browser TUI: a navigable folder tree (expand/collapse,
  active-folder selection) on the left and the selected folder's asset list
  (name, processing status, assembly badge, size) on the right. Vim-style
  keybindings with arrow aliases, built on ratatui/crossterm. All API calls go
  through the PCLI2 library and reuse its configuration and credential store.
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
- The asset pane is a sortable grid — Name · Type · Size · Status · Created ·
  Updated. `s` cycles the sort column and `S` reverses the direction; the active
  column is marked `▲`/`▼` in the header. Sorting is client-side (the data is
  already loaded), so it is instant. The Type column shows the file extension
  taken from the name (the API's own `file_type` is near-constant), and
  Created/Updated show the date part of the ISO timestamp while sorting on the
  full timestamp keeps the order chronological.
- `scripts/tui_screen.py`: development aid that drives the TUI through a PTY and
  reconstructs the rendered screen (requires `pyte`).
- Project scaffolding: dual MIT / Apache-2.0 licensing, CI, contribution guide.
- `examples/smoke.rs`: read-only check that drives the PCLI2 library end to end
  (configuration, credentials, tenant, folder hierarchy, asset listing).