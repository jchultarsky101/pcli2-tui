# pcli2-tui

A terminal user interface for browsing [Physna](https://physna.com) folders and
assets, built directly on the [PCLI2](https://github.com/jchultarsky101/pcli2)
library.

[![CI](https://img.shields.io/github/actions/workflow/status/jchultarsky101/pcli2-tui/rust.yml?label=CI)](https://github.com/jchultarsky101/pcli2-tui/actions/workflows/rust.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](#license)
[![Rust](https://img.shields.io/badge/rust-1.88%2B-orange)](#requirements)
[![Contributions welcome](https://img.shields.io/badge/contributions-welcome-brightgreen)](CONTRIBUTING.md)

> **Status:** early development. The folder/asset browser is in progress; the
> interface and feature set will evolve.

## What it is

`pcli2-tui` is a two-pane file-manager-style TUI for a Physna tenant:

- **Left pane** — a navigable folder tree. Expand and collapse folders and pick
  the active folder, like a web-based file manager.
- **Right pane** — the selected folder's assets as a sortable grid: name,
  assembly, type, processing status, created, updated, and UUID. The Name
  column stays frozen when the grid scrolls horizontally, so every row stays
  identifiable.

Every API call goes through the
[PCLI2](https://github.com/jchultarsky101/pcli2) library — there is no separate
API client and no shell-outs. Authentication, tenant selection, and the folder
cache are the same ones the `pcli2` command-line tool uses, so once you are
logged in with `pcli2`, the TUI just works.

```
 PCLI2 TUI  · [shared] · tenant: demo-1   4 assets
/ › Assembly › parts
┌ Folders 5 / 211 ─────────────────────────────────────────────────────┐┌ Assets /Assembly/parts · 2 / 4 ──────────────────────────────────────────────────────────────────────────┐
│▾ /                                                                   ▲││Name ▲          Assembly   Type   Status      Created     Updated     UUID                                │
│├─ ▾ Assembly                                                        █││part_one.step              step   finished    2026-05-10  2026-06-28  0f9e8d7c-6b5a-4321-9def-0123456789ab│
││  └─ ▾ parts                                                        █││part_two.step   ⚙          step   finished    2026-05-10  2026-06-28  1a2b3c4d-5e6f-4789-abcd-ef0123456789│
││     └─ ▸ Sub_A                                                     ║││bracket.stl                stl    finished    2026-05-11  2026-06-28  2b3c4d5e-6f7a-489a-bcde-f0123456789a│
│└─   alpha                                                           ▼││housing.step               step   processing  2026-05-12  2026-06-28  3c4d5e6f-7a8b-49ab-cdef-0123456789ab│
└──────────────────────────────────────────────────────────────────────┘└──────────────────────────────────────────────────────────────────────────────────────────────────────────┘
 j/k move · ←/→ scroll · s sort · S reverse · PgUp/PgDn page · Tab switch pane · r refresh · q quit
```

## Features

- Folder tree navigation with expand/collapse and an active-folder selection.
- A breadcrumb line that always shows where you are in the folder tree.
- Page/scrollbar navigation (`PgUp`/`PgDn`, a position counter, and a scrollbar)
  for trees with hundreds of folders.
- A sortable asset grid for the selected folder: name, assembly, type,
  processing status, created, updated, and UUID. `s` cycles the sort column,
  `S` reverses the direction; the active column is marked in the header. When
  the columns do not fit the pane, the grid scrolls horizontally (`←`/`→`, with
  a scrollbar) and the Name column stays frozen at the left edge.
- An activity spinner that animates while an API request is in flight, from the
  moment it is sent until the response is on screen.
- A modal error overlay when an API call fails: it names the failure, shows the
  whole message (never truncated), and offers `esc` to dismiss and `r` to
  retry. Dismissing leaves a header chip (`e` reopens it), and a startup
  failure is retryable — a network blip recovers without restarting the TUI.
- Tenant-wide text search: `/` opens a floating input box, Enter searches the
  whole tenant, and the matches open in a floating results window — a grid that
  is a superset of the folder's asset list, with the folder path each match
  lives in (grown to display the full path). `r` runs the query again, `esc`
  closes the window.
- Details popup: `d` shows the asset under the cursor's every field — one per
  line, with the full path never truncated — and `y` copies the same text to the
  system clipboard. It floats over the open search results window (which stays
  on screen underneath) or the folder grid, so `d`/`y` always read the row in
  the view that is actually open.
- Geometric part-to-part search: `m` asks for a similarity threshold (pre-filled
  with 80), and the tenant's parts that match the selected asset at least that
  closely open in the results window with a Similarity column.
- Sortable search results: `s` cycles the column and `S` reverses in the
  results window, with the same `▲`/`▼` markers as the folder grid; the search
  grid's cycle adds Path and the geometric one adds Similarity. Each run
  starts in the API's own order (relevance / similarity).
- Environment and tenant picker: `E` opens a modal picker that walks the
  configured environments and then the tenants of the one you settle on, so you
  can view, switch, and remember a choice without leaving the TUI. The active
  environment and tenant are written back to PCLI2's config file, so the next
  `pcli2` run — and the next TUI launch — lands on the same place. When no
  tenant is configured, the picker opens by itself at startup.
- Help pane: `?` lists every key in the app, grouped by where it works; `?` or
  Esc closes it.
- Resizable panes: `[`/`]` move the divider between the folder tree and the
  asset grid.
- Processing status is colour-coded by meaning — finished green, in-flight
  yellow, error red — and assemblies carry a `⚙` icon.
- Mouse support: click to focus a pane and select a row, the wheel scrolls the
  pane under the pointer.
- Vim-style keybindings (with arrow-key aliases), designed not to collide with
  terminal multiplexers such as Zellij.
- Reuses the `pcli2` configuration and credential store — no second login.

## Requirements

- Rust **1.88** or newer (edition 2024).
- A configured [PCLI2](https://github.com/jchultarsky101/pcli2): an environment
  and credentials. Set these up with the `pcli2` CLI first (`pcli2 auth login`).
  The TUI opens on the active tenant; if none is configured, its built-in
  picker lets you choose one, and `E` opens the picker at any time to view or
  switch environment and tenant.

## Installation

`pcli2-tui` is not yet published. Build it from source alongside a `pcli2`
checkout:

```sh
git clone https://github.com/jchultarsky101/pcli2-tui
cd pcli2-tui
# The crate depends on a sibling pcli2 checkout (see Cargo.toml).
cargo install --path .
```

## Usage

```sh
pcli2-tui
```

The TUI opens on the active tenant's folder tree. Select a folder to list its
assets. If no tenant is configured yet, the environment picker opens by itself —
settle on an environment, then a tenant, and the TUI starts browsing. Press `E`
at any time to view or switch the environment and tenant; the choice is saved
to PCLI2's config file, so it persists for `pcli2` and the next TUI run too.

### Keybindings

| Key            | Action                                  |
| -------------- | --------------------------------------- |
| `j` / `↓`      | Move down                               |
| `k` / `↑`      | Move up                                 |
| `l` / `Enter`  | Expand folder / open (folder pane)      |
| `h`            | Collapse folder (folder pane)            |
| `→` / `←`      | Expand / collapse folder (folder pane) · scroll the asset grid (asset pane) |
| `PgDn` / `PgUp` | Page down / up through the list         |
| `g` / `G`      | Jump to top / bottom of the list        |
| `s`            | Cycle the sort column (asset pane · search results window) |
| `S`            | Reverse the sort direction (asset pane · search results window) |
| `Tab` / `Shift+Tab` | Switch between the folder and asset panes |
| `/`            | Open the search input box (search the whole tenant) |
| `d`            | Open the details popup for the selected asset |
| `y`            | Copy the details popup's fields to the clipboard (while it is open) |
| `m`            | Open the similarity threshold box (geometric search) |
| `[` / `]`      | Shrink / grow the folder tree (move the pane divider) |
| `E`            | Open the environment picker (view / select / switch environment and tenant) |
| `r`            | Refresh the folder tree · retry the last failed request |
| `e`            | Reopen the error overlay for the last failure |
| `?`            | Open the help pane (every key, grouped by where it works) |
| `q` / `Ctrl-c` | Quit                                    |

The mouse works too: a click focuses the pane it lands in and selects that row,
and the wheel scrolls the pane under the pointer.

## Development

```sh
cargo build
cargo test
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo run --example smoke   # verify the PCLI2 connection end to end
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for the branch and release workflow.

## Roadmap

- [x] Folder tree + asset browser (in progress)
- [x] Sortable asset grid (sort on name / assembly / type / status / created /
      updated / UUID, with the Name column frozen while scrolling)
- [x] Mouse support (click to focus/select, wheel to scroll)
- [ ] Theming (colour palette configurable)
- [x] Environment / tenant picker (`E`: view, select and switch; the choice is
      saved to PCLI2's config file, and the picker opens by itself when no
      tenant is configured)
- [ ] Managing environments and tenants from the TUI (add / remove — deferred
      to a later iteration)
- [x] Tenant-wide text search
- [x] Geometric part-to-part search
- [x] Asset details popup with clipboard copy
- [x] Resizable pane divider (`[`/`]` between the folder tree and the asset grid)
- [ ] Upload / download from the TUI

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.