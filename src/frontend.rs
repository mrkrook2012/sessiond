//! The TUI: a session list, and a tmux-like view of one session's windows.
//!
//! - `app`: entry point; owns the terminal and runs the draw/input loop.
//! - `state`: everything the TUI knows, shared with the background tasks.
//! - `input`: what key presses, pastes, the mouse wheel and resizes do to the state.
//! - `worker`: background tasks that talk to the daemon.
//! - `ui`: drawing, one module per screen plus popups.
//! - `keys`, `session_list`, `terminal_widget`: helpers the above build on.

pub mod app;
pub mod input;
pub mod keys;
pub mod session_list;
pub mod state;
pub mod terminal_widget;
pub mod ui;
pub mod worker;

pub use app::run_frontend;
