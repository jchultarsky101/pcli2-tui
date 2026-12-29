//! pcli2-tui — a terminal UI for browsing Physna folders and assets.
//!
//! The UI runs a synchronous event loop on the main thread. All network work
//! happens in a background task (the API worker) that owns the PCLI2 client; the
//! two communicate over unbounded channels so the UI never blocks on I/O.

mod api;
mod app;
mod theme;
mod ui;

use std::io::{self, Stdout};
use std::time::Duration;

use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind},
    execute,
    terminal::{
        EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode, size,
    },
};
use ratatui::{Terminal, backend::CrosstermBackend, layout::Rect};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use api::{ApiCommand, UiMsg, api_worker};
use app::App;

/// The line `--version` answers with, or `None` if no version flag is present.
///
/// The release installers test the binary with `--version` (the Homebrew
/// formula runs it), and it is the quickest way to check an install. It is
/// answered before the terminal is touched, so it works from any context.
fn version_arg(mut args: impl Iterator<Item = String>) -> Option<String> {
    args.any(|arg| arg == "--version" || arg == "-V")
        .then(|| format!("pcli2-tui {}", env!("CARGO_PKG_VERSION")))
}

fn main() {
    // `--version` answers before anything else — see `version_arg`.
    if let Some(line) = version_arg(std::env::args()) {
        println!("{line}");
        return;
    }

    // Restore the terminal if we panic, so a crash does not leave the shell in
    // raw mode on the alternate screen.
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), DisableMouseCapture, LeaveAlternateScreen);
        original_hook(info);
    }));

    if let Err(error) = run() {
        eprintln!("pcli2-tui error: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    // The API worker lives on a tokio runtime; the UI loop below is synchronous.
    let runtime = Runtime::new()?;
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<ApiCommand>();
    let (result_tx, mut result_rx) = mpsc::unbounded_channel::<UiMsg>();
    runtime.spawn(api_worker(cmd_rx, result_tx));

    // Terminal setup.
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;

    let mut app = App::new();
    let outcome = event_loop(&mut terminal, &mut app, &cmd_tx, &mut result_rx);

    // Terminal teardown, reached on both success and error.
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    outcome
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    cmd_tx: &mpsc::UnboundedSender<ApiCommand>,
    result_rx: &mut mpsc::UnboundedReceiver<UiMsg>,
) -> Result<(), Box<dyn std::error::Error>> {
    // The lists' scroll/selection state, kept across frames so a mouse click
    // can be mapped back to the row it landed on.
    let mut ui_state = ui::UiState::default();
    loop {
        // Keep a PageUp/PageDown jump about one screenful of the tree pane.
        if let Ok((_, height)) = size() {
            app.set_page_size(ui::page_size(height));
        }

        // Advance the activity spinner so the dots keep moving while a request
        // is in flight (the loop redraws every ~50 ms regardless).
        app.tick_spinner();

        terminal.draw(|frame| ui::render(frame, app, &mut ui_state))?;

        // Fold in any API results that arrived since the last frame. A result
        // can ask for a follow-up command (an upload refreshes the folder it
        // landed in); send it straight back to the worker.
        while let Ok(msg) = result_rx.try_recv() {
            if let Some(cmd) = app.handle_msg(msg) {
                let _ = cmd_tx.send(cmd);
            }
        }

        if app.should_quit {
            return Ok(());
        }

        // Wait for a key or mouse event. The short timeout keeps the UI
        // responsive to API results while idle; redraws happen every iteration
        // regardless.
        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                // Windows reports both press and release; only act on presses.
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if app.handle_key(key, cmd_tx) {
                        return Ok(());
                    }
                }
                Event::Mouse(mouse) => {
                    if let Ok((width, height)) = size() {
                        app.handle_mouse(mouse, Rect::new(0, 0, width, height), &ui_state, cmd_tx);
                    }
                }
                _ => {}
            }
        }
    }
}

/// Test-only helpers shared by the `app` and `ui` test modules.
#[cfg(test)]
pub(crate) mod test_support {
    use uuid::Uuid;

    /// The picker's fixture configuration: two environments, `beta` active and
    /// each remembering a tenant. The environments are read in name order, so
    /// the picker lists `alpha`, `beta` with the cursor starting on `beta`.
    pub(crate) const PICKER_CONFIG: &str = r#"active_environment: beta
active_tenant_uuid: bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb
environments:
  alpha:
    api_base_url: https://alpha-api.example/v3
    ui_base_url: https://alpha.example
    auth_base_url: https://alpha.auth.example/token
    active_tenant_uuid: aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa
  beta:
    api_base_url: https://beta-api.example/v3
    ui_base_url: https://beta.example
    auth_base_url: https://beta.auth.example/token
    active_tenant_uuid: bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb
"#;

    /// Runs `body` with `PCLI2_CONFIG_DIR` pointed at a temporary directory
    /// holding `config_yml`, so a test's configuration reads are hermetic.
    ///
    /// The variable is process-global and the test modules run in one process,
    /// so a single mutex here serialises every user of it: only one
    /// `with_temp_config` runs at a time, and the variable is only set while
    /// that one holds the lock. A poisoned lock (an earlier test paniced) is
    /// recovered from rather than failing this one for it.
    pub(crate) fn with_temp_config(config_yml: &str, body: impl FnOnce()) {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = std::env::temp_dir().join(format!("pcli2-tui-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create the temp config dir");
        std::fs::write(path.join("config.yml"), config_yml).expect("write the temp config");
        // SAFETY: the lock above serialises every writer of this variable.
        unsafe { std::env::set_var("PCLI2_CONFIG_DIR", &path) };
        body();
        // SAFETY: the lock is still held.
        unsafe { std::env::remove_var("PCLI2_CONFIG_DIR") };
        let _ = std::fs::remove_dir_all(&path);
    }

    /// Runs `body` with `PCLI2_TUI_CONFIG_DIR` pointed at a temporary
    /// directory, so a test's reads and writes of the TUI's own config (the
    /// chosen theme) are hermetic.
    ///
    /// The variable is process-global, so — as with [`with_temp_config`] — a
    /// mutex serialises every user of it: only one runs at a time, and the
    /// variable is only set while that one holds the lock. It is a separate
    /// lock from [`with_temp_config`]'s because the two set different
    /// variables and never race each other.
    pub(crate) fn with_temp_tui_config(body: impl FnOnce()) {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = std::env::temp_dir().join(format!("pcli2-tui-tui-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create the temp TUI config dir");
        // SAFETY: the lock above serialises every writer of this variable.
        unsafe { std::env::set_var("PCLI2_TUI_CONFIG_DIR", &path) };
        body();
        // SAFETY: the lock is still held.
        unsafe { std::env::remove_var("PCLI2_TUI_CONFIG_DIR") };
        let _ = std::fs::remove_dir_all(&path);
    }
}

#[cfg(test)]
mod tests {
    use super::version_arg;

    #[test]
    fn the_version_flag_answers_without_a_terminal() {
        let expected = Some(format!("pcli2-tui {}", env!("CARGO_PKG_VERSION")));
        assert_eq!(
            version_arg(["pcli2-tui", "--version"].into_iter().map(String::from)),
            expected
        );
        assert_eq!(
            version_arg(["pcli2-tui", "-V"].into_iter().map(String::from)),
            expected
        );
        // Without a version flag the TUI starts as usual.
        assert_eq!(
            version_arg(["pcli2-tui"].into_iter().map(String::from)),
            None
        );
    }
}
