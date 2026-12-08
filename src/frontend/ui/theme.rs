//! The TUI's colours and text styles, in one place. Only the 16 basic colours are used, so
//! the TUI follows the user's terminal colour scheme.

use ratatui::style::{Color, Modifier, Style};

/// The colour of the things that matter most: keys, the selected window, the session name.
pub const ACCENT: Color = Color::Cyan;

/// Bars at the top and bottom of the terminal screen.
pub fn bar() -> Style {
    Style::default().bg(Color::DarkGray).fg(Color::White)
}

/// A key in a keybind hint.
pub fn key() -> Style {
    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
}

/// Secondary text: hints, counts, placeholders.
pub fn dim() -> Style {
    Style::default().fg(Color::DarkGray)
}

pub fn title() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}

/// The highlighted row of a list.
pub fn selected() -> Style {
    Style::default().bg(Color::DarkGray).add_modifier(Modifier::BOLD)
}

pub fn info() -> Style {
    Style::default().fg(Color::Green)
}

pub fn pending() -> Style {
    Style::default().fg(Color::Yellow)
}

pub fn error() -> Style {
    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
}

pub fn warning() -> Style {
    Style::default().fg(Color::Yellow)
}

/// Kinds of session in the list.
pub fn service() -> Style {
    Style::default().fg(Color::Magenta)
}

pub fn session() -> Style {
    Style::default().fg(Color::Blue)
}

pub fn running() -> Style {
    Style::default().fg(Color::Green)
}

pub fn enabled() -> Style {
    Style::default().fg(Color::Cyan)
}

/// The prefix indicator while Ctrl-b waits for its command key.
pub fn prefix_active() -> Style {
    Style::default().bg(Color::Green).fg(Color::Black).add_modifier(Modifier::BOLD)
}

pub fn prefix_idle() -> Style {
    Style::default().bg(ACCENT).fg(Color::Black).add_modifier(Modifier::BOLD)
}

/// The visible window's tab in the tab bar.
pub fn active_tab() -> Style {
    Style::default().bg(Color::White).fg(Color::Black).add_modifier(Modifier::BOLD)
}

/// Secondary text on a `bar()`: `dim()` would vanish into the bar's background.
pub fn bar_dim() -> Style {
    Style::default().fg(Color::Gray)
}
