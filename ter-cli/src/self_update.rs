//! `ter self-update`.
//!
//! A ter that cargo installed is installed again, the newest release from
//! crates.io, with `cargo +stable install ter-cli --locked --force`: on
//! rustup's stable toolchain, which is installed first if rustup has none;
//! with no rustup, on the cargo there is, never a nightly one. The new ter
//! then updates the tools ter installed (`ter install --update`). A ter
//! that cargo did not install is told what to run.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Serialize;
use serde_json::Value;
use ter_gen::install as plan;

use crate::install::{cargo_install, execute, rustup_stable};
use crate::output::{CliError, print_json};

const PACKAGE: &str = "ter-cli";

/// The one command that installs or updates ter, everywhere ter names it.
pub const COMMAND: &str = "cargo +stable install ter-cli --locked --force";

#[derive(Debug, Serialize)]
struct Answer {
    /// `cargo` (updated now), `path` (built from a checkout) or `other`
    /// (not installed by cargo): the last two are told what to run.
    source: &'static str,
    old: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    new: Option<String>,
    /// What was run, or what to run.
    command: String,
    /// What `ter install --update` of the new ter answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Value>,
}

pub fn run(json: bool) -> Result<(), CliError> {
    let old = env!("CARGO_PKG_VERSION").to_string();
    let home = cargo_home();
    let record = home
        .as_ref()
        .and_then(|home| std::fs::read_to_string(home.join(".crates2.json")).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let bin = home.map(|h| h.join("bin"));
    let exe = std::env::current_exe().ok();
    let cargos = match (&exe, &bin) {
        (Some(exe), Some(bin)) => same_dir(exe, bin),
        _ => false,
    };
    let exe_shown = exe
        .as_deref()
        .map_or_else(|| "ter".to_string(), |e| e.display().to_string());

    let answer = match recorded_source(record.as_ref()) {
        Some(source) if cargos && source.starts_with("path+") => {
            let path = source["path+".len()..].trim_start_matches("file://");
            tell(
                json,
                Answer {
                    source: "path",
                    old,
                    new: None,
                    command: COMMAND.into(),
                    tools: None,
                },
                &format!(
                    "This ter was built from your checkout at {path}. To update it to the newest release, run:\n\n    {COMMAND}\n\nor pull the checkout and run `cargo install --path {path} --locked --force`. Then run `ter install --update` to update the tools ter installed."
                ),
            )
        }
        Some(_) if cargos && cfg!(windows) => tell(
            json,
            Answer {
                source: "cargo",
                old,
                new: None,
                command: COMMAND.into(),
                tools: None,
            },
            &format!(
                "Windows cannot replace ter while it runs. Close this terminal, open a new one and run:\n\n    {COMMAND}\n    ter install --update\n"
            ),
        ),
        Some(_) if cargos => update(&old, bin.as_deref().unwrap_or(Path::new(".")), json)?,
        _ => tell(
            json,
            Answer {
                source: "other",
                old,
                new: None,
                command: COMMAND.into(),
                tools: None,
            },
            &format!(
                "This ter ({exe_shown}) was not installed by cargo, so it cannot update itself. Install Rust from https://rustup.rs if you have not, then run:\n\n    {COMMAND}\n\nremove {exe_shown}, so the new ter is the one your shell finds, and run `ter install --update` to update the tools ter installed."
            ),
        ),
    };
    if json {
        print_json(&answer);
    }
    Ok(())
}

fn tell(json: bool, answer: Answer, text: &str) -> Answer {
    if !json {
        println!("{text}");
    }
    answer
}

/// Install ter again with cargo, then have the new ter update the tools.
fn update(old: &str, bin: &Path, json: bool) -> Result<Answer, CliError> {
    let say = |line: String| {
        if json {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
    };
    let fail = |m: String| CliError::new("update_failed", m);
    // Out of any project, whose toolchain file could pick the toolchain.
    let dir = std::env::temp_dir();
    let stable = match rustup_stable() {
        Some(true) => true,
        Some(false) => {
            let install = plan::Cmd {
                program: "rustup".into(),
                args: ["toolchain", "install", "stable", "--profile", "minimal"]
                    .map(String::from)
                    .to_vec(),
            };
            say(format!(
                "rustup has no stable toolchain, and ter is built with stable Rust: installing it with `{install}`."
            ));
            execute(&install, &dir, json)?;
            true
        }
        None => {
            let cargo = plan::find_program("cargo").ok_or_else(|| {
                fail(format!(
                    "Neither rustup nor cargo is installed. Install Rust from https://rustup.rs, then run `{COMMAND}`."
                ))
            })?;
            let said = Command::new(&cargo)
                .arg("--version")
                .stdin(Stdio::null())
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default();
            if said.contains("nightly") {
                return Err(fail(format!(
                    "The only cargo here is a nightly one ({said}), and ter is installed with stable Rust only. Install rustup from https://rustup.rs, then run `ter self-update` again."
                )));
            }
            say(format!(
                "rustup is not installed, so ter cannot ask for stable Rust: it uses the cargo it finds ({}).",
                if said.is_empty() {
                    "its version unknown"
                } else {
                    &said
                }
            ));
            false
        }
    };
    let cmd = cargo_install(stable, &[PACKAGE, "--locked", "--force"]);
    say(format!("Updating ter {old}: `{cmd}`"));
    execute(&cmd, &dir, json)?;

    let new_ter = bin.join(format!("ter{}", std::env::consts::EXE_SUFFIX));
    let new = Command::new(&new_ter)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .ok()
        .and_then(|o| plan::version(&String::from_utf8_lossy(&o.stdout)))
        .ok_or_else(|| {
            fail(format!(
                "cargo said it installed ter, and {} does not run.",
                new_ter.display()
            ))
        })?;
    if plan::same_version(&new, old) {
        say(format!("ter {old}: already current"));
    } else {
        say(format!("ter {old} -> {new}"));
    }

    say("Updating the tools ter installed: `ter install --update`".into());
    let mut tools = Command::new(&new_ter);
    if json {
        tools.arg("--json");
    }
    tools
        .args(["install", "--update"])
        .current_dir(&dir)
        .stdin(Stdio::null());
    let (ok, answer) = if json {
        let out = tools
            .stderr(Stdio::inherit())
            .output()
            .map_err(|e| fail(format!("Could not run {}: {e}", new_ter.display())))?;
        (
            out.status.success(),
            serde_json::from_slice::<Value>(&out.stdout).ok(),
        )
    } else {
        let status = tools
            .status()
            .map_err(|e| fail(format!("Could not run {}: {e}", new_ter.display())))?;
        (status.success(), None)
    };
    if !ok {
        let mut err = fail(format!(
            "ter is updated to {new}, and not every tool it installed is: run `ter install --update` again."
        ));
        if json {
            print_json(&Answer {
                source: "cargo",
                old: old.into(),
                new: Some(new),
                command: cmd.to_string(),
                tools: answer,
            });
            err.in_json_answer = true;
        }
        return Err(err);
    }
    Ok(Answer {
        source: "cargo",
        old: old.into(),
        new: Some(new),
        command: cmd.to_string(),
        tools: answer,
    })
}

fn cargo_home() -> Option<PathBuf> {
    std::env::var_os("CARGO_HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .or_else(|| directories::BaseDirs::new().map(|d| d.home_dir().join(".cargo")))
}

/// Whether the program `exe` is in the folder `dir`.
fn same_dir(exe: &Path, dir: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).ok();
    match (exe.parent().and_then(canon), canon(dir)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// Where cargo's `.crates2.json` says ter-cli was installed from: its keys
/// look like `ter-cli 0.1.0 (registry+https://...)`.
fn recorded_source(crates2: Option<&Value>) -> Option<String> {
    crates2
        .and_then(|v| v.get("installs"))
        .and_then(Value::as_object)
        .and_then(|installs| {
            installs.keys().find_map(|key| {
                let rest = key.strip_prefix(PACKAGE)?.strip_prefix(' ')?;
                let (_, source) = rest.split_once(" (")?;
                source.strip_suffix(')').map(str::to_string)
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn installs(key: &str) -> Value {
        json!({"installs": {
            "ripgrep 14.1.0 (registry+https://github.com/rust-lang/crates.io-index)": {},
            key: {"bins": ["ter"]}
        }})
    }

    #[test]
    fn the_source_is_read_from_cargos_record() {
        let v = installs("ter-cli 0.1.0 (registry+https://github.com/rust-lang/crates.io-index)");
        assert_eq!(
            recorded_source(Some(&v)).as_deref(),
            Some("registry+https://github.com/rust-lang/crates.io-index")
        );
        let v = installs("ter-cli 0.1.0 (path+file:///home/me/src/ter-cli/ter-cli)");
        assert_eq!(
            recorded_source(Some(&v)).as_deref(),
            Some("path+file:///home/me/src/ter-cli/ter-cli")
        );
    }

    #[test]
    fn no_record_names_no_source() {
        assert_eq!(recorded_source(None), None);
        let v = installs("ter-cli-other 1.0.0 (registry+x)");
        assert_eq!(recorded_source(Some(&v)), None);
    }
}
