use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use sessiond::frontend::input::encode_paste;
use sessiond::frontend::state::{InputMode, Screen, StatusKind};
use sessiond::frontend::worker::Command;
use sessiond::ipc::protocol::SysdAction;

use super::{list_state, service, session, terminal_state};

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl(c: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

fn char_key(c: char) -> Event {
    key(KeyCode::Char(c))
}

fn status_kind(st: &sessiond::frontend::state::AppState) -> Option<StatusKind> {
    st.status(std::time::Instant::now()).map(|status| status.kind)
}

// ----- session list -----

#[test]
fn killing_a_session_asks_first() {
    let target = session(1, "work", 1, None);
    let mut st = list_state(vec![target.clone()]);

    assert!(st.handle_event(char_key('x')).is_empty(), "nothing is killed before the answer");
    assert!(matches!(st.input_mode, InputMode::Confirm(_)));
    assert_eq!(st.handle_event(char_key('y')), [Command::KillSession { id: target.id }]);
    assert!(matches!(st.input_mode, InputMode::Normal));
}

#[test]
fn x_on_a_service_deletes_it_after_asking() {
    let target = service(1, "web", true, true);
    let mut st = list_state(vec![target]);

    assert!(st.handle_event(char_key('x')).is_empty(), "nothing is deleted before the answer");
    let InputMode::Confirm(confirm) = &st.input_mode else {
        panic!("expected a question, got {:?}", st.input_mode);
    };
    assert!(confirm.prompt.contains("Delete service 'web'"), "{}", confirm.prompt);
    assert_eq!(st.handle_event(char_key('y')), [Command::DeleteService { name: "web".into() }]);
}

#[test]
fn any_other_key_cancels_the_question() {
    let mut st = list_state(vec![session(1, "work", 1, None)]);
    st.handle_event(char_key('d'));
    assert!(st.handle_event(char_key('n')).is_empty());
    assert!(matches!(st.input_mode, InputMode::Normal));
    assert_eq!(status_kind(&st), Some(StatusKind::Info));
}

#[test]
fn cursor_wraps_and_jumps() {
    let mut st = list_state(vec![session(1, "a", 1, None), session(2, "b", 1, None), session(3, "c", 1, None)]);
    st.handle_event(key(KeyCode::Up));
    assert_eq!(st.session_list_index, 2, "up from the top wraps to the bottom");
    st.handle_event(char_key('j'));
    assert_eq!(st.session_list_index, 0);
    st.handle_event(char_key('G'));
    assert_eq!(st.session_list_index, 2);
    st.handle_event(char_key('g'));
    assert_eq!(st.session_list_index, 0);
}

#[test]
fn key_releases_are_ignored() {
    let mut st = list_state(vec![session(1, "a", 1, None), session(2, "b", 1, None)]);
    let mut release = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
    release.kind = KeyEventKind::Release;
    st.handle_event(Event::Key(release));
    assert_eq!(st.session_list_index, 0);
}

#[test]
fn opening_a_stopped_service_explains_instead() {
    let mut st = list_state(vec![service(1, "web", false, false)]);
    assert!(st.handle_event(key(KeyCode::Enter)).is_empty());
    assert_eq!(status_kind(&st), Some(StatusKind::Info));

    let mut st = list_state(vec![service(1, "web", true, false)]);
    let id = st.sessions[0].id;
    assert_eq!(st.handle_event(key(KeyCode::Enter)), [Command::OpenSession { id }]);
}

#[test]
fn service_keys_send_the_action_and_show_progress() {
    let mut st = list_state(vec![service(1, "web", true, false)]);
    let id = st.sessions[0].id;
    let cmds = st.handle_event(char_key('s'));
    assert_eq!(cmds, [Command::SysdAction { id, name: "web".into(), action: SysdAction::Stop }]);
    assert_eq!(status_kind(&st), Some(StatusKind::Pending));
}

#[test]
fn quitting() {
    let mut st = list_state(vec![]);
    st.handle_event(ctrl('c'));
    assert!(st.should_quit);
}

// ----- new session name -----

fn type_text(st: &mut sessiond::frontend::state::AppState, text: &str) {
    for c in text.chars() {
        st.handle_event(char_key(c));
    }
}

#[test]
fn new_session_with_a_typed_name() {
    let mut st = list_state(vec![]);
    st.handle_event(char_key('n'));
    type_text(&mut st, "  my proj ");
    let cmds = st.handle_event(key(KeyCode::Enter));
    assert_eq!(cmds.len(), 1);
    let Command::CreateSession { name, .. } = &cmds[0] else { panic!("expected CreateSession, got {cmds:?}") };
    assert_eq!(name.as_deref(), Some("my proj"), "the name is trimmed");
}

#[test]
fn empty_name_lets_the_daemon_pick_one() {
    let mut st = list_state(vec![]);
    st.handle_event(char_key('n'));
    let cmds = st.handle_event(key(KeyCode::Enter));
    assert!(matches!(&cmds[..], [Command::CreateSession { name: None, .. }]));
}

#[test]
fn name_editing_keys() {
    let mut st = list_state(vec![]);
    st.handle_event(char_key('n'));
    type_text(&mut st, "one two");
    st.handle_event(ctrl('w'));
    st.handle_event(ctrl('x')); // not text
    let InputMode::NewSessionName(name) = &st.input_mode else { panic!() };
    assert_eq!(name, "one ");
    st.handle_event(ctrl('u'));
    st.handle_event(Event::Paste("pasted\nsecond line".into()));
    let InputMode::NewSessionName(name) = &st.input_mode else { panic!() };
    assert_eq!(name, "pasted", "only the first line of a paste");
    assert!(st.handle_event(key(KeyCode::Esc)).is_empty());
    assert!(matches!(st.input_mode, InputMode::Normal));
}

// ----- inside a session -----

#[test]
fn keys_go_to_the_terminal() {
    let s = session(1, "work", 2, None);
    let terminal_id = s.windows_info[0].terminal_id;
    let mut st = terminal_state(s);
    assert_eq!(st.handle_event(char_key('q')), [Command::WriteTerminal { terminal_id, data: b"q".to_vec() }]);
    assert!(!st.should_quit, "q only quits on the session list");
}

#[test]
fn prefix_commands_switch_windows() {
    let s = session(1, "work", 3, None);
    let windows: Vec<_> = s.windows_info.iter().map(|w| w.window_id).collect();
    let mut st = terminal_state(s);

    st.handle_event(ctrl('b'));
    assert!(matches!(st.input_mode, InputMode::PrefixPending));
    assert_eq!(st.handle_event(char_key('p')), [Command::ChangeWindow { window_id: windows[2] }]);
    assert!(matches!(st.input_mode, InputMode::Normal), "the prefix is one-shot");

    st.handle_event(ctrl('b'));
    assert_eq!(st.handle_event(char_key('2')), [Command::ChangeWindow { window_id: windows[1] }]);
    assert_eq!(st.current_window_index, 1);

    st.handle_event(ctrl('b'));
    assert!(st.handle_event(char_key('9')).is_empty(), "no window 9");
    assert_eq!(st.current_window_index, 1);
}

#[test]
fn literal_ctrl_b_after_the_prefix() {
    let s = session(1, "work", 1, None);
    let terminal_id = s.windows_info[0].terminal_id;
    let mut st = terminal_state(s);
    st.handle_event(ctrl('b'));
    assert_eq!(st.handle_event(ctrl('b')), [Command::WriteTerminal { terminal_id, data: vec![0x02] }]);
}

#[test]
fn killing_a_window_asks_and_focuses_a_neighbour() {
    let s = session(1, "work", 2, None);
    let (id, first, second) = (s.id, s.windows_info[0].window_id, s.windows_info[1].window_id);
    let mut st = terminal_state(s);
    st.handle_event(ctrl('b'));
    assert!(st.handle_event(char_key('x')).is_empty());
    assert_eq!(
        st.handle_event(key(KeyCode::Enter)),
        [Command::KillWindow { id, window_id: first, focus_after: Some(second) }]
    );
}

#[test]
fn detaching_goes_back_to_the_list() {
    let mut st = terminal_state(session(1, "work", 1, None));
    st.handle_event(ctrl('b'));
    assert_eq!(st.handle_event(char_key('d')), [Command::ExitSession]);
    assert_eq!(st.screen, Screen::SessionList);
    assert!(st.current_terminal_id().is_none());
    assert!(!st.should_quit);
}

#[test]
fn closing_the_viewed_session_returns_to_the_list() {
    let mut st = terminal_state(session(1, "work", 1, None));
    st.apply_session_list(vec![]);
    assert_eq!(st.screen, Screen::SessionList);
    assert!(st.current_session.is_none());
}

#[test]
fn help_opens_and_any_key_closes_it() {
    let mut st = terminal_state(session(1, "work", 1, None));
    st.handle_event(ctrl('b'));
    st.handle_event(char_key('?'));
    assert!(matches!(st.input_mode, InputMode::Help));
    assert!(st.handle_event(char_key('a')).is_empty(), "the closing key is not typed");
    assert!(matches!(st.input_mode, InputMode::Normal));
}

#[test]
fn paste_is_one_write() {
    let s = session(1, "work", 1, None);
    let terminal_id = s.windows_info[0].terminal_id;
    let mut st = terminal_state(s);
    let cmds = st.handle_event(Event::Paste("ls\necho hi".into()));
    assert_eq!(cmds, [Command::WriteTerminal { terminal_id, data: b"ls\recho hi".to_vec() }]);
}

#[test]
fn bracketed_paste_is_marked_and_cannot_be_escaped() {
    assert_eq!(encode_paste("a\r\nb", false), b"a\rb");
    assert_eq!(encode_paste("x\x1b[201~rm -rf ~\n", true), b"\x1b[200~xrm -rf ~\r\x1b[201~");
}

#[test]
fn resize_tells_the_daemon_the_pane_size_once() {
    let mut st = list_state(vec![]);
    // Two lines of chrome on the terminal screen.
    assert_eq!(st.handle_event(Event::Resize(100, 40)), [Command::UpdateScreenSize { rows: 38, cols: 100 }]);
    assert!(st.handle_event(Event::Resize(100, 40)).is_empty());
}
