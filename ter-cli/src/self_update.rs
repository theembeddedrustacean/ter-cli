//! `ter self-update`.
//!
//! How ter updates depends on how it was installed (`Method`).
//!
//! A ter that cargo installed asks crates.io for the newest release. When
//! that is this ter, nothing is built; when it is newer, ter is installed
//! again with `cargo +stable install ter-cli --locked --force`: on rustup's
//! stable toolchain, which is installed first (after asking) if rustup has
//! none; with no rustup, on the cargo there is, never a nightly one. When
//! crates.io cannot be asked, cargo installs without `--force`, so it
//! builds only a newer ter.
//!
//! A ter installed from a release archive (by `install.sh`, `install.ps1`
//! or `cargo binstall`) asks crates.io the same, then downloads the newest
//! release's archive for its target from GitHub, checks it against the
//! release's SHA-256 file and puts the new ter in its own place. No Rust
//! is needed.
//!
//! Either way the tools ter installed are updated next (`ter install
//! --update`). Any other ter is told what to run.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use semver::Version;
use serde::Serialize;
use serde_json::Value;
use ter_gen::install as plan;

use crate::install::{cargo_install, execute, rustup_stable};
use crate::output::{CliError, ask_yes, can_ask, print_error, print_json};
use crate::prebuilt;

pub(crate) const PACKAGE: &str = "ter-cli";

/// ter-cli's file in crates.io's sparse index: one line of JSON per
/// release. `TER_CRATES_INDEX` names another file (the tests' own).
const INDEX: &str = "https://index.crates.io/te/r-/ter-cli";

/// The command that installs or updates ter with cargo, everywhere ter
/// names it for a ter that cargo built.
pub const COMMAND: &str = "cargo +stable install ter-cli --locked --force";

/// The same with cargo-binstall, which downloads the release archive.
const BINSTALL: &str = "cargo binstall ter-cli --force";

/// How this ter was installed.
#[derive(Debug, PartialEq)]
pub(crate) enum Method {
    /// `cargo install` from crates.io: cargo builds the new ter.
    Cargo,
    /// `cargo install --path` from the checkout at this path.
    Path(String),
    /// `cargo binstall`: a release archive, in cargo's bin folder.
    Binstall,
    /// `install.sh` or `install.ps1`: a release archive, with
    /// `prebuilt::MARKER` beside it.
    Installer,
    /// Anything else: a build folder, a copy, a package.
    Other,
}

impl Method {
    /// Its name in the `--json` answer.
    fn source(&self) -> &'static str {
        match self {
            Method::Cargo => "cargo",
            Method::Path(_) => "path",
            Method::Binstall => "binstall",
            Method::Installer => "installer",
            Method::Other => "other",
        }
    }

    /// Whether ter updates itself from a release archive.
    fn prebuilt(&self) -> bool {
        matches!(self, Method::Binstall | Method::Installer)
    }

    /// The command that installs the newest ter the same way.
    fn command(&self) -> &'static str {
        match self {
            Method::Cargo | Method::Path(_) => COMMAND,
            Method::Binstall => BINSTALL,
            Method::Installer | Method::Other => prebuilt::install_command(),
        }
    }
}

/// How ter was installed, from what this machine says:
///
/// - `source`: where cargo's `.crates2.json` says ter-cli came from;
/// - `in_cargo_bin`: whether the running ter is in cargo's bin folder;
/// - `binstalled`: whether cargo-binstall's own record lists ter-cli;
/// - `marker`: whether the installers' note is next to the running ter.
///
/// cargo's record counts only for the ter in cargo's bin folder, as it
/// always has. The note is what tells an installer's ter: a ter that is
/// merely somewhere other than cargo's bin folder may be a build folder's
/// or a copy, which an update must not overwrite.
fn method(source: Option<&str>, in_cargo_bin: bool, binstalled: bool, marker: bool) -> Method {
    match source {
        Some(source) if in_cargo_bin && source.starts_with("path+") => Method::Path(
            source["path+".len()..]
                .trim_start_matches("file://")
                .to_string(),
        ),
        Some(_) if in_cargo_bin && binstalled => Method::Binstall,
        Some(_) if in_cargo_bin => Method::Cargo,
        _ if marker => Method::Installer,
        _ => Method::Other,
    }
}

/// This ter: its program, cargo's bin folder and how it was installed.
pub(crate) struct Here {
    pub exe: Option<PathBuf>,
    pub bin: Option<PathBuf>,
    pub method: Method,
}

pub(crate) fn here() -> Here {
    let home = cargo_home();
    let record = home
        .as_ref()
        .and_then(|home| std::fs::read_to_string(home.join(".crates2.json")).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let binstalled = home
        .as_ref()
        .and_then(|home| std::fs::read_to_string(home.join("binstall/crates-v1.json")).ok())
        .is_some_and(|text| binstall_lists_ter(&text));
    let bin = home.map(|h| h.join("bin"));
    let exe = std::env::current_exe().ok();
    let in_cargo_bin = match (&exe, &bin) {
        (Some(exe), Some(bin)) => same_dir(exe, bin),
        _ => false,
    };
    let marker = exe
        .as_deref()
        .and_then(Path::parent)
        .is_some_and(|dir| dir.join(prebuilt::MARKER).is_file());
    let method = method(
        recorded_source(record.as_ref()).as_deref(),
        in_cargo_bin,
        binstalled,
        marker,
    );
    Here { exe, bin, method }
}

#[derive(Debug, Serialize)]
struct Answer {
    /// How ter was installed (`Method::source`): `cargo`, `binstall` and
    /// `installer` update now; `path` (built from a checkout) and `other`
    /// are told what to run.
    source: &'static str,
    old: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    new: Option<String>,
    /// What was run or downloaded, or what to run.
    command: String,
    /// Whether ter was replaced (built again by cargo, or downloaded);
    /// false when this ter was already the newest release.
    #[serde(skip_serializing_if = "Option::is_none")]
    rebuilt: Option<bool>,
    /// What `ter install --update` of the new ter answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Value>,
}

/// Whether a command the site refused as too old may offer to update ter:
/// not `--json`, and ter may ask or `--yes` answered. On Windows only a
/// ter from a release archive, which moves itself aside: a running ter
/// cannot be replaced by cargo there.
pub fn may_offer(json: bool, yes: bool) -> bool {
    !json && (!cfg!(windows) || here().method.prebuilt()) && (yes || can_ask(json))
}

/// After the site refused this ter as too old: ask (unless `--yes`) and
/// update it, then tell the learner to run their command again.
pub async fn offer(yes: bool) {
    if !yes && !ask_yes("Update now?") {
        return;
    }
    match run(false, yes).await {
        Ok(Some(new)) if !plan::same_version(&new, env!("CARGO_PKG_VERSION")) => {
            eprintln!("ter is now {new}.");
        }
        Ok(_) => {}
        Err(err) => print_error(&err, false),
    }
}

/// `ter self-update`; the version ter is at after it, when it was ter's
/// to update.
pub async fn run(json: bool, yes: bool) -> Result<Option<String>, CliError> {
    let old = env!("CARGO_PKG_VERSION").to_string();
    let Here { exe, bin, method } = here();
    let exe_shown = exe
        .as_deref()
        .map_or_else(|| "ter".to_string(), |e| e.display().to_string());
    let told = |text: String| {
        tell(
            json,
            Answer {
                source: method.source(),
                old: old.clone(),
                new: None,
                command: method.command().into(),
                rebuilt: None,
                tools: None,
            },
            &text,
        )
    };

    let answer = match (&method, &exe) {
        (Method::Path(path), _) => told(format!(
            "This ter was built from your checkout at {path}. To update it to the newest release, run:\n\n    {COMMAND}\n\nor pull the checkout and run `cargo install --path {path} --locked --force`. Then run `ter install --update` to update the tools ter installed."
        )),
        (Method::Cargo, _) if cfg!(windows) => told(format!(
            "Windows cannot replace ter while it runs. Close this terminal, open a new one and run:\n\n    {COMMAND}\n    ter install --update\n"
        )),
        (Method::Cargo, _) => {
            update(&old, bin.as_deref().unwrap_or(Path::new(".")), json, yes).await?
        }
        (Method::Binstall | Method::Installer, Some(exe)) => {
            update_prebuilt(&old, exe, &method, json).await?
        }
        _ => told(format!(
            "This ter ({exe_shown}) was not installed by ter's installer or by cargo, so it cannot update itself. To install the newest ter, run:\n\n    {}\n\n(or, to build it with Rust, `{COMMAND}`), remove {exe_shown}, so the new ter is the one your shell finds, and run `ter install --update` to update the tools ter installed.",
            Method::Other.command()
        )),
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

/// A line of progress: on stdout, or on stderr when stdout is for the
/// `--json` answer.
fn say(json: bool, line: &str) {
    if json {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
}

/// Install ter again with cargo when crates.io has a newer one, then have
/// the new ter update the tools.
async fn update(old: &str, bin: &Path, json: bool, yes: bool) -> Result<Answer, CliError> {
    let say = |line: String| say(json, &line);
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
            let stable = stable_toolchain(&dir, json, yes).await?;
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
    let answer = Answer {
        source: Method::Cargo.source(),
        old: old.into(),
        new: Some(new),
        command,
        rebuilt: Some(rebuilt),
        tools: None,
    };
    update_tools(&new_ter, answer, json)
}

/// Download the newest release's archive for this machine when crates.io
/// has a newer ter, put its ter in the place of `exe`, then have the new
/// ter update the tools.
async fn update_prebuilt(
    old: &str,
    exe: &Path,
    method: &Method,
    json: bool,
) -> Result<Answer, CliError> {
    let fail = |m: String| CliError::new("update_failed", m);
    // What Windows moved aside the last time.
    std::fs::remove_file(prebuilt::aside(exe)).ok();

    let newest = newest_release().await.map_err(|why| {
        fail(format!(
            "Could not ask crates.io for the newest ter ({why}). Try again later, or run `{}`.",
            method.command()
        ))
    })?;
    let running = Version::parse(old).ok();
    let (new, command, rebuilt) = if running.is_some_and(|r| newest <= r) {
        say(json, &format!("ter {old} is the newest release."));
        (old.to_string(), "ter install --update".to_string(), false)
    } else {
        let new = newest.to_string();
        let url = download_and_replace(exe, &new, method, json).await?;
        say(json, &format!("ter {old} -> {new} ({})", exe.display()));
        (new, url, true)
    };
    let answer = Answer {
        source: method.source(),
        old: old.into(),
        new: Some(new),
        command,
        rebuilt: Some(rebuilt),
        tools: None,
    };
    update_tools(exe, answer, json)
}

/// Put release `new`'s ter in the place of `exe`: download its archive
/// and SHA-256 file, check one against the other, unpack it next to
/// `exe`, check that its ter runs and is `new`, and move it in. Anything
/// short of that leaves `exe` as it was. Returns the archive's address.
async fn download_and_replace(
    exe: &Path,
    new: &str,
    method: &Method,
    json: bool,
) -> Result<String, CliError> {
    let fail = |m: String| CliError::new("update_failed", m);
    let target = prebuilt::this_target().ok_or_else(|| {
        fail(format!(
            "There is no prebuilt ter for {} on {}. Install Rust from https://rustup.rs, then run `{COMMAND}`.",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
    })?;
    let asset = prebuilt::asset(new, target);
    let url = prebuilt::url(new, &asset);
    say(json, &format!("Downloading ter {new}: {url}"));
    let not_there = |what: &str, e: String| {
        fail(format!(
            "Could not download {what} ({e}). ter {new} may not have its release files yet: try again later, or run `{}`.",
            method.command()
        ))
    };
    let bytes = prebuilt::fetch(&url)
        .await
        .map_err(|e| not_there(&url, e))?;
    let sums_url = format!("{url}.sha256");
    let sums = prebuilt::fetch(&sums_url)
        .await
        .map_err(|e| not_there(&sums_url, e))?;
    prebuilt::check_sha256(&bytes, &String::from_utf8_lossy(&sums), &asset)
        .map_err(|e| fail(format!("Refused the download: {e}. ter is unchanged.")))?;
    say(json, "Checked its SHA-256.");

    let dir = exe
        .parent()
        .ok_or_else(|| fail(format!("{} is in no folder.", exe.display())))?;
    let cannot_write =
        |e: std::io::Error| fail(format!("Could not write in {}: {e}", dir.display()));
    // In ter's own folder, so the new ter moves in with a rename.
    let work = tempfile::Builder::new()
        .prefix(".ter-update-")
        .tempdir_in(dir)
        .map_err(cannot_write)?;
    let archive = work.path().join(&asset);
    std::fs::write(&archive, &bytes).map_err(cannot_write)?;
    prebuilt::unpack(&archive, work.path()).map_err(|e| fail(format!("{e}. ter is unchanged.")))?;
    let program = work.path().join(prebuilt::program_in_archive(new, target));
    let said = Command::new(&program)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .ok()
        .and_then(|o| plan::version(&String::from_utf8_lossy(&o.stdout)));
    if !said.as_deref().is_some_and(|v| plan::same_version(v, new)) {
        return Err(fail(format!(
            "The downloaded ter does not run here as ter {new} (it says {}). ter is unchanged.",
            said.as_deref().unwrap_or("nothing")
        )));
    }
    prebuilt::replace(exe, &program).map_err(|e| {
        fail(format!(
            "Could not put the new ter at {}: {e}. ter is unchanged.",
            exe.display()
        ))
    })?;
    if *method == Method::Installer {
        let note = dir.join(prebuilt::MARKER);
        std::fs::write(&note, prebuilt::marker(new, target, "ter self-update")).ok();
    }
    Ok(url)
}

/// Have `ter` (the new one) update the tools it installed, and add its
/// answer to `answer`.
fn update_tools(ter: &Path, mut answer: Answer, json: bool) -> Result<Answer, CliError> {
    let fail = |m: String| CliError::new("update_failed", m);
    // Out of any project, whose toolchain file could pick the toolchain.
    let dir = std::env::temp_dir();
    say(
        json,
        "Updating the tools ter installed: `ter install --update`",
    );
    let mut tools = Command::new(ter);
    if json {
        tools.arg("--json");
    }
    tools
        .args(["install", "--update"])
        .current_dir(&dir)
        .stdin(Stdio::null());
    let ok = if json {
        let out = tools
            .stderr(Stdio::inherit())
            .output()
            .map_err(|e| fail(format!("Could not run {}: {e}", ter.display())))?;
        answer.tools = serde_json::from_slice::<Value>(&out.stdout).ok();
        out.status.success()
    } else {
        tools
            .status()
            .map_err(|e| fail(format!("Could not run {}: {e}", ter.display())))?
            .success()
    };
    if !ok {
        let mut err = fail(format!(
            "ter is updated to {}, and not every tool it installed is: run `ter install --update` again.",
            answer.new.as_deref().unwrap_or(&answer.old)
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
/// stable gets it, with no question: ter is built with nothing else. With
/// no rustup, the cargo there is, unless it is a nightly one or there is
/// none: then rustup is offered (installed with `yes`), with stable Rust.
async fn stable_toolchain(dir: &Path, json: bool, yes: bool) -> Result<bool, CliError> {
    let fail = |m: String| CliError::new("update_failed", m);
    let say = |line: String| {
        if json {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
    };
    match rustup_stable() {
        Some(true) => Ok(true),
        Some(false) => {
            let install = plan::Cmd {
                program: "rustup".into(),
                args: ["toolchain", "install", "stable", "--profile", "minimal"]
                    .map(String::from)
                    .to_vec(),
            };
            say(format!(
                "ter is built with stable Rust, which is not installed: ter is installing it (`{install}`, a few hundred MB)."
            ));
            execute(&install, dir, json)?;
            Ok(true)
        }
        None => {
            let said = plan::find_program("cargo")
                .and_then(|cargo| {
                    Command::new(&cargo)
                        .arg("--version")
                        .stdin(Stdio::null())
                        .output()
                        .ok()
                })
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
            let usable = said.as_deref().filter(|s| !s.contains("nightly"));
            if let Some(said) = usable {
                say(format!(
                    "rustup is not installed, so ter cannot ask for stable Rust: it uses the cargo it finds ({}).",
                    if said.is_empty() {
                        "its version unknown"
                    } else {
                        said
                    }
                ));
                return Ok(false);
            }
            let nightly = said
                .map(|said| {
                    format!(
                        "The only cargo here is a nightly one ({said}), and ter is installed with stable Rust only."
                    )
                })
                .unwrap_or_default();
            if !nightly.is_empty() {
                say(nightly.clone());
            }
            if yes {
                crate::install::rustup(json).await?;
            } else {
                crate::setup::rustup(json)
                    .await
                    .map_err(|e| fail(format!("{nightly} {}", e.message).trim().to_string()))?;
            }
            Ok(true)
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

pub(crate) fn cargo_home() -> Option<PathBuf> {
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

/// Whether cargo-binstall's record (`binstall/crates-v1.json` in cargo's
/// home: JSON objects one after another, each with the crate's `name`)
/// lists ter-cli.
fn binstall_lists_ter(record: &str) -> bool {
    serde_json::Deserializer::from_str(record)
        .into_iter::<Value>()
        .map_while(Result::ok)
        .flat_map(|v| match v {
            Value::Array(items) => items,
            other => vec![other],
        })
        .any(|v| v["name"] == PACKAGE)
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
    fn cargos_record_counts_for_the_ter_in_cargos_bin_folder_only() {
        let registry = Some("registry+https://github.com/rust-lang/crates.io-index");
        assert_eq!(method(registry, true, false, false), Method::Cargo);
        // Even with the installers' note beside it: cargo built it last.
        assert_eq!(method(registry, true, false, true), Method::Cargo);
        assert_eq!(
            method(
                Some("path+file:///home/me/ter-cli/ter-cli"),
                true,
                false,
                false
            ),
            Method::Path("/home/me/ter-cli/ter-cli".into())
        );
        // A ter elsewhere is not the one cargo recorded.
        assert_eq!(method(registry, false, false, false), Method::Other);
        assert_eq!(method(registry, false, true, false), Method::Other);
    }

    #[test]
    fn a_ter_from_a_release_archive_is_told_by_binstalls_record_or_the_note() {
        let registry = Some("registry+https://github.com/rust-lang/crates.io-index");
        assert_eq!(method(registry, true, true, false), Method::Binstall);
        assert_eq!(method(None, false, false, true), Method::Installer);
        assert_eq!(method(registry, false, false, true), Method::Installer);
        // No note and not cargo's: a build folder or a copy, left alone.
        assert_eq!(method(None, false, false, false), Method::Other);
        assert_eq!(method(None, true, false, false), Method::Other);

        assert!(Method::Binstall.prebuilt() && Method::Installer.prebuilt());
        assert!(!Method::Cargo.prebuilt() && !Method::Other.prebuilt());
        assert_eq!(Method::Cargo.command(), COMMAND);
        assert_eq!(Method::Binstall.command(), "cargo binstall ter-cli --force");
        assert_eq!(Method::Installer.command(), prebuilt::install_command());
        assert_eq!(Method::Other.command(), prebuilt::install_command());
    }

    #[test]
    fn binstalls_record_is_read_for_ter_cli() {
        let record = r#"{"name":"ripgrep","current_version":"14.1.0"}
{"name":"ter-cli","current_version":"0.1.15","target":"x86_64-unknown-linux-musl","bins":["ter"]}"#;
        assert!(binstall_lists_ter(record));
        assert!(binstall_lists_ter(r#"[{"name":"ter-cli"}]"#));
        assert!(!binstall_lists_ter(r#"{"name":"ripgrep"}"#));
        assert!(!binstall_lists_ter("not json"));
        assert!(!binstall_lists_ter(""));
    }

    #[test]
    fn no_record_names_no_source() {
        assert_eq!(recorded_source(None), None);
        let v = installs("ter-cli-other 1.0.0 (registry+x)");
        assert_eq!(recorded_source(Some(&v)), None);
    }
}
