//! What key presses, mouse wheel, pastes and resizes do.
//!
//! [`AppState::handle_event`] changes the state and returns the requests for the daemon,
//! which the caller queues for the worker. Nothing here does I/O, so it can be tested
//! without a daemon or a terminal.

use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;

use crate::frontend::keys::encode_key;
use crate::frontend::session_list::{
    action_in_progress, is_service_key, service_action_for_key,
};
use crate::frontend::state::{AppState, Confirm, InputMode, Screen};
use crate::frontend::ui::terminal_pane_size;
use crate::frontend::worker::Command;
use crate::ipc::protocol::{SessionInfo, SysdData};

/// Lines one notch of the mouse wheel scrolls.
const WHEEL_LINES: i64 = 3;
/// The longest session name the name prompt accepts.
const MAX_NAME_LEN: usize = 64;

const BRACKETED_PASTE_START: &[u8] = b"\x1b[200~";
const BRACKETED_PASTE_END: &[u8] = b"\x1b[201~";

impl AppState {
    /// Handles one terminal event, and returns the requests it makes of the daemon, in
    /// the order they must be sent.
    pub fn handle_event(&mut self, event: Event) -> Vec<Command> {
        let mut cmds = Vec::new();
        match event {
            Event::Resize(cols, rows) => self.on_resize(cols, rows, &mut cmds),
            // Releases only arrive with the kitty keyboard protocol, which we do not ask
            // for, but would otherwise type every key twice.
            Event::Key(key) if key.kind != KeyEventKind::Release => self.on_key(key, &mut cmds),
            Event::Mouse(mouse) => self.on_mouse(mouse, &mut cmds),
            Event::Paste(text) => self.on_paste(&text, &mut cmds),
            _ => {}
        }
        cmds
    }

    /// The terminal was resized: `cols` x `rows` is its new full size. Tells the daemon
    /// the size the terminal pane now has, so it resizes the PTYs.
    fn on_resize(&mut self, cols: u16, rows: u16, cmds: &mut Vec<Command>) {
        let (rows, cols) = terminal_pane_size(Rect::new(0, 0, cols, rows));
        let size = (rows.max(1), cols.max(1));
        if self.last_sent_size != size {
            self.last_sent_size = size;
            self.sync_terminal();
            cmds.push(Command::UpdateScreenSize { rows: size.0, cols: size.1 });
        }
    }

    fn on_key(&mut self, key: KeyEvent, cmds: &mut Vec<Command>) {
        match &mut self.input_mode {
            InputMode::Normal => {}
            InputMode::Help => {
                self.input_mode = InputMode::Normal;
                return;
            }
            InputMode::Confirm(_) => return self.on_confirm_key(key, cmds),
            InputMode::NewSessionName(name) => {
                if let Some(name) = edit_name(name, key) {
                    self.input_mode = InputMode::Normal;
                    if let NameEdit::Done(name) = name {
                        cmds.push(Command::CreateSession {
                            working_dir: self.new_session_dir.clone(),
                            name,
                        });
                    }
                }
                return;
            }
            InputMode::PrefixPending => {
                // One-shot: whatever the key does, the prefix is used up.
                self.input_mode = InputMode::Normal;
                return self.on_prefix_key(key, cmds);
            }
        }

        match self.screen {
            Screen::SessionList => self.on_list_key(key, cmds),
            Screen::Terminal => self.on_terminal_key(key, cmds),
        }
    }

    /// y or Enter does what was asked about; anything else cancels.
    fn on_confirm_key(&mut self, key: KeyEvent, cmds: &mut Vec<Command>) {
        let InputMode::Confirm(confirm) = std::mem::replace(&mut self.input_mode, InputMode::Normal)
        else {
            return;
        };
        if matches!(key.code, KeyCode::Char('y' | 'Y') | KeyCode::Enter) {
            cmds.push(confirm.on_yes);
        } else {
            self.info("Cancelled");
        }
    }

    fn ask(&mut self, prompt: String, on_yes: Command) {
        self.input_mode = InputMode::Confirm(Confirm { prompt, on_yes });
    }

    // ----- session list -----

    fn on_list_key(&mut self, key: KeyEvent, cmds: &mut Vec<Command>) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let len = self.sessions.len();
        match key.code {
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Char('c') if ctrl => self.should_quit = true,
            KeyCode::Char('?') => self.input_mode = InputMode::Help,

            KeyCode::Up | KeyCode::Char('k') if len > 0 => {
                self.session_list_index = self.session_list_index.checked_sub(1).unwrap_or(len - 1);
            }
            KeyCode::Down | KeyCode::Char('j') if len > 0 => {
                self.session_list_index = (self.session_list_index + 1) % len;
            }
            KeyCode::Home | KeyCode::Char('g') => self.session_list_index = 0,
            KeyCode::End | KeyCode::Char('G') => self.session_list_index = len.saturating_sub(1),

            KeyCode::Char('n') => self.input_mode = InputMode::NewSessionName(String::new()),
            KeyCode::Char('r') => {
                self.info("Refreshed");
                cmds.push(Command::ListSessions);
            }

            KeyCode::Enter | KeyCode::Char('o') => match self.selected_session() {
                // A stopped service has no windows to show.
                Some(SessionInfo { name, sysd_data: Some(SysdData { running: false, .. }), .. }) => {
                    let message = format!("Service '{name}' is stopped, press s to start it");
                    self.info(message);
                }
                Some(session) => cmds.push(Command::OpenSession { id: session.id }),
                None => {}
            },

            KeyCode::Char('x' | 'd') | KeyCode::Delete => {
                // Killing a service would only drop it until the daemon restarts: its unit
                // file and YAML stay behind, and the daemon (or systemd, if it autostarts)
                // brings it back. So for services this deletes it for good instead.
                if let Some(session) = self.selected_session() {
                    let (prompt, on_yes) = if session.sysd_data.is_some() {
                        let name = session.name.clone();
                        let prompt = format!(
                            "Delete service '{name}'? It is stopped, and its unit file and saved layout are removed."
                        );
                        (prompt, Command::DeleteService { name })
                    } else {
                        let prompt = format!("Kill session '{}' and everything running in it?", session.name);
                        (prompt, Command::KillSession { id: session.id })
                    };
                    self.ask(prompt, on_yes);
                }
            }

            // e: turn the selected (non-service) session into a systemd service.
            KeyCode::Char('e') => match self.selected_session() {
                Some(session) if session.sysd_data.is_some() => {
                    let message = format!("'{}' already is a systemd service", session.name);
                    self.info(message);
                }
                Some(session) => {
                    let (id, name) = (session.id, session.name.clone());
                    self.pending(format!("Turning '{name}' into a systemd service..."));
                    cmds.push(Command::ExportSessionToSysd { id, name });
                }
                None => {}
            },

            // s / R / a: systemd operations. Only services offer them, and only the ones
            // that fit the state on screen (see `service_keys`).
            KeyCode::Char(c) if is_service_key(c) => {
                let Some(session) = self.selected_session() else {
                    return;
                };
                match service_action_for_key(session, c) {
                    Some(action) => {
                        let (id, name) = (session.id, session.name.clone());
                        self.pending(format!("{} service '{name}'...", action_in_progress(action)));
                        cmds.push(Command::SysdAction { id, name, action });
                    }
                    None if session.sysd_data.is_none() => {
                        let message = not_a_service(&session.name);
                        self.info(message);
                    }
                    // A service key that does not apply in this state, like restart on a
                    // stopped service.
                    None => {}
                }
            }

            // u: save a running service's windows as its layout.
            KeyCode::Char('u') => match self.selected_session() {
                Some(SessionInfo { id, name, sysd_data: Some(SysdData { running: true, .. }), .. }) => {
                    let (id, name) = (*id, name.clone());
                    self.pending(format!("Saving layout of '{name}'..."));
                    cmds.push(Command::UpdateService { id, name });
                }
                Some(SessionInfo { name, sysd_data: Some(_), .. }) => {
                    let message = format!("Service '{name}' is stopped, start it to change its layout");
                    self.info(message);
                }
                Some(session) => {
                    let message = not_a_service(&session.name);
                    self.info(message);
                }
                None => {}
            },

            // f: export the selected session to a file in the directory the TUI was
            // started in.
            KeyCode::Char('f') => {
                if let Some(session) = self.selected_session() {
                    let id = session.id;
                    self.pending("Exporting session to file...");
                    cmds.push(Command::ExportSessionToFile { id, working_dir: self.export_dir.clone() });
                }
            }

            _ => {}
        }
    }

    // ----- inside a session -----

    fn on_terminal_key(&mut self, key: KeyEvent, cmds: &mut Vec<Command>) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        // A full-screen program has no history; it gets these keys.
        let can_scroll = self.can_scroll();

        match key.code {
            // tmux-style prefix: the next key press is a command, not terminal input.
            KeyCode::Char('b') if ctrl => self.input_mode = InputMode::PrefixPending,

            // Shift + PageUp/PageDown/Up/Down/Home/End: scroll through the history.
            KeyCode::PageUp if shift && can_scroll => self.scroll_by(self.page()),
            KeyCode::PageDown if shift && can_scroll => self.scroll_by(-self.page()),
            KeyCode::Up if shift && can_scroll => self.scroll_by(1),
            KeyCode::Down if shift && can_scroll => self.scroll_by(-1),
            // The daemon clamps this to the top of the history.
            KeyCode::Home if shift && can_scroll => self.scrollback = u32::MAX,
            KeyCode::End if shift && can_scroll => self.scrollback = 0,

            // Everything else goes to the program, encoded the way an xterm would (see
            // `keys::encode_key`), and brings the view back to the live screen.
            _ => {
                if let Some(bytes) = encode_key(key, self.application_cursor()) {
                    self.scrollback = 0;
                    self.write_terminal(bytes, cmds);
                }
            }
        }
    }

    /// The key after Ctrl-b.
    fn on_prefix_key(&mut self, key: KeyEvent, cmds: &mut Vec<Command>) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let len = self.window_count();

        match key.code {
            // Ctrl-b Ctrl-b: a literal Ctrl-b for the program.
            KeyCode::Char('b') if ctrl => self.write_terminal(vec![0x02], cmds),
            KeyCode::Char('?') => self.input_mode = InputMode::Help,

            KeyCode::Char('c') => {
                if let Some(session) = &self.current_session {
                    cmds.push(Command::CreateWindow { id: session.id });
                }
            }
            KeyCode::Char('n') | KeyCode::Right if len > 0 => {
                self.change_window((self.current_window_index + 1) % len, cmds);
            }
            KeyCode::Char('p') | KeyCode::Left if len > 0 => {
                let previous = self.current_window_index.checked_sub(1).unwrap_or(len - 1);
                self.change_window(previous, cmds);
            }
            // 1-9: jump to the window at that position. Behind the prefix, so digits typed
            // into the terminal reach it.
            KeyCode::Char(c @ '1'..='9') => {
                self.change_window(c as usize - '1' as usize, cmds);
            }

            // x: kill the current window, after asking. If it is not the last one, focus a
            // neighbour afterwards; if it is, the session closes with it.
            KeyCode::Char('x') => {
                let Some(session) = &self.current_session else {
                    return;
                };
                let index = self.current_window_index;
                let Some(window) = session.windows_info.get(index) else {
                    return;
                };
                let focus_after = (len > 1).then(|| {
                    let next = if index + 1 < len { index + 1 } else { index - 1 };
                    session.windows_info[next].window_id
                });
                let prompt = if len > 1 {
                    format!("Kill window {}?", index + 1)
                } else {
                    format!("Kill window {}? It is the last one: '{}' closes too.", index + 1, session.name)
                };
                let on_yes = Command::KillWindow { id: session.id, window_id: window.window_id, focus_after };
                self.ask(prompt, on_yes);
            }

            // u: save this service's windows as its layout, so its next (re)start brings
            // them back.
            KeyCode::Char('u') => match &self.current_session {
                Some(session) if session.sysd_data.is_some() => {
                    let (id, name) = (session.id, session.name.clone());
                    self.pending(format!("Saving layout of '{name}'..."));
                    cmds.push(Command::UpdateService { id, name });
                }
                Some(session) => {
                    let message = not_a_service(&session.name);
                    self.info(message);
                }
                None => {}
            },

            // d: detach: leave the session running, back to the list (or out of the TUI
            // when attached to just this session).
            KeyCode::Char('d') => {
                cmds.push(Command::ExitSession);
                if self.attached {
                    self.should_quit = true;
                }
                self.leave_session();
            }

            // Anything else: ignored, like tmux does with an unbound key.
            _ => {}
        }
    }

    /// Shows the window at `index` and tells the daemon.
    fn change_window(&mut self, index: usize, cmds: &mut Vec<Command>) {
        if let Some(window_id) = self.select_window(index) {
            cmds.push(Command::ChangeWindow { window_id });
        }
    }

    /// Queues `data` for the visible terminal (none: dropped).
    fn write_terminal(&self, data: Vec<u8>, cmds: &mut Vec<Command>) {
        if let Some(terminal_id) = self.current_terminal_id() {
            cmds.push(Command::WriteTerminal { terminal_id, data });
        }
    }

    // ----- mouse and paste -----

    /// The wheel scrolls the visible terminal's history. Full-screen programs have none:
    /// like most terminals, the wheel then sends Up/Down, which scrolls in less, man, vim
    /// and btop. On the session list it moves the cursor.
    fn on_mouse(&mut self, mouse: MouseEvent, cmds: &mut Vec<Command>) {
        let lines = match mouse.kind {
            MouseEventKind::ScrollUp => WHEEL_LINES,
            MouseEventKind::ScrollDown => -WHEEL_LINES,
            _ => return,
        };
        if !matches!(self.input_mode, InputMode::Normal) {
            return;
        }
        match self.screen {
            Screen::SessionList => {
                let last = self.sessions.len().saturating_sub(1);
                self.session_list_index = if lines > 0 {
                    self.session_list_index.saturating_sub(1)
                } else {
                    (self.session_list_index + 1).min(last)
                };
            }
            Screen::Terminal if self.can_scroll() => self.scroll_by(lines),
            Screen::Terminal => {
                let arrow = if lines > 0 { KeyCode::Up } else { KeyCode::Down };
                let key = KeyEvent::new(arrow, KeyModifiers::NONE);
                if let Some(bytes) = encode_key(key, self.application_cursor()) {
                    self.write_terminal(bytes.repeat(WHEEL_LINES as usize), cmds);
                }
            }
        }
    }

    /// Pasted text (with bracketed paste on in the outer terminal, it arrives as one
    /// event instead of a key press per character). Goes to the terminal in one write,
    /// marked as a paste if the program asked for that, so shells do not run pasted lines
    /// one by one.
    fn on_paste(&mut self, text: &str, cmds: &mut Vec<Command>) {
        match &mut self.input_mode {
            InputMode::NewSessionName(name) => {
                let line = text.lines().next().unwrap_or_default();
                let room = MAX_NAME_LEN.saturating_sub(name.chars().count());
                name.extend(line.chars().filter(|c| !c.is_control()).take(room));
                return;
            }
            InputMode::Normal if self.screen == Screen::Terminal => {}
            _ => return,
        }

        self.scrollback = 0;
        let data = encode_paste(text, self.bracketed_paste());
        self.write_terminal(data, cmds);
    }
}

/// The bytes a paste of `text` sends, as a terminal would: line breaks as Enter (CR), and
/// wrapped in bracketed-paste markers if the program asked for them. An end marker inside
/// the text is dropped, so pasted text cannot end the paste early and have the rest run as
/// typed commands.
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    let mut data = Vec::with_capacity(text.len() + 12);
    if bracketed {
        data.extend_from_slice(BRACKETED_PASTE_START);
        data.extend_from_slice(text.replace("\x1b[201~", "").as_bytes());
        data.extend_from_slice(BRACKETED_PASTE_END);
    } else {
        data.extend_from_slice(text.as_bytes());
    }
    data
}

/// How editing the new session's name ended.
enum NameEdit {
    /// Enter: `None` lets the daemon pick a random name.
    Done(Option<String>),
    Cancelled,
}

/// Applies `key` to the name being typed; returns how editing ended, if it did.
fn edit_name(name: &mut String, key: KeyEvent) -> Option<NameEdit> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Esc => return Some(NameEdit::Cancelled),
        KeyCode::Char('c') if ctrl => return Some(NameEdit::Cancelled),
        KeyCode::Enter => {
            let trimmed = name.trim();
            return Some(NameEdit::Done((!trimmed.is_empty()).then(|| trimmed.to_owned())));
        }
        // Ctrl-u clears the line, Ctrl-w and Ctrl/Alt-Backspace delete a word, as in a shell.
        KeyCode::Char('u') if ctrl => name.clear(),
        KeyCode::Char('w') if ctrl => delete_word(name),
        KeyCode::Backspace if ctrl || key.modifiers.contains(KeyModifiers::ALT) => delete_word(name),
        KeyCode::Backspace => {
            name.pop();
        }
        // Other Ctrl/Alt combinations are not text.
        KeyCode::Char(_) if ctrl || key.modifiers.contains(KeyModifiers::ALT) => {}
        KeyCode::Char(c) if name.chars().count() < MAX_NAME_LEN => name.push(c),
        _ => {}
    }
    None
}

/// Removes the last word, and the spaces after it.
fn delete_word(text: &mut String) {
    let kept = text.trim_end().trim_end_matches(|c: char| !c.is_whitespace()).len();
    text.truncate(kept);
}

fn not_a_service(name: &str) -> String {
    format!("'{name}' is not a systemd service (press e on the session list to make it one)")
}
