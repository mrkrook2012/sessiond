//! The TUI's entry point: sets up the terminal, starts the background tasks, and runs the
//! draw/input loop until the user quits.

use std::io::stdout;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use color_eyre::eyre::Result;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::cursor::Show;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::layout::Rect;
use tokio::sync::mpsc;

use crate::frontend::state::{AppState, lock};
use crate::frontend::ui;
use crate::frontend::worker::{Command, run_list_refresher, run_terminal_poller, run_worker};
use crate::ids::SessionId;
use crate::ipc::client::DaemonClient;

/// Size used only if the real terminal size cannot be read at startup.
const FALLBACK_SIZE: (u16, u16) = (24, 80);
/// How long the UI waits for input before drawing again, so screens from the poller show
/// up. About 60 frames a second.
const FRAME: Duration = Duration::from_millis(16);

/// Runs the TUI. Must be called from within a tokio runtime; the blocking input loop runs
/// on `spawn_blocking`, so it never stalls the runtime's workers.
///
/// With `attach`, the TUI opens that session right away and quits when the user detaches
/// or the session closes, like `tmux attach`. Without it, it starts on the session list.
pub async fn run_frontend(attach: Option<SessionId>) -> Result<()> {
    // Everything that can fail with a plain error message happens before the terminal is
    // switched to raw mode, so the message prints normally.
    let export_dir = std::env::current_dir()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    tracing::info!(target: crate::logging::STARTUP, version = crate::VERSION, "Starting frontend");

    // The real pane size, before we say Start, so the daemon sizes the first PTY right
    // instead of resizing it a frame later.
    let pane_size = terminal
        .size()
        .map(|size| ui::terminal_pane_size(Rect::new(0, 0, size.width, size.height)))
        .unwrap_or(FALLBACK_SIZE);
    let pane_size = (pane_size.0.max(1), pane_size.1.max(1));

    let client = DaemonClient::connect().await?;
    client.start(pane_size.0, pane_size.1).await?;
    let client = Arc::new(client);
    tracing::info!("Connected to daemon");

    let guard = TerminalGuard::enter()?;
    terminal.clear()?;

    let state = Arc::new(Mutex::new(AppState::new(pane_size, attach.is_some(), export_dir)));
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<Command>();
    if let Some(id) = attach {
        // Queued first, so it is the first thing the worker does.
        let _ = cmd_tx.send(Command::OpenSession { id });
    }

    tokio::spawn(run_worker(client.clone(), state.clone(), cmd_rx));
    tokio::spawn(run_terminal_poller(client.clone(), state.clone()));
    // The first tick fires immediately, which also loads the list on start.
    tokio::spawn(run_list_refresher(state.clone(), cmd_tx.clone()));

    let ui_state = state.clone();
    let ui_result = tokio::task::spawn_blocking(move || -> Result<()> {
        loop {
            {
                let st = lock(&ui_state);
                if st.should_quit {
                    return Ok(());
                }
                if let Err(e) = terminal.draw(|frame| ui::draw(frame, &st)) {
                    tracing::error!("Drawing failed: {e}");
                }
            }

            if event::poll(FRAME)? {
                let event = event::read()?;
                let commands = lock(&ui_state).handle_event(event);
                for command in commands {
                    let _ = cmd_tx.send(command);
                }
            }
        }
    })
    .await;

    // Restore the terminal before anything else can print.
    drop(guard);
    lock(&state).should_quit = true;

    // The worker may not have got to a queued ExitSession before the UI quit; tell the
    // daemon directly that nobody is looking at the session any more.
    if attach.is_some()
        && let Err(e) = client.exit_session().await
    {
        tracing::warn!("Failed to leave the session: {e:#}");
    }
    ui_result??;
    Ok(())
}

/// Raw mode, the alternate screen, mouse capture and bracketed paste, for as long as it
/// lives. Dropping it (also when unwinding) puts the terminal back; a panic hook does the
/// same before the panic message prints, so the message is readable.
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        // From here on, a failure must undo what was done: the guard's drop does.
        let guard = TerminalGuard;
        // Mouse capture delivers wheel events (for scrolling the history) instead of the
        // outer terminal scrolling its own buffer. Bracketed paste delivers a paste as one
        // event instead of a key press per character.
        execute!(stdout(), EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste)?;

        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal();
            previous_hook(info);
        }));
        Ok(guard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
        // The default hook again, now that there is no TUI to clean up after.
        let _ = std::panic::take_hook();
    }
}

/// Puts the terminal back the way the shell expects it. Safe to call more than once.
fn restore_terminal() {
    let _ = disable_raw_mode();
    let _ = execute!(stdout(), DisableBracketedPaste, DisableMouseCapture, Show, LeaveAlternateScreen);
}
