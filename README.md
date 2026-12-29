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

## Contents

- [What it is](#what-it-is)
- [Features](#features)
- [Getting started](#getting-started)
  - [Requirements](#requirements)
  - [Installation](#installation)
  - [First run](#first-run)
- [Keybindings](#keybindings)
- [Configuration](#configuration)
- [How it works](#how-it-works)
- [Development](#development)
- [Roadmap](#roadmap)
- [License](#license)

---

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
API client and no shell-outs. Authentication, environment/tenant selection, and
the folder cache are the same ones the `pcli2` command-line tool uses, so once
you are logged in with `pcli2`, the TUI just works — and the TUI can sign you in
when you are not.

```text
 PCLI2 TUI  · [shared] · tenant: demo-1   4 assets
/ › Assembly › parts
┌ Folders 5 / 211 ─────────────────────────────────────────────────────┐┌ Assets /Assembly/parts · 2 / 4 ──────────────────────────────────────────────────────────────────────────┐
│[-] /                                                                 ▲││Name ▲          Assembly   Type   Status      Created     Updated     UUID                                │
│├─ [-] Assembly                                                      █││part_one.step              step   finished    2026-05-10  2026-06-28  0f9e8d7c-6b5a-4321-9def-0123456789ab│
││  └─ [-] parts                                                      █││part_two.step   ⚙          step   finished    2026-05-10  2026-06-28  1a2b3c4d-5e6f-4789-abcd-ef0123456789│
││     └─ [+] Sub_A                                                   ║││bracket.stl                stl    finished    2026-05-11  2026-06-28  2b3c4d5e-6f7a-489a-bcde-f0123456789a│
│└─     alpha                                                         ▼││housing.step               step   processing  2026-05-12  2026-06-28  3c4d5e6f-7a8b-49ab-cdef-0123456789ab│
└──────────────────────────────────────────────────────────────────────┘└──────────────────────────────────────────────────────────────────────────────────────────────────────────┘
 j/k move · ←/→ scroll · s sort · S reverse · PgUp/PgDn page · Tab switch pane · r refresh · q quit
```

---

## Features

### Browsing

- **Folder tree** with expand/collapse and an active-folder selection, like a
  web-based file manager.
- A **breadcrumb line** that always shows where you are in the folder tree.
- **Pagination** (`PgUp`/`PgDn`, a position counter, and a scrollbar) for trees
  with hundreds of folders.
- A **sortable asset grid** for the selected folder: name, assembly, type,
  processing status, created, updated, and UUID. `s` cycles the sort column,
  `S` reverses the direction; the active column is marked in the header. When
  the columns do not fit the pane, the grid scrolls horizontally (`←`/`→`, with
  a scrollbar) and the Name column stays frozen at the left edge.
- **Colour-coded** processing status — finished green, in-flight yellow, error
  red — and assemblies carry a `⚙` icon.
- **Resizable panes**: `[`/`]` move the divider between the folder tree and the
  asset grid.

### Search & details

- **Tenant-wide text search**: `/` opens a floating input box, Enter searches
  the whole tenant, and the matches open in a floating results window — a grid
  that is a superset of the folder's asset list, with the folder path each match
  lives in (grown to display the full path).
- **Geometric part-to-part search**: `m` asks for a similarity threshold
  (pre-filled with 80), and the tenant's parts that match the selected asset at
  least that closely open in the results window with a Similarity column.
- **Sortable search results**: `s` cycles the column and `S` reverses in the
  results window, with the same `▲`/`▼` markers as the folder grid; the search
  grid's cycle adds Path and the geometric one adds Similarity.
- **Details popup**: `d` shows the asset under the cursor's every field — one
  per line, with the full path never truncated — and `y` copies the same text to
  the system clipboard. It floats over the open search results window (which
  stays on screen underneath) or the folder grid.

### Upload & download

- **Download**: `o` streams the selected asset — from the folder grid or the open
  search results window, the same asset context as `d`/`m` — to the download
  directory. PCLI2 writes it atomically (a `.part` file renamed into place only
  once it has arrived whole), so a large model is never held in memory and a
  failed transfer leaves no half-written file.
- **Unique names**: a download never overwrites a file already in the download
  directory — or one a transfer in flight is writing — so the name is numbered
  (`model (1).step`, `model (2).step`, …) instead.
- **Upload**: `u` opens a file picker that browses the local filesystem; Enter on
  a file uploads it into the folder whose assets are shown in the grid. The
  worker resolves the folder's path with PCLI2's own helper, so the asset lands
  exactly where the `pcli2` CLI would have put it. A folder must be open first —
  the tenant root is not a folder the picker can name.
- **Never replaces**: an upload whose name is already an asset in that folder is
  refused (the picker stays open so another file can be chosen); the TUI does not
  replace or delete existing assets. A successful upload refreshes the folder's
  listing so the new asset appears.
- **The download directory** is the TUI's own setting (`download_dir` in its
  config file), defaulting to the platform's download directory.

### Environment & tenants

- **Environment and tenant picker**: `E` opens a modal picker that walks the
  configured environments and then the tenants of the one you settle on, so you
  can view, switch, and remember a choice without leaving the TUI. The active
  environment and tenant are written back to PCLI2's config file, so the next
  `pcli2` run — and the next TUI launch — lands on the same place. When no
  tenant is configured, the picker opens by itself at startup.
- **Add and remove environments**: `a` in the picker opens a step-by-step wizard
  — the name, then the API, UI, and auth base URLs, pre-filled with PCLI2's own
  defaults — and `d` opens a delete confirmation for the environment under the
  cursor. Both write through PCLI2's own atomic save; removing the active
  environment clears the selection and reopens the picker.
- **Reuses the `pcli2` configuration and credential store** — no second login.

### Sign in

- **Sign in from the TUI**: when the credentials are missing or were refused — a
  fresh machine, an expired login, or a rotated client secret — the sign-in modal
  opens by itself and asks for the client ID and client secret. It performs the
  same steps as `pcli2 auth login` (the same token exchange, the same credential
  store) and reconnects once the auth server accepts, so a fresh setup never
  dead-ends at the command line. The client secret is masked as you type and is
  only stored once it has been accepted.
- **Sign in from the error overlay**: `l` on any failure opens the modal, for the
  mid-session case of a rotated secret the running connection cannot pick up on
  its own.

### Interaction

- An **activity spinner** that animates while an API request is in flight, from
  the moment it is sent until the response is on screen.
- A **modal error overlay** when an API call fails: it names the failure, shows
  the whole message (never truncated), and offers `esc` to dismiss and `r` to
  retry. Dismissing leaves a header chip (`e` reopens it), and a startup failure
  is retryable — a network blip recovers without restarting the TUI.
- A **help pane**: `?` lists every key in the app, grouped by where it works;
  `?` or Esc closes it.
- **Mouse support**: click to focus a pane and select a row, click a folder
  to show its assets, click its `[+]`/`[-]` marker to expand or collapse it, the
  wheel scrolls the pane under the pointer.
- **Vim-style keybindings** (with arrow-key aliases), designed not to collide
  with terminal multiplexers such as Zellij.

### Theming

- **Theme picker**: `t` opens a modal that lists the built-in colour themes —
  `default`, `nord`, `gruvbox`, and `tokyo-night`. The theme under the cursor is
  previewed live: the whole screen, the picker included, wears it as the cursor
  moves. Enter keeps the previewed theme and remembers it for the next run; Esc
  puts the theme back; `q` quits.
- **Colour is reserved for meaning**: a theme is a set of named *roles* — the
  focused pane, the folder you are in, an asset's processing status — so every
  theme keeps the same roles and only the hues change. A status can never wear
  the wrong colour, whatever palette is on.
- **The TUI's own setting**: the chosen theme is kept in a config file beside
  PCLI2's, under its own name, so the two never interfere. A missing or
  unrecognised theme falls back to the default, so the UI always has a palette.

---

## Getting started

### Requirements

- Rust **1.88** or newer (edition 2024).
- A configured [PCLI2](https://github.com/jchultarsky101/pcli2): an environment
  and credentials. The TUI signs you in when they are missing or refused —
  `pcli2 auth login` works too.

### Installation

Every release ships one-line installers (built with
[cargo-dist](https://github.com/axodotdev/cargo-dist)):

**macOS (Apple Silicon)** — shell installer:

```sh
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/jchultarsky101/pcli2-tui/releases/latest/download/pcli2-tui-installer.sh | sh
```

**Windows** — PowerShell installer (an MSI is on the release page too):

```powershell
irm https://github.com/jchultarsky101/pcli2-tui/releases/latest/download/pcli2-tui-installer.ps1 | iex
```

**Homebrew**:

```sh
brew install jchultarsky101/pcli2-tui/pcli2-tui
```

Homebrew will not install from a tap you have not trusted. If the command
above refuses with *Refusing to load formula … from untrusted tap*, run
`brew trust jchultarsky101/pcli2-tui` once and install again.

The installers place `pcli2-tui` — and an updater that keeps it current — in
Cargo's bin directory (`~/.cargo/bin` on macOS, `%USERPROFILE%\.cargo\bin` on
Windows), like PCLI2; make sure that directory is on your `PATH`.

To build from source instead, clone the repository and run
`cargo install --path .` (Rust **1.88** or newer; the `pcli2` library is fetched
from its GitHub tag automatically).

### First run

```sh
pcli2-tui
```

The TUI opens on the active tenant's folder tree. Select a folder to list its
assets. If the credentials are missing or were refused, the sign-in modal opens
by itself — enter the client ID and client secret and the TUI connects. If no
tenant is configured yet, the environment picker opens by itself — settle on an
environment, then a tenant, and the TUI starts browsing. Press `E` at any time to
view or switch the environment and tenant; the choice is saved to PCLI2's config
file, so it persists for `pcli2` and the next TUI run too.

---

## Keybindings

Keys are grouped by where they work, matching the in-app help pane (`?`).
Vim-style bindings have arrow-key aliases.

### Global

| Key | Action |
| --- | --- |
| `q` / `Ctrl-c` | Quit |
| `r` | Refresh the folder tree · retry the last failed request |
| `e` | Reopen the error overlay for the last failure |
| `E` | Open the environment picker |
| `t` | Open the theme picker |
| `/` | Open the search input box (search the whole tenant) |
| `d` | Open the details popup for the selected asset |
| `m` | Open the similarity threshold box (geometric search) |
| `o` | Download the selected asset to the download directory |
| `u` | Open the file picker to upload a file into the folder shown |
| `[` / `]` | Shrink / grow the folder tree (move the pane divider) |
| `?` | Open the help pane |

### Folder tree

| Key | Action |
| --- | --- |
| `j` / `↓` | Move down |
| `k` / `↑` | Move up |
| `l` / `Enter` / `→` | Expand folder / open |
| `h` / `←` | Collapse folder |
| `PgDn` / `PgUp` | Page down / up |
| `g` / `G` | Jump to top / bottom |
| `Tab` | Switch to the asset pane |

### Asset grid

| Key | Action |
| --- | --- |
| `j` / `↓` | Move down |
| `k` / `↑` | Move up |
| `←` / `→` | Scroll the columns horizontally |
| `s` | Cycle the sort column |
| `S` | Reverse the sort direction |
| `PgDn` / `PgUp` | Page down / up |
| `g` / `G` | Jump to top / bottom |
| `Tab` | Switch to the folder tree |

### Search results window

| Key | Action |
| --- | --- |
| `j` / `k` | Move down / up |
| `←` / `→` | Scroll the columns horizontally |
| `s` / `S` | Cycle / reverse the sort column |
| `PgDn` / `PgUp` | Page down / up |
| `g` / `G` | Jump to top / bottom |
| `r` | Run the search again |
| `d` | Open the details popup |
| `m` | Open the similarity threshold box |
| `o` | Download the match under the cursor |
| `Esc` | Close the window |

### Input boxes

The search box (`/`) and the threshold box (`m`) share these:

| Key | Action |
| --- | --- |
| any key | Type into the box |
| `Enter` | Search |
| `Esc` | Cancel |

### Environment picker

| Key | Action |
| --- | --- |
| `j` / `k` | Move down / up |
| `Enter` | Select the environment · switch to the tenant |
| `a` | Add a new environment (wizard) |
| `d` | Delete the environment under the cursor |
| `Esc` | Back a stage · close |
| `q` | Quit |

### Theme picker

| Key | Action |
| --- | --- |
| `j` / `k` | Move down / up (previews the theme live) |
| `Enter` | Keep the theme and remember it |
| `Esc` | Put the theme back |
| `q` | Quit |

### File picker

| Key | Action |
| --- | --- |
| `j` / `k` | Move down / up |
| `PgDn` / `PgUp` | Page down / up |
| `g` / `G` | Jump to top / bottom |
| `Enter` | Open folder · upload the file under the cursor |
| `h` | Up one level |
| `Esc` | Cancel |
| `q` | Quit |

### Add wizard / delete confirmation

The add wizard (`a`) and the delete confirmation (`d`) open from the picker's
environment list:

| Key | Action |
| --- | --- |
| any key | Type into the field (wizard) |
| `Enter` | Next field · add on the last (wizard) |
| `Esc` | Back a field · cancel (wizard), · cancel (confirmation) |
| `y` | Delete (confirmation) |

### Details popup

| Key | Action |
| --- | --- |
| `y` | Copy the popup's fields to the clipboard |
| `Esc` | Close |

### Error overlay

| Key | Action |
| --- | --- |
| `Esc` / `e` | Dismiss |
| `r` | Retry the failed request |
| `l` | Open the sign-in modal |

### Sign in

The sign-in modal opens by itself when the credentials are missing or were
refused, and from the error overlay (`l`). It is modal over everything:

| Key | Action |
| --- | --- |
| any key | Type into the field |
| `Enter` | Next field · sign in on the last |
| `Esc` | Back a field · cancel from the first |
| `Ctrl-c` | Quit |

### Mouse

| Action | Effect |
| --- | --- |
| Click | Focus the pane and select that row |
| Click a folder | Show its assets |
| Click a folder's `[+]` / `[-]` | Expand the folder and show its assets / collapse it |
| Wheel | Scroll the pane under the pointer |

---

## Configuration

`pcli2-tui` reuses the `pcli2` CLI's configuration for the environment and
tenant, and keeps its own settings — the chosen theme — in a separate file, so
the two never interfere.

- **PCLI2 config file:** `config.yml` in the PCLI2 configuration directory —
  `~/Library/Application Support/pcli2/` on macOS, `~/.config/pcli2/` on Linux,
  `%APPDATA%\pcli2\` on Windows. Set `PCLI2_CONFIG_DIR` to point somewhere else.
- **Credentials:** managed by PCLI2's keyring, alongside the config file.
- **What the picker writes:** choosing an environment and tenant with `E` (or at
  first run) sets the active environment and tenant in `config.yml` and saves it
  atomically. The next `pcli2` run — and the next TUI launch — lands on the same
  selection. The picker's `a` and `d` add and remove environments through the same
  atomic save; removing the active environment clears the selection.
- **The TUI's own config file:** `config.yml` in a `pcli2-tui` directory beside
  PCLI2's — `~/Library/Application Support/pcli2-tui/` on macOS,
  `~/.config/pcli2-tui/` on Linux, `%APPDATA%\pcli2-tui\` on Windows. Set
  `PCLI2_TUI_CONFIG_DIR` to point somewhere else. It holds the theme the `t`
  picker remembers and the `download_dir` the `o` key downloads to; a missing or
  unrecognised theme falls back to the default, and an unset `download_dir` falls
  back to the platform's download directory.

---

## How it works

`pcli2-tui` keeps the interface responsive by splitting work across two threads:

- **Main thread** runs a synchronous event loop: it reads keys and mouse events,
  updates the UI state, and draws a frame. It never blocks on I/O.
- **API worker** is a background task that owns the PCLI2 client. It runs the
  startup sequence (load configuration, resolve credentials and tenant, fetch the
  folder hierarchy) and then handles commands — listing assets, searching,
  downloading and uploading, switching environment or tenant.

The two communicate over unbounded channels, so a slow or failed request never
freezes the interface: the activity spinner shows a request in flight, and a
failure opens the retryable error overlay.

---

## Development

```sh
cargo build
cargo test
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo run --example smoke   # verify the PCLI2 connection end to end
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for the branch and release workflow.

---

## Roadmap

- [x] Folder tree + asset browser (in progress)
- [x] Sortable asset grid (sort on name / assembly / type / status / created /
      updated / UUID, with the Name column frozen while scrolling)
- [x] Mouse support (click to focus/select, wheel to scroll)
- [x] Environment / tenant picker (`E`: view, select and switch; the choice is
      saved to PCLI2's config file, and the picker opens by itself when no
      tenant is configured)
- [x] Tenant-wide text search
- [x] Geometric part-to-part search
- [x] Asset details popup with clipboard copy
- [x] Resizable pane divider (`[`/`]` between the folder tree and the asset grid)
- [x] Theming (colour palette configurable — `t` opens a theme picker with a
      live preview; the choice is saved to the TUI's own config file)
- [x] Managing environments from the TUI (`a` adds one through a step-by-step
      wizard, `d` removes one after a confirmation; both write PCLI2's config
      file. Tenants are fetched live from the API, so they cannot be created or
      removed locally.)
- [x] Upload / download from the TUI (`u` opens a file picker to upload a file
      into the folder shown in the grid; `o` downloads the selected asset to the
      download directory, never overwriting a file already there)
- [x] Sign in from the TUI (the modal opens by itself when the credentials are
      missing or were refused, and `l` on the error overlay opens it too; it
      performs the same steps as `pcli2 auth login`)
- [x] Installer and updater scripts — binaries installable from GitHub Releases
      (macOS Apple Silicon, Windows), like PCLI2

---

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.