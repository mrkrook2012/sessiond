use portable_pty::{Child, PtyPair, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, warn};
use vt100::Parser;

use color_eyre::eyre::{Result, eyre};

use super::shell_hooks::{PendingLaunch, SHELL_SETUP, ShellHooks, ShellState, TerminalEvent};
use super::termination::{STOP_GRACE, Termination};
use crate::ids::TerminalId;
use crate::shell::{Environment, FOREIGN_TERMINAL_VARS};

/// Lines of scrollback kept by the parser, per terminal.
const SCROLLBACK: usize = 2000;
/// What the shell is told it runs in: the daemon's parser emulates an xterm, whatever
/// terminal the daemon itself was started from (or none, under systemd).
const TERM: &str = "xterm-256color";
/// How long to wait for the shell to draw its first prompt.
const SHELL_STARTUP_TIMEOUT: Duration = Duration::from_secs(2);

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
        self.last_user_input = Some(Instant::now());
        self.write(bytes);
    }

    pub fn last_user_input(&self) -> Option<Instant> {
        self.last_user_input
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
        self.state.lock().unwrap().launch = Some(PendingLaunch::new(
            id,
            command.clone().unwrap_or_default(),
            working_dir.to_owned(),
        ));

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
