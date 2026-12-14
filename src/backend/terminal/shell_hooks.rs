//! How the daemon knows what a shell is doing: the shell reports it through OSC 133
//! escape sequences (set up by `shell_setup.bash`), which `ShellHooks` picks out of the
//! output stream into a `ShellState`.

use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::UnboundedSender;
use tracing::debug;
use vt100::Callbacks;

use crate::ids::TerminalId;

/// Injected into every shell. Reports the running command and directory through
/// OSC 133 sequences, and the exit code of a *tracked* command through `133;T`.
///
/// A tracked command is typed as `__osc133_track; <command>`. The prompt hook runs
/// first in PROMPT_COMMAND so it still sees the command's `$?`, and only reports once
/// per tracked command. Ctrl+C aborts the rest of the line, but the prompt hook still runs.
///
/// `__osc133_launch <n>` reports `133;L;<n>` once the shell gets to it, and every prompt
/// reports `133;A`; see `PendingLaunch`.
///
/// The `bind`s make the keys the frontend sends for Ctrl/Alt + arrows, Home/End and
/// Ctrl+Delete edit the command line, whatever the system's inputrc does.
pub(super) const SHELL_SETUP: &str = include_str!("shell_setup.bash");

/// Things that happen inside a terminal that the rest of the daemon cares about.
#[derive(Debug, Clone, Copy)]
pub enum TerminalEvent {
    /// A command started with `VirtualTerminal::run_tracked` returned to the prompt.
    TrackedCommandExited { terminal_id: TerminalId, code: i32 },
}

/// What the shell is doing, as far as the daemon knows.
#[derive(Default)]
pub(super) struct ShellState {
    /// The command / directory the shell last reported (`133;C` / `133;P`).
    reported_command: String,
    reported_pwd: String,
    /// A launched command line that has not finished yet.
    pub(super) launch: Option<PendingLaunch>,
}

/// A command line the daemon typed into the shell, until the user starts another one.
///
/// While it is pending, the launch itself is what the terminal runs (or last ran):
/// `command` is the whole line and `working_dir` where it was started. The shell's own
/// reports cannot say that:
/// - Right after a launch they still describe whatever the shell did before (nothing, the
///   setup's `clear`, the `cd`), because the shell runs typed input in its own time.
/// - Once it runs, bash's DEBUG trap only reports one simple command at a time, so
///   `make && ./serve` would be reported as `make`, then `./serve`.
///
/// The shell reports `133;L;<id>` right before the launched line, so the first `133;C`
/// after it is the line starting, and the next prompt (`133;A`) means it has finished.
/// A `133;C` after that is a new command the user typed: from then on the shell's reports
/// are current. A launch without a command hands over as soon as the user starts one.
pub(super) struct PendingLaunch {
    id: u64,
    command: String,
    working_dir: String,
    /// The shell reported `133;L;<id>`.
    reached: bool,
    /// The launched line started running (a `133;C` after `reached`).
    started: bool,
    /// The launched line finished (a prompt, `133;A`, after `started`).
    finished: bool,
}

impl PendingLaunch {
    pub(super) fn new(id: u64, command: String, working_dir: String) -> Self {
        Self {
            id,
            command,
            working_dir,
            reached: false,
            started: false,
            finished: false,
        }
    }
}

impl ShellState {
    pub(super) fn command(&self) -> &str {
        match &self.launch {
            Some(launch) => &launch.command,
            None => &self.reported_command,
        }
    }

    pub(super) fn pwd(&self) -> &str {
        match &self.launch {
            Some(launch) => &launch.working_dir,
            None => &self.reported_pwd,
        }
    }
}

/// vt100 callbacks: picks our OSC 133 sequences out of the output stream.
pub(super) struct ShellHooks {
    pub(super) terminal_id: TerminalId,
    pub(super) state: Arc<Mutex<ShellState>>,
    pub(super) events: UnboundedSender<TerminalEvent>,
}

impl Callbacks for ShellHooks {
    fn unhandled_osc(&mut self, _screen: &mut vt100::Screen, params: &[&[u8]]) {
        if params.first() != Some(&b"133".as_slice()) {
            return;
        }
        let value = params.get(2).map(|v| String::from_utf8_lossy(v).into_owned());

        match (params.get(1).copied(), value) {
            (Some(b"C"), Some(command)) => {
                let mut state = self.state.lock().unwrap();
                match state.launch.as_mut() {
                    // A command the user started: after the launched line finished, or
                    // instead of one when nothing was launched. It takes over.
                    Some(launch) if launch.finished || (launch.reached && launch.command.is_empty()) => {
                        state.launch = None;
                    }
                    Some(launch) if launch.reached => launch.started = true,
                    _ => {}
                }
                state.reported_command = command;
            }
            (Some(b"A"), _) => {
                // Back at the prompt: the launched line has finished.
                if let Some(launch) = self.state.lock().unwrap().launch.as_mut().filter(|l| l.started) {
                    launch.finished = true;
                }
            }
            (Some(b"P"), Some(pwd)) => self.state.lock().unwrap().reported_pwd = pwd,
            (Some(b"L"), Some(id)) => {
                let id: Option<u64> = id.trim().parse().ok();
                let mut state = self.state.lock().unwrap();
                if let Some(launch) = state.launch.as_mut().filter(|launch| Some(launch.id) == id) {
                    launch.reached = true;
                }
            }
            (Some(b"T"), Some(code)) => {
                let code = code.trim().parse().unwrap_or(-1);
                debug!(terminal = ?self.terminal_id, code, "Tracked command exited");
                // The receiver only disappears when the daemon is shutting down.
                let _ = self.events.send(TerminalEvent::TrackedCommandExited {
                    terminal_id: self.terminal_id,
                    code,
                });
            }
            _ => {}
        }
    }
}
