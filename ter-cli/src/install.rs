//! `ter install`: the tools ter and the exercises use.
//!
//! `targets` (the Rust target, toolchain and components of the project in
//! the current folder), `xiao-generate` (which `ter new` runs), `espflash`,
//! `probe-rs` and the UF2 runners `elf2uf2-rs` and `uf2deploy` (which
//! `cargo run` uses; `ter run` flashes UF2 boards itself) are installed
//! with rustup and cargo; `wokwi-cli` is
//! Wokwi's command line simulator, downloaded, with the learner's own Wokwi
//! token; `sim86` is the sim86 simulator's Python package, installed with
//! pip into a Python environment of ter's own, with ter's helper beside it.
//!
//! sim86 runs on the learner's own sim86 account too. Its key is the
//! package's to keep (`sim86 login`), or comes from `SIM86_API_KEY`; ter
//! stores no copy.
//!
//! TER holds no Wokwi account for anyone: each learner creates a CI token
//! on their own Wokwi account, and ter keeps it like the TER token (the
//! keychain, else a file only they can read). Running any of it twice is
//! safe: what is already there is left alone.
//!
//! `ter install --update` brings what is already there up to date, and
//! installs nothing that is not: the cargo tools cargo says it installed,
//! the `wokwi-cli` in Wokwi's folder, and ter's sim86 environment.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Serialize;
use ter_gen::install::{self as plan, Cmd, Item, State, Tool};

use crate::output::{CliError, print_json};
use crate::sim::{self, TOKEN_ENV, TOKEN_PAGE, WOKWI_CLI};
use crate::token_store::TokenStore;
use ter_telemetry::sim86 as sim86lib;

/// What `ter install` takes, in the order it installs them.
pub const TOOLS: [&str; 9] = [
    "targets",
    "xiao-generate",
    "espflash",
    "probe-rs",
    "elf2uf2-rs",
    "uf2deploy",
    "wokwi-cli",
    "sim86",
    "telemetry-firmware",
];

#[derive(Serialize)]
#[serde(untagged)]
enum Report {
    Planned { tool: String, items: Vec<Done> },
    Wokwi(Installed),
    Sim86(Sim86Installed),
}

#[derive(Serialize)]
struct Done {
    what: String,
    /// `present` (left alone) or `installed` (installed now).
    state: &'static str,
    /// What was found, or the commands that installed it.
    detail: String,
}

pub async fn run(
    tools: &[String],
    dir: Option<PathBuf>,
    token_stdin: bool,
    json: bool,
) -> Result<(), CliError> {
    for tool in tools {
        if tool == "telemetry-firmware" {
            return Err(CliError::new(
                "not_available",
                format!("`{tool}` cannot be installed yet: it is not released."),
            ));
        }
    }
    let dir = match dir {
        Some(d) => d,
        None => std::env::current_dir()
            .map_err(|e| CliError::new("io_error", format!("No current folder: {e}")))?,
    };
    // Read the project before installing anything, so a wrong folder fails
    // with nothing done.
    let project = if tools.iter().any(|t| t == "targets") {
        Some(plan::read_project(&dir).map_err(|m| {
            CliError::new(
                "no_project",
                format!(
                    "{m} Run `ter install targets` in an exercise or project folder, or pass --dir."
                ),
            )
        })?)
    } else {
        None
    };

    let mut reports = Vec::new();
    let mut seen = Vec::new();
    for name in TOOLS {
        if !tools.iter().any(|t| t == name) || seen.contains(&name) {
            continue;
        }
        seen.push(name);
        let tool = match name {
            "targets" => Tool::Targets,
            "espflash" => Tool::Espflash,
            "probe-rs" => Tool::ProbeRs,
            "elf2uf2-rs" => Tool::Elf2uf2Rs,
            "uf2deploy" => Tool::Uf2deploy,
            "xiao-generate" => Tool::XiaoGenerate,
            "sim86" => {
                reports.push(Report::Sim86(sim86(json).await?));
                continue;
            }
            _ => {
                reports.push(Report::Wokwi(wokwi(token_stdin, json).await?));
                continue;
            }
        };
        let mut items = plan::plan(&plan::System, tool, project.as_ref());
        let no_cargo = || plan::find_program("cargo").is_none();
        if items.iter().any(|i| match i.state {
            State::Manual(_) => true,
            State::Install { .. } => no_cargo(),
            State::Present(_) => false,
        }) {
            // Rust is not installed with rustup: ask to install it, then
            // carry on with what it makes possible.
            crate::setup::rustup(json).await?;
            items = plan::plan(&plan::System, tool, project.as_ref());
        }
        let mut done = Vec::new();
        for item in items {
            done.push(apply(item, &dir, json)?);
        }
        reports.push(Report::Planned {
            tool: name.to_string(),
            items: done,
        });
    }
    if json {
        print_json(&serde_json::json!({ "tools": reports }));
    }
    Ok(())
}

/// Install one item, or say it is already there.
fn apply(item: Item, dir: &Path, json: bool) -> Result<Done, CliError> {
    match item.state {
        State::Present(found) => {
            if !json {
                println!("{} is already installed ({found}).", item.what);
            }
            Ok(Done {
                what: item.what,
                state: "present",
                detail: found,
            })
        }
        State::Manual(what_to_do) => Err(CliError::new("install_failed", what_to_do)),
        State::Install { why, run } => {
            if !json {
                println!("Installing {} ({why}).", item.what);
            }
            for cmd in &run {
                execute(cmd, dir, json)?;
            }
            if !json {
                println!("Installed {}.", item.what);
            }
            if let Some(program) = run
                .iter()
                .find(|c| c.program == "cargo")
                .and_then(|c| c.args.get(1))
                .map(|krate| {
                    if krate == "probe-rs-tools" {
                        "probe-rs"
                    } else {
                        krate
                    }
                })
                && ter_flash::find_program(program).is_none()
            {
                eprintln!(
                    "{program} is installed in cargo's bin folder, which is not on your PATH yet. Add it (usually ~/.cargo/bin) so ter can find it."
                );
            }
            Ok(Done {
                what: item.what,
                state: "installed",
                detail: run
                    .iter()
                    .map(Cmd::to_string)
                    .collect::<Vec<_>>()
                    .join(" && "),
            })
        }
    }
}

/// Run one install command in the project folder. With `--json` its
/// output goes to stderr, so stdout stays one JSON document.
pub fn execute(cmd: &Cmd, dir: &Path, json: bool) -> Result<(), CliError> {
    let fail = |m: String| CliError::new("install_failed", m);
    let program = plan::find_program(&cmd.program).ok_or_else(|| {
        fail(format!(
            "`{cmd}` needs {}, which is not installed.",
            cmd.program
        ))
    })?;
    let mut command = Command::new(program);
    command
        .args(&cmd.args)
        .current_dir(dir)
        .stdin(Stdio::null());
    if json {
        command.stdout(std::io::stderr());
    }
    let status = command
        .status()
        .map_err(|e| fail(format!("Could not run `{cmd}`: {e}")))?;
    if !status.success() {
        return Err(fail(format!("`{cmd}` failed ({status}).")));
    }
    Ok(())
}

/// What `ter install sim86` did and found.
#[derive(Serialize)]
struct Sim86Installed {
    tool: &'static str,
    /// The folder with the Python environment and ter's helper.
    path: PathBuf,
    /// Installed or updated now, rather than already there.
    installed: bool,
    /// The sim86 package's version.
    version: String,
    python: String,
    /// `accepted`, `none`, `refused` or `unknown` (sim86 did not answer).
    key: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    plan: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    credits: Option<i64>,
}

/// The oldest Python the sim86 package runs on.
pub const MIN_PYTHON: (u32, u32) = (3, 9);

/// `Python 3.12.3` as `(3, 12)`.
fn python_version(said: &str) -> Option<(u32, u32)> {
    let mut numbers = said.trim().strip_prefix("Python ")?.split('.');
    Some((numbers.next()?.parse().ok()?, numbers.next()?.parse().ok()?))
}

/// The machine's own Python, when sim86's environment can be made with
/// it: new enough, with `venv` and `ensurepip`. Else why not, for the
/// line that says ter is fetching a Python of its own.
fn system_python() -> Result<PathBuf, String> {
    let (major, minor) = MIN_PYTHON;
    let mut why = "no Python is on the PATH".to_string();
    for name in ["python3", "python"] {
        let Some(path) = plan::find_program(name) else {
            continue;
        };
        let said = Command::new(&path)
            .arg("--version")
            .stdin(Stdio::null())
            .output()
            .map(|o| {
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                )
            })
            .unwrap_or_default();
        match python_version(&said) {
            Some(v) if v >= MIN_PYTHON => {
                let has_venv = Command::new(&path)
                    .args(["-c", "import venv, ensurepip"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if has_venv {
                    return Ok(path);
                }
                why = format!(
                    "the {} here has no venv module (Debian and Ubuntu ship it as a package of its own)",
                    said.trim()
                );
            }
            Some(_) => {
                why = format!(
                    "the Python here is {}, older than the {major}.{minor} sim86 needs",
                    said.trim()
                );
            }
            None => {}
        }
    }
    Err(why)
}

/// Whether an installed package version is one [`sim86lib::PACKAGE`] asks
/// for: at least the oldest the helper works with, and before the first
/// one ter does not take.
fn package_fits(version: &str) -> bool {
    !version.trim().is_empty()
        && plan::at_least(version, sim86lib::OLDEST)
        && !plan::at_least(version, sim86lib::BELOW)
}

/// Run one step of the install; with `--json` its output goes to stderr.
fn step(command: &mut Command, what: &str, hint: &str, json: bool) -> Result<(), CliError> {
    command.stdin(Stdio::null());
    if json {
        command.stdout(std::io::stderr());
    }
    let done = command.status().is_ok_and(|s| s.success());
    if done {
        Ok(())
    } else {
        Err(CliError::new(
            "install_failed",
            format!("Could not {what}.{hint}"),
        ))
    }
}

/// The Python environment for sim86 in `home`: made with the machine's
/// Python when it can be, else with a Python of ter's own, downloaded
/// into ter's tools folder. The system's Python is never changed.
async fn make_env(home: &Path, json: bool) -> Result<(), CliError> {
    let venv = home.join("venv");
    let make = |python: &Path| {
        step(
            Command::new(python).args(["-m", "venv"]).arg(&venv),
            "create a Python environment for sim86",
            "",
            json,
        )
    };
    let why = match system_python() {
        Ok(python) => match make(&python) {
            Ok(()) => return Ok(()),
            Err(_) => {
                let _ = std::fs::remove_dir_all(&venv);
                format!("{} could not make a Python environment", python.display())
            }
        },
        Err(why) => why,
    };
    let own = crate::setup::python::home(home);
    crate::setup::say(
        &format!(
            "sim86 is a Python package, and {why}: ter is downloading a Python of its own (CPython {}, about 20 MB) into {}. The system's Python is left alone.",
            crate::setup::python::VERSION,
            own.display()
        ),
        json,
    );
    let python = crate::setup::python::ensure(&own).await?;
    make(&python)
}

/// The sim86 package as ter's helper found it.
pub struct Package {
    pub home: PathBuf,
    pub helper: sim86lib::Helper,
    /// Installed or upgraded now, rather than already there.
    pub installed: bool,
    pub version: String,
    pub python: String,
}

/// The Python environment with the sim86 package and ter's helper beside
/// it: what is there and fits is left alone, else it is installed now.
/// `for_run`: a run needs it, and one line says ter is installing it.
pub async fn sim86_package(json: bool, for_run: bool) -> Result<Package, CliError> {
    let fail = |m: String| CliError::new("install_failed", m);
    let home = crate::sim86::home()?;
    let python = crate::sim86::python_in(&home);
    let helper = sim86lib::Helper {
        python: python.clone(),
        script: home.join(sim86lib::HELPER_FILE),
        key: None,
    };
    let write_helper = || {
        std::fs::create_dir_all(&home)
            .and_then(|()| crate::sim86::write_helper(&helper))
            .map_err(|e| fail(format!("Could not write {}: {e}", helper.script.display())))
    };
    let had = (python.is_file() && write_helper().is_ok())
        .then(|| helper.version().ok().and_then(|v| v.sim86))
        .flatten();
    let present = had.as_deref().is_some_and(package_fits);
    if !present {
        let old = had.as_deref().filter(|v| sim86lib::too_old(v));
        let line = match (old, for_run) {
            (Some(old), true) => format!(
                "sim86 {old} is installed, and ter needs {} or newer: ter is upgrading it now.",
                sim86lib::OLDEST
            ),
            (Some(old), false) => format!(
                "Upgrading sim86 {old} in {}: ter needs {} or newer.",
                home.display(),
                sim86lib::OLDEST
            ),
            (None, true) => format!(
                "sim86 is not installed, and this run needs it: ter is installing it in {} (a minute or two).",
                home.display()
            ),
            (None, false) => format!("Installing sim86 in {}.", home.display()),
        };
        if for_run {
            crate::setup::say(&line, json);
        } else if !json {
            println!("{line}");
        }
        std::fs::create_dir_all(&home)
            .map_err(|e| fail(format!("Could not create {}: {e}", home.display())))?;
        if !python.is_file() {
            make_env(&home, json).await?;
        }
        step(
            Command::new(&python)
                .args(["-m", "pip", "install", "--upgrade", "--quiet"])
                .arg(sim86lib::PACKAGE)
                .env("PIP_DISABLE_PIP_VERSION_CHECK", "1")
                .env("PIP_CACHE_DIR", crate::sim86::pip_cache(&home)),
            "install the sim86 package with pip",
            " It is downloaded from PyPI: check the network and try again.",
            json,
        )?;
        write_helper()?;
    }
    let found = helper.version().map_err(|e| fail(e.explain()))?;
    let version = found.sim86.unwrap_or_default();
    if !package_fits(&version) {
        return Err(fail(format!(
            "pip installed sim86 {version}, and ter needs {}.",
            sim86lib::PACKAGE
        )));
    }
    Ok(Package {
        home,
        helper,
        installed: !present,
        version,
        python: found.python.unwrap_or_default(),
    })
}

/// What sim86 says of the learner's key: `accepted` (with the balance),
/// `none`, `refused` or `unknown` (sim86 did not answer).
fn sim86_key(helper: &sim86lib::Helper) -> (&'static str, Option<sim86lib::Balance>) {
    let asked = sim86lib::Helper {
        key: crate::sim86::installed().and_then(|h| h.key),
        ..helper.clone()
    }
    .balance();
    match asked {
        Ok(balance) => ("accepted", Some(balance)),
        Err(e) if e.kind == sim86lib::FailureKind::NoKey => ("none", None),
        Err(e) if e.kind == sim86lib::FailureKind::Auth => ("refused", None),
        Err(_) => ("unknown", None),
    }
}

/// Where a sim86 account is made: the Sign Up of sim86.com.
const SIM86_SIGN_UP: &str = "https://app.sim86.com/login?login=false";

/// Sign this machine in to the learner's sim86 account: ter starts
/// `sim86 login` on this terminal, then asks sim86 whether the key it
/// stored is accepted. sim86 keeps the key; ter stores no copy.
pub fn sim86_sign_in(json: bool) -> Result<(), CliError> {
    let fail = |m: String| CliError::new("no_key", m);
    let home = crate::sim86::home()?;
    let login = crate::sim86::command_in(&home);
    crate::setup::say(
        &format!(
            "sim86 runs on your own sim86 account; a free one is enough. No account yet? Make one at {SIM86_SIGN_UP}, then approve this machine below."
        ),
        json,
    );
    crate::setup::say(
        "ter is starting `sim86 login` to sign this machine in.",
        json,
    );
    let mut command = Command::new(&login);
    command.arg("login");
    if json {
        command.stdout(std::io::stderr());
    }
    let status = command
        .status()
        .map_err(|e| fail(format!("Could not start `{} login`: {e}", login.display())))?;
    if !status.success() {
        return Err(fail(format!(
            "`{} login` did not finish ({status}), so this machine is not signed in to sim86. Run ter again to sign in, or set {}.",
            login.display(),
            sim86lib::KEY_ENV
        )));
    }
    let helper = crate::sim86::installed()
        .ok_or_else(|| fail("sim86 is not installed where ter looks for it.".into()))?;
    match sim86_key(&helper) {
        ("accepted", Some(b)) => {
            crate::setup::say(
                &format!(
                    "Signed in to sim86: plan {}, {} credits (one a simulated minute).",
                    b.plan, b.credits
                ),
                json,
            );
            Ok(())
        }
        ("unknown", _) => Ok(()),
        _ => Err(fail(format!(
            "sim86 does not accept the key `sim86 login` stored. Run ter again to sign in, or set {}.",
            sim86lib::KEY_ENV
        ))),
    }
}

/// sim86 no longer takes the package installed here: upgrade it with pip.
pub fn sim86_upgrade(json: bool) -> Result<(), CliError> {
    let home = crate::sim86::home()?;
    crate::setup::say(
        "sim86 no longer takes the sim86 package installed here: ter is updating it.",
        json,
    );
    step(
        Command::new(crate::sim86::python_in(&home))
            .args(["-m", "pip", "install", "--upgrade", "--quiet"])
            .arg(sim86lib::PACKAGE)
            .env("PIP_DISABLE_PIP_VERSION_CHECK", "1")
            .env("PIP_CACHE_DIR", crate::sim86::pip_cache(&home)),
        "update the sim86 package with pip",
        " It is downloaded from PyPI: check the network and try again.",
        json,
    )
}

/// `ter install sim86`: the package, and the learner's sign-in when this
/// is a terminal and the machine is not signed in.
async fn sim86(json: bool) -> Result<Sim86Installed, CliError> {
    let package = sim86_package(json, false).await?;
    let (home, version) = (&package.home, &package.version);
    if !json {
        if package.installed {
            println!("Installed sim86 {version} in {}.", home.display());
        } else {
            println!(
                "sim86 {version} is already installed in {}.",
                home.display()
            );
        }
    }
    let (mut key, mut balance) = sim86_key(&package.helper);
    if matches!(key, "none" | "refused") && crate::output::can_ask(json) {
        sim86_sign_in(json)?;
        (key, balance) = sim86_key(&package.helper);
    }
    if !json {
        let login = crate::sim86::command_in(home);
        match (key, &balance) {
            (_, Some(b)) => println!(
                "Your sim86 key is accepted: plan {}, {} credits (one a simulated minute). `ter run --sim sim86` is ready.",
                b.plan, b.credits
            ),
            ("none", _) => println!(
                "sim86 runs on your own sim86 account, and this machine has no key for it yet. Run ter at a terminal and it starts `{} login` for you, or set {}.",
                login.display(),
                sim86lib::KEY_ENV
            ),
            ("refused", _) => println!(
                "sim86 refused the key on this machine. Run ter at a terminal and it starts `{} login` for you, or put a new key in {}.",
                login.display(),
                sim86lib::KEY_ENV
            ),
            _ => {
                println!(
                    "sim86 did not say whether your key is accepted; the first run asks again."
                )
            }
        }
    }
    Ok(Sim86Installed {
        tool: "sim86",
        path: package.home,
        installed: package.installed,
        version: package.version,
        python: package.python,
        key,
        plan: balance.as_ref().map(|b| b.plan.clone()),
        credits: balance.as_ref().map(|b| b.credits),
    })
}

/// What `ter install --update` did with one tool.
#[derive(Serialize)]
struct Updated {
    tool: String,
    /// `updated`, `current` (already the newest) or `failed`.
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    old: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

impl Updated {
    fn new(tool: &str, old: Option<String>, new: Result<Option<String>, CliError>) -> Self {
        let (state, new, message) = match new {
            Err(e) => ("failed", None, Some(e.message)),
            Ok(new) if new.is_some() && new != old => ("updated", new, None),
            Ok(new) => ("current", new.or(old.clone()), None),
        };
        Self {
            tool: tool.to_string(),
            state,
            old,
            new,
            message,
        }
    }

    fn say(&self) {
        let old = self.old.as_deref().unwrap_or("(version unknown)");
        match self.state {
            "updated" => println!(
                "{} {old} -> {}",
                self.tool,
                self.new.as_deref().unwrap_or_default()
            ),
            "current" => println!("{} {old}: already current", self.tool),
            _ => println!(
                "{} {old}: not updated. {}",
                self.tool,
                self.message.as_deref().unwrap_or_default()
            ),
        }
    }
}

/// Where rustup-init is downloaded from. `TER_RUSTUP_URL` names another
/// folder (the tests' own).
const RUSTUP_DIST: &str = "https://static.rust-lang.org/rustup/dist";
const RUSTUP_ENV: &str = "TER_RUSTUP_URL";

/// rustup's name for this machine.
fn rustup_host() -> Option<&'static str> {
    use std::env::consts::{ARCH, OS};
    Some(match (OS, ARCH) {
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("windows", "x86_64") => "x86_64-pc-windows-msvc",
        ("windows", "aarch64") => "aarch64-pc-windows-msvc",
        _ => return None,
    })
}

/// Install rustup with stable Rust, as rustup.rs does: rustup-init,
/// checked against the SHA-256 rustup publishes beside it, run with `-y`.
pub async fn rustup(json: bool) -> Result<(), CliError> {
    let fail = |m: String| CliError::new("install_failed", m);
    let host = rustup_host().ok_or_else(|| {
        fail(format!(
            "rustup has no installer ter can run on {} on {}: install Rust from https://rustup.rs.",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
    })?;
    let base = std::env::var(RUSTUP_ENV)
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| RUSTUP_DIST.to_string());
    let url = format!("{base}/{host}/rustup-init{}", std::env::consts::EXE_SUFFIX);
    crate::setup::say(
        "Installing Rust with rustup (stable Rust, a download of a few hundred MB).",
        json,
    );
    let get = |url: String| async move {
        reqwest::get(&url)
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| fail(format!("Could not download {url}: {e}")))?
            .bytes()
            .await
            .map_err(|e| fail(format!("Could not download {url}: {e}")))
    };
    let bytes = get(url.clone()).await?;
    let published = get(format!("{url}.sha256")).await?;
    let sha256 = String::from_utf8_lossy(&published)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();
    crate::setup::python::check(&bytes, &sha256).map_err(|why| {
        fail(format!(
            "Refused rustup-init from {url}: {why}. Nothing was installed."
        ))
    })?;
    let dir = tempfile::tempdir().map_err(|e| fail(format!("No temporary folder: {e}")))?;
    let init = dir
        .path()
        .join(format!("rustup-init{}", std::env::consts::EXE_SUFFIX));
    write_executable(&init, &bytes)
        .map_err(|e| fail(format!("Could not write {}: {e}", init.display())))?;
    step(
        Command::new(&init)
            .args([
                "-y",
                "--default-toolchain",
                "stable",
                "--profile",
                "minimal",
            ])
            .env("RUSTUP_INIT_SKIP_PATH_CHECK", "yes"),
        "install Rust with rustup",
        if cfg!(windows) {
            " On Windows, Rust needs Microsoft's C++ build tools: rustup-init says where to get them."
        } else {
            ""
        },
        json,
    )?;
    if plan::find_program("cargo").is_none() {
        return Err(fail(
            "rustup installed Rust, and ter still cannot find cargo in ~/.cargo/bin.".into(),
        ));
    }
    crate::setup::say(
        "Installed Rust. New terminals find it on the PATH; this one may need `. ~/.cargo/env`.",
        json,
    );
    Ok(())
}

/// Whether rustup has a stable toolchain: `None` with no rustup at all.
pub fn rustup_stable() -> Option<bool> {
    let rustup = plan::find_program("rustup")?;
    let list = Command::new(rustup)
        .args(["toolchain", "list"])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    Some(plan::has_toolchain(
        &String::from_utf8_lossy(&list.stdout),
        "stable",
    ))
}

/// `cargo install <args>` as ter runs it: on rustup's stable toolchain
/// when rustup has one, so no folder's toolchain file has a say.
pub fn cargo_install(stable: bool, args: &[&str]) -> Cmd {
    let mut words = Vec::new();
    if stable {
        words.push("+stable".to_string());
    }
    words.push("install".to_string());
    words.extend(args.iter().map(|a| a.to_string()));
    Cmd {
        program: "cargo".into(),
        args: words,
    }
}

/// `ter install --update`: every tool ter installs that is on this
/// machine, or those of `tools` that are, brought to its newest version.
pub async fn update(tools: &[String], json: bool) -> Result<(), CliError> {
    let wanted = |name: &str| tools.is_empty() || tools.iter().any(|t| t == name);
    // Out of any project, whose toolchain file could pick the toolchain.
    let dir = std::env::temp_dir();
    let stable = rustup_stable() == Some(true);
    let mut done = Vec::new();
    for (program, krate) in plan::CARGO_TOOLS {
        if !wanted(program) {
            continue;
        }
        let Some(old) = plan::installed_version(&plan::System, krate) else {
            continue;
        };
        let cmd = cargo_install(stable, &[krate, "--locked"]);
        if !json {
            println!("Updating {program} {old}: `{cmd}`");
        }
        let new = execute(&cmd, &dir, json).map(|()| plan::installed_version(&plan::System, krate));
        done.push(Updated::new(program, Some(old), new));
        if !json {
            done.last().map(Updated::say);
        }
    }
    if wanted(WOKWI_CLI)
        && let Some(path) = sim::home_bin()
            .map(|d| d.join(format!("{WOKWI_CLI}{}", std::env::consts::EXE_SUFFIX)))
            .filter(|p| p.is_file())
    {
        let version = |path: &Path| {
            Command::new(path)
                .arg("--version")
                .stdin(Stdio::null())
                .output()
                .ok()
                .and_then(|o| plan::version(&String::from_utf8_lossy(&o.stdout)))
        };
        let old = version(&path);
        if !json {
            println!("Updating {WOKWI_CLI}: downloading the latest release.");
        }
        let new = download().await.map(|p| version(&p));
        done.push(Updated::new(WOKWI_CLI, old, new));
        if !json {
            done.last().map(Updated::say);
        }
    }
    if wanted("sim86") {
        let home = crate::sim86::home()?;
        let python = crate::sim86::python_in(&home);
        if python.is_file() {
            let helper = sim86lib::Helper {
                python: python.clone(),
                script: home.join(sim86lib::HELPER_FILE),
                key: None,
            };
            let fail = |m: String| CliError::new("install_failed", m);
            let write_helper = || {
                crate::sim86::write_helper(&helper)
                    .map_err(|e| fail(format!("Could not write {}: {e}", helper.script.display())))
            };
            let old = write_helper()
                .ok()
                .and_then(|()| helper.version().ok())
                .and_then(|v| v.sim86);
            if !json {
                println!("Updating sim86 in {}.", home.display());
            }
            let new = step(
                Command::new(&python)
                    .args(["-m", "pip", "install", "--upgrade", "--quiet"])
                    .arg(sim86lib::PACKAGE)
                    .env("PIP_DISABLE_PIP_VERSION_CHECK", "1")
                    .env("PIP_CACHE_DIR", crate::sim86::pip_cache(&home)),
                "update the sim86 package with pip",
                " It is downloaded from PyPI: check the network and try again.",
                json,
            )
            .and_then(|()| write_helper())
            .and_then(|()| helper.version().map_err(|e| fail(e.explain())))
            .map(|v| v.sim86);
            done.push(Updated::new("sim86", old, new));
            if !json {
                done.last().map(Updated::say);
            }
        }
    }
    let failed: Vec<_> = done
        .iter()
        .filter(|u| u.state == "failed")
        .map(|u| format!("{}: {}", u.tool, u.message.as_deref().unwrap_or_default()))
        .collect();
    if json {
        print_json(&serde_json::json!({ "updated": done }));
    }
    if !failed.is_empty() {
        let mut err = CliError::new(
            "install_failed",
            format!("Not every tool was updated. {}", failed.join(" ")),
        );
        err.in_json_answer = json;
        return Err(err);
    }
    if !json && done.is_empty() {
        println!("None of the tools ter installs is on this machine: nothing to update.");
    }
    Ok(())
}

const RELEASES: &str = "https://github.com/wokwi/wokwi-cli/releases/latest/download";
/// Another folder to download `wokwi-cli` from (the tests' own).
const RELEASES_ENV: &str = "TER_WOKWI_RELEASES";

#[derive(Serialize)]
struct Installed {
    tool: &'static str,
    path: PathBuf,
    /// Downloaded now, rather than already there.
    downloaded: bool,
    /// Where the token is: `keychain`, `file`, `WOKWI_CLI_TOKEN`.
    token: &'static str,
    token_stored_now: bool,
}

async fn wokwi(token_stdin: bool, json: bool) -> Result<Installed, CliError> {
    let (path, downloaded) = match sim::find_cli() {
        Some(p) => (p, false),
        None => (download().await?, true),
    };
    if !json {
        if downloaded {
            println!("Installed wokwi-cli at {}.", path.display());
        } else {
            println!("wokwi-cli is already installed at {}.", path.display());
        }
    }

    let store = TokenStore::open_wokwi()?;
    let stored = store.load()?;
    let (token_source, stored_now) = if token_stdin {
        let token = read_line(std::io::stdin().lock())?;
        (save(&store, &token)?, true)
    } else if let Some((_, location)) = &stored {
        (location.source(), false)
    } else if std::env::var(TOKEN_ENV).is_ok_and(|t| !t.trim().is_empty()) {
        (TOKEN_ENV, false)
    } else if std::io::stdin().is_terminal() && !json {
        (wokwi_token_at_terminal(json)?, true)
    } else {
        return Err(CliError::new(
            "no_token",
            format!(
                "No Wokwi token yet. Create a CI token at {TOKEN_PAGE} and pass it on standard input: `ter install wokwi-cli --token-stdin`."
            ),
        ));
    };

    if json {
        // The caller prints every tool's answer as one document.
    } else if stored_now {
        println!("Your Wokwi token is stored ({token_source}). `ter run --sim` is ready.");
    } else {
        println!("Using the Wokwi token from {token_source}. `ter run --sim` is ready.");
    }
    Ok(Installed {
        tool: WOKWI_CLI,
        path,
        downloaded,
        token: token_source,
        token_stored_now: stored_now,
    })
}

/// Ask for the learner's Wokwi token on this terminal, with Wokwi's token
/// page opened in the browser when there is one, and store it.
pub fn wokwi_token_at_terminal(json: bool) -> Result<&'static str, CliError> {
    let store = TokenStore::open_wokwi()?;
    let opened = crate::login::has_display() && webbrowser::open(TOKEN_PAGE).is_ok();
    crate::setup::say(
        &if opened {
            format!(
                "Simulation runs on your own Wokwi account. ter opened {TOKEN_PAGE} in your browser: sign in (a free account works), create a CI token there and paste it here."
            )
        } else {
            format!(
                "Simulation runs on your own Wokwi account. Open {TOKEN_PAGE}, sign in (a free account works), create a CI token there and paste it here."
            )
        },
        json,
    );
    let token = rpassword::prompt_password("Wokwi token: ")
        .map_err(|e| CliError::new("io_error", format!("Could not read the token: {e}")))?;
    let source = save(&store, &token)?;
    crate::setup::say(&format!("Your Wokwi token is stored ({source})."), json);
    Ok(source)
}

fn read_line(input: impl BufRead) -> Result<String, CliError> {
    let line = input
        .lines()
        .next()
        .transpose()
        .map_err(|e| CliError::new("io_error", format!("Could not read the token: {e}")))?
        .unwrap_or_default();
    Ok(line.trim().to_string())
}

fn save(store: &TokenStore, token: &str) -> Result<&'static str, CliError> {
    let token = token.trim();
    if token.is_empty() || token.chars().any(char::is_whitespace) {
        return Err(CliError::new(
            "no_token",
            "That is not a Wokwi token: it is empty or has spaces in it.",
        ));
    }
    let saved = store.save(token)?;
    if let Some(note) = saved.file_note("Wokwi token") {
        eprintln!("{note}");
    }
    Ok(saved.location.source())
}

/// The release asset for this machine.
fn asset() -> Result<&'static str, CliError> {
    use std::env::consts::{ARCH, OS};
    Ok(match (OS, ARCH) {
        ("linux", "x86_64") => "wokwi-cli-linuxstatic-x64",
        ("linux", "aarch64") => "wokwi-cli-linuxstatic-arm64",
        ("macos", "x86_64") => "wokwi-cli-macos-x64",
        ("macos", "aarch64") => "wokwi-cli-macos-arm64",
        ("windows", "x86_64") => "wokwi-cli-win-x64.exe",
        _ => {
            return Err(CliError::new(
                "install_failed",
                format!("Wokwi publishes no wokwi-cli for {OS} on {ARCH}."),
            ));
        }
    })
}

/// Download the latest `wokwi-cli` to where Wokwi's own installer puts it.
pub async fn download() -> Result<PathBuf, CliError> {
    let fail = |m: String| CliError::new("install_failed", m);
    let asset = asset()?;
    let dir = sim::home_bin().ok_or_else(|| fail("No home folder to install into.".into()))?;
    let releases = std::env::var(RELEASES_ENV)
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| RELEASES.to_string());
    let url = format!("{releases}/{asset}");
    let bytes = reqwest::get(&url)
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| fail(format!("Could not download {url}: {e}")))?
        .bytes()
        .await
        .map_err(|e| fail(format!("Could not download {url}: {e}")))?;
    let path = dir.join(format!("{WOKWI_CLI}{}", std::env::consts::EXE_SUFFIX));
    write_executable(&path, &bytes)
        .map_err(|e| fail(format!("Could not write {}: {e}", path.display())))?;
    Ok(path)
}

fn write_executable(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let partial = path.with_extension("partial");
    let mut file = std::fs::File::create(&partial)?;
    file.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o755))?;
    }
    drop(file);
    std::fs::rename(&partial, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_is_the_first_line_trimmed() {
        assert_eq!(
            read_line(&b"  wok_abc123  \nmore\n"[..]).unwrap(),
            "wok_abc123"
        );
        assert_eq!(read_line(&b""[..]).unwrap(), "");
    }

    #[test]
    fn a_blank_or_spaced_token_is_refused_and_nothing_is_stored() {
        let dir = tempfile::tempdir().unwrap();
        let store = TokenStore::new(None, dir.path().join("wokwi-token"));
        assert_eq!(save(&store, "  ").unwrap_err().code, "no_token");
        assert_eq!(save(&store, "two words").unwrap_err().code, "no_token");
        assert!(store.load().unwrap().is_none());
        assert_eq!(save(&store, "wok_abc").unwrap(), "file");
        assert_eq!(store.load().unwrap().unwrap().0, "wok_abc");
    }

    #[test]
    fn a_python_is_new_enough_from_3_9() {
        assert_eq!(python_version("Python 3.12.3\n"), Some((3, 12)));
        assert_eq!(python_version("Python 2.7.18"), Some((2, 7)));
        assert_eq!(python_version("zsh: command not found"), None);
        assert!(python_version("Python 3.9.0").unwrap() >= MIN_PYTHON);
        assert!(python_version("Python 3.8.19").unwrap() < MIN_PYTHON);
    }

    #[test]
    fn the_package_must_be_in_the_range_pip_is_asked_for() {
        assert!(package_fits(sim86lib::TESTED));
        assert!(package_fits("0.2.0"));
        assert!(package_fits("0.2.7"));
        assert!(!package_fits("0.1.4"));
        assert!(!package_fits("0.1.9"));
        assert!(!package_fits("0.3.0"));
        assert!(!package_fits(""));
        assert_eq!(
            sim86lib::PACKAGE,
            format!(
                "sim86>={},<{}",
                sim86lib::OLDEST,
                sim86lib::BELOW.trim_end_matches(".0")
            )
        );
    }

    #[test]
    fn this_machine_has_a_release() {
        assert!(asset().unwrap().starts_with("wokwi-cli-"));
    }
}
