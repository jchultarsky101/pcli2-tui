//! Rendering: a header, a breadcrumb line, a folder-tree pane on the left, an
//! asset pane on the right, and a keybinding footer.
//!
//! The visual language is deliberately calm (the way `mirador` is): one accent
//! for the focused pane and the folder you are in, muted grey for chrome that
//! is not the point (guide lines, separators, the unfocused pane), and colour
//! reserved for meaning — asset processing status.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, Borders, Cell, List, ListItem, ListState, Paragraph, Row, Scrollbar,
        ScrollbarOrientation, ScrollbarState, Table, TableState,
    },
};

use crate::app::{App, Focus, SortColumn};

/// The focused pane's border and the folder you are in.
const ACCENT: Color = Color::Cyan;
/// Chrome that is not the point: tree guide lines, breadcrumb separators, the
/// unfocused pane's border.
const MUTED: Color = Color::DarkGray;

/// Widths of the asset grid's fixed columns. The Name column takes whatever is
/// left over, so the grid degrades gracefully on wide terminals.
const TYPE_WIDTH: u16 = 6;
const SIZE_WIDTH: u16 = 9;
const STATUS_WIDTH: u16 = 11;
const DATE_WIDTH: u16 = 11;

/// How many tree rows fit on screen for a terminal `height` rows tall: the
/// header, breadcrumb and footer plus the pane's top and bottom borders. The
/// event loop uses this to size the PageUp/PageDown jump.
pub fn page_size(terminal_height: u16) -> usize {
    terminal_height.saturating_sub(5) as usize
}

pub fn render(frame: &mut Frame, app: &App) {
    let areas = Layout::vertical([
        Constraint::Length(1), // header
        Constraint::Length(1), // breadcrumb
        Constraint::Min(3),    // main panes
        Constraint::Length(1), // footer
    ])
    .split(frame.area());

    render_header(frame, app, areas[0]);
    render_breadcrumb(frame, app, areas[1]);

    let panes = Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)])
        .split(areas[2]);

    render_tree(frame, app, panes[0]);
    render_assets(frame, app, panes[1]);
    render_footer(frame, app, areas[3]);
}

fn render_header(frame: &mut Frame, app: &App, area: Rect) {
    let mut spans = vec![Span::styled(
        " pcli2-tui ",
        Style::default().add_modifier(Modifier::BOLD),
    )];

    if let Some(env) = app.env() {
        spans.push(Span::styled(
            format!("[{env}] "),
            Style::default().fg(Color::Cyan),
        ));
    }
    if let Some(tenant) = app.tenant_name() {
        spans.push(Span::raw(format!("tenant: {tenant}   ")));
    }

    if let Some(error) = app.error() {
        spans.push(Span::styled(
            format!("✗ {error}"),
            Style::default().fg(Color::Red),
        ));
    } else {
        spans.push(Span::styled(
            app.status().to_string(),
            Style::default().fg(MUTED),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The "you are here" line: the tenant root followed by the path of the folder
/// under the tree cursor. When the path outgrows the line, the left-hand part
/// scrolls off behind an ellipsis — the tail (where you are) always stays.
fn render_breadcrumb(frame: &mut Frame, app: &App, area: Rect) {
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
        prefix.push(Span::styled("… ", Style::default().fg(MUTED)));
    }

    let mut spans = prefix;
    for (index, name) in names.iter().enumerate().skip(start) {
        if index > start {
            spans.push(Span::styled(SEPARATOR, Style::default().fg(MUTED)));
        }
        let style = if index + 1 == names.len() {
            // The folder you are on: full brightness.
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
        } else if index == 0 {
            Style::default().fg(MUTED)
        } else {
            Style::default()
        };
        spans.push(Span::styled(name.clone(), style));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_tree(frame: &mut Frame, app: &App, area: Rect) {
    let focused = app.focus() == Focus::Tree;
    let block = Block::default()
        .title(tree_title(app))
        .borders(Borders::ALL)
        .border_style(pane_border(focused));

    if app.loading() && app.rows().is_empty() {
        frame.render_widget(
            Paragraph::new("  Loading folder tree...").block(block),
            area,
        );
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
                spans.push(Span::styled(prefix, Style::default().fg(MUTED)));
            }

            let indicator = match (row.has_children, row.expanded) {
                (true, true) => "▾ ",
                (true, false) => "▸ ",
                (false, _) => "  ",
            };
            spans.push(Span::raw(indicator));

            // The folder whose assets are shown stands out from the cursor.
            if row.uuid.is_some() && row.uuid == active {
                spans.push(Span::styled(
                    row.name.clone(),
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ));
            } else {
                spans.push(Span::raw(row.name.clone()));
            }

            ListItem::new(Line::from(spans))
        })
        .collect();

    let mut state = ListState::default();
    if !items.is_empty() {
        state.select(Some(app.cursor().min(items.len() - 1)));
    }

    let list = List::new(items).highlight_style(Style::default().add_modifier(Modifier::REVERSED));
    frame.render_stateful_widget(list, list_area, &mut state);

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

fn render_assets(frame: &mut Frame, app: &App, area: Rect) {
    let focused = app.focus() == Focus::Assets;
    let total = app.assets().len();
    let mut title = format!(" Assets: {} ", app.active_folder_path());
    if total > 0 {
        title = format!(
            " Assets: {}  {} / {} ",
            app.active_folder_path(),
            app.asset_cursor() + 1,
            total
        );
    }
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(pane_border(focused));

    if app.assets_loading() {
        frame.render_widget(Paragraph::new("  Loading assets...").block(block), area);
        return;
    }
    if app.assets().is_empty() {
        frame.render_widget(Paragraph::new("  (no assets)").block(block), area);
        return;
    }

    let inner = block.inner(area);
    // The header row takes one line, so the body overflows the pane once there
    // are more rows than the pane has left after the header.
    let body_height = inner.height.saturating_sub(1) as usize;
    let scrollable = total > body_height;
    let table_area = if scrollable {
        Rect {
            width: inner.width.saturating_sub(1),
            ..inner
        }
    } else {
        inner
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
        let style = if active { style.fg(ACCENT) } else { style };
        Cell::new(Span::styled(label, style))
    }));

    let rows: Vec<Row> = app
        .assets()
        .iter()
        .map(|asset| {
            // Name cell: the assembly icon, then the name.
            let mut name_spans = vec![];
            if asset.is_assembly {
                name_spans.push(Span::styled("⚙ ", Style::default().fg(Color::Magenta)));
            }
            name_spans.push(Span::raw(asset.name.clone()));

            Row::new(vec![
                Cell::new(Line::from(name_spans)),
                Cell::new(asset.extension.clone().unwrap_or_default()),
                Cell::new(Span::styled(
                    right_align(&format_size(asset.file_size), SIZE_WIDTH as usize),
                    Style::default().fg(MUTED),
                )),
                Cell::new(Span::styled(
                    asset.status.clone(),
                    Style::default().fg(status_color(&asset.status)),
                )),
                Cell::new(format_date(asset.created_at.as_deref())),
                Cell::new(format_date(asset.updated_at.as_deref())),
            ])
        })
        .collect();

    let widths = [
        Constraint::Min(10), // Name: whatever is left
        Constraint::Length(TYPE_WIDTH),
        Constraint::Length(SIZE_WIDTH),
        Constraint::Length(STATUS_WIDTH),
        Constraint::Length(DATE_WIDTH),
        Constraint::Length(DATE_WIDTH),
    ];

    let mut state = TableState::default();
    if !rows.is_empty() {
        state.select(Some(app.asset_cursor().min(rows.len() - 1)));
    }

    let table = Table::new(rows, widths)
        .header(header)
        .row_highlight_style(Style::default().add_modifier(Modifier::REVERSED));
    frame.render_stateful_widget(table, table_area, &mut state);

    if scrollable {
        let bar_area = Rect {
            x: inner.x + inner.width.saturating_sub(1),
            width: 1.min(inner.width),
            ..inner
        };
        let mut scroll_state = ScrollbarState::new(total).position(app.asset_cursor());
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight),
            bar_area,
            &mut scroll_state,
        );
    }
}

fn render_footer(frame: &mut Frame, app: &App, area: Rect) {
    let hints = match app.focus() {
        Focus::Tree => {
            "j/k move · PgUp/PgDn page · l/Enter open · h collapse · Tab assets · r refresh · q quit"
        }
        Focus::Assets => {
            "j/k move · s sort · S reverse · PgUp/PgDn page · Tab folders · r refresh · q quit"
        }
    };
    frame.render_widget(Paragraph::new(format!(" {hints} ")), area);
}

/// The focused pane wears the accent; the other one fades back (the way
/// mirador keeps exactly one thing at full brightness).
fn pane_border(focused: bool) -> Style {
    if focused {
        Style::default().fg(ACCENT)
    } else {
        Style::default().fg(MUTED)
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
/// finished is green, in-flight is yellow, broken is red, anything else (the
/// API's raw "missing", unknown futures) stays quiet grey.
fn status_color(status: &str) -> Color {
    let status = status.to_lowercase();
    if status.contains("finish")
        || status.contains("done")
        || status.contains("complete")
        || status.contains("ready")
        || status.contains("success")
    {
        Color::Green
    } else if status.contains("error") || status.contains("fail") {
        Color::Red
    } else if status.contains("process")
        || status.contains("pending")
        || status.contains("wait")
        || status.contains("queue")
        || status.contains("upload")
    {
        Color::Yellow
    } else {
        MUTED
    }
}

/// Format a byte count for display (e.g. `1.4 MB`).
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}

/// The Size column's cell: a formatted byte count, or blank when the API did
/// not report one (common on the demo tenant).
fn format_size(bytes: Option<u64>) -> String {
    bytes.map(human_size).unwrap_or_default()
}

/// The Created/Updated columns show the date part of an ISO 8601 timestamp
/// (`"2026-05-10"`), which is what fits a grid column and still reads
/// chronologically. Blank when the asset has no timestamp.
fn format_date(iso: Option<&str>) -> String {
    iso.map(|stamp| stamp.split('T').next().unwrap_or(stamp).to_string())
        .unwrap_or_default()
}

/// Right-align `text` in `width` columns (for the numeric Size column), so the
/// numbers line up on their least-significant digit.
fn right_align(text: &str, width: usize) -> String {
    let len = text.chars().count();
    if len >= width {
        text.to_string()
    } else {
        format!("{}{}", " ".repeat(width - len), text)
    }
}
