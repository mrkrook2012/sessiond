//! Talks to the user's systemd instance over D-Bus, instead of shelling out to `systemctl`.
//!
//! Two parts:
//! - `SysdClient`: thin async wrapper over the `org.freedesktop.systemd1.Manager` calls we use.
//! - `watch_events`: a background task that listens for systemd signals and keeps the
//!   sysd sessions in `Daemon` in sync with what systemd reports, so a plain
//!   `systemctl --user disable foo` or `systemctl --user stop foo` is reflected in the daemon.

use tracing::{debug, trace, warn};
use std::sync::Arc;

use color_eyre::eyre::{Result, WrapErr, bail};
use futures::StreamExt;
use tokio::sync::Mutex;
use zbus_systemd::systemd1::{ManagerProxy, UnitProxy};
use zbus_systemd::zbus::{self, Connection, MatchRule, MessageStream, fdo::PropertiesChanged};

use crate::backend::daemon::Daemon;
use crate::backend::sysd::UnitName;
use crate::backend::terminal::virtual_terminal::STOP_GRACE;

/// Job mode for start/stop/restart. "replace" is what `systemctl` uses by default.
const JOB_MODE: &str = "replace";

/// The longest a start/stop/restart job may take: the unit's stop timeout (see
/// `unit_file::stop_timeout`), plus a start, plus slack.
pub const JOB_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(STOP_GRACE.as_secs() + 60);

#[derive(Debug, Clone, Copy)]
enum Job {
    Start,
    Stop,
    Restart,
}

impl Job {
    fn verb(self) -> &'static str {
        match self {
            Job::Start => "start",
            Job::Stop => "stop",
            Job::Restart => "restart",
        }
    }
}

const UNIT_PATH_PREFIX: &str = "/org/freedesktop/systemd1/unit/";
const UNIT_INTERFACE: &str = "org.freedesktop.systemd1.Unit";

#[derive(Clone)]
pub struct SysdClient {
    manager: ManagerProxy<'static>,
}

impl SysdClient {
    /// Connects to the user's session bus (the bus the `systemd --user` instance lives on).
    pub async fn connect() -> Result<Self> {
        let connection = Connection::session()
            .await
            .wrap_err("Failed to connect to the D-Bus session bus")?;
        let manager = ManagerProxy::new(&connection)
            .await
            .wrap_err("Failed to create systemd manager proxy")?;

        Ok(Self { manager })
    }

    /// Starts the unit and waits until systemd has (the start job is done when
    /// `ExecStart` is running, `Type=simple`).
    pub async fn start(&self, unit: &UnitName) -> Result<()> {
        self.run_job(Job::Start, unit).await
    }

    /// Stops the unit and waits until it is stopped: its `ExecStop` returns only once the
    /// session's processes have shut down, which can take up to `STOP_GRACE`.
    pub async fn stop(&self, unit: &UnitName) -> Result<()> {
        self.run_job(Job::Stop, unit).await
    }

    /// Restarts the unit and waits until it runs again; see `stop` and `start`.
    pub async fn restart(&self, unit: &UnitName) -> Result<()> {
        self.run_job(Job::Restart, unit).await
    }

    /// Queues a job for `unit` and waits for it to finish, like `systemctl` does without
    /// `--no-block`. Errors if the job does not end in `done`.
    ///
    /// Waits on a connection of its own, for the same reason as `watch_events`: a full
    /// signal stream stops zbus from reading replies on its connection.
    async fn run_job(&self, job: Job, unit: &UnitName) -> Result<()> {
        let name = service_name(unit);
        debug!(unit = %name, ?job, "systemd: queueing job");

        let connection = Connection::session()
            .await
            .wrap_err("Failed to connect to the D-Bus session bus")?;
        let manager = ManagerProxy::new(&connection)
            .await
            .wrap_err("Failed to create systemd manager proxy")?;
        // Listen before queueing, or a quick job could end before we look.
        manager
            .subscribe()
            .await
            .wrap_err("Failed to subscribe to systemd signals")?;
        let mut removed = manager.receive_job_removed().await?;

        let queued = match job {
            Job::Start => manager.start_unit(name.clone(), JOB_MODE.into()).await,
            Job::Stop => manager.stop_unit(name.clone(), JOB_MODE.into()).await,
            Job::Restart => manager.restart_unit(name.clone(), JOB_MODE.into()).await,
        };
        let path = queued.wrap_err_with(|| format!("Failed to {} {name}", job.verb()))?;

        let result = tokio::time::timeout(JOB_TIMEOUT, async {
            while let Some(signal) = removed.next().await {
                let Ok(args) = signal.args() else { continue };
                if args.job == path {
                    return Some(args.result.to_owned());
                }
            }
            None
        })
        .await;

        match result {
            Ok(Some(result)) if result == "done" => {
                debug!(unit = %name, ?job, "systemd: job done");
                Ok(())
            }
            Ok(Some(result)) => bail!(
                "Failed to {} {name}: the job ended with '{result}'. See `systemctl --user status {name}`",
                job.verb()
            ),
            Ok(None) => bail!("Lost the connection to systemd while waiting to {} {name}", job.verb()),
            Err(_) => bail!(
                "systemd did not {} {name} within {}s",
                job.verb(),
                JOB_TIMEOUT.as_secs()
            ),
        }
    }

    /// Equivalent of `systemctl --user reset-failed`: forgets that the unit failed, so a
    /// deleted unit does not linger in systemd as `not-found failed`.
    pub async fn reset_failed(&self, unit: &UnitName) -> Result<()> {
        debug!(unit = %service_name(unit), "systemd: reset-failed");
        self.manager
            .reset_failed_unit(service_name(unit))
            .await
            .wrap_err_with(|| format!("Failed to reset the failed state of {}", service_name(unit)))?;
        Ok(())
    }

    /// Equivalent of `systemctl --user enable`: creates the install symlinks, then reloads.
    pub async fn enable(&self, unit: &UnitName) -> Result<()> {
        debug!(unit = %service_name(unit), "systemd: enable");
        self.manager
            .enable_unit_files(vec![service_name(unit)], false, true)
            .await
            .wrap_err_with(|| format!("Failed to enable {}", service_name(unit)))?;
        self.reload().await
    }

    /// Equivalent of `systemctl --user disable`: removes the install symlinks, then reloads.
    pub async fn disable(&self, unit: &UnitName) -> Result<()> {
        debug!(unit = %service_name(unit), "systemd: disable");
        self.manager
            .disable_unit_files(vec![service_name(unit)], false)
            .await
            .wrap_err_with(|| format!("Failed to disable {}", service_name(unit)))?;
        self.reload().await
    }

    /// Equivalent of `systemctl --user daemon-reload`.
    pub async fn reload(&self) -> Result<()> {
        debug!("systemd: daemon-reload");
        self.manager
            .reload()
            .await
            .wrap_err("Failed to reload systemd")?;
        Ok(())
    }

    /// Asks systemd whether a new `<unit>.service` may be created under this name.
    ///
    /// Errors if systemd rejects the name, or already knows a unit by it: a unit file
    /// anywhere in its search path (packaged ones like `/usr/lib/systemd/user/...`
    /// included), a masked unit, or a running transient one. Writing our own unit file
    /// over such a name would replace or shadow that unit.
    ///
    /// Uses `LoadUnit`, which validates the name with systemd's own rules and reports
    /// `LoadState = not-found` when there is nothing by that name.
    pub async fn ensure_unit_name_free(&self, unit: &UnitName) -> Result<()> {
        let name = service_name(unit);
        let path = self
            .manager
            .load_unit(name.clone())
            .await
            .wrap_err_with(|| format!("systemd does not accept the name {name}"))?;

        let proxy = UnitProxy::new(self.manager.inner().connection(), path)
            .await
            .wrap_err("Failed to create systemd unit proxy")?;
        let load_state = proxy
            .load_state()
            .await
            .wrap_err_with(|| format!("Failed to get the load state of {name}"))?;
        trace!(unit = %name, %load_state, "Checked unit name");

        if load_state == "not-found" {
            return Ok(());
        }
        let fragment = proxy.fragment_path().await.unwrap_or_default();
        if fragment.is_empty() {
            bail!("systemd already has a unit named {name} ({load_state})");
        }
        bail!("systemd already has a unit named {name} ({load_state}, from {fragment})");
    }

    /// The unit's `ActiveState` as systemd reports it right now (`active`, `inactive`, ...).
    pub async fn active_state(&self, unit: &UnitName) -> Result<String> {
        let name = service_name(unit);
        let path = self
            .manager
            .load_unit(name.clone())
            .await
            .wrap_err_with(|| format!("Failed to load {name}"))?;
        let proxy = UnitProxy::new(self.manager.inner().connection(), path)
            .await
            .wrap_err("Failed to create systemd unit proxy")?;
        proxy
            .active_state()
            .await
            .wrap_err_with(|| format!("Failed to get the active state of {name}"))
    }

    /// True if the unit file state is `enabled` (or a variant like `enabled-runtime`).
    pub async fn is_enabled(&self, unit: &UnitName) -> Result<bool> {
        let state = self
            .manager
            .get_unit_file_state(service_name(unit))
            .await
            .wrap_err_with(|| format!("Failed to get unit file state of {}", service_name(unit)))?;
        Ok(state.starts_with("enabled"))
    }
}

fn service_name(unit: &UnitName) -> String {
    format!("{unit}.service")
}

// ---------------------------------------------------------------------------
// Event watching
// ---------------------------------------------------------------------------

/// Subscribes to systemd signals and applies them to the daemon state until the bus goes away.
///
/// - `UnitFilesChanged` / `Reloading`: an enable/disable/daemon-reload happened somewhere, so
///   re-read the enabled state of every sysd session.
/// - `PropertiesChanged` on a unit's `ActiveState`: if one of our units went `inactive` or
///   `failed`, tear down its windows. Starting is not handled here, because `ExecStart`
///   already tells the daemon via `__internal-sysd-start`.
///
/// Signals arrive on their own connection. zbus stops reading a connection while any of
/// its signal streams is full, so sharing one with method calls lets a burst of unit
/// signals block the replies we are waiting for (including the ones this loop awaits).
pub async fn watch_events(client: SysdClient, daemon: Arc<Mutex<Daemon>>) -> Result<()> {
    let signal_connection = Connection::session()
        .await
        .wrap_err("Failed to open D-Bus connection for systemd signals")?;
    let signals = ManagerProxy::new(&signal_connection).await?;

    // systemd only broadcasts unit/job signals while at least one client is subscribed.
    signals
        .subscribe()
        .await
        .wrap_err("Failed to subscribe to systemd signals")?;

    let mut unit_files_changed = signals.receive_unit_files_changed().await?;
    let mut reloading = signals.receive_reloading().await?;

    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.DBus.Properties")?
        .member("PropertiesChanged")?
        .path_namespace("/org/freedesktop/systemd1/unit")?
        .arg(0, UNIT_INTERFACE)?
        .build();
    // Every unit's changes match this, so leave room for bursts (e.g. many units starting at once).
    let mut unit_properties =
        MessageStream::for_match_rule(rule, &signal_connection, Some(1024)).await?;

    debug!("Watching systemd signals");

    // Units registered from disk at startup do not know their enabled state yet.
    refresh_enabled(&client, &daemon).await;

    loop {
        tokio::select! {
            Some(_) = unit_files_changed.next() => refresh_enabled(&client, &daemon).await,
            Some(signal) = reloading.next() => {
                // Fires with `true` when a reload starts and `false` when it is done.
                if matches!(signal.args().map(|args| args.active), Ok(false)) {
                    refresh_enabled(&client, &daemon).await;
                }
            }
            Some(message) = unit_properties.next() => {
                if let Ok(message) = message {
                    handle_properties_changed(message, &client, &daemon).await;
                }
            }
            else => break,
        }
    }

    warn!("systemd event stream ended; external systemctl changes are no longer tracked");
    Ok(())
}

async fn refresh_enabled(client: &SysdClient, daemon: &Arc<Mutex<Daemon>>) {
    // Do not hold the lock across D-Bus calls.
    let units = daemon.lock().await.sysd_units();

    for unit in units {
        match client.is_enabled(&unit).await {
            Ok(enabled) => {
                trace!(unit = %unit, enabled, "Refreshed enabled state");
                daemon.lock().await.set_sysd_enabled(&unit, enabled)
            }
            Err(e) => warn!("{e:#}"),
        }
    }
}

async fn handle_properties_changed(
    message: zbus::Message,
    client: &SysdClient,
    daemon: &Arc<Mutex<Daemon>>,
) {
    let Some(unit) = message
        .header()
        .path()
        .and_then(|path| unit_from_object_path(path.as_str()))
    else {
        return;
    };
    let Some(signal) = PropertiesChanged::from_message(message) else {
        return;
    };
    let Ok(args) = signal.args() else {
        return;
    };
    let Some(active_state) = args
        .changed_properties()
        .get("ActiveState")
        .and_then(|value| String::try_from(value.try_clone().ok()?).ok())
    else {
        return;
    };

    trace!(unit = %unit, %active_state, "Unit state changed");

    if !is_deactivated(&active_state) {
        return;
    }

    // Signals are handled some time after systemd sent them, while `ExecStart` talks to the
    // daemon directly. Under load, an `inactive` sent before the unit started can arrive
    // after its session already runs again: stopping it then ends the unit's main process,
    // and systemd counts that as a failure and restarts it. So check the current state.
    match client.active_state(&unit).await {
        Ok(current) if !is_deactivated(&current) => {
            debug!(unit = %unit, signalled = %active_state, %current, "Ignoring stale unit state");
        }
        Ok(_) => daemon.lock().await.handle_unit_deactivated(&unit),
        Err(e) => warn!("{e:#}"),
    }
}

fn is_deactivated(active_state: &str) -> bool {
    matches!(active_state, "inactive" | "failed")
}

/// Maps `/org/freedesktop/systemd1/unit/foo_2eservice` back to the unit `foo`.
/// Returns `None` for anything that is not a `.service` unit.
pub fn unit_from_object_path(path: &str) -> Option<UnitName> {
    let label = path.strip_prefix(UNIT_PATH_PREFIX)?;
    let name = unescape_bus_label(label)?;
    let name = name.strip_suffix(".service")?;
    UnitName::new(name).ok()
}

/// Reverses systemd's `bus_label_escape`: every byte outside `[A-Za-z0-9]` is written as `_xx`.
pub fn unescape_bus_label(label: &str) -> Option<String> {
    let bytes = label.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'_' {
            let hex = label.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }

    String::from_utf8(out).ok()
}
