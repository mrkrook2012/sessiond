//! Helpers for the bash shells sessions run in: quoting, and the environment they get.

use std::collections::BTreeMap;

/// Environment variables for a session's shells, on top of the daemon's own environment.
/// Sorted, so session files list them in a stable order.
pub type Environment = BTreeMap<String, String>;

/// Inherited variables that describe some other terminal rather than the session's own.
/// Programs use them to pick terminal-specific features the daemon's parser does not support.
pub const FOREIGN_TERMINAL_VARS: &[&str] = &[
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "ALACRITTY_WINDOW_ID",
    "ALACRITTY_SOCKET",
    "ALACRITTY_LOG",
    "KITTY_WINDOW_ID",
    "KITTY_PID",
    "KITTY_PUBLIC_KEY",
    "WEZTERM_PANE",
    "WEZTERM_EXECUTABLE",
    "VTE_VERSION",
    "KONSOLE_VERSION",
    "WT_SESSION",
];

/// Variables that belong to the shell or terminal the CLI runs in, not to the commands
/// started from it. The session's shell sets its own, or they would point at a terminal,
/// multiplexer or SSH connection that is gone by the time the session (re)starts.
const NOT_CAPTURED: &[&str] = &[
    "TERM",
    "COLORTERM",
    "SHLVL",
    "PWD",
    "OLDPWD",
    "_",
    "TMUX",
    "TMUX_PANE",
    "STY",
    "WINDOW",
    "WINDOWID",
    "SSH_TTY",
    "SSH_CLIENT",
    "SSH_CONNECTION",
    crate::cli::DELEGATED_ENV_VAR,
];

/// True if `run` should hand variable `name` on to the session it starts.
pub fn is_captured(name: &str) -> bool {
    !NOT_CAPTURED.contains(&name) && !FOREIGN_TERMINAL_VARS.contains(&name)
}

/// The environment of this process, as a session started from it should get it: everything
/// except what `is_captured` leaves out. Variables that are not valid UTF-8 are skipped,
/// because session files are YAML.
pub fn capture_environment() -> Environment {
    std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| is_captured(name))
        .collect()
}

/// Quote a single argument so a shell reads it back as one word.
pub fn quote(arg: &str) -> String {
    let safe = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:,@%+".contains(c));

    if safe {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

/// A directory as a shell word. Like `quote`, but a leading `~` (`~` or `~/...`) is left
/// unquoted, so the shell still expands it to the home directory.
pub fn quote_dir(dir: &str) -> String {
    if dir == "~" {
        return "~".to_owned();
    }
    match dir.strip_prefix("~/") {
        Some("") => "~/".to_owned(),
        Some(path) => format!("~/{}", quote(path)),
        None => quote(dir),
    }
}
