//! Rendering: a header, a folder-tree pane on the left, an asset pane on the
//! right, and a keybinding footer.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph},
};

use crate::app::{App, Focus};

pub fn render(frame: &mut Frame, app: &App) {
    let areas = Layout::vertical([
        Constraint::Length(1), // header
        Constraint::Min(3),    // main panes
        Constraint::Length(1), // footer
    ])
    .split(frame.area());

    render_header(frame, app, areas[0]);

    let panes = Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)])
        .split(areas[1]);

    render_tree(frame, app, panes[0]);
    render_assets(frame, app, panes[1]);
    render_footer(frame, app, areas[2]);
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
            Style::default().fg(Color::DarkGray),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_tree(frame: &mut Frame, app: &App, area: Rect) {
    let border = if app.focus() == Focus::Tree {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default()
    };
    let block = Block::default()
        .title(" Folders ")
        .borders(Borders::ALL)
        .border_style(border);

    if app.loading() && app.rows().is_empty() {
        frame.render_widget(
            Paragraph::new("  Loading folder tree...").block(block),
            area,
        );
        return;
    }

    let items: Vec<ListItem> = app
        .rows()
        .iter()
        .map(|row| {
            let indent = "  ".repeat(row.depth);
            let indicator = match (row.uuid, row.has_children, row.expanded) {
                (None, _, _) => "",
                (Some(_), true, true) => "▾ ",
                (Some(_), true, false) => "▸ ",
                (Some(_), false, _) => "  ",
            };
            ListItem::new(format!("{indent}{indicator}{}", row.name))
        })
        .collect();

    let mut state = ListState::default();
    if !items.is_empty() {
        state.select(Some(app.cursor().min(items.len() - 1)));
    }

    let list = List::new(items)
        .block(block)
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
    frame.render_stateful_widget(list, area, &mut state);
}

fn render_assets(frame: &mut Frame, app: &App, area: Rect) {
    let border = if app.focus() == Focus::Assets {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default()
    };
    let block = Block::default()
        .title(format!(" Assets: {} ", app.active_folder_path()))
        .borders(Borders::ALL)
        .border_style(border);

    if app.assets_loading() {
        frame.render_widget(Paragraph::new("  Loading assets...").block(block), area);
        return;
    }
    if app.assets().is_empty() {
        frame.render_widget(Paragraph::new("  (no assets)").block(block), area);
        return;
    }

    let items: Vec<ListItem> = app
        .assets()
        .iter()
        .map(|asset| {
            let mut spans = vec![];
            if asset.is_assembly {
                spans.push(Span::styled("⚙ ", Style::default().fg(Color::Magenta)));
            }
            spans.push(Span::raw(asset.name.clone()));
            if let Some(size) = asset.file_size {
                spans.push(Span::styled(
                    format!(" ({})", human_size(size)),
                    Style::default().fg(Color::DarkGray),
                ));
            }
            spans.push(Span::styled(
                format!("  {}", asset.status),
                Style::default().fg(Color::Green),
            ));
            ListItem::new(Line::from(spans))
        })
        .collect();

    let mut state = ListState::default();
    if !items.is_empty() {
        state.select(Some(app.asset_cursor().min(items.len() - 1)));
    }

    let list = List::new(items)
        .block(block)
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
    frame.render_stateful_widget(list, area, &mut state);
}

fn render_footer(frame: &mut Frame, app: &App, area: Rect) {
    let hints = match app.focus() {
        Focus::Tree => "j/k move · l/Enter open · h collapse · Tab assets · r refresh · q quit",
        Focus::Assets => "j/k move · Tab folders · r refresh · q quit",
    };
    frame.render_widget(Paragraph::new(format!(" {hints} ")), area);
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
