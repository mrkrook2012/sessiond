//! Draws every screen and popup into an in-memory terminal: nothing may panic, at any
//! size, and the important text must be there.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use sessiond::frontend::state::AppState;
use sessiond::frontend::ui;

use super::{list_state, service, session, terminal_state};

fn render(st: &AppState, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| ui::draw(frame, st)).unwrap();
    let buffer = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            text.push_str(buffer[(x, y)].symbol());
        }
        text.push('\n');
    }
    text
}

fn press(st: &mut AppState, code: KeyCode, modifiers: KeyModifiers) {
    st.handle_event(Event::Key(KeyEvent::new(code, modifiers)));
}

/// Every screen and popup the TUI can show.
fn all_states() -> Vec<AppState> {
    let sessions = || vec![session(1, "work", 2, None), service(2, "web", true, true), service(3, "db", false, false)];
    let mut states = vec![list_state(vec![]), list_state(sessions())];

    let mut naming = list_state(sessions());
    press(&mut naming, KeyCode::Char('n'), KeyModifiers::NONE);
    states.push(naming);

    let mut confirming = list_state(sessions());
    press(&mut confirming, KeyCode::Char('x'), KeyModifiers::NONE);
    states.push(confirming);

    let mut help = list_state(sessions());
    press(&mut help, KeyCode::Char('?'), KeyModifiers::NONE);
    states.push(help);

    states.push(terminal_state(session(1, "work", 3, None)));
    let mut prefix = terminal_state(service(2, "web", true, true));
    press(&mut prefix, KeyCode::Char('b'), KeyModifiers::CONTROL);
    states.push(prefix);
    states
}

#[test]
fn nothing_panics_at_any_size() {
    for st in all_states() {
        for (width, height) in [(0, 0), (1, 1), (10, 3), (30, 8), (80, 24), (200, 60)] {
            render(&st, width, height);
        }
    }
}

#[test]
fn session_list_shows_sessions_and_their_state() {
    let text = render(&list_state(vec![session(1, "work", 2, None), service(2, "web", false, true)]), 100, 20);
    assert!(text.contains("work"), "{text}");
    assert!(text.contains("○ stopped"), "{text}");
    assert!(text.contains("1 session · 1 service"), "{text}");
}

#[test]
fn empty_list_says_how_to_start() {
    let text = render(&list_state(vec![]), 80, 20);
    assert!(text.contains("No sessions yet"), "{text}");
}

#[test]
fn confirm_popup_names_the_session() {
    let mut st = list_state(vec![session(1, "work", 1, None)]);
    press(&mut st, KeyCode::Char('x'), KeyModifiers::NONE);
    let text = render(&st, 80, 20);
    assert!(text.contains("Kill session 'work'"), "{text}");
}

#[test]
fn services_offer_delete_instead_of_kill() {
    let text = render(&list_state(vec![service(1, "web", false, false)]), 120, 20);
    assert!(text.contains("delete service"), "{text}");
}

#[test]
fn terminal_screen_has_the_session_name_and_window_tabs() {
    let text = render(&terminal_state(session(1, "work", 3, None)), 80, 10);
    let first_line = text.lines().next().unwrap();
    assert!(first_line.contains("work") && first_line.contains(" 3 "), "{first_line}");
    let last_line = text.lines().last().unwrap();
    assert!(last_line.contains("Ctrl-b"), "{last_line}");
}
