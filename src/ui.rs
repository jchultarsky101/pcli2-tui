//! Rendering: a header, a breadcrumb line, a folder-tree pane on the left, an
//! asset pane on the right, a keybinding footer, and the modal overlays — the
//! error panel, the search input box, and the search results window.
//!
//! The visual language is deliberately calm (the way `mirador` is): one accent
//! for the focused pane and the folder you are in, muted for chrome that is not
//! the point (guide lines, separators, the unfocused pane), and colour reserved
//! for meaning — asset processing status. Whatever modal is open is the only
//! bright thing on screen; everything behind it fades back. The hues come from
//! the [`crate::theme::Theme`] the app is wearing, so a different palette keeps
//! every one of these roles and only changes the colours.

use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{
        Block, Borders, Cell, Clear, List, ListItem, ListState, Padding, Paragraph, Row, Scrollbar,
        ScrollbarOrientation, ScrollbarState, StatefulWidget, Table, TableState, Wrap,
    },
};

use crate::api::ErrorOperation;
use crate::app::{
    AddStep, AddWizard, App, Focus, PickerDialog, PickerStage, SignInStep, SortColumn, TreeRow,
};
use crate::theme::{THEMES, Theme};

/// Widths of the asset grid's fixed columns, and the narrowest the Name column
/// gets. When the pane is too narrow for every column at its full width, the
/// grid scrolls horizontally instead of squeezing the columns (see
/// [`render_assets`]). The Name column is the one that stays frozen while the
/// rest scroll.
const MIN_NAME_WIDTH: u16 = 10;
/// Fits the "Assembly" header plus its `▲`/`▼` sort marker.
const ASSEMBLY_WIDTH: u16 = 10;
const TYPE_WIDTH: u16 = 6;
const STATUS_WIDTH: u16 = 11;
const DATE_WIDTH: u16 = 11;
/// The full hyphenated UUID (8-4-4-4-12).
const UUID_WIDTH: u16 = 36;
/// The geometric grid's Similarity column: the "Similarity" header plus its
/// `▲`/`▼` sort marker when the column is the active sort — the widest the
/// header ever gets. Only geometric matches grow the column; a text match
/// carries no similarity.
const SIMILARITY_WIDTH: u16 = 12;
/// The search grid's Path column grows to the longest match's path, so full
/// paths display, capped at this width so one pathological path cannot blow the
/// layout up; longer paths are truncated with an ellipsis. Search is
/// tenant-wide, so the folder a match lives in is context the folder grid never
/// needed. The grid still scrolls horizontally when the window is too narrow
/// (the Name column stays frozen, as in the folder grid).
const MAX_PATH_WIDTH: u16 = 80;
/// The help pane's section column: the longest section name ("Search results")
/// plus the space that separates it from the keys.
const HELP_SECTION_WIDTH: usize = 14;

/// The activity spinner: ten braille-dot frames, cycled while an API request is
/// in flight. The event loop advances [`crate::app::App::spinner_frame`] on
/// every tick, so the dots keep moving until the response is rendered.
const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// How many tree rows fit on screen for a terminal `height` rows tall: the
/// header, breadcrumb and footer plus the pane's top and bottom borders. The
/// event loop uses this to size the PageUp/PageDown jump.
pub fn page_size(terminal_height: u16) -> usize {
    terminal_height.saturating_sub(5) as usize
}

/// The scroll/selection state of the list-like widgets, kept across frames so
/// a mouse click can be mapped back to the row it landed on. Each widget
/// auto-scrolls to its selection and records where it scrolled to in `offset`;
/// without that offset a click on a scrolled list resolves to the wrong row.
#[derive(Debug, Default)]
pub struct UiState {
    /// The folder tree's list state (its `offset` is the first visible row).
    pub tree_list: ListState,
    /// The asset grid's table state (its `offset` is the first visible row).
    pub asset_table: TableState,
    /// The search results grid's table state, for the same reason.
    pub search_table: TableState,
}

pub fn render(frame: &mut Frame, app: &App, state: &mut UiState) {
    let areas = Layout::vertical([
        Constraint::Length(1), // header
        Constraint::Length(1), // breadcrumb
        Constraint::Min(3),    // main panes
        Constraint::Length(1), // footer
    ])
    .split(frame.area());

    render_header(frame, app, areas[0]);
    render_breadcrumb(frame, app, areas[1]);

    let (tree_area, assets_area) = pane_areas(frame.area(), app.tree_percent());
    render_tree(frame, app, tree_area, state);
    render_assets(frame, app, assets_area, state);
    render_footer(frame, app, areas[3]);

    // The search surfaces are views, not popups: the results window (or the
    // input box, while one is open) stays on screen while a popup floats over
    // it, so `d` in the window opens the popup on top of the results instead
    // of dismissing them. The two search surfaces are exclusive with each
    // other — only one is open at a time.
    if app.search_results_open() {
        render_search_results(frame, app, frame.area(), state);
    } else if app.search_input_open() {
        render_search_input(frame, app, frame.area());
    }

    // The popups are drawn last, on top of everything: they are modal, and
    // only one is open at a time (handle_key's priority decides which). The
    // sign-in modal wins over the rest — it is the remedy for a connection
    // that cannot authenticate, and it can open over any of them; the error
    // overlay next (a failed search opens it on top of the results window);
    // the file picker floats over the folder view that opened it; the
    // environment picker and the theme picker float over whatever asked for
    // them; the help pane floats over whatever asked for it; the details popup
    // and the threshold box float over the view that opened them — the folder
    // grid or the search window.
    if app.sign_in_open() {
        render_sign_in(frame, app, frame.area());
    } else if app.error_overlay_open() {
        render_error_overlay(frame, app, frame.area());
    } else if app.file_picker_open() {
        render_file_picker(frame, app, frame.area());
    } else if app.picker_open() {
        render_picker(frame, app, frame.area());
    } else if app.theme_picker_open() {
        render_theme_picker(frame, app, frame.area());
    } else if app.help_open() {
        render_help(frame, app, frame.area());
    } else if app.detail_open() {
        render_detail_popup(frame, app, frame.area());
    } else if app.geo_input_open() {
        render_geo_input(frame, app, frame.area());
    }
}

/// The two pane rectangles for a terminal area, with the folder tree taking
/// `tree_percent` of the row's width. Shared by the renderer and the mouse
/// hit-testing in [`crate::app`], so a click lands where the panes are
/// actually drawn.
pub fn pane_areas(area: Rect, tree_percent: u16) -> (Rect, Rect) {
    let rows = Layout::vertical([
        Constraint::Length(1), // header
        Constraint::Length(1), // breadcrumb
        Constraint::Min(3),    // main panes
        Constraint::Length(1), // footer
    ])
    .split(area);
    let panes = Layout::horizontal([Constraint::Percentage(tree_percent), Constraint::Min(0)])
        .split(rows[2]);
    (panes[0], panes[1])
}

/// The folder-tree row a click at `row` selects, or `None` when the row is a
/// border rather than list body. `offset` is the tree list's first visible row
/// (see [`UiState::tree_list`]), so a click on a scrolled list resolves to the
/// row actually under the pointer. The caller clamps the index to the rows.
pub fn tree_row_at(pane: Rect, row: u16, offset: usize) -> Option<usize> {
    // The top border is row `pane.y` and the bottom border is
    // `pane.y + pane.height - 1`; anything between is a list row.
    let in_view = row.checked_sub(pane.y + 1)? as usize;
    (row < pane.y + pane.height.saturating_sub(1)).then_some(in_view + offset)
}

/// Columns each tree level takes: a guide (`│  `) or a connector (`├─ `).
const TREE_LEVEL_WIDTH: usize = 3;
/// Columns the expand/collapse marker takes, with the space after it (`[+] `).
/// ASCII on purpose: it reads larger than a `▸`, and no terminal draws it as a
/// double-width emoji the way some do `▶`.
const TREE_MARKER_WIDTH: usize = 4;

/// Whether a click at `column` lands on `row`'s expand/collapse marker, given
/// the tree pane's rectangle. The space after it counts too, so a near
/// miss still toggles. A folder without subfolders draws no
/// marker, so nothing hits it. The layout mirrors `render_tree`.
pub fn on_tree_marker(pane: Rect, column: u16, row: &TreeRow) -> bool {
    let start = usize::from(pane.x) + 1 + row.depth * TREE_LEVEL_WIDTH;
    row.has_children && (start..start + TREE_MARKER_WIDTH).contains(&usize::from(column))
}

/// The asset-grid row a click at `row` selects, or `None` when the row is a
/// border, the pane title, or the table's header row rather than an asset.
/// `offset` is the asset table's first visible row (see [`UiState::asset_table`]).
/// The caller clamps the index to the assets.
pub fn asset_row_at(pane: Rect, row: u16, offset: usize) -> Option<usize> {
    // The top border is row `pane.y`, the table header is `pane.y + 1`, and
    // the bottom border is `pane.y + pane.height - 1`; anything between is an
    // asset row.
    let in_view = row.checked_sub(pane.y + 2)? as usize;
    (row < pane.y + pane.height.saturating_sub(1)).then_some(in_view + offset)
}

fn render_header(frame: &mut Frame, app: &App, area: Rect) {
    let theme = app.theme();
    let mut spans = vec![Span::styled(
        " PCLI2 TUI ",
        Style::default().add_modifier(Modifier::BOLD),
    )];

    if let Some(env) = app.env() {
        spans.push(Span::styled(" · ", Style::default().fg(theme.muted)));
        spans.push(Span::styled(
            format!("[{env}]"),
            Style::default().fg(theme.accent),
        ));
    }
    if let Some(tenant) = app.tenant_name() {
        spans.push(Span::styled(" · ", Style::default().fg(theme.muted)));
        spans.push(Span::raw(format!("tenant: {tenant}")));
    }

    // The right-hand slot carries one thing at a time: a persistent error, the
    // in-flight spinner, or the quiet status.
    if let Some(error) = app.error() {
        // The chip names the failure and points at `e`; the full message lives
        // in the overlay, never truncated into this one line.
        spans.push(Span::styled(
            format!("   ✗ {} failed · e to view", error.operation.label()),
            Style::default().fg(theme.danger),
        ));
    } else if app.request_in_flight() {
        spans.push(Span::styled(
            format!("   {} {}…", spinner_glyph(app), app.request_label()),
            Style::default().fg(theme.accent),
        ));
    } else {
        spans.push(Span::styled(
            format!("   {}", app.status()),
            Style::default().fg(theme.muted),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The spinner glyph for the current animation frame.
fn spinner_glyph(app: &App) -> &'static str {
    SPINNER_FRAMES[app.spinner_frame() % SPINNER_FRAMES.len()]
}

/// The error overlay: a centred, red-bordered panel that names the failure,
/// shows the whole message (word-wrapped, never truncated), the folder it
/// happened in (for a listing), and the keys that dismiss or retry it. It is
/// modal — while it is open the app ignores every other key and the mouse, and
/// both panes fade back so the overlay is the only bright thing on screen.
fn render_error_overlay(frame: &mut Frame, app: &App, area: Rect) {
    let Some(error) = app.error() else {
        return;
    };
    let theme = app.theme();

    // The box: a fixed width, as tall as the wrapped message needs. One column
    // of padding on each side keeps the text off the border.
    let width = 62.min(area.width.saturating_sub(2));
    let message_lines = wrapped_line_count(&error.message, width.saturating_sub(4) as usize);
    let has_folder = error.operation == ErrorOperation::ListingAssets;
    // Two borders, plus a blank line, the message, a blank line, the folder
    // line (only for a listing), a blank line and the key hints.
    let height = (message_lines + 6 + usize::from(has_folder))
        .min(area.height.saturating_sub(2) as usize) as u16;
    // Centre the box in the terminal.
    let overlay = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };

    let block = Block::default()
        .title(Line::from(vec![
            Span::styled(" ⚠ ", Style::default().fg(theme.danger)),
            Span::styled(
                format!("{} failed ", error.operation.label()),
                Style::default().add_modifier(Modifier::BOLD),
            ),
        ]))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.danger))
        .padding(Padding::horizontal(1));

    let mut lines = vec![
        Line::from(""),
        Line::from(error.message.clone()),
        Line::from(""),
    ];
    if has_folder {
        lines.push(Line::from(vec![
            Span::styled("Folder:", Style::default().fg(theme.muted)),
            Span::raw(format!("  {}", app.active_folder_path())),
        ]));
        lines.push(Line::from(""));
    }
    lines.push(Line::from(vec![
        Span::styled("esc", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" dismiss · "),
        Span::styled("r", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" retry · "),
        Span::styled("l", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" sign in · "),
        Span::styled("q", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" quit"),
    ]));

    // Clear the box's area first so the panes behind it do not show through the
    // blank lines — the overlay is an opaque popup, not a transparent overlay.
    frame.render_widget(Clear, overlay);
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(block)
            .wrap(Wrap { trim: false }),
        overlay,
    );
}

/// How many lines `message` takes when word-wrapped at `width` columns — the
/// overlay sizes itself to the message so nothing is ever truncated. Words
/// longer than the width are split (as [`Wrap`] does), and hard newlines start
/// a new line.
fn wrapped_line_count(message: &str, width: usize) -> usize {
    if width == 0 {
        return message.split('\n').count().max(1);
    }
    message
        .split('\n')
        .map(|segment| {
            let mut lines = 1;
            let mut current = 0;
            for word in segment.split_whitespace() {
                let len = word.chars().count();
                if len > width {
                    // The word cannot finish the current line, and the split
                    // consumes as many lines as it needs; whatever follows
                    // starts fresh.
                    if current > 0 {
                        lines += 1;
                    }
                    lines += len.div_ceil(width) - 1;
                    current = 0;
                } else if current == 0 {
                    current = len;
                } else if current + 1 + len <= width {
                    current += 1 + len;
                } else {
                    lines += 1;
                    current = len;
                }
            }
            lines
        })
        .sum()
}

/// The details popup: the selected asset's every field, one per line, in a
/// centred panel — the TUI's answer to a hover card, and the one place a full
/// path is guaranteed to be readable. It floats over whatever opened it (the
/// folder grid or the search results window) and is modal: `y` copies the
/// fields to the clipboard, Esc closes, q quits.
fn render_detail_popup(frame: &mut Frame, app: &App, area: Rect) {
    let Some(detail) = app.detail() else {
        return;
    };
    let theme = app.theme();

    // The panel sizes itself to the content so nothing is ever truncated: the
    // longest `Label: value` line sets the width (one column of padding on
    // each side, as in the error overlay). A value that still outgrows the
    // terminal wraps, like the overlay's message.
    let fields = detail.lines();
    let content_width = fields
        .iter()
        .map(|(label, value)| label.len() + 2 + value.chars().count())
        .max()
        .unwrap_or(0);
    let width = (content_width + 4).min(area.width.saturating_sub(2) as usize) as u16;
    let inner_width = width.saturating_sub(4) as usize;
    // The fields, a blank line, the key hints, and two borders.
    let height = (fields
        .iter()
        .map(|(label, value)| wrapped_line_count(&format!("{label}: {value}"), inner_width))
        .sum::<usize>()
        + 4)
    .min(area.height.saturating_sub(2) as usize) as u16;

    let popup = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };

    let block = Block::default()
        .title(" Asset details ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .title_style(Style::default().add_modifier(Modifier::BOLD))
        .padding(Padding::horizontal(1));

    // Clear the panel's area first: the panes behind it must not show
    // through, in any state.
    frame.render_widget(Clear, popup);

    let mut lines: Vec<Line> = fields
        .iter()
        .map(|(label, value)| {
            Line::from(vec![
                Span::styled(
                    format!("{label}:"),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!(" {value}")),
            ])
        })
        .collect();
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled("y", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" copy · "),
        Span::styled("Esc", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" close · "),
        Span::styled("q", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" quit"),
    ]));

    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}

/// The search input box: a small centred panel that opens on `/`. Every key
/// types into the query; Enter runs the search, Esc cancels. While it is open
/// the panes behind it fade back — it is the only bright thing on screen.
fn render_search_input(frame: &mut Frame, app: &App, area: Rect) {
    let theme = app.theme();
    let width = 56.min(area.width.saturating_sub(2));
    // Two borders, the prompt line, a blank line, and the key hints.
    let height = 5;
    let input = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };

    let block = Block::default()
        .title(" Search ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .padding(Padding::horizontal(1));

    // The text budget: borders, padding, and the cursor block. A query longer
    // than that shows its tail, so the cursor never leaves the box.
    let budget = (width as usize).saturating_sub(4).saturating_sub(1);
    let shown: String = app
        .search_text()
        .chars()
        .rev()
        .take(budget)
        .collect::<String>()
        .chars()
        .rev()
        .collect();

    let lines = vec![
        Line::from(vec![
            Span::styled("> ", Style::default().fg(theme.muted)),
            Span::raw(shown),
            Span::styled("▌", Style::default().fg(theme.accent)),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::styled("enter", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(" search · "),
            Span::styled("esc", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(" cancel"),
        ]),
    ];

    // Clear the box's area first so the panes behind it do not show through —
    // the box is an opaque popup, like the error overlay.
    frame.render_widget(Clear, input);
    frame.render_widget(Paragraph::new(Text::from(lines)).block(block), input);
}

/// The geometric threshold box: a small centred panel that opens on `m`, in
/// the shape of the search input box. Every key types into the threshold;
/// Enter runs the geometric search, Esc cancels. While it is open the panes
/// behind it fade back — it is the only bright thing on screen.
fn render_geo_input(frame: &mut Frame, app: &App, area: Rect) {
    let theme = app.theme();
    let width = 56.min(area.width.saturating_sub(2));
    // Two borders, the prompt line, a blank line, and the key hints.
    let height = 5;
    let input = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };

    let block = Block::default()
        .title(" Similarity threshold ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .padding(Padding::horizontal(1));

    // The text budget: borders, padding, and the cursor block. A threshold
    // longer than that shows its tail, so the cursor never leaves the box.
    let budget = (width as usize).saturating_sub(4).saturating_sub(1);
    let shown: String = app
        .threshold_text()
        .chars()
        .rev()
        .take(budget)
        .collect::<String>()
        .chars()
        .rev()
        .collect();

    let lines = vec![
        Line::from(vec![
            Span::styled("> ", Style::default().fg(theme.muted)),
            Span::raw(shown),
            Span::styled("▌", Style::default().fg(theme.accent)),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::styled("enter", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(" search · "),
            Span::styled("esc", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(" cancel"),
        ]),
    ];

    // Clear the box's area first so the panes behind it do not show through —
    // the box is an opaque popup, like the error overlay.
    frame.render_widget(Clear, input);
    frame.render_widget(Paragraph::new(Text::from(lines)).block(block), input);
}

/// The help pane: every key in the app, grouped by where it works, in a
/// centred panel. It opens on `?` and floats over whatever asked for it; it
/// is modal — `?` or Esc closes it, q quits. Each section is one line, so the
/// whole reference is on screen at once (it never scrolls).
fn render_help(frame: &mut Frame, app: &App, area: Rect) {
    let theme = app.theme();
    // (section, keys) pairs: the section wears the accent, the keys follow in
    // the footer's language.
    let sections: &[(&str, &str)] = &[
        (
            "Global",
            "q quit · r refresh / retry · e error overlay · E environment picker · t theme · / search · d details · m similar · o download · u upload · [ ] resize · ? help",
        ),
        (
            "Folder tree",
            "j/k move · PgUp/PgDn page · l/Enter open · h collapse · g/G top/bottom · Tab switch pane",
        ),
        (
            "Asset grid",
            "j/k move · ←/→ scroll · s/S sort · PgUp/PgDn page · g/G top/bottom · Tab switch pane",
        ),
        (
            "Search results",
            "j/k move · ←/→ scroll · s/S sort · PgUp/PgDn page · r again · d details · m similar · o download · Esc close",
        ),
        ("Search box", "type · Enter search · Esc cancel"),
        ("Threshold box", "type · Enter search · Esc cancel"),
        (
            "Environment picker",
            "E open · j/k move · Enter select · a add · d delete · Esc back/close · q quit",
        ),
        (
            "Theme picker",
            "t open · j/k move · Enter select · Esc back · q quit",
        ),
        (
            "File picker",
            "u open · j/k move · PgUp/PgDn page · g/G top/bottom · Enter open/upload · h up · Esc cancel · q quit",
        ),
        ("Add wizard", "type · Enter next/add · Esc back"),
        ("Delete confirm", "y delete · Esc cancel"),
        ("Sign in", "type · Enter next/sign in · Esc back/cancel"),
        ("Details popup", "y copy · Esc close"),
        ("Error overlay", "Esc/e dismiss · r retry · l sign in"),
        (
            "Mouse",
            "click focus + select · click folder show assets · click [+]/[-] expand/collapse · wheel scroll",
        ),
    ];

    // The panel sizes itself to the content: the longest section line sets the
    // width (one column of padding on each side, as in the other popups),
    // capped at the terminal. A line that still outgrows the terminal wraps,
    // like the details popup's. The section column is [`HELP_SECTION_WIDTH`]
    // wide plus one space, exactly as the renderer pads it.
    let content_width = sections
        .iter()
        .map(|(name, keys)| name.chars().count().max(HELP_SECTION_WIDTH) + 1 + keys.chars().count())
        .max()
        .unwrap_or(0);
    let width = (content_width + 4).min(area.width.saturating_sub(2) as usize) as u16;
    // The sections, a blank line, the closing hint, and two borders.
    let height = (sections.len() + 4).min(area.height.saturating_sub(2) as usize) as u16;

    let popup = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };

    let block = Block::default()
        .title(" Keybindings ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .title_style(Style::default().add_modifier(Modifier::BOLD))
        .padding(Padding::horizontal(1));

    // Clear the panel's area first: the panes behind it must not show
    // through, in any state.
    frame.render_widget(Clear, popup);

    let mut lines: Vec<Line> = sections
        .iter()
        .map(|(name, keys)| {
            Line::from(vec![
                Span::styled(
                    format!("{name:<HELP_SECTION_WIDTH$} "),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(*keys),
            ])
        })
        .collect();
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled("?", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" / "),
        Span::styled("Esc", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" close · "),
        Span::styled("q", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" quit"),
    ]));

    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}

/// The environment picker (`E`): a centred panel that walks environment →
/// tenant. Stage one lists the configured environments; stage two the tenants
/// of the one the cursor settled on. Enter selects, Esc goes back a stage
/// (closing the picker from stage one). It is modal over everything but the
/// error overlay, so it clears the panes behind it like the other popups.
fn render_picker(frame: &mut Frame, app: &App, area: Rect) {
    let theme = app.theme();
    // A dialog opened from the environment stage — the add wizard (`a`) or the
    // delete confirmation (`d`) — is the only bright thing on screen: it
    // replaces the picker's list until it is answered.
    if let Some(dialog) = app.picker_dialog() {
        match dialog {
            PickerDialog::Add(wizard) => render_add_wizard(frame, wizard, area, theme),
            PickerDialog::Delete(name) => render_delete_confirm(frame, app, name, area),
        }
        return;
    }

    let stage_tenants = app.picker_stage() == PickerStage::Tenants;
    let title = if stage_tenants {
        format!(" Select tenant — {} ", app.picker_env().unwrap_or(""))
    } else {
        " Select environment ".to_string()
    };

    // The body: the list, or a loading / failure note. The panel sizes itself
    // to the content so nothing is truncated — the longest line sets the width
    // (one column of padding on each side, as in the other popups), and the
    // title is never narrower than the border it sits in.
    let body = if stage_tenants {
        tenant_lines(app)
    } else {
        env_lines(app)
    };
    let content_width = body
        .iter()
        .map(|line| {
            line.iter()
                .map(|span| span.content.chars().count())
                .sum::<usize>()
        })
        .max()
        .unwrap_or(0);
    let width = (content_width + 4)
        .max(title.chars().count() + 2)
        .min(area.width.saturating_sub(2) as usize) as u16;
    // The body lines, a blank line, the key hints, and two borders.
    let height = (body.len() + 3).min(area.height.saturating_sub(2) as usize) as u16;

    let popup = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .title_style(Style::default().add_modifier(Modifier::BOLD))
        .padding(Padding::horizontal(1));

    // Clear the panel's area first: the panes behind it must not show
    // through, in any state.
    frame.render_widget(Clear, popup);

    let mut lines = body;
    lines.push(Line::from(""));
    lines.push(picker_hints(stage_tenants));

    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}

/// The environment stage's list: one line per configured environment, the
/// cursor marked with `>` and the active one noted.
fn env_lines(app: &App) -> Vec<Line<'_>> {
    let theme = app.theme();
    let envs = app.picker_envs();
    if envs.is_empty() {
        return vec![Line::from(Span::styled(
            "No environments are configured.",
            Style::default().fg(theme.muted),
        ))];
    }
    envs.iter()
        .enumerate()
        .map(|(index, row)| {
            let cursor = index == app.picker_env_cursor();
            let mut name_style = Style::default();
            if cursor {
                name_style = name_style.fg(theme.accent).add_modifier(Modifier::BOLD);
            }
            let mut spans = vec![
                Span::styled(
                    if cursor { "> " } else { "  " },
                    Style::default().fg(theme.accent),
                ),
                Span::styled(row.name.clone(), name_style),
            ];
            if row.is_active {
                spans.push(Span::styled(" · active", Style::default().fg(theme.muted)));
            }
            Line::from(spans)
        })
        .collect()
}

/// The tenant stage's list: a loading note, a failure note, or one line per
/// tenant, the cursor marked with `>` and the remembered one noted.
fn tenant_lines(app: &App) -> Vec<Line<'_>> {
    let theme = app.theme();
    if app.picker_tenants_loading() {
        return vec![Line::from(Span::styled(
            "Loading tenants…",
            Style::default().fg(theme.accent),
        ))];
    }
    if let Some(error) = app.picker_error() {
        return vec![Line::from(Span::styled(
            error.to_string(),
            Style::default().fg(theme.danger),
        ))];
    }
    let tenants = app.picker_tenants();
    if tenants.is_empty() {
        return vec![Line::from(Span::styled(
            "No tenants are available.",
            Style::default().fg(theme.muted),
        ))];
    }
    tenants
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let cursor = index == app.picker_tenant_cursor();
            let mut name_style = Style::default();
            if cursor {
                name_style = name_style.fg(theme.accent).add_modifier(Modifier::BOLD);
            }
            let mut spans = vec![
                Span::styled(
                    if cursor { "> " } else { "  " },
                    Style::default().fg(theme.accent),
                ),
                Span::styled(row.name.clone(), name_style),
            ];
            // The display name, when it says something the short name does not.
            if !row.display.is_empty() && row.display != row.name {
                spans.push(Span::styled(
                    format!(" ({})", row.display),
                    Style::default().fg(theme.muted),
                ));
            }
            if Some(row.uuid) == app.picker_remembered_tenant() {
                spans.push(Span::styled(" · current", Style::default().fg(theme.muted)));
            }
            Line::from(spans)
        })
        .collect()
}

/// The picker's key hints, per stage — the footer's language, inside the panel.
fn picker_hints(stage_tenants: bool) -> Line<'static> {
    let (select, back) = if stage_tenants {
        ("switch", "back")
    } else {
        ("select", "close")
    };
    Line::from(vec![
        Span::styled("j/k", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" move · "),
        Span::styled("Enter", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(format!(" {select} · ")),
        Span::styled("Esc", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(format!(" {back} · ")),
        Span::styled("q", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" quit"),
    ])
}

/// The theme picker (`t`): a centred panel that lists the built-in themes. The
/// cursor marks the theme under selection, which the UI previews live — the
/// whole screen, the picker included, wears the theme as the cursor moves.
/// Enter keeps the previewed theme and remembers it; Esc puts the theme back.
/// It is modal over everything but the error overlay, so it clears the panes
/// behind it like the other popups.
fn render_theme_picker(frame: &mut Frame, app: &App, area: Rect) {
    let theme = app.theme();
    let title = " Select theme ";

    // The body: one line per theme, the cursor marked with `>`. The theme under
    // the cursor is the one the UI is wearing (the live preview), so the cursor
    // is the only marker the list needs. A blank line and the key hints follow,
    // as in the other popups — and they set the width too, so a hint never
    // wraps inside the panel.
    let mut body: Vec<Line> = THEMES
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            let cursor = index == app.theme_picker_cursor();
            let mut name_style = Style::default();
            if cursor {
                name_style = name_style.fg(theme.accent).add_modifier(Modifier::BOLD);
            }
            Line::from(vec![
                Span::styled(
                    if cursor { "> " } else { "  " },
                    Style::default().fg(theme.accent),
                ),
                Span::styled(candidate.name, name_style),
            ])
        })
        .collect();
    body.push(Line::from(""));
    body.push(theme_picker_hints());

    // The panel sizes itself to the content so nothing is truncated: the
    // longest line sets the width (one column of padding on each side, as in
    // the other popups), and the title is never narrower than the border it
    // sits in.
    let content_width = body
        .iter()
        .map(|line| {
            line.iter()
                .map(|span| span.content.chars().count())
                .sum::<usize>()
        })
        .max()
        .unwrap_or(0);
    let width = (content_width + 4)
        .max(title.chars().count() + 2)
        .min(area.width.saturating_sub(2) as usize) as u16;
    // The lines, and two borders.
    let height = (body.len() + 2).min(area.height.saturating_sub(2) as usize) as u16;

    let popup = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .title_style(Style::default().add_modifier(Modifier::BOLD))
        .padding(Padding::horizontal(1));

    // Clear the panel's area first: the panes behind it must not show
    // through, in any state.
    frame.render_widget(Clear, popup);

    frame.render_widget(
        Paragraph::new(Text::from(body))
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}

/// The theme picker's key hints — the footer's language, inside the panel.
fn theme_picker_hints() -> Line<'static> {
    Line::from(vec![
        Span::styled("j/k", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" move · "),
        Span::styled("Enter", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" select · "),
        Span::styled("Esc", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" back · "),
        Span::styled("q", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" quit"),
    ])
}

/// The file picker (`u`): a centred panel that browses the local filesystem so
/// a file can be chosen for upload. The directory being browsed heads the list,
/// then `..` (when there is a level above), then folders, then files. Enter
/// opens a folder or uploads the file under the cursor; a directory that cannot
/// be read is shown in place of the list. The panel sizes itself to the content
/// and, when the directory overflows the terminal, scrolls a window of entries
/// around the cursor.
fn render_file_picker(frame: &mut Frame, app: &App, area: Rect) {
    let theme = app.theme();
    let Some(picker) = app.file_picker() else {
        return;
    };
    let title = " Upload file ";

    // The entries that fit: the terminal height less the two borders, the popup
    // margin, the directory line, a blank line, and the hints. When the
    // directory overflows, the cursor stays in view (centred when possible).
    let chrome = 7;
    let room = (area.height as usize).saturating_sub(chrome);
    let (offset, visible) = if picker.entries.len() <= room {
        (0, picker.entries.len())
    } else {
        let offset = picker
            .cursor
            .saturating_sub(room / 2)
            .min(picker.entries.len() - room);
        (offset, room)
    };

    let mut body: Vec<Line> = Vec::new();
    body.push(Line::from(vec![Span::styled(
        picker.dir.display().to_string(),
        Style::default().fg(theme.muted),
    )]));
    if let Some(error) = &picker.error {
        body.push(Line::from(vec![Span::styled(
            error.clone(),
            Style::default().fg(theme.danger),
        )]));
    } else if picker.entries.is_empty() {
        body.push(Line::from(vec![Span::styled(
            "(empty directory)".to_string(),
            Style::default().fg(theme.muted),
        )]));
    } else {
        for (index, entry) in picker.entries.iter().enumerate().skip(offset).take(visible) {
            let cursor = index == picker.cursor;
            let mut name = entry.name.clone();
            // Folders carry a trailing slash; the synthetic `..` does not.
            if entry.is_dir && !entry.is_parent {
                name.push('/');
            }
            let mut style = Style::default();
            if cursor {
                style = style.fg(theme.accent).add_modifier(Modifier::BOLD);
            } else if entry.is_parent {
                style = style.fg(theme.muted);
            }
            body.push(Line::from(vec![
                Span::styled(
                    if cursor { "> " } else { "  " },
                    Style::default().fg(theme.accent),
                ),
                Span::styled(name, style),
            ]));
        }
    }
    body.push(Line::from(""));
    body.push(file_picker_hints());

    // The panel sizes itself to the content so nothing is truncated: the
    // longest line sets the width (one column of padding on each side, as in
    // the other popups), and the title is never narrower than the border it
    // sits in.
    let content_width = body
        .iter()
        .map(|line| {
            line.iter()
                .map(|span| span.content.chars().count())
                .sum::<usize>()
        })
        .max()
        .unwrap_or(0);
    let width = (content_width + 4)
        .max(title.chars().count() + 2)
        .min(area.width.saturating_sub(2) as usize) as u16;
    // The lines, and two borders.
    let height = (body.len() + 2).min(area.height.saturating_sub(2) as usize) as u16;

    let popup = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .title_style(Style::default().add_modifier(Modifier::BOLD))
        .padding(Padding::horizontal(1));

    // Clear the panel's area first: the panes behind it must not show
    // through, in any state.
    frame.render_widget(Clear, popup);

    frame.render_widget(
        Paragraph::new(Text::from(body))
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}

/// The file picker's key hints — the footer's language, inside the panel.
fn file_picker_hints() -> Line<'static> {
    Line::from(vec![
        Span::styled("j/k", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" move · "),
        Span::styled("Enter", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" open/upload · "),
        Span::styled("h", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" up · "),
        Span::styled("Esc", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" cancel · "),
        Span::styled("q", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" quit"),
    ])
}

/// The add-environment wizard: a small centred panel that opens on `a` from the
/// environment picker. It walks the fields in order — name, then the API, UI,
/// and auth URLs — with the field being typed named in the title and the step
/// counted (`2/4`). Every key types into the field, Enter validates and
/// advances (adding on the last field), and Esc steps back (closing the wizard
/// from the first field). The three URL fields start at PCLI2's own defaults, so
/// Enter accepts them as they are unless a different one is typed.
fn render_add_wizard(frame: &mut Frame, wizard: &AddWizard, area: Rect, theme: &Theme) {
    let (step, total) = wizard.step_number();
    let title = format!(
        " Add environment · {} ({step}/{total}) ",
        wizard.step_label()
    );
    // On the last field Enter adds; on the others it advances.
    let enter_action = if wizard.step == AddStep::AuthUrl {
        "add"
    } else {
        "next"
    };
    let hints_text = format!("enter {enter_action} · esc back");

    // The panel sizes itself to the content so nothing is truncated: the
    // longest of the title, the widest field (so the box does not resize as the
    // steps change), the validation message, and the hints sets the width (one
    // column of padding on each side, as in the other popups), capped at the
    // terminal.
    let widest_field = [
        &wizard.name,
        &wizard.api_base_url,
        &wizard.ui_base_url,
        &wizard.auth_base_url,
    ]
    .iter()
    .map(|field| field.chars().count())
    .max()
    .unwrap_or(0);
    let content_width = [
        title.chars().count(),
        2 + widest_field + 1,
        wizard.error.as_deref().unwrap_or("").chars().count(),
        hints_text.chars().count(),
    ]
    .into_iter()
    .max()
    .unwrap_or(0);
    let width = (content_width + 4).min(area.width.saturating_sub(2) as usize) as u16;
    // The input line, the validation message (blank when there is none), the
    // hints, and two borders.
    let height = 5;

    let input = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .title_style(Style::default().add_modifier(Modifier::BOLD))
        .padding(Padding::horizontal(1));

    // The text budget: borders, padding, and the cursor block. A field longer
    // than that shows its tail, so the cursor never leaves the box.
    let budget = (width as usize).saturating_sub(4).saturating_sub(1);
    let shown: String = wizard
        .current_text()
        .chars()
        .rev()
        .take(budget)
        .collect::<String>()
        .chars()
        .rev()
        .collect();

    let lines = vec![
        Line::from(vec![
            Span::styled("> ", Style::default().fg(theme.muted)),
            Span::raw(shown),
            Span::styled("▌", Style::default().fg(theme.accent)),
        ]),
        Line::from(wizard.error.clone().unwrap_or_default()),
        Line::from(vec![
            Span::styled("enter", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(format!(" {enter_action} · ")),
            Span::styled("esc", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(" back"),
        ]),
    ];

    // Clear the box's area first so the picker behind it does not show through —
    // the box is an opaque popup, like the other input boxes.
    frame.render_widget(Clear, input);
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(block)
            .wrap(Wrap { trim: false }),
        input,
    );
}

/// The sign-in modal: the remedy for a connection that cannot authenticate.
/// It opens by itself when the worker finds no usable credentials (or from
/// the error overlay's `l`), and it is modal over everything. The client
/// secret never reaches the screen — the renderer shows one `•` per
/// character. Enter advances (signing in on the last field), Esc steps back
/// (cancelling from the first), Ctrl-c quits.
fn render_sign_in(frame: &mut Frame, app: &App, area: Rect) {
    let Some(modal) = app.sign_in() else {
        return;
    };
    let theme = app.theme();

    let (step, total) = modal.step_number();
    // The box names the environment it signs in to, when it knows one.
    let target = match &modal.env {
        Some(env) => format!("Sign in to {env}"),
        None => "Sign in".to_string(),
    };
    let title = format!(" {target} · {} ({step}/{total}) ", modal.step_label());
    // On the last field Enter signs in; on the first it advances. Esc steps
    // back on the last field and cancels from the first.
    let (enter_action, esc_action) = match modal.step {
        SignInStep::ClientId => ("next", "cancel"),
        SignInStep::ClientSecret => ("sign in", "back"),
    };
    let hints_text = format!("enter {enter_action} · esc {esc_action}");

    // The message is the failed attempt when there is one, else the reason
    // the modal opened. It wraps inside the box rather than widening it.
    let message = modal
        .error
        .clone()
        .or_else(|| modal.reason.clone())
        .unwrap_or_default();

    // The panel sizes itself to the content so nothing is truncated: the
    // longest of the title, the widest field (the secret's mask is as wide as
    // the secret, so the box does not resize between the two steps), and the
    // hints sets the width (one column of padding on each side, as in the
    // other popups), capped at the terminal.
    let masked = modal.masked_text();
    let widest_field = [modal.client_id.chars().count(), masked.chars().count()]
        .into_iter()
        .max()
        .unwrap_or(0);
    let content_width = [
        title.chars().count(),
        2 + widest_field + 1,
        hints_text.chars().count(),
    ]
    .into_iter()
    .max()
    .unwrap_or(0);
    let width = (content_width + 4).min(area.width.saturating_sub(2) as usize) as u16;
    // The input line, the message (however many lines it wraps to), the hints,
    // and two borders.
    let message_lines = wrapped_line_count(&message, width.saturating_sub(4) as usize);
    let height = (message_lines + 4).min(area.height.saturating_sub(2) as usize) as u16;

    let box_area = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .title_style(Style::default().add_modifier(Modifier::BOLD))
        .padding(Padding::horizontal(1));

    // The text budget: borders, padding, and the cursor block. A field longer
    // than that shows its tail, so the cursor never leaves the box. The secret
    // is shown masked, never in the clear.
    let budget = (width as usize).saturating_sub(4).saturating_sub(1);
    let current = match modal.step {
        SignInStep::ClientId => modal.current_text(),
        SignInStep::ClientSecret => masked.as_str(),
    };
    let shown: String = current
        .chars()
        .rev()
        .take(budget)
        .collect::<String>()
        .chars()
        .rev()
        .collect();

    let lines = vec![
        Line::from(vec![
            Span::styled("> ", Style::default().fg(theme.muted)),
            Span::raw(shown),
            Span::styled("▌", Style::default().fg(theme.accent)),
        ]),
        Line::from(message),
        Line::from(vec![
            Span::styled("enter", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(format!(" {enter_action} · ")),
            Span::styled("esc", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(format!(" {esc_action}")),
        ]),
    ];

    // Clear the box's area first so whatever is behind it does not show
    // through — the box is an opaque popup, like the other popups.
    frame.render_widget(Clear, box_area);
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(block)
            .wrap(Wrap { trim: false }),
        box_area,
    );
}

/// The delete confirmation: a small centred panel that opens on `d` from the
/// environment picker. It names the environment under the cursor and, when that
/// one is the active environment, says the active selection will be cleared.
/// `y` deletes, Esc cancels.
fn render_delete_confirm(frame: &mut Frame, app: &App, name: &str, area: Rect) {
    let theme = app.theme();
    let is_active = app
        .picker_envs()
        .iter()
        .any(|row| row.name == name && row.is_active);
    let question = format!("Delete environment '{name}' ?");
    let warning = if is_active {
        "It is the active environment — the active selection will be cleared."
    } else {
        ""
    };
    let hints_text = "y delete · Esc cancel";

    let content_width = [
        question.chars().count(),
        warning.chars().count(),
        hints_text.chars().count(),
    ]
    .into_iter()
    .max()
    .unwrap_or(0);
    let width = (content_width + 4).min(area.width.saturating_sub(2) as usize) as u16;
    // The question, the warning (blank when there is none), the hints, and two
    // borders.
    let height = 5;

    let input = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };

    let block = Block::default()
        .title(" Confirm delete ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .title_style(Style::default().add_modifier(Modifier::BOLD))
        .padding(Padding::horizontal(1));

    let lines = vec![
        Line::from(Span::styled(
            question,
            Style::default().add_modifier(Modifier::BOLD),
        )),
        if warning.is_empty() {
            Line::from("")
        } else {
            Line::from(vec![Span::styled(
                warning,
                Style::default().fg(theme.warning),
            )])
        },
        Line::from(vec![
            Span::styled("y", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(" delete · "),
            Span::styled("Esc", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(" cancel"),
        ]),
    ];

    frame.render_widget(Clear, input);
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(block)
            .wrap(Wrap { trim: false }),
        input,
    );
}

/// The width of the search grid's Path column: the longest match's path, so
/// full paths display, capped at [`MAX_PATH_WIDTH`] so one pathological path
/// cannot blow the layout up. Computed once per search, so the layout is stable
/// while the window is open. The geometric grid reuses it.
fn path_column_width(rows: &[crate::app::SearchRow]) -> u16 {
    rows.iter()
        .map(|row| row.path.chars().count() as u16)
        .max()
        .unwrap_or(0)
        .min(MAX_PATH_WIDTH)
}

/// Truncate `text` to `width` display columns, appending an ellipsis when it
/// does not fit, so truncation in the Path column is visible rather than a
/// silent clip. A no-op when the text already fits.
fn ellipsize(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// The search results window: a large floating panel over the whole screen,
/// showing the tenant-wide matches in a grid that is a superset of the folder's
/// asset list (Name · Path · Assembly · Type · Status · Created · Updated ·
/// UUID, Name frozen, horizontal scroll when the window is too narrow). It is
/// modal over the folder view:
/// Esc closes it back to the folders.
///
/// The same window shows geometric matches: it says what they are similar
/// *to* instead of a query, and grows a Similarity column.
fn render_search_results(frame: &mut Frame, app: &App, area: Rect, ui: &mut UiState) {
    let theme = app.theme();
    // The window floats with a two-column margin on every side.
    let width = area.width.saturating_sub(4);
    let height = area.height.saturating_sub(4);
    let window = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };

    let total = app.search_rows().len();
    let geometric = app.search_geometric();
    // ` Search "rivet" · 3 / 12 ` — the query, then the cursor position;
    // `(more)` when the limit cut the result set short. Geometric matches
    // name what they are similar *to* instead of a query.
    let subject = if geometric {
        format!(
            "Similar to \"{}\"",
            app.geo_reference_name().unwrap_or_default()
        )
    } else {
        format!("Search \"{}\"", app.search_query())
    };
    let mut title = format!(" {subject} ");
    if total > 0 {
        title = format!(
            " {subject} · {} / {}{} ",
            app.search_cursor() + 1,
            total,
            if app.search_truncated() {
                " (more)"
            } else {
                ""
            }
        );
    }
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent));

    // Clear the window's area first: the panes behind it must not show
    // through the blank lines, in any state.
    frame.render_widget(Clear, window);

    if app.search_loading() {
        frame.render_widget(
            Paragraph::new(format!("  {} Searching...", spinner_glyph(app))).block(block),
            window,
        );
        return;
    }
    if app.search_load_failed() {
        // A failed search must not masquerade as "no matches": say so.
        frame.render_widget(Paragraph::new("  — search failed —").block(block), window);
        return;
    }
    if total == 0 {
        frame.render_widget(Paragraph::new("  (no matches)").block(block), window);
        return;
    }

    let inner = block.inner(window);
    // The Path column grows to the longest match's path (capped), so full paths
    // display; the grid's natural width follows it. Eight columns at their full
    // widths, the same frozen-Name machinery as the folder grid. It is a
    // superset of the folder grid (Name · Assembly · Type · Status · Created ·
    // Updated · UUID) plus the folder path a tenant-wide search needs.
    let path_width = path_column_width(app.search_rows());
    let fixed_width = path_width
        + ASSEMBLY_WIDTH
        + TYPE_WIDTH
        + STATUS_WIDTH
        + 2 * DATE_WIDTH
        + UUID_WIDTH
        + 7
        // Geometric matches grow a Similarity column (and its share of the
        // column spacing).
        + u16::from(geometric) * (SIMILARITY_WIDTH + 1);
    let natural_width = MIN_NAME_WIDTH + fixed_width;
    let h_overflow = natural_width.saturating_sub(inner.width);
    let h_scroll = app.search_h_scroll().min(h_overflow);

    // The table header takes one line and, when the grid overflows, a
    // horizontal scrollbar takes the bottom line.
    let h_bar_height = u16::from(h_overflow > 0);
    let body_height = inner.height.saturating_sub(1 + h_bar_height) as usize;
    let v_scrollable = total > body_height;
    let v_bar_width = u16::from(v_scrollable);
    let table_area = Rect {
        width: inner.width.saturating_sub(v_bar_width),
        height: inner.height.saturating_sub(h_bar_height),
        ..inner
    };

    frame.render_widget(block, window);

    // The header comes from the sort cycle, whose order is the grid's
    // left-to-right column order; the active sort column wears the same
    // `▲`/`▼` marker and accent as the folder grid's. An unsorted window
    // (the API's own order) marks nothing.
    let header = Row::new(
        SortColumn::SEARCH_GEO
            .iter()
            .take(8 + usize::from(geometric))
            .map(|column| {
                let active = app.search_sort_column() == Some(*column);
                let label = match active {
                    true => format!(
                        "{} {}",
                        column.label(),
                        if app.search_sort_desc() { "▼" } else { "▲" }
                    ),
                    false => column.label().to_string(),
                };
                let style = Style::default().add_modifier(Modifier::BOLD);
                let style = if active {
                    style.fg(theme.accent)
                } else {
                    style
                };
                Cell::new(Span::styled(label, style))
            }),
    );

    let rows: Vec<Row> = app
        .search_rows()
        .iter()
        .map(|row| {
            let mut cells = vec![
                // Name: the frozen identifier column.
                Cell::new(row.name.clone()),
                // Path: where the match lives — the context a tenant-wide
                // search needs and the folder grid never did. Truncated with an
                // ellipsis only when it exceeds the (capped) column width, so
                // truncation is visible rather than a silent clip.
                Cell::new(ellipsize(&row.path, path_width as usize)),
                // Assembly: the gear badge, as in the folder grid.
                Cell::new(Span::styled(
                    if row.is_assembly { "⚙" } else { "" },
                    Style::default().fg(theme.badge),
                )),
                Cell::new(row.extension.clone().unwrap_or_default()),
                Cell::new(Span::styled(
                    row.status.clone(),
                    Style::default().fg(status_color(theme, &row.status)),
                )),
                Cell::new(format_date(row.created_at.as_deref())),
                Cell::new(format_date(row.updated_at.as_deref())),
                Cell::new(row.uuid.clone()),
            ];
            if geometric {
                // Similarity: the percentage the geometric search matched,
                // the number the whole window exists for.
                cells.push(Cell::new(
                    row.similarity
                        .map(|similarity| format!("{similarity:.1}%"))
                        .unwrap_or_default(),
                ));
            }
            Row::new(cells)
        })
        .collect();

    let mut widths = vec![
        Constraint::Min(MIN_NAME_WIDTH), // Name: frozen, whatever is left
        Constraint::Length(path_width),
        Constraint::Length(ASSEMBLY_WIDTH),
        Constraint::Length(TYPE_WIDTH),
        Constraint::Length(STATUS_WIDTH),
        Constraint::Length(DATE_WIDTH),
        Constraint::Length(DATE_WIDTH),
        Constraint::Length(UUID_WIDTH),
    ];
    if geometric {
        widths.push(Constraint::Length(SIMILARITY_WIDTH));
    }

    // The table state is kept across frames (ui.search_table) so its scroll
    // offset survives.
    ui.search_table
        .select(Some(app.search_cursor().min(rows.len() - 1)));

    let table = Table::new(rows, widths)
        .header(header)
        .row_highlight_style(Style::default().add_modifier(Modifier::REVERSED));

    render_frozen_table(
        frame,
        table,
        table_area,
        &mut ui.search_table,
        natural_width,
        h_scroll,
    );

    if v_scrollable {
        let bar_area = Rect {
            x: inner.x + inner.width.saturating_sub(1),
            width: 1.min(inner.width),
            height: inner.height.saturating_sub(h_bar_height),
            ..inner
        };
        let mut scroll_state = ScrollbarState::new(total).position(app.search_cursor());
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight),
            bar_area,
            &mut scroll_state,
        );
    }

    if h_overflow > 0 {
        let bar_area = Rect {
            x: inner.x,
            y: inner.y + inner.height.saturating_sub(1),
            width: inner.width.saturating_sub(v_bar_width),
            height: 1,
        };
        let mut scroll_state = ScrollbarState::new(natural_width as usize)
            .position(h_scroll as usize)
            .viewport_content_length(table_area.width as usize);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::HorizontalBottom),
            bar_area,
            &mut scroll_state,
        );
    }
}

/// The "you are here" line: the tenant root followed by the path of the folder
/// under the tree cursor. When the path outgrows the line, the left-hand part
/// scrolls off behind an ellipsis — the tail (where you are) always stays.
fn render_breadcrumb(frame: &mut Frame, app: &App, area: Rect) {
    let theme = app.theme();
    const SEPARATOR: &str = " › ";
    let separator_width = SEPARATOR.chars().count();

    let segments = app.breadcrumb_segments();
    let mut names = vec!["/".to_string()];
    names.extend(segments);

    // Width of names[start..] joined by the separator.
    let joined_width = |start: usize| -> usize {
        names[start..]
            .iter()
            .map(|name| name.chars().count())
            .sum::<usize>()
            + separator_width * names[start..].len().saturating_sub(1)
    };

    // Keep the root and as many trailing crumbs as fit; "… " marks the part
    // that scrolled off the left edge.
    let mut start = 0;
    let mut prefix = Vec::new();
    if joined_width(0) > area.width as usize {
        start = 1;
        while start < names.len() && joined_width(start) + 2 > area.width as usize {
            start += 1;
        }
        prefix.push(Span::styled("… ", Style::default().fg(theme.muted)));
    }

    let mut spans = prefix;
    for (index, name) in names.iter().enumerate().skip(start) {
        if index > start {
            spans.push(Span::styled(SEPARATOR, Style::default().fg(theme.muted)));
        }
        let style = if index + 1 == names.len() {
            // The folder you are on: full brightness.
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else if index == 0 {
            Style::default().fg(theme.muted)
        } else {
            Style::default()
        };
        spans.push(Span::styled(name.clone(), style));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_tree(frame: &mut Frame, app: &App, area: Rect, ui: &mut UiState) {
    let theme = app.theme();
    // While a modal is open the panes fade back: it is the only bright thing
    // on screen (the app's focus-by-dimming language).
    let dimmed = app.error_overlay_open()
        || app.file_picker_open()
        || app.help_open()
        || app.detail_open()
        || app.geo_input_open()
        || app.search_input_open()
        || app.search_results_open();
    let focused = app.focus() == Focus::Tree && !dimmed;
    let block = Block::default()
        .title(tree_title(app))
        .borders(Borders::ALL)
        .border_style(pane_border(focused, theme));

    if app.loading() && app.rows().is_empty() {
        frame.render_widget(
            Paragraph::new(format!("  {} Loading folder tree...", spinner_glyph(app))).block(block),
            area,
        );
        return;
    }
    if app.rows().is_empty() && app.tree_load_failed() {
        // The tree could not be loaded: say so, instead of an empty tree that
        // looks like a tenant with no folders.
        frame.render_widget(Paragraph::new("  — load failed —").block(block), area);
        return;
    }

    let inner = block.inner(area);
    let total = app.rows().len();
    // The scrollbar column is only taken (and drawn) once the tree overflows
    // the pane, so short trees keep their full width.
    let scrollable = total > inner.height as usize;
    let list_area = if scrollable {
        Rect {
            width: inner.width.saturating_sub(1),
            ..inner
        }
    } else {
        inner
    };

    frame.render_widget(block, area);

    let active = app.active_folder_uuid();
    let items: Vec<ListItem> = app
        .rows()
        .iter()
        .map(|row| {
            let mut spans = Vec::new();

            // Guide lines and the branch connector, dimmed so names stand out.
            let mut prefix = String::new();
            for guide in &row.guides {
                prefix.push_str(if *guide { "│  " } else { "   " });
            }
            if row.depth > 0 {
                prefix.push_str(if row.is_last { "└─ " } else { "├─ " });
            }
            if !prefix.is_empty() {
                spans.push(Span::styled(prefix, Style::default().fg(theme.muted)));
            }

            let indicator = match (row.has_children, row.expanded) {
                (true, true) => "[-] ",
                (true, false) => "[+] ",
                (false, _) => "    ",
            };
            spans.push(Span::raw(indicator));

            // The folder whose assets are shown stands out from the cursor.
            if row.uuid.is_some() && row.uuid == active {
                spans.push(Span::styled(
                    row.name.clone(),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ));
            } else {
                spans.push(Span::raw(row.name.clone()));
            }

            ListItem::new(Line::from(spans))
        })
        .collect();

    // The list state is kept across frames (ui.tree_list) so its scroll offset
    // survives and a mouse click can be mapped back to the row it hit.
    if !items.is_empty() {
        ui.tree_list.select(Some(app.cursor().min(items.len() - 1)));
    }

    let list = List::new(items).highlight_style(Style::default().add_modifier(Modifier::REVERSED));
    frame.render_stateful_widget(list, list_area, &mut ui.tree_list);

    if scrollable {
        let bar_area = Rect {
            x: inner.x + inner.width.saturating_sub(1),
            width: 1.min(inner.width),
            ..inner
        };
        let mut scroll_state = ScrollbarState::new(total).position(app.cursor());
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight),
            bar_area,
            &mut scroll_state,
        );
    }
}

fn render_assets(frame: &mut Frame, app: &App, area: Rect, ui: &mut UiState) {
    let theme = app.theme();
    // While a modal is open the panes fade back: it is the only bright thing
    // on screen (the app's focus-by-dimming language).
    let dimmed = app.error_overlay_open()
        || app.file_picker_open()
        || app.help_open()
        || app.detail_open()
        || app.geo_input_open()
        || app.search_input_open()
        || app.search_results_open();
    let focused = app.focus() == Focus::Assets && !dimmed;
    let total = app.assets().len();
    // ` Assets /Ralph · 1 / 35 ` — the folder whose assets are shown, then the
    // cursor position, matching the tree title's ` Folders 1 / 211 ` shape.
    let mut title = format!(" Assets {} ", app.active_folder_path());
    if total > 0 {
        title = format!(
            " Assets {} · {} / {} ",
            app.active_folder_path(),
            app.asset_cursor() + 1,
            total
        );
    }
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(pane_border(focused, theme));

    if app.assets_loading() {
        frame.render_widget(
            Paragraph::new(format!("  {} Loading assets...", spinner_glyph(app))).block(block),
            area,
        );
        return;
    }
    if app.assets().is_empty() {
        // A failed listing must not masquerade as an empty folder: say so.
        let text = if app.assets_load_failed() {
            "  — load failed —"
        } else {
            "  (no assets)"
        };
        frame.render_widget(Paragraph::new(text).block(block), area);
        return;
    }

    let inner = block.inner(area);
    // The grid's natural width: every column at its full width. When the pane
    // is narrower than that, the grid scrolls horizontally instead of squeezing
    // the columns; `h_overflow` is how far it can scroll.
    let spacing = SortColumn::ALL.len() as u16 - 1;
    let fixed_width =
        ASSEMBLY_WIDTH + TYPE_WIDTH + STATUS_WIDTH + 2 * DATE_WIDTH + UUID_WIDTH + spacing;
    let natural_width = MIN_NAME_WIDTH + fixed_width;
    let h_overflow = natural_width.saturating_sub(inner.width);
    let h_scroll = app.asset_h_scroll().min(h_overflow);

    // The table header takes one line and, when the grid overflows, a
    // horizontal scrollbar takes the bottom line.
    let h_bar_height = u16::from(h_overflow > 0);
    let body_height = inner.height.saturating_sub(1 + h_bar_height) as usize;
    let v_scrollable = total > body_height;
    let v_bar_width = u16::from(v_scrollable);
    let table_area = Rect {
        width: inner.width.saturating_sub(v_bar_width),
        height: inner.height.saturating_sub(h_bar_height),
        ..inner
    };

    frame.render_widget(block, area);

    let header = Row::new(SortColumn::ALL.iter().map(|column| {
        let active = *column == app.sort_column();
        let label = match active {
            true => format!(
                "{} {}",
                column.label(),
                if app.sort_desc() { "▼" } else { "▲" }
            ),
            false => column.label().to_string(),
        };
        let style = Style::default().add_modifier(Modifier::BOLD);
        let style = if active {
            style.fg(theme.accent)
        } else {
            style
        };
        Cell::new(Span::styled(label, style))
    }));

    let rows: Vec<Row> = app
        .assets()
        .iter()
        .map(|asset| {
            Row::new(vec![
                // Name: the frozen identifier column — plain text, no badge.
                Cell::new(asset.name.clone()),
                // Assembly: the gear badge lives here now, not in the name.
                Cell::new(Span::styled(
                    if asset.is_assembly { "⚙" } else { "" },
                    Style::default().fg(theme.badge),
                )),
                Cell::new(asset.extension.clone().unwrap_or_default()),
                Cell::new(Span::styled(
                    asset.status.clone(),
                    Style::default().fg(status_color(theme, &asset.status)),
                )),
                Cell::new(format_date(asset.created_at.as_deref())),
                Cell::new(format_date(asset.updated_at.as_deref())),
                Cell::new(asset.uuid.clone()),
            ])
        })
        .collect();

    let widths = [
        Constraint::Min(MIN_NAME_WIDTH), // Name: frozen, whatever is left
        Constraint::Length(ASSEMBLY_WIDTH),
        Constraint::Length(TYPE_WIDTH),
        Constraint::Length(STATUS_WIDTH),
        Constraint::Length(DATE_WIDTH),
        Constraint::Length(DATE_WIDTH),
        Constraint::Length(UUID_WIDTH),
    ];

    // The table state is kept across frames (ui.asset_table) so its scroll
    // offset survives and a mouse click can be mapped back to the row it hit.
    if !rows.is_empty() {
        ui.asset_table
            .select(Some(app.asset_cursor().min(rows.len() - 1)));
    }

    let table = Table::new(rows, widths)
        .header(header)
        .row_highlight_style(Style::default().add_modifier(Modifier::REVERSED));

    if h_overflow > 0 {
        // The grid is wider than the pane: render it at its natural width into
        // a scratch buffer, then copy the visible window into the frame, with
        // the Name column frozen at the left edge (see
        // [`render_frozen_table`]).
        render_frozen_table(
            frame,
            table,
            table_area,
            &mut ui.asset_table,
            natural_width,
            h_scroll,
        );
    } else {
        frame.render_stateful_widget(table, table_area, &mut ui.asset_table);
    }

    if v_scrollable {
        let bar_area = Rect {
            x: inner.x + inner.width.saturating_sub(1),
            width: 1.min(inner.width),
            height: inner.height.saturating_sub(h_bar_height),
            ..inner
        };
        let mut scroll_state = ScrollbarState::new(total).position(app.asset_cursor());
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight),
            bar_area,
            &mut scroll_state,
        );
    }

    if h_overflow > 0 {
        let bar_area = Rect {
            x: inner.x,
            y: inner.y + inner.height.saturating_sub(1),
            width: inner.width.saturating_sub(v_bar_width),
            height: 1,
        };
        let mut scroll_state = ScrollbarState::new(natural_width as usize)
            .position(h_scroll as usize)
            .viewport_content_length(table_area.width as usize);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::HorizontalBottom),
            bar_area,
            &mut scroll_state,
        );
    }
}

/// Render a table whose first (Name) column stays frozen at the left edge.
///
/// When the grid's natural width fits the area, it renders normally. When it
/// does not, the table is rendered at its natural width into a scratch buffer,
/// then the visible window is copied into the frame: the Name column (plus the
/// gap after it) is copied from the unscrolled position, so it stays pinned at
/// the left edge while every column to its right shifts with `h_scroll` — the
/// row stays identifiable no matter how far the grid is scrolled. Shared by
/// the folder grid and the search results window.
fn render_frozen_table(
    frame: &mut Frame,
    table: Table,
    table_area: Rect,
    table_state: &mut TableState,
    natural_width: u16,
    h_scroll: u16,
) {
    if natural_width <= table_area.width {
        frame.render_stateful_widget(table, table_area, table_state);
        return;
    }
    let natural = Rect::new(0, 0, natural_width, table_area.height);
    let mut scratch = Buffer::empty(natural);
    table.render(natural, &mut scratch, table_state);
    let dest = frame.buffer_mut();
    for row in 0..table_area.height {
        for col in 0..table_area.width {
            let src_x = if col <= MIN_NAME_WIDTH {
                col
            } else {
                h_scroll + col
            };
            if let (Some(src), Some(cell)) = (
                scratch.cell((src_x, row)),
                dest.cell_mut((table_area.x + col, table_area.y + row)),
            ) {
                *cell = src.clone();
            }
        }
    }
}

fn render_footer(frame: &mut Frame, app: &App, area: Rect) {
    let theme = app.theme();
    // (key, action) pairs: the key wears the bold, the action stays quiet, and
    // a dim middot separates the pairs — the hints read at a glance instead of
    // as one grey run of text. The search windows are modal, so while one is
    // open its own hints replace the pane's.
    let hints: &[(&str, &str)] = if app.sign_in_open() {
        // The sign-in modal types the client credentials, so it quits on
        // Ctrl-c rather than `q` (as the search box does); Enter advances,
        // signing in on the last field, and Esc steps back, cancelling from
        // the first.
        match app.sign_in().map(|modal| modal.step) {
            Some(SignInStep::ClientSecret) => &[("Enter", "sign in"), ("Esc", "back")],
            _ => &[("Enter", "next"), ("Esc", "cancel")],
        }
    } else if app.file_picker_open() {
        // The file picker browses the local filesystem for an upload.
        &[
            ("j/k", "move"),
            ("PgUp/PgDn", "page"),
            ("Enter", "open/upload"),
            ("h", "up"),
            ("Esc", "cancel"),
            ("q", "quit"),
        ]
    } else if app.picker_open() {
        // The environment picker's own hints, per stage — or, while a dialog
        // opened from the environment stage is up, the dialog's.
        match app.picker_dialog() {
            Some(PickerDialog::Add(wizard)) => {
                let enter = if wizard.step == AddStep::AuthUrl {
                    "add"
                } else {
                    "next"
                };
                &[("Enter", enter), ("Esc", "back")]
            }
            Some(PickerDialog::Delete(_)) => &[("y", "delete"), ("Esc", "cancel")],
            None if app.picker_stage() == PickerStage::Tenants => &[
                ("j/k", "move"),
                ("Enter", "switch"),
                ("Esc", "back"),
                ("q", "quit"),
            ],
            None => &[
                ("j/k", "move"),
                ("Enter", "select"),
                ("a", "add"),
                ("d", "delete"),
                ("Esc", "close"),
                ("q", "quit"),
            ],
        }
    } else if app.theme_picker_open() {
        // The theme picker previews live and closes on Esc.
        &[
            ("j/k", "move"),
            ("Enter", "select"),
            ("Esc", "back"),
            ("q", "quit"),
        ]
    } else if app.help_open() {
        // The help pane closes on `?` or Esc and quits on q.
        &[("? / Esc", "close"), ("q", "quit")]
    } else if app.search_input_open() || app.geo_input_open() {
        // The search box and the threshold box act on the same keys.
        &[("Enter", "search"), ("Esc", "cancel")]
    } else if app.detail_open() {
        &[("y", "copy"), ("Esc", "close"), ("q", "quit")]
    } else if app.search_results_open() {
        &[
            ("j/k", "move"),
            ("←/→", "scroll"),
            ("s", "sort"),
            ("S", "reverse"),
            ("PgUp/PgDn", "page"),
            ("d", "details"),
            ("m", "similar"),
            ("o", "download"),
            ("r", "search again"),
            ("Esc", "close"),
            ("q", "quit"),
        ]
    } else {
        match app.focus() {
            Focus::Tree => &[
                ("j/k", "move"),
                ("PgUp/PgDn", "page"),
                ("l/Enter", "open"),
                ("h", "collapse"),
                ("Tab", "switch pane"),
                ("[ ]", "resize"),
                ("d", "details"),
                ("m", "similar"),
                ("o", "download"),
                ("u", "upload"),
                ("/", "search"),
                ("r", "refresh"),
                ("q", "quit"),
            ],
            Focus::Assets => &[
                ("j/k", "move"),
                ("←/→", "scroll"),
                ("s", "sort"),
                ("S", "reverse"),
                ("PgUp/PgDn", "page"),
                ("Tab", "switch pane"),
                ("[ ]", "resize"),
                ("d", "details"),
                ("m", "similar"),
                ("o", "download"),
                ("u", "upload"),
                ("/", "search"),
                ("r", "refresh"),
                ("q", "quit"),
            ],
        }
    };

    let mut spans = vec![Span::raw(" ")];
    for (index, (key, action)) in hints.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(" · ", Style::default().fg(theme.muted)));
        }
        spans.push(Span::styled(
            *key,
            Style::default().add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
        spans.push(Span::styled(*action, Style::default().fg(theme.muted)));
    }
    spans.push(Span::raw(" "));

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The focused pane wears the accent; the other one fades back (the way
/// mirador keeps exactly one thing at full brightness).
fn pane_border(focused: bool, theme: &Theme) -> Style {
    if focused {
        Style::default().fg(theme.accent)
    } else {
        Style::default().fg(theme.muted)
    }
}

/// ` Folders 12/340 ` — where the cursor is in the whole tree.
fn tree_title(app: &App) -> String {
    let total = app.rows().len();
    if total == 0 {
        return " Folders ".to_string();
    }
    format!(" Folders {} / {} ", app.cursor() + 1, total)
}

/// Colour an asset's processing status by what it means, not how it reads:
/// finished wears the theme's success, in-flight its warning, broken its
/// danger, anything else (the API's raw "missing", unknown futures) stays quiet
/// with its muted.
fn status_color(theme: &Theme, status: &str) -> Color {
    let status = status.to_lowercase();
    if status.contains("finish")
        || status.contains("done")
        || status.contains("complete")
        || status.contains("ready")
        || status.contains("success")
    {
        theme.success
    } else if status.contains("error") || status.contains("fail") {
        theme.danger
    } else if status.contains("process")
        || status.contains("pending")
        || status.contains("wait")
        || status.contains("queue")
        || status.contains("upload")
    {
        theme.warning
    } else {
        theme.muted
    }
}

/// The Created/Updated columns show the date part of an ISO 8601 timestamp
/// (`"2026-05-10"`), which is what fits a grid column and still reads
/// chronologically. Blank when the asset has no timestamp.
fn format_date(iso: Option<&str>) -> String {
    iso.map(|stamp| stamp.split('T').next().unwrap_or(stamp).to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::api::UiMsg;
    use crate::app::{AssetRow, SearchRow};
    use crate::test_support::{PICKER_CONFIG, with_temp_config, with_temp_tui_config};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tokio::sync::mpsc;
    use uuid::Uuid;

    /// Render the app onto an off-screen buffer of the given size and return
    /// the screen as strings, so a test can assert on what the user would
    /// actually see.
    fn screen_sized(app: &App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| render(frame, app, &mut UiState::default()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let mut lines = Vec::new();
        for y in 0..buffer.area.height {
            lines.push(
                (0..buffer.area.width)
                    .map(|x| buffer.cell((x, y)).map(|c| c.symbol()).unwrap_or(" "))
                    .collect::<String>(),
            );
        }
        lines.join("\n")
    }

    /// Render the app onto the default 80×24 off-screen buffer.
    fn screen(app: &App) -> String {
        screen_sized(app, 80, 24)
    }

    /// A key event for the search tests.
    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// A search row with the given path, for the Path-column tests. The other
    /// fields are fillers; only the path matters here.
    fn row_with_path(path: &str) -> SearchRow {
        SearchRow {
            name: path.rsplit('/').next().unwrap_or(path).to_string(),
            uuid: "00000000-0000-0000-0000-000000000001".to_string(),
            path: path.to_string(),
            is_assembly: false,
            extension: Some("stp".to_string()),
            status: "finished".to_string(),
            created_at: None,
            updated_at: None,
            similarity: None,
        }
    }

    #[test]
    fn error_overlay_shows_the_failure_and_keys() {
        let mut app = App::new();
        app.assets_folder = Some(None); // the tenant root, for the folder line
        app.handle_msg(UiMsg::Error {
            operation: ErrorOperation::ListingAssets,
            message: "Could not list assets: connection reset (os error 54)".to_string(),
        });

        let screen = screen(&app);
        // The overlay names the failure, shows the whole message, the folder,
        // and the keys.
        assert!(screen.contains("Listing assets failed"));
        assert!(screen.contains("Could not list assets: connection reset"));
        assert!(screen.contains("Folder:"));
        assert!(screen.contains("esc dismiss"));
        assert!(screen.contains("r retry"));
        // The header keeps the chip, pointing at `e`.
        assert!(screen.contains("✗ Listing assets failed · e to view"));
    }

    #[test]
    fn no_overlay_without_an_error() {
        let mut app = App::new();
        app.handle_msg(UiMsg::TreeLoaded {
            hierarchy: pcli2::folder_hierarchy::FolderHierarchy {
                nodes: std::collections::HashMap::new(),
                root_uuids: vec![],
            },
        });
        let screen = screen(&app);
        assert!(!screen.contains("failed"));
        assert!(!screen.contains("esc dismiss"));
    }

    #[test]
    fn failed_listing_says_so_instead_of_no_assets() {
        let mut app = App::new();
        app.handle_msg(UiMsg::Error {
            operation: ErrorOperation::ListingAssets,
            message: "down".to_string(),
        });
        // Dismiss the overlay: the pane underneath must not pretend to be empty.
        let screen = screen(&app);
        assert!(screen.contains("— load failed —"));
    }

    #[test]
    fn search_input_box_shows_the_query_and_keys() {
        let mut app = App::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('/')), &tx);
        for ch in "rivet".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        let screen = screen(&app);
        // The box shows the query, the cursor, and the keys that act on it.
        assert!(screen.contains("rivet"));
        assert!(screen.contains("▌"));
        assert!(screen.contains("enter search"));
        assert!(screen.contains("esc cancel"));
    }

    #[test]
    fn search_results_window_lists_the_matches() {
        let mut app = App::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('/')), &tx);
        for ch in "rivet".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        app.handle_msg(UiMsg::SearchResults {
            query: "rivet".to_string(),
            rows: vec![SearchRow {
                name: "rivet.glb".to_string(),
                uuid: "0d9ff1e6-1234-5678-9abc-def012345678".to_string(),
                path: "/fixtures/rivet.glb".to_string(),
                is_assembly: false,
                extension: Some("glb".to_string()),
                status: "finished".to_string(),
                created_at: Some("2026-05-09T08:00:00Z".to_string()),
                updated_at: Some("2026-05-10T22:24:09Z".to_string()),
                similarity: None,
            }],
            truncated: true,
        });

        // On a 160-column screen — wide enough for all eight columns — every
        // column fits without scrolling.
        let screen = screen_sized(&app, 160, 30);
        // The window names the query, the cursor position, and that more
        // matches exist beyond the limit.
        assert!(screen.contains("Search \"rivet\""));
        assert!(screen.contains("1 / 1 (more)"));
        // The row shows the match and where it lives.
        assert!(screen.contains("rivet.glb"));
        assert!(screen.contains("/fixtures/rivet.glb"));
        // The search grid is a superset of the folder grid: it shows every
        // column the folder grid does (Created, Updated, UUID included), plus
        // the folder path.
        assert!(screen.contains("Path"));
        assert!(screen.contains("Created"));
        assert!(screen.contains("Updated"));
        assert!(screen.contains("UUID"));
        // The date columns show the date part of each timestamp, and the UUID
        // column shows the full identifier.
        assert!(screen.contains("2026-05-09"));
        assert!(screen.contains("2026-05-10"));
        assert!(screen.contains("0d9ff1e6-1234-5678-9abc-def012345678"));
    }

    #[test]
    fn ellipsize_truncates_with_an_ellipsis_only_when_needed() {
        // Text that fits is returned unchanged.
        assert_eq!(ellipsize("short/path.stp", 20), "short/path.stp");
        // Text exactly at the width is unchanged — no ellipsis.
        assert_eq!(ellipsize("0123456789", 10), "0123456789");
        // Text longer than the width is truncated to width-1 chars plus an
        // ellipsis, so the result is exactly `width` columns wide.
        let long = "a".repeat(30);
        assert_eq!(ellipsize(&long, 10), format!("{}…", "a".repeat(9)));
        assert_eq!(ellipsize(&long, 10).chars().count(), 10);
    }

    #[test]
    fn path_column_width_fits_the_longest_path_up_to_the_cap() {
        // With paths shorter than the cap, the column is the longest path, so
        // full paths display.
        let rows = vec![row_with_path("a/b.stp"), row_with_path("a/longer_name.stp")];
        assert_eq!(
            path_column_width(&rows),
            "a/longer_name.stp".chars().count() as u16
        );
        // A path longer than the cap is capped at MAX_PATH_WIDTH, so one
        // pathological path cannot blow the layout up.
        let capped = vec![row_with_path(&"x".repeat(MAX_PATH_WIDTH as usize + 20))];
        assert_eq!(path_column_width(&capped), MAX_PATH_WIDTH);
    }

    #[test]
    fn search_results_window_shows_the_full_path_when_it_fits() {
        let mut app = App::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('/')), &tx);
        for ch in "rivet".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        let path = "some/deep/folder/structure/rivet_asset.stp";
        app.handle_msg(UiMsg::SearchResults {
            query: "rivet".to_string(),
            rows: vec![row_with_path(path)],
            truncated: false,
        });

        // On a screen wide enough for the grid, the Path column grew to the
        // match's path, so the full path displays.
        let screen = screen_sized(&app, 160, 30);
        assert!(screen.contains(path));
    }

    #[test]
    fn search_results_window_ellipsizes_a_path_beyond_the_cap() {
        let mut app = App::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('/')), &tx);
        for ch in "rivet".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        // A path well beyond the cap: the column is capped, so the cell shows
        // MAX_PATH_WIDTH-1 chars plus an ellipsis — truncation is visible.
        let long_path = format!("{}asset.stp", "d/".repeat(45));
        app.handle_msg(UiMsg::SearchResults {
            query: "rivet".to_string(),
            rows: vec![row_with_path(&long_path)],
            truncated: false,
        });

        // On a screen wide enough that the capped grid does not scroll, the
        // truncated cell renders: an ellipsis appears and the full path does
        // not.
        let screen = screen_sized(&app, 200, 30);
        assert!(screen.contains('…'));
        assert!(!screen.contains(&long_path));
    }

    #[test]
    fn search_results_window_says_searching_while_the_request_runs() {
        let mut app = App::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('/')), &tx);
        for ch in "bolt".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        let screen = screen(&app);
        // The window is open and says it is searching; the query is on screen
        // in the title even before the results arrive.
        assert!(screen.contains("Searching"));
        assert!(screen.contains("Search \"bolt\""));
    }

    #[test]
    fn search_results_window_distinguishes_no_matches_from_a_failure() {
        // An empty result set says so...
        let mut app = App::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('/')), &tx);
        for ch in "zzz".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        app.handle_msg(UiMsg::SearchResults {
            query: "zzz".to_string(),
            rows: vec![],
            truncated: false,
        });
        let empty_screen = screen(&app);
        assert!(empty_screen.contains("(no matches)"));
        assert!(!empty_screen.contains("— search failed —"));

        // ...but a failed search must not masquerade as "no matches".
        let mut app = App::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('/')), &tx);
        for ch in "bolt".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        app.handle_msg(UiMsg::Error {
            operation: ErrorOperation::Searching,
            message: "Could not search the tenant: down".to_string(),
        });
        // Dismiss the overlay: the window underneath says the search failed.
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Esc), &tx);
        let failed_screen = screen(&app);
        assert!(failed_screen.contains("— search failed —"));
        assert!(!failed_screen.contains("(no matches)"));
    }

    #[test]
    fn details_popup_shows_every_field_and_keys() {
        // Open the search results window with one match, then the popup.
        let mut app = App::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('/')), &tx);
        for ch in "rivet".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        app.handle_msg(UiMsg::SearchResults {
            query: "rivet".to_string(),
            rows: vec![row_with_path("/0_WEBINAR_DEMO/rivet.glb")],
            truncated: false,
        });
        app.handle_key(key(KeyCode::Char('d')), &tx);

        let screen = screen_sized(&app, 100, 24);
        // The popup names itself and shows the fields that exist, one per
        // line — the same text `y` copies.
        assert!(screen.contains("Asset details"));
        assert!(screen.contains("Name: rivet.glb"));
        assert!(screen.contains("Path: /0_WEBINAR_DEMO/rivet.glb"));
        assert!(screen.contains("Status: finished"));
        // The keys that act on it.
        assert!(screen.contains("y copy"));
        assert!(screen.contains("Esc close"));
        // The footer carries the popup's hints, not the pane's.
        assert!(!screen.contains("switch pane"));
    }

    #[test]
    fn details_popup_never_truncates_a_long_path() {
        // A path that outgrows the terminal wraps inside the panel instead of
        // being clipped or ellipsized (the grids ellipsize; the popup does
        // not — reading a full path is the point of it).
        let mut app = App::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('/')), &tx);
        for ch in "rivet".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        let long_path = format!("/{}", "deep/".repeat(30));
        app.handle_msg(UiMsg::SearchResults {
            query: "rivet".to_string(),
            rows: vec![row_with_path(&long_path)],
            truncated: false,
        });
        app.handle_key(key(KeyCode::Char('d')), &tx);

        let screen = screen_sized(&app, 80, 24);
        assert!(screen.contains("Path:"));
        assert!(!screen.contains('…'), "the popup never ellipsizes");
    }

    #[test]
    fn wrapped_line_count_splits_words_longer_than_the_width() {
        // A word longer than the width is split (as Wrap does), not clipped.
        assert_eq!(wrapped_line_count("aaaa", 2), 2);
        // A label plus an over-long word: the label's line, then the split.
        assert_eq!(wrapped_line_count("Path: aaaa", 2), 4);
        // Normal words are unaffected.
        assert_eq!(wrapped_line_count("one two three", 7), 2);
        // "three" outgrows the width here and splits, like Wrap does.
        assert_eq!(wrapped_line_count("one two three", 4), 4);
    }

    /// An app with one asset loaded in the folder grid and the grid focused —
    /// the starting point for the geometric tests.
    fn app_with_one_asset() -> App {
        let mut app = App::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.assets_folder = Some(None); // the tenant root
        app.handle_msg(UiMsg::AssetsLoaded {
            folder: None,
            rows: vec![AssetRow {
                name: "rivet.glb".to_string(),
                uuid: "0d9ff1e6-1234-5678-9abc-def012345678".to_string(),
                is_assembly: false,
                extension: Some("glb".to_string()),
                status: "finished".to_string(),
                created_at: None,
                updated_at: None,
            }],
        });
        app.handle_key(key(KeyCode::Tab), &tx);
        app
    }

    #[test]
    fn threshold_box_shows_the_prefilled_value_and_keys() {
        let mut app = app_with_one_asset();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('m')), &tx);

        let screen = screen_sized(&app, 80, 24);
        // The box names itself, shows the pre-filled threshold and the cursor,
        // and the keys that act on it.
        assert!(screen.contains("Similarity threshold"));
        assert!(screen.contains("80"));
        assert!(screen.contains("▌"));
        assert!(screen.contains("enter search"));
        assert!(screen.contains("esc cancel"));
    }

    #[test]
    fn geometric_window_shows_similarity_and_what_it_is_similar_to() {
        let mut app = app_with_one_asset();
        let (tx, _rx) = mpsc::unbounded_channel();
        // `m` opens the threshold box; clear the pre-filled 80, type 87.5,
        // and run.
        app.handle_key(key(KeyCode::Char('m')), &tx);
        app.handle_key(key(KeyCode::Backspace), &tx);
        app.handle_key(key(KeyCode::Backspace), &tx);
        for ch in "87.5".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        app.handle_msg(UiMsg::GeometricResults {
            asset_uuid: Uuid::parse_str("0d9ff1e6-1234-5678-9abc-def012345678").unwrap(),
            threshold: 87.5,
            rows: vec![SearchRow {
                name: "rivet_copy.glb".to_string(),
                uuid: "1a2b3c4d-5e6f-4789-abcd-ef0123456789".to_string(),
                path: "/fixtures/rivet_copy.glb".to_string(),
                is_assembly: false,
                extension: Some("glb".to_string()),
                status: "finished".to_string(),
                created_at: None,
                updated_at: None,
                similarity: Some(87.5),
            }],
        });

        let screen = screen_sized(&app, 160, 24);
        // The window names what the match is similar *to* and grows the
        // Similarity column.
        assert!(screen.contains("Similar to \"rivet.glb\""));
        assert!(screen.contains("Similarity"));
        assert!(screen.contains("87.5%"));
        // The text window's query title is gone.
        assert!(!screen.contains("Search \""));
    }

    /// Open the text results window with one match, through the public keys.
    fn app_with_search_window() -> App {
        let mut app = App::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('/')), &tx);
        for ch in "rivet".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        app.handle_msg(UiMsg::SearchResults {
            query: "rivet".to_string(),
            rows: vec![row_with_path("/fixtures/rivet.glb")],
            truncated: false,
        });
        app
    }

    #[test]
    fn the_search_window_marks_the_active_sort_column() {
        let mut app = app_with_search_window();
        let (tx, _rx) = mpsc::unbounded_channel();

        // Unsorted: the API's own order, no marker on any header.
        let screen = screen_sized(&app, 160, 24);
        assert!(screen.contains("Name"));
        assert!(!screen.contains("Name ▲"));

        // `s` sorts by Name: the header wears the marker.
        app.handle_key(key(KeyCode::Char('s')), &tx);
        let screen = screen_sized(&app, 160, 24);
        assert!(screen.contains("Name ▲"));

        // `S` reverses: the marker flips.
        app.handle_key(key(KeyCode::Char('S')), &tx);
        let screen = screen_sized(&app, 160, 24);
        assert!(screen.contains("Name ▼"));
    }

    #[test]
    fn the_geometric_window_marks_similarity_when_it_is_the_active_sort() {
        let mut app = app_with_one_asset();
        let (tx, _rx) = mpsc::unbounded_channel();
        // Open the geometric window: `m`, run with the pre-filled threshold.
        app.handle_key(key(KeyCode::Char('m')), &tx);
        app.handle_key(key(KeyCode::Enter), &tx);
        app.handle_msg(UiMsg::GeometricResults {
            asset_uuid: Uuid::parse_str("0d9ff1e6-1234-5678-9abc-def012345678").unwrap(),
            threshold: 80.0,
            rows: vec![SearchRow {
                name: "rivet_copy.glb".to_string(),
                uuid: "1a2b3c4d-5e6f-4789-abcd-ef0123456789".to_string(),
                path: "/fixtures/rivet_copy.glb".to_string(),
                is_assembly: false,
                extension: Some("glb".to_string()),
                status: "finished".to_string(),
                created_at: None,
                updated_at: None,
                similarity: Some(87.5),
            }],
        });

        // The cycle grows Similarity: from Name it takes eight more presses
        // (Path, Assembly, Type, Status, Created, Updated, Uuid, Similarity).
        for _ in 0..9 {
            app.handle_key(key(KeyCode::Char('s')), &tx);
        }
        let screen = screen_sized(&app, 160, 24);
        assert!(screen.contains("Similarity ▲"));
    }

    #[test]
    fn the_details_popup_floats_over_the_search_window() {
        // The popup floats over the window — the window stays on screen
        // underneath, so the search results do not look dismissed when the
        // popup opens (the folder grid behind a popup behaves the same way).
        let mut app = app_with_search_window();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('d')), &tx);

        let screen = screen_sized(&app, 160, 24);
        // The popup is drawn...
        assert!(screen.contains("Asset details"));
        // ...and the search window stays on screen underneath it — its title
        // sits above the popup, not covered by it.
        assert!(screen.contains("Search \"rivet\""));
    }

    /// Clicks go through the real renderer: the marker is found on the drawn
    /// screen, in a nested tree that overflows its pane and has scrolled, and
    /// the click must toggle the folder drawn on that line.
    #[test]
    fn a_click_on_a_drawn_marker_toggles_that_folder_when_scrolled() {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        use pcli2::folder_hierarchy::{FolderHierarchy, FolderNode};
        use pcli2::model::FolderResponse;

        // Twenty roots, each with one subfolder that has a subfolder itself.
        let mut nodes = std::collections::HashMap::new();
        let mut root_uuids = Vec::new();
        for i in 0..20 {
            let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
            for (level, prefix) in ["root", "mid", "leaf"].iter().enumerate() {
                let mut folder = FolderResponse::new(&format!("{prefix}{i:02}"));
                folder.uuid = ids[level];
                folder.parent_folder_uuid = level.checked_sub(1).map(|up| ids[up]);
                let children = ids.get(level + 1).copied().into_iter().collect();
                nodes.insert(ids[level], FolderNode { folder, children });
            }
            root_uuids.push(ids[0]);
        }
        let mut app = App::new();
        app.handle_msg(UiMsg::TreeLoaded {
            hierarchy: FolderHierarchy { nodes, root_uuids },
        });

        let (tx, _rx) = mpsc::unbounded_channel();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = UiState::default();
        let area = Rect::new(0, 0, 80, 24);
        // Draw, find the marker on the line showing `name`, and click it.
        let mut click_marker = |app: &mut App, name: &str, glyph: &str| {
            terminal
                .draw(|frame| render(frame, app, &mut state))
                .unwrap();
            assert!(state.tree_list.offset() > 0, "the tree should be scrolled");
            let (pane, _) = pane_areas(area, app.tree_percent());
            let buffer = terminal.backend().buffer();
            let (x, y) = (pane.y..pane.y + pane.height)
                .find_map(|y| {
                    let line: Vec<&str> = (pane.x..pane.x + pane.width)
                        .map(|x| buffer.cell((x, y)).unwrap().symbol())
                        .collect();
                    if !line.concat().contains(name) {
                        return None;
                    }
                    let x = line.iter().position(|symbol| *symbol == glyph)?;
                    Some((pane.x + x as u16, y))
                })
                .unwrap_or_else(|| panic!("no {glyph} drawn for {name}"));
            let click = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            };
            app.handle_mouse(click, area, &state, &tx);
        };
        let shows = |app: &App, name: &str| app.rows().iter().any(|row| row.name == name);

        app.handle_key(key(KeyCode::Char('G')), &mpsc::unbounded_channel().0);
        click_marker(&mut app, "root15", "+");
        assert!(shows(&app, "mid15"));
        click_marker(&mut app, "mid15", "+");
        assert!(shows(&app, "leaf15"));
        click_marker(&mut app, "mid15", "-");
        assert!(!shows(&app, "leaf15"));
        click_marker(&mut app, "root15", "-");
        assert!(!shows(&app, "mid15"));
        assert_eq!(app.rows().len(), 21);
    }

    #[test]
    fn pane_areas_gives_the_tree_its_percent() {
        let area = Rect::new(0, 0, 100, 24);
        // The default split: the tree takes 40 of the pane row's 100 columns.
        let (tree, assets) = pane_areas(area, 40);
        assert_eq!(tree.width, 40);
        assert_eq!(assets.width, 60);
        // The divider moves: 70/30, and the panes still share the same rows.
        let (tree, assets) = pane_areas(area, 70);
        assert_eq!(tree.width, 70);
        assert_eq!(assets.width, 30);
        assert_eq!(tree.y, assets.y);
        assert_eq!(tree.height, assets.height);
    }

    #[test]
    fn the_footer_offers_the_resize_and_asset_keys() {
        let app = App::new();
        let screen = screen_sized(&app, 160, 24);
        // The tree pane's footer hints at the divider's keys and at `d`/`m`,
        // which work from either pane.
        assert!(screen.contains("[ ] resize"));
        assert!(screen.contains("d details"));
        assert!(screen.contains("m similar"));
    }

    #[test]
    fn the_help_pane_lists_every_key_group() {
        let mut app = App::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('?')), &tx);

        let screen = screen_sized(&app, 160, 24);
        // The panel names itself and groups the keys by where they work.
        assert!(screen.contains("Keybindings"));
        assert!(screen.contains("Global"));
        assert!(screen.contains("Folder tree"));
        assert!(screen.contains("Asset grid"));
        assert!(screen.contains("Search results"));
        assert!(screen.contains("Environment picker"));
        assert!(screen.contains("Mouse"));
        // The keys that close it.
        assert!(screen.contains("? / Esc close"));
        // The footer line carries the help pane's hints, not the pane's (the
        // pane's own content above does mention switching panes, so the check
        // is on the footer line itself).
        let footer = screen.lines().last().unwrap_or_default();
        assert!(footer.contains("? / Esc close"));
        assert!(!footer.contains("switch pane"));
    }

    // ----- the environment picker -----

    #[test]
    fn the_picker_lists_the_environments() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();
            app.handle_key(key(KeyCode::Char('E')), &tx);

            let screen = screen_sized(&app, 100, 24);
            // The panel names itself and lists the configured environments, the
            // active one noted.
            assert!(screen.contains("Select environment"));
            assert!(screen.contains("alpha"));
            assert!(screen.contains("beta"));
            assert!(screen.contains("· active"));
            // The footer carries the picker's keys, not the pane's.
            let footer = screen.lines().last().unwrap_or_default();
            assert!(footer.contains("Enter select"));
            assert!(footer.contains("Esc close"));
        });
    }

    #[test]
    fn the_tenant_stage_says_loading_while_the_request_runs() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();
            app.handle_key(key(KeyCode::Char('E')), &tx);
            // Select the active environment (beta): the tenant stage opens with
            // a loading note while the listing is in flight.
            app.handle_key(key(KeyCode::Enter), &tx);

            let screen = screen_sized(&app, 100, 24);
            assert!(screen.contains("Select tenant"));
            assert!(screen.contains("beta"));
            assert!(screen.contains("Loading tenants"));
            let footer = screen.lines().last().unwrap_or_default();
            assert!(footer.contains("Enter switch"));
            assert!(footer.contains("Esc back"));
        });
    }

    // ----- the theme picker -----

    #[test]
    fn the_theme_picker_lists_the_built_in_themes() {
        with_temp_tui_config(|| {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();
            app.handle_key(key(KeyCode::Char('t')), &tx);

            let screen = screen_sized(&app, 100, 24);
            // The panel names itself and lists every built-in theme.
            assert!(screen.contains("Select theme"));
            assert!(screen.contains("default"));
            assert!(screen.contains("nord"));
            assert!(screen.contains("gruvbox"));
            assert!(screen.contains("tokyo-night"));
            // The footer carries the picker's keys, not the pane's.
            let footer = screen.lines().last().unwrap_or_default();
            assert!(footer.contains("Enter select"));
            assert!(footer.contains("Esc back"));
        });
    }

    #[test]
    fn the_status_and_border_colours_wear_the_theme_roles() {
        // A theme keeps every role and only changes the hues: the status and
        // border colours are the theme's roles, never a fixed colour.
        let theme = Theme::by_name("nord");
        // Status by meaning: finished wears the theme's success, in-flight its
        // warning, broken its danger, anything else its muted.
        assert_eq!(status_color(&theme, "finished"), theme.success);
        assert_eq!(status_color(&theme, "done"), theme.success);
        assert_eq!(status_color(&theme, "processing"), theme.warning);
        assert_eq!(status_color(&theme, "pending"), theme.warning);
        assert_eq!(status_color(&theme, "error"), theme.danger);
        assert_eq!(status_color(&theme, "failed"), theme.danger);
        assert_eq!(status_color(&theme, "missing"), theme.muted);
        // The focused pane wears the accent, the other fades back.
        assert_eq!(pane_border(true, &theme), Style::default().fg(theme.accent));
        assert_eq!(pane_border(false, &theme), Style::default().fg(theme.muted));
    }

    // ----- the file picker (upload) -----

    #[test]
    fn the_file_picker_lists_the_directory_and_keys() {
        with_temp_tui_config(|| {
            // A download directory with known contents: one subfolder and one
            // file. The picker lists the folder, then the file.
            let dir = std::env::temp_dir().join(format!("pcli2-tui-ui-picker-{}", Uuid::new_v4()));
            std::fs::create_dir_all(dir.join("inner")).expect("create the subfolder");
            std::fs::write(dir.join("alpha.stl"), b"alpha").expect("write alpha.stl");
            // Point the TUI's download directory at it.
            let config_dir = std::env::var("PCLI2_TUI_CONFIG_DIR").expect("the config dir");
            std::fs::write(
                std::path::Path::new(&config_dir).join("config.yml"),
                format!("download_dir: {}\n", dir.display()),
            )
            .expect("write the TUI config");

            let mut app = App::new();
            app.assets_folder = Some(Some(Uuid::new_v4()));
            let (tx, _rx) = mpsc::unbounded_channel();
            app.handle_key(key(KeyCode::Char('u')), &tx);

            let screen = screen_sized(&app, 100, 24);
            // The panel names itself and lists the directory's folders and files.
            assert!(screen.contains("Upload file"));
            assert!(screen.contains("inner"));
            assert!(screen.contains("alpha.stl"));
            // The footer carries the picker's keys, not the pane's.
            let footer = screen.lines().last().unwrap_or_default();
            assert!(footer.contains("open/upload"));
            assert!(footer.contains("cancel"));

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn the_file_picker_says_so_when_the_directory_cannot_be_read() {
        with_temp_tui_config(|| {
            // Point the download directory at a path that does not exist.
            let dir = std::env::temp_dir().join(format!("pcli2-tui-ui-gone-{}", Uuid::new_v4()));
            let config_dir = std::env::var("PCLI2_TUI_CONFIG_DIR").expect("the config dir");
            std::fs::write(
                std::path::Path::new(&config_dir).join("config.yml"),
                format!("download_dir: {}\n", dir.display()),
            )
            .expect("write the TUI config");

            let mut app = App::new();
            app.assets_folder = Some(Some(Uuid::new_v4()));
            let (tx, _rx) = mpsc::unbounded_channel();
            app.handle_key(key(KeyCode::Char('u')), &tx);

            // The picker still opens, but shows the failure in place of the list.
            assert!(app.file_picker_open());
            let screen = screen_sized(&app, 100, 24);
            assert!(screen.contains("Could not read"));
        });
    }

    #[test]
    fn the_sign_in_modal_names_the_environment_and_masks_the_secret() {
        let mut app = App::new();
        app.handle_msg(UiMsg::SignInRequired {
            reason: "no credentials".to_string(),
            env: "shared".to_string(),
        });
        let (tx, _rx) = mpsc::unbounded_channel();

        // Type the client id (shown in the clear) and advance to the secret.
        for ch in "myid".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        let screen = screen_sized(&app, 90, 24);
        assert!(screen.contains("Sign in to shared"));
        assert!(screen.contains("client id"));
        assert!(screen.contains("myid"));
        assert!(screen.contains("no credentials"));

        // Advance to the secret and type it: the mask replaces the text.
        app.handle_key(key(KeyCode::Enter), &tx);
        for ch in "s3cret".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        let screen = screen_sized(&app, 90, 24);
        assert!(screen.contains("client secret"));
        assert!(screen.contains('•'));
        // The secret never reaches the screen in the clear.
        assert!(!screen.contains("s3cret"));
        // The hints name the keys for this step.
        assert!(screen.contains("sign in"));
        assert!(screen.contains("esc back"));
        // The footer carries the modal's keys, not the panes'.
        let footer = screen.lines().last().unwrap_or_default();
        assert!(footer.contains("sign in"));
        assert!(footer.contains("back"));
    }

    #[test]
    fn the_sign_in_modal_floats_over_the_error_overlay() {
        let mut app = App::new();
        app.handle_msg(UiMsg::Error {
            operation: ErrorOperation::ListingAssets,
            message: "connection reset".to_string(),
        });
        let (tx, _rx) = mpsc::unbounded_channel();
        // `l` opens the sign-in modal over the error overlay.
        app.handle_key(key(KeyCode::Char('l')), &tx);

        let screen = screen_sized(&app, 90, 24);
        // The modal is on top; the overlay's hints are gone.
        assert!(screen.contains("Sign in"));
        assert!(!screen.contains("dismiss"));
    }
}
