//! `ter doctor`: what is missing or wrong on this machine, and the command
//! that fixes each thing.
//!
//! `ter doctor --fix` then does what a run would: installs and updates what
//! the checks found missing (asking first for rustup), starts the sign-ins
//! at a terminal, and checks again. Without `--fix` it only looks. It never builds, flashes, opens a serial port, talks to
//! a chip, spends Wokwi minutes or sim86 credits, or changes the machine;
//! the site is asked one `ping`, and sim86, where it is installed, for the
//! account's plan and credits (neither with `--offline`). In an exercise or project folder it
//! judges for that folder's run; elsewhere only what every run needs can
//! fail.

mod gather;
mod judge;

use std::path::PathBuf;

use serde_json::json;

use crate::output::{CliError, print_json};
use judge::{Report, Status};

pub struct Args {
    /// The folder to judge for; the current one by default.
    pub dir: Option<PathBuf>,
    /// Do not ask the site.
    pub offline: bool,
    /// A curriculum checkout: also compare the tools with its versions.
    pub dev: Option<PathBuf>,
    /// Put right what can be, then check again.
    pub fix: bool,
}

pub async fn run(args: Args, json: bool) -> Result<(), CliError> {
    let mut report = judge::judge(&gather::gather(&args).await?);
    if args.fix && (!report.ok || report.count(Status::Warn) > 0) {
        fix(&args, &report, json).await?;
        crate::setup::say("Checking again.", json);
        report = judge::judge(&gather::gather(&args).await?);
    }
    if json {
        print_json(&report);
    } else {
        print!("{}", text(&report));
    }
    if report.ok {
        return Ok(());
    }
    let problems = report.count(Status::Fail);
    let mut err = CliError::new(
        "not_ready",
        format!(
            "{problems} {} on this machine. Each has its fix above.",
            if problems == 1 { "problem" } else { "problems" }
        ),
    );
    if json {
        // The report is the answer on stdout; the error goes beside it.
        err.message = format!(
            "{problems} {} on this machine.",
            if problems == 1 { "problem" } else { "problems" }
        );
        eprintln!(
            "{}",
            json!({"error": {"code": err.code, "message": err.message}})
        );
        err.in_json_answer = true;
    }
    Err(err)
}

/// What `--fix` does for each failed check, in the report's order: what a
/// run that needs it would do.
async fn fix(args: &Args, report: &Report, json: bool) -> Result<(), CliError> {
    use crate::setup;
    let dir = report.context.dir.clone();
    let failed = |id: &str| {
        report
            .checks
            .iter()
            .any(|c| c.id == id && c.status == Status::Fail)
    };
    if failed("ter.version") {
        // main updates ter and runs `ter doctor --fix` again.
        return Err(CliError::new(
            "outdated",
            format!(
                "ter {} is older than the oldest version the site accepts. Run `ter self-update`.",
                env!("CARGO_PKG_VERSION")
            ),
        ));
    }
    // A newer ter that the site does not need yet: asked, and on yes the
    // new ter checks again.
    if let Some(check) = report
        .checks
        .iter()
        .find(|c| c.id == "ter.version" && c.status == Status::Warn)
    {
        let newer = check.why.as_deref().unwrap_or("a newer ter is available");
        if setup::ask(&format!("{newer}. Update now?"), json) == setup::Asked::Yes {
            crate::self_update::offer(true).await;
            setup::update::restart_if_updated("ter doctor checks again");
        }
    }
    if failed("account.token") && crate::output::can_ask(json) {
        let session = crate::session::Session::open()?;
        crate::login::login(&session, json, true).await?;
    }
    if failed("rust.rustup") || failed("rust.cargo") {
        setup::rustup(json).await?;
    }
    if failed("rust.toolchain") {
        let cmd = ter_gen::install::Cmd {
            program: "rustup".into(),
            args: ["default", "stable"].map(String::from).to_vec(),
        };
        setup::say(
            &format!("No Rust toolchain is installed: ter is running `{cmd}`."),
            json,
        );
        crate::install::execute(&cmd, &std::env::temp_dir(), true)?;
    }
    if failed("rust.targets") {
        setup::rust(&dir, json).await?;
    }
    for (id, program) in [
        ("tool.xiao-generate", "xiao-generate"),
        ("tool.espflash", "espflash"),
        ("tool.probe-rs", "probe-rs"),
        ("tool.elf2uf2-rs", "elf2uf2-rs"),
        ("tool.uf2deploy", "uf2deploy"),
    ] {
        if failed(id) {
            setup::cargo_tool(program, "this folder's run needs it", json).await?;
        }
    }
    // A tool that works and is not the one the curriculum is checked
    // with: changing it is the learner's call.
    for check in report
        .checks
        .iter()
        .filter(|c| c.status == Status::Warn && c.id.starts_with("tool.") && c.id != "tool.sim86")
    {
        let Some(command) = check.fix.as_deref().and_then(asked_command) else {
            continue;
        };
        let question = format!(
            "{}: {}{}. Run `{command}` now?",
            check.id.trim_start_matches("tool."),
            check.found,
            check
                .why
                .as_deref()
                .map(|w| format!(", and {w}"))
                .unwrap_or_default()
        );
        if setup::ask(&question, json) == setup::Asked::Yes {
            let mut words = command.split_whitespace().map(String::from);
            let cmd = ter_gen::install::Cmd {
                program: words.next().unwrap_or_default(),
                args: words.collect(),
            };
            crate::install::execute(&cmd, &std::env::temp_dir(), true)?;
        }
    }
    if failed("tool.wokwi-cli") || failed("wokwi.token") {
        setup::wokwi(json).await?;
    }
    if failed("tool.sim86") {
        crate::install::sim86_package(json, true).await?;
    }
    if (failed("tool.sim86") || failed("sim86.account"))
        && !args.offline
        && crate::sim86::setup().is_err()
        && crate::output::can_ask(json)
    {
        crate::install::sim86_sign_in(json)?;
    }
    Ok(())
}

/// The command a fix asks to run: the one in backticks after "asks to".
fn asked_command(fix: &str) -> Option<&str> {
    let (_, rest) = fix.split_once("asks to ")?;
    let (_, rest) = rest.split_once('`')?;
    rest.split_once('`').map(|(command, _)| command)
}

/// The report for people: a line per check under its group, the fix
/// under each problem, then what `ter install` can do and the count.
fn text(report: &Report) -> String {
    let context = &report.context;
    let mut out = match (context.kind, &context.mode, &context.venue) {
        ("exercise", Some(mode), Some(venue)) => format!(
            "{}: an exercise, run in {mode} mode on {venue}\n",
            context.dir.display()
        ),
        ("none", ..) => format!(
            "{}: not an exercise or project folder, so only what every run needs is judged\n",
            context.dir.display()
        ),
        (kind, ..) => format!("{}: {kind} folder\n", context.dir.display()),
    };
    let mut group = "";
    for check in &report.checks {
        if check.group != group {
            group = check.group;
            out.push_str(&format!("\n{group}\n"));
        }
        let mark = match check.status {
            Status::Ok => "ok",
            Status::Warn => "warn",
            Status::Fail => "FAIL",
            Status::Skip => "-",
        };
        out.push_str(&format!("  {mark:<4}  {:<18}  {}\n", check.id, check.found));
        let under = " ".repeat(28);
        if let Some(why) = &check.why {
            out.push_str(&format!("{under}{why}\n"));
        }
        if let Some(fix) = &check.fix {
            out.push_str(&format!("{under}fix: {fix}\n"));
        }
    }
    out.push('\n');
    if !report.install.is_empty() {
        out.push_str(&format!(
            "ter installs what is missing when a run needs it ({}); `ter doctor --fix` does it now.\n",
            report.install.join(", ")
        ));
    }
    let count = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    let (problems, warnings) = (report.count(Status::Fail), report.count(Status::Warn));
    out.push_str(&match (problems, warnings) {
        (0, 0) => "Nothing wrong found.\n".to_string(),
        (0, w) => format!("No problems, {}.\n", count(w, "warning")),
        (p, 0) => format!("{}.\n", count(p, "problem")),
        (p, w) => format!("{}, {}.\n", count(p, "problem"), count(w, "warning")),
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fix_runs_only_the_command_its_fix_asks_to_run() {
        assert_eq!(
            asked_command(
                "`ter doctor --fix` asks to run `cargo install espflash --locked --force`"
            ),
            Some("cargo install espflash --locked --force")
        );
        assert_eq!(asked_command("ter installs it when a run needs it"), None);
        assert_eq!(
            asked_command("Unplug all but the board you are flashing."),
            None
        );
    }
}
