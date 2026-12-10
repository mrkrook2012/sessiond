//! File-side systemd work: the `.service` unit files sysd sessions run from.
//! Everything that talks to systemd itself lives in `systemd::client`.

use color_eyre::eyre::{Result, bail, eyre};
use std::fs;
use std::path::Path;
use std::path::PathBuf;

use crate::backend::sysd::UnitName;
use crate::backend::terminal::virtual_terminal::STOP_GRACE;
use crate::ipc::consts::SOCKET_ENV_VAR;

/// Overrides the directory unit files are written to / looked up in.
/// Only meant for tests: systemd itself will not see units outside its search path.
pub const SYSD_DIR_ENV_VAR: &str = "SESSIOND_SYSD_DIR";

/// The user unit directory: `SESSIOND_SYSD_DIR` if set, otherwise `~/.config/systemd/user`.
pub fn dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os(SYSD_DIR_ENV_VAR) {
        return Ok(PathBuf::from(dir));
    }
    let home: String = std::env::var("HOME")?;
    Ok(PathBuf::from(home).join(".config/systemd/user"))
}

/// Where the unit file for `name` lives in the user unit directory.
pub fn path(name: &UnitName) -> Result<PathBuf> {
    Ok(dir()?.join(format!("{name}.service")))
}

/// True if a unit file for `name` exists in the user unit directory.
pub fn exists(name: &UnitName) -> bool {
    path(name).map(|path| path.is_file()).unwrap_or(false)
}

/// The YAML file the unit for `name` starts from, read from its `ExecStart` line. `None` if
/// there is no unit file or it was not written by us. Units written by older versions can
/// point outside the current storage directory, so this is the only reliable way to find it.
pub fn config_path(name: &UnitName) -> Option<PathBuf> {
    let contents = fs::read_to_string(path(name).ok()?).ok()?;
    contents.lines().find_map(|line| {
        let exec = line.trim().strip_prefix("ExecStart=")?;
        let (_, quoted) = exec.split_once("-start \"")?;
        parse_quoted(quoted)
    })
}

/// Reads a path written with `{:?}` (see `write_to`) up to its closing quote.
fn parse_quoted(s: &str) -> Option<PathBuf> {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(PathBuf::from(out)),
            '\\' => match chars.next()? {
                c @ ('\\' | '"' | '\'') => out.push(c),
                // Other escapes only appear in unusual paths; do not guess at them.
                _ => return None,
            },
            c => out.push(c),
        }
    }
    None
}

/// Writes the unit file for `name` into the user unit directory, starting the session described by `yaml_path`. The caller must reload systemd afterwards.
pub fn create(yaml_path: &Path, name: &UnitName) -> Result<()> {
    let dir = dir()?;
    fs::create_dir_all(&dir)?;
    write_to(&dir, yaml_path, name)
}

/// Writes `<dir>/<name>.service`, starting the session described by `yaml_path`.
pub fn write_to(dir: &Path, yaml_path: &Path, name: &UnitName) -> Result<()> {
    let mut file_path = dir.to_path_buf();
    file_path.push(name.as_str());
    file_path.add_extension("service");

    let bin_path = installed_binary()?;

    let start_command = format!("{bin_path} __internal-sysd-start {:?}", yaml_path);
    let stop_command = format!("{bin_path} __internal-sysd-stop {:?}", name.as_str());

    let mut file_contents = render(dir, start_command, stop_command, RestartPolicy::OnFailure);

    // A daemon on a non-default socket (tests) must get the unit's ExecStart/ExecStop
    // to talk back to *it*, not to the default daemon.
    if let Some(socket) = std::env::var_os(SOCKET_ENV_VAR) {
        let line = format!("Environment=\"{SOCKET_ENV_VAR}={}\"\n", socket.to_string_lossy());
        file_contents = file_contents.replacen("[Service]\n", &format!("[Service]\n{line}"), 1);
    }

    fs::write(&file_path, file_contents)
        .map_err(|e| eyre!("Failed to write unit file {}: {e}", file_path.display()))?;
    Ok(())
}

/// The path the unit runs `sessiond` from: where this binary was started from.
///
/// After a package update replaced the binary, Linux reports the running one as
/// `<path> (deleted)`. The unit still gets `<path>`, the updated binary: at the next boot
/// that is what runs, and until then it hands its commands over to this (the daemon's)
/// version, see `cli::delegate_to_daemon`.
pub fn installed_binary() -> Result<String> {
    let exe = std::env::current_exe()?
        .into_os_string()
        .into_string()
        .map_err(|path| eyre!("Path of this binary is not valid UTF-8: {path:?}"))?;
    let path = exe.strip_suffix(" (deleted)").unwrap_or(&exe);
    if !Path::new(path).is_file() {
        bail!("This binary was removed while running ({path}); reinstall it, or restart the daemon");
    }
    Ok(path.to_owned())
}

/// How long systemd lets `ExecStop` run. It returns once the session's processes are gone,
/// which takes up to `STOP_GRACE`; systemd must not kill it before that.
fn stop_timeout() -> u64 {
    (STOP_GRACE + std::time::Duration::from_secs(30)).as_secs()
}

fn render(
    directory: &Path,
    start_command: String,
    stop_command: String,
    restart: RestartPolicy,
) -> String {
    "[Unit]
    Description=A sessiond managed systemd service
    After=network.target

    [Service]
    # The start command stays running for as long as the session does, and exits
    # with an error when a tracked command exits, so systemd restarts the session.
    Type=simple
    # The daemon may have been started from this unit; stopping or restarting
    # the unit must only end our start command, not the daemon and its sessions.
    KillMode=process
    # No User=: this is a user unit, so it already runs as the user. Setting it makes
    # the (unprivileged) user manager call setgroups(), which fails with 216/GROUP on
    # some systemd versions.
    WorkingDirectory={work_dir}

    ExecStart={start_command} 
    ExecStop={stop_command}
    TimeoutStopSec={stop_timeout}

    Restart={restart_policy}
    RestartSec=3

    [Install]
    WantedBy=default.target
    
    "
    .replace("{start_command}", &start_command)
    .replace("{stop_command}", &stop_command)
    .replace("{work_dir}", &directory.to_string_lossy())
    .replace("{restart_policy}", restart.as_str())
    .replace("{stop_timeout}", &stop_timeout().to_string())
}

pub enum RestartPolicy {
    No,
    OnSuccess,
    OnFailure,
    OnAbnormal,
    OnWatchdog,
    OnAbort,
    Always,
}

impl RestartPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::No => "no",
            Self::OnSuccess => "on-success",
            Self::OnFailure => "on-failure",
            Self::OnAbnormal => "on-abnormal",
            Self::OnWatchdog => "on-watchdog",
            Self::OnAbort => "on-abort",
            Self::Always => "always",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_path_written_by_write_to() {
        let path = Path::new("/home/u/.local/share/sessiond/a \"b\".yaml");
        let line = format!("ExecStart=/bin/sessiond __internal-sysd-start {:?} ", path);
        let (_, quoted) = line.split_once("-start \"").unwrap();
        assert_eq!(parse_quoted(quoted).as_deref(), Some(path));
    }

    #[test]
    fn rejects_unterminated_or_unknown_escapes() {
        assert_eq!(parse_quoted("/a/b.yaml"), None);
        assert_eq!(parse_quoted("/a/\\u{1b}.yaml\""), None);
    }
}
