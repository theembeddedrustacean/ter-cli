//! `ter self-uninstall` on a machine in a temporary folder: its home,
//! ter's config and tools folders, a courses folder, a fake cargo and
//! rustup, and ter installed by the installer, by cargo or some other way.

#![cfg(unix)]

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

/// cargo that logs what it is asked; `uninstall ter-cli` removes ter
/// from cargo's bin folder.
const CARGO: &str = r#"#!/bin/sh
echo "cargo $*" >> "$FAKE/log"
[ "$1" = +stable ] && shift
[ "$1" = uninstall ] && [ "$2" = ter-cli ] && rm -f "$CARGO_HOME/bin/ter" && exit 0
exit 1
"#;

const RUSTUP: &str = r#"#!/bin/sh
echo "rustup $*" >> "$FAKE/log"
[ "$1 $2" = "toolchain list" ] && echo "stable-x86_64-unknown-linux-gnu (default)" && exit 0
exit 1
"#;

const TOKEN: &str = "seeded-device-token";

struct Machine {
    root: tempfile::TempDir,
}

impl Machine {
    /// A machine where ter has been used: logged in, a Wokwi token, a
    /// bench, the sim86 environment, a course; and things that are not
    /// ter's: Rust, a Python, Wokwi's own folder, a file in the home.
    fn new() -> Self {
        let m = Self {
            root: tempfile::tempdir().unwrap(),
        };
        m.file("config/token", TOKEN);
        m.file("config/wokwi-token", "seeded-wokwi-token");
        m.file("config/config.toml", "keep = 2\n");
        m.file("config/benches.json", r#"{"served": [], "connected": []}"#);
        m.file("tools/sim86/venv/bin/python", "#!/bin/sh\n");
        m.file("tools/sim86/helper.py", &"x".repeat(2048));
        m.file("ter-courses/esp-bm-01/blinky/src/main.rs", "fn main() {}\n");
        m.file(".rustup/toolchains/stable/bin/rustc", "rustc");
        m.file("cargo-home/bin/espflash", "espflash");
        m.file(".wokwi/bin/wokwi-cli", "wokwi");
        m.file("python/bin/python3", "python");
        m.file("notes.txt", "mine");
        std::fs::create_dir_all(m.bin()).unwrap();
        m.program("cargo", CARGO);
        m.program("rustup", RUSTUP);
        m
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    fn file(&self, rel: &str, text: &str) {
        let path = self.path(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn bin(&self) -> PathBuf {
        self.path("bin")
    }

    fn program(&self, name: &str, script: &str) {
        let path = self.bin().join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.path("log")).unwrap_or_default()
    }

    /// No Rust left: no cargo, no rustup.
    fn without_cargo(&self) {
        std::fs::remove_file(self.bin().join("cargo")).unwrap();
        std::fs::remove_file(self.bin().join("rustup")).unwrap();
    }

    /// A ter that `install.sh` installed, in ~/.ter/bin with its note.
    fn installer_ter(&self) -> PathBuf {
        let ter = self.path(".ter/bin/ter");
        std::fs::create_dir_all(ter.parent().unwrap()).unwrap();
        std::fs::copy(env!("CARGO_BIN_EXE_ter"), &ter).unwrap();
        self.file(
            ".ter/bin/.ter-install.json",
            r#"{"installed_by": "install.sh", "version": "0.1.0", "target": "x"}"#,
        );
        ter
    }

    /// A ter that cargo installed (with cargo-binstall's record too when
    /// `binstalled`), next to another crate cargo installed.
    fn cargo_ter(&self, binstalled: bool) -> PathBuf {
        let ter = self.path("cargo-home/bin/ter");
        std::fs::copy(env!("CARGO_BIN_EXE_ter"), &ter).unwrap();
        self.file(
            "cargo-home/.crates2.json",
            r#"{"installs": {"espflash 4.0.0 (registry+https://github.com/rust-lang/crates.io-index)": {"bins": ["espflash"]}, "ter-cli 0.1.0 (registry+https://github.com/rust-lang/crates.io-index)": {"bins": ["ter"]}}}"#,
        );
        self.file(
            "cargo-home/.crates.toml",
            "[v1]\n\"espflash 4.0.0 (registry+https://github.com/rust-lang/crates.io-index)\" = [\"espflash\"]\n\"ter-cli 0.1.0 (registry+https://github.com/rust-lang/crates.io-index)\" = [\"ter\"]\n",
        );
        if binstalled {
            self.file(
                "cargo-home/binstall/crates-v1.json",
                "{\"name\":\"espflash\",\"bins\":[\"espflash\"]}\n{\"name\":\"ter-cli\",\"bins\":[\"ter\"]}\n",
            );
        }
        ter
    }

    fn command(&self, ter: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::new(ter);
        cmd.arg("self-uninstall")
            .args(args)
            .current_dir(self.root.path())
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin().display()))
            .env("FAKE", self.root.path())
            .env("HOME", self.root.path())
            .env("CARGO_HOME", self.path("cargo-home"))
            .env("TER_KEYCHAIN", "off")
            .env("TER_CONFIG_DIR", self.path("config"))
            .env("TER_TOOLS_DIR", self.path("tools"))
            .env_remove("TER_TOKEN")
            .env_remove("TER_COURSES_ROOT")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CACHE_HOME");
        cmd
    }

    /// `ter self-uninstall <args>` with no terminal.
    fn run(&self, ter: &Path, args: &[&str]) -> Output {
        let mut cmd = self.command(ter, args);
        cmd.stdin(Stdio::null());
        busy_retry(|| cmd.output())
    }

    /// Every file and folder in the machine, relative to its root.
    fn files(&self) -> BTreeSet<String> {
        fn walk(dir: &Path, root: &Path, out: &mut BTreeSet<String>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                let rel = path.strip_prefix(root).unwrap().display().to_string();
                if rel == "log" {
                    continue;
                }
                out.insert(rel);
                if entry.file_type().unwrap().is_dir() {
                    walk(&path, root, out);
                }
            }
        }
        let mut out = BTreeSet::new();
        walk(self.root.path(), self.root.path(), &mut out);
        out
    }
}

/// `before` without everything at or under `gone`.
fn minus(before: &BTreeSet<String>, gone: &[&str]) -> BTreeSet<String> {
    before
        .iter()
        .filter(|f| {
            !gone
                .iter()
                .any(|g| *f == g || f.starts_with(&format!("{g}/")))
        })
        .cloned()
        .collect()
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn busy_retry<T>(mut start: impl FnMut() -> std::io::Result<T>) -> T {
    for _ in 0..100 {
        match start() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            result => return result.unwrap(),
        }
    }
    start().unwrap()
}

/// Run `cmd` with its stdin and stderr on a new terminal, where `typed` is
/// typed. Its `stderr` is what the terminal showed, typing included.
fn terminal(mut cmd: Command, typed: &str) -> Output {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&master).unwrap();
    unlockpt(&master).unwrap();
    let name = ptsname(&master, Vec::new()).unwrap();
    let slave = OwnedFd::from(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name.to_str().unwrap())
            .unwrap(),
    );
    let mut master = std::fs::File::from(master);
    cmd.stdin(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave))
        .stdout(Stdio::piped());
    let child = busy_retry(|| cmd.spawn());
    drop(cmd);
    master.write_all(typed.as_bytes()).unwrap();
    let shown = std::thread::spawn(move || {
        let mut shown = Vec::new();
        let mut buf = [0; 4096];
        while let Ok(n) = master.read(&mut buf) {
            if n == 0 {
                break;
            }
            shown.extend_from_slice(&buf[..n]);
        }
        shown
    });
    let mut out = child.wait_with_output().unwrap();
    out.stderr = shown.join().unwrap();
    out
}

/// What goes for every way ter was installed.
const TERS_OWN: [&str; 2] = ["config", "tools"];

#[test]
fn with_no_terminal_and_no_yes_it_lists_everything_and_removes_nothing() {
    let m = Machine::new();
    let ter = m.installer_ter();
    let before = m.files();
    let o = m.run(&ter, &[]);
    assert!(!o.status.success());
    let text = out(&o);
    for want in [
        "ter self-uninstall removes:",
        &format!("the device token: {}", m.path("config/token").display()),
        &format!(
            "ter's settings, tokens and benches: {}",
            m.path("config").display()
        ),
        &format!("the tools ter installed: {} (2.", m.path("tools").display()),
        &format!(
            "ter, installed from a release: {}",
            m.path(".ter/bin/ter").display()
        ),
        &format!("{} (", m.path("ter-courses").display()),
        "kept unless you say so",
        &m.path(".wokwi/bin/wokwi-cli").display().to_string(),
        "Never removed: Rust, rustup, Python",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    assert!(err(&o).contains("error[not_confirmed]"), "{}", err(&o));
    assert!(err(&o).contains("--yes"), "{}", err(&o));
    assert!(!text.contains(TOKEN) && !err(&o).contains(TOKEN));
    assert_eq!(m.files(), before, "nothing removed");
}

#[test]
fn at_a_terminal_enter_is_no() {
    let m = Machine::new();
    let ter = m.installer_ter();
    let before = m.files();
    let o = terminal(m.command(&ter, &[]), "\n");
    assert!(!o.status.success());
    assert!(err(&o).contains("Remove all of this? [y/N]"), "{}", err(&o));
    assert!(err(&o).contains("Nothing was removed."), "{}", err(&o));
    assert_eq!(m.files(), before, "nothing removed");
}

#[test]
fn at_a_terminal_yes_removes_ter_and_the_courses_question_defaults_to_no() {
    let m = Machine::new();
    let ter = m.installer_ter();
    let before = m.files();
    let o = terminal(m.command(&ter, &[]), "y\n\n");
    assert!(o.status.success(), "{}\n{}", out(&o), err(&o));
    assert!(
        err(&o).contains("Also remove your courses folder") && err(&o).contains("[y/N]"),
        "{}",
        err(&o)
    );
    assert_eq!(
        m.files(),
        minus(&before, &[TERS_OWN[0], TERS_OWN[1], ".ter"])
    );
    assert!(m.path("ter-courses/esp-bm-01/blinky/src/main.rs").is_file());
}

#[test]
fn yes_removes_an_installed_ter_and_its_folders_and_nothing_else() {
    let m = Machine::new();
    let ter = m.installer_ter();
    let before = m.files();
    let o = m.run(&ter, &["--yes"]);
    assert!(o.status.success(), "{}\n{}", out(&o), err(&o));
    let text = out(&o);
    assert!(text.contains("Removed:"), "{text}");
    assert!(
        text.contains("revoke this device on your Devices page"),
        "{text}"
    );
    assert!(!text.contains("Could not remove"), "{text}");
    // ~/.ter goes once empty; Rust, Python, Wokwi's folder, the courses
    // and the learner's own files stay.
    assert_eq!(
        m.files(),
        minus(&before, &[TERS_OWN[0], TERS_OWN[1], ".ter"])
    );
    assert!(m.log().is_empty(), "cargo was not run: {}", m.log());
}

#[test]
fn an_installers_folder_with_something_else_in_it_stays() {
    let m = Machine::new();
    let ter = m.installer_ter();
    m.file(".ter/bin/mine", "not ter's");
    let o = m.run(&ter, &["--yes"]);
    assert!(o.status.success(), "{}\n{}", out(&o), err(&o));
    assert!(!ter.exists() && !m.path(".ter/bin/.ter-install.json").exists());
    assert!(m.path(".ter/bin/mine").is_file());
}

#[test]
fn remove_courses_removes_the_courses_too_and_keep_courses_asks_nothing() {
    let m = Machine::new();
    let ter = m.installer_ter();
    let before = m.files();
    let o = m.run(&ter, &["--yes", "--remove-courses"]);
    assert!(o.status.success(), "{}\n{}", out(&o), err(&o));
    assert_eq!(
        m.files(),
        minus(&before, &["config", "tools", ".ter", "ter-courses"])
    );

    let m = Machine::new();
    let ter = m.installer_ter();
    let o = terminal(m.command(&ter, &["--keep-courses"]), "y\n");
    assert!(o.status.success(), "{}\n{}", out(&o), err(&o));
    assert!(!err(&o).contains("Also remove"), "{}", err(&o));
    assert!(m.path("ter-courses/esp-bm-01").is_dir());
    assert!(!m.path("config").exists());
}

#[test]
fn a_cargo_installed_ter_is_removed_by_cargo_uninstall_on_stable() {
    let m = Machine::new();
    let ter = m.cargo_ter(true);
    let before = m.files();
    let o = m.run(&ter, &["--yes"]);
    assert!(o.status.success(), "{}\n{}", out(&o), err(&o));
    assert!(
        m.log().contains("cargo +stable uninstall ter-cli"),
        "{}",
        m.log()
    );
    assert!(!ter.exists());
    let record = std::fs::read_to_string(m.path("cargo-home/binstall/crates-v1.json")).unwrap();
    assert!(
        record.contains("espflash") && !record.contains("ter-cli"),
        "{record}"
    );
    assert!(
        m.log()
            .lines()
            .all(|l| !l.contains("rustup toolchain install"))
    );
    assert_eq!(
        m.files(),
        minus(&before, &["config", "tools", "cargo-home/bin/ter"])
    );
    assert!(m.path("cargo-home/bin/espflash").is_file());
}

#[test]
fn with_cargo_gone_a_cargo_installed_ter_and_its_records_are_removed_by_ter() {
    let m = Machine::new();
    m.without_cargo();
    let ter = m.cargo_ter(true);
    let o = m.run(&ter, &["--yes", "--json"]);
    assert!(o.status.success(), "{}\n{}", out(&o), err(&o));
    let answer: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(answer["failed"], serde_json::json!([]));
    assert!(
        answer["removed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["path"] == ter.display().to_string()),
        "{answer}"
    );
    assert!(!ter.exists());
    for record in [
        "cargo-home/.crates2.json",
        "cargo-home/.crates.toml",
        "cargo-home/binstall/crates-v1.json",
    ] {
        let text = std::fs::read_to_string(m.path(record)).unwrap();
        assert!(
            text.contains("espflash") && !text.contains("ter-cli"),
            "{record}: {text}"
        );
    }
    assert!(m.path("cargo-home/bin/espflash").is_file());
}

#[test]
fn a_ter_installed_some_other_way_is_named_and_left() {
    let m = Machine::new();
    let ter = m.path("elsewhere/ter");
    std::fs::create_dir_all(ter.parent().unwrap()).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_ter"), &ter).unwrap();
    let before = m.files();
    let o = m.run(&ter, &["--yes"]);
    assert!(o.status.success(), "{}\n{}", out(&o), err(&o));
    let text = out(&o);
    assert!(
        text.contains("ter itself: it was not installed by ter's installer or by cargo"),
        "{text}"
    );
    assert!(text.contains(&ter.display().to_string()), "{text}");
    assert!(ter.is_file());
    assert_eq!(m.files(), minus(&before, &["config", "tools"]));
    assert!(m.log().is_empty(), "{}", m.log());
}

#[test]
fn json_without_yes_answers_the_plan_and_removes_nothing() {
    let m = Machine::new();
    let ter = m.installer_ter();
    let before = m.files();
    let o = m.run(&ter, &["--json"]);
    assert!(!o.status.success());
    let answer: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(answer["planned"].as_array().unwrap().len() >= 4, "{answer}");
    assert_eq!(answer["removed"], serde_json::json!([]));
    assert_eq!(m.files(), before);
}

#[test]
fn sim86s_sign_in_goes_in_the_same_question_and_pips_cache_is_named_and_left() {
    let m = Machine::new();
    m.file(".config/sim86/config.json", r#"{"api_key": "seeded"}"#);
    m.file(".cache/pip/http/x", "cached");
    let ter = m.installer_ter();
    let before = m.files();

    let o = m.run(&ter, &[]);
    let text = out(&o);
    for want in [
        format!(
            "sim86's sign-in (removing it signs this computer out of sim86): {}",
            m.path(".config/sim86").display()
        ),
        "pip's download cache, shared with all your other pip use".to_string(),
        m.path(".cache/pip").display().to_string(),
        "wokwi-cli in Wokwi's own folder".to_string(),
    ] {
        assert!(text.contains(&want), "missing {want:?} in:\n{text}");
    }
    let removes = text.split("Left as it is:").next().unwrap();
    assert!(removes.contains(".config/sim86") && !removes.contains(".cache/pip"));

    let o = m.run(&ter, &["--yes"]);
    assert!(o.status.success(), "{}\n{}", out(&o), err(&o));
    assert_eq!(
        m.files(),
        minus(
            &before,
            &[TERS_OWN[0], TERS_OWN[1], ".ter", ".config/sim86"]
        )
    );
}

#[test]
fn without_ters_sim86_the_sim86_sign_in_is_not_ters() {
    let m = Machine::new();
    std::fs::remove_dir_all(m.path("tools/sim86")).unwrap();
    m.file(".config/sim86/config.json", "{}");
    let ter = m.installer_ter();
    let o = m.run(&ter, &["--yes"]);
    assert!(o.status.success(), "{}\n{}", out(&o), err(&o));
    assert!(m.path(".config/sim86/config.json").is_file());
}

#[test]
fn a_second_run_finds_nothing_left() {
    let m = Machine::new();
    let ter = m.path("elsewhere/ter");
    std::fs::create_dir_all(ter.parent().unwrap()).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_ter"), &ter).unwrap();
    std::fs::remove_dir_all(m.path("ter-courses")).unwrap();
    assert!(m.run(&ter, &["--yes"]).status.success());
    let o = m.run(&ter, &[]);
    assert!(o.status.success(), "{}\n{}", out(&o), err(&o));
    assert!(out(&o).contains("ter has left nothing on this machine to remove."));
}

#[test]
fn ter_help_lists_self_uninstall() {
    let o = Command::new(env!("CARGO_BIN_EXE_ter"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(
        out(&o).contains("self-uninstall  Remove ter and everything it put on this machine"),
        "{}",
        out(&o)
    );
}
