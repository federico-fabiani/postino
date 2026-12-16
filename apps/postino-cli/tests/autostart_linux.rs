//! `postino daemon autostart status|off` must work on Linux without a daemon binary and from a
//! relative `--store`. Debug builds redirect the XDG entry to a temporary `.desktop` file, so no
//! test reads or writes the real per-user autostart value.

#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::{Command, Stdio};

fn run(args: &[&str], file: &Path, daemon_bin: &Path) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_postino"))
        .args(args)
        .env("POSTINO_AUTOSTART_FILE", file)
        .env("POSTINO_DAEMON_BIN", daemon_bin)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run the postino binary");
    (output.status.code().unwrap_or(-1), String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned())
}

#[test]
fn status_and_off_do_not_need_the_daemon_binary() {
    let directory = tempfile::tempdir().expect("tempdir");
    let file = directory.path().join("autostart").join("postino-daemon.desktop");
    let missing = directory.path().join("no-postino-daemon-here");
    // A relative store: `off` must not depend on where the CLI was started from either.
    fn args(command: &'static str) -> Vec<&'static str> {
        vec!["--store", "autostart-relative-mail.db", "daemon", "autostart", command]
    }

    let (code, stdout, stderr) = run(&args("status"), &file, &missing);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("Autostart non attivo"), "{stdout}");

    std::fs::create_dir_all(file.parent().expect("autostart directory")).expect("create the autostart directory");
    std::fs::write(&file, "[Desktop Entry]\nType=Application\nExec=stale-command\n").expect("seed the test entry");
    let (code, stdout, stderr) = run(&args("off"), &file, &missing);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("Autostart disattivato"), "{stdout}");
    assert!(!file.exists(), "off must delete the stored entry");
}

#[test]
fn on_still_refuses_a_missing_daemon_binary() {
    let directory = tempfile::tempdir().expect("tempdir");
    let file = directory.path().join("autostart").join("postino-daemon.desktop");
    let missing = directory.path().join("no-postino-daemon-here");
    let (code, _, stderr) = run(&["--store", "autostart-relative-mail.db", "daemon", "autostart", "on"], &file, &missing);
    assert_ne!(code, 0, "on must not write a command for a binary that does not exist");
    assert!(stderr.contains("POSTINO_DAEMON_BIN"), "{stderr}");
    assert!(!file.exists(), "a failed enable must not leave an autostart entry");
}
