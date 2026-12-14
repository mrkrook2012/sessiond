use std::path::PathBuf;

use crate::ids::{RunId, SessionId, TerminalId, WindowId};
use crate::ipc::protocol::{SessionInfo, SessionLookup, SysdAction, SysdWaitStatus, TerminalUpdate};
use crate::shell::Environment;

#[tarpc::service]
pub trait DaemonService {
    /// A terminal's screen, scrolled `scrollback` lines back into its history (0 = live).
    /// `data` is empty if the screen has not changed since generation `since` (0 = always send).
    async fn get_wanted_data(
        terminal_id: TerminalId,
        scrollback: u32,
        since: u64,
    ) -> Result<TerminalUpdate, String>;

    /// Initialize the daemon connection.
    async fn start(rows: u16, cols: u16);

    /// Update terminal dimensions.
    async fn update_screen_size(rows: u16, cols: u16);

    /// Create a new ephemeral session. Its shells get `env` on top of the daemon's environment.
    async fn create_session(
        working_dir: String,
        command: Option<String>,
        name: Option<String>,
        env: Environment,
    ) -> Result<Vec<SessionInfo>, String>;

    /// Create a new systemd-backed session. Its shells get `env` on top of the daemon's
    /// environment, every time the service starts.
    async fn create_sysd_session(
        working_dir: String,
        command: String,
        name: String,
        env: Environment,
    ) -> Result<Vec<SessionInfo>, String>;

    /// Delete a systemd session by name: disables and stops the unit, and removes its
    /// `.service` and `.yaml` files. Returns the removed files.
    async fn delete_sysd_session(name: String) -> Result<Vec<PathBuf>, String>;

    /// Stop sending terminal updates for the current session.
    async fn exit_session() -> Vec<SessionInfo>;

    /// Kill a session.
    async fn kill_session(id: SessionId) -> Vec<SessionInfo>;

    /// Write bytes to a terminal.
    async fn write_terminal(terminal_id: TerminalId, data: Vec<u8>) -> Result<(), String>;

    /// List all sessions.
    async fn list_sessions() -> Vec<SessionInfo>;

    /// Resolve a session name to its id, or suggest similar names if there is no such session.
    async fn session_id_by_name(name: String) -> SessionLookup;

    /// Create a window in a session.
    async fn create_window(id: SessionId) -> Result<SessionInfo, String>;

    /// Open a session.
    async fn open_session(id: SessionId) -> Result<SessionInfo, String>;

    /// Change the currently selected window.
    async fn change_window(window_id: WindowId) -> Result<(), String>;

    /// Kill a window. Returns the session afterwards, or `None` if that was its last window
    /// and the session ended with it.
    async fn kill_window(id: SessionId, window_id: WindowId) -> Result<Option<SessionInfo>, String>;

    /// Export a session as a systemd service.
    async fn export_session_to_sysd(id: SessionId) -> Result<(), String>;

    /// Start a session from a YAML file.
    async fn start_session_from_file(file_path: PathBuf) -> Result<(), String>;

    /// Stop the daemon.
    async fn kill_daemon();

    /// Export a session to a YAML file.
    async fn export_session_to_file(id: SessionId, working_dir: PathBuf)
    -> Result<PathBuf, String>;

    /// Execute a systemd action on a session.
    async fn execute_sysd_action(
        id: SessionId,
        sysd_action: SysdAction,
    ) -> Result<Vec<SessionInfo>, String>;

    /// Start a systemd session from a YAML file. Returns the id of this run.
    async fn start_sysd_session_from_file(file_path: PathBuf) -> Result<RunId, String>;

    /// Waits up to `timeout_ms` for run `run` of sysd session `name` to end, or for one of
    /// its tracked commands to exit. Returns `Running` on timeout.
    async fn wait_sysd_session(
        name: String,
        run: RunId,
        timeout_ms: u64,
    ) -> Result<SysdWaitStatus, String>;

    /// Stop a systemd session. Returns once its processes are gone, which can take up to
    /// `STOP_GRACE`: a running command gets time to shut down cleanly.
    async fn stop_sysd_session(id: SessionId) -> Result<(), String>;

    /// Save the current windows of a running systemd session to the YAML file its unit
    /// starts from. Returns that file.
    async fn update_sysd_session(id: SessionId) -> Result<PathBuf, String>;

    /// The daemon's version (`crate::VERSION`). Clients compare it with their own and hand
    /// the command over to the daemon's binary if they differ; see `cli::delegate_to_daemon`.
    ///
    /// Must stay where it is: tarpc numbers requests by their position in this trait, so
    /// this is how a client of any later version recognises a daemon of this one. New
    /// requests go below it.
    async fn version() -> String;
}
