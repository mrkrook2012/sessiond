//! The TUI's background tasks: the worker that carries out [`Command`]s over RPC, the
//! poller that fetches the visible terminal's screen, and the timer that keeps the session
//! list fresh. The UI thread never waits on the daemon; it only queues commands.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use color_eyre::eyre::Result;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::frontend::session_list::{action_done, new_session};
use crate::frontend::state::{AppState, lock};
use crate::ids::{SessionId, TerminalId, WindowId};
use crate::ipc::client::DaemonClient;
use crate::ipc::protocol::SysdAction;

/// How long the poller sleeps when there is no visible terminal.
const POLL_IDLE: Duration = Duration::from_millis(50);
/// How long the poller sleeps after a request that returned no new data (avoids a hot
/// loop if `get_wanted_data` returns immediately).
const POLL_EMPTY_BACKOFF: Duration = Duration::from_millis(10);
/// How long the poller sleeps after an RPC error.
const POLL_ERROR_BACKOFF: Duration = Duration::from_millis(250);
/// How often the session list is refreshed, so service states changed elsewhere
/// (systemctl, a tracked command restarting its service, another client) show up.
const LIST_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

/// Work for the worker task. It runs them strictly in order, which matters for things
/// like terminal input and window switching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    ListSessions,
    CreateSession {
        working_dir: String,
        /// `None`: the daemon picks a random name.
        name: Option<String>,
    },
    OpenSession {
        id: SessionId,
    },
    KillSession {
        id: SessionId,
    },
    /// Stop and disable a systemd session and remove its unit file and YAML, so it does
    /// not come back when the daemon or systemd restarts.
    DeleteService {
        name: String,
    },
    ExitSession,
    CreateWindow {
        id: SessionId,
    },
    KillWindow {
        id: SessionId,
        window_id: WindowId,
        /// Window that should be focused once the kill has completed.
        focus_after: Option<WindowId>,
    },
    ChangeWindow {
        window_id: WindowId,
    },
    WriteTerminal {
        terminal_id: TerminalId,
        data: Vec<u8>,
    },
    UpdateScreenSize {
        rows: u16,
        cols: u16,
    },
    ExportSessionToSysd {
        id: SessionId,
        /// For the status line.
        name: String,
    },
    ExportSessionToFile {
        id: SessionId,
        working_dir: PathBuf,
    },
    /// Save the systemd session's current windows to the file its unit starts from.
    UpdateService {
        id: SessionId,
        /// For the status line.
        name: String,
    },
    /// Start / stop / restart / enable / disable a systemd session.
    SysdAction {
        id: SessionId,
        /// For the status line.
        name: String,
        action: SysdAction,
    },
}

/// Runs queued commands one at a time, in order, and applies their results.
///
/// Except the ones that wait for systemd: a service stop gives the service's processes
/// time to shut down, which can take a while, and the queue also carries the keys typed
/// into terminals. Those run alongside, so the TUI stays usable meanwhile.
pub async fn run_worker(
    client: Arc<DaemonClient>,
    state: Arc<Mutex<AppState>>,
    mut rx: UnboundedReceiver<Command>,
) {
    while let Some(cmd) = rx.recv().await {
        if waits_for_systemd(&cmd) {
            let (client, state) = (client.clone(), state.clone());
            tokio::spawn(async move { run_command(&client, &state, cmd).await });
        } else {
            run_command(&client, &state, cmd).await;
        }
    }
}

fn waits_for_systemd(cmd: &Command) -> bool {
    matches!(cmd, Command::SysdAction { .. } | Command::DeleteService { .. })
}

async fn run_command(client: &DaemonClient, state: &Mutex<AppState>, cmd: Command) {
    if let Err(e) = handle_command(client, state, cmd).await {
        tracing::warn!("Command failed: {e:#}");
        // In the status line: printing would scribble over the TUI.
        lock(state).error(format!("{e:#}"));
    }
}

async fn handle_command(client: &DaemonClient, state: &Mutex<AppState>, cmd: Command) -> Result<()> {
    match cmd {
        Command::ListSessions => {
            let sessions = client.list_sessions().await?;
            lock(state).apply_session_list(sessions);
        }

        Command::CreateSession { working_dir, name } => {
            let before: Vec<SessionId> = lock(state).sessions.iter().map(|s| s.id).collect();
            let sessions = client
                .create_session(working_dir, None, name, crate::shell::capture_environment())
                .await?;
            // The RPC only returns the list: the new session is the one that was not there.
            let newest = new_session(&before, &sessions);
            lock(state).apply_session_list(sessions);
            if let Some(id) = newest {
                let info = client.open_session(id).await?;
                lock(state).apply_session_info(info);
            }
        }

        Command::OpenSession { id } => {
            let info = client.open_session(id).await?;
            lock(state).apply_session_info(info);
        }

        Command::KillSession { id } => {
            let sessions = client.kill_session(id).await?;
            let mut st = lock(state);
            let name = st.sessions.iter().find(|s| s.id == id).map(|s| s.name.clone());
            st.apply_session_list(sessions);
            if let Some(name) = name {
                st.info(format!("Killed '{name}'"));
            }
        }

        Command::DeleteService { name } => {
            // Takes as long as the service needs to stop.
            lock(state).pending(format!("Deleting service '{name}'..."));
            client.delete_sysd_session(name.clone()).await?;
            let sessions = client.list_sessions().await?;
            let mut st = lock(state);
            st.apply_session_list(sessions);
            st.info(format!("Deleted service '{name}'"));
        }

        Command::ExitSession => {
            let sessions = client.exit_session().await?;
            lock(state).apply_session_list(sessions);
        }

        Command::CreateWindow { id } => {
            let info = client.create_window(id).await?;
            let last = info.windows_info.len().saturating_sub(1);
            let new_window = {
                let mut st = lock(state);
                st.apply_session_info(info);
                // Like tmux: the new window is the one you want to type in.
                st.select_window(last)
            };
            if let Some(window_id) = new_window {
                client.change_window(window_id).await?;
            }
        }

        Command::KillWindow { id, window_id, focus_after } => {
            let info = match client.kill_window(id, window_id).await {
                Ok(info) => Some(info),
                // That was the last window, so the session is gone and the daemon has no
                // info left to return (daemon.rs `handle_kill_window`). Not an error here.
                Err(_) if focus_after.is_none() => None,
                Err(e) => return Err(e),
            };
            if let Some(next) = focus_after {
                client.change_window(next).await?;
            }
            let Some(info) = info.filter(|info| !info.windows_info.is_empty()) else {
                // Last window gone: the session is closed. Refreshing the list also drops
                // us back to it.
                let sessions = client.list_sessions().await?;
                lock(state).apply_session_list(sessions);
                return Ok(());
            };
            let mut st = lock(state);
            st.apply_session_info(info);
            if let Some(next) = focus_after {
                st.focus_window(next);
            }
        }

        Command::ChangeWindow { window_id } => {
            client.change_window(window_id).await?;
        }

        Command::WriteTerminal { terminal_id, data } => {
            client.write_terminal(terminal_id, data).await?;
        }

        Command::UpdateScreenSize { rows, cols } => {
            client.update_screen_size(rows, cols).await?;
        }

        Command::ExportSessionToSysd { id, name } => {
            client.export_session_to_sysd(id).await?;
            let sessions = client.list_sessions().await?;
            let mut st = lock(state);
            st.apply_session_list(sessions);
            st.info(format!("'{name}' is now a systemd service"));
        }

        Command::ExportSessionToFile { id, working_dir } => {
            let path = client.export_session_to_file(id, working_dir).await?;
            lock(state).info(format!("Exported to {}", path.display()));
        }

        Command::UpdateService { id, name } => {
            let path = client.update_sysd_session(id).await?;
            lock(state).info(format!("Saved layout of '{name}' to {}", path.display()));
        }

        Command::SysdAction { id, name, action } => {
            // The reply comes once systemd has finished the job.
            let sessions = client.execute_sysd_action(id, action).await?;
            let mut st = lock(state);
            st.apply_session_list(sessions);
            st.info(format!("{} service '{name}'", action_done(action)));
        }
    }
    Ok(())
}

/// Continuously asks for the screen of whichever terminal is visible, and shows it.
///
/// Each request carries the generation of the last screen received, so the daemon only
/// sends the screen again once it changed; unchanged screens come back empty and the
/// poller backs off briefly.
pub async fn run_terminal_poller(client: Arc<DaemonClient>, state: Arc<Mutex<AppState>>) {
    // What the last screen received was for: (terminal, scrollback), and its generation.
    let mut shown: Option<(TerminalId, u32)> = None;
    let mut generation = 0;
    loop {
        // Never hold the lock across an await.
        let (terminal_id, scrollback, quit) = {
            let st = lock(&state);
            (st.current_terminal_id(), st.scrollback, st.should_quit)
        };
        if quit {
            break;
        }
        let Some(terminal_id) = terminal_id else {
            tokio::time::sleep(POLL_IDLE).await;
            continue;
        };

        // Another terminal, or another part of its history: ask for the full screen.
        let since = if shown == Some((terminal_id, scrollback)) { generation } else { 0 };

        match client.get_wanted_data(terminal_id, scrollback, since).await {
            Ok(update) => {
                let empty = update.data.is_empty();
                shown = Some((terminal_id, scrollback));
                generation = update.generation;
                lock(&state).update_screen(&update, scrollback);
                if empty {
                    tokio::time::sleep(POLL_EMPTY_BACKOFF).await;
                }
            }
            Err(e) => {
                lock(&state).error(format!("{e:#}"));
                tokio::time::sleep(POLL_ERROR_BACKOFF).await;
            }
        }
    }
}

/// Refreshes the session list every `LIST_REFRESH_INTERVAL` until the UI quits.
///
/// Goes through the worker queue like every other request, so a refresh can never
/// overtake (or be overtaken by) an action the user just took.
pub async fn run_list_refresher(state: Arc<Mutex<AppState>>, tx: UnboundedSender<Command>) {
    let mut interval = tokio::time::interval(LIST_REFRESH_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        if lock(&state).should_quit || tx.send(Command::ListSessions).is_err() {
            break;
        }
    }
}
