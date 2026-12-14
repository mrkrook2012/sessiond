//! Stopping a shell and whatever runs in it, cleanly and without leaving processes behind.

use portable_pty::{Child, MasterPty};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tracing::{debug, error, trace, warn};

use crate::ids::TerminalId;

/// How long a running command gets to exit after SIGTERM before it is SIGKILLed. Generous,
/// like systemd's default stop timeout: a server may need a while to save its data.
pub const STOP_GRACE: Duration = Duration::from_secs(20);
/// How long the shell gets to exit after SIGHUP, once its command is gone.
const SHELL_GRACE: Duration = Duration::from_secs(2);

/// A shell (and whatever runs in it) that has been asked to stop.
///
/// The shell is the session leader of the PTY; a running command lives in its own
/// (foreground) process group. Stopping happens in two steps, so the command can shut down
/// cleanly (a server saving its data) and is never cut short by its shell going away:
///
/// 1. The command's group gets SIGTERM, and up to its grace period to exit.
/// 2. Once it is gone (or right away, if the shell was idle), the shell gets SIGHUP, and
///    `SHELL_GRACE` to exit.
///
/// Whatever is left after that gets SIGKILL, and the shell is reaped so no zombies are left
/// behind. Dropping a `Termination` that has not finished yet finishes it on a reaper thread.
pub struct Termination {
    id: TerminalId,
    /// `None` once the shell has been reaped.
    child: Option<Box<dyn Child + Send + Sync>>,
    /// The shell's process group.
    shell: Option<libc::pid_t>,
    /// The process group of the command that was running when the termination started.
    command: Option<libc::pid_t>,
    /// The shell has been told to exit (step 2).
    shell_hung_up: bool,
    /// When the current step is over and everything gets SIGKILL.
    deadline: Instant,
}

impl Termination {
    pub(super) fn start(
        id: TerminalId,
        child: Box<dyn Child + Send + Sync>,
        master: &dyn MasterPty,
        grace: Duration,
    ) -> Self {
        let shell = child.process_id().map(|pid| pid as libc::pid_t);

        // Note: `master.process_group_leader()` returns the *foreground* group, which is
        // the running command rather than the shell. The shell is the child itself.
        let command = shell.and_then(|shell| {
            let foreground = master.process_group_leader()?;
            // Only touch groups that belong to this terminal's session.
            (foreground != shell && unsafe { libc::getsid(foreground) == libc::getsid(shell) })
                .then_some(foreground)
        });

        debug!(terminal = ?id, ?shell, ?command, ?grace, "Terminating shell");

        ACTIVE_TERMINATIONS.fetch_add(1, Ordering::SeqCst);
        let mut termination = Self {
            id,
            child: Some(child),
            shell,
            command,
            shell_hung_up: false,
            deadline: Instant::now() + grace,
        };

        match command {
            // SIGTERM only: SIGHUP means "reload" to many servers.
            Some(command) => signal_groups(&[command], libc::SIGTERM),
            None => termination.hang_up_shell(),
        }
        termination
    }

    fn groups(&self) -> Vec<libc::pid_t> {
        self.shell.into_iter().chain(self.command).collect()
    }

    /// Step 2: an interactive bash ignores SIGTERM but exits on SIGHUP (and forwards it to
    /// its jobs).
    fn hang_up_shell(&mut self) {
        trace!(terminal = ?self.id, "Hanging up shell");
        if let Some(shell) = self.shell {
            signal_groups(&[shell], libc::SIGHUP);
            signal_groups(&[shell], libc::SIGTERM);
        }
        self.shell_hung_up = true;
        self.deadline = Instant::now() + SHELL_GRACE;
    }

    /// Moves the termination along. Returns true once the shell has exited and been reaped.
    fn poll(&mut self) -> bool {
        if self.child.is_none() {
            return true;
        }

        if !self.shell_hung_up {
            let command_gone = self.command.is_none_or(|command| !group_exists(command));
            if !command_gone {
                return false;
            }
            trace!(terminal = ?self.id, "Command exited");
            self.hang_up_shell();
        }

        let Some(child) = self.child.as_mut() else {
            return true;
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                trace!(terminal = ?self.id, ?status, "Shell exited");
                self.child = None;
                ACTIVE_TERMINATIONS.fetch_sub(1, Ordering::SeqCst);
                // The shell is gone; make sure its command is too.
                signal_groups(&self.groups(), libc::SIGKILL);
                true
            }
            _ => false,
        }
    }

    fn past_deadline(&self) -> bool {
        Instant::now() >= self.deadline
    }

    /// SIGKILLs everything that is left and reaps the shell. Blocks until it is gone.
    fn kill(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        warn!(
            terminal = ?self.id,
            step = if self.shell_hung_up { "shell" } else { "command" },
            "Did not exit in time, sending SIGKILL"
        );
        signal_groups(&self.groups(), libc::SIGKILL);
        if let Err(e) = child.wait() {
            error!(terminal = ?self.id, "Failed to reap shell: {e}");
        }
        ACTIVE_TERMINATIONS.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Drop for Termination {
    fn drop(&mut self) {
        let Some(child) = self.child.take() else {
            return;
        };
        let rest = Termination {
            id: self.id,
            child: Some(child),
            shell: self.shell,
            command: self.command,
            shell_hung_up: self.shell_hung_up,
            deadline: self.deadline,
        };
        std::thread::spawn(move || finish_all(vec![rest]));
    }
}

/// Terminations started but not finished yet, wherever they are being finished (a caller
/// waiting on them, or a reaper thread).
static ACTIVE_TERMINATIONS: AtomicUsize = AtomicUsize::new(0);

/// Waits until every termination in the process has finished, including the ones finishing
/// on reaper threads, so exiting does not cut a clean shutdown short. Each finishes within
/// its grace period; this gives up a little after the longest possible one.
pub fn wait_for_all_terminations() {
    let deadline = Instant::now() + STOP_GRACE + SHELL_GRACE + Duration::from_secs(5);
    while ACTIVE_TERMINATIONS.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits until every shell has exited, SIGKILLing whatever overruns its grace period.
/// Blocks until all of them are reaped.
pub fn finish_all(mut terminations: Vec<Termination>) {
    loop {
        terminations.retain_mut(|termination| {
            if termination.poll() {
                return false;
            }
            if termination.past_deadline() {
                termination.kill();
                return false;
            }
            true
        });
        if terminations.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// True while any process is left in process group `pgid`.
fn group_exists(pgid: libc::pid_t) -> bool {
    // Signal 0 checks for existence without sending anything.
    let signalled = unsafe { libc::kill(-pgid, 0) } == 0;
    signalled || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

fn signal_groups(groups: &[libc::pid_t], signal: libc::c_int) {
    for &pgid in groups {
        if pgid <= 0 {
            continue;
        }
        // A negative pid signals the whole process group.
        if unsafe { libc::kill(-pgid, signal) } != 0 {
            let error = std::io::Error::last_os_error();
            // ESRCH: the group is already gone.
            if error.raw_os_error() != Some(libc::ESRCH) {
                warn!("Failed to signal process group {pgid}: {error}");
            }
        }
    }
}
