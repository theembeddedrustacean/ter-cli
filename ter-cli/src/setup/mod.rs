//! ter sets up what it needs itself: the learner installs nothing by
//! hand.
//!
//! What a command cannot do without (Rust's target for the exercise, the
//! tool that flashes the board, wokwi-cli or sim86 for a simulated run, a
//! ter the site accepts) is installed or updated with no question, and
//! one plain line says what and why. What is not needed, or changes
//! something outside ter's own folders (rustup, a newer ter that is only
//! available), is asked once: "... Install it now? [Y/n]", Enter for yes.
//! Where nobody can be asked (`--json`, no terminal) the answer is no,
//! unless `--yes` or `TER_ASSUME_YES` says yes.
//!
//! A run from the lesson page never waits on a question: `ter serve` asks
//! in its own terminal, does the step there on yes, and the page is told
//! where to look. An account step (the Wokwi token, the sim86 sign-in)
//! cannot be done for the learner; ter opens the page or starts the
//! sign-in itself and checks that it worked.

pub mod python;
pub mod update;

use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use ter_gen::install::{self as plan, State, Tool};
use ter_telemetry::sim86::FailureKind;

use crate::install;
use crate::output::{CliError, ask_yes, can_ask, print_error};

/// Set (not empty, not `0`) to answer yes to what ter would ask, as
/// `--yes` does.
pub const ASSUME_YES_ENV: &str = "TER_ASSUME_YES";

static ASSUME_YES: AtomicBool = AtomicBool::new(false);
static SERVING: AtomicBool = AtomicBool::new(false);
/// `ter serve` asks one question at a time in its terminal.
static ASKING: AtomicBool = AtomicBool::new(false);

/// `--yes`, or `TER_ASSUME_YES`.
pub fn init(yes: bool) {
    let env = std::env::var(ASSUME_YES_ENV).ok();
    ASSUME_YES.store(yes || says_yes(env.as_deref()), Ordering::Relaxed);
}

/// Whether `TER_ASSUME_YES` says yes: set, and not empty, `0`, `false` or
/// `no`.
pub fn says_yes(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|v| {
        !v.is_empty()
            && !["0", "false", "no"]
                .iter()
                .any(|n| v.eq_ignore_ascii_case(n))
    })
}

pub fn assume_yes() -> bool {
    ASSUME_YES.load(Ordering::Relaxed)
}

/// From here on this ter is `ter serve`: page runs do not ask inline.
pub fn serving() {
    SERVING.store(true, Ordering::Relaxed);
}

fn is_serving() -> bool {
    SERVING.load(Ordering::Relaxed)
}

/// What came of a question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    Yes,
    No,
    /// Nobody could be asked, and nothing said yes beforehand.
    NoOne,
}

/// `--yes` (or `TER_ASSUME_YES`) answers before anyone is asked; else the
/// learner, when ter may ask.
pub fn decide(assume_yes: bool, may_ask: bool, ask: impl FnOnce() -> bool) -> Asked {
    if assume_yes {
        Asked::Yes
    } else if !may_ask {
        Asked::NoOne
    } else if ask() {
        Asked::Yes
    } else {
        Asked::No
    }
}

/// Ask `question` ("... Install it now?") on this terminal.
pub fn ask(question: &str, json: bool) -> Asked {
    decide(assume_yes(), can_ask(json), || ask_yes(question))
}

/// One plain line of what ter is doing for the learner: on stdout, or on
/// stderr with `--json` (and in `ter serve`, whose runs are quiet).
pub fn say(line: &str, json: bool) {
    if json {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
}

/// Whether `ter serve`'s own terminal can be asked.
fn serve_terminal() -> bool {
    can_ask(false)
}

/// The page's answer while `ter serve` asks in its terminal.
fn asking_in_terminal(what: &str) -> CliError {
    CliError::new(
        "asking_in_terminal",
        format!(
            "ter is asking in the terminal where `ter serve` runs: {what} Answer there, then press Run again."
        ),
    )
}

/// In `ter serve`: run `step` in its terminal, beside the server, one at a
/// time. `question` is asked first when there is one.
fn in_serve_terminal<F>(question: Option<String>, step: F)
where
    F: Future<Output = Result<(), CliError>> + Send + 'static,
{
    if ASKING.swap(true, Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async move {
        let go = match question {
            Some(q) => tokio::task::spawn_blocking(move || {
                eprintln!();
                ask_yes(&q)
            })
            .await
            .unwrap_or(false),
            None => true,
        };
        if go {
            match step.await {
                Ok(()) => eprintln!("Done: press Run on the lesson page again."),
                Err(e) => print_error(&e, false),
            }
        }
        ASKING.store(false, Ordering::SeqCst);
    });
}

/// A step that waits on the terminal, off the server's threads.
async fn blocking(
    step: impl FnOnce() -> Result<(), CliError> + Send + 'static,
) -> Result<(), CliError> {
    tokio::task::spawn_blocking(step)
        .await
        .unwrap_or_else(|e| Err(CliError::new("io_error", format!("The step failed: {e}"))))
}

/// An ASK step: `Ok(true)` to do it now, `Ok(false)` when the learner said
/// no or nobody could be asked (the caller's error follows). In `ter
/// serve`, at a terminal, the question goes there with `step` to run on
/// yes, and the page gets `asking_in_terminal`.
fn ask_step<F>(question: &str, json: bool, step: impl FnOnce() -> F) -> Result<bool, CliError>
where
    F: Future<Output = Result<(), CliError>> + Send + 'static,
{
    if assume_yes() {
        return Ok(true);
    }
    if is_serving() {
        if !serve_terminal() {
            return Ok(false);
        }
        in_serve_terminal(Some(question.to_string()), step());
        return Err(asking_in_terminal(question));
    }
    Ok(ask(question, json) == Asked::Yes)
}

/// An account step only the learner can finish (a sign-in, a token): at
/// this terminal `Ok(true)`, the caller does it now; in `ter serve`, at
/// a terminal, `step` runs there and the page is told; else `Ok(false)`.
fn account_step<F>(what: &str, json: bool, step: impl FnOnce() -> F) -> Result<bool, CliError>
where
    F: Future<Output = Result<(), CliError>> + Send + 'static,
{
    if is_serving() {
        if !serve_terminal() {
            return Ok(false);
        }
        in_serve_terminal(None, step());
        return Err(CliError::new(
            "asking_in_terminal",
            format!(
                "{what} ter started it in the terminal where `ter serve` runs: finish it there, then press Run again."
            ),
        ));
    }
    Ok(can_ask(json))
}

/// rustup, which ter installs Rust's toolchains, targets and components
/// with. Asked: it changes the learner's machine outside ter's folders.
pub async fn rustup(json: bool) -> Result<(), CliError> {
    if plan::find_program("rustup").is_some() {
        return Ok(());
    }
    let question = "ter builds exercises with Rust, which is installed with rustup (from rustup.rs: stable Rust, a download of a few hundred MB). rustup is not on this machine. Install it now?";
    if ask_step(question, json, || install::rustup(true))? {
        install::rustup(json).await
    } else {
        Err(CliError::new(
            "rust_missing",
            "Rust is not installed, and ter builds exercises with it. Run ter at a terminal and answer yes, or pass --yes (or set TER_ASSUME_YES=1), and ter installs it with rustup.",
        ))
    }
}

/// Whether the project in `dir` builds with nothing to install first:
/// cargo is there, and the toolchain, target and components its files
/// name. Installs nothing and asks nothing.
pub fn rust_ready(dir: &Path) -> bool {
    let project = plan::read_project(dir).ok();
    plan::find_program("cargo").is_some()
        && plan::plan(&plan::System, Tool::Targets, project.as_ref())
            .iter()
            .all(|i| matches!(i.state, State::Present(_)))
}

/// What building the project in `dir` takes: cargo, and the toolchain,
/// target and components its files name. Installed with no question once
/// rustup is there.
pub async fn rust(dir: &Path, json: bool) -> Result<(), CliError> {
    let project = plan::read_project(dir).ok();
    let items = || plan::plan(&plan::System, Tool::Targets, project.as_ref());
    let needs_rustup = plan::find_program("cargo").is_none()
        || items().iter().any(|i| matches!(i.state, State::Manual(_)));
    if needs_rustup {
        rustup(json).await?;
    }
    for item in items() {
        match item.state {
            State::Present(_) => {}
            State::Manual(what) => return Err(CliError::new("install_failed", what)),
            State::Install { run, .. } => {
                let how = run
                    .iter()
                    .map(|c| format!("`{c}`"))
                    .collect::<Vec<_>>()
                    .join(", then ");
                say(
                    &format!(
                        "{} is not installed, and this project is built with it: ter is installing it ({how}).",
                        item.what
                    ),
                    json,
                );
                for cmd in &run {
                    install::execute(cmd, dir, true)?;
                }
            }
        }
    }
    Ok(())
}

/// A cargo tool a run cannot do without (`espflash`, `probe-rs`), or
/// one older than ter works with: installed with no question.
pub async fn cargo_tool(program: &str, why: &str, json: bool) -> Result<(), CliError> {
    let tool = match program {
        "espflash" => Tool::Espflash,
        "probe-rs" => Tool::ProbeRs,
        "elf2uf2-rs" => Tool::Elf2uf2Rs,
        "uf2deploy" => Tool::Uf2deploy,
        "xiao-generate" => Tool::XiaoGenerate,
        _ => return Ok(()),
    };
    let missing = || {
        plan::plan(&plan::System, tool, None)
            .into_iter()
            .any(|i| !matches!(i.state, State::Present(_)))
    };
    if !missing() {
        return Ok(());
    }
    if plan::find_program("cargo").is_none() {
        rustup(json).await?;
    }
    let dir = std::env::temp_dir();
    for item in plan::plan(&plan::System, tool, None) {
        match item.state {
            State::Present(_) => {}
            State::Manual(what) => return Err(CliError::new("install_failed", what)),
            State::Install { why: state, run } => {
                let how = run
                    .iter()
                    .map(|c| format!("`{c}`"))
                    .collect::<Vec<_>>()
                    .join(", then ");
                let state = if state == plan::NOT_INSTALLED {
                    format!("{program} is not installed")
                } else {
                    state
                };
                say(
                    &format!("{state}, and {why}: ter is installing it ({how}, a few minutes)."),
                    json,
                );
                for cmd in &run {
                    install::execute(cmd, &dir, true)?;
                }
            }
        }
    }
    if ter_flash::find_program(program).is_none() {
        return Err(CliError::new(
            "install_failed",
            format!("cargo installed {program}, and ter still cannot find it."),
        ));
    }
    Ok(())
}

/// The tool that flashes the board of the exercise in `dir`.
pub async fn flasher(dir: &Path, json: bool) -> Result<(), CliError> {
    match crate::hw::tool(dir) {
        Ok(ter_flash::Tool::Uf2 { .. }) | Err(_) => Ok(()),
        Ok(tool) => cargo_tool(tool.program(), "this board is flashed with it", json).await,
    }
}

/// wokwi-cli and the learner's Wokwi token, for a run on Wokwi. wokwi-cli
/// is downloaded with no question; the token is the learner's own, asked
/// for on the terminal with Wokwi's token page opened.
pub async fn wokwi(json: bool) -> Result<(), CliError> {
    if crate::sim::find_cli().is_none() {
        say(
            "wokwi-cli is not installed, and this run is simulated with it: ter is downloading it.",
            json,
        );
        let path = install::download().await?;
        say(&format!("Installed wokwi-cli at {}.", path.display()), json);
    }
    if crate::sim::token()?.is_some() {
        return Ok(());
    }
    if account_step(
        "Simulation runs on your own Wokwi account, and this machine has no Wokwi token yet.",
        json,
        || blocking(|| install::wokwi_token_at_terminal(false).map(|_| ())),
    )? {
        install::wokwi_token_at_terminal(json)?;
    }
    Ok(())
}

/// sim86 and the learner's sign-in, for a run on sim86: the package (and
/// a Python of ter's own when the machine has none that fits) installed
/// with no question, espflash when the chip's flash image needs it, and
/// the sign-in started on the terminal.
pub async fn sim86(dir: &Path, json: bool) -> Result<(), CliError> {
    install::sim86_package(json, true).await?;
    if let Ok(ter_flash::Tool::Espflash { chip: Some(_) }) = crate::hw::tool(dir) {
        cargo_tool("espflash", "it makes the flash image sim86 runs", json).await?;
    }
    let why = if crate::sim86::setup().is_err() {
        "sim86 runs on your own sim86 account, and this machine is not signed in to it."
    } else {
        // A key is there: ask sim86 whether it takes it, and the package.
        match crate::sim86::installed().map(|h| crate::sim86::balance(&h)) {
            Some(Err(f)) if f.kind == FailureKind::Version => {
                return blocking(move || install::sim86_upgrade(json)).await;
            }
            Some(Err(f)) if f.kind == FailureKind::Auth => {
                "sim86 refused the key stored on this machine: it is wrong or revoked."
            }
            _ => return Ok(()),
        }
    };
    if account_step(why, json, || blocking(|| install::sim86_sign_in(false)))? {
        install::sim86_sign_in(json)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yes_answers_before_anyone_is_asked() {
        // What `decide` answers, and whether it asked the learner, who
        // would answer `answer`.
        let run = |assume_yes, may_ask, answer| {
            let mut asked = false;
            let said = decide(assume_yes, may_ask, || {
                asked = true;
                answer
            });
            (said, asked)
        };
        assert_eq!(run(true, true, false), (Asked::Yes, false));
        assert_eq!(run(true, false, false), (Asked::Yes, false));
        assert_eq!(run(false, true, true), (Asked::Yes, true));
        assert_eq!(run(false, true, false), (Asked::No, true));
        assert_eq!(run(false, false, true), (Asked::NoOne, false));
    }

    #[test]
    fn ter_assume_yes_is_yes_unless_empty_or_a_no() {
        for yes in ["1", "yes", "true", "y", " 1 "] {
            assert!(says_yes(Some(yes)), "{yes}");
        }
        for no in ["", " ", "0", "false", "NO", "No"] {
            assert!(!says_yes(Some(no)), "{no:?}");
        }
        assert!(!says_yes(None));
    }
}
