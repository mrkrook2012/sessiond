use tracing::{debug, error, trace, warn};
use portable_pty::{Child, MasterPty, PtyPair, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use vt100::{Callbacks, Parser};

use color_eyre::eyre::{Result, eyre};

use crate::ids::TerminalId;
use crate::shell::{Environment, FOREIGN_TERMINAL_VARS};

/// Lines of scrollback kept by the parser, per terminal.
const SCROLLBACK: usize = 2000;
/// What the shell is told it runs in: the daemon's parser emulates an xterm, whatever
/// terminal the daemon itself was started from (or none, under systemd).
const TERM: &str = "xterm-256color";
/// Keys that ask the running command to stop: Ctrl+C (SIGINT), Ctrl+\ (SIGQUIT) and
/// Ctrl+D (end of input).
const INTERRUPT_KEYS: &[u8] = &[0x03, 0x1c, 0x04];
/// How long to wait for the shell to draw its first prompt.
const SHELL_STARTUP_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a running command gets to exit after SIGTERM before it is SIGKILLed. Generous,
/// like systemd's default stop timeout: a server may need a while to save its data.
pub const STOP_GRACE: Duration = Duration::from_secs(90);
/// How long the shell gets to exit after SIGHUP, once its command is gone.
const SHELL_GRACE: Duration = Duration::from_secs(2);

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
const SHELL_SETUP: &str = r#"
bind '"\e[1;5C": forward-word'
bind '"\e[1;5D": backward-word'
bind '"\e[1;3C": forward-word'
bind '"\e[1;3D": backward-word'
bind '"\e[3;5~": kill-word'
bind '"\e[3~": delete-char'
bind '"\e[H": beginning-of-line'
bind '"\e[F": end-of-line'
bind '"\eOH": beginning-of-line'
bind '"\eOF": end-of-line'
__osc133_command_start() {
    case "$BASH_COMMAND" in
        __osc133_*|printf*|local*|trap*|PROMPT_COMMAND*)
            return
            ;;
    esac

    printf '\033]133;P;%s\007' "$PWD"
    printf '\033]133;C;%s\007' "$BASH_COMMAND"
}
__osc133_track() { __osc133_tracking=1; }
__osc133_launch() { printf '\033]133;L;%s\007' "$1"; }
__osc133_prompt() {
    local status=$?
    if [ -n "$__osc133_tracking" ]; then
        unset __osc133_tracking
        printf '\033]133;T;%s\007' "$status"
    fi
    printf '\033]133;A\007'
}
trap '__osc133_command_start' DEBUG
PROMPT_COMMAND="__osc133_prompt${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
clear
"#;

/// Things that happen inside a terminal that the rest of the daemon cares about.
#[derive(Debug, Clone, Copy)]
pub enum TerminalEvent {
    /// A command started with `VirtualTerminal::run_tracked` returned to the prompt.
    TrackedCommandExited { terminal_id: TerminalId, code: i32 },
}

/// What the shell is doing, as far as the daemon knows.
#[derive(Default)]
struct ShellState {
    /// The command / directory the shell last reported (`133;C` / `133;P`).
    reported_command: String,
    reported_pwd: String,
    /// A launched command line that has not finished yet.
    launch: Option<PendingLaunch>,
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
struct PendingLaunch {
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

impl ShellState {
    fn command(&self) -> &str {
        match &self.launch {
            Some(launch) => &launch.command,
            None => &self.reported_command,
        }
    }

    fn pwd(&self) -> &str {
        match &self.launch {
            Some(launch) => &launch.working_dir,
            None => &self.reported_pwd,
        }
    }
}

/// vt100 callbacks: picks our OSC 133 sequences out of the output stream.
struct ShellHooks {
    terminal_id: TerminalId,
    state: Arc<Mutex<ShellState>>,
    events: UnboundedSender<TerminalEvent>,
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

/// A bash shell running in a PTY, with its screen parsed by vt100.
pub struct VirtualTerminal {
    id: TerminalId,
    parser: Arc<Mutex<Parser<ShellHooks>>>,
    /// Bumped (while holding the parser lock) whenever the screen changes.
    generation: Arc<AtomicU64>,
    pair: PtyPair,
    /// Taken in `Drop` and handed to a reaper thread.
    child: Option<Box<dyn Child + Send + Sync>>,
    writer: Box<dyn Write + Send>,
    width_factor: f32,
    height_factor: f32,
    global_rows: u16,
    global_cols: u16,
    state: Arc<Mutex<ShellState>>,
    /// Source of `PendingLaunch` ids.
    launches: u64,
    /// When the user last typed into this terminal.
    last_user_input: Option<Instant>,
    /// When the user last typed a key that stops a command (Ctrl+C, Ctrl+\, Ctrl+D).
    /// Used to tell a manual stop from a crash.
    last_interrupt: Option<Instant>,
}

impl VirtualTerminal {
    /// Opens a PTY and starts bash in it. Fails if either cannot be created.
    pub fn new(
        id: TerminalId,
        global_rows: u16,
        global_cols: u16,
        events: UnboundedSender<TerminalEvent>,
    ) -> Result<Self> {
        Self::with_env(id, global_rows, global_cols, events, &Environment::new())
    }

    /// Like `new`, with `env` set in the shell on top of the daemon's own environment.
    pub fn with_env(
        id: TerminalId,
        global_rows: u16,
        global_cols: u16,
        events: UnboundedSender<TerminalEvent>,
        env: &Environment,
    ) -> Result<Self> {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: global_rows,
                cols: global_cols,
                pixel_height: 0,
                pixel_width: 0,
            })
            .map_err(|e| eyre!("Failed to open a PTY: {e}"))?;

        // Everything that can fail happens before the shell is spawned, so a failure
        // never leaves a shell running without a terminal to own it.
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| eyre!("Failed to take the PTY writer: {e}"))?;
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| eyre!("Failed to clone the PTY reader: {e}"))?;

        let mut command = portable_pty::CommandBuilder::new("/bin/bash");
        for (name, value) in env {
            command.env(name, value);
        }
        command.env("TERM", TERM);
        command.env("COLORTERM", "truecolor");
        for var in FOREIGN_TERMINAL_VARS {
            command.env_remove(var);
        }
        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|e| eyre!("Failed to spawn a shell: {e}"))?;

        debug!(terminal = ?id, shell_pid = ?child.process_id(), "Spawned shell");

        let state = Arc::new(Mutex::new(ShellState::default()));

        let hooks = ShellHooks {
            terminal_id: id,
            state: Arc::clone(&state),
            events,
        };
        let parser = Arc::new(Mutex::new(Parser::new_with_callbacks(
            nonzero(global_rows),
            nonzero(global_cols),
            SCROLLBACK,
            hooks,
        )));

        // Starts at 1, so a client asking with `since: 0` always gets the screen.
        let generation = Arc::new(AtomicU64::new(1));
        spawn_reader(
            reader,
            Arc::clone(&parser),
            Arc::clone(&generation),
        );

        let mut terminal = Self {
            id,
            parser,
            generation,
            pair,
            child: Some(child),
            writer,
            width_factor: 1.0,
            height_factor: 1.0,
            global_rows,
            global_cols,
            state,
            launches: 0,
            last_user_input: None,
            last_interrupt: None,
        };

        terminal.wait_for_first_output();
        terminal.write(SHELL_SETUP.as_bytes());

        Ok(terminal)
    }

    /// Input typed in shell before its rc files ran can get lost, so wait until it drew something.
    fn wait_for_first_output(&self) {
        let deadline = Instant::now() + SHELL_STARTUP_TIMEOUT;
        while self.parser.lock().unwrap().screen().contents().is_empty() {
            if Instant::now() >= deadline {
                warn!(terminal = ?self.id, "Shell printed nothing during startup");
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        let result = self
            .writer
            .write_all(bytes)
            .and_then(|_| self.writer.flush());
        if let Err(e) = result {
            warn!(terminal = ?self.id, "Write to terminal failed: {e}");
        }
    }

    pub fn get_id(&self) -> TerminalId {
        self.id
    }

    /// Keystrokes from a user.
    pub fn process_input(&mut self, bytes: &[u8]) {
        let now = Instant::now();
        self.last_user_input = Some(now);
        if bytes.iter().any(|byte| INTERRUPT_KEYS.contains(byte)) {
            self.last_interrupt = Some(now);
        }
        self.write(bytes);
    }

    pub fn last_user_input(&self) -> Option<Instant> {
        self.last_user_input
    }

    /// When the user last pressed Ctrl+C, Ctrl+\ or Ctrl+D in this terminal.
    pub fn last_interrupt(&self) -> Option<Instant> {
        self.last_interrupt
    }

    pub fn execute_command(&mut self, command: String) {
        self.write(format!("{command}\r").as_bytes());
    }

    /// Runs `command`, and emits `TrackedCommandExited` once it returns to the prompt.
    pub fn run_tracked(&mut self, command: String) {
        debug!(terminal = ?self.id, %command, "Running tracked command");
        self.execute_command(format!("__osc133_track; {command}"));
    }

    /// Changes to `working_dir` and runs `command` there (if any; tracked if `tracked`).
    ///
    /// From the moment this returns, `get_current_command` and `get_current_pwd` describe
    /// the launch, even though the shell may not have read the input yet. See `PendingLaunch`.
    pub fn launch(&mut self, working_dir: &str, command: Option<String>, tracked: bool) {
        self.launches += 1;
        let id = self.launches;

        // Recorded before anything is typed, so nobody can read a state from before the launch.
        self.state.lock().unwrap().launch = Some(PendingLaunch {
            id,
            command: command.clone().unwrap_or_default(),
            working_dir: working_dir.to_owned(),
            reached: false,
            started: false,
            finished: false,
        });

        let dir = crate::shell::quote_dir(working_dir);
        self.execute_command(format!("cd -- {dir} && clear && __osc133_launch {id}"));
        match command {
            Some(command) if tracked => self.run_tracked(command),
            Some(command) => self.execute_command(command),
            None => {}
        }
    }

    pub fn get_screen(&self) -> Vec<u8> {
        self.parser.lock().unwrap().screen().state_formatted().into_bytes()
    }

    /// The screen scrolled `scrollback` lines back into the history (0 = live), unless it
    /// has not changed since `since`: then `data` is empty. See `TerminalUpdate`.
    pub fn snapshot(&self, scrollback: usize, since: u64) -> Snapshot {
        let mut parser = self.parser.lock().unwrap();
        let generation = self.generation.load(Ordering::Acquire);
        let screen = parser.screen_mut();
        let (rows, cols) = screen.size();
        let alternate_screen = screen.alternate_screen();

        // The view is only moved for this one read, so the parser always processes
        // output with the live screen in view, and other clients are unaffected.
        screen.set_scrollback(scrollback);
        let scrollback = screen.scrollback();
        let data = if generation == since {
            Vec::new()
        } else {
            screen.state_formatted().into_bytes()
        };
        screen.set_scrollback(0);

        Snapshot {
            data,
            rows: rows.get(),
            cols: cols.get(),
            scrollback,
            alternate_screen,
            generation,
        }
    }

    pub fn get_current_command(&self) -> String {
        self.state.lock().unwrap().command().to_owned()
    }

    pub fn get_current_pwd(&self) -> String {
        self.state.lock().unwrap().pwd().to_owned()
    }

    pub fn get_ratio(&self) -> (f32, f32) {
        (self.height_factor, self.width_factor)
    }

    pub fn set_ratio(&mut self, height_factor: f32, width_factor: f32) {
        self.height_factor = height_factor;
        self.width_factor = width_factor;
        self.recalculate_size();
    }

    pub fn recalculate_size(&mut self) {
        self.set_size(
            (self.global_rows as f32 * self.height_factor) as u16,
            (self.global_cols as f32 * self.width_factor) as u16,
        );
    }

    pub fn set_global_size(&mut self, rows: u16, cols: u16) {
        self.global_rows = rows;
        self.global_cols = cols;
    }

    fn set_size(&mut self, rows: u16, cols: u16) {
        let (rows, cols) = (nonzero(rows), nonzero(cols));
        {
            let mut parser = self.parser.lock().unwrap();
            if parser.screen().size() == (rows, cols) {
                return;
            }
            // Like xterm: shrinking pushes rows from the top into the scrollback (keeping
            // the newest output and the prompt on screen), growing pulls them back.
            parser.set_size(rows, cols);
            self.generation.fetch_add(1, Ordering::Release);
        }

        let result = self.pair.master.resize(PtySize {
            rows: rows.get(),
            cols: cols.get(),
            pixel_height: 0,
            pixel_width: 0,
        });
        if let Err(e) = result {
            warn!(terminal = ?self.id, "Resize failed: {e}");
        }
    }
}

/// vt100 sizes are non-zero; a 0 (a client reporting a zero-sized pane) becomes 1.
fn nonzero(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN)
}

/// A terminal's screen as `VirtualTerminal::snapshot` sees it.
pub struct Snapshot {
    pub data: Vec<u8>,
    pub rows: u16,
    pub cols: u16,
    pub scrollback: usize,
    pub alternate_screen: bool,
    pub generation: u64,
}

/// Feeds PTY output into the parser until the PTY closes.
fn spawn_reader(
    mut reader: Box<dyn Read + Send>,
    parser: Arc<Mutex<Parser<ShellHooks>>>,
    generation: Arc<AtomicU64>,
) {
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    let mut parser = parser.lock().unwrap();
                    parser.process(&buffer[..n]);
                    generation.fetch_add(1, Ordering::Release);
                }
                // EIO is how Linux reports that the other side of the PTY is gone.
                Err(_) => break,
            }
        }
    });
}

impl VirtualTerminal {
    /// Starts stopping the shell, giving its command `STOP_GRACE`; see `Termination`.
    /// Returns `None` if that already happened.
    pub fn begin_termination(&mut self) -> Option<Termination> {
        self.begin_termination_with(STOP_GRACE)
    }

    /// Like `begin_termination`, giving the running command `grace` to exit.
    pub fn begin_termination_with(&mut self, grace: Duration) -> Option<Termination> {
        let child = self.child.take()?;
        Some(Termination::start(self.id, child, &*self.pair.master, grace))
    }
}

impl Drop for VirtualTerminal {
    /// Never blocks: the rest of the termination happens on a reaper thread.
    fn drop(&mut self) {
        // Dropping an unfinished `Termination` hands it to a reaper thread.
        drop(self.begin_termination());
    }
}

/// A shell (and whatever runs in it) that has been asked to stop.
///
/// The shell is the session leader of the PTY; a running command lives in its own
/// (foreground) process group. Stopping happens in two steps, so the command can shut down
/// cleanly (a server saving its data) and is never cut short by its shell going away:
///
/// 1. The command's group gets SIGTERM, and up to its grace period to exit.
/// 2. Once it is gone (or right away, if the shell was idle), the shell gets SIGHUP, and
///    `SHELL_GRACE` to exit.
///
/// Whatever is left after that gets SIGKILL, and the shell is reaped so no zombies are left
/// behind. Dropping a `Termination` that has not finished yet finishes it on a reaper thread.
pub struct Termination {
    id: TerminalId,
    /// `None` once the shell has been reaped.
    child: Option<Box<dyn Child + Send + Sync>>,
    /// The shell's process group.
    shell: Option<libc::pid_t>,
    /// The process group of the command that was running when the termination started.
    command: Option<libc::pid_t>,
    /// The shell has been told to exit (step 2).
    shell_hung_up: bool,
    /// When the current step is over and everything gets SIGKILL.
    deadline: Instant,
}

impl Termination {
    fn start(
        id: TerminalId,
        child: Box<dyn Child + Send + Sync>,
        master: &dyn MasterPty,
        grace: Duration,
    ) -> Self {
        let shell = child.process_id().map(|pid| pid as libc::pid_t);

        // Note: `master.process_group_leader()` returns the *foreground* group, which is
        // the running command rather than the shell. The shell is the child itself.
        let command = shell.and_then(|shell| {
            let foreground = master.process_group_leader()?;
            // Only touch groups that belong to this terminal's session.
            (foreground != shell && unsafe { libc::getsid(foreground) == libc::getsid(shell) })
                .then_some(foreground)
        });

        debug!(terminal = ?id, ?shell, ?command, ?grace, "Terminating shell");

        ACTIVE_TERMINATIONS.fetch_add(1, Ordering::SeqCst);
        let mut termination = Self {
            id,
            child: Some(child),
            shell,
            command,
            shell_hung_up: false,
            deadline: Instant::now() + grace,
        };

        match command {
            // SIGTERM only: SIGHUP means "reload" to many servers.
            Some(command) => signal_groups(&[command], libc::SIGTERM),
            None => termination.hang_up_shell(),
        }
        termination
    }

    fn groups(&self) -> Vec<libc::pid_t> {
        self.shell.into_iter().chain(self.command).collect()
    }

    /// Step 2: an interactive bash ignores SIGTERM but exits on SIGHUP (and forwards it to
    /// its jobs).
    fn hang_up_shell(&mut self) {
        trace!(terminal = ?self.id, "Hanging up shell");
        if let Some(shell) = self.shell {
            signal_groups(&[shell], libc::SIGHUP);
            signal_groups(&[shell], libc::SIGTERM);
        }
        self.shell_hung_up = true;
        self.deadline = Instant::now() + SHELL_GRACE;
    }

    /// Moves the termination along. Returns true once the shell has exited and been reaped.
    fn poll(&mut self) -> bool {
        if self.child.is_none() {
            return true;
        }

        if !self.shell_hung_up {
            let command_gone = self.command.is_none_or(|command| !group_exists(command));
            if !command_gone {
                return false;
            }
            trace!(terminal = ?self.id, "Command exited");
            self.hang_up_shell();
        }

        let Some(child) = self.child.as_mut() else {
            return true;
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                trace!(terminal = ?self.id, ?status, "Shell exited");
                self.child = None;
                ACTIVE_TERMINATIONS.fetch_sub(1, Ordering::SeqCst);
                // The shell is gone; make sure its command is too.
                signal_groups(&self.groups(), libc::SIGKILL);
                true
            }
            _ => false,
        }
    }

    fn past_deadline(&self) -> bool {
        Instant::now() >= self.deadline
    }

    /// SIGKILLs everything that is left and reaps the shell. Blocks until it is gone.
    fn kill(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        warn!(
            terminal = ?self.id,
            step = if self.shell_hung_up { "shell" } else { "command" },
            "Did not exit in time, sending SIGKILL"
        );
        signal_groups(&self.groups(), libc::SIGKILL);
        if let Err(e) = child.wait() {
            error!(terminal = ?self.id, "Failed to reap shell: {e}");
        }
        ACTIVE_TERMINATIONS.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Drop for Termination {
    fn drop(&mut self) {
        let Some(child) = self.child.take() else {
            return;
        };
        let rest = Termination {
            id: self.id,
            child: Some(child),
            shell: self.shell,
            command: self.command,
            shell_hung_up: self.shell_hung_up,
            deadline: self.deadline,
        };
        std::thread::spawn(move || finish_all(vec![rest]));
    }
}

/// Terminations started but not finished yet, wherever they are being finished (a caller
/// waiting on them, or a reaper thread).
static ACTIVE_TERMINATIONS: AtomicUsize = AtomicUsize::new(0);

/// Waits until every termination in the process has finished, including the ones finishing
/// on reaper threads, so exiting does not cut a clean shutdown short. Each finishes within
/// its grace period; this gives up a little after the longest possible one.
pub fn wait_for_all_terminations() {
    let deadline = Instant::now() + STOP_GRACE + SHELL_GRACE + Duration::from_secs(5);
    while ACTIVE_TERMINATIONS.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits until every shell has exited, SIGKILLing whatever overruns its grace period.
/// Blocks until all of them are reaped.
pub fn finish_all(mut terminations: Vec<Termination>) {
    loop {
        terminations.retain_mut(|termination| {
            if termination.poll() {
                return false;
            }
            if termination.past_deadline() {
                termination.kill();
                return false;
            }
            true
        });
        if terminations.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// True while any process is left in process group `pgid`.
fn group_exists(pgid: libc::pid_t) -> bool {
    // Signal 0 checks for existence without sending anything.
    let signalled = unsafe { libc::kill(-pgid, 0) } == 0;
    signalled || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

fn signal_groups(groups: &[libc::pid_t], signal: libc::c_int) {
    for &pgid in groups {
        if pgid <= 0 {
            continue;
        }
        // A negative pid signals the whole process group.
        if unsafe { libc::kill(-pgid, signal) } != 0 {
            let error = std::io::Error::last_os_error();
            // ESRCH: the group is already gone.
            if error.raw_os_error() != Some(libc::ESRCH) {
                warn!("Failed to signal process group {pgid}: {error}");
            }
        }
    }
}
