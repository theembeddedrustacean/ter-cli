//! `ter self-update`.
//!
//! A ter that cargo installed asks crates.io for the newest release. When
//! that is this ter, nothing is built; when it is newer, ter is installed
//! again with `cargo +stable install ter-cli --locked --force`: on rustup's
//! stable toolchain, which is installed first (after asking) if rustup has
//! none; with no rustup, on the cargo there is, never a nightly one. When
//! crates.io cannot be asked, cargo installs without `--force`, so it
//! builds only a newer ter. Then the tools ter installed are updated (`ter
//! install --update`). A ter that cargo did not install is told what to
//! run.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use semver::Version;
use serde::Serialize;
use serde_json::Value;
use ter_gen::install as plan;

use crate::install::{cargo_install, execute, rustup_stable};
use crate::output::{CliError, ask_yes, can_ask, print_error, print_json};

const PACKAGE: &str = "ter-cli";

/// ter-cli's file in crates.io's sparse index: one line of JSON per
/// release. `TER_CRATES_INDEX` names another file (the tests' own).
const INDEX: &str = "https://index.crates.io/te/r-/ter-cli";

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
    /// Whether cargo built ter again; false when this ter was already the
    /// newest release.
    #[serde(skip_serializing_if = "Option::is_none")]
    rebuilt: Option<bool>,
    /// What `ter install --update` of the new ter answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Value>,
}

/// Whether a command the site refused as too old may offer to update ter:
/// not `--json`, and ter may ask or `--yes` answered. Not on Windows, where
/// a running ter cannot be replaced.
pub fn may_offer(json: bool, yes: bool) -> bool {
    !json && !cfg!(windows) && (yes || can_ask(json))
}

/// After the site refused this ter as too old: ask (unless `--yes`) and
/// update it, then tell the learner to run their command again.
pub async fn offer(yes: bool) {
    if !yes && !ask_yes("Update now?") {
        return;
    }
    match run(false, yes).await {
        Ok(Some(new)) if !plan::same_version(&new, env!("CARGO_PKG_VERSION")) => {
            eprintln!("ter is now {new}. Run your command again.");
        }
        Ok(_) => {}
        Err(err) => print_error(&err, false),
    }
}

/// `ter self-update`; the version ter is at after it, when it was cargo's
/// to update.
pub async fn run(json: bool, yes: bool) -> Result<Option<String>, CliError> {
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
                    rebuilt: None,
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
                rebuilt: None,
                tools: None,
            },
            &format!(
                "Windows cannot replace ter while it runs. Close this terminal, open a new one and run:\n\n    {COMMAND}\n    ter install --update\n"
            ),
        ),
        Some(_) if cargos => {
            update(&old, bin.as_deref().unwrap_or(Path::new(".")), json, yes).await?
        }
        _ => tell(
            json,
            Answer {
                source: "other",
                old,
                new: None,
                command: COMMAND.into(),
                rebuilt: None,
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
    Ok(answer.rebuilt.and(answer.new))
}

fn tell(json: bool, answer: Answer, text: &str) -> Answer {
    if !json {
        println!("{text}");
    }
    answer
}

/// Install ter again with cargo when crates.io has a newer one, then have
/// the new ter update the tools.
async fn update(old: &str, bin: &Path, json: bool, yes: bool) -> Result<Answer, CliError> {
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
    let new_ter = bin.join(format!("ter{}", std::env::consts::EXE_SUFFIX));

    let newest = newest_release().await;
    let running = Version::parse(old).ok();
    let (new, command, rebuilt) = match &newest {
        Ok(newest) if running.as_ref().is_some_and(|r| newest <= r) => {
            say(format!("ter {old} is the newest release."));
            (old.to_string(), "ter install --update".to_string(), false)
        }
        _ => {
            if let Err(why) = &newest {
                say(format!(
                    "Could not ask crates.io for the newest ter ({why}), so cargo builds ter only if it finds a newer one."
                ));
            }
            let stable = stable_toolchain(&dir, json, yes)?;
            let force = newest.is_ok();
            let args: &[&str] = if force {
                &[PACKAGE, "--locked", "--force"]
            } else {
                &[PACKAGE, "--locked"]
            };
            let cmd = cargo_install(stable, args);
            say(format!("Updating ter {old}: `{cmd}`"));
            execute(&cmd, &dir, json)?;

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
            let same = plan::same_version(&new, old);
            if same {
                say(format!("ter {old}: already current"));
            } else {
                say(format!("ter {old} -> {new}"));
            }
            (new, cmd.to_string(), force || !same)
        }
    };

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
    let answer = Answer {
        source: "cargo",
        old: old.into(),
        new: Some(new),
        command,
        rebuilt: Some(rebuilt),
        tools: answer,
    };
    if !ok {
        let mut err = fail(format!(
            "ter is updated to {}, and not every tool it installed is: run `ter install --update` again.",
            answer.new.as_deref().unwrap_or(old)
        ));
        if json {
            print_json(&answer);
            err.in_json_answer = true;
        }
        return Err(err);
    }
    Ok(answer)
}

/// Whether cargo is to run on rustup's stable toolchain. rustup with no
/// stable gets it, after asking: it is a large download. With no rustup,
/// the cargo there is, unless it is a nightly one.
fn stable_toolchain(dir: &Path, json: bool, yes: bool) -> Result<bool, CliError> {
    let fail = |m: String| CliError::new("update_failed", m);
    match rustup_stable() {
        Some(true) => Ok(true),
        Some(false) => {
            let install = plan::Cmd {
                program: "rustup".into(),
                args: ["toolchain", "install", "stable", "--profile", "minimal"]
                    .map(String::from)
                    .to_vec(),
            };
            let question = "ter is built with stable Rust, which is not installed (a download of a few hundred MB). Install it now?";
            if !yes && !(can_ask(json) && ask_yes(question)) {
                return Err(fail(format!(
                    "ter is built with stable Rust, which is not installed. Install it with `{install}`, then run `ter self-update` again (`ter self-update --yes` does both)."
                )));
            }
            if json {
                eprintln!("Installing stable Rust: `{install}`");
            } else {
                println!("Installing stable Rust: `{install}`");
            }
            execute(&install, dir, json)?;
            Ok(true)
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
            let line = format!(
                "rustup is not installed, so ter cannot ask for stable Rust: it uses the cargo it finds ({}).",
                if said.is_empty() {
                    "its version unknown"
                } else {
                    &said
                }
            );
            if json {
                eprintln!("{line}");
            } else {
                println!("{line}");
            }
            Ok(false)
        }
    }
}

/// The newest release of ter on crates.io, or why it could not be asked.
async fn newest_release() -> Result<Version, String> {
    let url = std::env::var("TER_CRATES_INDEX")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| INDEX.into());
    let http = reqwest::Client::builder()
        .user_agent(concat!(
            "ter-cli/",
            env!("CARGO_PKG_VERSION"),
            " (",
            env!("CARGO_PKG_REPOSITORY"),
            ")"
        ))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let text = http
        .get(&url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| e.to_string())?
        .text()
        .await
        .map_err(|e| e.to_string())?;
    newest_in(&text).ok_or_else(|| "it lists no release".into())
}

/// The newest release an index file lists: not yanked, not a prerelease.
fn newest_in(index: &str) -> Option<Version> {
    index
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|release| !release["yanked"].as_bool().unwrap_or(false))
        .filter_map(|release| Version::parse(release["vers"].as_str()?).ok())
        .filter(|v| v.pre.is_empty())
        .max()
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
