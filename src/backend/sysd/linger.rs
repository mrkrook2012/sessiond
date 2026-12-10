//! Lingering: whether the user's systemd instance (and with it, the user's enabled
//! services) runs from boot, without the user having to log in.

use std::process::Command;

use color_eyre::eyre::{Result, bail};
use tracing::{debug, info};

use crate::ipc::consts::current_uid;

/// When set, lingering is left alone. For tests, which must not change the machine's settings.
pub const NO_LINGER_ENV_VAR: &str = "SESSIOND_NO_LINGER";

/// Turns lingering on for the current user if it is not on yet (`loginctl enable-linger`).
/// logind lets users do this for themselves on most systems; where it does not, the error
/// says how to do it by hand.
pub fn ensure_enabled() -> Result<()> {
    if std::env::var_os(NO_LINGER_ENV_VAR).is_some() {
        debug!("{NO_LINGER_ENV_VAR} is set, not touching lingering");
        return Ok(());
    }
    if is_enabled() == Some(true) {
        debug!("Lingering is already on");
        return Ok(());
    }

    let output = Command::new("loginctl")
        .arg("enable-linger")
        .output();
    match output {
        Ok(output) if output.status.success() => {
            info!("Turned on lingering, so enabled services start at boot");
            Ok(())
        }
        Ok(output) => bail!(
            "`loginctl enable-linger` failed ({}). Turn lingering on by hand with \
             `sudo loginctl enable-linger {}`",
            String::from_utf8_lossy(&output.stderr).trim(),
            username()
        ),
        Err(e) => bail!(
            "could not run `loginctl enable-linger` ({e}). Turn lingering on by hand with \
             `sudo loginctl enable-linger {}`",
            username()
        ),
    }
}

/// Whether the current user lingers, or `None` if logind could not be asked.
pub fn is_enabled() -> Option<bool> {
    let output = Command::new("loginctl")
        .args(["show-user", &current_uid().to_string(), "--property=Linger", "--value"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    match String::from_utf8_lossy(&output.stdout).trim() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

fn username() -> String {
    std::env::var("USER").unwrap_or_else(|_| "$USER".to_owned())
}
