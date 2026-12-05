//! `ter new` against a fake xiao-generate on the PATH.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::Value;

/// A machine whose xiao-generate logs its arguments, one per line, and
/// exits with `$FAKE_EXIT`.
struct Machine {
    root: tempfile::TempDir,
}

const FAKE: &str = r#"#!/bin/sh
case "$1" in --version) echo "xiao-generate 0.1.1"; exit 0 ;; esac
for a in "$@"; do echo "$a"; done >> "$FAKE/args"
case "$1" in --list-*) echo "Supported XIAO module variants:"; exit 0 ;; esac
echo "generated"
if [ -n "$FAKE_PROJECT" ]; then mkdir -p "$FAKE_PROJECT"; printf 'debug/\ntarget/\n' > "$FAKE_PROJECT/.gitignore"; fi
exit "${FAKE_EXIT:-0}"
"#;

impl Machine {
    fn new(with_generator: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("bin")).unwrap();
        if with_generator {
            let path = root.path().join("bin/xiao-generate");
            std::fs::write(&path, FAKE).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self { root }
    }

    fn args(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.path().join("args"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn ter(&self, args: &[&str], exit: u8) -> Output {
        Command::new(env!("CARGO_BIN_EXE_ter"))
            .arg("new")
            .args(args)
            .current_dir(self.root.path())
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.path().join("bin").display()),
            )
            .env("FAKE", self.root.path())
            .env("FAKE_EXIT", exit.to_string())
            .env("HOME", self.root.path())
            .env("CARGO_HOME", self.root.path().join("cargo-home"))
            .output()
            .unwrap()
    }
}

fn text(o: &[u8]) -> String {
    String::from_utf8_lossy(o).into_owned()
}

#[test]
fn ters_flags_become_xiao_generates_and_extras_pass_through() {
    let m = Machine::new(true);
    let out = m.ter(
        &[
            "--board",
            "xiao-rp2040",
            "--hal",
            "embassy-rp",
            "--async",
            "--name",
            "blinky",
            "--",
            "--editor",
            "helix",
        ],
        0,
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("generated"));
    assert_eq!(
        m.args(),
        [
            "--headless",
            "--chip",
            "xiao-rp2040",
            "--stack",
            "embassy-rp",
            "--framework",
            "embassy",
            "--name",
            "blinky",
            "--out",
            "blinky",
            "--editor",
            "helix",
        ]
    );
}

#[test]
fn a_curriculum_style_call_is_accepted() {
    // What exercise_sync passes xiao-generate, with ter's flag names.
    let m = Machine::new(true);
    let out = m.ter(
        &[
            "--headless",
            "--board",
            "xiao-esp32c3",
            "--hal",
            "esp-hal",
            "--logging",
            "log",
            "--name",
            "exercise",
            "--no-install",
            "--out",
            "/tmp/somewhere/exercise",
        ],
        0,
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let args = m.args();
    assert_eq!(args.iter().filter(|a| *a == "--headless").count(), 1);
    assert!(args.ends_with(&[
        "--no-install".into(),
        "--out".into(),
        "/tmp/somewhere/exercise".into()
    ]));
}

#[test]
fn json_names_the_project_folder_and_keeps_the_generators_output_off_stdout() {
    let m = Machine::new(true);
    let out = m.ter(
        &["--board", "xiao-esp32c3", "--name", "blinky", "--json"],
        0,
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["board"], "xiao-esp32c3");
    assert_eq!(
        PathBuf::from(v["dir"].as_str().unwrap()),
        m.root.path().join("blinky")
    );
    assert!(text(&out.stderr).contains("generated"));
}

#[test]
fn the_new_project_ignores_ters_folders_as_well_as_the_generators() {
    let m = Machine::new(true);
    let project = m.root.path().join("blinky");
    let out = Command::new(env!("CARGO_BIN_EXE_ter"))
        .args(["new", "--board", "xiao-esp32c3", "--name", "blinky"])
        .current_dir(m.root.path())
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", m.root.path().join("bin").display()),
        )
        .env("FAKE", m.root.path())
        .env("FAKE_PROJECT", &project)
        .env("HOME", m.root.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let ignore = std::fs::read_to_string(project.join(".gitignore")).unwrap();
    let lines: Vec<&str> = ignore.lines().collect();
    assert!(ignore.starts_with("debug/\ntarget/\n"), "{ignore}");
    assert!(
        lines.contains(&".ter/") && lines.contains(&".runs/"),
        "{ignore}"
    );
    assert_eq!(lines.iter().filter(|l| **l == "target/").count(), 1);
}

#[test]
fn a_generator_failure_is_generate_failed() {
    let m = Machine::new(true);
    let out = m.ter(&["--board", "xiao-nope", "--name", "x"], 2);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("error[generate_failed]"),
        "{}",
        text(&out.stderr)
    );
}

/// A cargo that installs the fake xiao-generate, and logs what it was
/// asked to install.
const CARGO: &str = r#"#!/bin/sh
case "$1" in
  --version) echo "cargo 1.91.0" ;;
  install) echo "cargo $*" >> "$FAKE/cargo"; cp "$FAKE/generator" "$FAKE/bin/xiao-generate"; chmod 755 "$FAKE/bin/xiao-generate" ;;
esac
"#;

#[test]
fn without_xiao_generate_ter_installs_it_and_goes_on() {
    let m = Machine::new(false);
    let bin = m.root.path().join("bin");
    std::fs::write(m.root.path().join("generator"), FAKE).unwrap();
    std::fs::write(bin.join("cargo"), CARGO).unwrap();
    std::fs::set_permissions(bin.join("cargo"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = m.ter(&["--board", "xiao-esp32c3", "--name", "x"], 0);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(
        said.contains("xiao-generate is not installed, and ter new runs it for this board: ter is installing it (`cargo install xiao-generate"),
        "{said}"
    );
    let cargo = std::fs::read_to_string(m.root.path().join("cargo")).unwrap();
    assert!(cargo.starts_with("cargo install xiao-generate"), "{cargo}");
    assert!(m.args().contains(&"xiao-esp32c3".to_string()));
}

#[test]
fn without_rust_ter_new_says_how_it_installs_it() {
    let m = Machine::new(false);
    let out = m.ter(&["--board", "xiao-esp32c3", "--name", "x"], 0);
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(err.contains("error[rust_missing]"), "{err}");
    assert!(err.contains("TER_ASSUME_YES=1"), "{err}");
    assert!(m.args().is_empty());
}

#[test]
fn board_and_name_are_required_except_for_listings() {
    let m = Machine::new(true);
    assert!(!m.ter(&["--board", "xiao-esp32c3"], 0).status.success());
    assert!(m.args().is_empty());

    let out = m.ter(&["--list-boards", "--json"], 0);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["listing"].as_str().unwrap().contains("XIAO"));

    m.ter(&["--list-templates", "--board", "xiao-rp2040"], 0);
    assert!(m.args().ends_with(&[
        "--list-templates".into(),
        "--chip".into(),
        "xiao-rp2040".into()
    ]));
}

#[test]
fn the_nucleo_is_written_by_ter_without_xiao_generate() {
    let m = Machine::new(false);
    let out = m.ter(
        &["--board", "nucleo-f401re", "--name", "blinky", "--json"],
        0,
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["board"], "nucleo-f401re");
    assert_eq!(v["hal"], "stm32f4xx-hal");
    assert_eq!(v["generator"], "ter");
    assert!(v.get("command").is_none());
    let project = m.root.path().join("blinky");
    assert_eq!(PathBuf::from(v["dir"].as_str().unwrap()), project);
    let config = std::fs::read_to_string(project.join(".cargo/config.toml")).unwrap();
    assert!(
        config.contains("runner = \"probe-rs run --chip STM32F401RETx\""),
        "{config}"
    );
    let cargo = std::fs::read_to_string(project.join("Cargo.toml")).unwrap();
    assert!(cargo.contains("name = \"blinky\""), "{cargo}");
    let ignore = std::fs::read_to_string(project.join(".gitignore")).unwrap();
    assert!(ignore.lines().any(|l| l == "target/"), "{ignore}");
    assert!(ignore.lines().any(|l| l == ".ter/"), "{ignore}");

    // A second time into the same folder is refused, and changes nothing.
    let again = m.ter(&["--board", "nucleo-f401re", "--name", "blinky"], 0);
    assert!(!again.status.success());
    let err = text(&again.stderr);
    assert!(err.contains("error[generate_failed]"), "{err}");
    assert!(err.contains("not empty"), "{err}");
    assert_eq!(
        std::fs::read_to_string(project.join(".cargo/config.toml")).unwrap(),
        config
    );
}

#[test]
fn the_nucleo_refuses_what_its_template_does_not_offer() {
    let m = Machine::new(true);
    let out = m.ter(&["--board", "nucleo-f401re", "--name", "x", "--async"], 0);
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("error[generate_failed]"));
    assert!(text(&out.stderr).contains("--async"));
    assert!(!m.root.path().join("x").exists());
    // xiao-generate was never asked.
    assert!(m.args().is_empty());
}

#[test]
fn the_board_list_has_xiao_generates_boards_then_ters() {
    let m = Machine::new(true);
    let out = m.ter(&["--list-boards"], 0);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let listing = text(&out.stdout);
    let xiao = listing.find("XIAO").expect(&listing);
    let nucleo = listing.find("nucleo-f401re").expect(&listing);
    assert!(xiao < nucleo, "{listing}");

    let out = m.ter(&["--list-boards", "--json"], 0);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let listing = v["listing"].as_str().unwrap();
    assert!(listing.contains("XIAO") && listing.contains("nucleo-f401re"));

    // The Nucleo's HALs are ter's answer; xiao-generate is not asked.
    let before = m.args().len();
    let out = m.ter(&["--list-hals", "--board", "nucleo-f401re"], 0);
    assert!(out.status.success());
    assert!(text(&out.stdout).contains("stm32f4xx-hal"));
    assert_eq!(m.args().len(), before);
}

#[test]
fn without_xiao_generate_the_board_list_still_has_ters_boards() {
    let m = Machine::new(false);
    let out = m.ter(&["--list-boards"], 0);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("nucleo-f401re"));
    assert!(text(&out.stderr).contains("ter install xiao-generate"));
}
