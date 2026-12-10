use std::path::{Path, PathBuf};

use color_eyre::eyre::{Result, bail};

pub const SOCKET_ENV_VAR: &str = "SESSIOND_SOCKET";
/// Where version 1.0.1 and older put the socket, shared by every user on the machine.
/// Only still looked at to find a daemon of such a version that is still running.
pub const LEGACY_SOCKET_PATH: &str = "/tmp/sessiond.sock";
const SOCKET_NAME: &str = "sessiond.sock";

/// Socket location: `SESSIOND_SOCKET` if set, otherwise the default (`default_socket_path`).
/// The auto-spawned daemon inherits the env var, so CLI and daemon always agree.
pub fn socket_path() -> PathBuf {
    std::env::var_os(SOCKET_ENV_VAR)
        .map(PathBuf::from)
        .unwrap_or_else(default_socket_path)
}

/// True if the socket is the default one, not one picked with `SESSIOND_SOCKET`.
pub fn using_default_socket() -> bool {
    std::env::var_os(SOCKET_ENV_VAR).is_none()
}

/// A socket only this user can reach: `$XDG_RUNTIME_DIR/sessiond/sessiond.sock`
/// (`/run/user/<uid>`, which systemd makes private to the user), or, without a runtime
/// directory, `/tmp/sessiond-<uid>/sessiond.sock`. Either way, the daemon makes the
/// directory it is in private (see `prepare_socket_dir`).
pub fn default_socket_path() -> PathBuf {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()) {
        Some(runtime_dir) => PathBuf::from(runtime_dir).join("sessiond"),
        None => PathBuf::from(format!("/tmp/sessiond-{}", current_uid())),
    };
    dir.join(SOCKET_NAME)
}

pub fn current_uid() -> u32 {
    // SAFETY: getuid cannot fail.
    unsafe { libc::getuid() }
}

/// Creates the directory the default socket lives in, private to this user (0700), and
/// checks that nobody else owns it or can write to it. Another user could otherwise create
/// it first (in `/tmp`) and swap our socket for theirs.
///
/// A socket picked with `SESSIOND_SOCKET` is left to whoever picked it.
pub fn prepare_socket_dir(socket: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    if !using_default_socket() {
        return Ok(());
    }
    let Some(dir) = socket.parent() else {
        return Ok(());
    };

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;

    // Not following symlinks: a link to someone else's directory must be refused too.
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        bail!("Socket directory {} is not a directory", dir.display());
    }
    if meta.uid() != current_uid() {
        bail!(
            "Socket directory {} belongs to another user (uid {}); refusing to use it",
            dir.display(),
            meta.uid()
        );
    }
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}
