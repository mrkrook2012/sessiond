use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use sessiond::frontend::keys::encode_key;

fn encode(code: KeyCode, modifiers: KeyModifiers) -> Vec<u8> {
    encode_key(KeyEvent::new(code, modifiers), false).expect("key should send bytes")
}

#[test]
fn printable_and_control_characters() {
    assert_eq!(encode(KeyCode::Char('a'), KeyModifiers::NONE), b"a");
    assert_eq!(encode(KeyCode::Char('é'), KeyModifiers::NONE), "é".as_bytes());
    assert_eq!(encode(KeyCode::Char('c'), KeyModifiers::CONTROL), [0x03]);
    assert_eq!(encode(KeyCode::Char('x'), KeyModifiers::ALT), b"\x1bx");
    assert_eq!(encode(KeyCode::Enter, KeyModifiers::NONE), b"\r");
    assert_eq!(encode(KeyCode::Backspace, KeyModifiers::NONE), [0x7f]);
    assert_eq!(encode(KeyCode::Backspace, KeyModifiers::CONTROL), [0x17]);
}

#[test]
fn cursor_keys_follow_application_mode_and_modifiers() {
    let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(encode_key(up, false).unwrap(), b"\x1b[A");
    assert_eq!(encode_key(up, true).unwrap(), b"\x1bOA");
    // With a modifier the CSI form is used in both modes.
    let ctrl_left = KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL);
    assert_eq!(encode_key(ctrl_left, true).unwrap(), b"\x1b[1;5D");
}

#[test]
fn tilde_and_function_keys() {
    assert_eq!(encode(KeyCode::Delete, KeyModifiers::NONE), b"\x1b[3~");
    assert_eq!(encode(KeyCode::PageUp, KeyModifiers::SHIFT), b"\x1b[5;2~");
    assert_eq!(encode(KeyCode::F(1), KeyModifiers::NONE), b"\x1bOP");
    assert_eq!(encode(KeyCode::F(5), KeyModifiers::NONE), b"\x1b[15~");
    assert_eq!(encode_key(KeyEvent::new(KeyCode::CapsLock, KeyModifiers::NONE), false), None);
}
