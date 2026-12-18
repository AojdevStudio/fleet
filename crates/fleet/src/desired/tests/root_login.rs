//! A systemd host whose SSH account is root and has no `sudo` (stock Proxmox VE).
//! These run the real `run_as_root` and doctor scripts with `/bin/bash` on this
//! machine, with a fake `id` that reports the uid and a `PATH` of chosen tools only.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use super::super::remote::posix_doctor;
use super::remote::test_mutation_lock;
use super::*;

const RUN_AS_ROOT_SH: &str = include_str!("../../../scripts/run-as-root.sh");

/// The system tools these scripts use. `sudo` is never one of them: a test that
/// wants sudo adds a fake one.
const TOOLS: &[&str] = &[
    "awk", "cat", "chmod", "cut", "df", "flock", "ln", "mktemp", "perl", "rm", "sleep", "tr",
];

fn write_exe(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// One machine: a `bin` directory that is the whole `PATH`, with a fake `id`
/// (`FAKE_UID`, `FAKE_USER`) and `fake-op`, which records that it ran and
/// whether it inherited fd 9.
struct Machine {
    dir: tempfile::TempDir,
    bin: PathBuf,
}

impl Machine {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for tool in TOOLS {
            let found = ["/usr/bin", "/bin", "/usr/local/bin", "/opt/homebrew/bin"]
                .iter()
                .map(|d| Path::new(d).join(tool))
                .find(|p| p.exists());
            if let Some(found) = found {
                std::os::unix::fs::symlink(found, bin.join(tool)).unwrap();
            }
        }
        write_exe(
            &bin.join("id"),
            "#!/bin/sh\ncase \"$1\" in\n  -u) echo \"$FAKE_UID\" ;;\n  -un) echo \"$FAKE_USER\" ;;\n  *) exit 1 ;;\nesac\n",
        );
        write_exe(&bin.join("hostname"), "#!/bin/sh\necho pve-test\n");
        write_exe(
            &bin.join("fake-op"),
            "#!/bin/sh\nif (: <&9) 2>/dev/null; then fd9=open; else fd9=closed; fi\nprintf 'ran %s fd9=%s\\n' \"$*\" \"$fd9\" >> \"$MARKS\"\n",
        );
        Self { dir, bin }
    }

    /// A `sudo` that records each call, and runs `-n <command>` as given.
    fn with_sudo(self) -> Self {
        write_exe(
            &self.bin.join("sudo"),
            "#!/bin/sh\nprintf 'sudo %s\\n' \"$*\" >> \"$MARKS\"\n[ \"$1\" = -n ] && shift\n[ \"$1\" = true ] && exit 0\nexec \"$@\"\n",
        );
        self
    }

    fn marks(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("marks")).unwrap_or_default()
    }

    /// Runs `script` with `/bin/bash -s` as `uid`, with an fd 9 open, as the
    /// worker mutation lock leaves it.
    fn run(&self, script: &str, uid: u32) -> Output {
        let user = if uid == 0 { "root" } else { "builder" };
        let held = self.dir.path().join("held");
        std::fs::write(&held, "").unwrap();
        let mut child = Command::new("/bin/bash")
            .arg("-s")
            .env_clear()
            .env("PATH", &self.bin)
            .env("HOME", self.dir.path())
            .env("FAKE_UID", uid.to_string())
            .env("FAKE_USER", user)
            .env("MARKS", self.dir.path().join("marks"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let script = format!("exec 9<'{}'\n{script}", held.display());
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), script.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    }

    /// `run_as_root fake-op one two`, alone and after the worker mutation lock
    /// (which defines `_rf_run_elevated`).
    fn run_as_root(&self, uid: u32) -> [Output; 2] {
        let call = "run_as_root fake-op one two\n";
        let lock_dir = self.dir.path().join("lock");
        std::fs::create_dir_all(&lock_dir).unwrap();
        let locked = test_mutation_lock(&lock_dir);
        [
            self.run(&format!("set -euo pipefail\n{RUN_AS_ROOT_SH}\n{call}"), uid),
            self.run(&format!("set -euo pipefail\n{RUN_AS_ROOT_SH}\n{locked}\n{call}"), uid),
        ]
    }

    /// The doctor's rows for a systemd host, as `check<TAB>status<TAB>detail`.
    fn doctor(&self, uid: u32) -> Vec<String> {
        let inventory = example_inventory();
        let host = inventory.find_host("linux-canary").unwrap();
        assert!(host.uses_sudo(), "the example host must be a systemd host");
        let out = self.run(&posix_doctor(host), uid);
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .filter_map(|l| l.strip_prefix("RFD\t"))
            .map(str::to_string)
            .collect()
    }
}

fn row<'a>(rows: &'a [String], check: &str) -> Option<&'a str> {
    rows.iter()
        .find(|r| r.split('\t').next() == Some(check))
        .map(String::as_str)
}

#[test]
fn run_as_root_runs_the_command_directly_as_root_without_sudo() {
    let machine = Machine::new();
    for out in machine.run_as_root(0) {
        assert!(
            out.status.success(),
            "run_as_root as root without sudo failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert_eq!(
        machine.marks(),
        "ran one two fd9=closed\nran one two fd9=closed\n",
        "as root, run_as_root runs the command itself, with fd 9 closed"
    );
}

#[test]
fn run_as_root_as_root_never_calls_sudo_even_when_installed() {
    let machine = Machine::new().with_sudo();
    for out in machine.run_as_root(0) {
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    assert_eq!(machine.marks(), "ran one two fd9=closed\nran one two fd9=closed\n");
}

#[test]
fn run_as_root_as_another_user_still_goes_through_sudo() {
    let machine = Machine::new().with_sudo();
    for out in machine.run_as_root(1000) {
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    let marks = machine.marks();
    assert_eq!(
        marks.matches("sudo -n fake-op one two\n").count(),
        2,
        "non-root goes through sudo: {marks}"
    );
    assert_eq!(marks.matches("ran one two fd9=closed\n").count(), 2, "{marks}");

    let without_sudo = Machine::new();
    for out in without_sudo.run_as_root(1000) {
        assert!(!out.status.success(), "non-root without sudo must fail");
        assert!(String::from_utf8_lossy(&out.stderr).contains("non-interactive sudo is unavailable"));
    }
    assert_eq!(without_sudo.marks(), "", "nothing runs without sudo");
}

#[test]
fn doctor_as_root_does_not_require_or_check_sudo() {
    let rows = Machine::new().doctor(0);
    assert_eq!(row(&rows, "prerequisite:sudo"), None, "{rows:#?}");
    assert_eq!(
        row(&rows, "sudo"),
        Some("sudo\tpass\tconnected as root; sudo not needed"),
        "{rows:#?}"
    );
    assert_eq!(row(&rows, "ssh"), Some("ssh\tpass\tconnected as root on pve-test"));
}

#[test]
fn doctor_as_another_user_still_requires_non_interactive_sudo() {
    let rows = Machine::new().doctor(1000);
    assert_eq!(
        row(&rows, "prerequisite:sudo"),
        Some("prerequisite:sudo\tfail\tnot found")
    );
    assert_eq!(
        row(&rows, "sudo"),
        Some("sudo\twarn\tinstall/apply needs non-interactive sudo for dependencies and systemd")
    );

    let rows = Machine::new().with_sudo().doctor(1000);
    assert_eq!(row(&rows, "prerequisite:sudo"), Some("prerequisite:sudo\tpass\tfound"));
    assert_eq!(row(&rows, "sudo"), Some("sudo\tpass\tnon-interactive sudo works"));
}
