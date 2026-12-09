//! A live run: the exercise's program on its sim86 board, shown as it
//! happens instead of played back afterwards.
//!
//! The build is `ter run`'s. Then sim86 runs the board with no time limit
//! of its own and ter holds the limit, since sim86 charges for every
//! minute a board runs: the run ends when its time is up (a minute unless
//! it is extended, ten at most), when it is stopped, when a newer run
//! replaces it, or when nobody has listened to it for a while.
//!
//! The page may pause the board and resume it. The time a board is paused
//! does not count against its limit, which moves on by as much when it
//! resumes; a run may be paused for ten minutes in all, and ends at its
//! limit once it has been.
//!
//! The page may also start the board again from its time 0: the helper
//! stops the sim86 run and starts a new one with the program it already
//! has, so nothing is built again. The live run keeps its id, limit and
//! pause allowance; the new sim86 run is a new attempt, judged and posted
//! from a run folder of its own once its window has run, while the old
//! one's checks, if they were still being posted, are no longer sent.
//!
//! Each part of the board with inputs (what a sensor senses) or events
//! (a button's press) is sent to the page as `controls`, from sim86's
//! catalog, with the value each input starts at: the board file's
//! `config.inputs`, else the catalog's default. A part whose event carries
//! one number in a range (a fan's `{"speed_rpm": 1200}`) has it as an
//! input too, `nullable` when the part can be sent null; an input may be
//! `nullable` too (an HC-SR04's `distance`: no target). An input sim86 has
//! renamed lists its old name in `was` (the HC-SR04's `distance_cm`), and
//! the page may set it by either; ter tells of it by the new one. The
//! page sets an input or
//! sends an event while the board runs or is paused; ter checks it against
//! the controls first and answers at once, `accepted` with the id it is
//! sent under, without waiting for the board. The stream then says what
//! was done, an `input` or an `action` with that `id` and the board's time
//! it takes hold at (`t_ms`), or `refused` with the `id`, a `code` and a
//! `message` when it could not be done: the helper sends it to the board
//! paused there, as sim86 runs a little ahead of the time it says, and a
//! press asked for soon after another is sent as much later on the board,
//! so a tap keeps its length. What the page set or sent before a reset
//! and was not done by then is refused (`restarting`).
//!
//! While the board starts again (from `restarting` to `reset` on the
//! stream) the limit waits and then moves on by as long, and the page's
//! pause, resume, reset, input and action are refused with `restarting`
//! (409), to be sent again once the board is back. Whatever the helper
//! could not do as the run ends is answered `ended` (409), and the
//! stream's `ended` says why it ended.
//!
//! check.yaml's own presses, releases and sets are sim86's to do, planned
//! before the board starts; the page is told of each as of its own, an
//! `input` (`part`, `name`, `value`) or an `action` (`part`, `action`)
//! with the board time it is done at, once the board is there and before
//! any pin change from that time on.
//!
//! While the board runs, the stream also says the board's own time,
//! `time` with `t_ms`, about every quarter of a second, pin change or
//! not: sim86 may run slower than the wall clock, and the page keeps its
//! clock with the board's. It is the time the helper last read from
//! sim86, never the wall clock's. None is sent while the board is
//! paused; one is sent as it pauses and one just before the end.
//!
//! The checks are not judged from the stream. Once the check's window has
//! run, its recording is read back in full, written to the run folder,
//! judged and posted, exactly as `ter run --sim sim86` does; the board
//! then carries on. A run that ends before the window is over, whatever
//! ended it, is not an attempt: nothing is judged and nothing is posted.
//!
//! ter's helper does the talking to sim86 (`live` mode): it prints a line
//! per pin change and serial line, and stops the run when ter says so or
//! goes away.
//!
//! Every change of every line shown is also kept on disk, in the run
//! folder's `live-edges`, one record per sim86 attempt (a reset starts a
//! new one): the model sends a busy line as summaries only, and
//! `/live/<id>/edges` answers the page with any window of it up to the
//! time the model shows, the level at its start and each change in it,
//! while the board runs, while it is paused and after the run ended.

use std::collections::BTreeMap;
use std::hash::{BuildHasher, Hasher};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use ter_remote::serve::{
    EdgesQuery, LIVE_CAP_S, LiveCommand, LiveControl, LiveEvent, LiveEvents, ModelEvents, RunAction,
};
use ter_telemetry::event::Stimulus;
use ter_telemetry::sim86::{
    self, Answer, ERROR_LOG, FIRMWARE, Failure, FailureKind, LiveLine, OUTPUT_LOG, PINS_FILE, Plan,
    ProgramLines, REQUEST_FILE, SetupControl, Sim86,
};
use ter_telemetry::{Decision, Venue, uart};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::model::{self, Model};
use crate::output::CliError;
use crate::run::{self, Built, Done, LiveParts, RunArgs};

/// How long the helper may take to get the run going: the upload, and
/// the wait for a free simulator.
const START_BUDGET: Duration = Duration::from_secs(420);
/// How long the helper may take to stop a run it was told to stop.
const STOP_PATIENCE: Duration = Duration::from_secs(30);
/// How long a run goes on with nobody listening to its events.
const UNWATCHED: Duration = Duration::from_secs(15);
/// How long the site may take to take a run's checks.
const POST_PATIENCE: Duration = Duration::from_secs(60);
/// How long a run may be paused, in all.
pub const PAUSE_CAP_S: u64 = 600;
/// How long the helper may take to do what the page asked of the board.
const CONTROL_PATIENCE: Duration = Duration::from_secs(15);
/// sim86's own wall-clock limit, past ter's cap and the pauses it allows:
/// what ends a run whose ter and helper are both gone.
const LAST_RESORT_MS: u64 = (LIVE_CAP_S + PAUSE_CAP_S + 60) * 1_000;

/// [`UNWATCHED`], or `TER_LIVE_UNWATCHED_SECS` when set (tests set it
/// short).
fn unwatched() -> Duration {
    std::env::var("TER_LIVE_UNWATCHED_SECS")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .map_or(UNWATCHED, Duration::from_secs)
}

/// A wait, or the environment's `name` in seconds when set (tests set
/// them short).
fn patience(name: &str, default: Duration) -> Duration {
    std::env::var(name)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .map_or(default, Duration::from_secs)
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// A name for a run that cannot be guessed: whoever has it may see the
/// run and its sim86 page. From the randomness the standard library seeds
/// its hash maps with.
fn new_id() -> String {
    let word = || {
        std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish()
    };
    format!("{:016x}{:016x}", word(), word())
}

struct State {
    /// sim86's own id for the board's run: a new one when it is reset.
    run: String,
    /// When ter stops the run, in Unix ms.
    ends_at: u64,
    /// The `ended` event, once the run is over.
    ended: Option<Value>,
    listeners: usize,
    /// Since when nobody listens.
    alone_since: Instant,
    /// The run as posted, once it is.
    done: Option<Box<Done>>,
    /// Since when the board is paused, and its `paused` event, for whoever
    /// starts to listen meanwhile.
    paused: Option<(Instant, Value)>,
    /// How long the board was paused before, in all, in ms.
    paused_ms: u64,
    /// The parts the page can change, each input at its value now.
    controls: Vec<Value>,
    /// Since when the board is being started again: the limit waits for
    /// it, and moves on by as long once it has.
    restarting: Option<Instant>,
    /// When the run ended.
    ended_at: Option<Instant>,
    /// Since when the limit counts, in Unix ms: the start, or the last
    /// reset of a run with an action, which gets a fresh limit.
    limit_from: u64,
}

impl State {
    fn new(run: String, ends_at: u64, controls: Vec<Value>, limit_from: u64) -> Self {
        Self {
            limit_from,
            run,
            controls,
            ends_at,
            ended: None,
            listeners: 0,
            alone_since: Instant::now(),
            done: None,
            paused: None,
            paused_ms: 0,
            restarting: None,
            ended_at: None,
        }
    }

    /// Whether the board is being started again, for as long as starting
    /// may take: a helper that never says it has does not hold the limit
    /// off for good.
    fn restarting(&self) -> bool {
        self.restarting
            .is_some_and(|since| since.elapsed() < patience("TER_LIVE_START_SECS", START_BUDGET))
    }

    /// How long the board has been paused, in all, in ms.
    fn paused_for(&self) -> u64 {
        let now = self
            .paused
            .as_ref()
            .map_or(0, |(since, _)| since.elapsed().as_millis());
        self.paused_ms
            .saturating_add(u64::try_from(now).unwrap_or(u64::MAX))
    }

    /// The board runs again: the pause, if any, is over and the end moves
    /// on by as much.
    fn unpause(&mut self) -> bool {
        let Some((since, _)) = self.paused.take() else {
            return false;
        };
        let paused = u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.paused_ms = self.paused_ms.saturating_add(paused);
        self.ends_at = self.ends_at.saturating_add(paused);
        true
    }
}

/// How often the page is told the board's time while it runs.
const TIME_EVERY: Duration = Duration::from_millis(250);
/// The closest two `time` events may come: a late tick and the one after
/// it do not send two at once.
const TIME_CLOSEST: Duration = Duration::from_millis(200);

/// The board's own time as the helper last read it from sim86, and what
/// of it the page has been sent.
#[derive(Debug, Default)]
struct BoardTime {
    /// The latest board time heard, in ms.
    heard: Option<f64>,
    /// The latest board time sent, in ms, and when.
    sent: Option<(f64, Instant)>,
}

impl BoardTime {
    fn heard(&mut self, t_ms: f64) {
        if self.heard.is_none_or(|h| t_ms > h) {
            self.heard = Some(t_ms);
        }
    }

    /// The `time` event due at `now` while the board runs: its time when
    /// that moved on since the last one sent, at most one per
    /// [`TIME_CLOSEST`].
    fn due(&mut self, now: Instant) -> Option<Value> {
        let t_ms = self.heard?;
        if let Some((sent, at)) = self.sent
            && (t_ms <= sent || now.duration_since(at) < TIME_CLOSEST)
        {
            return None;
        }
        Some(self.sent_at(t_ms, now))
    }

    /// The `time` event at `t_ms`, sent whatever was sent before: as the
    /// board pauses, and at the end.
    fn sent_at(&mut self, t_ms: f64, now: Instant) -> Value {
        self.heard(t_ms);
        self.sent = Some((t_ms, now));
        json!({"t_ms": t_ms})
    }

    /// The `time` event at the end: the board's last time, when it was
    /// ever heard.
    fn last(&mut self, now: Instant) -> Option<Value> {
        let t_ms = self.heard?;
        Some(self.sent_at(t_ms, now))
    }
}

/// What the page asked of the board, and where its answer goes.
type Reply = oneshot::Sender<Result<Value, CliError>>;
/// What the page asked of the board, where its answer goes, and the
/// model command it was asked as, if any.
type Asked = (LiveControl, Reply, Option<String>);

/// A window asked this far past the shown time follows the run as it goes.
const FOLLOWING_MS: f64 = 30_000.0;

/// How long a run's model can still be read once the run is over.
const MODEL_KEPT: Duration = Duration::from_secs(600);
/// How often the model's shown clock moves on.
const MODEL_EVERY: Duration = Duration::from_millis(33);

/// A run that is going on, or has been.
pub struct Live {
    pub id: String,
    /// When the board started, in Unix ms.
    pub started_at: u64,
    helper: sim86::Helper,
    state: Mutex<State>,
    events: broadcast::Sender<LiveEvent>,
    stop: mpsc::UnboundedSender<&'static str>,
    control: mpsc::UnboundedSender<Asked>,
    over: watch::Receiver<bool>,
    /// The run's model, which `/live/<id>/model` sends.
    model: Arc<Mutex<Model>>,
    /// The wall clock the model keeps time by.
    began: Instant,
    /// The exercise, as the page asked for it.
    exercise: OnceLock<String>,
    /// How many commands ter made an id for.
    commands: AtomicU64,
    /// What the run is for; `None` for a page that did not say.
    pub action: Option<RunAction>,
    /// board.json and pins.json, which name the net a typed port is.
    wiring: (String, String),
}

/// Why a learner's input is refused while the check drives the board.
const CHECKING: &str =
    "The check is driving the board. Inputs are back after it, or start a play run.";

impl Live {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn ends_at(&self) -> u64 {
        self.state().ends_at
    }

    fn typed_line(
        &self,
        text: &str,
        port: Option<&str>,
        baud: Option<u32>,
    ) -> Result<Value, String> {
        type_line(&self.wiring.0, &self.wiring.1, text, port, baud)
    }

    pub fn ended(&self) -> bool {
        self.state().ended.is_some()
    }

    /// sim86's own id for the board's run now.
    pub fn sim86_run(&self) -> String {
        self.state().run.clone()
    }

    /// The address of sim86's own page for the run, signed in as the
    /// learner, while the run is on. The key is in it: it is handed to
    /// the learner's browser and never printed or kept.
    pub fn view(&self) -> Result<String, CliError> {
        if self.ended() {
            return Err(CliError::new(
                "not_found",
                format!("Live run {:?} is over.", self.id),
            ));
        }
        self.helper.view(&self.sim86_run()).map_err(|failure| {
            CliError::new(
                "venue_unavailable",
                format!(
                    "sim86's page for the run could not be shown: {}.",
                    failure.message
                ),
            )
        })
    }

    /// What `/run` answers with.
    pub fn answer(&self) -> Value {
        json!({"live": self.id, "sim86_run": self.sim86_run(),
               "started_at": self.started_at, "ends_at": self.ends_at(),
               "action": self.action.map(RunAction::as_str)})
    }

    fn send(&self, name: &'static str, data: Value) {
        let _ = self.events.send(LiveEvent { name, data });
    }

    /// Every event of the run from now on, for the terminal: not a page
    /// listening, so the run still stops once no page follows it. It
    /// closes when the run is dropped; a reader stops at `ended`.
    pub fn watch(&self) -> broadcast::Receiver<LiveEvent> {
        self.events.subscribe()
    }

    /// The run's events from now on; nothing from before is sent again.
    /// `None` once the run is over: a browser reconnects a closed stream
    /// by itself, and must then be told there is nothing left to follow.
    pub fn listen(self: &Arc<Self>) -> Option<LiveEvents> {
        let (tx, rx) = mpsc::channel(256);
        let mut state = self.state();
        if state.ended.is_some() {
            return None;
        }
        state.listeners += 1;
        let mut from = self.events.subscribe();
        let _ = tx.try_send(LiveEvent {
            name: "controls",
            data: json!({"parts": state.controls}),
        });
        if let Some((_, paused)) = &state.paused {
            let _ = tx.try_send(LiveEvent {
                name: "paused",
                data: paused.clone(),
            });
        }
        drop(state);
        let live = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = tx.closed() => break,
                    got = from.recv() => match got {
                        Ok(event) => {
                            let last = event.name == "ended";
                            if tx.send(event).await.is_err() || last {
                                break;
                            }
                        }
                        // A listener too slow for a busy pin misses some
                        // of it; the recording does not.
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                }
            }
            let mut state = live.state();
            state.listeners -= 1;
            state.alone_since = Instant::now();
        });
        Some(rx)
    }

    /// Let the run go on `add_s` seconds longer; the new end, in Unix ms.
    pub fn extend(&self, add_s: u64) -> Result<u64, CliError> {
        let mut state = self.state();
        if state.ended.is_some() {
            return Err(CliError::new("ended", "This live run is over."));
        }
        let ends_at = state.ends_at.saturating_add(add_s.saturating_mul(1_000));
        // The cap is on the time the board runs: the pauses already moved
        // the end on.
        let running = ends_at
            .saturating_sub(state.limit_from)
            .saturating_sub(state.paused_ms);
        if running > LIVE_CAP_S * 1_000 {
            return Err(CliError::new(
                "limit_cap",
                format!(
                    "A live run lasts {} minutes at most, and this would pass that.",
                    LIVE_CAP_S / 60
                ),
            ));
        }
        state.ends_at = ends_at;
        self.send("limit", json!({"ends_at": ends_at}));
        drop(state);
        self.model().limit(ends_at);
        Ok(ends_at)
    }

    /// Stop the run; `reason` is what its `ended` event says.
    pub fn stop(&self, reason: &'static str) {
        // A run over that still plays out its last stretch: shown at once.
        if self.ended() {
            self.model().end_now();
        }
        let _ = self.stop.send(reason);
    }

    /// Do `control` to the board; the answer once sim86 has done it.
    pub async fn control(&self, control: LiveControl) -> Result<Value, CliError> {
        self.control_as(control, None).await
    }

    /// Do `control` to the board as the model's command `cmd`, if any.
    async fn control_as(
        &self,
        control: LiveControl,
        cmd: Option<String>,
    ) -> Result<Value, CliError> {
        let over = || CliError::new("ended", "This live run is over.");
        if self.ended() {
            // The learner acts on a run whose end still plays out: the
            // rest is shown at once, as a stop would.
            let mut model = self.model();
            if model.finishing() {
                model.end_now();
            }
            return Err(over());
        }
        if self.state().restarting() {
            return Err(CliError::new(
                "restarting",
                "The board is restarting; send it again once it has.",
            ));
        }
        if self.action == Some(RunAction::Check)
            && matches!(
                control,
                LiveControl::Input { .. } | LiveControl::Action { .. } | LiveControl::Type { .. }
            )
        {
            return Err(CliError::new("checking", CHECKING));
        }
        let control = named(&self.state().controls, control);
        if let Some(why) = refused(&self.state().controls, &control) {
            return Err(CliError::new("bad_request", why));
        }
        if let LiveControl::Type { text, port, baud } = &control {
            self.typed_line(text, port.as_deref(), *baud)
                .map_err(|why| CliError::new("bad_request", why))?;
        }
        // A reset makes a new sim86 run, which may wait for a simulator.
        let patience = match control {
            LiveControl::Reset => patience("TER_LIVE_START_SECS", START_BUDGET),
            _ => patience("TER_LIVE_CONTROL_SECS", CONTROL_PATIENCE),
        };
        let (tx, rx) = oneshot::channel();
        self.control.send((control, tx, cmd)).map_err(|_| over())?;
        match tokio::time::timeout(patience, rx).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err(over()),
            Err(_) => Err(CliError::new(
                "timeout",
                format!("sim86 did not do it within {} s.", patience.as_secs()),
            )),
        }
    }

    /// Wait until the run is over and its sim86 run stopped.
    pub async fn over(&self) {
        let mut over = self.over.clone();
        let _ = over.wait_for(|over| *over).await;
    }

    fn model(&self) -> std::sync::MutexGuard<'_, Model> {
        self.model.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The wall time the model keeps its clock by, in s.
    fn now(&self) -> f64 {
        self.began.elapsed().as_secs_f64()
    }

    /// The exercise the run is of, as the page asked for it.
    pub fn set_exercise(&self, exercise: &str) {
        if self.exercise.set(exercise.to_string()).is_ok() {
            self.model().set_exercise(exercise);
        }
    }

    /// Whether the run's model can still be read: while it runs, and for
    /// a while once it is over.
    pub fn readable(&self) -> bool {
        self.state()
            .ended_at
            .is_none_or(|at| at.elapsed() < MODEL_KEPT)
    }

    /// What `/live/current` says of the run.
    pub fn current(&self) -> Value {
        let model = self.model();
        json!({"live": self.id, "status": model.run.status, "epoch": model.epoch,
               "ends_at": model.run.ends_at, "exercise": self.exercise.get()})
    }

    /// The run's model: a snapshot, or the diffs after `last` when they
    /// are all kept, then each diff as it is made. `None` once the model
    /// is gone. A page that reads it keeps the run going as one that
    /// listens to its events does.
    pub fn model_listen(self: &Arc<Self>, last: Option<u64>) -> Option<ModelEvents> {
        if !self.readable() {
            return None;
        }
        let (first, mut from) = {
            let mut model = self.model();
            (model.since(last), model.subscribe())
        };
        let (tx, rx) = mpsc::channel(256);
        let counted = {
            let mut state = self.state();
            if state.ended.is_none() {
                state.listeners += 1;
            }
            state.ended.is_none()
        };
        let live = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut sent = 0;
            for event in first {
                sent = event.id;
                if tx.send(event).await.is_err() {
                    break;
                }
            }
            loop {
                let event = tokio::select! {
                    () = tx.closed() => break,
                    got = from.recv() => match got {
                        Ok(event) if event.id > sent => event,
                        Ok(_) => continue,
                        // Too slow to keep up: a fresh snapshot.
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            let Some(live) = live.upgrade() else { break };
                            let mut model = live.model();
                            from = model.subscribe();
                            model.since(None).remove(0)
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                };
                sent = event.id;
                if tx.send(event).await.is_err() {
                    break;
                }
            }
            if counted && let Some(live) = live.upgrade() {
                let mut state = live.state();
                state.listeners -= 1;
                state.alone_since = Instant::now();
            }
        });
        Some(rx)
    }

    /// A window of a line's record, on `/live/<id>/edges`: the level at
    /// `from_ms` and each change after it up to `to_ms`, never past the
    /// time the model shows nor past what the record holds whole, and the
    /// window's `gaps` (`[from, to]` each), stretches the producer skipped
    /// and the record holds nothing of. More than [`model::edges::WINDOW_MAX`]
    /// changes are `too_many`, with their count; a window reaching past
    /// what the record kept is `not_kept`; one of another epoch, `stale`.
    pub fn edges(&self, ask: &EdgesQuery) -> Result<Value, CliError> {
        if !self.readable() {
            return Err(CliError::new(
                "not_found",
                format!("Live run {} is over and its record is gone.", self.id),
            ));
        }
        let (epoch, found, lane, (whole, gaps)) = {
            let mut model = self.model();
            let lane = model.lane_line(&ask.line) && model.run.status != "ended";
            let whole = model.record_whole(&ask.line);
            (model.epoch, model.record_of(&ask.line), lane, whole)
        };
        let Some((kept, shown)) = found else {
            return Err(CliError::new(
                "not_found",
                format!("Live run {} shows no line {:?}.", self.id, ask.line),
            ));
        };
        let to = ask.to_ms.min(whole).max(0.0);
        let from = ask.from_ms.max(0.0).min(to);
        let mut answer = json!({"line": ask.line, "epoch": epoch, "shown_ms": model::round3(shown),
                                "from_ms": model::round3(from), "to_ms": model::round3(to)});
        if ask.epoch.is_some_and(|e| e != epoch) {
            answer["status"] = json!("stale");
            return Ok(answer);
        }
        if lane && ask.to_ms > shown + FOLLOWING_MS {
            // A view following a lane line as the run goes: the page draws
            // the model's buckets, which are sent ahead of the shown time,
            // and never redraws them from the record as it catches up.
            // Held for the window asked, so it is not asked again until the
            // view leaves it.
            answer["status"] = json!("too_many");
            answer["to_ms"] = json!(model::round3(ask.to_ms));
            return Ok(answer);
        }
        if let Some(at) = kept.stopped_at
            && to > at
        {
            answer["status"] = json!("not_kept");
            answer["kept_to_ms"] = json!(model::round3(at));
            return Ok(answer);
        }
        let window = kept
            .window(from, to, model::edges::WINDOW_MAX)
            .map_err(|e| {
                CliError::new("internal", format!("The run's record does not read: {e}"))
            })?;
        match window {
            model::edges::Window::TooMany { count } => {
                answer["status"] = json!("too_many");
                answer["count"] = json!(count);
            }
            model::edges::Window::Edges { level, edges } => {
                answer["status"] = json!("ok");
                answer["gaps"] = gaps
                    .iter()
                    .filter(|(a, b)| *b > from && *a < to)
                    .map(|(a, b)| json!([model::round3(a.max(from)), model::round3(b.min(to))]))
                    .collect();
                answer["level"] = json!(level);
                answer["count"] = json!(edges.len());
                answer["edges"] = edges
                    .iter()
                    .map(|(t, l)| json!([(t * 1e6).round() / 1e6, l]))
                    .collect();
            }
        }
        Ok(answer)
    }

    /// Do what the page commands, on `/live/<id>/command`: answered at
    /// once, the model then saying what came of it.
    pub fn command(self: &Arc<Self>, command: LiveCommand) -> Result<Value, CliError> {
        let id = command
            .id
            .clone()
            .unwrap_or_else(|| format!("t{}", self.commands.fetch_add(1, Ordering::Relaxed) + 1));
        let restarting = || {
            CliError::new(
                "restarting",
                "The board is restarting; send it again once it has.",
            )
        };
        if self.ended() {
            return Err(CliError::new("ended", "This live run is over."));
        }
        let epoch = self.model().epoch;
        if command.epoch.is_some_and(|e| e != epoch) {
            return Err(restarting());
        }
        let mut answer = json!({"ok": true, "id": id, "epoch": epoch});
        match command.op.as_str() {
            "press" | "release" | "set" => {
                if self.state().restarting() {
                    return Err(restarting());
                }
                let name = command.input.as_deref().unwrap_or_default();
                let (input, control, value) = {
                    let model = self.model();
                    let manifest = model.manifest();
                    let Some(input) = manifest.input(name) else {
                        let ids: Vec<&str> =
                            manifest.inputs.iter().map(|i| i.id.as_str()).collect();
                        return Err(CliError::new(
                            "bad_request",
                            if ids.is_empty() {
                                format!("There is no input {name:?}; this board has none.")
                            } else {
                                format!("There is no input {name:?}; there are {}.", ids.join(", "))
                            },
                        ));
                    };
                    let (control, value) = input
                        .control(&command.op, command.value.as_ref())
                        .map_err(|why| CliError::new("bad_request", why))?;
                    (input.id.clone(), control, value)
                };
                if self.action == Some(RunAction::Check) {
                    self.model()
                        .refused(Some(&input), Some(&id), "checking", CHECKING);
                    return Err(CliError::new("checking", CHECKING));
                }
                let control = {
                    let state = self.state();
                    let control = named(&state.controls, control);
                    if let Some(why) = refused(&state.controls, &control) {
                        return Err(CliError::new("bad_request", why));
                    }
                    control
                };
                self.model().pending(&input, &id, value);
                let (tx, rx) = oneshot::channel();
                if self.control.send((control, tx, Some(id.clone()))).is_err() {
                    self.model().refused(
                        Some(&input),
                        Some(&id),
                        "ended",
                        "This live run is over.",
                    );
                    return Err(CliError::new("ended", "This live run is over."));
                }
                let live = self.clone();
                tokio::spawn(async move {
                    if let Ok(Err(e)) = rx.await {
                        live.model()
                            .refused(Some(&input), Some(&id), &e.code, &e.message);
                    }
                });
            }
            "pause" | "resume" | "reset" => {
                if self.state().restarting() {
                    return Err(restarting());
                }
                let control = match command.op.as_str() {
                    "pause" => LiveControl::Pause,
                    "resume" => LiveControl::Resume,
                    _ => LiveControl::Reset,
                };
                let live = self.clone();
                tokio::spawn(async move {
                    if let Err(e) = live.control_as(control, Some(id.clone())).await {
                        live.model().refused(None, Some(&id), &e.code, &e.message);
                    }
                });
            }
            "stop" => self.stop("user-stop"),
            "extend" => {
                let ends_at = self.extend(command.add_s.unwrap_or(60))?;
                answer["ends_at"] = json!(ends_at);
            }
            other => {
                return Err(CliError::new(
                    "bad_request",
                    format!("There is no command {other:?}."),
                ));
            }
        }
        Ok(answer)
    }

    fn take_done(&self) -> Option<Box<Done>> {
        self.state().done.take()
    }

    /// Why the run ended and what was said about it, once it is over.
    fn ended_as(&self) -> Option<(String, String)> {
        let state = self.state();
        let ended = state.ended.as_ref()?;
        let text = |k: &str| ended[k].as_str().unwrap_or_default().to_string();
        Some((text("reason"), text("detail")))
    }
}

/// What asking for a live run came to.
pub enum Started {
    /// The board runs. The events are from its start; drop them when
    /// someone else will listen.
    Live(Arc<Live>, LiveEvents),
    /// Nothing runs: the build failed, there is nothing to check, or
    /// sim86 did not start the run. Posted as any run is, except a play
    /// run's, which posts nothing even when its build failed. (When sim86
    /// has no simulator free, nothing is posted: that is an error to try
    /// again on.)
    Posted(Box<Done>),
}

async fn posted(
    built: Built,
    outcome: crate::record::Outcome,
    action: Option<RunAction>,
) -> Result<Started, CliError> {
    let done = if action == Some(RunAction::Play) {
        built.unposted(outcome).await?
    } else {
        built.finish(outcome).await?
    };
    Ok(Started::Posted(Box::new(done)))
}

/// Start `built` as a live run that ter stops after `limit_s` seconds.
///
/// `action` is what the run is for. `Play`: the learner alone drives the
/// board, nothing is posted, a reset gets a fresh limit. `Check`: the
/// check drives it, learner inputs are refused, the run lasts at least
/// the check's window and stops once the verdicts are posted; a reset
/// starts the check again with a fresh limit. `None`: as before actions
/// were, scripted and posted, to the limit, a reset keeping the limit.
pub async fn start(
    mut built: Built,
    limit_s: u64,
    action: Option<RunAction>,
) -> Result<Started, CliError> {
    let Some(LiveParts {
        file,
        text,
        mut venue,
        elf,
        recording,
        ter,
    }) = built.live_parts()
    else {
        let outcome = built.on_venue()?;
        return posted(built, outcome, action).await;
    };
    let (text, elf, recording) = (text.to_string(), elf.to_path_buf(), recording.to_path_buf());
    let play = action == Some(RunAction::Play);
    let mut file = file.clone();
    // A setup time given as a range is picked anew for each run.
    let seed = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64);
    file.pick(seed);
    // A play run is the learner's own: no input of the check's reaches it.
    let stimuli = if play { Vec::new() } else { file.stimuli() };
    let file = file;
    let mut chip = ter.pins.clone();
    // On a board with several programmed parts, each board's pins under its
    // label too (`A.user_led` is `A.PA5`).
    for (label, _) in &venue.plan.boards {
        for (name, pin) in &ter.pins {
            chip.insert(format!("{label}.{name}"), format!("{label}.{pin}"));
        }
    }
    // The board's other wired pins, shown beside the checks' so the page's
    // logic analyzer has every pin the program drives.
    let read = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
    let board_json = read(&venue.board);
    let shown = sim86::wired(&board_json, &venue.plan);
    let pins_json = Path::new(PINS_FILE)
        .file_name()
        .map(|name| read(&venue.board.with_file_name(name)))
        .unwrap_or_default();
    // The model also has the data of the parts no line drives (a display,
    // a servo).
    let lined: Vec<String> = shown
        .iter()
        .cloned()
        .chain(venue.plan.watch.iter().map(|w| w.net.clone()))
        .collect();
    let mut data_parts = model::data_parts(&board_json, &venue.plan.mcu, &lined);
    data_parts.retain(|p| !venue.plan.programmed().contains(&p.as_str()));

    if let Err(e) = venue.prepare(&elf) {
        return posted(built, run::infra(&e), action).await;
    }
    let program = venue.program.clone().unwrap_or(elf);
    let request = sim86::absolute(&recording.join(REQUEST_FILE));
    let mut asked = venue.live_request(&stimuli, &program, LAST_RESORT_MS, &shown);
    if let Some(fields) = asked.as_object_mut() {
        fields.insert("data_parts".into(), json!(data_parts));
        if play {
            // Nothing is judged: the checked nets are only shown.
            let watched = fields.insert("watch".into(), json!([]));
            let mut show: Vec<Value> = fields["show"].as_array().cloned().unwrap_or_default();
            for net in watched
                .as_ref()
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if !show.contains(net) {
                    show.push(net.clone());
                }
            }
            fields.insert("show".into(), json!(show));
        }
    }
    let asked = serde_json::to_string_pretty(&asked).expect("the request serialises");
    let io = |what: &str, e: std::io::Error| {
        CliError::new(
            "io_error",
            format!("Could not {what} in {}: {e}", recording.display()),
        )
    };
    std::fs::write(&request, asked).map_err(|e| io("write the sim86 request", e))?;
    let errors =
        std::fs::File::create(recording.join(ERROR_LOG)).map_err(|e| io("keep sim86's log", e))?;

    let mut helper = venue
        .helper
        .command(&["live".into(), request.into()], Some(&recording));
    // Its own group: Ctrl-C in the terminal reaches ter only, which then
    // has the helper read the run back and stop it.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut helper, 0);
    let mut helper = tokio::process::Command::from(helper);
    helper
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors);
    let started_text = ter_telemetry::rfc3339_utc(SystemTime::now());
    let mut child = match helper.spawn() {
        Ok(child) => child,
        Err(e) => {
            let failure = Failure {
                kind: FailureKind::Missing,
                message: format!("could not run {}: {e}", venue.helper.python.display()),
            };
            return posted(built, run::infra(&venue.failure(&failure)), action).await;
        }
    };
    let stdin = child.stdin.take();
    let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();

    let mut said = String::new();
    let start_budget = patience("TER_LIVE_START_SECS", START_BUDGET);
    let began = tokio::time::timeout(start_budget, async {
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    said.push_str(&line);
                    said.push('\n');
                    match sim86::live_line(&line) {
                        Some(LiveLine::Started {
                            run,
                            signals,
                            controls,
                            onboard,
                            analog,
                        }) => break Ok((run, signals, controls, onboard, analog)),
                        Some(LiveLine::Done(Err(failure))) => break Err(failure),
                        _ => {}
                    }
                }
                _ => {
                    break Err(Failure {
                        kind: FailureKind::Helper,
                        message: "it stopped before the run started".into(),
                    });
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        Err(Failure {
            kind: FailureKind::Helper,
            message: format!(
                "sim86 did not start the run within {} s",
                start_budget.as_secs()
            ),
        })
    });
    let (sim86_run, signals, controls, onboard, analog) = match began {
        Ok(began) => began,
        Err(failure) => {
            // A closed pipe tells the helper to stop: a run it is still
            // making is stopped as soon as it exists. Only a helper that
            // does not answer to that is killed.
            drop(stdin);
            let stop_patience = patience("TER_LIVE_STOP_PATIENCE_SECS", STOP_PATIENCE);
            if tokio::time::timeout(stop_patience, child.wait())
                .await
                .is_err()
            {
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
            let _ = std::fs::write(recording.join(OUTPUT_LOG), &said);
            let _ = std::fs::remove_file(recording.join(FIRMWARE));
            if failure.kind == FailureKind::Busy {
                return Err(CliError::new(
                    "no_capacity",
                    "sim86 has no free capacity right now. Try again in a minute.",
                ));
            }
            return posted(built, run::infra(&venue.failure(&failure)), action).await;
        }
    };

    let nets = page_names(&venue.plan, &shown, &chip, &pins_json, &signals);
    let mut setup = sim86::setup_controls(&stimuli, &venue.plan.buttons);
    for step in setup.iter_mut().filter(|s| s.event == "input") {
        let text = |k: &str| step.data[k].as_str().unwrap_or_default().to_string();
        step.data["name"] = json!(input_named(&controls, &text("part"), &text("name")));
    }

    let checked: Vec<String> = venue.plan.watch.iter().map(|w| w.pin.clone()).collect();
    let manifest = model::manifest(&model::Sources {
        venue: "sim86",
        exercise: None,
        board_json: &board_json,
        mcu: &venue.plan.mcu,
        nets: &nets,
        checked: &checked,
        pins_json: &pins_json,
        chip: &chip,
        labels: &file.labels,
        controls: &controls,
        onboard: &onboard,
        analog: &analog,
        live_inputs: file.live_inputs.as_deref(),
        boards: &venue.plan.boards,
    });

    let started_at = unix_ms();
    let limit_s = limit_of(limit_s, action, file.timeout_ms, file.run_minutes);
    let ends_at = started_at + limit_s * 1_000;
    let (events, _) = broadcast::channel(4096);
    let (stop, stop_rx) = mpsc::unbounded_channel();
    let (control, control_rx) = mpsc::unbounded_channel();
    let (over_tx, over) = watch::channel(false);
    let live = Arc::new(Live {
        id: new_id(),
        started_at,
        helper: venue.helper.clone(),
        state: Mutex::new(State::new(sim86_run, ends_at, controls.clone(), started_at)),
        events,
        stop,
        control,
        over,
        model: Arc::new(Mutex::new(Model::new(manifest, ends_at))),
        began: Instant::now(),
        exercise: OnceLock::new(),
        commands: AtomicU64::new(0),
        action,
        wiring: (board_json.clone(), pins_json.clone()),
    });
    live.model().set_action(action.map(RunAction::as_str));
    live.model().keep_edges(venue.run_dir.join("live-edges"));
    let first = live.listen().expect("a run that has just started");
    tick_model(Arc::downgrade(&live));
    tokio::spawn(
        Drive {
            live: live.clone(),
            built: Some(built),
            spare: None,
            firmware: recording.join(FIRMWARE),
            controls,
            venue,
            child,
            stdin,
            lines,
            stop_rx,
            control_rx,
            asked: BTreeMap::new(),
            text,
            file,
            stimuli,
            setup,
            setup_told: 0,
            started_text,
            nets,
            tape: tape(&said),
            said,
            board: BoardTime::default(),
            limit_s,
            pictures: BTreeMap::new(),
        }
        .planned()
        .run(over_tx),
    );
    Ok(Started::Live(live, first))
}

/// How long a run lasts before it is extended, in s: a check run at least
/// its window and half a minute more, so the limit never cuts the check
/// short. When the check file says a run takes `run_minutes` (two boards
/// in the simulator), every run at least that and a minute more.
fn limit_of(
    limit_s: u64,
    action: Option<RunAction>,
    timeout_ms: u64,
    run_minutes: Option<u64>,
) -> u64 {
    let limit_s = match action {
        Some(RunAction::Check) => limit_s.max(timeout_ms.div_ceil(1_000) + CHECK_MARGIN_S),
        _ => limit_s,
    };
    let limit_s = match run_minutes {
        Some(minutes) => limit_s.max(minutes * 60 + RUN_MARGIN_S),
        None => limit_s,
    };
    limit_s.min(LIVE_CAP_S)
}

/// What a run with `run_minutes` has beyond them.
const RUN_MARGIN_S: u64 = 60;

/// What a check run's limit has beyond its window.
const CHECK_MARGIN_S: u64 = 30;

/// The file `TER_LIVE_TAPE` names, with what the helper said before the
/// run started, as come at time 0.
fn tape(said: &str) -> Option<std::fs::File> {
    use std::io::Write;
    let path = std::env::var_os("TER_LIVE_TAPE")?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()?;
    for line in said.lines() {
        let _ = writeln!(file, "{}", json!({"w": 0.0, "line": line}));
    }
    Some(file)
}

/// Move the model's shown clock on, about 30 times a second, until the
/// run is over and all of it shown.
fn tick_model(live: Weak<Live>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(MODEL_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let Some(live) = live.upgrade() else { break };
            let now = live.now();
            let mut model = live.model();
            model.tick(now);
            if model.run.status == "ended" {
                break;
            }
        }
    });
}

/// The name `part`'s input `name` has among the controls: `name`, or the
/// input that lists it in `was`, its name before sim86 renamed it.
fn input_named(controls: &[Value], part: &str, name: &str) -> String {
    let inputs = || {
        controls
            .iter()
            .filter(|p| p["id"] == part)
            .filter_map(|p| p["controls"].as_array())
            .flatten()
            .filter(|c| c["kind"] == "input")
    };
    if inputs().any(|c| c["name"] == name) {
        return name.to_string();
    }
    inputs()
        .find(|c| {
            c["was"]
                .as_array()
                .is_some_and(|was| was.iter().any(|w| w == name))
        })
        .and_then(|c| c["name"].as_str())
        .unwrap_or(name)
        .to_string()
}

/// The helper's line that types `text` into `port` (the console's receive
/// pin when none) at `baud` (115200 when none), on the board of
/// `board_json` and `pins_json`, or why it cannot.
fn type_line(
    board_json: &str,
    pins_json: &str,
    text: &str,
    port: Option<&str>,
    baud: Option<u32>,
) -> Result<Value, String> {
    let port = port.unwrap_or(ter_check::spec::CONSOLE_RX);
    let names: Vec<String> = serde_json::from_str::<BTreeMap<String, Value>>(pins_json)
        .unwrap_or_default()
        .into_keys()
        .collect();
    if !names.iter().any(|n| n == port) {
        return Err(format!(
            "This exercise has no pin named {port} to type into (its pins: {}).",
            names.join(", ")
        ));
    }
    let ports =
        sim86::typing(board_json, pins_json, &[port.to_string()]).map_err(|e| e.to_string())?;
    let net = ports
        .get(port)
        .ok_or_else(|| format!("{port} is not wired to the board."))?;
    let steps: Vec<Value> = uart::steps(&uart::unescape(text), baud.unwrap_or(uart::DEFAULT_BAUD))
        .into_iter()
        .map(|(ns, level)| json!([ns, level.as_str()]))
        .collect();
    Ok(json!({"do": "type", "pin": port, "net": net, "steps": steps}))
}

/// `control` with an input set by its old name set by its new one.
fn named(controls: &[Value], control: LiveControl) -> LiveControl {
    match control {
        LiveControl::Input { part, name, value } => LiveControl::Input {
            name: input_named(controls, &part, &name),
            part,
            value,
        },
        other => other,
    }
}

/// The value of `part`'s input `name` among the controls, as it is set.
fn set_control(controls: &mut [Value], part: &str, name: &str, value: &Value) {
    let set = controls
        .iter_mut()
        .filter(|p| p["id"] == part)
        .filter_map(|p| p["controls"].as_array_mut())
        .flatten()
        .find(|c| c["kind"] == "input" && c["name"] == name);
    if let Some(control) = set {
        control["value"] = value.clone();
    }
}

/// A going run and everything that follows it to its end.
struct Drive {
    live: Arc<Live>,
    /// The run to post, until it is.
    built: Option<Built>,
    /// The same run again, kept when the first is posted, for a reset.
    spare: Option<Built>,
    /// The program sim86 was given, in the first run folder: the helper
    /// uploads it again on a reset.
    firmware: std::path::PathBuf,
    /// The parts the page can change, as the board starts.
    controls: Vec<Value>,
    venue: Sim86,
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Lines<BufReader<ChildStdout>>,
    stop_rx: mpsc::UnboundedReceiver<&'static str>,
    control_rx: mpsc::UnboundedReceiver<Asked>,
    /// What the helper was asked and has not answered yet, by the id it
    /// was asked under, and who waits for the answer: nobody for an input
    /// or an event, which the page is answered at once and told of on the
    /// stream once it is done.
    asked: BTreeMap<u64, (LiveControl, Option<Reply>, Option<String>)>,
    /// check.yaml, and as read.
    text: String,
    file: ter_check::CheckFile,
    stimuli: Vec<Stimulus>,
    /// check.yaml's own presses, releases and sets, which sim86 does from
    /// the scenario, and how many of them the page has been told of.
    setup: Vec<SetupControl>,
    setup_told: usize,
    started_text: String,
    nets: BTreeMap<String, (String, Option<String>)>,
    /// What the helper printed, less the pins, the serial lines and the
    /// board's time.
    said: String,
    board: BoardTime,
    /// Where each line the helper prints is kept with when it came, when
    /// `TER_LIVE_TAPE` names a file: what the model's replay tests read.
    tape: Option<std::fs::File>,
    /// The run's limit, in s, which a reset of a run with an action
    /// starts afresh.
    limit_s: u64,
    /// The picture each display part was last said to show.
    pictures: BTreeMap<String, Value>,
}

/// Ends the run for whoever follows it, whatever happens to the task
/// that drives it: a task that panics ends it as a sim86 error.
struct Ending {
    live: Arc<Live>,
    over: Option<watch::Sender<bool>>,
}

impl Ending {
    fn end(&mut self, reason: &str, detail: &str) {
        let Some(over) = self.over.take() else {
            return;
        };
        eprintln!("Live run {} ended: {reason}", self.live.id);
        let data = json!({"reason": reason, "detail": detail});
        {
            let mut state = self.live.state();
            state.ended = Some(data.clone());
            state.ended_at = Some(Instant::now());
            self.live.send("ended", data);
        }
        self.live.model().ended(reason, detail);
        let _ = over.send(true);
    }
}

impl Drop for Ending {
    fn drop(&mut self) {
        self.end("sim-error", "ter stopped following the run");
    }
}

impl Drive {
    /// Put check.yaml's own presses, releases and sets in the model, at
    /// the board times sim86 does them: as the board starts, and again
    /// when it starts again.
    fn planned(mut self) -> Self {
        if self.live.action == Some(RunAction::Play) {
            drop(self.built.take());
        }
        self.planned_again();
        self
    }

    fn planned_again(&self) {
        let mut model = self.live.model();
        for step in &self.setup {
            let text = |k: &str| step.data[k].as_str().unwrap_or_default().to_string();
            let control = match step.event {
                "input" => LiveControl::Input {
                    part: text("part"),
                    name: text("name"),
                    value: step.data["value"].clone(),
                },
                _ => LiveControl::Action {
                    part: text("part"),
                    action: text("action"),
                },
            };
            model.heard_control(&control, step.at_ms as f64, None);
        }
    }

    async fn run(mut self, over: watch::Sender<bool>) {
        let mut ending = Ending {
            live: self.live.clone(),
            over: Some(over),
        };
        let stop_patience = patience("TER_LIVE_STOP_PATIENCE_SECS", STOP_PATIENCE);
        let post_patience = patience("TER_LIVE_POST_SECS", POST_PATIENCE);
        let pause_cap = patience("TER_LIVE_PAUSE_SECS", Duration::from_secs(PAUSE_CAP_S));
        let mut next_id: u64 = 0;
        // The checks being posted: the site may be slow, and the run is
        // still followed and stopped meanwhile.
        let mut posting: Option<tokio::task::JoinHandle<Value>> = None;
        let mut began = Instant::now();
        let mut tick = tokio::time::interval(TIME_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut program = ProgramLines::new(&self.venue.plan);
        let mut asked: Option<(&'static str, Instant)> = None;
        let mut sim_reason = None;
        let mut failure = None;
        loop {
            let stop = tokio::select! {
                line = self.lines.next_line() => {
                    let Ok(Some(line)) = line else { break };
                    if let Some(tape) = self.tape.as_mut() {
                        use std::io::Write;
                        let _ = writeln!(tape, "{}", json!({"w": self.live.now(), "line": line}));
                    }
                    match sim86::live_line(&line) {
                        Some(LiveLine::Gap { net, from_ns, to_ns }) => {
                            self.live
                                .model()
                                .heard_gap(&net, from_ns as f64 / 1e6, to_ns as f64 / 1e6);
                        }
                        Some(LiveLine::Lane { nets }) => {
                            self.live.model().heard_lane(&nets);
                        }
                        Some(LiveLine::Bucket { net, from_ns, to_ns, edges, rises, duty, start, level, changes, hz }) => {
                            let now = self.live.now();
                            let changes: Option<Vec<(f64, u8)>> = changes
                                .map(|c| c.into_iter().map(|(t, l)| (t as f64 / 1e6, l)).collect());
                            self.live.model().heard_bucket(
                                now,
                                &net,
                                from_ns as f64 / 1e6,
                                to_ns as f64 / 1e6,
                                edges,
                                rises,
                                duty,
                                start,
                                level,
                                changes.as_deref(),
                                hz,
                            );
                        }
                        Some(LiveLine::Pin { t_ns, net, level, volts, late, record }) => {
                            self.setup_upto(t_ns as f64 / 1e6);
                            let now = self.live.now();
                            if record {
                                self.live.model().heard_record(now, &net, t_ns as f64 / 1e6, level);
                            } else {
                                self.live
                                    .model()
                                    .heard_edge(now, &net, t_ns as f64 / 1e6, level, volts, late);
                            }
                            // A net left out as a pin already shown is not sent.
                            if let Some((name, pin)) = self.nets.get(&net).cloned() {
                                let mut event = json!({
                                    "t_ms": t_ns as f64 / 1e6,
                                    "pin": pin.unwrap_or_else(|| name.clone()),
                                    "name": name, "net": net, "level": level,
                                });
                                // Only an analog net has volts.
                                if let Some(volts) = volts {
                                    event["volts"] = json!(volts);
                                }
                                self.live.send("pin", event);
                            }
                        }
                        Some(LiveLine::Serial { t_ms, source, line }) => {
                            let plain = ter_telemetry::strip_ansi(&line);
                            if program.take(t_ms, &source, &line) && !plain.is_empty() {
                                let board = program.board(&source);
                                let now = self.live.now();
                                self.live.model().heard_serial(now, t_ms, &plain, board.as_deref());
                                let mut event = json!({"t_ms": t_ms, "line": plain});
                                if let Some(board) = board {
                                    event["board"] = json!(board);
                                }
                                self.live.send("serial", event);
                            }
                        }
                        Some(LiveLine::Time { t_ns, behind }) => {
                            self.setup_upto(t_ns as f64 / 1e6);
                            self.board.heard(t_ns as f64 / 1e6);
                            let now = self.live.now();
                            let behind = behind
                                .into_iter()
                                .map(|(net, t)| (net, t as f64 / 1e6))
                                .collect();
                            let mut model = self.live.model();
                            model.heard_time(now, t_ns as f64 / 1e6);
                            model.heard_behind(&behind);
                        }
                        Some(LiveLine::Data { part, t_ms, state }) => {
                            if let Some(frame) = model::display_frame(&part, t_ms, &state)
                                && self.pictures.get(&part) != Some(&frame["rows"])
                            {
                                self.pictures.insert(part.clone(), frame["rows"].clone());
                                self.live.send("display", frame);
                            }
                            let now = self.live.now();
                            self.live.model().heard_part(now, &part, t_ms, state);
                        }
                        other => {
                            self.said.push_str(&line);
                            self.said.push('\n');
                            match other {
                                Some(LiveLine::Recording(_)) if self.live.action == Some(RunAction::Play) => {}
                                Some(LiveLine::Part(_)) if self.live.action == Some(RunAction::Play) => {}
                                Some(LiveLine::Recording(answer)) => {
                                    if let Some(p) = self.post(&answer, began.elapsed(), post_patience) {
                                        posting = Some(p);
                                    }
                                }
                                // What the board did so far: posted at once
                                // when it already decides the checks, as a
                                // pin too fast to read may keep the rest of
                                // the run from ever being read back.
                                Some(LiveLine::Part(mut answer)) => {
                                    answer.cut = Some(sim86::CUT_CHECKED.into());
                                    let done = self.built.is_some()
                                        && self
                                            .venue
                                            .recording(&answer, &self.stimuli, self.started_text.clone())
                                            .is_ok_and(|rec| ter_check::decided(&self.file, &rec) == Decision::Done);
                                    if done && let Some(p) = self.post(&answer, began.elapsed(), post_patience) {
                                        posting = Some(p);
                                    }
                                }
                                Some(LiveLine::Ended { reason }) => sim_reason = Some(reason),
                                Some(LiveLine::Done(done)) => failure = done.err(),
                                Some(LiveLine::Reply { id, answer }) => {
                                    if self.answered(id, answer, pause_cap, asked.is_some()) {
                                        // A new board from its time 0: what
                                        // the old one did is not its own.
                                        program = ProgramLines::new(&self.venue.plan);
                                        self.board = BoardTime::default();
                                        self.setup_told = 0;
                                        self.pictures.clear();
                                        began = Instant::now();
                                        sim_reason = None;
                                        // The old run's post goes on, unsent.
                                        drop(posting.take());
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    None
                }
                checks = async { posting.as_mut().expect("posting").await }, if posting.is_some() => {
                    posting = None;
                    let checks = checks.unwrap_or_else(|e| unposted(&e.to_string()));
                    self.live.model().scored(&checks, self.file.timeout_ms as f64);
                    self.live.send("checks", checks);
                    // A check run is over once it is judged.
                    (self.live.action == Some(RunAction::Check)).then_some("checked")
                }
                Some(reason) = self.stop_rx.recv() => Some(reason),
                Some((control, reply, cmd)) = self.control_rx.recv() => {
                    match (&asked, self.stdin.as_mut()) {
                        (None, Some(stdin)) => {
                            next_id += 1;
                            let what = match &control {
                                LiveControl::Pause => json!({"do": "pause"}),
                                LiveControl::Resume => json!({"do": "resume"}),
                                LiveControl::Reset => json!({"do": "reset"}),
                                LiveControl::Input { part, name, value } => {
                                    json!({"do": "input", "part": part, "name": name, "value": value})
                                }
                                LiveControl::Action { part, action } => {
                                    json!({"do": "action", "part": part, "action": action})
                                }
                                // Checked when it was asked, against the
                                // same wiring.
                                LiveControl::Type { text, port, baud } => self
                                    .live
                                    .typed_line(text, port.as_deref(), *baud)
                                    .unwrap_or_else(|why| json!({"do": "type", "refused": why})),
                            };
                            let mut line = what;
                            line["id"] = json!(next_id);
                            let line = format!("{line}\n");
                            if stdin.write_all(line.as_bytes()).await.is_ok() && stdin.flush().await.is_ok() {
                                let reply = match &control {
                                    LiveControl::Input { part, name, value } => {
                                        let _ = reply.send(Ok(json!({"ok": true, "accepted": next_id,
                                            "part": part, "name": name, "value": value})));
                                        None
                                    }
                                    LiveControl::Action { part, action } => {
                                        let _ = reply.send(Ok(json!({"ok": true, "accepted": next_id,
                                            "part": part, "action": action})));
                                        None
                                    }
                                    LiveControl::Type { text, port, baud } => {
                                        let _ = reply.send(Ok(json!({"ok": true, "accepted": next_id,
                                            "text": text, "port": port, "baud": baud})));
                                        None
                                    }
                                    LiveControl::Reset => {
                                        let mut state = self.live.state();
                                        // The time paused so far counts as
                                        // paused; the restart is its own.
                                        state.unpause();
                                        state.restarting = Some(Instant::now());
                                        drop(state);
                                        self.live.model().restarting();
                                        self.live.send("restarting", json!({}));
                                        Some(reply)
                                    }
                                    _ => Some(reply),
                                };
                                self.asked.insert(next_id, (control, reply, cmd));
                            } else {
                                let _ = reply.send(Err(CliError::new("ended", "This live run is over.")));
                            }
                        }
                        _ => {
                            let _ = reply.send(Err(CliError::new("ended", "This live run is ending.")));
                        }
                    }
                    None
                }
                _ = tick.tick() => match asked {
                    Some((_, at)) if at.elapsed() > stop_patience => {
                        let _ = self.child.start_kill();
                        break;
                    }
                    Some(_) => None,
                    None => {
                        let state = self.live.state();
                        let restarting = state.restarting();
                        let paused_out = !restarting
                            && state.paused.is_some()
                            && state.paused_for() >= u64::try_from(pause_cap.as_millis()).unwrap_or(u64::MAX);
                        if paused_out || (!restarting && state.paused.is_none() && unix_ms() >= state.ends_at) {
                            Some("limit")
                        } else if state.listeners == 0 && state.alone_since.elapsed() >= unwatched() {
                            Some("page-gone")
                        } else {
                            if state.paused.is_none()
                                && !restarting
                                && let Some(data) = self.board.due(Instant::now())
                            {
                                self.live.send("time", data);
                            }
                            None
                        }
                    }
                },
            };
            if let (Some(reason), None) = (stop, asked) {
                asked = Some((reason, Instant::now()));
                // The helper stops the sim86 run at once; a closed pipe
                // tells it the same.
                if let Some(mut stdin) = self.stdin.take() {
                    let _ = stdin.write_all(b"stop\n").await;
                    let _ = stdin.flush().await;
                }
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(10), self.child.wait()).await;
        let _ = std::fs::write(self.venue.run_dir.join(OUTPUT_LOG), &self.said);
        let _ = std::fs::remove_file(&self.firmware);

        // Checks still being posted come before the end; the post has a
        // limit of its own.
        if let Some(posting) = posting.take() {
            let checks = posting.await.unwrap_or_else(|e| unposted(&e.to_string()));
            self.live
                .model()
                .scored(&checks, self.file.timeout_ms as f64);
            self.live.send("checks", checks);
        }
        // A run that ended before the check's time was up is not an
        // attempt: it is dropped unposted.
        drop(self.built.take());
        let (reason, detail) = ended_as(asked.map(|(reason, _)| reason), failure, sim_reason);
        if let Some(data) = self.board.last(Instant::now()) {
            self.live.send("time", data);
        }
        ending.end(reason, &detail);
    }

    /// Tell the page of check.yaml's presses, releases and sets the board
    /// has reached by `t_ms`, in the words it is told of its own, at the
    /// board time sim86 does each: before a pin change of that time or
    /// later, so the page has them in order with what they bring about.
    fn setup_upto(&mut self, t_ms: f64) {
        while let Some(step) = self.setup.get(self.setup_told) {
            let at_ms = step.at_ms as f64;
            if at_ms > t_ms {
                break;
            }
            self.setup_told += 1;
            let mut data = step.data.clone();
            data["t_ms"] = json!(at_ms);
            data["by"] = json!("check");
            if step.event == "input" {
                let text = |k: &str| data[k].as_str().unwrap_or_default().to_string();
                let (part, name) = (text("part"), text("name"));
                set_control(
                    &mut self.live.state().controls,
                    &part,
                    &name,
                    &data["value"],
                );
            }
            self.live.send(step.event, data);
        }
    }

    /// What the helper answered to what it was asked under `id`: the board
    /// paused, resumed or reset, an input set or an event sent, said on the
    /// stream, and the answer to the page if it waits for one. True when
    /// the board is a new one from its time 0. `ending` when the run is
    /// being stopped, so what sim86 no longer does is not its failure.
    fn answered(
        &mut self,
        id: u64,
        answer: Result<Value, String>,
        pause_cap: Duration,
        ending: bool,
    ) -> bool {
        let Some((control, reply, cmd)) = self.asked.remove(&id) else {
            return false;
        };
        let typed = matches!(control, LiveControl::Type { .. });
        if matches!(control, LiveControl::Reset) {
            let mut state = self.live.state();
            if let Some(since) = state.restarting.take() {
                let took = u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX);
                state.ends_at = state.ends_at.saturating_add(took);
            }
            if self.live.action.is_some() && answer.is_ok() {
                // A fresh limit from the new board's start, pauses and
                // extensions of the old one forgotten.
                let now = unix_ms();
                state.limit_from = now;
                state.paused_ms = 0;
                state.ends_at = now.saturating_add(self.limit_s * 1_000);
            }
            drop(state);
            // What was asked of the old board and not done on it is not
            // done on the new one.
            let before: Vec<u64> = self.asked.range(..id).map(|(k, _)| *k).collect();
            for old in before {
                if let Some((old_control, reply, old_cmd)) = self.asked.remove(&old) {
                    let message = "the board restarted before it was done";
                    if matches!(old_control, LiveControl::Type { .. }) {
                        self.live.model().type_refused(old, "restarting", message);
                    }
                    if let Some(old_cmd) = &old_cmd {
                        self.live
                            .model()
                            .refused(None, Some(old_cmd), "restarting", message);
                    }
                    match reply {
                        Some(reply) => {
                            let _ = reply.send(Err(CliError::new("restarting", message)));
                        }
                        None => self.live.send(
                            "refused",
                            json!({"id": old, "code": "restarting", "message": message}),
                        ),
                    }
                }
            }
        }
        let mut reset = false;
        let answer = match answer {
            Ok(line) => {
                let t_ms = line["t_ns"].as_u64().unwrap_or(0) as f64 / 1e6;
                let mut state = self.live.state();
                match control {
                    LiveControl::Pause => {
                        if state.paused.is_none() {
                            let left = u64::try_from(pause_cap.as_millis())
                                .unwrap_or(u64::MAX)
                                .saturating_sub(state.paused_ms);
                            let data = json!({"t_ms": t_ms, "pause_ends_at": unix_ms().saturating_add(left)});
                            state.paused = Some((Instant::now(), data.clone()));
                            self.live
                                .send("time", self.board.sent_at(t_ms, Instant::now()));
                            self.live
                                .model()
                                .paused(t_ms, unix_ms().saturating_add(left));
                            self.live.send("paused", data);
                        }
                        let (_, data) = state.paused.as_ref().expect("paused");
                        let mut answer = data.clone();
                        answer["ok"] = json!(true);
                        answer["t_ms"] = json!(t_ms);
                        Ok(answer)
                    }
                    LiveControl::Resume => {
                        if state.unpause() {
                            let now = self.live.now();
                            self.live.model().resumed(now, state.ends_at);
                            self.live
                                .send("resumed", json!({"t_ms": t_ms, "ends_at": state.ends_at}));
                            self.live.send("limit", json!({"ends_at": state.ends_at}));
                        }
                        Ok(json!({"ok": true, "t_ms": t_ms, "ends_at": state.ends_at}))
                    }
                    LiveControl::Reset => {
                        reset = true;
                        let run = line["run"].as_str().unwrap_or_default().to_string();
                        state.run = run.clone();
                        // The new board runs from the start, its parts as
                        // they start.
                        state.unpause();
                        state.controls = self.controls.clone();
                        drop(state);
                        self.renew();
                        self.live.model().reset(self.live.ends_at());
                        self.planned_again();
                        let data = json!({"run": run, "ends_at": self.live.ends_at()});
                        self.live.send("reset", data.clone());
                        self.live.send("controls", json!({"parts": self.controls}));
                        let mut answer = data;
                        answer["ok"] = json!(true);
                        Ok(answer)
                    }
                    LiveControl::Input { part, name, value } => {
                        set_control(&mut state.controls, &part, &name, &value);
                        let done = LiveControl::Input {
                            part: part.clone(),
                            name: name.clone(),
                            value: value.clone(),
                        };
                        self.live.model().heard_control(&done, t_ms, cmd.clone());
                        let data = json!({"id": id, "part": part, "name": name, "value": value, "t_ms": t_ms});
                        self.live.send("input", data.clone());
                        let mut answer = data;
                        answer["ok"] = json!(true);
                        Ok(answer)
                    }
                    LiveControl::Action { part, action } => {
                        let done = LiveControl::Action {
                            part: part.clone(),
                            action: action.clone(),
                        };
                        self.live.model().heard_control(&done, t_ms, cmd.clone());
                        let data = json!({"id": id, "part": part, "action": action, "t_ms": t_ms});
                        self.live.send("action", data.clone());
                        let mut answer = data;
                        answer["ok"] = json!(true);
                        Ok(answer)
                    }
                    LiveControl::Type { text, port, baud } => {
                        drop(state);
                        self.live.model().heard_typed(t_ms, &text, id);
                        let port = port.unwrap_or_else(|| ter_check::spec::CONSOLE_RX.to_string());
                        let baud = baud.unwrap_or(uart::DEFAULT_BAUD);
                        let data = json!({"id": id, "text": text, "port": port, "baud": baud, "t_ms": t_ms});
                        self.live.send("type", data.clone());
                        let mut answer = data;
                        answer["ok"] = json!(true);
                        Ok(answer)
                    }
                }
            }
            // The run is ending: the page is told so by `ended`.
            Err(_) if ending || self.stdin.is_none() => {
                Err(CliError::new("ended", "This live run is ending."))
            }
            Err(message) => Err(CliError::new(
                "venue_unavailable",
                format!("sim86 did not do it: {message}."),
            )),
        };
        match reply {
            Some(reply) => {
                let _ = reply.send(answer);
            }
            None => {
                if let Err(e) = answer {
                    if typed {
                        self.live.model().type_refused(id, &e.code, &e.message);
                    }
                    if let Some(cmd) = &cmd {
                        self.live
                            .model()
                            .refused(None, Some(cmd), &e.code, &e.message);
                    }
                    self.live.send(
                        "refused",
                        json!({"id": id, "code": e.code, "message": e.message}),
                    );
                }
            }
        }
        reset
    }

    /// The run to post for a board started again: the one not posted yet,
    /// whose window had not run, else the posted one's twin in a run
    /// folder of its own. What the helper said so far stays with the run
    /// it was said of.
    fn renew(&mut self) {
        let _ = std::fs::write(self.venue.run_dir.join(OUTPUT_LOG), &self.said);
        self.said.clear();
        if self.built.is_some() {
            return;
        }
        let Some(mut built) = self.spare.take() else {
            return;
        };
        match built.afresh() {
            Ok(folder) => {
                self.venue.run_dir = folder.to_path_buf();
                self.built = Some(built);
            }
            Err(e) => eprintln!(
                "The reset of live run {} will not be posted: {}",
                self.live.id, e.message
            ),
        }
    }

    /// Post the run, once: the first recording that decides it.
    fn post(
        &mut self,
        answer: &Answer,
        ran: Duration,
        patience: Duration,
    ) -> Option<tokio::task::JoinHandle<Value>> {
        let mut built = self.built.take()?;
        self.spare = built
            .again()
            .inspect_err(|e| {
                eprintln!(
                    "A reset of live run {} will not be posted: {}",
                    self.live.id, e.message
                )
            })
            .ok();
        built.ran(ran, "on sim86");
        Some(self.checks(built, answer, patience))
    }

    /// Judge the run from the recording the helper read back, and post
    /// it: the `checks` event, which is what `/run` answers for the same
    /// run, once the site has it or has not answered within `patience`.
    fn checks(
        &self,
        built: Built,
        answer: &Answer,
        patience: Duration,
    ) -> tokio::task::JoinHandle<Value> {
        let _ = std::fs::write(self.venue.run_dir.join(OUTPUT_LOG), &self.said);
        let recorded = self
            .venue
            .recording(answer, &self.stimuli, self.started_text.clone());
        let outcome = match recorded {
            Ok(rec) => run::judge(&rec, &self.text, &self.venue.run_dir),
            Err(failure) => Ok(run::infra(&self.venue.failure(&failure))),
        };
        let live = self.live.clone();
        tokio::spawn(async move {
            match outcome {
                Ok(outcome) => match tokio::time::timeout(patience, built.finish(outcome)).await {
                    Ok(done) => checks_of(&live, done),
                    Err(_) => json!({"error": {"code": "network_error", "message": format!(
                        "The site did not answer within {} s, so the run may not be recorded there.",
                        patience.as_secs()
                    )}}),
                },
                Err(e) => json!({"error": {"code": e.code, "message": e.message}}),
            }
        })
    }
}

/// A net as sim86 names it, to `(name, pin)`: the name check.yaml or the
/// board gives it, and the chip's name for it when ter has one, which is
/// what the page keys its levels and rows by.
///
/// The nets `plan` watches keep their check names and ter.toml's chip
/// names. Each net in `shown` is a pin of the programmed part, named by
/// its chip signal: ter.toml's name for a pins.json entry on that net,
/// else sim86's (`signals`), else the board's own pin name. A net whose
/// pin is already there under another net or name is left out, so no pin
/// is sent twice.
fn page_names(
    plan: &Plan,
    shown: &[String],
    chip: &BTreeMap<String, String>,
    pins_json: &str,
    signals: &BTreeMap<String, String>,
) -> BTreeMap<String, (String, Option<String>)> {
    // ter.toml's chip names, by the net pins.json puts each name on.
    let by_net: BTreeMap<String, String> =
        serde_json::from_str::<BTreeMap<String, Value>>(pins_json)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(name, net)| Some((net.as_str()?.to_string(), chip.get(&name)?.clone())))
            .collect();
    // A programmed part's pin on `net`, and the label it is shown under
    // (`A.`, or nothing with one programmed part).
    let board_pin = |net: &str| -> Option<(String, String)> {
        let (part, pin) = net.split_once('.')?;
        if plan.boards.is_empty() {
            return (part == plan.mcu).then(|| (String::new(), pin.to_string()));
        }
        let (label, _) = plan.boards.iter().find(|(_, p)| p == part)?;
        Some((format!("{label}."), pin.to_string()))
    };
    // The chip signal a pin of the programmed part is, when ter knows it.
    let signal = |net: &str, (label, pin): &(String, String)| {
        by_net
            .get(net)
            .cloned()
            .or_else(|| signals.get(pin).map(|s| format!("{label}{s}")))
    };

    let mut nets: BTreeMap<String, (String, Option<String>)> = plan
        .watch
        .iter()
        .map(|w| (w.net.clone(), (w.pin.clone(), chip.get(&w.pin).cloned())))
        .collect();
    // Every name a pin is already sent or known under.
    let mut taken: Vec<String> = Vec::new();
    for (net, (name, pin)) in &nets {
        taken.push(pin.clone().unwrap_or_else(|| name.clone()));
        if let Some(at) = board_pin(net) {
            taken.extend(signal(net, &at));
            taken.push(format!("{}{}", at.0, at.1));
        }
    }
    for net in shown {
        let Some(at) = board_pin(net) else { continue };
        let signal = signal(net, &at);
        let on = format!("{}{}", at.0, at.1);
        let page = signal.clone().unwrap_or_else(|| on.clone());
        if nets.contains_key(net) || taken.contains(&page) || taken.contains(&on) {
            continue;
        }
        taken.push(page);
        taken.push(on.clone());
        nets.insert(net.clone(), (on, signal));
    }
    nets
}

/// Why the page may not ask `control` of a board whose parts are
/// `parts`, as the `controls` event gives them; `None` when it may.
fn refused(parts: &[Value], control: &LiveControl) -> Option<String> {
    let (part, kind, what) = match control {
        LiveControl::Input { part, .. } => (part, "input", "an input"),
        LiveControl::Action { part, .. } => (part, "action", "events"),
        _ => return None,
    };
    let of = |p: &Value| -> Vec<Value> {
        p["controls"]
            .as_array()
            .map(|c| c.iter().filter(|c| c["kind"] == kind).cloned().collect())
            .unwrap_or_default()
    };
    let named = |v: &[Value], key: &str| -> String {
        v.iter()
            .filter_map(|c| c[key].as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let takes: Vec<Value> = parts
        .iter()
        .filter(|p| !of(p).is_empty())
        .cloned()
        .collect();
    let Some(found) = takes.iter().find(|p| p["id"] == part.as_str()) else {
        return Some(if takes.is_empty() {
            format!("No part of this board takes {what}.")
        } else {
            format!(
                "No part {part:?} of this board takes {what}; these do: {}.",
                named(&takes, "id")
            )
        });
    };
    let controls = of(found);
    match control {
        LiveControl::Input { name, value, .. } => {
            let Some(spec) = controls.iter().find(|c| c["name"] == name.as_str()) else {
                return Some(format!(
                    "{part} has no input {name:?}; it has {}.",
                    named(&controls, "name")
                ));
            };
            let axes = spec["axes"]
                .as_array()
                .map(Vec::len)
                .or_else(|| spec["axes"].as_u64().and_then(|n| usize::try_from(n).ok()));
            let values: Vec<f64> = match (value, axes) {
                (Value::Null, _) if spec["nullable"] == true => return None,
                (Value::Array(list), Some(n)) if list.len() == n => {
                    list.iter().filter_map(Value::as_f64).collect()
                }
                (Value::Number(n), None) => n.as_f64().into_iter().collect(),
                (_, Some(n)) => return Some(format!("{name} is a list of {n} numbers.")),
                _ => return Some(format!("{name} is one number.")),
            };
            let unit = spec["unit"].as_str().filter(|u| !u.is_empty());
            let unit = unit.map(|u| format!(" {u}")).unwrap_or_default();
            let (min, max) = (spec["min"].as_f64(), spec["max"].as_f64());
            let out = |v: &f64| min.is_some_and(|m| *v < m) || max.is_some_and(|m| *v > m);
            if values.iter().any(out) {
                let bound = |b: Option<f64>| b.map_or("any".to_string(), |b| b.to_string());
                return Some(format!(
                    "{name} is from {} to {}{unit}.",
                    bound(min),
                    bound(max)
                ));
            }
            None
        }
        LiveControl::Action { action, .. } => {
            let actions: Vec<&str> = controls
                .iter()
                .filter_map(|c| c["actions"].as_array())
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            (!actions.contains(&action.as_str())).then(|| {
                format!(
                    "{part} takes the events {}; not {action:?}.",
                    actions.join(", ")
                )
            })
        }
        _ => None,
    }
}

/// The `checks` event of a post that went wrong inside ter.
fn unposted(why: &str) -> Value {
    json!({"error": {"code": "internal", "message": format!("The run could not be posted: {why}")}})
}

/// The `checks` event of a posted run, which is kept for whoever reports it.
fn checks_of(live: &Live, done: Result<Done, CliError>) -> Value {
    match done {
        Ok(done) => {
            eprintln!(
                "Posted {}: build {}, check {}",
                done.answer["name"].as_str().unwrap_or("?"),
                done.answer["build_status"].as_str().unwrap_or("?"),
                done.answer["check_status"].as_str().unwrap_or("?")
            );
            let answer = done.answer.clone();
            live.state().done = Some(Box::new(done));
            answer
        }
        Err(e) => json!({"error": {"code": e.code, "message": e.message}}),
    }
}

/// Why a run ended, as its `ended` event says it: what ter asked for,
/// else what sim86 or the helper said.
fn ended_as(
    asked: Option<&'static str>,
    failure: Option<Failure>,
    sim_reason: Option<String>,
) -> (&'static str, String) {
    if let Some(failure) = failure {
        return ("sim-error", failure.explain());
    }
    if let Some(reason) = asked {
        return (reason, String::new());
    }
    match sim_reason {
        // Stopped from sim86's own page or tools.
        Some(reason) if reason == "user-stop" => ("user-stop", "stopped on sim86".into()),
        Some(reason) if reason.contains("exit") => ("firmware-exit", reason),
        // The helper lost its connection to the run.
        Some(reason) if reason == "disconnected" => {
            ("sim-error", "the connection to sim86 was lost".into())
        }
        Some(reason)
            if ["realtime", "duration", "limit"]
                .iter()
                .any(|w| reason.contains(w)) =>
        {
            ("limit", reason)
        }
        Some(reason) => {
            let said = reason.strip_prefix("sim-exception:").unwrap_or(&reason);
            ("sim-error", said.trim().to_string())
        }
        None => (
            "sim-error",
            "ter's sim86 helper stopped without saying why".into(),
        ),
    }
}

/// Where a line of a live event goes: the board's own output to stdout,
/// what ter says about the run to stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stream {
    Out,
    Err,
}

/// The lines `ter run --live` prints for `event`, each with its stream.
fn event_text(event: &LiveEvent) -> Vec<(Stream, String)> {
    let t_ms = event.data["t_ms"].as_f64().unwrap_or(0.0);
    let one = |stream, line| vec![(stream, line)];
    match event.name {
        "pin" => one(
            Stream::Out,
            format!(
                "{t_ms:>11.3} ms  {} {}{}",
                event.data["pin"].as_str().unwrap_or("?"),
                if event.data["level"] == 1 {
                    "high"
                } else {
                    "low"
                },
                event.data["volts"]
                    .as_f64()
                    .map(|v| format!(" {v:.3} V"))
                    .unwrap_or_default()
            ),
        ),
        "serial" => one(
            Stream::Out,
            format!(
                "{t_ms:>11.3} ms  | {}",
                event.data["line"].as_str().unwrap_or("")
            ),
        ),
        "checks" => one(
            Stream::Err,
            "The check's time is up and the run is judged.".into(),
        ),
        "input" | "action" if event.data["by"] == "check" => one(
            Stream::Err,
            format!(
                "{t_ms:>11.3} ms  check: {} {}",
                event.data["part"].as_str().unwrap_or("?"),
                match event.name {
                    "input" => format!(
                        "{} = {}",
                        event.data["name"].as_str().unwrap_or("?"),
                        event.data["value"]
                    ),
                    _ => event.data["action"].as_str().unwrap_or("?").to_string(),
                }
            ),
        ),
        "display" => {
            let mut lines = vec![(
                Stream::Out,
                format!(
                    "{:>11.3} ms  {} shows:",
                    event.data["t"].as_f64().unwrap_or(0.0),
                    event.data["part"].as_str().unwrap_or("?")
                ),
            )];
            for row in event.data["rows"].as_array().into_iter().flatten() {
                let row = row.as_str().unwrap_or_default();
                lines.push((
                    Stream::Out,
                    format!("{:>17}{}", "", row.replace('1', "#").replace('0', ".")),
                ));
            }
            lines
        }
        "reset" => one(
            Stream::Err,
            format!(
                "The board starts again from 0 (sim86 run {}).",
                event.data["run"].as_str().unwrap_or("?")
            ),
        ),
        "ended" => {
            let detail = event.data["detail"].as_str().unwrap_or("");
            let sep = if detail.is_empty() { "" } else { ": " };
            one(
                Stream::Err,
                format!(
                    "The run ended ({}{sep}{detail}).",
                    event.data["reason"].as_str().unwrap_or("?")
                ),
            )
        }
        _ => Vec::new(),
    }
}

fn print_event(event: &LiveEvent) {
    for (stream, line) in event_text(event) {
        match stream {
            Stream::Out => println!("{line}"),
            Stream::Err => eprintln!("{line}"),
        }
    }
}

/// What `ter serve --verbose` says of a live run's `event`, all on
/// stderr: what `ter run --live` prints, less the pin changes (a busy pin
/// changes thousands of times a second), and the verdicts once judged.
pub fn verbose_lines(event: &LiveEvent) -> Vec<String> {
    if event.name == "pin" {
        return Vec::new();
    }
    let mut lines: Vec<String> = event_text(event).into_iter().map(|(_, l)| l).collect();
    if event.name == "checks" {
        lines.extend(run::verdict_lines(&event.data));
        if let Some(message) = event.data["error"]["message"].as_str() {
            lines.push(message.to_string());
        }
    }
    lines
}

/// The first line of a live run: what it is and why it stops when it does.
fn live_line(what: &str, secs: u64, sim86_run: &str) -> String {
    format!(
        "{what}. Live on sim86 for {secs} s at most (sim86 run {sim86_run}): sim86 charges for every minute, so ter stops it then; --limit sets it, up to {LIVE_CAP_S} s. Ctrl-C stops it sooner."
    )
}

/// `ter run --sim sim86 --live`: print what the board does until Ctrl-C
/// or the limit; with `--check` until it is judged, then the verdicts.
pub async fn run(
    args: RunArgs,
    limit_s: u64,
    action: RunAction,
    json: bool,
) -> Result<(), CliError> {
    if !(1..=LIVE_CAP_S).contains(&limit_s) {
        return Err(CliError::new(
            "bad_request",
            format!("--limit is in seconds, from 1 to {LIVE_CAP_S}."),
        ));
    }
    run::only_sim86(&args)?;
    let built = run::build(args, json).await?;
    match start(built, limit_s, Some(action)).await? {
        Started::Posted(done) => run::report(*done, json),
        Started::Live(live, mut events) => {
            if !json {
                let secs = live.ends_at().saturating_sub(live.started_at) / 1_000;
                let what = match action {
                    RunAction::Play => {
                        "Play run: not checked or posted, it does not complete the lesson"
                    }
                    RunAction::Check => "Checked run: it stops once judged and is posted",
                };
                eprintln!("{}", live_line(what, secs, &live.sim86_run()));
            }
            loop {
                tokio::select! {
                    event = events.recv() => match event {
                        Some(event) => {
                            if !json {
                                print_event(&event);
                            }
                            if event.name == "ended" {
                                break;
                            }
                        }
                        None => break,
                    },
                    _ = tokio::signal::ctrl_c() => live.stop("user-stop"),
                }
            }
            live.over().await;
            match (live.take_done(), live.ended_as()) {
                (Some(done), _) => run::report(*done, json),
                (None, Some((reason, detail))) if reason == "sim-error" => Err(CliError::new(
                    "venue_unavailable",
                    format!(
                        "sim86 ended the run before the checks finished ({detail}). Nothing was scored or posted."
                    ),
                )),
                (None, _) => {
                    let said = match action {
                        RunAction::Play => "Play run over: nothing was checked or posted.",
                        RunAction::Check => {
                            "Stopped before the checks finished: nothing was scored or posted."
                        }
                    };
                    if json {
                        crate::output::print_json(&json!({"posted": false, "message": said}));
                    } else {
                        println!("{said}");
                    }
                    Ok(())
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_live_line_says_why_the_run_stops_when_it_does() {
        assert_eq!(
            live_line("Play run", 60, "r1"),
            "Play run. Live on sim86 for 60 s at most (sim86 run r1): sim86 charges for every minute, so ter stops it then; --limit sets it, up to 600 s. Ctrl-C stops it sooner."
        );
    }

    fn plan_of(watch: &[(&str, &str)]) -> Plan {
        Plan {
            mcu: "mcu".into(),
            watch: watch
                .iter()
                .map(|(pin, net)| sim86::Watch {
                    pin: pin.to_string(),
                    net: net.to_string(),
                })
                .collect(),
            buttons: BTreeMap::new(),
            ports: BTreeMap::new(),
            displays: Vec::new(),
            states: Vec::new(),
            boards: Vec::new(),
            console: None,
            programs: BTreeMap::new(),
        }
    }

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    fn nets(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// What the page keys each net's events by.
    fn keyed(names: &BTreeMap<String, (String, Option<String>)>) -> Vec<(String, String)> {
        names
            .iter()
            .map(|(net, (name, pin))| (net.clone(), pin.clone().unwrap_or_else(|| name.clone())))
            .collect()
    }

    #[test]
    fn a_serial_only_run_shows_the_wired_pins_by_their_chip_names() {
        // The voltmeter: four LEDs, checks on serial only.
        let shown = nets(&["mcu.D12", "mcu.D11", "mcu.D7", "mcu.D8"]);
        let signals = map(&[("D12", "PA6"), ("D11", "PA7"), ("D7", "PA8"), ("D8", "PA9")]);
        let names = page_names(&plan_of(&[]), &shown, &BTreeMap::new(), "{}", &signals);
        assert_eq!(
            names["mcu.D12"],
            ("D12".to_string(), Some("PA6".to_string()))
        );
        assert_eq!(
            keyed(&names),
            [
                ("mcu.D11".into(), "PA7".into()),
                ("mcu.D12".into(), "PA6".into()),
                ("mcu.D7".into(), "PA8".into()),
                ("mcu.D8".into(), "PA9".into()),
            ]
        );
        // Without sim86's catalog: ter.toml's name through pins.json, else
        // the board's.
        let names = page_names(
            &plan_of(&[]),
            &shown,
            &map(&[("buzzer", "PA9")]),
            r#"{"buzzer": "mcu.D8", "adc_a0": "mcu.A0", "user_button": {"part": "mcu", "input": "button"}}"#,
            &BTreeMap::new(),
        );
        assert_eq!(names["mcu.D8"].1.as_deref(), Some("PA9"));
        assert_eq!(names["mcu.D12"], ("D12".to_string(), None));
    }

    #[test]
    fn a_watched_pin_keeps_its_name_and_is_not_sent_twice() {
        let plan = plan_of(&[("user_led", "mcu.D13")]);
        let chip = map(&[("user_led", "PA5")]);
        // PA5 is D13 under its other name on the board; D12 is new.
        let shown = nets(&["mcu.PA5", "mcu.D12", "mcu.PA6"]);
        let signals = map(&[
            ("D13", "PA5"),
            ("PA5", "PA5"),
            ("D12", "PA6"),
            ("PA6", "PA6"),
        ]);
        let names = page_names(&plan, &shown, &chip, r#"{"user_led": "mcu.D13"}"#, &signals);
        assert_eq!(
            keyed(&names),
            [
                ("mcu.D12".into(), "PA6".into()),
                ("mcu.D13".into(), "PA5".into()),
            ]
        );
        assert_eq!(names["mcu.D13"].0, "user_led");
        // Without a chip name the watched pin keeps its check name, and
        // sim86's signal still finds its twin.
        let names = page_names(&plan, &shown, &BTreeMap::new(), "{}", &signals);
        assert_eq!(names["mcu.D13"], ("user_led".to_string(), None));
        assert!(!names.contains_key("mcu.PA5"), "{names:?}");
        // With nothing to tell them apart, a board name is still sent once.
        let names = page_names(
            &plan_of(&[("D12", "led1.+")]),
            &nets(&["mcu.D12", "mcu.D12"]),
            &BTreeMap::new(),
            "{}",
            &BTreeMap::new(),
        );
        assert_eq!(names.len(), 1, "{names:?}");
        assert_eq!(names["led1.+"].0, "D12");
    }

    #[test]
    fn a_run_ends_for_ters_reason_else_sim86s() {
        let failure = Failure {
            kind: FailureKind::Api,
            message: "boom".into(),
        };
        assert_eq!(
            ended_as(Some("limit"), None, Some("stopped".into())).0,
            "limit"
        );
        assert_eq!(ended_as(Some("page-gone"), None, None).0, "page-gone");
        let (reason, detail) = ended_as(Some("limit"), Some(failure), None);
        assert_eq!(reason, "sim-error");
        assert!(detail.contains("boom"), "{detail}");
        assert_eq!(
            ended_as(None, None, Some("user-stop".into())).0,
            "user-stop"
        );
        assert_eq!(
            ended_as(None, None, Some("firmware-exit".into())),
            ("firmware-exit", "firmware-exit".into())
        );
        assert_eq!(ended_as(None, None, Some("realtime".into())).0, "limit");
        assert_eq!(
            ended_as(None, None, Some("node-lost".into())),
            ("sim-error", "node-lost".into())
        );
        assert_eq!(ended_as(None, None, Some("duration".into())).0, "limit");
        assert_eq!(
            ended_as(None, None, Some("sim-exception: bad pin value".into())),
            ("sim-error", "bad pin value".into())
        );
        assert_eq!(ended_as(None, None, None).0, "sim-error");
        assert_eq!(
            ended_as(None, None, Some("disconnected".into())),
            ("sim-error", "the connection to sim86 was lost".into())
        );
    }

    #[test]
    fn an_input_or_an_event_is_checked_against_the_boards_controls() {
        let parts = vec![
            json!({"id": "ldr1", "label": "Photoresistor (LDR)", "type": "Ldr", "controls": [
                {"kind": "input", "name": "lux", "unit": "lux", "min": 0.1, "max": 10000.0, "value": 100.0}]}),
            json!({"id": "imu", "label": "IMU", "type": "Imu", "controls": [
                {"kind": "input", "name": "acceleration", "axes": ["x", "y", "z"], "value": [0, 0, 9.8]}]}),
            json!({"id": "btn1", "label": "Button", "type": "Btn", "controls": [
                {"kind": "action", "name": "events", "actions": ["pressed", "released"]}]}),
            json!({"id": "us1", "label": "Ultrasonic ranger HC-SR04", "type": "HCSR04", "controls": [
                {"kind": "input", "name": "distance", "label": "Distance", "unit": "cm",
                 "min": 2.0, "max": 400.0, "step": 1.0, "nullable": true, "was": ["distance_cm"],
                 "value": 100.0}]}),
        ];
        let input = |part: &str, name: &str, value: Value| LiveControl::Input {
            part: part.into(),
            name: name.into(),
            value,
        };
        let action = |part: &str, action: &str| LiveControl::Action {
            part: part.into(),
            action: action.into(),
        };
        for ok in [
            input("ldr1", "lux", json!(500)),
            input("ldr1", "lux", json!(0.1)),
            input("imu", "acceleration", json!([0, 9.8, 0])),
            input("us1", "distance", json!(2)),
            input("us1", "distance", json!(400)),
            input("us1", "distance", Value::Null),
            action("btn1", "released"),
            LiveControl::Pause,
        ] {
            assert_eq!(refused(&parts, &ok), None, "{ok:?}");
        }
        for (bad, said) in [
            (
                input("pot1", "position", json!(1)),
                "No part \"pot1\" of this board takes an input; these do: ldr1, imu, us1.",
            ),
            (
                input("btn1", "lux", json!(1)),
                "No part \"btn1\" of this board takes an input; these do: ldr1, imu, us1.",
            ),
            (
                input("ldr1", "light", json!(1)),
                "ldr1 has no input \"light\"; it has lux.",
            ),
            (
                input("ldr1", "lux", json!(20000)),
                "lux is from 0.1 to 10000 lux.",
            ),
            (input("ldr1", "lux", json!([1])), "lux is one number."),
            (input("ldr1", "lux", Value::Null), "lux is one number."),
            (
                input("us1", "distance", json!(1)),
                "distance is from 2 to 400 cm.",
            ),
            (
                input("us1", "distance", json!([50])),
                "distance is one number.",
            ),
            (
                input("imu", "acceleration", Value::Null),
                "acceleration is a list of 3 numbers.",
            ),
            (
                input("imu", "acceleration", json!(1)),
                "acceleration is a list of 3 numbers.",
            ),
            (
                action("ldr1", "pressed"),
                "No part \"ldr1\" of this board takes events; these do: btn1.",
            ),
            (
                action("btn1", "click"),
                "btn1 takes the events pressed, released; not \"click\".",
            ),
        ] {
            assert_eq!(refused(&parts, &bad).as_deref(), Some(said), "{bad:?}");
        }
        assert_eq!(
            refused(&[], &action("btn1", "pressed")).as_deref(),
            Some("No part of this board takes events.")
        );
    }

    #[test]
    fn an_input_set_by_its_old_name_is_set_by_its_new_one() {
        let parts = vec![
            json!({"id": "us1", "type": "HCSR04", "controls": [
                {"kind": "input", "name": "distance", "unit": "cm", "min": 2.0, "max": 400.0,
                 "nullable": true, "was": ["distance_cm"], "value": 100.0}]}),
            json!({"id": "ldr1", "type": "Ldr", "controls": [
                {"kind": "input", "name": "lux", "min": 0.1, "max": 10000.0, "value": 100.0}]}),
        ];
        let input = |part: &str, name: &str, value: Value| LiveControl::Input {
            part: part.into(),
            name: name.into(),
            value,
        };
        let renamed =
            |part: &str, name: &str, value: Value| match named(&parts, input(part, name, value)) {
                LiveControl::Input { name, .. } => name,
                other => panic!("{other:?}"),
            };
        assert_eq!(renamed("us1", "distance_cm", json!(50)), "distance");
        assert_eq!(renamed("us1", "distance_cm", Value::Null), "distance");
        assert_eq!(renamed("us1", "distance", json!(50)), "distance");
        // Only the part that had it: another part's input, or a name no
        // input had, stays as it is and is refused as before.
        assert_eq!(renamed("ldr1", "distance_cm", json!(50)), "distance_cm");
        assert_eq!(renamed("us1", "range", json!(50)), "range");
        let old = named(&parts, input("us1", "distance_cm", json!(1)));
        assert_eq!(
            refused(&parts, &old).as_deref(),
            Some("distance is from 2 to 400 cm.")
        );
        assert_eq!(
            refused(
                &parts,
                &named(&parts, input("us1", "distance_cm", json!(120)))
            ),
            None
        );
        assert!(matches!(
            named(&parts, LiveControl::Pause),
            LiveControl::Pause
        ));
    }

    #[test]
    fn the_boards_time_is_sent_as_it_moves_on_and_never_closer_than_200_ms() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut board = BoardTime::default();
        // Nothing heard, nothing sent, not even at the end.
        assert_eq!(board.due(at(0)), None);
        assert_eq!(board.last(at(0)), None);

        board.heard(12.5);
        assert_eq!(board.due(at(250)), Some(json!({"t_ms": 12.5})));
        // The board has not moved on: nothing new to say.
        assert_eq!(board.due(at(500)), None);
        // Ten looks within one tick: one event, with the latest time.
        for t in 1..=10 {
            board.heard(12.5 + f64::from(t) * 15.0);
        }
        assert_eq!(board.due(at(750)), Some(json!({"t_ms": 162.5})));
        // A late tick and the one right after it send one, not two.
        board.heard(300.0);
        assert_eq!(board.due(at(1_100)), Some(json!({"t_ms": 300.0})));
        board.heard(310.0);
        assert_eq!(board.due(at(1_120)), None);
        assert_eq!(board.due(at(1_350)), Some(json!({"t_ms": 310.0})));
        // A time from before the latest heard is not a step back.
        board.heard(100.0);
        assert_eq!(board.due(at(1_600)), None);

        // As the board pauses, and at the end, whatever was sent before.
        assert_eq!(board.sent_at(320.0, at(1_610)), json!({"t_ms": 320.0}));
        assert_eq!(board.due(at(1_900)), None, "paused at the time sent");
        assert_eq!(board.last(at(1_910)), Some(json!({"t_ms": 320.0})));
    }

    #[test]
    fn the_page_types_into_a_port_as_a_drive_of_its_net() {
        let board = r#"{"parts": [{"id": "mcu", "type": "NucleoF401RE", "firmware": "fw.elf"},
                    {"id": "tp", "type": "TestPoint"}],
          "wires": [{"from": "mcu.D0", "to": "tp.1"}]}"#;
        let pins = r#"{"console_rx": "mcu.D0", "user_led": "mcu.D13"}"#;
        let line = type_line(board, pins, r"go\r", None, None).unwrap();
        assert_eq!(line["do"], "type");
        assert_eq!(line["net"], "mcu.D0");
        let steps = line["steps"].as_array().unwrap();
        // Idle, then 'g', 'o' and CR: three frames of 10 bits, then release.
        assert_eq!(steps[0], json!([0, "high"]));
        assert_eq!(steps[1], json!([86_806, "low"]));
        assert_eq!(
            steps.last().unwrap(),
            &json!([uart::span_ns(3, 115_200), "release"])
        );
        let slow = type_line(board, pins, "a", Some("console_rx"), Some(9600)).unwrap();
        assert_eq!(slow["steps"][1], json!([1_041_667, "low"]));

        let unknown = type_line(board, pins, "a", Some("cmd_rx"), None).unwrap_err();
        assert_eq!(
            unknown,
            "This exercise has no pin named cmd_rx to type into (its pins: console_rx, user_led)."
        );
        // A pin of the map with no wire to drive.
        assert!(type_line(board, pins, "a", Some("user_led"), None).is_err());
        assert!(type_line(board, r#"{"user_led": "mcu.D13"}"#, "a", None, None).is_err());
    }

    #[tokio::test]
    async fn a_run_whose_task_panics_ends_as_a_sim86_error() {
        let (events, _) = broadcast::channel(16);
        let (stop, _stop_rx) = mpsc::unbounded_channel();
        let (control, _control_rx) = mpsc::unbounded_channel();
        let (over_tx, over) = watch::channel(false);
        let live = Arc::new(Live {
            id: "l1".into(),
            started_at: unix_ms(),
            helper: sim86::Helper {
                python: "python".into(),
                script: "ter_sim86.py".into(),
                key: None,
            },
            state: Mutex::new(State::new(
                "r1".into(),
                unix_ms() + 60_000,
                Vec::new(),
                unix_ms(),
            )),
            action: None,
            wiring: Default::default(),
            events,
            stop,
            control,
            over,
            model: Arc::new(Mutex::new(Model::new(
                model::Manifest {
                    json: json!({}),
                    lines: BTreeMap::new(),
                    inputs: Vec::new(),
                },
                0,
            ))),
            began: Instant::now(),
            exercise: OnceLock::new(),
            commands: AtomicU64::new(0),
        });
        let mut listening = live.listen().expect("a run that is on");
        let ending = Ending {
            live: live.clone(),
            over: Some(over_tx),
        };
        let task = tokio::spawn(async move {
            let _ending = ending;
            panic!("the run's task fails");
        });
        assert!(task.await.is_err());
        tokio::time::timeout(Duration::from_secs(5), live.over())
            .await
            .expect("the run is over");
        assert_eq!(
            live.ended_as(),
            Some(("sim-error".into(), "ter stopped following the run".into()))
        );
        let event = listening.recv().await.expect("the controls event");
        assert_eq!(event.name, "controls");
        let event = listening.recv().await.expect("the ended event");
        assert_eq!(event.name, "ended");
        assert!(live.listen().is_none());
    }
}
