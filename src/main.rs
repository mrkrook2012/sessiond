use clap::Parser;
use color_eyre::Result;
use std::fs;
use tracing::level_filters::LevelFilter;

use sessiond::ids::SessionId;

use color_eyre::eyre::eyre;
use sessiond::ipc::consts::{prepare_socket_dir, socket_path};
use sessiond::{backend, cli, frontend, logging};

#[tokio::main]
async fn main() {
    // Only the message: no `Location:` or backtrace, which mean nothing to a user.
    if let Err(e) = run(cli::Cli::parse()).await {
        eprintln!("Error: {e:#}");
        std::process::exit(1);
    }
}

async fn run(cli: cli::Cli) -> Result<()> {

    match cli.command {
        Some(cli::Commands::Daemon {
            action: cli::DaemonCommands::Start,
        }) => {
            logging::init(cli.verbose.tracing_level_filter());

            let socket = socket_path();
            if cli::daemon_running() {
                return Err(eyre!("A daemon is already listening on {}", socket.display()));
            }
            prepare_socket_dir(&socket)?;
            // Nothing answers on it, so it is left over from a daemon that died.
            let _ = fs::remove_file(&socket);

            match backend::daemon::run().await {
                Ok(()) => tracing::info!("Daemon stopped"),
                Err(e) => tracing::error!("Daemon failed: {e:#}"),
            }
        }
        // Prints a script; no daemon involved.
        Some(command @ cli::Commands::Completions { .. }) => {
            cli::dispatch(command).await?;
        }
        Some(cli::Commands::Attach { name }) => {
            cli::delegate_to_daemon().await?;
            // Resolve the name before the TUI owns the terminal, so errors print normally.
            let session = cli::resolve_attach_target(&name).await?;
            run_tui(cli.verbose.tracing_level_filter(), Some(session)).await?;
        }
        // Every other subcommand is handled by the cli module.
        Some(command) => {
            logging::init(cli.verbose.tracing_level_filter());
            cli::delegate_to_daemon().await?;
            cli::dispatch(command).await?;
        }
        None => {
            cli::delegate_to_daemon().await?;
            run_tui(cli.verbose.tracing_level_filter(), None).await?
        }
    }

    Ok(())
}

/// Runs the TUI, attached to `session` if given. The TUI owns the terminal, so it logs to
/// a file instead of stderr; the daemon it starts gets the same log level.
async fn run_tui(level: LevelFilter, session: Option<SessionId>) -> Result<()> {
    let log_path = logging::init_file(level, logging::FRONTEND_LOG)?;

    cli::ensure_daemon_running().await?;
    if let Err(e) = frontend::run_frontend(session).await {
        tracing::error!("Frontend failed: {e:#}");
        return Err(e.wrap_err(format!("See {}", log_path.display())));
    }
    Ok(())
}
