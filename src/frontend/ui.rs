//! Drawing. Every function here only reads the state; changes happen in `input.rs` and
//! the background tasks in `worker.rs`.

mod help;
mod popup;
mod session_list;
mod terminal_screen;
mod theme;
mod widgets;

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};

use crate::frontend::state::{AppState, InputMode, Screen};

/// Draws the whole TUI.
pub fn draw(frame: &mut Frame, st: &AppState) {
    let area = frame.area();
    let now = Instant::now();
    match st.screen {
        Screen::SessionList => session_list::draw(frame, area, st, now),
        Screen::Terminal => terminal_screen::draw(frame, area, st, now),
    }

    // Popups go over either screen.
    match &st.input_mode {
        InputMode::NewSessionName(name) => popup::new_session_name(frame, area, name, &st.new_session_dir),
        InputMode::Confirm(confirm) => popup::confirm(frame, area, &confirm.prompt),
        InputMode::Help => help::draw(frame, area, st.screen),
        InputMode::Normal | InputMode::PrefixPending => {}
    }
}

/// The terminal screen: a one-line tab bar, the terminal, and a one-line status bar. Kept
/// to two lines of chrome so the programs in the terminal get as much room as possible.
fn terminal_layout(area: Rect) -> [Rect; 3] {
    Layout::vertical([Constraint::Length(1), Constraint::Min(1), Constraint::Length(1)]).areas(area)
}

/// The size (rows, cols) the terminal pane gets in a TUI of `area`, which is the size the
/// daemon should give its PTYs.
pub fn terminal_pane_size(area: Rect) -> (u16, u16) {
    let [_, pane, _] = terminal_layout(area);
    (pane.height, pane.width)
}
