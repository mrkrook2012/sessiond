//! Acceptance tests for the Should haves (S1-S7).
//!
//! S5 (shortcuts shown in the TUI) and the TUI start-up time in S6 are about the TUI
//! itself and are not tested here.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use crate::support::*;

/// A generated name: two lowercase words joined by a dash, like `banana-harbor`.
fn is_recognizable_name(name: &str) -> bool {
    let words: Vec<&str> = name.split('-').collect();
    words.len() == 2
        && words
            .iter()
            .all(|word| word.len() >= 2 && word.chars().all(|c| c.is_ascii_lowercase()))
}

/// S1: Het systeem moet automatisch herkenbare namen toekennen aan sessies waarvoor geen
/// naam is opgegeven.
mod s01_generated_session_names {
    use super::*;

    #[test]
    fn a_session_without_a_name_gets_a_recognizable_one() {
        let h = Harness::new();

        let out = h.ok(&["run", "sleep 300"]);

        let sessions = h.sessions();
        assert_eq!(sessions.len(), 1);
        let name = &sessions[0];
        assert!(is_recognizable_name(name), "not a recognizable name: {name}");
        // The user is told which name it got.
        assert_eq!(out.trim(), format!("Started session '{name}'"));
    }

    #[test]
    fn generated_names_are_unique() {
        let h = Harness::new();
        for _ in 0..8 {
            h.ok(&["run", "sleep 300"]);
        }

        let mut names = h.sessions();
        assert_eq!(names.len(), 8);
        names.dedup();
        assert_eq!(names.len(), 8, "a name was given out twice: {names:?}");
    }

    /// The TUI creates sessions without asking for a name first.
    #[test]
    fn a_session_created_without_a_name_over_rpc_gets_one_too() {
        let h = Harness::new();
        h.ok(&["run", "-n", "first", "sleep 300"]);

        h.rpc().create_session(None, "sleep 300");

        let names = h.sessions();
        let generated: Vec<_> = names.iter().filter(|n| *n != "first").collect();
        assert_eq!(generated.len(), 1, "got: {names:?}");
        assert!(is_recognizable_name(generated[0]), "not a recognizable name: {}", generated[0]);
    }
}

/// S2: Een gebruiker moet eerdere uitvoer van een proces kunnen teruglezen.
mod s02_scroll_back_through_output {
    use super::*;

    fn has_line(screen: &str, line: &str) -> bool {
        screen.lines().any(|l| l.trim_end() == line)
    }

    #[test]
    fn output_that_scrolled_off_screen_can_be_read_back() {
        let h = Harness::new();
        let cmd = h.script("many", "i=1; while [ $i -le 300 ]; do echo \"line-$i\"; i=$((i+1)); done; sleep 300");
        h.ok(&["run", "-n", "many", &cmd]);

        let rpc = h.rpc();
        let terminal = rpc.terminal("many");
        let live = rpc.wait_for_screen(terminal, "line-300");
        assert!(!has_line(&live, "line-5"), "test needs line-5 to be off screen:\n{live}");

        // All the way back (the daemon clamps to the oldest line it has).
        let top = rpc.screen_at(terminal, u32::MAX);
        assert!(has_line(&top, "line-5"), "early output is gone:\n{top}");

        // Partway back.
        let middle = rpc.screen_at(terminal, 150);
        assert!(!has_line(&middle, "line-300"), "not scrolled:\n{middle}");
        assert!(
            (100..=200).any(|i| has_line(&middle, &format!("line-{i}"))),
            "expected lines around 150 back:\n{middle}"
        );
    }

    #[test]
    fn output_stays_readable_after_the_process_has_exited() {
        let h = Harness::new();
        let cmd = h.script("short", &format!("echo \"result-$((6*7))\"; echo $$ > {}", h.path("pid").display()));
        h.ok(&["run", "-n", "short", &cmd]);
        let pid = read_pid(&h.path("pid"));
        assert!(wait_for_exit(pid, Duration::from_secs(10)));

        let rpc = h.rpc();
        rpc.wait_for_screen(rpc.terminal("short"), "result-42");
    }
}

/// S3: Naast de minimale CLI uit M8 moet alle functionaliteit van de TUI ook via de
/// commandoregel (CLI) uitgevoerd kunnen worden.
///
/// The TUI's actions, and the CLI command for each. Most are tested for behaviour under
/// their own requirement (see the comments); here the remaining ones.
mod s03_everything_in_the_tui_is_in_the_cli {
    use super::*;

    #[test]
    fn every_tui_action_with_a_cli_command_is_documented_in_the_help() {
        let h = Harness::new();
        let mapped: &[(&str, &[&str])] = &[
            ("n: new session", &["run"]),                    // M1
            ("session overview with status", &["list"]),     // M12
            ("o/Enter: open a session", &["attach"]),        // M6
            ("x/d: kill a session", &["kill"]),              // M3
            ("x/d: delete a service", &["service", "delete"]),
            ("s/R/a: start, stop, restart, enable, disable", &["service", "start"]), // M12
            ("u: save a service's layout", &["service", "update"]), // M14
            ("f: export to a file", &["export"]),            // M15
            ("e: turn a session into a service", &["export"]),
            ("Ctrl-b c: new window", &["window", "new"]),
            ("Ctrl-b x: close a window", &["window", "kill"]),
        ];
        for (action, command) in mapped {
            let mut args = vec!["help"];
            args.extend_from_slice(command);
            let out = h.raw(&args);
            assert!(out.status.success(), "no CLI command for TUI action '{action}' ({command:?})");
        }
    }

    #[test]
    fn listing_shows_every_session_and_its_status() {
        let h = Harness::with_isolated_sysd();
        h.ok(&["run", "-n", "plain", "sleep 300"]);
        h.rpc().create_sysd_session("svc", "sleep 300").unwrap();

        // In no particular order.
        let list = h.ok(&["list"]);
        let mut lines: Vec<&str> = list.lines().collect();
        lines.sort();
        assert_eq!(lines, ["- plain", "- svc [service, stopped, disabled]", "Active sessions:"]);
        assert_eq!(h.ok(&["list", "--services", "--names"]), "svc\n");
    }

    #[test]
    fn a_service_can_be_deleted() {
        let h = Harness::with_isolated_sysd();
        h.ok(&["run", "-n", "plain", "sleep 300"]);
        h.rpc().create_sysd_session("svc", "sleep 300").unwrap();

        h.ok(&["service", "delete", "svc"]);

        assert_eq!(h.sessions(), ["plain"]);
        assert!(!h.sysd_dir().join("svc.service").exists());
        assert!(!h.data_dir().join("svc.yaml").exists());
    }

    #[test]
    fn a_session_can_be_exported_to_systemd() {
        let h = Harness::with_isolated_sysd();
        h.ok(&["run", "-n", "plain", "sleep 300"]);

        let out = h.ok(&["export", "--sysd", "plain"]);

        assert!(out.contains("service start plain"), "no hint how to start it: {out}");
        assert!(h.sysd_dir().join("plain.service").is_file());
        assert_eq!(h.list_line("plain").unwrap(), "- plain [service, stopped, disabled]");

        // A service cannot be exported again, and the file and the service stay.
        h.fails(&["export", "--sysd", "plain"]);
        assert!(h.sysd_dir().join("plain.service").is_file());
        assert_eq!(h.sessions(), ["plain"]);
    }

    #[test]
    fn export_takes_either_a_directory_or_sysd() {
        let h = Harness::new();
        h.ok(&["run", "-n", "plain", "sleep 300"]);

        let err = h.fails(&["export", "--sysd", "--dir", "/tmp", "plain"]);
        assert!(err.contains("cannot be used with"), "got: {err}");
        assert_eq!(h.list_line("plain").unwrap(), "- plain", "the session was changed");
    }

    #[test]
    fn a_window_can_be_added_to_a_session() {
        let h = Harness::new();
        h.ok(&["run", "-n", "work", "sleep 300"]);
        let proof = h.path("proof");

        let out = h.ok(&["window", "new", "work", &format!("echo added > {}; sleep 300", proof.display())]);

        assert_eq!(out.trim(), "Added window 2 to session 'work'");
        assert_eq!(wait_for_file(&proof), "added\n");
        assert_eq!(h.rpc().terminals("work").len(), 2);
    }

    #[test]
    fn a_window_with_a_command_and_arguments_gets_them_unchanged() {
        let h = Harness::new();
        h.ok(&["run", "-n", "work", "sleep 300"]);
        let proof = h.path("proof with spaces");

        h.ok(&["window", "new", "work", "sh", "-c", "echo \"$0\" > \"$1\"; sleep 300", "a  b", proof.to_str().unwrap()]);

        assert_eq!(wait_for_file(&proof), "a  b\n");
    }

    #[test]
    fn a_window_without_a_command_is_a_shell() {
        let h = Harness::new();
        h.ok(&["run", "-n", "work", "sleep 300"]);

        h.ok(&["window", "new", "work"]);

        let rpc = h.rpc();
        let shell = rpc.terminals("work")[1];
        rpc.write(shell, b"echo \"shell-$((6*7))\"\r");
        rpc.wait_for_screen(shell, "shell-42");
    }

    #[test]
    fn a_window_can_be_closed() {
        let h = Harness::new();
        let first = h.script("first", &format!("echo $$ > {}; exec sleep 300", h.path("first.pid").display()));
        h.ok(&["run", "-n", "work", &first]);
        let second = h.script("second", &format!("echo $$ > {}; exec sleep 300", h.path("second.pid").display()));
        h.ok(&["window", "new", "work", &second]);
        let (first, second) = (read_pid(&h.path("first.pid")), read_pid(&h.path("second.pid")));

        let out = h.ok(&["window", "kill", "work", "2"]);

        assert_eq!(out.trim(), "Closed window 2 of session 'work'");
        assert!(wait_for_exit(second, Duration::from_secs(10)), "the closed window's process still runs");
        assert!(pid_alive(first), "the other window was closed too");
        assert_eq!(h.rpc().terminals("work").len(), 1);
        assert_eq!(h.sessions(), ["work"]);
    }

    #[test]
    fn closing_the_last_window_ends_the_session() {
        let h = Harness::new();
        h.ok(&["run", "-n", "work", "sleep 300"]);

        let out = h.ok(&["window", "kill", "work", "1"]);

        assert!(out.contains("session 'work' ended"), "got: {out}");
        assert!(h.sessions().is_empty());
    }

    #[test]
    fn closing_a_window_that_does_not_exist_fails() {
        let h = Harness::new();
        h.ok(&["run", "-n", "work", "sleep 300"]);

        for number in ["0", "2"] {
            let err = h.fails(&["window", "kill", "work", number]);
            assert!(err.contains("no window") && err.contains("1 to 1"), "window {number}: {err}");
        }
        let err = h.fails(&["window", "kill", "nope", "1"]);
        assert!(err.contains("Session not found"), "got: {err}");
        assert_eq!(h.sessions(), ["work"]);
    }

    #[test]
    fn a_stopped_service_gets_no_windows() {
        let h = Harness::with_isolated_sysd();
        h.ok(&["run", "-n", "plain", "sleep 300"]);
        h.rpc().create_sysd_session("svc", "sleep 300").unwrap();

        h.fails(&["window", "new", "svc"]);
        h.fails(&["window", "kill", "svc", "1"]);
        assert_eq!(h.list_line("svc").unwrap(), "- svc [service, stopped, disabled]");
    }
}

/// S4: Het systeem moet in de CLI automatische aanvulling bieden voor commando's en
/// sessienamen.
mod s04_shell_completion {
    use super::*;

    fn fish_available() -> bool {
        Command::new("fish").arg("--version").output().is_ok()
    }

    /// The candidates fish offers for `line`, as if TAB was pressed, with our script loaded.
    fn complete(h: &Harness, script: &Path, line: &str) -> Vec<String> {
        let bin_dir = Path::new(BIN).parent().unwrap();
        let path = format!("{}:{}", bin_dir.display(), std::env::var("PATH").unwrap());
        let out = Command::new("fish")
            .args(["--no-config", "-c"])
            .arg(format!("source {}; complete -C '{}'", script.display(), line.replace('\'', "\\'")))
            .env("PATH", path)
            .env("SESSIOND_SOCKET", h.socket())
            .env("SESSIOND_DATA_DIR", h.data_dir())
            .env("SESSIOND_SYSD_DIR", h.sysd_dir())
            .output()
            .expect("failed to run fish");
        assert!(out.status.success(), "fish failed: {}", String::from_utf8_lossy(&out.stderr));
        let mut candidates: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|line| line.split('\t').next().unwrap().to_owned())
            .collect();
        candidates.sort();
        candidates
    }

    fn setup() -> Option<(Harness, std::path::PathBuf)> {
        if !fish_available() {
            eprintln!("SKIPPED: fish is not installed");
            return None;
        }
        let h = Harness::with_isolated_sysd();
        let script = h.path("sessiond.fish");
        fs::write(&script, h.ok(&["completions", "fish"])).unwrap();
        Some((h, script))
    }

    #[test]
    fn commands_are_completed() {
        let Some((h, script)) = setup() else { return };

        let top = complete(&h, &script, "sessiond ");
        for command in ["run", "list", "attach", "kill", "service", "window", "export", "import", "daemon"] {
            assert!(top.contains(&command.to_owned()), "{command} missing from {top:?}");
        }
        assert!(!top.iter().any(|c| c.starts_with("__internal")), "internal commands offered: {top:?}");

        let service = complete(&h, &script, "sessiond service ");
        for command in ["start", "stop", "restart", "enable", "disable", "update", "delete"] {
            assert!(service.contains(&command.to_owned()), "{command} missing from {service:?}");
        }

        assert_eq!(complete(&h, &script, "sessiond ser"), ["service"]);
        let window = complete(&h, &script, "sessiond window ");
        assert!(window.contains(&"new".to_owned()) && window.contains(&"kill".to_owned()), "got {window:?}");
    }

    #[test]
    fn session_names_are_completed() {
        let Some((h, script)) = setup() else { return };
        h.ok(&["run", "-n", "webserver", "sleep 300"]);
        h.ok(&["run", "-n", "database", "sleep 300"]);
        h.rpc().create_sysd_session("backup", "sleep 300").unwrap();

        assert_eq!(complete(&h, &script, "sessiond attach "), ["backup", "database", "webserver"]);
        assert_eq!(complete(&h, &script, "sessiond kill "), ["backup", "database", "webserver"]);
        assert_eq!(complete(&h, &script, "sessiond export w"), ["webserver"]);
        assert_eq!(complete(&h, &script, "sessiond window new d"), ["database"]);
        assert_eq!(complete(&h, &script, "sessiond window kill w"), ["webserver"]);
        // Service commands only offer services.
        assert_eq!(complete(&h, &script, "sessiond service start "), ["backup"]);
    }

    #[test]
    fn completing_does_not_start_the_daemon() {
        let Some((h, script)) = setup() else { return };

        assert!(complete(&h, &script, "sessiond attach ").is_empty());
        h.fails(&["daemon", "status"]);
    }
}

/// S6: Het systeem moet goed presteren: [...] een terminal moet binnen 100 ms na een
/// toetsaanslag de bijgewerkte uitvoer tonen.
///
/// Measured from the client's side: from sending the key to the daemon until the daemon
/// serves a screen that shows it. The TUI's own drawing (and its start-up time, the other
/// half of S6) is not part of this.
mod s06_performance {
    use super::*;

    const BUDGET: Duration = Duration::from_millis(100);

    #[test]
    fn a_keystroke_shows_on_screen_within_100ms() {
        let h = Harness::new();
        let cmd = h.script("cat", "echo \"ready-$((1+1))\"; exec cat");
        h.ok(&["run", "-n", "typing", &cmd]);
        let rpc = h.rpc();
        let terminal = rpc.terminal("typing");
        rpc.wait_for_screen(terminal, "ready-2");

        let mut typed = String::new();
        let mut latencies = Vec::new();
        for key in "abcdefghijklmnopqrst".chars() {
            typed.push(key);
            let start = Instant::now();
            rpc.write(terminal, key.to_string().as_bytes());
            loop {
                if rpc.screen(terminal).contains(&typed) {
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(5), "'{key}' never showed up");
                std::thread::sleep(Duration::from_millis(1));
            }
            latencies.push(start.elapsed());
        }

        latencies.sort();
        let median = latencies[latencies.len() / 2];
        // One slow sample can be the test machine being busy (other tests run in
        // parallel); the 90th percentile must still be within budget.
        let p90 = latencies[latencies.len() * 9 / 10];
        eprintln!("keystroke latency: median {median:?}, p90 {p90:?}, max {:?}", latencies.last().unwrap());
        assert!(p90 <= BUDGET, "90th percentile {p90:?} is over {BUDGET:?} (all: {latencies:?})");
    }
}

/// S7: Het systeem moet eenvoudig geïnstalleerd kunnen worden op Debian-gebaseerde
/// distributies.
mod s07_debian_package {
    use super::*;

    fn manifest() -> String {
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap()
    }

    #[test]
    fn the_crate_is_set_up_to_build_a_deb() {
        let manifest = manifest();
        let deb = manifest
            .split("[package.metadata.deb]")
            .nth(1)
            .expect("no [package.metadata.deb] section in Cargo.toml");
        for field in ["maintainer", "depends", "section"] {
            assert!(deb.contains(field), "[package.metadata.deb] has no {field}");
        }
    }

    /// Builds the real package with cargo-deb (a release build) and checks its contents.
    #[test]
    #[ignore = "slow: does a release build; run with --ignored (needs cargo-deb, ar and tar)"]
    fn the_deb_installs_the_binary() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let out_dir = tempfile::TempDir::new().unwrap();
        let built = Command::new("cargo")
            .args(["deb", "--output"])
            .arg(out_dir.path())
            .current_dir(root)
            .output()
            .expect("cargo-deb is not installed");
        assert!(built.status.success(), "cargo deb failed:\n{}", String::from_utf8_lossy(&built.stderr));

        let deb = fs::read_dir(out_dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "deb"))
            .expect("no .deb was built");

        // A .deb is an ar archive holding control and data tarballs.
        let extract = out_dir.path().join("x");
        fs::create_dir(&extract).unwrap();
        let ar = Command::new("ar").arg("x").arg(&deb).current_dir(&extract).status().unwrap();
        assert!(ar.success());
        let mut members: Vec<String> = fs::read_dir(&extract)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        members.sort();
        assert!(members.iter().any(|m| m == "debian-binary"), "got {members:?}");
        let control = members.iter().find(|m| m.starts_with("control.tar")).expect("no control tarball");
        let data = members.iter().find(|m| m.starts_with("data.tar")).expect("no data tarball");

        let list = |tarball: &str| {
            let out = Command::new("tar").arg("tf").arg(extract.join(tarball)).output().unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        assert!(list(data).lines().any(|l| l.ends_with("usr/bin/sessiond")), "binary not in the package");
        assert!(list(control).lines().any(|l| l.ends_with("control")), "no control file");
    }
}
