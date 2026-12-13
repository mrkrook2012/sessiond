//! Acceptance tests for the Must haves (M1-M16).
//!
//! M7 (the TUI itself) is deliberately not tested here. Functionality the requirements
//! attribute to the TUI is driven through the RPC client the TUI uses.

use std::fs;
use std::time::Duration;

use crate::require_systemd;
use crate::support::*;

/// M1: Een gebruiker moet met één commando een proces kunnen starten, zonder zelf een unit
/// file te schrijven.
mod m01_start_a_process_with_one_command {
    use super::*;

    #[test]
    fn one_command_starts_a_process() {
        let h = Harness::with_isolated_sysd();
        let proof = h.path("proof");

        let out = h.ok(&["run", "-n", "web", &format!("echo $((6*7)) > {}; sleep 300", proof.display())]);

        assert_eq!(out.trim(), "Started session 'web'");
        assert_eq!(wait_for_file(&proof), "42\n", "the command did not run");
        assert_eq!(h.sessions(), ["web"]);
        // Nothing to write by hand, and nothing written behind the user's back either.
        assert_eq!(fs::read_dir(h.sysd_dir()).unwrap().count(), 0, "a unit file was written");
    }

    #[test]
    fn one_command_turns_a_process_into_a_systemd_service() {
        require_systemd!();
        let h = Harness::new();
        let name = unique("acc-m01");
        let _guard = ServiceGuard::new(&h, &name);
        let proof = h.path("proof");

        h.ok(&["run", "--sysd", "-n", &name, &format!("echo up > {}; sleep 300", proof.display())]);

        assert_eq!(wait_for_file(&proof), "up\n", "the service's command did not run");
        wait_until(Duration::from_secs(10), "the unit is active", || active_state(&name) == "active");
        // The unit file was generated for the user.
        let unit_file = unit_property(&name, "FragmentPath");
        let contents = fs::read_to_string(&unit_file).unwrap();
        assert!(contents.contains("ExecStart="), "not a usable unit file:\n{contents}");
    }
}

/// M2: Een gebruiker moet meerdere processen tegelijk kunnen laten draaien en deze kunnen
/// groeperen in sessies.
mod m02_multiple_processes_grouped_in_sessions {
    use super::*;

    #[test]
    fn several_sessions_run_at_the_same_time() {
        let h = Harness::new();
        let names = ["one", "two", "three"];
        for name in names {
            let ticks = h.path(&format!("{name}.ticks"));
            h.ok(&["run", "-n", name, &format!("while :; do echo x >> {}; sleep 0.1; done", ticks.display())]);
        }

        assert_eq!(h.sessions(), ["one", "three", "two"]);
        // All of them make progress at once.
        let before: Vec<usize> = names.iter().map(|n| line_count(&h.path(&format!("{n}.ticks")))).collect();
        std::thread::sleep(Duration::from_millis(800));
        for (name, before) in names.iter().zip(before) {
            let after = line_count(&h.path(&format!("{name}.ticks")));
            assert!(after > before, "session {name} is not running ({before} -> {after} ticks)");
        }
    }

    #[test]
    fn one_session_groups_several_processes() {
        let h = Harness::new();
        let a = h.script("a", &format!("echo $$ > {}; exec sleep 300", h.path("a.pid").display()));
        let b = h.script("b", &format!("echo $$ > {}; exec sleep 300", h.path("b.pid").display()));
        let config = h.path("group.yaml");
        fs::write(
            &config,
            format!(
                "name: group\nwindows:\n- command: {a}\n  working_directory: /tmp\n- command: {b}\n  working_directory: /tmp\n"
            ),
        )
        .unwrap();

        h.ok(&["import", config.to_str().unwrap()]);

        assert_eq!(h.sessions(), ["group"], "both processes belong to one session");
        assert_eq!(h.rpc().terminals("group").len(), 2);
        assert!(pid_alive(read_pid(&h.path("a.pid"))));
        assert!(pid_alive(read_pid(&h.path("b.pid"))));
    }
}

/// M3: Een gebruiker moet nieuwe processen aan een sessie kunnen toevoegen en processen
/// kunnen stoppen.
mod m03_add_and_stop_processes {
    use super::*;

    /// A session `work` running script `a`, plus a second window running script `b`.
    fn session_with_two_processes(h: &Harness) -> (Rpc, i32, i32) {
        let a = h.script("a", &format!("echo $$ > {}; exec sleep 300", h.path("a.pid").display()));
        h.ok(&["run", "-n", "work", &a]);
        let pid_a = read_pid(&h.path("a.pid"));

        let rpc = h.rpc();
        let session = rpc.create_window("work");
        assert_eq!(session.windows_info.len(), 2, "no window was added");
        let b = h.script("b", &format!("echo $$ > {}; exec sleep 300", h.path("b.pid").display()));
        rpc.write(session.windows_info[1].terminal_id, format!("{b}\r").as_bytes());
        let pid_b = read_pid(&h.path("b.pid"));
        (rpc, pid_a, pid_b)
    }

    #[test]
    fn a_process_can_be_added_to_a_running_session() {
        let h = Harness::new();
        let (_rpc, pid_a, pid_b) = session_with_two_processes(&h);

        assert!(pid_alive(pid_a), "the existing process was disturbed");
        assert!(pid_alive(pid_b), "the added process is not running");
        assert_eq!(h.sessions(), ["work"]);
    }

    #[test]
    fn one_process_can_be_stopped_and_the_rest_keeps_running() {
        let h = Harness::new();
        let (rpc, pid_a, pid_b) = session_with_two_processes(&h);

        let second = rpc.session("work").windows_info[1].window_id;
        rpc.kill_window("work", second);

        assert!(wait_for_exit(pid_b, Duration::from_secs(10)), "the stopped process still runs");
        assert!(pid_alive(pid_a), "the other process was stopped too");
        assert_eq!(rpc.terminals("work").len(), 1);
    }

    #[test]
    fn a_whole_session_can_be_stopped() {
        let h = Harness::new();
        let (_rpc, pid_a, pid_b) = session_with_two_processes(&h);

        h.ok(&["kill", "work"]);

        assert!(wait_for_exit(pid_a, Duration::from_secs(10)), "process a still runs");
        assert!(wait_for_exit(pid_b, Duration::from_secs(10)), "process b still runs");
        assert!(h.sessions().is_empty());
    }
}

/// M4: Het systeem moet processen op de achtergrond laten draaien, ook wanneer er geen
/// interface geopend is.
mod m04_processes_run_in_the_background {
    use super::*;
    use std::os::unix::process::CommandExt;

    fn ticking_command(h: &Harness) -> String {
        format!("while :; do echo x >> {}; sleep 0.1; done", h.path("ticks").display())
    }

    fn assert_still_ticking(h: &Harness) {
        let ticks = h.path("ticks");
        let before = line_count(&ticks);
        std::thread::sleep(Duration::from_millis(800));
        let after = line_count(&ticks);
        assert!(after > before, "the process stopped running ({before} -> {after} ticks)");
    }

    #[test]
    fn processes_keep_running_with_no_interface_open() {
        let h = Harness::new();
        // `run` returns at once; no TUI or other client is connected afterwards.
        h.ok(&["run", "-n", "bg", &ticking_command(&h)]);
        wait_until(Duration::from_secs(10), "the process started", || line_count(&h.path("ticks")) > 0);

        assert_still_ticking(&h);
        std::thread::sleep(Duration::from_secs(1));
        assert_still_ticking(&h);
    }

    /// Closing the terminal `run` was typed in sends SIGHUP to its process group. The
    /// daemon that `run` started must not go down with it.
    #[test]
    fn processes_survive_closing_the_terminal_they_were_started_from() {
        let h = Harness::new();
        // Its own process group, standing in for the terminal's job.
        let run = h
            .command(&["run", "-n", "bg", &ticking_command(&h)])
            .process_group(0)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let group = run.id() as i32;
        let out = run.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        wait_until(Duration::from_secs(10), "the process started", || line_count(&h.path("ticks")) > 0);

        // `run` has exited; whatever it left behind in its group gets the hangup.
        // SAFETY: only signals the process group created for this test's `run`.
        unsafe { libc::kill(-group, libc::SIGHUP) };
        std::thread::sleep(Duration::from_millis(300));

        h.ok(&["daemon", "status"]);
        assert_still_ticking(&h);
    }
}

/// M5: Een gebruiker moet de uitvoer van een actief proces kunnen bekijken en invoer naar
/// het proces kunnen sturen.
mod m05_view_output_and_send_input {
    use super::*;

    #[test]
    fn the_output_of_a_running_process_can_be_viewed() {
        let h = Harness::new();
        let cmd = h.script("out", "echo \"output-$((40+2))\"; sleep 300");
        h.ok(&["run", "-n", "out", &cmd]);

        let rpc = h.rpc();
        rpc.wait_for_screen(rpc.terminal("out"), "output-42");
    }

    #[test]
    fn input_can_be_sent_to_a_running_process() {
        let h = Harness::new();
        let cmd = h.script(
            "echo",
            "echo \"ready-$((1+1))\"; while read line; do echo \"got:$line\"; done",
        );
        h.ok(&["run", "-n", "echo", &cmd]);

        let rpc = h.rpc();
        let terminal = rpc.terminal("echo");
        rpc.wait_for_screen(terminal, "ready-2");
        rpc.write(terminal, b"hello world\r");
        rpc.wait_for_screen(terminal, "got:hello world");
    }

    #[test]
    fn control_keys_reach_the_process() {
        let h = Harness::new();
        let cmd = h.script(
            "ctrl",
            "trap 'echo \"interrupted-$((2*3))\"; exit 0' INT; echo \"ready-$((1+1))\"; while :; do sleep 0.1; done",
        );
        h.ok(&["run", "-n", "ctrl", &cmd]);

        let rpc = h.rpc();
        let terminal = rpc.terminal("ctrl");
        rpc.wait_for_screen(terminal, "ready-2");
        rpc.write(terminal, b"\x03"); // Ctrl+C
        rpc.wait_for_screen(terminal, "interrupted-6");
    }
}

/// M6: Een gebruiker moet op een later moment opnieuw toegang kunnen krijgen tot een actief
/// proces.
mod m06_reconnect_to_a_running_process {
    use super::*;

    #[test]
    fn a_later_connection_sees_the_same_process_and_its_output() {
        let h = Harness::new();
        let cmd = h.script(
            "repl",
            &format!(
                "echo $$ > {}; echo \"ready-$((1+1))\"; while read line; do echo \"got:$line\"; done",
                h.path("pid").display()
            ),
        );
        h.ok(&["run", "-n", "repl", &cmd]);
        let pid = read_pid(&h.path("pid"));

        // First visit: interact, then go away.
        {
            let rpc = h.rpc();
            let terminal = rpc.terminal("repl");
            rpc.wait_for_screen(terminal, "ready-2");
            rpc.write(terminal, b"first\r");
            rpc.wait_for_screen(terminal, "got:first");
        }
        std::thread::sleep(Duration::from_millis(500));

        // Later visit: the same process, with what happened before still on screen.
        let rpc = h.rpc();
        let terminal = rpc.terminal("repl");
        assert!(pid_alive(pid), "the process did not survive the disconnect");
        assert_eq!(read_pid(&h.path("pid")), pid, "the process was restarted");
        rpc.wait_for_screen(terminal, "got:first");
        rpc.write(terminal, b"second\r");
        rpc.wait_for_screen(terminal, "got:second");
    }

    #[test]
    fn attach_finds_a_session_started_earlier() {
        let h = Harness::new();
        h.ok(&["run", "-n", "later", "sleep 300"]);
        std::thread::sleep(Duration::from_millis(300));

        // Without a terminal the TUI cannot open, but the session was found: the error is
        // about the terminal, not about the session.
        let err = h.fails(&["attach", "later"]);
        assert!(err.contains("needs a terminal"), "got: {err}");
    }
}

/// M8: Een gebruiker moet via de commandoregel (CLI) minimaal een proces kunnen starten en
/// de TUI kunnen openen.
///
/// Starting a process is covered by M1. Here only that the CLI opens the TUI: it is
/// started in a pseudo terminal and must take over the screen. What the TUI then shows is
/// not tested.
mod m08_cli_starts_processes_and_opens_the_tui {
    use super::*;
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::io::Read;
    use std::sync::mpsc;

    /// Runs `sessiond <args>` in a pty and waits for it to switch to the alternate screen.
    fn opens_tui(h: &Harness, args: &[&str]) -> bool {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: ROWS,
                cols: COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let std_cmd = h.command(args);
        let mut cmd = CommandBuilder::new(BIN);
        cmd.args(args);
        for (key, value) in std_cmd.get_envs() {
            match value {
                Some(value) => cmd.env(key, value),
                None => cmd.env_remove(key),
            }
        }
        cmd.env("TERM", "xterm-256color");
        let mut child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });

        let mut seen = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let opened = loop {
            if seen.windows(8).any(|w| w == b"\x1b[?1049h") {
                break true;
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match rx.recv_timeout(left) {
                Ok(bytes) => seen.extend(bytes),
                Err(_) => break false,
            }
        };
        let _ = child.kill();
        let _ = child.wait();
        opened
    }

    #[test]
    fn sessiond_without_arguments_opens_the_tui() {
        let h = Harness::new();
        assert!(opens_tui(&h, &[]), "`sessiond` did not open the TUI");
    }

    #[test]
    fn attach_opens_the_tui_on_a_session() {
        let h = Harness::new();
        h.ok(&["run", "-n", "target", "sleep 300"]);
        assert!(opens_tui(&h, &["attach", "target"]), "`sessiond attach` did not open the TUI");
    }
}

/// M9: Het systeem moet onverwacht beëindigde processen automatisch opnieuw kunnen starten.
mod m09_crashed_processes_are_restarted {
    use super::*;

    #[test]
    fn a_crashing_service_is_started_again() {
        require_systemd!();
        let h = Harness::new();
        let name = unique("acc-m09");
        let _guard = ServiceGuard::new(&h, &name);
        let pids = h.path("pids");
        let cmd = h.script("crash", &format!("echo $$ >> {}; sleep 1; exit 3", pids.display()));

        h.ok(&["run", "--sysd", "-n", &name, &cmd]);

        wait_until(Duration::from_secs(30), "the crashed command ran again", || line_count(&pids) >= 2);
        assert!(n_restarts(&name) >= 1, "systemd did not count a restart");
    }

    #[test]
    fn a_process_killed_from_outside_is_started_again() {
        require_systemd!();
        let h = Harness::new();
        let name = unique("acc-m09");
        let _guard = ServiceGuard::new(&h, &name);
        let pids = h.path("pids");
        let cmd = h.script("victim", &format!("echo $$ >> {}; exec sleep 300", pids.display()));

        h.ok(&["run", "--sysd", "-n", &name, &cmd]);
        let pid = read_pid(&pids);
        // SIGKILL, as the OOM killer would: not a stop the user asked for.
        // SAFETY: the pid is the test's own `sleep`.
        unsafe { libc::kill(pid, libc::SIGKILL) };

        wait_until(Duration::from_secs(30), "the killed command ran again", || line_count(&pids) >= 2);
        let new_pid = read_pid(&pids);
        assert_ne!(new_pid, pid);
        assert!(pid_alive(new_pid));
    }
}

/// M10: Het systeem moet onderscheid maken tussen onverwachte beëindiging en een bewuste
/// stopactie van de gebruiker.
///
/// The "unexpected" side is M9; these check that deliberate stops are left alone.
mod m10_deliberate_stops_are_not_restarted {
    use super::*;

    /// Longer than systemd's `RestartSec` (3s): a restart would have happened by now.
    const RESTART_WINDOW: Duration = Duration::from_secs(6);

    fn assert_not_restarted(name: &str, pids: &std::path::Path) {
        std::thread::sleep(RESTART_WINDOW);
        assert_eq!(line_count(pids), 1, "the command was started again");
        assert_eq!(n_restarts(name), 0, "systemd restarted the service");
    }

    #[test]
    fn a_clean_exit_is_not_restarted() {
        require_systemd!();
        let h = Harness::new();
        let name = unique("acc-m10");
        let _guard = ServiceGuard::new(&h, &name);
        let pids = h.path("pids");
        let cmd = h.script("clean", &format!("echo $$ >> {}; sleep 1; exit 0", pids.display()));

        h.ok(&["run", "--sysd", "-n", &name, &cmd]);
        let pid = read_pid(&pids);
        assert!(wait_for_exit(pid, Duration::from_secs(10)));

        assert_not_restarted(&name, &pids);
    }

    #[test]
    fn a_process_terminated_with_sigterm_is_not_restarted() {
        require_systemd!();
        let h = Harness::new();
        let name = unique("acc-m10");
        let _guard = ServiceGuard::new(&h, &name);
        let pids = h.path("pids");
        let cmd = h.script("term", &format!("echo $$ >> {}; exec sleep 300", pids.display()));

        h.ok(&["run", "--sysd", "-n", &name, &cmd]);
        let pid = read_pid(&pids);
        // SAFETY: the pid is the test's own `sleep`.
        unsafe { libc::kill(pid, libc::SIGTERM) };
        assert!(wait_for_exit(pid, Duration::from_secs(10)));

        assert_not_restarted(&name, &pids);
    }

    #[test]
    fn ctrl_c_in_the_window_counts_as_a_deliberate_stop() {
        require_systemd!();
        let h = Harness::new();
        let name = unique("acc-m10");
        let _guard = ServiceGuard::new(&h, &name);
        let pids = h.path("pids");
        // Exits with an error code on Ctrl+C, which on its own would look like a crash.
        let cmd = h.script(
            "ctrlc",
            &format!("trap 'exit 1' INT; echo $$ >> {}; while :; do sleep 0.1; done", pids.display()),
        );

        h.ok(&["run", "--sysd", "-n", &name, &cmd]);
        let pid = read_pid(&pids);
        let rpc = h.rpc();
        rpc.write(rpc.terminal(&name), b"\x03");
        assert!(wait_for_exit(pid, Duration::from_secs(10)), "Ctrl+C did not stop the command");

        assert_not_restarted(&name, &pids);
    }

    #[test]
    fn service_stop_keeps_the_service_stopped() {
        require_systemd!();
        let h = Harness::new();
        let name = unique("acc-m10");
        let _guard = ServiceGuard::new(&h, &name);
        let pids = h.path("pids");
        let cmd = h.script("stop", &format!("echo $$ >> {}; exec sleep 300", pids.display()));

        h.ok(&["run", "--sysd", "-n", &name, &cmd]);
        let pid = read_pid(&pids);
        h.ok(&["service", "stop", &name]);
        assert!(wait_for_exit(pid, Duration::from_secs(15)), "`service stop` did not stop the command");

        assert_not_restarted(&name, &pids);
        assert_eq!(active_state(&name), "inactive");
        assert_eq!(h.list_line(&name).unwrap(), format!("- {name} [service, stopped, disabled]"));
    }
}

/// M11: Het systeem moet processen gecontroleerd kunnen beëindigen, waarbij processen de
/// gelegenheid krijgen om netjes af te sluiten.
mod m11_graceful_termination {
    use super::*;

    /// A command that takes a second to clean up after SIGTERM, then writes `cleaned`.
    fn slow_shutdown_command(h: &Harness) -> String {
        h.script(
            "graceful",
            &format!(
                "trap 'sleep 1; echo cleaned > {}; exit 0' TERM; echo $$ > {}; while :; do sleep 0.1; done",
                h.path("cleaned").display(),
                h.path("pid").display()
            ),
        )
    }

    #[test]
    fn killing_a_session_lets_its_process_clean_up() {
        let h = Harness::new();
        h.ok(&["run", "-n", "srv", &slow_shutdown_command(&h)]);
        let pid = read_pid(&h.path("pid"));

        h.ok(&["kill", "srv"]);

        assert_eq!(wait_for_file(&h.path("cleaned")), "cleaned\n", "no chance to clean up");
        assert!(wait_for_exit(pid, Duration::from_secs(10)));
    }

    #[test]
    fn daemon_stop_waits_until_processes_have_cleaned_up() {
        let h = Harness::new();
        h.ok(&["run", "-n", "srv", &slow_shutdown_command(&h)]);
        let pid = read_pid(&h.path("pid"));

        h.ok(&["daemon", "stop"]);

        // Checked right away: the stop only returns once the process is done.
        assert_eq!(fs::read_to_string(h.path("cleaned")).unwrap_or_default(), "cleaned\n");
        assert!(!pid_alive(pid));
    }

    #[test]
    fn stopping_a_service_lets_its_process_clean_up() {
        require_systemd!();
        let h = Harness::new();
        let name = unique("acc-m11");
        let _guard = ServiceGuard::new(&h, &name);
        h.ok(&["run", "--sysd", "-n", &name, &slow_shutdown_command(&h)]);
        let pid = read_pid(&h.path("pid"));

        h.ok(&["service", "stop", &name]);

        assert_eq!(wait_for_file(&h.path("cleaned")), "cleaned\n", "no chance to clean up");
        assert!(wait_for_exit(pid, Duration::from_secs(10)));
    }

    /// The README promises: "The stop only finishes [...] once the old process is gone",
    /// so a script can rely on the process being done when `service stop` returns.
    #[test]
    fn service_stop_returns_only_after_the_process_has_cleaned_up() {
        require_systemd!();
        let h = Harness::new();
        let name = unique("acc-m11");
        let _guard = ServiceGuard::new(&h, &name);
        h.ok(&["run", "--sysd", "-n", &name, &slow_shutdown_command(&h)]);
        let pid = read_pid(&h.path("pid"));

        h.ok(&["service", "stop", &name]);

        // Checked right away, without waiting.
        assert_eq!(fs::read_to_string(h.path("cleaned")).unwrap_or_default(), "cleaned\n");
        assert!(!pid_alive(pid));
    }
}

/// M12: Een gebruiker moet op systemd gebaseerde processen kunnen starten, stoppen,
/// herstarten, inschakelen (enable) en uitschakelen (disable).
mod m12_manage_systemd_services {
    use super::*;

    #[test]
    fn start_stop_restart_enable_disable() {
        require_systemd!();
        let h = Harness::new();
        let name = unique("acc-m12");
        let _guard = ServiceGuard::new(&h, &name);
        let pids = h.path("pids");
        let cmd = h.script("svc", &format!("echo $$ >> {}; exec sleep 300", pids.display()));
        let active = |state: &str| {
            wait_until(Duration::from_secs(15), &format!("{name} is {state}"), || active_state(&name) == state)
        };

        h.ok(&["run", "--sysd", "-n", &name, &cmd]);
        active("active");
        let first = read_pid(&pids);

        h.ok(&["service", "stop", &name]);
        active("inactive");
        assert!(!pid_alive(first));
        assert_eq!(h.list_line(&name).unwrap(), format!("- {name} [service, stopped, disabled]"));

        h.ok(&["service", "start", &name]);
        active("active");
        wait_until(Duration::from_secs(10), "the command started again", || line_count(&pids) == 2);
        let second = read_pid(&pids);
        assert!(pid_alive(second));

        h.ok(&["service", "restart", &name]);
        active("active");
        wait_until(Duration::from_secs(10), "the command restarted", || line_count(&pids) == 3);
        assert!(!pid_alive(second), "restart left the old process running");
        assert!(pid_alive(read_pid(&pids)));

        h.ok(&["service", "enable", &name]);
        assert_eq!(unit_file_state(&name), "enabled");
        wait_until(Duration::from_secs(5), "list shows enabled", || {
            h.list_line(&name).unwrap().ends_with("[service, running, enabled]")
        });

        h.ok(&["service", "disable", &name]);
        assert_eq!(unit_file_state(&name), "disabled");
        wait_until(Duration::from_secs(5), "list shows disabled", || {
            h.list_line(&name).unwrap().ends_with("[service, running, disabled]")
        });
    }

    #[test]
    fn service_actions_are_refused_for_sessions_that_are_not_services() {
        let h = Harness::new();
        h.ok(&["run", "-n", "plain", "sleep 300"]);

        for action in ["start", "stop", "restart", "enable", "disable"] {
            h.fails(&["service", action, "plain"]);
        }
        assert_eq!(h.sessions(), ["plain"], "a refused action changed the session");
    }
}

/// M13: Een gebruiker moet een bestaande sessie die niet op systemd gebaseerd is kunnen
/// exporteren naar een op systemd gebaseerde sessie.
mod m13_export_a_session_to_systemd {
    use super::*;

    #[test]
    fn exporting_writes_a_service_for_the_session() {
        let h = Harness::with_isolated_sysd();
        h.ok(&["run", "-n", "plain", "sleep 300"]);

        h.rpc().export_to_sysd("plain").unwrap();

        let unit = fs::read_to_string(h.sysd_dir().join("plain.service")).expect("no unit file written");
        assert!(unit.contains("ExecStart="), "not a usable unit file:\n{unit}");
        let config = fs::read_to_string(h.data_dir().join("plain.yaml")).expect("no session file written");
        assert!(config.contains("sleep 300"), "the command was not kept:\n{config}");
        assert_eq!(h.list_line("plain").unwrap(), "- plain [service, stopped, disabled]");
    }

    #[test]
    fn an_exported_session_runs_as_a_systemd_service() {
        require_systemd!();
        let h = Harness::new();
        let name = unique("acc-m13");
        let _guard = ServiceGuard::new(&h, &name);
        let pids = h.path("pids");
        let cmd = h.script("svc", &format!("echo $$ >> {}; exec sleep 300", pids.display()));
        h.ok(&["run", "-n", &name, &cmd]);
        read_pid(&pids);

        h.rpc().export_to_sysd(&name).unwrap();
        h.ok(&["service", "start", &name]);

        wait_until(Duration::from_secs(15), "the unit is active", || active_state(&name) == "active");
        wait_until(Duration::from_secs(10), "the command runs as a service", || line_count(&pids) == 2);
        assert!(pid_alive(read_pid(&pids)));
    }

    #[test]
    fn a_session_that_already_is_a_service_cannot_be_exported_again() {
        let h = Harness::with_isolated_sysd();
        h.ok(&["run", "-n", "plain", "sleep 300"]);
        let rpc = h.rpc();
        rpc.export_to_sysd("plain").unwrap();

        assert!(rpc.export_to_sysd("plain").is_err());
        assert!(h.sysd_dir().join("plain.service").is_file());
    }
}

/// M14: Een gebruiker moet bestaande sessies en processen kunnen aanpassen zonder deze
/// volledig opnieuw te configureren.
mod m14_change_sessions_without_reconfiguring {
    use super::*;

    #[test]
    fn a_running_session_can_get_another_window_without_restarting() {
        let h = Harness::new();
        let cmd = h.script("a", &format!("echo $$ > {}; exec sleep 300", h.path("pid").display()));
        h.ok(&["run", "-n", "live", &cmd]);
        let pid = read_pid(&h.path("pid"));

        let rpc = h.rpc();
        let session = rpc.create_window("live");
        rpc.write(session.windows_info[1].terminal_id, b"sleep 301\r");
        std::thread::sleep(Duration::from_millis(500));

        assert_eq!(read_pid(&h.path("pid")), pid, "the session was restarted");
        assert!(pid_alive(pid));
        let (_, config) = export(&h, "live");
        assert!(config.contains(&cmd), "first window lost:\n{config}");
        assert!(config.contains("sleep 301"), "new window missing:\n{config}");
    }

    #[test]
    fn a_service_keeps_its_changed_layout_across_restarts() {
        require_systemd!();
        let h = Harness::new();
        let name = unique("acc-m14");
        let _guard = ServiceGuard::new(&h, &name);
        h.ok(&["run", "--sysd", "-n", &name, "sleep 300"]);
        wait_for_service_running(&h, &name);

        // Change the running service: add a window running another command.
        let rpc = h.rpc();
        let session = rpc.create_window(&name);
        rpc.write(session.windows_info[1].terminal_id, b"sleep 301\r");
        std::thread::sleep(Duration::from_millis(500));

        let out = h.ok(&["service", "update", &name]);
        let path = out.lines().find_map(|l| l.trim().strip_prefix("wrote ")).expect("no file reported");
        let config = fs::read_to_string(path).unwrap();
        assert!(config.contains("sleep 300") && config.contains("sleep 301"), "layout not saved:\n{config}");

        h.ok(&["service", "restart", &name]);
        wait_until(Duration::from_secs(15), "the restarted service has both windows", || {
            rpc.sessions()
                .iter()
                .find(|s| s.name == name)
                .is_some_and(|s| s.windows_info.len() == 2)
        });
    }

    fn export(h: &Harness, name: &str) -> (std::path::PathBuf, String) {
        let dir = h.path("export");
        fs::create_dir_all(&dir).unwrap();
        h.ok(&["export", name, "--dir", dir.to_str().unwrap()]);
        let path = dir.join(format!("{name}.yaml"));
        let contents = fs::read_to_string(&path).unwrap();
        (path, contents)
    }
}

/// M15: Een gebruiker moet sessies kunnen configureren en configuraties kunnen importeren
/// en exporteren.
mod m15_configure_import_and_export_sessions {
    use super::*;
    use sessiond::backend::storage::session_files::SessionConfig;

    #[test]
    fn export_then_import_recreates_the_session() {
        let h = Harness::new();
        h.ok(&["run", "-n", "conf", "sleep 300"]);
        let dir = h.path("export");
        fs::create_dir(&dir).unwrap();

        h.ok(&["export", "conf", "--dir", dir.to_str().unwrap()]);
        let file = dir.join("conf.yaml");
        let original = fs::read_to_string(&file).unwrap();
        let config: SessionConfig = serde_yaml::from_str(&original).unwrap();
        assert_eq!(config.name, "conf");
        assert_eq!(config.windows.len(), 1);
        assert_eq!(config.windows[0].command, "sleep 300");

        h.ok(&["kill", "conf"]);
        h.ok(&["import", file.to_str().unwrap()]);

        assert_eq!(h.sessions(), ["conf"]);
        fs::remove_file(&file).unwrap();
        h.ok(&["export", "conf", "--dir", dir.to_str().unwrap()]);
        assert_eq!(fs::read_to_string(&file).unwrap(), original, "the imported session differs");
    }

    #[test]
    fn a_configuration_can_be_written_by_hand_and_imported() {
        let h = Harness::new();
        let proof_a = h.path("a");
        let proof_b = h.path("b");
        let config = h.path("handmade.yaml");
        fs::write(
            &config,
            format!(
                "name: handmade\n\
                 environment:\n  GREETING: hello\n\
                 windows:\n\
                 - command: pwd > {a}; echo $GREETING >> {a}; sleep 300\n  working_directory: /tmp\n\
                 - command: pwd > {b}; sleep 300\n  working_directory: /\n",
                a = proof_a.display(),
                b = proof_b.display()
            ),
        )
        .unwrap();

        h.ok(&["import", config.to_str().unwrap()]);

        assert_eq!(h.sessions(), ["handmade"]);
        assert_eq!(wait_for_file(&proof_a), "/tmp\nhello\n", "directory or environment not applied");
        assert_eq!(wait_for_file(&proof_b), "/\n");
    }

    #[test]
    fn an_edited_configuration_imports_with_the_changes() {
        let h = Harness::new();
        h.ok(&["run", "-n", "before", "sleep 300"]);
        let dir = h.path("export");
        fs::create_dir(&dir).unwrap();
        h.ok(&["export", "before", "--dir", dir.to_str().unwrap()]);
        h.ok(&["kill", "before"]);

        let file = dir.join("before.yaml");
        let proof = h.path("proof");
        let mut config: SessionConfig = serde_yaml::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        config.name = "after".into();
        config.windows[0].command = format!("echo edited > {}; sleep 300", proof.display());
        fs::write(&file, serde_yaml::to_string(&config).unwrap()).unwrap();

        h.ok(&["import", file.to_str().unwrap()]);

        assert_eq!(h.sessions(), ["after"]);
        assert_eq!(wait_for_file(&proof), "edited\n");
    }

    #[test]
    fn an_invalid_configuration_is_rejected_and_starts_nothing() {
        let h = Harness::new();
        let file = h.path("broken.yaml");
        fs::write(&file, "name: [unclosed\n").unwrap();

        let err = h.fails(&["import", file.to_str().unwrap()]);

        assert!(err.contains("broken.yaml"), "the error does not say which file: {err}");
        assert!(h.sessions().is_empty());
    }
}

/// M16: Het systeem moet voorkomen dat gebruikers sessies van andere gebruikers kunnen
/// aanpassen.
mod m16_other_users_cannot_touch_sessions {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_daemon_socket_is_only_accessible_by_its_owner() {
        let h = Harness::new();
        h.ok(&["run", "-n", "mine", "sleep 300"]);

        assert_eq!(mode_of(&h.socket()), 0o600);
    }

    /// Runs `sessiond` with the default socket location under `runtime_dir`.
    fn default_socket_command(h: &Harness, runtime_dir: &std::path::Path, args: &[&str]) -> std::process::Output {
        h.command(args)
            .env_remove("SESSIOND_SOCKET")
            .env("XDG_RUNTIME_DIR", runtime_dir)
            .output()
            .unwrap()
    }

    #[test]
    fn the_default_socket_lives_in_a_private_directory() {
        let h = Harness::new();
        let runtime = h.path("run");
        fs::create_dir(&runtime).unwrap();
        // Even if the directory already exists with loose permissions.
        let socket_dir = runtime.join("sessiond");
        fs::create_dir(&socket_dir).unwrap();
        fs::set_permissions(&socket_dir, fs::Permissions::from_mode(0o777)).unwrap();

        let out = default_socket_command(&h, &runtime, &["run", "-n", "mine", "sleep 300"]);
        let socket = socket_dir.join("sessiond.sock");
        let modes = socket.exists().then(|| (mode_of(&socket_dir), mode_of(&socket)));
        let _ = default_socket_command(&h, &runtime, &["daemon", "stop"]);

        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(modes, Some((0o700, 0o600)), "(directory, socket) modes");
    }

    #[test]
    fn service_files_with_the_users_environment_are_private() {
        let h = Harness::with_isolated_sysd();
        h.ok(&["run", "-n", "starter", "sleep 300"]);

        h.rpc().create_sysd_session("secret", "sleep 300").unwrap();

        assert_eq!(mode_of(&h.data_dir().join("secret.yaml")), 0o600);
    }

    /// Only possible as root: connect as another user and try to change a session.
    #[test]
    fn another_user_cannot_connect_to_the_daemon() {
        // SAFETY: getuid cannot fail.
        if unsafe { libc::getuid() } != 0 {
            eprintln!("SKIPPED: needs root to act as another user");
            return;
        }
        use std::os::unix::process::CommandExt;
        let h = Harness::new();
        h.ok(&["run", "-n", "mine", "sleep 300"]);
        // Let the other user reach the socket file itself, so only the daemon can refuse.
        fs::set_permissions(h.dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(h.socket(), fs::Permissions::from_mode(0o666)).unwrap();

        let out = h.command(&["kill", "mine"]).uid(65534).gid(65534).output().unwrap();

        assert!(!out.status.success(), "another user killed the session");
        assert_eq!(h.sessions(), ["mine"]);
    }
}
