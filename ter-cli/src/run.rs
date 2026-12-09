//! `ter run`: build an exercise, run and judge it, and post the run.
//!
//! A checked run is a recording first: the venue writes `.runs/<n>/`, and
//! the verdicts come from judging that folder, exactly as `ter telemetry
//! check` would.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use ter_check::{CheckFile, CheckStatus, CheckVerdict, REPORT_FILE};
use ter_sdk::project::{Layout, TerToml, new_recording};
use ter_sdk::run::{LastRun, RunAnswer, RunRecord};
use ter_telemetry::local::Local;
use ter_telemetry::sim86::Sim86;
use ter_telemetry::wokwi::Wokwi;
use ter_telemetry::{Capture, Recording, Venue, rfc3339_utc};

use crate::build::{Abort, PROGRAM_DIR, cargo_build};
use crate::config::Config;
use crate::output::{CliError, print_json, stdout_colour};
use crate::record::{Infra, Outcome, RunContext, assemble, file_sha256};
use crate::session::Session;
use crate::telemetry::{RUN_CHECK, bad_check, check_recording};
use crate::{events, exercises, hw, remote, setup, sim, sim86};
use ter_flash::Tool;

pub const CHECK_YAML: &str = "check.yaml";
pub const NO_CHECK_NOTE: &str = "This exercise has no automatic check yet. Run it with cargo run.";

pub struct RunArgs {
    pub dir: Option<PathBuf>,
    /// `--sim` or `--hw`: the mode for this run instead of ter.toml's.
    pub mode: Option<&'static str>,
    /// `--venue`: where to run within the mode, instead of ter.toml's.
    pub venue: Option<String>,
    /// Which shared bench, when the venue is `bench`, and how long to
    /// wait for it.
    pub bench: remote::Want,
    pub no_check: bool,
    /// Whether a run with no `venue` named may build only when no checker
    /// is set up on this machine (see [`Missing`]). A live run may not.
    pub fallback: bool,
    /// Stops the build from elsewhere (`ter serve`, for a run the page
    /// dropped or replaced): the run then ends as `replaced`, before
    /// anything ran.
    pub abort: Option<Abort>,
    /// `--verbose`: say each step and stream cargo's output, also with
    /// `--json` or under `ter serve`, and say the cargo command and the
    /// build's result and time.
    pub verbose: bool,
}

/// A run that was posted, for printing or for `ter serve` to return.
pub struct Done {
    /// The run record as posted, the site's answer and the verdicts: what
    /// `ter run --json` prints.
    pub answer: Value,
    /// Why the run did not pass, if it did not. Already in `answer`.
    pub failure: Option<CliError>,
    record: RunRecord,
    /// What the site said; `None` for a play run, which posts nothing.
    site: Option<RunAnswer>,
    outcome: Outcome,
    built_in: Duration,
    ran_in: Option<(Duration, &'static str)>,
    local: bool,
    sim_allowed: bool,
    fallback: Option<Missing>,
}

/// What the run does after the build, settled before it.
enum Plan {
    /// `--no-check`, or no checker set up for the run (what it misses):
    /// posted the same way either way.
    BuildOnly(Option<Missing>),
    /// No check.yaml: build only, whatever the mode.
    NoCheck,
    Wokwi(Box<Checked<sim::Ready>>),
    Sim86(Box<Checked<sim86::Ready>>),
    Local(Box<Checked<hw::Ready>>),
    /// Someone's shared bench; settled once the account is known.
    Bench(Box<Checked<Tool>>),
}

/// A checked run: the check.yaml, and the venue ready to run it.
struct Checked<R> {
    file: CheckFile,
    text: String,
    ready: R,
}

/// The simulators `ter run --sim` can name.
pub const SIM_VENUES: [&str; 2] = ["wokwi", "sim86"];

/// What a checker misses on this machine, so that a run with no venue
/// named builds only: a tool, an account, a board. Only what is not set
/// up is this; a checker that is set up and fails is an error, and so is
/// any checker the learner named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    WokwiCli,
    WokwiToken,
    Sim86,
    Sim86Key,
    /// espflash, which makes the flash image sim86 runs for an ESP chip.
    Espflash,
    Board,
    Uf2Drive,
}

impl Missing {
    pub fn code(self) -> &'static str {
        match self {
            Missing::WokwiCli => "wokwi_cli",
            Missing::WokwiToken => "wokwi_token",
            Missing::Sim86 => "sim86",
            Missing::Sim86Key => "sim86_key",
            Missing::Espflash => "espflash",
            Missing::Board => "board",
            Missing::Uf2Drive => "uf2_drive",
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Missing::WokwiCli => "wokwi-cli is not installed",
            Missing::WokwiToken => "no Wokwi token",
            Missing::Sim86 => "sim86 is not installed",
            Missing::Sim86Key => "not signed in to sim86",
            Missing::Espflash => "espflash is not installed",
            Missing::Board => "no board found on USB",
            Missing::Uf2Drive => "no UF2 drive mounted",
        }
    }

    /// The command that sets it up, when one does.
    pub fn setup(self) -> Option<&'static str> {
        match self {
            Missing::WokwiCli | Missing::WokwiToken => Some("ter install wokwi-cli"),
            Missing::Sim86 | Missing::Sim86Key => Some("ter install sim86"),
            Missing::Espflash => Some("ter install espflash"),
            Missing::Board | Missing::Uf2Drive => None,
        }
    }

    /// The one line a run that builds only says.
    pub fn line(self) -> String {
        let how = match self {
            Missing::WokwiCli | Missing::WokwiToken => {
                "`ter install wokwi-cli` sets up Wokwi.".to_string()
            }
            Missing::Sim86 | Missing::Sim86Key => "`ter install sim86` sets up sim86.".to_string(),
            Missing::Espflash => "`ter install espflash` sets up sim86 for this chip.".to_string(),
            Missing::Board => {
                "Plug the board in with a data cable (`ter venues` lists what ter sees)."
                    .to_string()
            }
            Missing::Uf2Drive => "Put the board in its bootloader, then run again.".to_string(),
        };
        format!(
            "No checker set up ({}), so this run only builds. {how}",
            self.reason()
        )
    }

    /// The `fallback` field of `ter run --json`.
    pub fn json(self) -> Value {
        json!({
            "missing": self.code(),
            "reason": self.reason(),
            "setup": self.setup(),
            "message": self.line(),
        })
    }
}

/// The checkers a run tries, in order: the mode's venue, then, when it
/// may fall back and is a simulation, the other simulator. A run on
/// hardware tries only its venue: a shared bench is someone else's board
/// and is used only when named.
fn order(mode: &str, venue: &'static str, fall_back: bool) -> Vec<&'static str> {
    let mut order = vec![venue];
    if fall_back && mode == "simulation" {
        order.extend(SIM_VENUES.iter().copied().filter(|v| *v != venue));
    }
    order
}

/// What a run checks with.
#[derive(Debug, PartialEq)]
enum Picked<T> {
    Checker(&'static str, T),
    /// None of the checkers is set up; what the first one misses.
    BuildOnly(Missing),
}

/// The first checker in `order` that is `ready`. When the run may fall
/// back, one that is `missing` something (and says `venue_unavailable`)
/// is passed over, and with none left the run builds only. The first
/// checker's other errors stop the run; another's pass it over.
fn pick<T>(
    order: &[&'static str],
    fall_back: bool,
    mut ready: impl FnMut(&'static str) -> Result<T, CliError>,
    mut missing: impl FnMut(&'static str) -> Option<Missing>,
) -> Result<Picked<T>, CliError> {
    let mut first = None;
    for (i, &venue) in order.iter().enumerate() {
        let err = match ready(venue) {
            Ok(ready) => return Ok(Picked::Checker(venue, ready)),
            Err(e) => e,
        };
        let not_set_up = fall_back && err.code == "venue_unavailable";
        match not_set_up.then(|| missing(venue)).flatten() {
            Some(m) => {
                first.get_or_insert(m);
            }
            None if i == 0 => return Err(err),
            None => {}
        }
    }
    first
        .map(Picked::BuildOnly)
        .ok_or_else(|| CliError::new("internal", "A run had no checker to try."))
}

/// What `venue` misses on this machine, if anything ter can see.
fn missing_for(venue: &str, dir: &Path) -> Option<Missing> {
    match venue {
        "local" => {
            let tool = hw::tool(dir).ok()?;
            hw::no_board(&tool).then_some(match tool {
                Tool::Uf2 { .. } => Missing::Uf2Drive,
                _ => Missing::Board,
            })
        }
        "sim86" => {
            let Some(helper) = sim86::installed() else {
                return Some(Missing::Sim86);
            };
            let espflash = matches!(hw::tool(dir), Ok(Tool::Espflash { chip: Some(_) }))
                && ter_flash::find_program("espflash").is_none();
            sim86_missing(espflash, sim86::balance(&helper).err().map(|f| f.kind))
        }
        "wokwi" => wokwi_missing(
            sim::find_cli().is_some(),
            sim::token().ok().flatten().is_some(),
        ),
        _ => None,
    }
}

/// What Wokwi misses: wokwi-cli, the learner's token.
fn wokwi_missing(cli: bool, token: bool) -> Option<Missing> {
    if !cli {
        Some(Missing::WokwiCli)
    } else if !token {
        Some(Missing::WokwiToken)
    } else {
        None
    }
}

/// What an installed sim86 misses: the sign-in (what the account answer
/// says), espflash for the chip's image. A key sim86 refuses, an account
/// with no credits, a package too old: those are not missing, they stop
/// the run.
fn sim86_missing(
    espflash_missing: bool,
    account: Option<ter_telemetry::sim86::FailureKind>,
) -> Option<Missing> {
    use ter_telemetry::sim86::FailureKind;
    match account {
        Some(FailureKind::NoKey) => Some(Missing::Sim86Key),
        Some(FailureKind::Missing) => Some(Missing::Sim86),
        _ if espflash_missing => Some(Missing::Espflash),
        _ => None,
    }
}

/// A checker ready to run once the program is built.
enum Ready {
    Wokwi(sim::Ready),
    Sim86(sim86::Ready),
    Local(hw::Ready),
}

/// `venue` ready for `file`, or why not. Installs nothing and asks
/// nothing, but a UF2 board's bootloader with `ask`.
fn checker(
    venue: &str,
    dir: &Path,
    ter: &TerToml,
    file: &CheckFile,
    ask: bool,
) -> Result<Ready, CliError> {
    match venue {
        "local" => hw::ready(dir, ask).map(Ready::Local),
        "sim86" => sim86::ready(dir, sim86::plan(dir, ter, file)?).map(Ready::Sim86),
        _ => {
            if !file.boards.is_empty() {
                return Err(CliError::new(
                    "not_observable",
                    "Only sim86 runs several boards at once.",
                ));
            }
            sim::ready(sim::plan(dir, ter, file)?).map(Ready::Wokwi)
        }
    }
}

/// The default venue of each mode for the exercise in `dir`, and the ones
/// this ter can run.
pub fn venue_for(mode: &str, asked: Option<&str>, dir: &Path) -> Result<&'static str, CliError> {
    let (default, known): (&str, &[&'static str]) = match mode {
        "simulation" => (sim::default_venue(dir), &SIM_VENUES),
        _ => ("local", &["local", "bench"]),
    };
    let wanted = asked.unwrap_or(default);
    known.iter().copied().find(|v| *v == wanted).ok_or_else(|| {
        CliError::new(
            "venue_unavailable",
            format!(
                "ter cannot run in {mode} mode on venue {wanted:?}; it knows {}.",
                known.join(", ")
            ),
        )
    })
}

pub async fn run(args: RunArgs, json: bool) -> Result<(), CliError> {
    report(execute(args, json).await?, json)
}

/// Before a run from the terminal: bring the exercise's site files up to
/// date ([`exercises::refresh`]), saying so when one changed or went. With no
/// exercise folder or no session, the run itself says what is wrong.
pub async fn refresh(args: &RunArgs, quiet: bool) -> Result<(), CliError> {
    let (Ok(dir), Ok(session)) = (exercise_dir(args.dir.clone()), Session::open()) else {
        return Ok(());
    };
    let refreshed = exercises::refresh(&session, &dir).await?;
    if !quiet && !refreshed.is_empty() {
        eprintln!("{}", exercises::updated_line(&refreshed));
    }
    Ok(())
}

/// A live run is on sim86 for now: refuse any other before the build.
pub fn only_sim86(args: &RunArgs) -> Result<(), CliError> {
    let dir = exercise_dir(args.dir.clone())?;
    let ter = TerToml::load(&dir)?;
    let mode = args.mode.unwrap_or(&ter.mode);
    let venue = venue_for(mode, args.venue.as_deref().or(ter.venue.as_deref()), &dir)?;
    if mode == "simulation" && venue == "sim86" {
        return Ok(());
    }
    Err(CliError::new(
        "bad_request",
        format!(
            "A live run is a simulation on sim86 for now, and this run would go to {venue} ({mode}). In a terminal: `ter run --sim sim86 --live`."
        ),
    ))
}

/// Print a posted run, and fail as `ter run` does when it did not pass.
pub fn report(done: Done, json: bool) -> Result<(), CliError> {
    if json {
        print_json(&done.answer);
    } else {
        print_text(&done);
    }
    match done.failure {
        Some(mut err) => {
            err.in_json_answer = json;
            Err(err)
        }
        None => Ok(()),
    }
}

/// Build, run, judge and post; `quiet` prints nothing but errors.
pub async fn execute(args: RunArgs, quiet: bool) -> Result<Done, CliError> {
    let mut built = build(args, quiet).await?;
    let outcome = built.on_venue()?;
    built.finish(outcome).await
}

/// A run whose build is over, failed or not, before anything ran: all
/// that running it on its venue and posting it need.
pub struct Built {
    dir: PathBuf,
    ter: TerToml,
    mode: String,
    venue: &'static str,
    sim_allowed: bool,
    plan: Plan,
    session: Session,
    user: String,
    bench: Option<remote::BenchReady>,
    number: u32,
    recording: PathBuf,
    started: Instant,
    build: crate::build::Build,
    log_path: PathBuf,
    previous: Option<LastRun>,
    elf_sha256: Option<String>,
    /// Whether the steps of the run are said on stderr.
    say: bool,
    ran_in: Option<(Duration, &'static str)>,
}

/// Everything up to and including the build: the plan for the venue, the
/// account, the run folder, cargo.
pub async fn build(args: RunArgs, quiet: bool) -> Result<Built, CliError> {
    let json = quiet;
    let say = !json || args.verbose;
    let dir = exercise_dir(args.dir)?;
    let ter = TerToml::load(&dir)?;
    let mode = args.mode.unwrap_or(&ter.mode).to_string();
    if !ter.modes.contains(&mode) {
        return Err(CliError::new(
            "mode_not_allowed",
            format!(
                "{} cannot be run in {mode} mode; it allows {}.",
                ter.exercise,
                ter.modes.join(" and ")
            ),
        ));
    }
    let mut venue = venue_for(&mode, args.venue.as_deref().or(ter.venue.as_deref()), &dir)?;
    // A checker the learner named is the one used, set up or not.
    let fall_back = args.fallback && args.venue.is_none();
    // What ter points at as the run that completes the exercise.
    let sim_allowed = sim::offered(&dir, &ter.modes);

    let check_path = dir.join(CHECK_YAML);
    let plan = if args.no_check {
        Plan::BuildOnly(None)
    } else if !check_path.is_file() {
        Plan::NoCheck
    } else {
        let text = std::fs::read_to_string(&check_path).map_err(|e| {
            CliError::new(
                "io_error",
                format!("Could not read {}: {e}", check_path.display()),
            )
        })?;
        let mut file = CheckFile::parse(&text).map_err(|e| bad_check(&check_path, e))?;
        // A setup time given as a range is picked anew for each run; the
        // verdicts read the picked times back from the run's stimuli.
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64);
        file.pick(seed);
        if !file.boards.is_empty() && venue != "sim86" {
            return Err(CliError::new(
                "not_observable",
                format!(
                    "{} runs on {} boards at once, which only the simulator can check. Run it with `ter run --sim`.",
                    ter.exercise,
                    file.boards.len()
                ),
            ));
        }
        if venue == "bench" {
            let ready = hw::tool(&dir)?;
            Plan::Bench(Box::new(Checked { file, text, ready }))
        } else {
            // The venue's own setup: what ter installs with no question,
            // the account step it asks for at a terminal. Only for the
            // first checker; the others are used only as they are.
            match venue {
                "local" => {
                    hw::tool(&dir)?;
                    if !(fall_back && missing_for(venue, &dir).is_some()) {
                        setup::flasher(&dir, json).await?;
                    }
                }
                "sim86" => {
                    sim86::plan(&dir, &ter, &file)?;
                    setup::sim86(&dir, json).await?;
                }
                _ => {
                    sim::plan(&dir, &ter, &file)?;
                    match setup::wokwi(json).await {
                        // An empty answer to the token question.
                        Err(e) if fall_back && e.code == "no_token" => {}
                        done => done?,
                    }
                }
            }
            let picked = pick(
                &order(&mode, venue, fall_back),
                fall_back,
                |v| checker(v, &dir, &ter, &file, !json),
                |v| missing_for(v, &dir),
            )?;
            match picked {
                Picked::BuildOnly(missing) => Plan::BuildOnly(Some(missing)),
                Picked::Checker(on, ready) => {
                    venue = on;
                    match ready {
                        Ready::Wokwi(ready) => Plan::Wokwi(Box::new(Checked { file, text, ready })),
                        Ready::Sim86(ready) => Plan::Sim86(Box::new(Checked { file, text, ready })),
                        Ready::Local(ready) => Plan::Local(Box::new(Checked { file, text, ready })),
                    }
                }
            }
        }
    };

    // Everything that would stop the post is checked before the build: a
    // token, a version the site accepts.
    let session = Session::open()?;
    let client = &session.client;
    client
        .ensure_supported()
        .await
        .map_err(|e| session.forget_dead_token(e.into()))?;
    let user = client.ping().await.map_err(CliError::from)?.user.clone();
    let bench = match &plan {
        Plan::Bench(b) => {
            let bench = remote::ready(&session, &user, &ter, &b.ready, &args.bench).await?;
            // Someone else's board is not spent on a run it cannot judge.
            let unseen = sim::unobservable(&b.file, &bench.info.provides);
            if !b.file.checks.is_empty() && unseen.len() == b.file.checks.len() {
                let ids: Vec<String> = unseen
                    .into_iter()
                    .map(|(id, _)| ter_check::words::title(&b.file, &id))
                    .collect();
                return Err(CliError::new(
                    "not_observable",
                    format!(
                        "{}'s bench {} cannot see any of this exercise's checks: {}.",
                        bench.link.owner_name,
                        bench.link.label,
                        hw::graded_only(&ids, sim_allowed)
                    ),
                ));
            }
            Some(bench)
        }
        _ => None,
    };

    let (number, recording) = new_recording(&dir)?;
    if say {
        let how = match &plan {
            Plan::BuildOnly(None) => "build only".to_string(),
            Plan::BuildOnly(Some(_)) => "build only, no checker set up".to_string(),
            Plan::NoCheck => "build only, no check.yaml".to_string(),
            Plan::Wokwi(_) => "then Wokwi".to_string(),
            Plan::Sim86(_) => "then sim86".to_string(),
            Plan::Local(hw) => match &hw.ready.drive {
                Some(d) => format!("then the board through its UF2 drive {}", d.path.display()),
                None => format!("then the board on {}", hw.ready.port.path),
            },
            Plan::Bench(_) => {
                let b = bench.as_ref().expect("a bench plan has a bench");
                format!("then {}'s bench {}", b.link.owner_name, b.link.label)
            }
        };
        eprintln!("Building {} ({mode}, {how})", ter.exercise);
        if let Plan::Local(hw) = &plan
            && let Some(note) =
                hw::unseen_note(&hw.file, &hw.ready.provides(), "your board", sim_allowed)
        {
            eprintln!("{note}");
        }
        if let Plan::Local(hw) = &plan
            && hw.ready.drive.is_some()
        {
            eprintln!("ter hears this board through the USB serial port its program sets up.");
        }
        if let (Plan::Bench(b), Some(bench)) = (&plan, &bench)
            && let Some(note) =
                hw::unseen_note(&b.file, &bench.info.provides, "the bench", sim_allowed)
        {
            eprintln!("{note}");
        }
    }
    let started = Instant::now();
    let layout = Layout::new(Config::load()?.courses_root);
    let abort = args.abort;
    let stopped = |abort: &Option<Abort>| abort.as_ref().is_some_and(Abort::aborted);
    if stopped(&abort) {
        return Err(replaced());
    }
    let target = layout.course_target_dir(&ter.course);
    if args.verbose {
        eprintln!(
            "cargo build --message-format=json-render-diagnostics in {} (build output in {})",
            dir.display(),
            target.display()
        );
    }
    setup::rust(&dir, json).await?;
    let build = cargo_build(
        &dir,
        layout.cargo_env(&ter, &dir),
        &target,
        &recording.join(PROGRAM_DIR),
        say,
        abort.as_ref(),
    )?;
    if args.verbose {
        eprintln!("{}", build_line(&build));
        if let Some(elf) = &build.elf {
            eprintln!("The program: {}", elf.display());
        }
    }
    let log_path = recording.join("build.log");
    write(&log_path, build.log.as_bytes())?;
    if stopped(&abort) {
        return Err(replaced());
    }

    let previous =
        LastRun::load(&dir)?.filter(|last| last.user == user && last.site == client.site_url());
    let elf_sha256 = build.elf.as_deref().map(file_sha256).transpose()?;
    Ok(Built {
        dir,
        ter,
        mode,
        venue,
        sim_allowed,
        plan,
        session,
        user,
        bench,
        number,
        recording,
        started,
        build,
        log_path,
        previous,
        elf_sha256,
        say,
        ran_in: None,
    })
}

/// The build's result and how long it took, in one line.
pub fn build_line(build: &crate::build::Build) -> String {
    let word = if build.ok { "ok" } else { "failed" };
    format!("Build {word} in {:.1} s", build.duration.as_secs_f64())
}

/// cargo's diagnostics in a build log: from its first error on, without
/// the progress lines (`Compiling ...`); the whole log when it names no
/// error.
pub fn cargo_errors(log: &str) -> String {
    let progress = |line: &str| {
        let word = line.trim_start().split(' ').next().unwrap_or_default();
        line.starts_with("  ")
            && matches!(
                word,
                "Compiling"
                    | "Checking"
                    | "Building"
                    | "Fresh"
                    | "Downloaded"
                    | "Downloading"
                    | "Updating"
                    | "Locking"
                    | "Adding"
                    | "Blocking"
            )
    };
    let from = log
        .lines()
        .position(|line| line.starts_with("error"))
        .unwrap_or(0);
    log.lines()
        .skip(from)
        .filter(|line| !progress(line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A run whose build was stopped: nothing ran, nothing is posted.
pub fn replaced() -> CliError {
    CliError::new(
        "replaced",
        "The run was stopped before it ran: the page dropped it or asked for a newer run.",
    )
}

/// A sim86 run that can be watched as it happens: the check, its text,
/// the venue ready to run it, the program and the run folder.
pub struct LiveParts<'a> {
    pub file: &'a CheckFile,
    pub text: &'a str,
    pub venue: Sim86,
    pub elf: &'a Path,
    pub recording: &'a Path,
    pub ter: &'a TerToml,
}

impl Built {
    /// The build, failed or not.
    pub fn built(&self) -> &crate::build::Build {
        &self.build
    }

    /// What a live run needs, when this one is a checked run on sim86
    /// whose build gave a program. Any other run goes [`Self::on_venue`].
    pub fn live_parts(&self) -> Option<LiveParts<'_>> {
        let (Plan::Sim86(sim), true, Some(elf)) = (&self.plan, self.build.ok, &self.build.elf)
        else {
            return None;
        };
        let Checked { file, text, ready } = sim.as_ref();
        Some(LiveParts {
            file,
            text,
            venue: Sim86 {
                helper: ready.helper.clone(),
                board: ready.board.clone(),
                run_dir: self.recording.clone(),
                plan: ready.plan.clone(),
                image: ready.image.clone(),
                timeout_ms: file.timeout_ms,
                capture: capture(
                    &self.ter,
                    self.session.client.cli_version(),
                    &self.elf_sha256,
                ),
                program: None,
                // The live run judges each part itself.
                decide: None,
            },
            elf,
            recording: &self.recording,
            ter: &self.ter,
        })
    }

    /// The same sim86 run once more, for a live run started again: the
    /// same build and checks, and this run's folder until [`Self::afresh`]
    /// gives it its own.
    pub fn again(&self) -> Result<Built, CliError> {
        let Plan::Sim86(sim) = &self.plan else {
            return Err(CliError::new(
                "internal",
                "Only a run on sim86 is started again.",
            ));
        };
        Ok(Built {
            dir: self.dir.clone(),
            ter: self.ter.clone(),
            mode: self.mode.clone(),
            venue: self.venue,
            sim_allowed: self.sim_allowed,
            plan: Plan::Sim86(Box::new(Checked {
                file: sim.file.clone(),
                text: sim.text.clone(),
                ready: sim.ready.clone(),
            })),
            session: Session::open()?,
            user: self.user.clone(),
            bench: None,
            number: self.number,
            recording: self.recording.clone(),
            started: Instant::now(),
            build: crate::build::Build {
                ok: self.build.ok,
                log: self.build.log.clone(),
                elf: self.build.elf.clone(),
                others: self.build.others.clone(),
                duration: self.build.duration,
            },
            log_path: self.log_path.clone(),
            previous: self.previous.clone(),
            elf_sha256: self.elf_sha256.clone(),
            say: self.say,
            ran_in: None,
        })
    }

    /// A run folder of its own, with the build's log in it, and the
    /// exercise's last run as it is now.
    pub fn afresh(&mut self) -> Result<&Path, CliError> {
        let (number, recording) = new_recording(&self.dir)?;
        let log_path = recording.join("build.log");
        write(&log_path, self.build.log.as_bytes())?;
        let site = self.session.client.site_url().to_string();
        self.previous =
            LastRun::load(&self.dir)?.filter(|last| last.user == self.user && last.site == site);
        self.number = number;
        self.recording = recording;
        self.log_path = log_path;
        self.started = Instant::now();
        self.ran_in = None;
        Ok(&self.recording)
    }

    /// Say where the run ran and for how long, for the text `ter run`
    /// prints.
    pub fn ran(&mut self, took: Duration, on: &'static str) {
        self.ran_in = Some((took, on));
    }

    /// Run the program on the plan's venue and judge the recording; a
    /// failed build, or a run with nothing to check, is its own outcome.
    pub fn on_venue(&mut self) -> Result<Outcome, CliError> {
        let bench = self.bench.take();
        let json = !self.say;
        let (plan, build, recording, ter, elf_sha256) = (
            &self.plan,
            &self.build,
            &self.recording,
            &self.ter,
            &self.elf_sha256,
        );
        let client = &self.session.client;
        let mut ran_in = None;
        let outcome = match (plan, &build.elf) {
            _ if !build.ok => Outcome::BuildFailed {
                log: build.log.clone(),
            },
            (Plan::BuildOnly(_), _) => Outcome::Built,
            (Plan::NoCheck, _) => Outcome::NoCheck,
            (Plan::Wokwi(_) | Plan::Sim86(_) | Plan::Local(_) | Plan::Bench(_), None) => {
                Outcome::Infra {
                    failure: Infra::VenueUnavailable,
                    output: "cargo built no program to run".into(),
                }
            }
            (Plan::Sim86(sim), Some(elf)) => {
                let Checked { file, text, ready } = sim.as_ref();
                if !json {
                    eprintln!(
                        "Running {} ms on sim86 (sending the program and starting the board takes a few seconds more)",
                        file.timeout_ms
                    );
                }
                let t = Instant::now();
                let mut venue = Sim86 {
                    helper: ready.helper.clone(),
                    board: ready.board.clone(),
                    run_dir: recording.to_path_buf(),
                    plan: ready.plan.clone(),
                    image: ready.image.clone(),
                    timeout_ms: file.timeout_ms,
                    capture: capture(ter, client.cli_version(), elf_sha256),
                    program: None,
                    decide: Some({
                        let file = file.clone();
                        std::sync::Arc::new(move |rec: &ter_telemetry::Recording| {
                            ter_check::decided(&file, rec)
                        })
                    }),
                };
                let budget = Sim86::budget_on(file.timeout_ms, file.boards.len());
                let outcome = record_and_judge(&mut venue, file, text, elf, budget, recording)?;
                ran_in = Some((t.elapsed(), "on sim86"));
                outcome
            }
            (Plan::Wokwi(sim), Some(elf)) => {
                let Checked { file, text, ready } = sim.as_ref();
                let budget = wokwi_budget(file.timeout_ms);
                if !json {
                    eprintln!("{}", wokwi_start_line(file.timeout_ms, budget));
                }
                let t = Instant::now();
                let mut wokwi = Wokwi {
                    cli: ready.cli.clone(),
                    token: ready.token.clone(),
                    run_dir: recording.to_path_buf(),
                    plan: ready.plan.clone(),
                    timeout_ms: file.timeout_ms,
                    capture: capture(ter, client.cli_version(), elf_sha256),
                };
                let terminal = !json && std::io::IsTerminal::is_terminal(&std::io::stderr());
                let outcome = with_ticks(
                    terminal.then_some(TICK),
                    |so_far| eprintln!("  still running in Wokwi, {} s so far", so_far.as_secs()),
                    || record_and_judge(&mut wokwi, file, text, elf, budget, recording),
                )?;
                ran_in = Some((t.elapsed(), "in Wokwi"));
                outcome
            }
            (Plan::Local(hw), Some(elf)) => {
                let Checked { file, text, ready } = hw.as_ref();
                if !json {
                    match &ready.drive {
                        Some(d) => eprintln!(
                            "Copying the program to {}, then {} ms of serial",
                            d.path.display(),
                            file.timeout_ms
                        ),
                        None => eprintln!(
                            "Flashing with {} on {}, then {} ms of serial",
                            ready.tool.program(),
                            ready.port.path,
                            file.timeout_ms
                        ),
                    }
                }
                let t = Instant::now();
                let mut local = Local::new(
                    ready.tool.clone(),
                    ready.program.clone(),
                    ready.port.clone(),
                    recording.to_path_buf(),
                    file.timeout_ms,
                );
                local.capture = capture(ter, client.cli_version(), elf_sha256);
                local.drive = ready.drive.clone();
                let budget = board_budget(file.timeout_ms);
                let outcome = record_and_judge(&mut local, file, text, elf, budget, recording)?;
                ran_in = Some((t.elapsed(), "on the board"));
                outcome
            }
            (Plan::Bench(b), Some(elf)) => {
                let Checked { file, text, .. } = b.as_ref();
                let bench = bench.expect("a bench plan has a bench");
                if !json {
                    eprintln!(
                        "Sending the program to {} at {}, then {} ms of serial",
                        bench.link.label, bench.url, file.timeout_ms
                    );
                }
                let t = Instant::now();
                let mut venue = bench.venue(ter, file.timeout_ms, recording.to_path_buf());
                venue.capture = capture(ter, client.cli_version(), elf_sha256);
                let budget = board_budget(file.timeout_ms);
                let outcome = record_and_judge(&mut venue, file, text, elf, budget, recording)?;
                ran_in = Some((t.elapsed(), "on the bench"));
                outcome
            }
        };
        self.ran_in = ran_in;
        Ok(outcome)
    }

    /// Post the run with `outcome` and keep it as the exercise's last run.
    pub async fn finish(self, outcome: Outcome) -> Result<Done, CliError> {
        self.end(outcome, true).await
    }

    /// The run with `outcome` as a play run ends: shown like any run,
    /// its build errors too, but nothing is posted and it does not become
    /// the exercise's last run.
    pub async fn unposted(self, outcome: Outcome) -> Result<Done, CliError> {
        self.end(outcome, false).await
    }

    async fn end(self, outcome: Outcome, post: bool) -> Result<Done, CliError> {
        let Built {
            dir,
            ter,
            mode,
            venue,
            sim_allowed,
            plan,
            session,
            user,
            number,
            recording,
            started,
            build,
            log_path,
            previous,
            elf_sha256,
            ran_in,
            ..
        } = self;
        let client = &session.client;
        let record = assemble(
            RunContext {
                ter: &ter,
                mode: &mode,
                venue: posted_venue(&plan, venue),
                elf_sha256,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                hints_used: previous.as_ref().map_or(0, |p| p.hints.used),
                cli_version: client.cli_version(),
            },
            &outcome,
        );

        let relative = PathBuf::from(ter_sdk::project::RUNS_DIR).join(number.to_string());
        let answer = if post {
            let answer = client.post_run(&record).await.map_err(|e| {
                let mut err = session.forget_dead_token(e.into());
                err.message.push_str(&format!(
                    " The run was not recorded on the site; its build log is in {}.",
                    log_path.display()
                ));
                err
            })?;
            LastRun {
                user,
                site: client.site_url().to_string(),
                record: record.clone(),
                answer: answer.clone(),
                posted_at: rfc3339_utc(SystemTime::now()),
                recording: relative,
                hints: Default::default(),
                last_hint: None,
            }
            .save(&dir)?;
            Some(answer)
        } else {
            None
        };

        let mut failure = failure(&outcome, &log_path, &recording)
            .or_else(|| not_judged(&record, &outcome, post));
        if let (false, Some(err), Outcome::Infra { .. }) = (post, failure.as_mut(), &outcome) {
            err.message = err.message.replace(
                "The run was posted as not run; it does not count against you.",
                "Nothing was posted.",
            );
        }
        // What the venue recorded, for whoever shows the run. Read back from
        // the run folder, like the verdicts.
        let shown = matches!(outcome, Outcome::Checked { .. })
            .then(|| Recording::read(&recording).ok())
            .flatten()
            .map(|rec| {
                let nets = match &plan {
                    Plan::Sim86(sim) => sim
                        .ready
                        .plan
                        .watch
                        .iter()
                        .map(|w| (w.pin.clone(), w.net.clone()))
                        .collect(),
                    _ => Default::default(),
                };
                events::shown(&rec, &ter.pins, &nets)
            });
        let mut answer_json = answer_json(
            &record,
            answer.as_ref(),
            &outcome,
            &recording,
            failure.as_ref(),
        );
        if let Some(shown) = shown {
            shown.put_into(&mut answer_json);
        }
        let fallback = match plan {
            Plan::BuildOnly(missing) => missing,
            _ => None,
        };
        if let Some(missing) = fallback {
            answer_json["fallback"] = missing.json();
        }
        Ok(Done {
            answer: answer_json,
            failure,
            record,
            site: answer,
            outcome,
            built_in: build.duration,
            ran_in,
            local: matches!(plan, Plan::Local(_) | Plan::Bench(_)),
            sim_allowed,
            fallback,
        })
    }
}

/// The venue a run is posted with: none for a run that only builds,
/// whether `--no-check` or no checker set up made it one.
fn posted_venue(plan: &Plan, venue: &'static str) -> Option<&'static str> {
    matches!(
        plan,
        Plan::Wokwi(_) | Plan::Sim86(_) | Plan::Local(_) | Plan::Bench(_)
    )
    .then_some(venue)
}

/// How long Wokwi may take for `timeout_ms` of simulated time: wokwi-cli
/// paces the simulation step by step over the network, so far longer than
/// the simulated time.
pub fn wokwi_budget(timeout_ms: u64) -> Duration {
    Duration::from_secs(120) + Duration::from_millis(timeout_ms * 20)
}

/// What a Wokwi run says as it starts: the simulated time, and why the
/// wait is longer than that.
fn wokwi_start_line(timeout_ms: u64, budget: Duration) -> String {
    format!(
        "Running {timeout_ms} ms of simulated time in Wokwi. Wokwi steps the simulation over the network, so the wait is longer than that (ter stops it after {} s).",
        budget.as_secs()
    )
}

/// How often a long wait says it is still going.
const TICK: Duration = Duration::from_secs(10);

/// `work`, with `tick` called every `every` of it (with the time so far)
/// until it ends; no ticks without `every`.
fn with_ticks<T>(
    every: Option<Duration>,
    tick: impl Fn(Duration) + Send,
    work: impl FnOnce() -> T,
) -> T {
    let Some(every) = every else {
        return work();
    };
    let (done, wait) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let start = Instant::now();
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = wait.recv_timeout(every) {
                tick(start.elapsed());
            }
        });
        let out = work();
        drop(done);
        out
    })
}

/// How long a simulation of the exercise in `dir` may take, on the
/// simulator a run there uses when none is named.
pub fn sim_budget(dir: &Path, timeout_ms: u64) -> Duration {
    match sim::default_venue(dir) {
        "sim86" => Sim86::budget(timeout_ms),
        _ => wokwi_budget(timeout_ms),
    }
}

/// How long a capture on the board may take, once it is flashed.
pub fn board_budget(timeout_ms: u64) -> Duration {
    Duration::from_millis(timeout_ms) + Duration::from_secs(5)
}

/// What every capture header carries, whatever the venue.
fn capture(ter: &TerToml, cli_version: &str, elf_sha256: &Option<String>) -> Capture {
    Capture {
        target: ter.target.clone(),
        cli_version: cli_version.to_string(),
        elf_sha256: elf_sha256.clone().unwrap_or_default(),
        ..Capture::default()
    }
}

/// Run the program on `venue`, record the run into `recording`, and judge
/// the recording.
fn record_and_judge(
    venue: &mut dyn Venue,
    file: &CheckFile,
    text: &str,
    elf: &Path,
    budget: Duration,
    recording: &Path,
) -> Result<Outcome, CliError> {
    let recorded = venue
        .prepare(elf)
        .and_then(|()| venue.reset())
        .and_then(|()| venue.run(&file.stimuli(), budget));
    match recorded {
        Ok(rec) => judge(&rec, text, recording),
        Err(e) => Ok(infra(&e)),
    }
}

/// A venue's failure as a run's outcome: posted as not run.
pub fn infra(e: &ter_telemetry::VenueError) -> Outcome {
    Outcome::Infra {
        failure: e.failure.into(),
        output: format!("{}\n{}", e.message, e.output),
    }
}

/// Write `rec` into the run folder `recording` and judge it there.
pub fn judge(rec: &Recording, text: &str, recording: &Path) -> Result<Outcome, CliError> {
    let events = recording.join(ter_telemetry::recording::EVENTS_FILE);
    rec.write(&events).map_err(|e| {
        CliError::new(
            "io_error",
            format!("Could not write {}: {e}", events.display()),
        )
    })?;
    write(&recording.join(RUN_CHECK), text.as_bytes())?;

    // Judge what was written, not what is in memory.
    let (report, rec) = check_recording(recording, text, &recording.join(RUN_CHECK))?;
    write(&recording.join(REPORT_FILE), report.to_toml().as_bytes())?;
    Ok(Outcome::Checked {
        verdicts: report.verdicts,
        transcript: rec.serial_text(),
    })
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), CliError> {
    std::fs::write(path, bytes).map_err(|e| {
        CliError::new(
            "io_error",
            format!("Could not write {}: {e}", path.display()),
        )
    })
}

/// `text` as a sentence: a venue's message ends without a full stop, or
/// with whatever a tool said last.
fn sentence(text: &str) -> String {
    let text = text.trim_end();
    if text.ends_with(['.', '!', '?']) {
        text.to_string()
    } else {
        format!("{text}.")
    }
}

/// The error `ter run` exits with after posting, if the run did not pass.
fn failure(outcome: &Outcome, log_path: &Path, recording: &Path) -> Option<CliError> {
    match outcome {
        Outcome::BuildFailed { .. } => Some(CliError::new(
            "build_failed",
            format!(
                "The build failed. The errors are above and in {}.",
                log_path.display()
            ),
        )),
        Outcome::Infra { failure, output } => Some(CliError::new(
            failure.code(),
            format!(
                "{} The run was posted as not run; it does not count against you. Details in {}.",
                sentence(output.lines().next().unwrap_or("The venue failed")),
                recording.display()
            ),
        )),
        Outcome::Checked { verdicts, .. } => verdicts
            .iter()
            .find(|v| v.status == CheckStatus::Fail)
            .map(|v| {
                CliError::new(
                    "check_failed",
                    match req_column(v) {
                        Some(req) => format!(
                            "Check \"{}\" ({req}) failed. Seen: {}. Expected: {}.",
                            name(v),
                            v.observed,
                            v.expected
                        ),
                        None => format!(
                            "Check \"{}\" failed. Seen: {}. Expected: {}.",
                            name(v),
                            v.observed,
                            v.expected
                        ),
                    },
                )
            }),
        Outcome::Built | Outcome::NoCheck => None,
    }
}

/// The error of a simulation run that did not judge every check and
/// failed none: it is posted as not run, so it completes nothing, and the
/// learner is told which checks to run again.
fn not_judged(record: &RunRecord, outcome: &Outcome, posted: bool) -> Option<CliError> {
    let Outcome::Checked { verdicts, .. } = outcome else {
        return None;
    };
    if record.mode != "simulation" || record.check_status != "not_run" {
        return None;
    }
    let unjudged: Vec<&str> = verdicts
        .iter()
        .filter(|v| v.status == CheckStatus::NotObservable)
        .map(name)
        .collect();
    if unjudged.is_empty() {
        return None;
    }
    let (verb, total) = (
        if unjudged.len() == 1 { "was" } else { "were" },
        verdicts.len(),
    );
    let what = if posted {
        "This run was posted as not run: it does not complete the lesson, and it does not count against you."
    } else {
        "Nothing was posted."
    };
    Some(CliError::new(
        "not_judged",
        format!(
            "{} of {total} checks {verb} not judged: {}. Nothing failed, but a run passes only when every check is judged. {what} Run checks again.",
            unjudged.len(),
            unjudged.join(", ")
        ),
    ))
}

/// The run record as posted, plus the site's answer, as `ter serve` will
/// return it to the lesson page. A judged run's answer also gets its
/// `events` (see [`events`]); those are not posted.
fn answer_json(
    record: &RunRecord,
    answer: Option<&RunAnswer>,
    outcome: &Outcome,
    recording: &Path,
    failure: Option<&CliError>,
) -> Value {
    let mut out = serde_json::to_value(record).expect("record serialises");
    match answer {
        Some(answer) => {
            out["name"] = json!(answer.name);
            out["site"] =
                json!({"attempt": answer.attempt, "concept_deltas": answer.concept_deltas});
            if let Some(completed) = answer.lesson_completed {
                out["site"]["lesson_completed"] = json!(completed);
            }
        }
        // A play run.
        None => out["posted"] = json!(false),
    }
    out["recording"] = json!(recording);
    if let Outcome::Checked { verdicts, .. } = outcome {
        out["verdicts"] = json!(verdicts);
    }
    if let Some(err) = failure {
        out["error"] = json!({"code": err.code, "message": err.message});
    }
    out
}

/// The verdicts in an answer as `ter run` prints them, without colour,
/// for `ter serve --verbose`: one entry per check, each one or more
/// lines.
pub fn verdict_lines(answer: &Value) -> Vec<String> {
    let verdicts: Vec<CheckVerdict> =
        serde_json::from_value(answer["verdicts"].clone()).unwrap_or_default();
    let width = verdicts
        .iter()
        .map(|v| name(v).chars().count())
        .max()
        .unwrap_or(0);
    let req_width = verdicts
        .iter()
        .filter_map(|v| req_column(v).map(str::len))
        .max()
        .unwrap_or(0);
    verdicts
        .iter()
        .map(|v| verdict_line(v, req_width, width, false))
        .collect()
}

/// What the board printed in a checked run, its last `n` lines, for
/// `ter serve --verbose`.
pub fn printed(done: &Done, n: usize) -> Vec<String> {
    match &done.outcome {
        Outcome::Checked { transcript, .. } => serial_tail(transcript, n)
            .lines()
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// The verdicts, one check after another, as `ter run` prints them.
fn print_verdicts(verdicts: &[CheckVerdict]) {
    let width = verdicts
        .iter()
        .map(|v| name(v).chars().count())
        .max()
        .unwrap_or(0);
    let req_width = verdicts
        .iter()
        .filter_map(|v| req_column(v).map(str::len))
        .max()
        .unwrap_or(0);
    let colour = stdout_colour();
    for v in verdicts {
        println!("{}", verdict_line(v, req_width, width, colour));
    }
}

/// A check as the lesson page names it: its title, or its id when the
/// verdict has none.
fn name(v: &CheckVerdict) -> &str {
    if v.title.is_empty() { &v.id } else { &v.title }
}

/// The requirement id to print beside a check, unless its title already
/// starts with it ("R2: beat is 0.8 to 2 s").
fn req_column(v: &CheckVerdict) -> Option<&str> {
    v.req
        .as_deref()
        .filter(|req| !name(v).starts_with(&format!("{req}:")))
}

/// One check's lines: its verdict word, title, and what the run showed in
/// board words, with the title padded to `width`. A check that tests a
/// requirement has its id (padded to `req_width`) after the word, unless
/// the title starts with it, and the requirement after the title, and
/// what the run showed on the next line, under the title. A failed check
/// says what was seen, then what was expected, then the author's hint, if
/// it has one, on a line of its own.
fn verdict_line(v: &CheckVerdict, req_width: usize, width: usize, colour: bool) -> String {
    let word = verdict_word(v.status, colour);
    let said = match v.status {
        CheckStatus::Pass => format!("Seen: {}.", v.observed),
        CheckStatus::Fail => format!("Seen: {}. Expected: {}.", v.observed, v.expected),
        CheckStatus::NotObservable => {
            format!("Expected: {}. {}.", v.expected, capitalised(&v.observed))
        }
    };
    let (mut out, indent) = match &v.req {
        Some(req) => {
            let requirement = v
                .requirement
                .as_deref()
                .map(sentence)
                .filter(|text| text != ".")
                .unwrap_or_default();
            let name = name(v);
            let (line, indent) = match req_column(v) {
                Some(_) => (
                    format!("  {word}  {req:<req_width$}  {name:<width$}  {requirement}"),
                    " ".repeat(2 + 10 + 2 + req_width + 2),
                ),
                None => (
                    format!("  {word}  {name:<width$}  {requirement}"),
                    " ".repeat(14),
                ),
            };
            (format!("{}\n{indent}{said}", line.trim_end()), indent)
        }
        None => (
            format!("  {word}  {:<width$}  {said}", name(v)),
            " ".repeat(14),
        ),
    };
    if let Some(hint) = v.hint.as_deref().filter(|_| v.status == CheckStatus::Fail) {
        out.push_str(&format!("\n{indent}Hint: {hint}"));
    }
    out
}

/// `text` with its first letter in capitals.
fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The verdict word padded to its column: pass in green, FAIL in bold red,
/// not graded in yellow when `colour`. Only the word is coloured and the
/// padding stays outside the escape codes, so the column lines up either way.
fn verdict_word(status: CheckStatus, colour: bool) -> String {
    let (word, sgr) = match status {
        CheckStatus::Pass => ("pass", "32"),
        CheckStatus::Fail => ("FAIL", "1;31"),
        CheckStatus::NotObservable => ("not graded", "33"),
    };
    let pad = " ".repeat(10usize.saturating_sub(word.len()));
    if colour {
        format!("\u{1b}[{sgr}m{word}\u{1b}[0m{pad}")
    } else {
        format!("{word}{pad}")
    }
}

/// The line that says a run could not grade every check, so it cannot
/// complete the exercise, if it could not.
fn partial_line(
    verdicts: &[CheckVerdict],
    sim_allowed: bool,
    point_at_sim: bool,
) -> Option<String> {
    let unseen: Vec<String> = verdicts
        .iter()
        .filter(|v| v.status == CheckStatus::NotObservable)
        .map(|v| name(v).to_string())
        .collect();
    let seen = verdicts.len() - unseen.len();
    let all_passed = verdicts.iter().all(|v| v.status != CheckStatus::Fail);
    if unseen.is_empty() || !all_passed {
        return None;
    }
    let why = hw::graded_only(&unseen, sim_allowed);
    let mut line = if seen == 0 {
        format!("No check can be graded here, so the run is posted as not run: {why}.")
    } else {
        format!(
            "{seen} of {} checks passed here; {why}, so this run can't complete the exercise.",
            verdicts.len()
        )
    };
    if sim_allowed && point_at_sim {
        line.push_str(" To complete it: ter run --sim");
    }
    Some(line)
}

/// The line that says a pass on a board did not complete the lesson, when
/// the site says so: the simulation run completes it, or, for a
/// hardware-only exercise, the lesson page does.
fn board_pass_line(record: &RunRecord, answer: &RunAnswer, sim_allowed: bool) -> Option<String> {
    let on = match record.venue.as_deref() {
        Some("local") => "your board",
        Some("bench") => "the bench",
        _ => return None,
    };
    if record.check_status != "passed" || answer.lesson_completed != Some(false) {
        None
    } else if sim_allowed {
        Some(format!(
            "Passed on {on}. Run `ter run --sim` to complete the lesson."
        ))
    } else {
        Some(format!(
            "Passed on {on}, but some checks are graded only with a telemetry board. \
             Mark the lesson complete on the lesson page to continue."
        ))
    }
}

/// The line that says a passing run completed the lesson, when the site
/// says it did.
fn completed_line(record: &RunRecord, answer: &RunAnswer) -> Option<&'static str> {
    (record.build_status == "passed"
        && record.check_status == "passed"
        && answer.lesson_completed == Some(true))
    .then_some("The exercise is complete: TER Learn marked its lesson complete.")
}

/// The last `n` lines of what the board printed.
fn serial_tail(transcript: &str, n: usize) -> String {
    let lines: Vec<&str> = transcript.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn print_text(done: &Done) {
    let Done {
        record,
        site: answer,
        outcome,
        built_in,
        ran_in,
        local,
        sim_allowed,
        fallback,
        ..
    } = done;
    let (local, sim_allowed) = (*local, *sim_allowed);
    let board_pass = answer
        .as_ref()
        .and_then(|answer| board_pass_line(record, answer, sim_allowed));
    if record.build_status == "passed" {
        print!("Built in {:.1} s.", built_in.as_secs_f64());
        if let Some((t, venue)) = *ran_in {
            print!(" Ran {venue} in {:.1} s.", t.as_secs_f64());
        }
        println!();
    } else {
        println!("Build failed.");
    }
    match outcome {
        Outcome::Built => match fallback {
            Some(missing) => println!("{}", missing.line()),
            None => println!("Not checked: --no-check builds only."),
        },
        Outcome::NoCheck => println!("{NO_CHECK_NOTE}"),
        Outcome::Checked {
            verdicts,
            transcript,
        } => {
            if local && !transcript.trim().is_empty() {
                println!("The board printed:");
                for line in serial_tail(transcript, 20).lines() {
                    println!("  | {line}");
                }
            }
            print_verdicts(verdicts);
            // A board's run that could not see every check says so, and
            // what completes the exercise unless the board-pass line will.
            // A simulation that did not judge every check says so in its
            // error instead.
            if record.mode != "simulation"
                && let Some(line) = partial_line(verdicts, sim_allowed, board_pass.is_none())
            {
                println!("{line}");
            }
        }
        Outcome::Infra { .. } | Outcome::BuildFailed { .. } => {}
    }
    let Some(answer) = answer else {
        println!("Play run: nothing was posted.");
        return;
    };
    println!("Posted attempt {} to TER Learn.", answer.attempt);
    for d in &answer.concept_deltas {
        println!(
            "  {:<24} {:.2} -> {:.2}",
            d.label.as_deref().unwrap_or(&d.concept),
            d.before,
            d.after
        );
    }
    if let Some(line) = completed_line(record, answer) {
        println!("{line}");
    }
    if let Some(line) = board_pass {
        println!("{line}");
    }
    if record.build_status == "failed" || record.check_status == "failed" {
        println!("Stuck? `ter hint` gives a hint for this run.");
    }
}

/// `dir`, or the exercise folder the current directory is in.
pub fn exercise_dir(dir: Option<PathBuf>) -> Result<PathBuf, CliError> {
    let start = match dir {
        Some(d) => d,
        None => std::env::current_dir()
            .map_err(|e| CliError::new("io_error", format!("No current directory: {e}")))?,
    };
    ter_sdk::project::enclosing_exercise(&start).ok_or_else(|| {
        CliError::new(
            "not_an_exercise",
            format!(
                "{} is not in an exercise folder. Fetch one with `ter ex fetch <id>` and run this in it.",
                start.display()
            ),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ter_telemetry::sim86::FailureKind;

    fn unavailable() -> CliError {
        CliError::new("venue_unavailable", "not set up")
    }

    #[test]
    fn a_run_tries_the_other_simulator_only_when_it_may_fall_back() {
        assert_eq!(order("simulation", "wokwi", true), ["wokwi", "sim86"]);
        assert_eq!(order("simulation", "sim86", true), ["sim86", "wokwi"]);
        assert_eq!(order("simulation", "wokwi", false), ["wokwi"]);
        // A bench is someone else's board: never tried unasked.
        assert_eq!(order("hardware", "local", true), ["local"]);
        assert_eq!(order("hardware", "bench", true), ["bench"]);
    }

    #[test]
    fn the_first_checker_that_is_ready_is_used_and_no_other_is_tried() {
        let mut tried = vec![];
        let picked = pick(
            &["wokwi", "sim86"],
            true,
            |v| {
                tried.push(v);
                Ok(v)
            },
            |_| Some(Missing::WokwiToken),
        );
        assert_eq!(picked.unwrap(), Picked::Checker("wokwi", "wokwi"));
        assert_eq!(tried, ["wokwi"]);
    }

    #[test]
    fn a_checker_not_set_up_passes_to_the_next_one() {
        let picked = pick(
            &["wokwi", "sim86"],
            true,
            |v| {
                if v == "wokwi" {
                    Err(unavailable())
                } else {
                    Ok(v)
                }
            },
            |v| (v == "wokwi").then_some(Missing::WokwiToken),
        );
        assert_eq!(picked.unwrap(), Picked::Checker("sim86", "sim86"));
    }

    #[test]
    fn with_no_checker_set_up_the_run_builds_only_naming_the_first() {
        let picked = pick::<()>(
            &["wokwi", "sim86"],
            true,
            |_| Err(unavailable()),
            |v| {
                Some(if v == "wokwi" {
                    Missing::WokwiToken
                } else {
                    Missing::Sim86
                })
            },
        );
        assert_eq!(picked.unwrap(), Picked::BuildOnly(Missing::WokwiToken));
        let picked = pick::<()>(
            &["local"],
            true,
            |_| Err(unavailable()),
            |_| Some(Missing::Board),
        );
        assert_eq!(picked.unwrap(), Picked::BuildOnly(Missing::Board));
    }

    #[test]
    fn a_named_checker_not_set_up_keeps_its_error() {
        let err = pick::<()>(
            &["sim86"],
            false,
            |_| Err(CliError::new("venue_unavailable", "No sim86 key")),
            |_| Some(Missing::Sim86Key),
        )
        .unwrap_err();
        assert_eq!(
            (err.code.as_str(), err.message.as_str()),
            ("venue_unavailable", "No sim86 key")
        );
    }

    #[test]
    fn a_checker_that_is_set_up_and_fails_stops_the_run() {
        // Set up, and the venue says no (several boards, a key refused).
        let err = pick::<()>(&["local"], true, |_| Err(unavailable()), |_| None).unwrap_err();
        assert_eq!(err.code, "venue_unavailable");
        // Not a matter of setup at all, though something is missing too.
        let err = pick::<()>(
            &["wokwi", "sim86"],
            true,
            |_| Err(CliError::new("not_observable", "no circuit")),
            |_| Some(Missing::WokwiToken),
        )
        .unwrap_err();
        assert_eq!(err.code, "not_observable");
    }

    #[test]
    fn another_checker_that_cannot_run_the_exercise_is_passed_over() {
        let picked = pick::<()>(
            &["wokwi", "sim86"],
            true,
            |v| {
                Err(if v == "wokwi" {
                    unavailable()
                } else {
                    CliError::new("not_observable", "no sim86 board")
                })
            },
            |v| (v == "wokwi").then_some(Missing::WokwiToken),
        );
        assert_eq!(picked.unwrap(), Picked::BuildOnly(Missing::WokwiToken));
    }

    #[test]
    fn what_wokwi_and_sim86_miss() {
        assert_eq!(wokwi_missing(false, false), Some(Missing::WokwiCli));
        assert_eq!(wokwi_missing(true, false), Some(Missing::WokwiToken));
        assert_eq!(wokwi_missing(true, true), None);
        assert_eq!(
            sim86_missing(false, Some(FailureKind::NoKey)),
            Some(Missing::Sim86Key)
        );
        assert_eq!(
            sim86_missing(false, Some(FailureKind::Missing)),
            Some(Missing::Sim86)
        );
        assert_eq!(sim86_missing(true, None), Some(Missing::Espflash));
        assert_eq!(sim86_missing(false, None), None);
        // Set up, and refused: the run's error, not a build.
        for kind in [
            FailureKind::Auth,
            FailureKind::Credits,
            FailureKind::Old,
            FailureKind::Busy,
        ] {
            assert_eq!(sim86_missing(false, Some(kind)), None, "{kind:?}");
        }
    }

    #[test]
    fn a_build_only_run_says_what_is_missing_in_one_line() {
        assert_eq!(
            Missing::WokwiToken.line(),
            "No checker set up (no Wokwi token), so this run only builds. `ter install wokwi-cli` sets up Wokwi."
        );
        for m in [
            Missing::WokwiCli,
            Missing::WokwiToken,
            Missing::Sim86,
            Missing::Sim86Key,
            Missing::Espflash,
            Missing::Board,
            Missing::Uf2Drive,
        ] {
            let line = m.line();
            assert!(!line.contains('\n') && !line.contains('\u{2014}'), "{line}");
            assert_eq!(m.json()["reason"], m.reason());
            assert_eq!(m.json()["message"], line);
            assert_eq!(m.json()["setup"].as_str(), m.setup());
        }
    }

    #[test]
    fn a_run_that_falls_back_is_posted_as_a_no_check_run() {
        let ter = TerToml {
            exercise: "gpio-x".into(),
            course: "c".into(),
            target: "xiao-esp32c3-nostd".into(),
            modes: vec!["simulation".into()],
            mode: "simulation".into(),
            venue: None,
            fetched_sha256: String::new(),
            pins: Default::default(),
            dev: false,
        };
        let record = |plan: &Plan| {
            assemble(
                RunContext {
                    ter: &ter,
                    mode: "simulation",
                    venue: posted_venue(plan, "wokwi"),
                    elf_sha256: Some("ab".into()),
                    duration_ms: 1200,
                    hints_used: 0,
                    cli_version: "0.1.14",
                },
                &Outcome::Built,
            )
        };
        let no_check = record(&Plan::BuildOnly(None));
        let fell_back = record(&Plan::BuildOnly(Some(Missing::WokwiToken)));
        assert_eq!(fell_back, no_check);
        assert_eq!(fell_back.venue, None);
        assert_eq!(
            (
                fell_back.build_status.as_str(),
                fell_back.check_status.as_str()
            ),
            ("passed", "not_run")
        );
    }

    #[test]
    fn a_long_wait_ticks_until_it_ends_and_never_after() {
        let ticks = std::sync::Mutex::new(vec![]);
        let out = with_ticks(
            Some(Duration::from_millis(40)),
            |so_far| ticks.lock().unwrap().push(so_far),
            || {
                std::thread::sleep(Duration::from_millis(150));
                7
            },
        );
        assert_eq!(out, 7);
        let ticks = ticks.into_inner().unwrap();
        assert!((2..=4).contains(&ticks.len()), "{ticks:?}");
        assert!(ticks.windows(2).all(|w| w[0] < w[1]), "{ticks:?}");
        let none = std::sync::Mutex::new(0);
        with_ticks(None, |_| *none.lock().unwrap() += 1, || ());
        assert_eq!(*none.lock().unwrap(), 0);
    }

    #[test]
    fn a_wokwi_run_says_why_it_takes_longer_than_its_simulated_time() {
        let line = wokwi_start_line(5500, wokwi_budget(5500));
        assert!(
            line.starts_with("Running 5500 ms of simulated time in Wokwi."),
            "{line}"
        );
        assert!(line.contains("over the network"), "{line}");
        assert!(line.ends_with("(ter stops it after 230 s)."), "{line}");
    }

    #[test]
    fn cargos_errors_are_its_diagnostics_without_the_progress() {
        let log = "   Compiling esp-hal v1.0.0\n   Compiling exercise v0.1.0 (/c/e)\n\
                   error[E0425]: cannot find value `led` in this scope\n --> src/main.rs:2:13\n\
                   \n   Compiling never-mind v0.1.0\nerror: could not compile `exercise`\n";
        assert_eq!(
            cargo_errors(log),
            "error[E0425]: cannot find value `led` in this scope\n --> src/main.rs:2:13\n\n\
             error: could not compile `exercise`"
        );
        assert_eq!(cargo_errors("linker said no\n"), "linker said no");
    }

    #[test]
    fn what_the_venue_said_ends_before_the_run_is_called_not_run() {
        let said = |output: &str| {
            failure(
                &Outcome::Infra {
                    failure: Infra::VenueUnavailable,
                    output: output.into(),
                },
                Path::new("build.log"),
                Path::new("runs/3"),
            )
            .unwrap()
            .message
        };
        assert_eq!(
            said("this program may not set one up\nthe tool's output"),
            "this program may not set one up. The run was posted as not run; \
             it does not count against you. Details in runs/3."
        );
        assert!(
            said("Is it a RP2040's drive?\n").starts_with("Is it a RP2040's drive? The run"),
            "a question keeps its mark"
        );
        assert!(said("").starts_with("The venue failed. The run"));
    }

    #[test]
    fn a_simulation_that_did_not_judge_every_check_says_which_to_run_again() {
        use CheckStatus::{NotObservable, Pass};
        let v = |id: &str, title: &str, status| CheckVerdict {
            id: id.into(),
            title: title.into(),
            req: None,
            requirement: None,
            status,
            expected: String::new(),
            observed: String::new(),
            expected_raw: String::new(),
            observed_raw: String::new(),
            hint: None,
            boards: Vec::new(),
        };
        let outcome = Outcome::Checked {
            verdicts: vec![
                v("boot", "Boot", Pass),
                v("rate", "Heartbeat rate", NotObservable),
                v("width", "Flash width", NotObservable),
            ],
            transcript: String::new(),
        };
        let record = |mode: &str, check: &str| RunRecord {
            mode: mode.into(),
            check_status: check.into(),
            ..RunRecord::default()
        };
        let err = not_judged(&record("simulation", "not_run"), &outcome, true).unwrap();
        assert_eq!(err.code, "not_judged");
        assert_eq!(
            err.message,
            "2 of 3 checks were not judged: Heartbeat rate, Flash width. Nothing failed, \
             but a run passes only when every check is judged. This run was posted as not \
             run: it does not complete the lesson, and it does not count against you. \
             Run checks again."
        );
        assert!(
            not_judged(&record("simulation", "not_run"), &outcome, false)
                .unwrap()
                .message
                .contains("Nothing was posted. Run checks again.")
        );
        // A board's partial pass has its own lines.
        assert!(not_judged(&record("hardware", "passed"), &outcome, true).is_none());
    }

    #[test]
    fn a_pass_on_a_board_that_did_not_complete_the_lesson_points_at_sim() {
        let record = |venue: &str, check: &str| RunRecord {
            venue: Some(venue.into()),
            check_status: check.into(),
            ..RunRecord::default()
        };
        let answer = |completed| RunAnswer {
            name: "r1".into(),
            attempt: 1,
            concept_deltas: vec![],
            lesson_completed: completed,
        };
        let board = record("local", "passed");
        assert_eq!(
            board_pass_line(&board, &answer(Some(false)), true).unwrap(),
            "Passed on your board. Run `ter run --sim` to complete the lesson."
        );
        assert_eq!(
            board_pass_line(&record("bench", "passed"), &answer(Some(false)), true).unwrap(),
            "Passed on the bench. Run `ter run --sim` to complete the lesson."
        );
        assert_eq!(board_pass_line(&board, &answer(Some(true)), true), None);
        assert_eq!(board_pass_line(&board, &answer(None), true), None);
        assert_eq!(
            board_pass_line(&board, &answer(Some(false)), false).unwrap(),
            "Passed on your board, but some checks are graded only with a telemetry board. \
             Mark the lesson complete on the lesson page to continue."
        );
        assert_eq!(board_pass_line(&board, &answer(Some(true)), false), None);
        let failed = record("local", "failed");
        assert_eq!(board_pass_line(&failed, &answer(Some(false)), true), None);
        let sim = record("wokwi", "passed");
        assert_eq!(board_pass_line(&sim, &answer(Some(false)), true), None);
    }

    #[test]
    fn a_pass_says_it_completed_the_lesson_only_when_the_site_says_so() {
        let record = |check: &str| RunRecord {
            build_status: "passed".into(),
            check_status: check.into(),
            ..RunRecord::default()
        };
        let answer = |completed| RunAnswer {
            name: "r1".into(),
            attempt: 2,
            concept_deltas: vec![],
            lesson_completed: completed,
        };
        assert_eq!(
            completed_line(&record("passed"), &answer(Some(true))),
            Some("The exercise is complete: TER Learn marked its lesson complete.")
        );
        assert_eq!(
            completed_line(&record("passed"), &answer(Some(false))),
            None
        );
        assert_eq!(completed_line(&record("passed"), &answer(None)), None);
        // A lesson completed before, and a run that failed now.
        assert_eq!(completed_line(&record("failed"), &answer(Some(true))), None);
    }

    #[test]
    fn a_partial_pass_says_it_cannot_complete_the_exercise() {
        let v = |id: &str, status| CheckVerdict {
            id: id.into(),
            title: id.into(),
            req: None,
            requirement: None,
            status,
            expected: String::new(),
            observed: String::new(),
            expected_raw: String::new(),
            observed_raw: String::new(),
            hint: None,
            boards: Vec::new(),
        };
        use CheckStatus::{Fail, NotObservable, Pass};
        let some = [
            v("banner", Pass),
            v("blink", NotObservable),
            v("rate", NotObservable),
        ];
        assert_eq!(
            partial_line(&some, true, true).unwrap(),
            "1 of 3 checks passed here; blink, rate are graded only in simulation, \
             so this run can't complete the exercise. To complete it: ter run --sim"
        );
        assert_eq!(
            partial_line(&some, true, false).unwrap(),
            "1 of 3 checks passed here; blink, rate are graded only in simulation, \
             so this run can't complete the exercise."
        );
        assert_eq!(
            partial_line(&some, false, true).unwrap(),
            "1 of 3 checks passed here; blink, rate are graded only with a telemetry board, \
             which ter does not support yet, so this run can't complete the exercise."
        );
        let none = [v("blink", NotObservable)];
        assert_eq!(
            partial_line(&none, true, true).unwrap(),
            "No check can be graded here, so the run is posted as not run: \
             blink is graded only in simulation. To complete it: ter run --sim"
        );
        assert_eq!(partial_line(&[v("a", Pass)], true, true), None);
        assert_eq!(
            partial_line(&[v("a", Fail), v("b", NotObservable)], true, true),
            None
        );
    }

    #[test]
    fn each_mode_has_its_venue() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        assert_eq!(venue_for("simulation", None, dir).unwrap(), "wokwi");
        assert_eq!(venue_for("hardware", None, dir).unwrap(), "local");
        assert_eq!(
            venue_for("simulation", Some("wokwi"), dir).unwrap(),
            "wokwi"
        );
        assert_eq!(
            venue_for("simulation", Some("sim86"), dir).unwrap(),
            "sim86"
        );
        let err = venue_for("simulation", Some("renode"), dir).unwrap_err();
        assert_eq!(err.code, "venue_unavailable");
        assert!(err.message.contains("wokwi, sim86"), "{}", err.message);
        assert!(venue_for("hardware", Some("wokwi"), dir).is_err());
        assert!(venue_for("hardware", Some("sim86"), dir).is_err());

        // A sim86 board and no Wokwi circuit: sim86 is what `--sim` runs.
        std::fs::create_dir_all(dir.join("sim86")).unwrap();
        std::fs::write(dir.join("sim86/board.json"), "{}").unwrap();
        std::fs::write(dir.join("sim86/pins.json"), "{}").unwrap();
        assert_eq!(venue_for("simulation", None, dir).unwrap(), "sim86");
        assert_eq!(sim_budget(dir, 1000), Sim86::budget(1000));
        // With a Wokwi circuit too, Wokwi stays the default.
        std::fs::write(dir.join("diagram.json"), "{}").unwrap();
        assert_eq!(venue_for("simulation", None, dir).unwrap(), "wokwi");
        assert_eq!(sim_budget(dir, 1000), wokwi_budget(1000));
    }

    #[test]
    fn verdict_words_line_up_with_or_without_colour() {
        let v = |id: &str, status| CheckVerdict {
            id: id.into(),
            title: id.into(),
            req: None,
            requirement: None,
            status,
            expected: "led on the whole time, in the first 1 s".into(),
            observed: "led was still off at 0.5 s".into(),
            expected_raw: "high".into(),
            observed_raw: "low".into(),
            hint: None,
            boards: Vec::new(),
        };
        for (status, word, said) in [
            (
                CheckStatus::Pass,
                "pass",
                "Seen: led was still off at 0.5 s.",
            ),
            (
                CheckStatus::Fail,
                "FAIL",
                "Seen: led was still off at 0.5 s. Expected: led on the whole time, in the first 1 s.",
            ),
            (
                CheckStatus::NotObservable,
                "not graded",
                "Expected: led on the whole time, in the first 1 s. Led was still off at 0.5 s.",
            ),
        ] {
            let check = v("led_on", status);
            let plain = verdict_line(&check, 0, 9, false);
            assert_eq!(plain, format!("  {word:<10}  {:<9}  {said}", "led_on"));
            assert!(!plain.contains('\u{1b}'), "{plain}");
            let coloured = verdict_line(&check, 0, 9, true);
            assert!(coloured.contains('\u{1b}'), "{coloured}");
            assert_eq!(ter_telemetry::strip_ansi(&coloured), plain);
            let word_cell = verdict_word(status, true);
            assert_eq!(
                ter_telemetry::strip_ansi(&word_cell).chars().count(),
                verdict_word(status, false).chars().count()
            );
        }
        assert_eq!(
            verdict_word(CheckStatus::Pass, true),
            "\u{1b}[32mpass\u{1b}[0m      "
        );
        assert_eq!(
            verdict_word(CheckStatus::Fail, true),
            "\u{1b}[1;31mFAIL\u{1b}[0m      "
        );
        assert_eq!(
            verdict_word(CheckStatus::NotObservable, true),
            "\u{1b}[33mnot graded\u{1b}[0m"
        );
    }

    #[test]
    fn a_title_that_names_its_requirement_is_not_given_the_id_twice() {
        let v = CheckVerdict {
            id: "r2-beat-is-0-8-to-2-s".into(),
            title: "R2: beat is 0.8 to 2 s".into(),
            ..reads_high(CheckStatus::Fail, None)
        };
        assert_eq!(
            verdict_line(&v, 3, 22, false),
            "  FAIL        R2: beat is 0.8 to 2 s  Turning the dial to the top raises the reading.\n\
             \x20             Seen: the program printed \"1650 mV\" at 3.61 s. \
             Expected: prints 2900 to 3300 mV, from 3.5 to 5 s."
        );
    }

    fn reads_high(status: CheckStatus, hint: Option<&str>) -> CheckVerdict {
        CheckVerdict {
            id: "reads-high".into(),
            title: "Reads high".into(),
            req: Some("R2".into()),
            requirement: Some("Turning the dial to the top raises the reading.".into()),
            status,
            expected: "prints 2900 to 3300 mV, from 3.5 to 5 s".into(),
            observed: "the program printed \"1650 mV\" at 3.61 s".into(),
            expected_raw: "2900..3300 mV between 3500 and 5000 ms".into(),
            observed_raw: "1650 mV at 3612 ms".into(),
            hint: hint.map(String::from),
            boards: Vec::new(),
        }
    }

    #[test]
    fn a_check_that_tests_a_requirement_says_which() {
        let v = reads_high(CheckStatus::Fail, None);
        assert_eq!(
            verdict_line(&v, 3, 10, false),
            "  FAIL        R2   Reads high  Turning the dial to the top raises the reading.\n\
             \x20                  Seen: the program printed \"1650 mV\" at 3.61 s. \
             Expected: prints 2900 to 3300 mV, from 3.5 to 5 s."
        );
        let coloured = verdict_line(&v, 3, 10, true);
        assert_eq!(
            ter_telemetry::strip_ansi(&coloured),
            verdict_line(&v, 3, 10, false)
        );
        let err = failure(
            &Outcome::Checked {
                verdicts: vec![v],
                transcript: String::new(),
            },
            Path::new("log"),
            Path::new("rec"),
        )
        .unwrap();
        assert!(
            err.message.starts_with(
                "Check \"Reads high\" (R2) failed. Seen: the program printed \"1650 mV\" at 3.61 s. \
                 Expected: prints 2900 to 3300 mV"
            ),
            "{}",
            err.message
        );
    }

    #[test]
    fn a_failed_check_with_a_hint_prints_it_under_the_check() {
        let hint = "Read the ADC after the dial moves, not once before the loop.";
        let failed = verdict_line(&reads_high(CheckStatus::Fail, Some(hint)), 3, 10, false);
        let lines: Vec<&str> = failed.lines().collect();
        assert_eq!(lines.len(), 3, "{failed}");
        assert_eq!(lines[2], format!("{}Hint: {hint}", " ".repeat(19)));
        assert!(lines[1].starts_with(&" ".repeat(19)), "{failed}");
        // A passed check never shows a hint, even if the verdict had one.
        let passed = verdict_line(&reads_high(CheckStatus::Pass, Some(hint)), 3, 10, false);
        assert!(!passed.contains("Hint"), "{passed}");
        // Without a requirement the hint sits under the id.
        let bare = CheckVerdict {
            req: None,
            requirement: None,
            ..reads_high(CheckStatus::Fail, Some(hint))
        };
        let line = verdict_line(&bare, 0, 10, false);
        assert_eq!(
            line.lines().nth(1),
            Some(format!("{}Hint: {hint}", " ".repeat(14)).as_str())
        );
    }
}
