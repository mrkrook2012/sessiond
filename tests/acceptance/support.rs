//! Shared helpers for the acceptance tests.
//!
//! Every test gets its own daemon (own socket, data and log directory), driven the way a
//! user drives it: through the `sessiond` binary, and, for what only the TUI offers,
//! through the same RPC client the TUI uses. The TUI itself is not exercised.

#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use sessiond::ids::{TerminalId, WindowId};
use sessiond::ipc::client::DaemonClient;
use sessiond::ipc::protocol::SessionInfo;
use sessiond::shell::Environment;
use tempfile::TempDir;

pub const BIN: &str = env!("CARGO_BIN_EXE_sessiond");

/// Screen size the RPC client announces, like a TUI in a 80x24 terminal.
pub const ROWS: u16 = 24;
pub const COLS: u16 = 80;

/// Skips the calling test when there is no user systemd instance (CI runners usually
/// have none). The skip is printed, so it shows up with `--nocapture`.
#[macro_export]
macro_rules! require_systemd {
    () => {
        if !$crate::support::user_sysd_available() {
            eprintln!("SKIPPED: this test needs a user systemd instance");
            return;
        }
    };
}

// ---------------------------------------------------------------------------
// Harness: one isolated daemon per test
// ---------------------------------------------------------------------------

pub struct Harness {
    pub dir: TempDir,
    /// When set, unit files go to a temp dir instead of ~/.config/systemd/user.
    isolated_sysd: bool,
}

impl Harness {
    pub fn new() -> Self {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("data")).unwrap();
        Self {
            dir,
            isolated_sysd: false,
        }
    }

    /// Unit files live in a temp dir that systemd never sees. For tests that check what is
    /// written, not what systemd does with it.
    pub fn with_isolated_sysd() -> Self {
        let mut h = Self::new();
        fs::create_dir_all(h.sysd_dir()).unwrap();
        h.isolated_sysd = true;
        h
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn socket(&self) -> PathBuf {
        self.path("daemon.sock")
    }

    pub fn data_dir(&self) -> PathBuf {
        self.path("data")
    }

    pub fn sysd_dir(&self) -> PathBuf {
        self.path("sysd")
    }

    /// The `sessiond` command, pointed at this test's daemon.
    pub fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args)
            .env("SESSIOND_SOCKET", self.socket())
            .env("SESSIOND_LOG_DIR", self.dir.path())
            .env("SESSIOND_DATA_DIR", self.data_dir())
            // Enabling a service must not change the machine's lingering setting.
            .env("SESSIOND_NO_LINGER", "1")
            .env_remove("RUST_LOG");
        if self.isolated_sysd {
            cmd.env("SESSIOND_SYSD_DIR", self.sysd_dir());
        }
        cmd
    }

    pub fn raw(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("failed to run sessiond")
    }

    /// Runs the CLI, asserts success, returns stdout.
    pub fn ok(&self, args: &[&str]) -> String {
        let out = self.raw(args);
        assert!(
            out.status.success(),
            "`sessiond {}` failed:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        self.assert_daemon_healthy(&args.join(" "));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Runs the CLI, asserts failure, returns stderr.
    pub fn fails(&self, args: &[&str]) -> String {
        let out = self.raw(args);
        assert!(
            !out.status.success(),
            "`sessiond {}` unexpectedly succeeded:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stdout)
        );
        self.assert_daemon_healthy(&args.join(" "));
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    pub fn assert_daemon_healthy(&self, step: &str) {
        let log = fs::read_to_string(self.path("daemon.log")).unwrap_or_default();
        assert!(!log.contains("panicked"), "daemon panicked after '{step}':\n{log}");
    }

    /// Session names as `list --names` prints them, sorted.
    pub fn sessions(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .ok(&["list", "--names"])
            .lines()
            .map(str::to_owned)
            .collect();
        names.sort();
        names
    }

    /// The `list` line of session `name` (`- name [service, running, enabled]`), if any.
    pub fn list_line(&self, name: &str) -> Option<String> {
        self.ok(&["list"])
            .lines()
            .find(|line| *line == format!("- {name}") || line.starts_with(&format!("- {name} ")))
            .map(str::to_owned)
    }

    /// Writes a shell script into the test dir and returns the command line that runs it.
    /// Scripts keep the command line on screen free of the markers the tests look for.
    pub fn script(&self, name: &str, body: &str) -> String {
        let path = self.path(&format!("{name}.sh"));
        fs::write(&path, body).unwrap();
        format!("sh {}", path.display())
    }

    /// An RPC connection to this test's daemon, as the TUI makes one.
    pub fn rpc(&self) -> Rpc {
        Rpc::connect(&self.socket())
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if std::thread::panicking() {
            if let Ok(log) = fs::read_to_string(self.path("daemon.log")) {
                eprintln!("--- daemon.log ---\n{log}");
            }
        }
        let _ = self.raw(&["daemon", "stop"]);
    }
}

// ---------------------------------------------------------------------------
// RPC client: what the TUI does, without the TUI
// ---------------------------------------------------------------------------

/// A blocking wrapper around `DaemonClient`, the client the TUI talks to the daemon with.
pub struct Rpc {
    rt: tokio::runtime::Runtime,
    client: DaemonClient,
}

impl Rpc {
    pub fn connect(socket: &Path) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = rt
            .block_on(DaemonClient::connect_to(socket))
            .expect("could not connect to the daemon");
        // A client announces its screen size first, as the TUI does.
        rt.block_on(client.start(ROWS, COLS)).unwrap();
        Self { rt, client }
    }

    pub fn sessions(&self) -> Vec<SessionInfo> {
        self.rt.block_on(self.client.list_sessions()).unwrap()
    }

    pub fn session(&self, name: &str) -> SessionInfo {
        self.sessions()
            .into_iter()
            .find(|session| session.name == name)
            .unwrap_or_else(|| panic!("no session named {name}"))
    }

    pub fn terminals(&self, name: &str) -> Vec<TerminalId> {
        self.session(name)
            .windows_info
            .iter()
            .map(|window| window.terminal_id)
            .collect()
    }

    /// The terminal of the session's only (or first) window.
    pub fn terminal(&self, name: &str) -> TerminalId {
        *self
            .terminals(name)
            .first()
            .unwrap_or_else(|| panic!("session {name} has no windows"))
    }

    pub fn create_session(&self, name: Option<&str>, command: &str) -> Vec<SessionInfo> {
        self.rt
            .block_on(self.client.create_session(
                "/tmp".to_owned(),
                Some(command.to_owned()),
                name.map(str::to_owned),
                Environment::new(),
            ))
            .unwrap()
    }

    pub fn create_sysd_session(&self, name: &str, command: &str) -> color_eyre::Result<Vec<SessionInfo>> {
        self.rt.block_on(self.client.create_sysd_session(
            "/tmp".to_owned(),
            Some(command.to_owned()),
            Some(name.to_owned()),
            Environment::new(),
        ))
    }

    pub fn create_window(&self, name: &str) -> SessionInfo {
        let id = self.session(name).id;
        self.rt.block_on(self.client.create_window(id)).unwrap()
    }

    pub fn kill_window(&self, name: &str, window: WindowId) {
        let id = self.session(name).id;
        // Killing the last window ends the session, which the daemon reports as an error.
        let _ = self.rt.block_on(self.client.kill_window(id, window));
    }

    pub fn export_to_sysd(&self, name: &str) -> color_eyre::Result<()> {
        let id = self.session(name).id;
        self.rt.block_on(self.client.export_session_to_sysd(id))
    }

    pub fn write(&self, terminal: TerminalId, input: &[u8]) {
        self.rt
            .block_on(self.client.write_terminal(terminal, input.to_vec()))
            .unwrap()
    }

    /// The screen's text, `scrollback` lines back into its history (0 = live).
    pub fn screen_at(&self, terminal: TerminalId, scrollback: u32) -> String {
        let update = self
            .rt
            .block_on(self.client.get_wanted_data(terminal, scrollback, 0))
            .unwrap();
        let size = |n: u16| std::num::NonZeroU16::new(n.max(1)).unwrap();
        let mut parser = vt100::Parser::new(size(update.rows), size(update.cols), 0);
        parser.process(&update.data);
        parser.screen().contents()
    }

    pub fn screen(&self, terminal: TerminalId) -> String {
        self.screen_at(terminal, 0)
    }

    /// Waits until the live screen shows `needle`; returns the screen.
    pub fn wait_for_screen(&self, terminal: TerminalId, needle: &str) -> String {
        let mut screen = String::new();
        let found = poll(Duration::from_secs(10), || {
            screen = self.screen(terminal);
            screen.contains(needle)
        });
        assert!(found, "screen never showed {needle:?}; last screen:\n{screen}");
        screen
    }
}

// ---------------------------------------------------------------------------
// Waiting and processes
// ---------------------------------------------------------------------------

/// Polls `condition` every 50ms until it holds (true) or `timeout` passes (false).
pub fn poll(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Like `poll`, but panics with `what` on timeout.
pub fn wait_until(timeout: Duration, what: &str, condition: impl FnMut() -> bool) {
    assert!(poll(timeout, condition), "timed out waiting until {what}");
}

/// Waits for `path` to exist with non-empty contents, and returns them.
pub fn wait_for_file(path: &Path) -> String {
    let mut contents = String::new();
    let found = poll(Duration::from_secs(15), || {
        contents = fs::read_to_string(path).unwrap_or_default();
        !contents.is_empty()
    });
    assert!(found, "{} was never written", path.display());
    contents
}

/// Lines in `path`, 0 if it does not exist.
pub fn line_count(path: &Path) -> usize {
    fs::read_to_string(path).map(|s| s.lines().count()).unwrap_or(0)
}

/// Reads a pid a script wrote with `echo $$ > file`.
pub fn read_pid(path: &Path) -> i32 {
    wait_for_file(path)
        .lines()
        .last()
        .unwrap()
        .trim()
        .parse()
        .expect("pid file holds no pid")
}

pub fn pid_alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

pub fn wait_for_exit(pid: i32, timeout: Duration) -> bool {
    poll(timeout, || !pid_alive(pid))
}

pub fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// A name no other test (or earlier run) uses. Services share the user's systemd, so
/// their names must be unique across processes as well.
pub fn unique(prefix: &str) -> String {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    format!(
        "{prefix}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

// ---------------------------------------------------------------------------
// systemd
// ---------------------------------------------------------------------------

/// True if a user systemd instance is reachable.
pub fn user_sysd_available() -> bool {
    Command::new("systemctl")
        .args(["--user", "show-environment"])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

/// `systemctl --user show -p <property> --value <name>.service`.
pub fn unit_property(name: &str, property: &str) -> String {
    let out = Command::new("systemctl")
        .args(["--user", "show", "-p", property, "--value"])
        .arg(format!("{name}.service"))
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

pub fn active_state(name: &str) -> String {
    unit_property(name, "ActiveState")
}

pub fn unit_file_state(name: &str) -> String {
    unit_property(name, "UnitFileState")
}

pub fn n_restarts(name: &str) -> u32 {
    unit_property(name, "NRestarts").parse().unwrap_or(0)
}

pub fn systemctl(args: &[&str]) {
    let out = Command::new("systemctl").arg("--user").args(args).output().unwrap();
    assert!(
        out.status.success(),
        "systemctl --user {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Deletes a service (unit file, session file, systemd state) when dropped, so a failing
/// test does not leave units behind in the user's systemd.
pub struct ServiceGuard<'a> {
    h: &'a Harness,
    pub name: String,
}

impl<'a> ServiceGuard<'a> {
    pub fn new(h: &'a Harness, name: &str) -> Self {
        Self {
            h,
            name: name.to_owned(),
        }
    }
}

impl Drop for ServiceGuard<'_> {
    fn drop(&mut self) {
        let _ = self.h.raw(&["service", "delete", &self.name]);
    }
}

/// Waits until `list` shows service `name` as running, which is when its windows exist.
/// systemd reports the unit active a moment before that.
pub fn wait_for_service_running(h: &Harness, name: &str) {
    wait_until(Duration::from_secs(15), &format!("{name} is listed as running"), || {
        h.list_line(name)
            .is_some_and(|line| line.contains("[service, running,"))
    });
}
