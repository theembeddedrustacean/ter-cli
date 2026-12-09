//! `ter serve`: the lesson page's editor runs exercises through this
//! machine's ter.
//!
//! A `/run` is `ter run` on the exercise's folder (fetched first if it is
//! not on this machine), with the learner's `src/` files from the page
//! written into it first, posted with this machine's token. The answer is
//! what `ter run --json` prints: the run as posted, `name`, `site`. A
//! failed build or check is still a posted run, so it answers 200; only a
//! run that was not posted is an error status.
//!
//! A hardware run may name its venue: `local` (this machine's board) or
//! `bench` (a shared bench this account connected to with `ter connect`,
//! the newest unless the page names one). A bench run goes through the
//! same bench client as `ter run --hw --venue bench`, and waits a little
//! while someone else is driving before answering `bench_busy`.
//!
//! A simulation may name its simulator the same way (`wokwi`, `sim86`):
//! that run goes there or is refused before the build, never to another
//! simulator. `/health` lists the simulators and whether this machine is
//! set up for each.
//!
//! A run on sim86 may be asked for live (`"live"` in `/run`): the answer
//! then names a live run ([`crate::live`]) instead of carrying a posted
//! one, and the page follows it on `/live/<id>/events`. A failed build,
//! or a run sim86 did not start, answers as any `/run` does. There is one
//! live run at a time: any new `/run` stops the one before. A live run
//! that names no mode is a simulation whenever the exercise's `modes`
//! allow one, on sim86 when the folder has its board, whatever the
//! folder's `mode` and `venue` say (a folder fetched by an older ter may
//! say "hardware").
//!
//! A page Run that would replace code edited in the folder since ter last
//! wrote it backs that code up first, in `.ter/backup/<UTC stamp>/`, and
//! the answer says where (`backup`). `/code` answers the folder's code and
//! whether it was edited there ([`pagesync`]).
//!
//! One run at a time: a second request waits for the first, since both
//! would build in the same course cache. A live run holds that turn only
//! until its board runs.
//!
//! The page asks `/code` as it opens an exercise, and that starts a head
//! start on its first Run: the exercise is fetched if it is not on this
//! machine, then built, unless its course built it last. One at a time: a
//! page opening another exercise stops the one going (its build at once)
//! and starts after it. It never writes over a folder that is there, never
//! installs anything (a build that needs a toolchain or a target installed
//! first is left to the run, which says so), and says nothing when it
//! fails: the run then builds and reports as it would have. A run of that
//! exercise waits for what is left of it and then builds what changed;
//! a run of another stops it first. While a run is going, none starts.
//!
//! A run the page no longer wants is not built: when its `/run` is
//! dropped (the page's Stop aborts the request; the server drops a
//! request whose connection closes) or a newer `/run` comes in, cargo and
//! everything it started are stopped, no sim86 run is started for it, and
//! the turn goes to the next run at once. A run past its build goes on as
//! before, except that a live run is stopped as soon as it starts.
//!
//! Each run says its steps on stderr in a line each: the exercise and its
//! folder, the build's result and time (with cargo's errors when it
//! failed), the start of a live run and how it ended, what was posted.
//! With `--verbose`, also the files the page wrote, the cargo command and
//! cargo's own output as it comes, the start on the venue, what the board
//! prints as it runs (not its pin changes), and the verdicts.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use ter_check::CheckFile;
use ter_remote::serve::{
    EdgesQuery, LiveCommand, LiveControl, LiveEvents, ModelEvents, RunAction, RunFuture,
    RunRequest, ServeError, Service, editable, no_live, origin_of,
};
use ter_sdk::project::{Layout, TerToml};
use ter_telemetry::sim86::Sim86;

use crate::build::Abort;
use crate::config::Config;
use crate::exercises;
use crate::live::{self, Live, Started};
use crate::output::{CliError, print_error};
use crate::pagesync;
use crate::remote;
use crate::run::{self, CHECK_YAML, RunArgs};
use crate::session::Session;
use crate::share;

/// How long a build may take: the first build of a course compiles the HAL
/// (and, for ESP-IDF, the IDF) from nothing.
pub const BUILD_ALLOWANCE: Duration = Duration::from_secs(600);
/// A board's flash, on top of its capture.
const FLASH_ALLOWANCE: Duration = Duration::from_secs(180);
/// How long a page's bench run waits while someone else drives the bench.
pub const BENCH_QUEUE: Duration = Duration::from_secs(30);
/// A bench run's trip to the owner's machine and back, on top of the
/// flash and the capture.
const BENCH_ALLOWANCE: Duration = Duration::from_secs(60);
/// The places a page's run can go, as `/health` lists them.
pub const VENUES: [&str; 3] = ["simulation", "local", "bench"];

/// How long `/health` reuses what it found about the simulators: finding
/// out starts sim86's Python.
const SIMULATORS_FOR: Duration = Duration::from_secs(20);

struct Inner {
    /// Held for the whole of a run, past a timeout answer too.
    turn: Arc<tokio::sync::Mutex<()>>,
    /// The simulators as `/health` last listed them, and when.
    simulators: std::sync::Mutex<Option<(std::time::Instant, Value)>>,
    /// The live run, going or over, until the next one.
    live: std::sync::Mutex<Option<Arc<Live>>>,
    /// Stops the newest run's build, should another come in.
    newest: std::sync::Mutex<Option<Abort>>,
    /// The head start on the exercise the page opened last, and the runs
    /// going.
    ahead: std::sync::Mutex<Ahead>,
    /// `--verbose`: say every step of a run, cargo's output and the
    /// program's as they come.
    verbose: bool,
}

impl Inner {
    fn live(&self, id: &str) -> Option<Arc<Live>> {
        self.live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .filter(|live| live.id == id)
    }
}

/// One simulator as `/health` lists it: `ready` when this machine has what
/// a run on it needs, else why not, in words for the learner.
fn simulator(name: &str, setup: Result<(), CliError>) -> Value {
    match setup {
        Ok(()) => json!({"name": name, "ready": true}),
        Err(e) => json!({"name": name, "ready": false, "reason": e.message}),
    }
}

/// Every simulator a page can name, in the order of [`run::SIM_VENUES`]:
/// Wokwi, the default, first.
fn simulators() -> Value {
    Value::Array(
        run::SIM_VENUES
            .iter()
            .map(|name| {
                let setup = match *name {
                    "sim86" => crate::sim86::setup(),
                    _ => crate::sim::setup().map(|_| ()),
                };
                simulator(name, setup)
            })
            .collect(),
    )
}

pub struct Serve(Arc<Inner>);

/// A run that was not posted, as `ter serve` answers it.
struct ServeFailure(ServeError);

impl From<CliError> for ServeFailure {
    fn from(e: CliError) -> Self {
        ServeFailure(ServeError::new(&e.code, e.message))
    }
}

impl Service for Serve {
    fn health(&self) -> Value {
        let posts = Session::open().is_ok_and(|s| s.token_source != "none");
        let simulators = {
            let mut kept = self.0.simulators.lock().unwrap_or_else(|e| e.into_inner());
            match kept.as_ref() {
                Some((at, list)) if at.elapsed() < SIMULATORS_FOR => list.clone(),
                _ => {
                    let list = simulators();
                    *kept = Some((std::time::Instant::now(), list.clone()));
                    list
                }
            }
        };
        json!({"version": env!("CARGO_PKG_VERSION"), "posts_to_site": posts,
               "venues": VENUES, "simulators": simulators, "live": true, "live_model": 1, "live_edges": 1,
               "run_actions": RunAction::ALL})
    }

    fn live_model(&self, id: &str, last_event_id: Option<u64>) -> Option<ModelEvents> {
        self.0
            .live(id)
            .and_then(|live| live.model_listen(last_event_id))
    }

    fn live_command(&self, id: &str, command: LiveCommand) -> Result<Value, ServeError> {
        let live = self.0.live(id).ok_or_else(|| no_live(id))?;
        live.command(command)
            .map_err(|e| ServeError::new(&e.code, e.message))
    }

    fn live_edges(&self, id: &str, query: EdgesQuery) -> Result<Value, ServeError> {
        let live = self.0.live(id).ok_or_else(|| no_live(id))?;
        live.edges(&query)
            .map_err(|e| ServeError::new(&e.code, e.message))
    }

    fn live_current(&self) -> Value {
        let live = self
            .0
            .live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match live.filter(|live| live.readable()) {
            Some(live) => live.current(),
            None => json!({"live": null, "status": null, "epoch": null, "ends_at": null,
                           "exercise": null}),
        }
    }

    fn live_events(&self, id: &str) -> Option<LiveEvents> {
        self.0.live(id).and_then(|live| live.listen())
    }

    fn live_extend(&self, id: &str, add_s: u64) -> Result<Value, ServeError> {
        let live = self.0.live(id).ok_or_else(|| no_live(id))?;
        let ends_at = live
            .extend(add_s)
            .map_err(|e| ServeError::new(&e.code, e.message))?;
        Ok(json!({"ends_at": ends_at}))
    }

    fn live_stop(&self, id: &str) -> Result<Value, ServeError> {
        let live = self.0.live(id).ok_or_else(|| no_live(id))?;
        live.stop("user-stop");
        Ok(json!({"ok": true}))
    }

    fn live_view(&self, id: &str) -> Result<String, ServeError> {
        let live = self.0.live(id).ok_or_else(|| no_live(id))?;
        live.view().map_err(|e| ServeError::new(&e.code, e.message))
    }

    fn live_control(&self, id: &str, control: LiveControl) -> RunFuture {
        let live = self.0.live(id).ok_or_else(|| no_live(id));
        Box::pin(async move {
            live?
                .control(control)
                .await
                .map_err(|e| ServeError::new(&e.code, e.message))
        })
    }

    fn code(&self, exercise_id: String, user: Option<String>) -> RunFuture {
        let inner = self.0.clone();
        Box::pin(async move {
            let answer = code(exercise_id.clone(), user)
                .await
                .map_err(|e| ServeError::new(&e.code, e.message))?;
            start_prebuild(&inner, &exercise_id);
            Ok(answer)
        })
    }

    fn run(&self, request: RunRequest) -> RunFuture {
        let inner = self.0.clone();
        let abort = Abort::default();
        // A newer run replaces one still waiting or building.
        if let Some(before) = inner
            .newest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(abort.clone())
        {
            before.abort();
        }
        Box::pin(async move {
            // The server drops this future when the page drops the request.
            let mut dropped = AbortOnDrop(Some(abort.clone()));
            let answer = handle(inner, request, abort).await.map_err(|f| f.0);
            dropped.0 = None;
            answer
        })
    }
}

/// Refuse a page signed in as `page_user` when ter here is paired with
/// another account, as `wrong_account`.
async fn same_account(session: &Session, page_user: Option<&str>) -> Result<(), CliError> {
    let user = session
        .client
        .ping()
        .await
        .map_err(|e| session.forget_dead_token(e.into()))?
        .user
        .clone();
    if let Some(page_user) = page_user
        && page_user != user
    {
        return Err(CliError::new(
            "wrong_account",
            format!(
                "ter on this machine is paired with {user}, and the page is signed in as {page_user}. Sign in to the site as {user}, or pair ter with your own account (`ter login`)."
            ),
        ));
    }
    Ok(())
}

/// `/code`: the code in the folder `exercise_id` was fetched to, for the
/// page of the account ter is paired with. Nothing is fetched or written.
async fn code(exercise_id: String, user: Option<String>) -> Result<Value, CliError> {
    let session = Session::open()?;
    same_account(&session, user.as_deref()).await?;
    let dir = exercises::fetched_dir(&exercise_id)?;
    Ok(pagesync::code_answer(dir.as_deref()))
}

/// Stops a run's build if its request goes before the run is over.
struct AbortOnDrop(Option<Abort>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(abort) = &self.0 {
            abort.abort();
        }
    }
}

/// How long a new run waits for the live run before it to stop.
const REPLACE_PATIENCE: Duration = Duration::from_secs(20);
/// What starting a live run adds to a build: the upload to sim86 and the
/// wait for a free simulator.
const LIVE_START_ALLOWANCE: Duration = Duration::from_secs(480);

async fn handle(
    inner: Arc<Inner>,
    request: RunRequest,
    abort: Abort,
) -> Result<Value, ServeFailure> {
    let turn = inner.turn.clone().lock_owned().await;
    if abort.aborted() {
        return Err(run::replaced().into());
    }
    // One live run at a time, and none left running under another run.
    // Taken with the turn, so two runs asked for at once cannot both find
    // none to stop.
    let before = inner.live.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // One over that still plays out its end is shown to its end at once.
    if let Some(before) = before {
        before.stop("replaced");
        let _ = tokio::time::timeout(REPLACE_PATIENCE, before.over()).await;
    }
    let session = Session::open()?;
    same_account(&session, request.user.as_deref()).await?;
    // What is left of the head start on this exercise, or none on another.
    let going = prebuild_over(&inner, &request.exercise_id, &abort).await?;

    let dir = match exercises::fetched_dir(&request.exercise_id)? {
        Some(dir) => {
            let refreshed = exercises::refresh(&session, &dir).await?;
            if !refreshed.is_empty() {
                eprintln!("{}", exercises::updated_line(&refreshed));
            }
            dir
        }
        None => {
            eprintln!("Fetching {}", request.exercise_id);
            exercises::fetch_into_courses(&session, &request.exercise_id)
                .await
                .map_err(|e| session.forget_dead_token(e))?
        }
    };
    let backup = backup_page_run(&dir, &request)?;
    let Written { wrote, not_written } = write_files(&dir, &request)?;
    pagesync::wrote(&dir)?;
    let verbose = inner.verbose;
    if verbose {
        for path in &wrote {
            eprintln!("Wrote {path} from the page");
        }
        for path in &not_written {
            eprintln!(
                "Kept this folder's {path}: the page's copy differs, and only src/ is taken from it"
            );
        }
    }
    let (mode, venue) = if request.live.is_some() {
        live_mode(&dir, request.mode.as_deref(), request.venue.as_deref())
    } else {
        (
            mode_for(&dir, request.mode.as_deref()),
            request.venue.clone(),
        )
    };
    let limit = limit(&dir, mode, venue.as_deref());
    let on = match (&venue, &request.bench) {
        (Some(v), Some(b)) => format!(", {v} {b}"),
        (Some(v), None) => format!(", {v}"),
        _ => String::new(),
    };
    eprintln!(
        "Running {} ({mode}{on}) in {}",
        request.exercise_id,
        dir.display()
    );
    let bench = remote::Want {
        bench: request.bench.clone(),
        wait: bench_queue(),
    };
    let args = RunArgs {
        dir: Some(dir),
        mode: Some(mode),
        venue,
        bench,
        no_check: false,
        fallback: request.live.is_none(),
        abort: Some(abort.clone()),
        verbose,
    };
    let live_limit = request.live;
    if live_limit.is_some() {
        run::only_sim86(&args)?;
    }
    let limit = match live_limit {
        Some(_) => BUILD_ALLOWANCE + LIVE_START_ALLOWANCE,
        None => limit,
    };

    // The run goes on in its own task, holding the turn, so a timeout
    // answers the page without leaving a second build to start under it.
    let task = tokio::spawn(async move {
        let done = match run::build(args, true).await {
            Err(e) if e.code == "outdated" => Err(crate::setup::update::in_serve(e)),
            Err(e) => Err(e),
            Ok(built) => {
                say_build(built.built(), verbose);
                match live_limit {
                    None => {
                        let mut built = built;
                        match built.on_venue() {
                            Ok(outcome) => {
                                built.finish(outcome).await.map(|done| Ok(Box::new(done)))
                            }
                            Err(e) => Err(e),
                        }
                    }
                    Some(_) if abort.aborted() => Err(run::replaced()),
                    Some(limit_s) => {
                        let ok = built.built().ok;
                        if verbose && ok {
                            eprintln!("Sending the program to sim86 and starting the board");
                        }
                        let t = std::time::Instant::now();
                        match live::start(built, limit_s, request.action).await {
                            // Dropped or replaced while sim86 started it.
                            Ok(Started::Live(live, _events)) if abort.aborted() => {
                                live.stop("replaced");
                                let _ = tokio::time::timeout(REPLACE_PATIENCE, live.over()).await;
                                Err(run::replaced())
                            }
                            started => started.map(|started| match started {
                                Started::Posted(done) => Ok(done),
                                // The page listens from here on; with no listener the
                                // run stops by itself.
                                Started::Live(live, _events) => {
                                    eprintln!(
                                        "Live run {} started on sim86 in {:.1} s (sim86 run {})",
                                        live.id,
                                        t.elapsed().as_secs_f64(),
                                        live.sim86_run()
                                    );
                                    if verbose {
                                        watch(&live);
                                    }
                                    live.set_exercise(&request.exercise_id);
                                    let answer = live.answer();
                                    let before = inner
                                        .live
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .replace(live);
                                    if let Some(before) = before {
                                        before.stop("replaced");
                                    }
                                    Err(answer)
                                }
                            }),
                        }
                    }
                }
            }
        };
        drop(going);
        drop(turn);
        done
    });
    let done = match tokio::time::timeout(limit, task).await {
        Ok(Ok(done)) => done?,
        Ok(Err(e)) => {
            return Err(CliError::new("server_error", format!("The run stopped: {e}")).into());
        }
        Err(_) => {
            return Err(CliError::new(
                "timeout",
                format!(
                    "The run took longer than {} s. It carries on in ter serve and may still be posted.",
                    limit.as_secs()
                ),
            )
            .into());
        }
    };
    let done = match done {
        Ok(done) => done,
        Err(mut live) => {
            if !not_written.is_empty() {
                live["not_written"] = json!(not_written);
            }
            if let Some(backup) = &backup {
                live["backup"] = json!(backup);
            }
            return Ok(live);
        }
    };
    if verbose {
        let printed = run::printed(&done, 40);
        if !printed.is_empty() {
            eprintln!("The board printed (last {} lines):", printed.len());
            for line in printed {
                eprintln!("  | {line}");
            }
        }
        for line in run::verdict_lines(&done.answer) {
            eprintln!("{line}");
        }
    }
    let mut answer = done.answer;
    if !not_written.is_empty() {
        answer["not_written"] = json!(not_written);
    }
    if let Some(backup) = &backup {
        answer["backup"] = json!(backup);
    }
    if answer["posted"] == json!(false) {
        eprintln!(
            "Play run, not posted: build {}",
            answer["build_status"].as_str().unwrap_or("?")
        );
    } else {
        eprintln!(
            "Posted {}: build {}, check {}",
            answer["name"].as_str().unwrap_or("?"),
            answer["build_status"].as_str().unwrap_or("?"),
            answer["check_status"].as_str().unwrap_or("?")
        );
    }
    Ok(answer)
}

/// The head start and the runs, under one lock: a run settles that no
/// head start goes beside it, and a head start that no run goes, in one
/// step.
#[derive(Default)]
struct Ahead {
    /// The newest head start, going or over.
    prebuild: Option<Prebuild>,
    /// Runs past their wait for the head start. No head start builds while
    /// there is one.
    runs: u32,
}

/// The head start on the first Run of the exercise a page opened: fetched
/// if it is not on this machine, then built.
struct Prebuild {
    exercise_id: String,
    /// Stops its build at once; a fetch going is finished.
    abort: Abort,
    /// `true` once it is over, whichever way; gone with it if it panicked.
    over: tokio::sync::watch::Receiver<bool>,
}

impl Prebuild {
    fn going(&self) -> bool {
        !*self.over.borrow() && self.over.has_changed().is_ok()
    }
}

/// A run past its wait for the head start, until it is over.
struct RunGoing(Arc<Inner>);

impl Drop for RunGoing {
    fn drop(&mut self) {
        let mut ahead = self.0.ahead.lock().unwrap_or_else(|e| e.into_inner());
        ahead.runs = ahead.runs.saturating_sub(1);
    }
}

/// Start the head start on `exercise_id`, whose page just opened, unless
/// one on it is going. One on another exercise is stopped, and this one
/// starts once it is over.
fn start_prebuild(inner: &Arc<Inner>, exercise_id: &str) {
    let mut ahead = inner.ahead.lock().unwrap_or_else(|e| e.into_inner());
    if ahead
        .prebuild
        .as_ref()
        .is_some_and(|p| p.exercise_id == exercise_id && p.going())
    {
        return;
    }
    let before = ahead.prebuild.take();
    if let Some(before) = &before {
        before.abort.abort();
    }
    let abort = Abort::default();
    let (over_tx, over) = tokio::sync::watch::channel(false);
    ahead.prebuild = Some(Prebuild {
        exercise_id: exercise_id.to_string(),
        abort: abort.clone(),
        over,
    });
    drop(ahead);
    let inner = inner.clone();
    let id = exercise_id.to_string();
    tokio::spawn(async move {
        if let Some(mut before) = before {
            let _ = before.over.wait_for(|over| *over).await;
        }
        match prebuild(&inner, &id, &abort).await {
            Ok(Some(line)) => eprintln!("{line}"),
            Ok(None) => {}
            Err(e) if inner.verbose => {
                eprintln!("No head start on {id}: {}", e.message);
            }
            Err(_) => {}
        }
        let _ = over_tx.send(true);
    });
}

/// The head start on `id`: fetch it when it is not on this machine, then
/// build it, unless its course built it last. The line to say when it
/// built; `None` when there was nothing to do, it was stopped, or a run
/// does it.
async fn prebuild(inner: &Inner, id: &str, abort: &Abort) -> Result<Option<String>, CliError> {
    if abort.aborted() {
        return Ok(None);
    }
    let mut fetched_in = None;
    let dir = match exercises::fetched_dir(id)? {
        Some(dir) => dir,
        None => {
            // Fetched holding the turn, so no run fetches it beside this
            // one; with a run going, the run fetches it.
            let Ok(_turn) = inner.turn.clone().try_lock_owned() else {
                return Ok(None);
            };
            match exercises::fetched_dir(id)? {
                Some(dir) => dir,
                None => {
                    let t = Instant::now();
                    let session = Session::open()?;
                    let dir = exercises::fetch_into_courses(&session, id).await?;
                    fetched_in = Some(t.elapsed());
                    dir
                }
            }
        }
    };
    let fetched = fetched_in.map_or(String::new(), |t| {
        format!(", fetched in {:.1} s", t.as_secs_f64())
    });
    let ter = TerToml::load(&dir)?;
    let layout = Layout::new(Config::load()?.courses_root);
    let shared = layout.course_target_dir(&ter.course);
    if abort.aborted()
        || crate::build::built_last(&shared, &crate::build::folder_id(&dir))
        || inner.ahead.lock().unwrap_or_else(|e| e.into_inner()).runs > 0
    {
        return Ok(None);
    }
    let env = layout.cargo_env(&ter, &dir);
    let (abort, verbose) = (abort.clone(), inner.verbose);
    let build = tokio::task::spawn_blocking(move || {
        if !crate::setup::rust_ready(&dir) {
            return Ok::<_, CliError>(None);
        }
        let keep = tempfile::tempdir().map_err(|e| CliError::new("io_error", e.to_string()))?;
        let build =
            crate::build::cargo_build(&dir, env, &shared, keep.path(), verbose, Some(&abort))?;
        Ok((!abort.aborted()).then_some(build))
    })
    .await
    .map_err(|e| CliError::new("server_error", e.to_string()))??;
    match build {
        None => Ok(None),
        Some(build) if build.ok => Ok(Some(format!(
            "Built {id} ahead of its Run in {:.1} s{fetched}",
            build.duration.as_secs_f64()
        ))),
        Some(build) => Err(CliError::new(
            "build_failed",
            format!(
                "{}{fetched}\n{}",
                run::build_line(&build),
                run::cargo_errors(&build.log).trim_end()
            ),
        )),
    }
}

/// Before a run of `exercise_id`, once it holds the turn: wait for the head
/// start on it, or stop the one on another exercise and wait for that to
/// be over, so the run never fetches or builds beside one. Then the run
/// counts as going, which keeps any later head start from building, until
/// what this returns is dropped.
async fn prebuild_over(
    inner: &Arc<Inner>,
    exercise_id: &str,
    abort: &Abort,
) -> Result<RunGoing, CliError> {
    loop {
        let mut over = {
            let mut ahead = inner.ahead.lock().unwrap_or_else(|e| e.into_inner());
            match ahead.prebuild.as_ref().filter(|p| p.going()) {
                None => {
                    ahead.runs += 1;
                    return Ok(RunGoing(inner.clone()));
                }
                Some(p) => {
                    if p.exercise_id != exercise_id {
                        p.abort.abort();
                    }
                    p.over.clone()
                }
            }
        };
        loop {
            match tokio::time::timeout(Duration::from_millis(100), over.wait_for(|o| *o)).await {
                Ok(_) => break,
                Err(_) if abort.aborted() => return Err(run::replaced()),
                Err(_) => {}
            }
        }
    }
}

/// Say how the build went: one line, and cargo's errors when it failed.
/// With `verbose`, cargo's output went by as it came and the build said
/// its own result.
fn say_build(build: &crate::build::Build, verbose: bool) {
    if verbose {
        return;
    }
    eprintln!("{}", run::build_line(build));
    if !build.ok {
        let errors = run::cargo_errors(&build.log);
        if !errors.trim().is_empty() {
            eprintln!("{}", errors.trim_end());
        }
    }
}

/// Say on stderr what the board of `live` prints and how the run goes,
/// until it ends.
fn watch(live: &Live) {
    let mut events = live.watch();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                // The run's end is said by the run itself; only what went
                // wrong is added here.
                Ok(event) if event.name == "ended" => {
                    if event.data["detail"].as_str().is_some_and(|d| !d.is_empty()) {
                        for line in live::verbose_lines(&event) {
                            eprintln!("{line}");
                        }
                    }
                    break;
                }
                Ok(event) => {
                    for line in live::verbose_lines(&event) {
                        eprintln!("{line}");
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                    eprintln!("({missed} events went by too fast to print)");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

/// Before the page's files replace code edited in `dir` since ter last
/// wrote it, copy that code to a backup, and say where (as the learner
/// reads a path).
fn backup_page_run(dir: &Path, request: &RunRequest) -> Result<Option<String>, CliError> {
    let incoming = request
        .files
        .iter()
        .filter(|f| editable(&f.path))
        .map(|f| (f.path.clone(), f.content.clone().into_bytes()))
        .collect();
    let Some(backup) = pagesync::backup_if_lost(dir, &incoming, std::time::SystemTime::now())?
    else {
        return Ok(None);
    };
    let shown = pagesync::display_path(&backup);
    eprintln!(
        "Your code in {} was edited here; it is backed up in {shown}",
        dir.display()
    );
    Ok(Some(shown))
}

/// What [`write_files`] did with the page's files.
#[derive(Debug, Default)]
struct Written {
    /// The page's files written into the folder.
    wrote: Vec<String>,
    /// The other files the page sent that differ from the folder's: those
    /// are never taken from the browser (they build on this machine, or
    /// judge the run).
    not_written: Vec<String>,
}

/// Write the page's `src/` files into `dir`, and name the others that
/// differ from the folder's.
fn write_files(dir: &Path, request: &RunRequest) -> Result<Written, CliError> {
    let io = |path: &Path, e: std::io::Error| {
        CliError::new(
            "io_error",
            format!("Could not write {}: {e}", path.display()),
        )
    };
    let mut written = Written::default();
    for file in &request.files {
        let path = dir.join(&file.path);
        let on_disk = std::fs::read(&path).ok();
        if on_disk.as_deref() == Some(file.content.as_bytes()) {
            continue;
        }
        // ter adds its own lines to .gitignore at fetch, so the page's
        // copy differs by design; it neither builds nor judges.
        if file.path == ter_sdk::project::GITIGNORE {
            continue;
        }
        if !editable(&file.path) {
            written.not_written.push(file.path.clone());
            continue;
        }
        // Every part below the exercise must be a real folder, not a link
        // out of it.
        let mut at = dir.to_path_buf();
        for part in Path::new(&file.path).iter() {
            at.push(part);
            if std::fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(CliError::new(
                    "bad_request",
                    format!(
                        "{} is a link; ter serve only writes inside the exercise.",
                        at.display()
                    ),
                ));
            }
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
        }
        std::fs::write(&path, &file.content).map_err(|e| io(&path, e))?;
        written.wrote.push(file.path.clone());
    }
    Ok(written)
}

/// How long a bench run waits for another driver: [`BENCH_QUEUE`], or
/// `TER_BENCH_QUEUE_SECS` when set (tests set it short).
fn bench_queue() -> Duration {
    std::env::var("TER_BENCH_QUEUE_SECS")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .map_or(BENCH_QUEUE, Duration::from_secs)
}

/// The mode of a page's run. A page that names none gets a simulation
/// where the exercise has one (the editor's Run button is the simulation
/// path), and a run on the board where the board is all it allows.
fn mode_for(dir: &Path, asked: Option<&str>) -> &'static str {
    match asked {
        Some("hardware") => "hardware",
        Some(_) => "simulation",
        None => match TerToml::load(dir) {
            Ok(ter)
                if !crate::sim::offered(dir, &ter.modes)
                    && ter.modes.iter().any(|m| m == "hardware") =>
            {
                "hardware"
            }
            _ => "simulation",
        },
    }
}

/// The mode and venue of a run the page asks for live. The page runs
/// live on sim86 only, so a request that names no mode is a simulation
/// whenever the exercise's `modes` include one, whatever the folder's
/// `mode` and `venue` say, and on sim86 when the folder has a sim86
/// board (else on the simulator it has, which [`run::only_sim86`]
/// refuses). With no simulation among the modes it is what [`mode_for`]
/// gives, refused the same way. A venue the page names is kept.
fn live_mode(
    dir: &Path,
    asked: Option<&str>,
    venue: Option<&str>,
) -> (&'static str, Option<String>) {
    let simulation =
        TerToml::load(dir).is_ok_and(|ter| ter.modes.iter().any(|m| m == "simulation"));
    let mode = match asked {
        None if simulation => "simulation",
        _ => mode_for(dir, asked),
    };
    let venue = match venue {
        Some(v) => Some(v.to_string()),
        None if mode == "simulation" && crate::sim86::has_board(dir) => Some("sim86".to_string()),
        None if mode == "simulation" => Some(crate::sim::default_venue(dir).to_string()),
        None => None,
    };
    (mode, venue)
}

/// The most a run may take: the build, then the venue's own budget for
/// the check's `timeout_ms` (the named simulator's, or the one the
/// exercise runs on when none is named). A bench run also has its queue
/// and the trip to the owner's machine.
fn limit(dir: &Path, mode: &str, venue: Option<&str>) -> Duration {
    let file = std::fs::read_to_string(dir.join(CHECK_YAML))
        .ok()
        .and_then(|t| CheckFile::parse(&t).ok());
    let timeout_ms = file.as_ref().map_or(0, |f| f.timeout_ms);
    let boards = file.as_ref().map_or(1, |f| f.boards.len());
    let run = if mode != "hardware" {
        match venue {
            Some("sim86") => Sim86::budget_on(timeout_ms, boards),
            Some(_) => run::wokwi_budget(timeout_ms),
            None if boards > 1 && crate::sim::default_venue(dir) == "sim86" => {
                Sim86::budget_on(timeout_ms, boards)
            }
            None => run::sim_budget(dir, timeout_ms),
        }
    } else if venue == Some("bench") {
        bench_queue() + BENCH_ALLOWANCE + FLASH_ALLOWANCE + run::board_budget(timeout_ms)
    } else {
        FLASH_ALLOWANCE + run::board_budget(timeout_ms)
    };
    BUILD_ALLOWANCE + run
}

/// `--share` and its settings, before the ports are settled.
pub struct ShareFlags {
    pub board: String,
    pub label: Option<String>,
    pub url: Option<String>,
    pub bind: std::net::IpAddr,
    pub bench_port: Option<u16>,
}

/// The one port the lesson page looks for ter on.
pub const PAGE_PORT: u16 = 7357;

/// What a ter serving on `port` says when the lesson page will not find
/// it there.
fn port_note(port: u16) -> Option<String> {
    (port != PAGE_PORT).then(|| {
        format!(
            "The lesson page looks for ter on port {PAGE_PORT} only, so its Run button will not reach this ter on port {port}. Leave out --port (and serve_port in the config) for page runs.\n"
        )
    })
}

pub async fn serve(
    port: Option<u16>,
    dev: bool,
    share: Option<ShareFlags>,
    json: bool,
    verbose: bool,
) -> Result<(), CliError> {
    let config = Config::load()?;
    let port = port.unwrap_or(config.serve_port);
    // The lesson page is on the site this ter posts its runs to.
    let page = origin_of(&config.site_url).ok_or_else(|| {
        CliError::new(
            "config_error",
            format!(
                "The site address {:?} is not an http or https address, so ter serve cannot tell which lesson page to answer.",
                config.site_url
            ),
        )
    })?;
    let elsewhere = origin_of(ter_sdk::DEFAULT_SITE_URL).is_some_and(|live| live != page);
    // What runs need is checked once, here, where ter can still ask: a ter
    // the site no longer accepts updates itself and starts again with the
    // same arguments; no Rust asks for rustup; a newer ter is offered.
    let who = match Session::open() {
        Ok(s) if s.token_source != "none" => match s.client.ping().await {
            Ok(p) => {
                let who = format!("posting runs as {}", p.user);
                s.client.ensure_supported().await?;
                who
            }
            Err(e) => format!("the site refused this machine's token ({})", e.code()),
        },
        _ => "not paired: runs are refused until `ter login`".into(),
    };
    if ter_gen::install::find_program("cargo").is_none()
        && let Err(e) = crate::setup::rustup(json).await
    {
        print_error(&e, false);
    }
    crate::session::offer_newer_version(json).await;
    crate::setup::update::restart_if_updated("ter serve starts again");
    crate::setup::serving();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| {
            CliError::new(
                "io_error",
                format!("Could not listen on 127.0.0.1:{port}: {e}. Is another ter serve running?"),
            )
        })?;
    let bound = listener
        .local_addr()
        .map_err(|e| CliError::new("io_error", e.to_string()))?
        .port();
    let turn = Arc::new(tokio::sync::Mutex::new(()));
    let sharing = match share {
        None => None,
        Some(flags) => {
            let session = Session::open()?;
            let args = share::ShareArgs {
                board: flags.board,
                label: flags.label,
                url: flags.url,
                bind: flags.bind,
                bench_port: flags
                    .bench_port
                    .unwrap_or_else(|| share::default_bench_port(port)),
            };
            Some(
                share::start(session, args, turn.clone())
                    .await
                    .map_err(|e| {
                        let mut e = e;
                        e.message = format!("Could not share the bench: {}", e.message);
                        e
                    })?,
            )
        }
    };

    let url = format!("http://127.0.0.1:{bound}");
    let banner = if json {
        let bench = sharing.as_ref().map(|s| {
            json!({"bench": s.bench, "label": s.label, "board": s.board,
                   "share_code": s.code, "url": s.url, "listen": s.listen})
        });
        format!(
            "{}\n",
            json!({"url": url, "port": bound, "page": page, "dev": dev, "bench": bench})
        )
    } else {
        let mut b = format!(
            "ter serve on {url}, {who}\nThe lesson page's Run button builds here. Stop with Ctrl-C.\n"
        );
        if elsewhere {
            b.push_str(&format!(
                "This ter is set to the site {}: only a lesson page on {page} can start runs here, not one on {}.\n",
                config.site_url,
                ter_sdk::DEFAULT_SITE_URL
            ));
        }
        if dev {
            b.push_str(&format!(
                "--dev: a lesson page on {} can start runs here too.\n",
                ter_remote::serve::DEV_ORIGIN
            ));
        }
        if let Some(s) = &sharing {
            b.push_str(&format!(
                "Bench {} ({}, {}) is shared as {}: others run `ter connect {}`. Runs reach it at {} (listening on {}).\nType k and Enter to drop whoever is driving and stop sharing.\n",
                s.label, s.board, s.bench, s.code, s.code, s.url, s.listen
            ));
        }
        if let Some(note) = port_note(bound) {
            b.push_str(&note);
        }
        b
    };
    // One write, flushed so a caller reading the URL sees it now, and never
    // a panic if whoever started ter serve stopped reading its output.
    {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(banner.as_bytes()).and_then(|()| out.flush());
    }

    let inner = Arc::new(Inner {
        turn,
        simulators: std::sync::Mutex::new(None),
        live: std::sync::Mutex::new(None),
        newest: std::sync::Mutex::new(None),
        ahead: std::sync::Mutex::new(Ahead::default()),
        verbose,
    });
    let service = Arc::new(Serve(inner.clone()));
    tokio::select! {
        served = ter_remote::serve::serve(listener, service, &page, dev) => {
            served.map_err(|e| CliError::new("io_error", format!("ter serve stopped: {e}")))
        }
        () = interrupted() => {
            // cargo runs in a process group of its own, which Ctrl-C does
            // not reach: a build going on is stopped here.
            let newest = inner.newest.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(abort) = newest {
                abort.abort();
            }
            if let Some(prebuild) = &inner.ahead.lock().unwrap_or_else(|e| e.into_inner()).prebuild {
                prebuild.abort.abort();
            }
            std::process::exit(130)
        }
    }
}

/// Ctrl-C, or the terminal or the system ending ter.
async fn interrupted() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut term), Ok(mut hangup)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
        ) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
            _ = hangup.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use ter_remote::serve::PageFile;

    fn request(files: &[(&str, &str)]) -> RunRequest {
        RunRequest {
            exercise_id: "x".into(),
            files: files
                .iter()
                .map(|(p, c)| PageFile {
                    path: p.to_string(),
                    content: c.to_string(),
                })
                .collect(),
            mode: Some("simulation".into()),
            venue: None,
            bench: None,
            user: None,
            live: None,
            action: None,
        }
    }

    #[test]
    fn only_another_port_than_the_pages_is_named() {
        assert_eq!(port_note(PAGE_PORT), None);
        let note = port_note(7471).unwrap();
        assert!(note.contains("port 7357 only"), "{note}");
        assert!(note.contains("this ter on port 7471"), "{note}");
    }

    #[test]
    fn only_src_is_written_and_the_rest_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("Cargo.toml"), "[package]\n").unwrap();
        std::fs::write(d.join("check.yaml"), "timeout_ms: 1\n").unwrap();
        let not = write_files(
            d,
            &request(&[
                ("src/bin/main.rs", "fn main() {}\n"),
                ("Cargo.toml", "[package]\n"),
                ("check.yaml", "timeout_ms: 1\nassert: []\n"),
                ("build.rs", "fn main() {}\n"),
            ]),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(d.join("src/bin/main.rs")).unwrap(),
            "fn main() {}\n"
        );
        assert_eq!(not.wrote, ["src/bin/main.rs"]);
        assert_eq!(
            not.not_written,
            ["check.yaml", "build.rs"],
            "Cargo.toml is unchanged"
        );
        assert_eq!(
            std::fs::read_to_string(d.join("check.yaml")).unwrap(),
            "timeout_ms: 1\n"
        );
        assert!(!d.join("build.rs").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_exercise_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("src")).unwrap();
        let err = write_files(dir.path(), &request(&[("src/main.rs", "x")])).unwrap_err();
        assert_eq!(err.code, "bad_request");
        assert!(!outside.path().join("main.rs").exists());
    }

    #[test]
    fn a_page_that_names_no_mode_gets_the_run_the_exercise_has() {
        let exercise = |modes: &str, circuit: bool| {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("ter.toml"),
                format!(
                    "exercise = \"e\"\ncourse = \"c\"\ntarget = \"t\"\nmodes = [{modes}]\n\
                     mode = \"hardware\"\nfetched_sha256 = \"\"\n"
                ),
            )
            .unwrap();
            if circuit {
                std::fs::write(dir.path().join("diagram.json"), "{}").unwrap();
            }
            dir
        };
        // The editor's Run button: a simulation wherever there is one,
        // whichever mode the exercise lists first.
        let both = exercise("\"hardware\", \"simulation\"", true);
        assert_eq!(mode_for(both.path(), None), "simulation");
        let sim = exercise("\"simulation\"", true);
        assert_eq!(mode_for(sim.path(), None), "simulation");
        // The board is all the exercise allows, or all it can run on.
        let hw = exercise("\"hardware\"", false);
        assert_eq!(mode_for(hw.path(), None), "hardware");
        let no_circuit = exercise("\"hardware\", \"simulation\"", false);
        assert_eq!(mode_for(no_circuit.path(), None), "hardware");
        // What the page names is what runs.
        assert_eq!(mode_for(hw.path(), Some("simulation")), "simulation");
        assert_eq!(mode_for(both.path(), Some("hardware")), "hardware");
        // Not an exercise folder: the run itself says so.
        let bare = tempfile::tempdir().unwrap();
        assert_eq!(mode_for(bare.path(), None), "simulation");
    }

    #[test]
    fn a_page_can_name_every_simulator_ter_run_can() {
        assert_eq!(ter_remote::serve::SIMULATORS, run::SIM_VENUES);
    }

    #[test]
    fn a_simulator_is_ready_or_says_why_not() {
        assert_eq!(
            simulator("wokwi", Ok(())),
            json!({"name": "wokwi", "ready": true})
        );
        assert_eq!(
            simulator(
                "sim86",
                Err(CliError::new(
                    "venue_unavailable",
                    "sim86 is not installed."
                ))
            ),
            json!({"name": "sim86", "ready": false, "reason": "sim86 is not installed."})
        );
    }

    #[test]
    fn the_limit_is_the_build_plus_the_venues_budget() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            limit(dir.path(), "simulation", None),
            BUILD_ALLOWANCE + run::wokwi_budget(0)
        );
        std::fs::write(
            dir.path().join("check.yaml"),
            "timeout_ms: 7000\nassert:\n  - id: b\n    serial_contains: hi\n    within_ms: 10\n",
        )
        .unwrap();
        assert_eq!(
            limit(dir.path(), "simulation", None),
            BUILD_ALLOWANCE + Duration::from_secs(120 + 140)
        );
        assert_eq!(
            limit(dir.path(), "simulation", Some("wokwi")),
            limit(dir.path(), "simulation", None)
        );
        assert_eq!(
            limit(dir.path(), "simulation", Some("sim86")),
            BUILD_ALLOWANCE + Sim86::budget(7000),
            "the simulator the page names, not the folder's default"
        );
        assert_eq!(
            limit(dir.path(), "hardware", None),
            BUILD_ALLOWANCE + FLASH_ALLOWANCE + Duration::from_secs(12)
        );
        assert_eq!(
            limit(dir.path(), "hardware", Some("local")),
            limit(dir.path(), "hardware", None)
        );
        assert_eq!(
            limit(dir.path(), "hardware", Some("bench")),
            limit(dir.path(), "hardware", None) + bench_queue() + BENCH_ALLOWANCE,
            "a bench run gets longer"
        );
    }
}
