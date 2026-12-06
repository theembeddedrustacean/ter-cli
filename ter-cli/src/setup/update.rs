//! ter keeps itself as new as the site needs, and offers what is newer.
//!
//! A ter the site no longer accepts cannot do what was asked, so it
//! updates itself with no question (`ter self-update`, which installs
//! stable Rust first when it must) and runs the same command again, with
//! the same arguments: `ter serve` restarts itself. It does that once; a
//! ter still refused after it stops with the site's message. Where ter
//! cannot replace itself (built from a checkout, not installed by cargo,
//! Windows), `ter self-update` says what to run.
//!
//! A newer release that the site does not need yet is offered at a
//! terminal, once per release: Enter updates. Elsewhere the one-line
//! notice stays.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use ter_gen::install as plan;

use crate::output::{CliError, print_error};
use crate::setup::{Asked, assume_yes, say};

/// Set on the command ter runs again after updating itself, to the
/// version it updated from, so it is not updated twice.
pub const RERUN_ENV: &str = "TER_UPDATED_FROM";

/// The program and arguments this ter started with, before an update
/// could replace the file.
static START: OnceLock<(Option<PathBuf>, Vec<OsString>)> = OnceLock::new();

/// Remember how this ter was started; at the start of `main`.
pub fn remember_start() {
    START.get_or_init(|| {
        (
            std::env::current_exe().ok(),
            std::env::args_os().skip(1).collect(),
        )
    });
}

/// Whether the command may update ter and run again: not once it has.
pub fn may_update(rerun: Option<&OsString>) -> bool {
    rerun.is_none_or(|v| v.is_empty())
}

/// Whether ter changed: what it says it is now is not `current`.
pub fn updated(current: &str, now: Option<&str>) -> bool {
    now.is_some_and(|now| !plan::same_version(now, current))
}

/// The command that runs `args` again with the new ter at `exe`, marked
/// as run after an update from `current`.
pub fn rerun(exe: &Path, args: &[OsString], current: &str) -> Command {
    let mut command = Command::new(exe);
    command.args(args).env(RERUN_ENV, current);
    command
}

/// The site's refusal, as the first half of the line that says ter is
/// updating itself.
fn refusal(err: &CliError) -> String {
    let message = err.message.trim();
    let message = message
        .strip_suffix("Run `ter self-update`.")
        .unwrap_or(message)
        .trim()
        .trim_end_matches('.');
    message.to_string()
}

/// After the site refused this ter as too old: update it and run the same
/// command again. Returns only when that could not be done; the caller
/// then prints the site's message as before.
pub async fn below_minimum(err: &CliError, json: bool) -> Option<ExitCode> {
    let current = env!("CARGO_PKG_VERSION");
    if !may_update(std::env::var_os(RERUN_ENV).as_ref()) {
        return None;
    }
    let (Some(exe), args) = START.get()? else {
        return None;
    };
    // The page's runs answer while this happens: say it where the learner
    // reads it.
    say(
        &format!(
            "{}: ter is updating itself now, then runs your command again.",
            refusal(err)
        ),
        json,
    );
    let mut update = Command::new(exe);
    update.arg("self-update");
    if assume_yes() {
        update.arg("--yes");
    }
    // Its lines go where this command's progress goes, so `--json` keeps
    // stdout for the answer.
    let done = update
        .stdout(std::io::stderr())
        .env(RERUN_ENV, current)
        .status()
        .is_ok_and(|s| s.success());
    let now = version_now(exe);
    if !done || !updated(current, now.as_deref()) {
        return None;
    }
    say(
        &format!(
            "ter is now {}: running your command again.",
            now.unwrap_or_default()
        ),
        json,
    );
    Some(run_again(exe, args, current))
}

/// Run `args` again with the new ter, as the same process where it can
/// be. Returns only when it could not be run.
fn run_again(exe: &Path, args: &[OsString], current: &str) -> ExitCode {
    let mut again = rerun(exe, args, current);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let e = again.exec();
        eprintln!("Could not run {} again: {e}", exe.display());
        ExitCode::FAILURE
    }
    #[cfg(not(unix))]
    {
        match again.status() {
            Ok(s) => std::process::exit(s.code().unwrap_or(1)),
            Err(e) => {
                eprintln!("Could not run {} again: {e}", exe.display());
                ExitCode::FAILURE
            }
        }
    }
}

/// What ter says of itself now, from the file it was started from.
fn version_now(exe: &Path) -> Option<String> {
    Command::new(exe)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .ok()
        .and_then(|o| plan::version(&String::from_utf8_lossy(&o.stdout)))
}

/// After the learner said yes to a newer ter (at `ter serve`'s start, or
/// in `ter doctor --fix`): the new one runs the same command, `again`
/// saying what that is.
pub fn restart_if_updated(again: &str) {
    let current = env!("CARGO_PKG_VERSION");
    let Some((Some(exe), args)) = START.get() else {
        return;
    };
    let now = version_now(exe);
    if updated(current, now.as_deref()) {
        eprintln!("ter is now {}: {again}.", now.unwrap_or_default());
        // Only back here when the new ter could not start; this one carries on.
        let _ = run_again(exe, args, current);
    }
}

/// One update at a time while `ter serve` runs.
static UPDATING: AtomicBool = AtomicBool::new(false);

/// A page's run that the site refused because this ter is too old: `ter
/// serve` updates itself in its terminal and starts again with the same
/// arguments; the page is told to run again in a minute or two.
pub fn in_serve(err: CliError) -> CliError {
    if !UPDATING.swap(true, Ordering::SeqCst) {
        let refused = err.clone();
        tokio::spawn(async move {
            if below_minimum(&refused, true).await.is_none() {
                print_error(&refused, false);
            }
            UPDATING.store(false, Ordering::SeqCst);
        });
    }
    CliError::new(
        "outdated",
        format!(
            "{}: ter serve is updating itself in its terminal and starts again. Press Run again in a minute or two.",
            refusal(&err)
        ),
    )
}

/// The file with the newest release the learner said no to.
fn declined_file() -> Option<PathBuf> {
    directories::ProjectDirs::from("com", "The Embedded Rustacean", "ter")
        .map(|d| d.config_dir().join("declined-update"))
}

/// Whether `latest` is a release the learner already said no to.
pub fn declined(said_no: Option<&str>, latest: &str) -> bool {
    said_no.is_some_and(|v| plan::same_version(v.trim(), latest))
}

/// A newer ter than this one is out, and the site still takes this one:
/// offered at a terminal once per release (`--yes` updates); `false` when
/// nobody was asked, and the notice line is printed instead.
pub async fn offer_newer(latest: &str, json: bool) -> bool {
    if !crate::self_update::may_offer(json, assume_yes()) {
        return false;
    }
    let file = declined_file();
    let said_no = file
        .as_deref()
        .and_then(|f| std::fs::read_to_string(f).ok());
    if declined(said_no.as_deref(), latest) && !assume_yes() {
        return true;
    }
    let question = format!(
        "ter {latest} is available (this is {}). Update now?",
        env!("CARGO_PKG_VERSION")
    );
    match crate::setup::ask(&question, json) {
        Asked::Yes => crate::self_update::offer(true).await,
        Asked::No => {
            if let Some(file) = file {
                let _ = file
                    .parent()
                    .map(std::fs::create_dir_all)
                    .map(|_| std::fs::write(&file, latest));
            }
            eprintln!("Not now: `ter self-update` updates ter when you want it.");
        }
        Asked::NoOne => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ter_updates_itself_once_per_command() {
        assert!(may_update(None));
        assert!(may_update(Some(&OsString::new())));
        assert!(!may_update(Some(&OsString::from("0.1.14"))));
    }

    #[test]
    fn the_command_runs_again_only_when_ter_changed() {
        assert!(updated("0.1.14", Some("0.1.15")));
        assert!(!updated("0.1.14", Some("0.1.14")));
        assert!(!updated("0.1.14", None));
    }

    #[test]
    fn the_command_runs_again_with_the_same_arguments() {
        let args: Vec<OsString> = ["--json", "serve", "--port", "8123", "--dev"]
            .map(OsString::from)
            .to_vec();
        let command = rerun(Path::new("/home/l/.cargo/bin/ter"), &args, "0.1.14");
        assert_eq!(command.get_program(), "/home/l/.cargo/bin/ter");
        assert_eq!(command.get_args().collect::<Vec<_>>(), args);
        let env: Vec<_> = command.get_envs().collect();
        assert_eq!(
            env,
            [(
                std::ffi::OsStr::new(RERUN_ENV),
                Some(std::ffi::OsStr::new("0.1.14"))
            )]
        );
    }

    #[test]
    fn the_line_keeps_the_sites_reason_and_drops_the_advice() {
        let err = CliError::new(
            "outdated",
            "ter 0.1.14 is older than the oldest version the site accepts (0.1.15). Run `ter self-update`.",
        );
        assert_eq!(
            refusal(&err),
            "ter 0.1.14 is older than the oldest version the site accepts (0.1.15)"
        );
    }

    #[test]
    fn a_release_said_no_to_is_not_offered_again() {
        assert!(declined(Some("0.1.15\n"), "0.1.15"));
        assert!(!declined(Some("0.1.15"), "0.1.16"));
        assert!(!declined(None, "0.1.15"));
    }
}
