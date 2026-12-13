use clap::{Parser, Subcommand};
use color_eyre::Result;
use color_eyre::eyre::eyre;
use tracing::info;

use std::fs;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use crate::ids::SessionId;
use crate::ipc::client::DaemonClient;
use crate::backend::terminal::virtual_terminal::STOP_GRACE;
use crate::ipc::consts::{LEGACY_SOCKET_PATH, socket_path, using_default_socket};
use crate::ipc::protocol::{SessionInfo, SessionLookup, SysdAction, SysdWaitStatus};

// ---------------------------------------------------------------------------
// CLI definition
// ---------------------------------------------------------------------------

#[derive(Parser)]
#[command(name = "sessiond")]
#[command(about = "A daemon and terminal manager", version)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// -v info, -vv debug, -vvv trace; -q errors only. RUST_LOG overrides this.
    #[command(flatten)]
    pub verbose: clap_verbosity_flag::Verbosity<clap_verbosity_flag::WarnLevel>,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Starts a new session running the given command
    Run {
        /// Create a sysd session (a systemd service) running the command instead of an
        /// ephemeral session
        #[arg(long, alias = "systemd")]
        sysd: bool,

        /// Name of the session (random if omitted)
        #[arg(short, long)]
        name: Option<String>,

        /// The command to run. A single argument is a shell command line, so
        /// `run "make && ./serve"` works; several arguments are a command and its
        /// arguments, passed on exactly as given (`run sh -c 'sleep 300'`).
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Lists all active sessions
    List {
        /// Print only the names, one per line
        #[arg(long)]
        names: bool,

        /// Only list systemd-based sessions
        #[arg(long)]
        services: bool,
    },
    /// Opens the TUI attached to one session; detaching (Ctrl-b d) exits
    Attach { name: String },
    /// Kills a session by name, or all sessions with --all
    Kill {
        name: Option<String>,

        #[arg(long, conflicts_with = "name", required_unless_present = "name")]
        all: bool,
    },
    /// Manages systemd-based sessions
    Service {
        #[command(subcommand)]
        action: ServiceCommands,
    },
    /// Exports an ephemeral session to a config file, or with --sysd turns it into a
    /// systemd service
    Export {
        name: String,

        #[arg(short, long, value_hint = clap::ValueHint::DirPath)]
        dir: Option<PathBuf>,

        /// Turn the session into a (stopped) systemd service instead of writing a file.
        /// The session's processes are stopped; start the service to run them again
        #[arg(long, alias = "systemd", conflicts_with = "dir")]
        sysd: bool,
    },
    /// Adds windows to a session and closes them
    Window {
        #[command(subcommand)]
        action: WindowCommands,
    },
    /// Starts an ephemeral session from a config file
    Import {
        #[arg(value_hint = clap::ValueHint::FilePath)]
        file: PathBuf,
    },
    /// Manages the daemon process
    Daemon {
        #[command(subcommand)]
        action: DaemonCommands,
    },
    /// Prints a shell completion script.
    ///
    /// fish: sessiond completions fish > ~/.config/fish/completions/sessiond.fish
    Completions { shell: CompletionShell },

    // Internal commands, invoked by the generated systemd units. The `systemd` aliases keep
    // unit files written by older versions working.
    #[command(name = "__internal-sysd-start", alias = "__internal-systemd-start", hide = true)]
    InternalSysdStart { config: PathBuf },
    #[command(name = "__internal-sysd-stop", alias = "__internal-systemd-stop", hide = true)]
    InternalSysdStop { name: String },
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum CompletionShell {
    Fish,
}

#[derive(Subcommand)]
pub enum ServiceCommands {
    /// Starts the service
    Start { name: String },
    /// Stops the service
    Stop { name: String },
    /// Restarts the service
    Restart { name: String },
    /// Enables the service at boot
    Enable { name: String },
    /// Disables the service at boot
    Disable { name: String },
    /// Saves the running service's current windows to its session file, so the next
    /// (re)start brings them back
    Update { name: String },
    /// Deletes the systemd-managed session
    Delete { name: String },
}

#[derive(Subcommand)]
pub enum WindowCommands {
    /// Opens a new window in a session, running a command if one is given (like `run`)
    New {
        session: String,

        /// The command to run in the window's shell. A single argument is a shell command
        /// line; several arguments are a command and its arguments, passed on exactly.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Closes a window of a session, by its number (1 is the first). Closing the last
    /// window ends the session
    Kill { session: String, number: usize },
}

#[derive(Subcommand)]
pub enum DaemonCommands {
    /// Runs the daemon (in the foreground)
    Start,
    /// Stops the daemon and waits until it has exited
    Stop,
    /// Exits with code 0 if the daemon is running, 1 otherwise
    Status,
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

/// Runs a CLI command. `daemon start` is not handled here, because it runs the
/// daemon itself and belongs to whatever owns the daemon entry point (main).
pub async fn dispatch(command: Commands) -> Result<()> {
    match command {
        Commands::Run { sysd, name, command } => handle_run(sysd, name, command).await,
        Commands::List { names, services } => handle_list_sessions(names, services).await,
        Commands::Attach { .. } => Err(eyre!("`attach` must be handled by the caller")),
        Commands::Kill { name: _, all: true } => handle_kill_all_sessions().await,
        Commands::Kill { name: Some(name), .. } => handle_kill_session(name).await,
        Commands::Kill { name: None, .. } => Err(eyre!("Specify a session name or --all")),
        Commands::Service { action } => handle_service(action).await,
        Commands::Export { name, sysd: true, .. } => handle_export_to_sysd(name).await,
        Commands::Export { name, dir, .. } => handle_export_session(name, dir).await,
        Commands::Window { action } => match action {
            WindowCommands::New { session, command } => handle_window_new(session, command).await,
            WindowCommands::Kill { session, number } => handle_window_kill(session, number).await,
        },
        Commands::Import { file } => handle_import(file).await,
        Commands::Daemon { action } => match action {
            DaemonCommands::Start => Err(eyre!("`daemon start` must be handled by the caller")),
            DaemonCommands::Stop => handle_daemon_stop().await,
            DaemonCommands::Status => handle_daemon_status(),
        },
        Commands::Completions { shell } => {
            print_completions(shell);
            Ok(())
        }
        Commands::InternalSysdStart { config } => handle_internal_sysd_start(config).await,
        Commands::InternalSysdStop { name } => handle_internal_sysd_stop(name).await,
    }
}

// ---------------------------------------------------------------------------
// Version handover
// ---------------------------------------------------------------------------

/// Set when a command was handed over to the daemon's binary, so it is not handed over again.
pub const DELEGATED_ENV_VAR: &str = "SESSIOND_DELEGATED";

/// Hands this command over to the binary of the running daemon, if that is another version.
///
/// After a package update, the daemon (and with it every session and service) keeps
/// running the old version until it is restarted, normally at the next boot. Meanwhile
/// everything that runs `sessiond` gets the new binary: the user, and the `ExecStart` /
/// `ExecStop` of every service unit. The two versions may not speak the same protocol, so
/// the command is run by the daemon's own binary instead, through `/proc/<pid>/exe`, which
/// still works after the file was replaced. Returns only if nothing was handed over.
///
/// Also finds a daemon of version 1.0.1 or older, which listens on the old shared socket.
pub async fn delegate_to_daemon() -> Result<()> {
    use std::os::unix::process::CommandExt;

    if std::env::var_os(DELEGATED_ENV_VAR).is_some() {
        return Ok(());
    }
    let Some(pid) = other_version_daemon_pid().await else {
        return Ok(());
    };

    let exe = PathBuf::from(format!("/proc/{pid}/exe"));
    let mut args = std::env::args_os();
    let arg0 = args.next().unwrap_or_else(|| BIN_NAME.into());
    info!("Handing the command over to the daemon's binary ({})", exe.display());

    let error = Command::new(&exe)
        .arg0(arg0)
        .args(args)
        .env(DELEGATED_ENV_VAR, "1")
        .exec();
    Err(eyre!(
        "The daemon runs another version of {BIN_NAME}, and its binary ({}) could not be run: \
         {error}. Restart the daemon with `{BIN_NAME} daemon stop` (this stops all sessions)",
        exe.display()
    ))
}

/// The pid of this user's daemon if it runs another version than this binary.
async fn other_version_daemon_pid() -> Option<i32> {
    if daemon_running() {
        let rpc = DaemonClient::connect().await.ok()?;
        return match rpc.version().await {
            Ok(version) if version == crate::VERSION => None,
            Ok(version) => {
                info!("The daemon runs version {version}, this is {}", crate::VERSION);
                rpc.daemon_pid()
            }
            // A daemon from before version requests existed.
            Err(e) => {
                info!("The daemon did not report its version ({e:#}), so it is an older one");
                rpc.daemon_pid()
            }
        };
    }

    // Version 1.0.1 and older listen on a socket in /tmp. Connecting checks that it is ours.
    if using_default_socket() && std::os::unix::net::UnixStream::connect(LEGACY_SOCKET_PATH).is_ok() {
        let rpc = DaemonClient::connect_to(std::path::Path::new(LEGACY_SOCKET_PATH)).await.ok()?;
        info!("A daemon of version 1.0.1 or older is running");
        return rpc.daemon_pid();
    }
    None
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A random human readable name (`banana-harbor`) that none of `sessions` uses.
pub fn generate_random_name(sessions: &[SessionInfo]) -> String {
    crate::names::random_name(|name| {
        sessions
            .iter()
            .any(|session| session.name.eq_ignore_ascii_case(name))
    })
}

pub use crate::shell::quote as shell_quote;

/// The command line `run` types into the terminal.
///
/// One argument already is a command line (`run "echo hello && echo world"`), so it is used
/// as is: quoting it would make the shell look for a program with that whole name. Several
/// arguments are a command and its arguments, so each is quoted to reach it unchanged.
pub fn command_line(args: &[String]) -> String {
    match args {
        [line] => line.clone(),
        args => shell_join(args),
    }
}

/// Turn argv into one command line for the terminal.
pub fn shell_join(args: &[String]) -> String {
    args.iter().map(|arg| shell_quote(arg)).collect::<Vec<_>>().join(" ")
}

/// True if a daemon is accepting connections on the socket.
pub fn daemon_running() -> bool {
    std::os::unix::net::UnixStream::connect(socket_path()).is_ok()
}

/// Connect to the running daemon using tarpc.
async fn connect() -> Result<DaemonClient> {
    if !daemon_running() {
        return Err(eyre!("Daemon not running."));
    }

    DaemonClient::connect().await
}

/// The session with this id, if the daemon still has it.
async fn session_info(rpc: &DaemonClient, id: SessionId) -> Result<Option<SessionInfo>> {
    Ok(rpc.list_sessions().await?.into_iter().find(|session| session.id == id))
}

/// True if the session is a service that is not running.
async fn service_stopped(rpc: &DaemonClient, id: SessionId) -> Result<bool> {
    Ok(session_info(rpc, id)
        .await?
        .and_then(|session| session.sysd_data)
        .is_some_and(|sysd| !sysd.running))
}

/// `path` made absolute (the daemon has its own working directory), checked to be a
/// directory or a file.
fn absolute_path(path: &std::path::Path, dir: bool) -> Result<PathBuf> {
    let (invalid, wrong_kind) = if dir {
        ("Invalid export directory", "Export path is not a directory")
    } else {
        ("Failed to get absolute path for", "Config path is not a file")
    };
    let absolute =
        fs::canonicalize(path).map_err(|e| eyre!("{invalid} {}: {e}", path.display()))?;
    if (dir && !absolute.is_dir()) || (!dir && !absolute.is_file()) {
        return Err(eyre!("{wrong_kind}: {}", absolute.display()));
    }
    Ok(absolute)
}

/// Polls every 50 ms until `done` returns true, or fails with `timeout_error` at `deadline`.
async fn poll_until(
    deadline: Instant,
    timeout_error: &str,
    mut done: impl FnMut() -> Result<bool>,
) -> Result<()> {
    while !done()? {
        if Instant::now() >= deadline {
            return Err(eyre!("{timeout_error}"));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

/// Find a session by name. Returns its id and its own name (which may differ in case from
/// `name`). If there is no such session, the error suggests similar names.
async fn find_session(rpc: &DaemonClient, name: &str) -> Result<(SessionId, String)> {
    match rpc.session_id_by_name(name).await? {
        SessionLookup::Found { id, name } => Ok((id, name)),
        SessionLookup::NotFound { similar } => Err(eyre!(session_not_found_message(name, &similar))),
    }
}

/// `Session not found: 'x'`, followed by a hint: the similar names, or how to list sessions.
pub fn session_not_found_message(name: &str, similar: &[String]) -> String {
    let hint = match similar {
        [] => format!("Run `{} list` to see all sessions.", env!("CARGO_PKG_NAME")),
        [only] => format!("Did you mean '{only}'?"),
        [rest @ .., last] => {
            let rest: Vec<String> = rest.iter().map(|name| format!("'{name}'")).collect();
            format!("Did you mean {} or '{last}'?", rest.join(", "))
        }
    };
    format!("Session not found: '{name}'\n{hint}")
}

/// Start the daemon in the background if necessary and wait until it accepts
/// connections. Progress messages go to stderr.
pub async fn ensure_daemon_running() -> Result<()> {
    if daemon_running() {
        return Ok(());
    }

    info!("Daemon not running, starting it");

    // stdout and stderr share one file, so panics land next to the log lines.
    let (log_file, log_path) = crate::logging::open_log_file(crate::logging::DAEMON_LOG)?;
    let stderr = log_file.try_clone()?;

    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["daemon", "start"])
        .args(crate::logging::verbosity_args())
        .stdin(std::process::Stdio::null())
        .stdout(log_file)
        .stderr(stderr)
        // Not the directory we were run from: the daemon must not keep it busy (an
        // unmountable drive), and sessions get their directory explicitly anyway.
        .current_dir("/");
    detach(&mut command);
    let mut child = command
        .spawn()
        .map_err(|e| eyre!("Error while starting daemon: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(5);
    poll_until(deadline, "Daemon failed to start in time", || {
        if daemon_running() {
            return Ok(true);
        }
        match child.try_wait()? {
            Some(status) => Err(eyre!(
                "Daemon exited during startup ({status}). See {}",
                log_path.display()
            )),
            None => Ok(false),
        }
    })
    .await?;

    info!("Daemon started");
    Ok(())
}

/// Runs `command` in a session of its own, without a controlling terminal. The daemon
/// outlives whatever started it: closing the terminal sends SIGHUP to the terminal's
/// session and its foreground job, and Ctrl+C sends SIGINT to the job. Neither may
/// reach the daemon and, with it, every session.
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    // SAFETY: setsid is async-signal-safe, so it may be called between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

// ---------------------------------------------------------------------------
// General commands
// ---------------------------------------------------------------------------

async fn handle_run(sysd: bool, name: Option<String>, command: Vec<String>) -> Result<()> {
    ensure_daemon_running().await?;
    let rpc = connect().await?;

    let name = match name {
        Some(name) => name,
        None => generate_random_name(&rpc.list_sessions().await?),
    };
    let command = command_line(&command);

    // The daemon has its own working directory and environment, so send ours explicitly:
    // a command that works here must work the same in the session.
    let working_dir = std::env::current_dir()?.to_string_lossy().into_owned();
    let env = crate::shell::capture_environment();

    let kind = if sysd { "systemd service" } else { "session" };
    info!("Starting {kind} '{name}' running: {command}");

    if sysd {
        rpc.create_sysd_session(working_dir, Some(command), Some(name.clone()), env).await?;

        // The daemon starts the unit through systemd; its ExecStart then spawns the windows.
        let (id, _) = find_session(&rpc, &name).await?;
        rpc.execute_sysd_action(id, SysdAction::Start).await?;
    } else {
        rpc.create_session(working_dir, Some(command), Some(name.clone()), env).await?;
    }

    println!("Started {kind} '{name}'");
    Ok(())
}

async fn handle_list_sessions(names_only: bool, services_only: bool) -> Result<()> {
    let rpc = connect().await?;
    let mut sessions = rpc.list_sessions().await?;
    if services_only {
        sessions.retain(|session| session.sysd_data.is_some());
    }

    if names_only {
        for session in sessions {
            println!("{}", session.name);
        }
    } else if sessions.is_empty() {
        println!("No active sessions.");
    } else {
        println!("Active sessions:");

        for session in sessions {
            match session.sysd_data {
                Some(sysd) => println!(
                    "- {} [service, {}, {}]",
                    session.name,
                    if sysd.running { "running" } else { "stopped" },
                    if sysd.enabled { "enabled" } else { "disabled" },
                ),
                None => println!("- {}", session.name),
            }
        }
    }

    Ok(())
}

/// The session `attach <name>` opens. Checked before the TUI takes over the terminal,
/// so a typo or a stopped service is reported as a normal error.
pub async fn resolve_attach_target(name: &str) -> Result<SessionId> {
    let rpc = connect().await?;
    let (id, name) = find_session(&rpc, name).await?;

    if service_stopped(&rpc, id).await? {
        return Err(eyre!(
            "Service '{name}' is stopped. Start it with `{} service start {name}`",
            env!("CARGO_PKG_NAME")
        ));
    }

    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(eyre!("`attach` needs a terminal to show session '{name}' in"));
    }

    Ok(id)
}

async fn handle_kill_session(name: String) -> Result<()> {
    let rpc = connect().await?;
    let (id, name) = find_session(&rpc, &name).await?;

    rpc.kill_session(id).await?;
    println!("Killed session: {name}");
    Ok(())
}

async fn handle_kill_all_sessions() -> Result<()> {
    let rpc = connect().await?;

    // Wait for every response so that all sessions are actually killed.
    for session in rpc.list_sessions().await? {
        rpc.kill_session(session.id).await?;
    }

    println!("Killed all active sessions");
    Ok(())
}

// ---------------------------------------------------------------------------
// Window commands
// ---------------------------------------------------------------------------

async fn handle_window_new(session: String, command: Vec<String>) -> Result<()> {
    let rpc = connect().await?;
    let (id, name) = find_session(&rpc, &session).await?;

    let info = rpc.create_window(id).await?;
    let window = info.windows_info.len();

    // A new window is a shell, like one opened in the TUI; the command is typed into it,
    // so the shell's integration sees it as the window's command (and an export keeps it).
    if !command.is_empty() {
        let terminal = info
            .windows_info
            .last()
            .ok_or_else(|| eyre!("Session '{name}' has no windows after adding one"))?
            .terminal_id;
        let line = command_line(&command);
        info!("Running in window {window} of '{name}': {line}");
        rpc.write_terminal(terminal, format!("{line}\r").into_bytes()).await?;
    }

    println!("Added window {window} to session '{name}'");
    Ok(())
}

async fn handle_window_kill(session: String, number: usize) -> Result<()> {
    let rpc = connect().await?;
    let (id, name) = find_session(&rpc, &session).await?;

    let windows = session_info(&rpc, id)
        .await?
        .map(|session| session.windows_info)
        .unwrap_or_default();
    let window = match number.checked_sub(1).and_then(|index| windows.get(index)) {
        Some(window) => window.window_id,
        None if windows.is_empty() => {
            return Err(eyre!("Session '{name}' has no windows (a stopped service?)"));
        }
        None => {
            return Err(eyre!(
                "Session '{name}' has no window {number}; its windows are 1 to {}",
                windows.len()
            ));
        }
    };

    let last = windows.len() == 1;
    match rpc.kill_window(id, window).await {
        Ok(_) => println!("Closed window {number} of session '{name}'"),
        // The session ended with its last window, so there is nothing left to report on.
        Err(_) if last && find_session(&rpc, &name).await.is_err() => {
            println!("Closed window {number}, the last one: session '{name}' ended");
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Service commands (systemd-based sessions)
// ---------------------------------------------------------------------------

async fn handle_service(action: ServiceCommands) -> Result<()> {
    let rpc = connect().await?;
    let (name, sysd_action, past_tense) = match action {
        ServiceCommands::Delete { name } => {
            // By name, so leftovers the daemon never registered can be deleted too.
            let removed = rpc.delete_sysd_session(name.clone()).await?;
            println!("Deleted service: {name}");
            for file in removed {
                println!("  removed {}", file.display());
            }
            return Ok(());
        }
        ServiceCommands::Update { name } => {
            let (id, name) = find_session(&rpc, &name).await?;
            let path = rpc.update_sysd_session(id).await?;
            println!("Updated service: {name}");
            println!("  wrote {}", path.display());
            return Ok(());
        }
        ServiceCommands::Start { name } => (name, SysdAction::Start, "Started"),
        ServiceCommands::Stop { name } => (name, SysdAction::Stop, "Stopped"),
        ServiceCommands::Restart { name } => (name, SysdAction::Restart, "Restarted"),
        ServiceCommands::Enable { name } => (name, SysdAction::Enable, "Enabled"),
        ServiceCommands::Disable { name } => (name, SysdAction::Disable, "Disabled"),
    };

    let (id, name) = find_session(&rpc, &name).await?;
    // The daemon rejects this for non-systemd sessions.
    rpc.execute_sysd_action(id, sysd_action).await?;
    println!("{past_tense} service: {name}");
    Ok(())
}

// ---------------------------------------------------------------------------
// Export / import (ephemeral sessions)
// ---------------------------------------------------------------------------

async fn handle_export_session(name: String, dir: Option<PathBuf>) -> Result<()> {
    let rpc = connect().await?;

    let export_dir = match dir {
        Some(dir) => absolute_path(&dir, true)?,
        None => std::env::current_dir()?,
    };
    let (id, name) = find_session(&rpc, &name).await?;
    let path = rpc.export_session_to_file(id, export_dir).await?;
    println!("Exported session '{name}' to {}", path.display());
    Ok(())
}

async fn handle_export_to_sysd(name: String) -> Result<()> {
    let rpc = connect().await?;
    let (id, name) = find_session(&rpc, &name).await?;

    // The daemon rejects sessions that already are services, and names systemd has taken.
    rpc.export_session_to_sysd(id).await?;

    // The service is known by its unit name, which is the session name in lowercase.
    let service = crate::backend::sysd::UnitName::new(&name)?.into_string();
    println!("Turned session '{name}' into systemd service '{service}'");
    println!("  start it with `{BIN_NAME} service start {service}`");
    Ok(())
}

async fn handle_import(file: PathBuf) -> Result<()> {
    ensure_daemon_running().await?;
    let rpc = connect().await?;

    let absolute = absolute_path(&file, false)?;
    info!("Starting session from config file {}", file.display());
    rpc.start_session_from_file(absolute).await?;
    println!("Session started successfully from {}", file.display());
    Ok(())
}

// ---------------------------------------------------------------------------
// Shell completions
// ---------------------------------------------------------------------------

/// Name the completions are registered for: the installed binary.
const BIN_NAME: &str = "sessiond";

/// The generated script covers subcommands and flags; `FISH_DYNAMIC` adds what clap
/// cannot know: live session names, and the command wrapped by `run`.
fn print_completions(shell: CompletionShell) {
    use clap::CommandFactory;
    use std::io::Write;

    let mut stdout = std::io::stdout();
    match shell {
        CompletionShell::Fish => {
            let mut generated = Vec::new();
            clap_complete::generate(
                clap_complete::Shell::Fish,
                &mut Cli::command(),
                BIN_NAME,
                &mut generated,
            );

            // clap_complete also offers hidden subcommands; the internal ones are for systemd only.
            for line in String::from_utf8_lossy(&generated).lines() {
                if !line.contains("-a \"__internal-") {
                    let _ = writeln!(stdout, "{line}");
                }
            }
            let _ = write!(stdout, "{FISH_DYNAMIC}");
        }
    }
}

const FISH_DYNAMIC: &str = include_str!("completions/dynamic.fish");

// ---------------------------------------------------------------------------
// Daemon commands
// ---------------------------------------------------------------------------

async fn handle_daemon_stop() -> Result<()> {
    if !daemon_running() {
        println!("Daemon not running.");
        return Ok(());
    }

    // The daemon exits while processing KillDaemon, so a transport error is expected.
    // Running commands get time to shut down cleanly first, which can take a while.
    let _ = connect().await?.kill_daemon().await;

    let deadline = Instant::now() + STOP_GRACE + Duration::from_secs(10);
    poll_until(deadline, "Daemon did not stop in time", || Ok(!daemon_running())).await?;

    println!("Daemon stopped");
    Ok(())
}

/// Exit code 0 if the daemon is running, 1 otherwise.
fn handle_daemon_status() -> ! {
    let running = daemon_running();
    println!("Daemon {}running", if running { "" } else { "not " });
    std::process::exit(if running { 0 } else { 1 });
}

// ---------------------------------------------------------------------------
// Internal commands (invoked by systemd)
// ---------------------------------------------------------------------------

/// Starts a systemd-managed session from a config file.
async fn handle_internal_sysd_start(file_path: PathBuf) -> Result<()> {
    let absolute_path = absolute_path(&file_path, false)?;
    ensure_daemon_running().await?;
    let rpc = connect().await?;

    info!("Starting sysd session from {}", absolute_path.display());

    let yaml_name = session_name_from_config(&absolute_path)?;
    let run = rpc.start_sysd_session_from_file(absolute_path).await?;

    info!("Sysd session '{yaml_name}' started, waiting for it to end");

    // Stay alive for as long as the session runs: this process is the unit's main process.
    // Exiting with an error makes systemd (Restart=on-failure) restart the unit.
    loop {
        let status = rpc.wait_sysd_session(yaml_name.clone(), run, Duration::from_secs(30));
        match status.await {
            Ok(SysdWaitStatus::Running) => continue,
            // `daemon stop` removes the socket before exiting; a crash leaves it behind.
            Err(_) if !socket_path().exists() => {
                info!("Daemon was stopped, stopping '{yaml_name}'");
                return Ok(());
            }
            // The daemon died: an error, so systemd restarts us (and with us, the daemon).
            Err(e) => return Err(e),
            Ok(SysdWaitStatus::TrackedExited { code }) => {
                return Err(eyre!(
                    "Tracked command in '{yaml_name}' exited with code {code}, restarting"
                ));
            }
            Ok(SysdWaitStatus::Ended) => {
                info!("Sysd session '{yaml_name}' ended");
                return Ok(());
            }
        }
    }
}

/// The session name as the daemon stores it (the unit name, lowercased).
pub fn session_name_from_config(path: &std::path::Path) -> Result<String> {
    let yaml: crate::backend::storage::session_files::SessionConfig =
        serde_yaml::from_str(&fs::read_to_string(path)?)?;
    Ok(crate::backend::sysd::UnitName::new(&yaml.name)?.into_string())
}

/// Stops a systemd-managed session. Does not start the daemon.
/// A missing daemon or session is not an error: there is nothing left to stop,
/// and failing here would leave the unit in the `failed` state.
async fn handle_internal_sysd_stop(name: String) -> Result<()> {
    if !daemon_running() {
        info!("Daemon not running, nothing to stop for '{name}'");
        return Ok(());
    }

    let rpc = connect().await?;
    let Ok((id, name)) = find_session(&rpc, &name).await else {
        info!("No session named '{name}', nothing to stop");
        return Ok(());
    };

    // Already stopped, e.g. because the unit's main process ended: systemd still runs
    // `ExecStop` then, and failing it would make systemd restart the unit.
    // (An ephemeral session has no sysd data; the daemon rejects stopping it below.)
    if service_stopped(&rpc, id).await? {
        info!("Sysd session '{name}' is not running, nothing to stop");
        return Ok(());
    }

    info!("Stopping sysd session '{name}'");
    rpc.stop_sysd_session(id).await?;
    info!("Sysd session '{name}' stopped");
    Ok(())
}
