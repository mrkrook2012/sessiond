//! Everything the TUI knows: which screen is up, the sessions, the visible terminal, and
//! the mode input is in. Shared between the UI thread and the background tasks behind one
//! mutex; see [`lock`].
//!
//! Input handling lives in `input.rs` and drawing in `ui/`; this file only holds the state
//! and the operations that keep it consistent.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::frontend::session_list::{reselect, sort_sessions};
use crate::frontend::terminal_widget::TerminalWidget;
use crate::frontend::worker::Command;
use crate::ids::{TerminalId, WindowId};
use crate::ipc::protocol::{SessionInfo, TerminalUpdate, WindowInfo};

/// How long an informational status message stays up.
const INFO_TTL: Duration = Duration::from_secs(5);
/// How long an error stays up. Longer: it is the only place errors are shown.
const ERROR_TTL: Duration = Duration::from_secs(15);

/// Locks the shared state. A panic on another thread while it held the lock does not
/// matter to us (the state is plain data, valid between statements), so a poisoned lock
/// is used as is instead of spreading the panic to every other thread.
pub fn lock(state: &Mutex<AppState>) -> MutexGuard<'_, AppState> {
    state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Which screen is currently visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    SessionList,
    Terminal,
}

/// What the next key press means. Anything but `Normal` takes the keyboard away from the
/// terminal, and is drawn as a popup or in the status bar.
#[derive(Debug)]
pub enum InputMode {
    Normal,
    /// Ctrl-b (the tmux-style prefix) was just pressed; the next key press is a command
    /// instead of terminal input.
    PrefixPending,
    /// Typing the name of a new session.
    NewSessionName(String),
    /// Asking before doing something that cannot be undone, like killing a session.
    Confirm(Confirm),
    /// The help popup; any key closes it.
    Help,
}

/// A question waiting for y/n, and what to do on yes.
#[derive(Debug)]
pub struct Confirm {
    pub prompt: String,
    pub on_yes: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    Info,
    /// A request is in flight ("Stopping service..."): stays up until its outcome
    /// replaces it.
    Pending,
    Error,
}

/// A message for the status line.
#[derive(Debug, Clone)]
pub struct Status {
    pub text: String,
    pub kind: StatusKind,
    pub since: Instant,
}

impl Status {
    /// False once the message has been up long enough.
    pub fn is_current(&self, now: Instant) -> bool {
        match self.kind {
            StatusKind::Info => now.duration_since(self.since) < INFO_TTL,
            StatusKind::Error => now.duration_since(self.since) < ERROR_TTL,
            StatusKind::Pending => true,
        }
    }
}

pub struct AppState {
    pub screen: Screen,
    /// Sorted, see `apply_session_list`.
    pub sessions: Vec<SessionInfo>,
    pub session_list_index: usize,
    pub current_session: Option<SessionInfo>,
    pub current_window_index: usize,
    /// The widget for the window on screen, tagged with its terminal so we know when to
    /// replace it (another window) rather than keep it. Scrollback position is lost when
    /// switching windows.
    pub terminal_widget: Option<(TerminalId, TerminalWidget)>,
    /// Lines to scroll the visible terminal back into its history; 0 follows the live
    /// screen. The daemon clamps it to the history there is (see `update_screen`).
    pub scrollback: u32,
    pub input_mode: InputMode,
    status: Option<Status>,
    pub should_quit: bool,
    /// Last (rows, cols) of the terminal pane we told the daemon about, so a burst of
    /// resize events is sent once. New terminal widgets start at this size.
    pub last_sent_size: (u16, u16),
    /// Started with `attach <name>`: the TUI shows only that session, and quits when it
    /// is detached from or closed instead of going back to the session list.
    pub attached: bool,
    /// Where "export session to file" writes: the directory the TUI was started in.
    pub export_dir: PathBuf,
    /// The directory new sessions start in.
    pub new_session_dir: String,
}

impl AppState {
    pub fn new(pane_size: (u16, u16), attached: bool, export_dir: PathBuf) -> Self {
        Self {
            // Attached: straight to the (still loading) session, never the list.
            screen: if attached { Screen::Terminal } else { Screen::SessionList },
            sessions: Vec::new(),
            session_list_index: 0,
            current_session: None,
            current_window_index: 0,
            terminal_widget: None,
            scrollback: 0,
            input_mode: InputMode::Normal,
            status: None,
            should_quit: false,
            last_sent_size: pane_size,
            attached,
            export_dir,
            new_session_dir: std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_owned()),
        }
    }

    // ----- status line -----

    pub fn info(&mut self, text: impl Into<String>) {
        self.set_status(text.into(), StatusKind::Info);
    }

    pub fn pending(&mut self, text: impl Into<String>) {
        self.set_status(text.into(), StatusKind::Pending);
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.set_status(text.into(), StatusKind::Error);
    }

    fn set_status(&mut self, text: String, kind: StatusKind) {
        self.status = Some(Status { text, kind, since: Instant::now() });
    }

    /// The message to show at `now`, if there is one that has not expired.
    pub fn status(&self, now: Instant) -> Option<&Status> {
        self.status.as_ref().filter(|status| status.is_current(now))
    }

    // ----- lookups -----

    pub fn current_window(&self) -> Option<&WindowInfo> {
        self.current_session
            .as_ref()?
            .windows_info
            .get(self.current_window_index)
    }

    pub fn window_count(&self) -> usize {
        self.current_session
            .as_ref()
            .map_or(0, |session| session.windows_info.len())
    }

    pub fn current_terminal_id(&self) -> Option<TerminalId> {
        self.terminal_widget.as_ref().map(|(id, _)| *id)
    }

    pub fn current_widget(&self) -> Option<&TerminalWidget> {
        self.terminal_widget.as_ref().map(|(_, widget)| widget)
    }

    pub fn selected_session(&self) -> Option<&SessionInfo> {
        self.sessions.get(self.session_list_index)
    }

    /// True if the visible terminal has a history to scroll through. Full-screen programs
    /// (btop, vim, less) are on the alternate screen, which has none.
    pub fn can_scroll(&self) -> bool {
        self.current_widget().is_some_and(|widget| !widget.alternate_screen())
    }

    /// True if the visible terminal's program asked for application cursor keys.
    pub fn application_cursor(&self) -> bool {
        self.current_widget().is_some_and(TerminalWidget::application_cursor)
    }

    /// True if the visible terminal's program wants pastes marked as such.
    pub fn bracketed_paste(&self) -> bool {
        self.current_widget().is_some_and(TerminalWidget::bracketed_paste)
    }

    /// The visible terminal's pane height minus one, for page-wise scrolling.
    pub fn page(&self) -> i64 {
        i64::from(self.last_sent_size.0.saturating_sub(1).max(1))
    }

    // ----- changes -----

    /// Re-points `terminal_widget` at whatever window is now current (or clears it if
    /// there is none), creating a fresh widget if the terminal changed. Call after
    /// anything that can change which window is displayed.
    ///
    /// The terminal poller reads `current_terminal_id()` to decide which terminal to ask
    /// for, so this is also what steers it.
    pub fn sync_terminal(&mut self) {
        let terminal_id = self.current_window().map(|w| w.terminal_id);
        let (rows, cols) = self.last_sent_size;
        match terminal_id {
            Some(id) if self.current_terminal_id() == Some(id) => {}
            Some(id) => {
                self.terminal_widget = Some((id, TerminalWidget::new(rows, cols)));
                // Another terminal: start at its live screen.
                self.scrollback = 0;
            }
            None => {
                self.terminal_widget = None;
                self.scrollback = 0;
            }
        }
    }

    /// Shows a screen from the poller. `requested` is the scrollback it was asked for.
    pub fn update_screen(&mut self, update: &TerminalUpdate, requested: u32) {
        let Some((id, widget)) = &mut self.terminal_widget else {
            return;
        };
        // The visible terminal changed while the request was in flight.
        if *id != update.terminal_id {
            return;
        }
        widget.update_screen(update);
        // Scrolled past the top of the history: stay at the top, so scrolling down
        // responds immediately. Only if the user has not scrolled again meanwhile.
        if update.scrollback < requested && self.scrollback == requested {
            self.scrollback = update.scrollback;
        }
    }

    /// Scrolls the visible terminal's history by `lines` (positive = back in time).
    pub fn scroll_by(&mut self, lines: i64) {
        self.scrollback = (i64::from(self.scrollback) + lines).clamp(0, i64::from(u32::MAX)) as u32;
    }

    /// Makes the window at `index` of the current session the visible one. Returns its id
    /// if that changed anything, for telling the daemon.
    pub fn select_window(&mut self, index: usize) -> Option<WindowId> {
        let window_id = self.current_session.as_ref()?.windows_info.get(index)?.window_id;
        self.current_window_index = index;
        // We know the window's terminal locally, so swap the widget over immediately
        // rather than waiting for a round trip; the poller then asks for its screen.
        self.sync_terminal();
        Some(window_id)
    }

    /// Makes the window with this id the current one, if it is in the current session.
    pub fn focus_window(&mut self, window_id: WindowId) {
        let index = self
            .current_session
            .as_ref()
            .and_then(|s| s.windows_info.iter().position(|w| w.window_id == window_id));
        if let Some(index) = index {
            self.select_window(index);
        }
    }

    /// Applies an authoritative `SessionInfo` for the session being viewed (reply to
    /// open_session / create_window / kill_window), and shows it.
    pub fn apply_session_info(&mut self, session_info: SessionInfo) {
        let len = session_info.windows_info.len();
        self.current_session = Some(session_info);
        self.current_window_index = self.current_window_index.min(len.saturating_sub(1));
        self.screen = Screen::Terminal;
        self.sync_terminal();
    }

    /// Applies a fresh session list (reply to list_sessions / create_session /
    /// kill_session / exit_session), and refreshes the session being viewed from it. If
    /// that one is gone, or has no windows left, there is nothing to show: back to the
    /// list (or out of the TUI when attached).
    ///
    /// The list is kept sorted, and the cursor stays on the session it was on, so a
    /// refresh never moves it onto another session.
    pub fn apply_session_list(&mut self, mut sessions: Vec<SessionInfo>) {
        let refreshed_current = self.current_session.as_ref().and_then(|current| {
            sessions.iter().find(|listed| listed.id == current.id).cloned()
        });

        let selected = self.selected_session().map(|session| session.id);
        sort_sessions(&mut sessions);
        self.session_list_index = reselect(&sessions, selected, self.session_list_index);
        self.sessions = sessions;

        match refreshed_current {
            Some(session) if !session.windows_info.is_empty() => {
                self.current_window_index =
                    self.current_window_index.min(session.windows_info.len() - 1);
                self.current_session = Some(session);
                self.sync_terminal();
            }
            _ if self.current_session.is_some() => {
                self.leave_session();
                self.info("Session closed");
                if self.attached {
                    self.should_quit = true;
                }
            }
            _ => {}
        }
    }

    /// Back to the session list, showing no terminal.
    pub fn leave_session(&mut self) {
        self.current_session = None;
        self.current_window_index = 0;
        self.screen = Screen::SessionList;
        // A question about the session we just left no longer applies.
        if matches!(self.input_mode, InputMode::Confirm(_) | InputMode::PrefixPending) {
            self.input_mode = InputMode::Normal;
        }
        self.sync_terminal();
    }
}
