//! The sim86 venue: the exercise's board in the sim86 cloud simulator, on
//! the learner's own sim86 account.
//!
//! sim86 is driven by its Python package. Its command prints how many
//! edges a net had, not when, so ter ships a small helper script
//! ([`HELPER`]) that runs beside the package and prints one JSON object:
//! the recording, or an error with a `kind`. ter never reads sim86's
//! words to decide anything.
//!
//! Board: `sim86/board.json` in the exercise folder (parts and wires).
//! `sim86/pins.json` maps the names `check.yaml` uses to it: a watched pin
//! to a net (`"user_led": "mcu.D1"`), a pressed one to a button part
//! (`{"part": "btn1"}`) or a board input (`{"part": "mcu", "input":
//! "button"}`). sim86 records nets, so a watched pin needs a wire to
//! another part.
//!
//! Time: the run starts paused at 0 ns, the nets are watched there, and
//! only then does the board run, so the recording holds the first edge. A
//! run that did not start paused at 0 is never judged.
//!
//! Every edge: a net's trace comes back exact only while it holds few
//! enough edges, and as a summary past that. The helper reads a busy net
//! in slices small enough to be exact and checks that they join; a net it
//! cannot read in full fails the run as a venue failure, never a pass.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::event::{Event, EventKind, EventKinds, Kind, Level, Stimulus, StimulusKind};
use crate::recording::{Capture, Lost, Recording};
use crate::uart;
use crate::venue::{Decide, Decision, Recovery, Venue, VenueError};
use crate::wokwi::{Ended, run_with_budget};

/// The board, in an exercise folder.
pub const BOARD_FILE: &str = "sim86/board.json";
/// `check.yaml`'s names on that board, in an exercise folder.
pub const PINS_FILE: &str = "sim86/pins.json";
/// The helper script, as `ter install sim86` writes it.
pub const HELPER: &str = include_str!("sim86_helper.py");
pub const HELPER_FILE: &str = "ter_sim86.py";
/// The `helper` number in the script's answers.
pub const HELPER_VERSION: u64 = 25;
/// What `pip install` is asked for: [`OLDEST`] up to before [`BELOW`].
pub const PACKAGE: &str = "sim86>=0.2.0,<0.3";
/// The oldest package version the helper works with. An older install is
/// upgraded by `ter install sim86`, and a run on it stops first.
pub const OLDEST: &str = "0.2.0";
/// The first package version ter does not take.
pub const BELOW: &str = "0.3.0";
/// The package version this ter was tested with.
pub const TESTED: &str = "0.2.0";
/// Whether the installed package `version` is older than [`OLDEST`]. A
/// version that does not read as one is not called old.
pub fn too_old(version: &str) -> bool {
    fn numbers(version: &str) -> Option<[u64; 3]> {
        let mut parts = version.trim().trim_start_matches('v').splitn(3, '.');
        let mut out = [0; 3];
        for (i, slot) in out.iter_mut().enumerate() {
            match parts.next() {
                Some(part) => {
                    let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
                    *slot = digits.parse().ok()?;
                }
                None if i == 0 => return None,
                None => {}
            }
        }
        Some(out)
    }
    matches!((numbers(version), numbers(OLDEST)), (Some(found), Some(oldest)) if found < oldest)
}

/// The learner's sim86 key, when it is in the environment.
pub const KEY_ENV: &str = "SIM86_API_KEY";

pub const REQUEST_FILE: &str = "sim86-request.json";
/// What the helper printed: its answer, and anything on stderr.
pub const OUTPUT_LOG: &str = "sim86.json";
pub const ERROR_LOG: &str = "sim86.err";
/// The merged flash image of an ESP program, for the length of the run.
pub const FIRMWARE: &str = "firmware.bin";
/// The program as sim86 gets it when it runs the ELF: without its debug
/// info, in the run folder.
pub const NO_DEBUG: &str = "program-nodebug.elf";

/// A recording ter cut short once its checks were decided.
pub const CUT_CHECKED: &str = "checked";
/// A recording sim86 cut short at its time limit.
pub const CUT_LIMIT: &str = "limit";

/// How much simulated time a run is given past the check's timeout.
const TAIL_MS: u64 = 300;
const TAIL_NS: u64 = TAIL_MS * 1_000_000;
/// Serial lines are stamped in whole simulated milliseconds.
const SERIAL_SPAN_US: u64 = 1_000;

/// Why a sim86 board cannot show what a check needs. Found before
/// anything builds; each names what is missing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WiringError {
    BadBoard(String),
    BadPins(String),
    /// No part of the board takes a program, or more than one does.
    Programs(usize),
    /// `pins.json` does not name this pin.
    NotInPins(String),
    /// A watched pin must map to a net, `"<part>.<pin>"`.
    NotANet(String),
    /// A pressed pin must map to a button part or a board input.
    NotAButton(String),
    /// A set pin must map to a part's input.
    NotAnInput(String),
    /// A pin the setup types into must map to a net, `"<part>.<pin>"`.
    NotAPort(String),
    /// The setup types into a pin `pins.json` does not name; `message`
    /// says which step and what the pins are.
    UnknownPort {
        pin: String,
        message: String,
    },
    /// The net has no wire to another part, so sim86 records nothing.
    NoWire {
        pin: String,
        net: String,
    },
    /// The part a pin names is not on the board.
    NoPart {
        pin: String,
        part: String,
    },
}

impl std::fmt::Display for WiringError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WiringError::BadBoard(e) => write!(f, "{BOARD_FILE} is not a sim86 board: {e}"),
            WiringError::BadPins(e) => write!(f, "{PINS_FILE} is not a pin map: {e}"),
            WiringError::Programs(0) => write!(f, "{BOARD_FILE} has no part that takes a program"),
            WiringError::Programs(n) => write!(
                f,
                "{BOARD_FILE} has {n} parts that take a program, and ter runs one"
            ),
            WiringError::NotInPins(p) => write!(f, "{PINS_FILE} has no pin named {p}"),
            WiringError::NotANet(p) => write!(
                f,
                "{PINS_FILE} must map {p} to a net (\"<part>.<pin>\") for a check to watch it"
            ),
            WiringError::NotAButton(p) => write!(
                f,
                "{PINS_FILE} must map {p} to a button ({{\"part\": ...}}) or a board input ({{\"part\": ..., \"input\": ...}}) for the setup to press it"
            ),
            WiringError::NotAnInput(p) => write!(
                f,
                "{PINS_FILE} must map {p} to a part's input ({{\"part\": ..., \"input\": ...}}) for the setup to set it"
            ),
            WiringError::NotAPort(p) => write!(
                f,
                "{PINS_FILE} must map {p} to a net (\"<part>.<pin>\") for the setup to type into it"
            ),
            WiringError::UnknownPort { message, .. } => write!(f, "{message}"),
            WiringError::NoWire { pin, net } => write!(
                f,
                "{pin} is {net}, which has no wire to another part in {BOARD_FILE}, so sim86 records nothing on it"
            ),
            WiringError::NoPart { pin, part } => {
                write!(
                    f,
                    "{pin} names the part {part}, which is not in {BOARD_FILE}"
                )
            }
        }
    }
}

impl WiringError {
    /// The pin the problem is on, when it is on one.
    pub fn pin(&self) -> Option<&str> {
        match self {
            WiringError::NotInPins(pin)
            | WiringError::NotANet(pin)
            | WiringError::NotAButton(pin)
            | WiringError::NotAnInput(pin)
            | WiringError::NotAPort(pin)
            | WiringError::UnknownPort { pin, .. }
            | WiringError::NoWire { pin, .. }
            | WiringError::NoPart { pin, .. } => Some(pin),
            WiringError::BadBoard(_) | WiringError::BadPins(_) | WiringError::Programs(_) => None,
        }
    }
}

/// A watched pin and the net sim86 records for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watch {
    pub pin: String,
    pub net: String,
}

/// What a `setup:` press or set drives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Button {
    /// A button part: `pressed` and `released`.
    Part { part: String },
    /// A part's input: a board's own input pressed as 1 and 0, or any
    /// input set to a value.
    Input { part: String, input: String },
}

/// What ter asks of the board for one check file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The id of the part that takes the program.
    pub mcu: String,
    /// One per distinct watched pin, in check order.
    pub watch: Vec<Watch>,
    pub buttons: BTreeMap<String, Button>,
    /// The serial inputs the setup types into, by pin name: the net each
    /// is driven on.
    pub ports: BTreeMap<String, String>,
    /// The display parts the checks look at, board part ids: their
    /// pictures are recorded beside the nets.
    pub displays: Vec<String>,
    /// The part state fields the checks read, `(part, field)`, each once:
    /// a field is a key of the part's sim86 state, or a dotted path into
    /// it (`chips.0.intensity`). Recorded beside the nets, each change.
    pub states: Vec<(String, String)>,
    /// A board with two programmed parts or more, which all take the same
    /// program: each one's label and part id (`A`, `boardA`), from
    /// pins.json's `boards`. Empty for one programmed part, `mcu`.
    pub boards: Vec<(String, String)>,
    /// On a board with several programmed parts, the port each one prints
    /// its console on (`uart2`), from pins.json's `console`: the others
    /// link the boards, and their bytes are not lines. None: every port.
    pub console: Option<String>,
    /// When the boards run different programs: each programmed part's
    /// binary, by part id (`boardA` takes `board_a`). Empty: every
    /// programmed part takes the one program.
    pub programs: BTreeMap<String, String>,
}

impl Plan {
    /// The programmed parts: each board's, or `mcu`.
    pub fn programmed(&self) -> Vec<&str> {
        if self.boards.is_empty() {
            vec![self.mcu.as_str()]
        } else {
            self.boards.iter().map(|(_, p)| p.as_str()).collect()
        }
    }

    /// Whether a serial `source` (`boardA:uart2`) is a programmed part's,
    /// and, on a board with several, which one's label.
    pub fn source_board(&self, source: &str) -> Option<Option<&str>> {
        let (part, port) = source.split_once(':').unwrap_or((source, ""));
        if self.boards.is_empty() {
            return (part == self.mcu).then_some(None);
        }
        if self
            .console
            .as_deref()
            .is_some_and(|console| port != console)
        {
            return None;
        }
        self.boards
            .iter()
            .find(|(_, p)| p == part)
            .map(|(l, _)| Some(l.as_str()))
    }
}

/// One end of a wire, as `(part, pin)`.
fn wire_end(v: &Value) -> Option<(String, String)> {
    let (part, pin) = v.as_str()?.split_once('.')?;
    Some((part.to_string(), pin.to_string()))
}

/// A board file's wires, in any of the forms sim86 reads.
pub fn wires(board: &Value) -> Result<Vec<[(String, String); 2]>, WiringError> {
    let list = board
        .get("wires")
        .or_else(|| board.get("connections"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    list.iter()
        .enumerate()
        .map(|(i, w)| {
            let ends = if let Some(pair) = w.as_array().filter(|p| p.len() == 2) {
                wire_end(&pair[0]).zip(wire_end(&pair[1]))
            } else if w.get("from").is_some() {
                wire_end(&w["from"]).zip(wire_end(&w["to"]))
            } else {
                let field = |k: &str| w.get(k).and_then(Value::as_str).map(str::to_string);
                field("source")
                    .zip(field("sourceHandle"))
                    .zip(field("target").zip(field("targetHandle")))
            };
            ends.map(|(a, b)| [a, b])
                .ok_or_else(|| WiringError::BadBoard(format!("wire {i} does not name two pins")))
        })
        .collect()
}

/// Find the nets and buttons for a check file. `watch` are the pins the
/// checks name, in check order (repeats allowed); `press` the pins the
/// setup presses and releases; `set` the inputs it sets, each of which must
/// map to a part's input.
pub fn plan(
    board_json: &str,
    pins_json: &str,
    watch: &[String],
    press: &[String],
    set: &[String],
) -> Result<Plan, WiringError> {
    let board: Value =
        serde_json::from_str(board_json).map_err(|e| WiringError::BadBoard(e.to_string()))?;
    let parts = board
        .get("parts")
        .or_else(|| board.get("components"))
        .and_then(Value::as_array)
        .ok_or_else(|| WiringError::BadBoard("no parts list".into()))?;
    let ids: Vec<&str> = parts.iter().filter_map(|p| p["id"].as_str()).collect();
    if ids.len() != parts.len() {
        return Err(WiringError::BadBoard("a part has no id".into()));
    }
    let programmed: Vec<&str> = parts
        .iter()
        .filter(|p| p.get("firmware").is_some_and(|f| !f.is_null()))
        .filter_map(|p| p["id"].as_str())
        .collect();
    let pins: Value =
        serde_json::from_str(pins_json).map_err(|e| WiringError::BadPins(e.to_string()))?;
    let pins = pins
        .as_object()
        .ok_or_else(|| WiringError::BadPins("not a JSON object".into()))?;
    // Two programmed parts or more are boards that run one program, when
    // pins.json names each of them in `boards`.
    let mut boards: Vec<(String, String)> = Vec::new();
    let mut console = None;
    let mcu = match programmed[..] {
        [mcu] => mcu,
        [_, _, ..] => {
            if let Some(named) = pins.get("boards").and_then(Value::as_object) {
                for (label, part) in named {
                    if let Some(part) = part.as_str() {
                        boards.push((label.clone(), part.to_string()));
                    }
                }
            }
            console = pins
                .get("console")
                .and_then(Value::as_str)
                .map(str::to_string);
            let mut have: Vec<&str> = boards.iter().map(|(_, p)| p.as_str()).collect();
            let mut want = programmed.clone();
            have.sort();
            want.sort();
            if have != want {
                return Err(WiringError::Programs(programmed.len()));
            }
            programmed[0]
        }
        _ => return Err(WiringError::Programs(programmed.len())),
    };
    let wires = wires(&board)?;
    let on_board = |pin: &str, part: &str| {
        ids.contains(&part)
            .then_some(())
            .ok_or_else(|| WiringError::NoPart {
                pin: pin.to_string(),
                part: part.to_string(),
            })
    };

    let mut watched: Vec<Watch> = Vec::new();
    for pin in watch {
        if watched.iter().any(|w| w.pin == *pin) {
            continue;
        }
        let entry = pins
            .get(pin)
            .ok_or_else(|| WiringError::NotInPins(pin.clone()))?;
        let (net, end) = entry
            .as_str()
            .and_then(|net| Some((net, wire_end(&json!(net))?)))
            .ok_or_else(|| WiringError::NotANet(pin.clone()))?;
        on_board(pin, &end.0)?;
        // The net is recorded only if a wire takes it to another part.
        let wired = wires.iter().any(|[a, b]| {
            (*a == end && b.0 != end.0 && ids.contains(&b.0.as_str()))
                || (*b == end && a.0 != end.0 && ids.contains(&a.0.as_str()))
        });
        if !wired {
            return Err(WiringError::NoWire {
                pin: pin.clone(),
                net: net.to_string(),
            });
        }
        watched.push(Watch {
            pin: pin.clone(),
            net: net.to_string(),
        });
    }

    let mut buttons = BTreeMap::new();
    for pin in press {
        let entry = pins
            .get(pin)
            .ok_or_else(|| WiringError::NotInPins(pin.clone()))?;
        let part = entry
            .get("part")
            .and_then(Value::as_str)
            .ok_or_else(|| WiringError::NotAButton(pin.clone()))?;
        on_board(pin, part)?;
        let button = match entry.get("input").and_then(Value::as_str) {
            Some(input) => Button::Input {
                part: part.to_string(),
                input: input.to_string(),
            },
            None => Button::Part {
                part: part.to_string(),
            },
        };
        buttons.insert(pin.clone(), button);
    }
    for pin in set {
        let entry = pins
            .get(pin)
            .ok_or_else(|| WiringError::NotInPins(pin.clone()))?;
        let (Some(part), Some(input)) = (
            entry.get("part").and_then(Value::as_str),
            entry.get("input").and_then(Value::as_str),
        ) else {
            return Err(WiringError::NotAnInput(pin.clone()));
        };
        on_board(pin, part)?;
        buttons.insert(
            pin.clone(),
            Button::Input {
                part: part.to_string(),
                input: input.to_string(),
            },
        );
    }
    Ok(Plan {
        mcu: mcu.to_string(),
        watch: watched,
        buttons,
        ports: BTreeMap::new(),
        displays: Vec::new(),
        states: Vec::new(),
        boards,
        console,
        programs: BTreeMap::new(),
    })
}

/// The nets of the serial inputs `ports` the setup types into, found as a
/// watched pin's are: each must map to a net of a part on the board, with
/// a wire to another part, as sim86 drives only a net in its graph.
pub fn typing(
    board_json: &str,
    pins_json: &str,
    ports: &[String],
) -> Result<BTreeMap<String, String>, WiringError> {
    let found = plan(board_json, pins_json, ports, &[], &[]).map_err(|e| match e {
        WiringError::NotANet(p) => WiringError::NotAPort(p),
        e => e,
    })?;
    Ok(found.watch.into_iter().map(|w| (w.pin, w.net)).collect())
}

/// The `type` steps of `stimuli` as the helper drives them: per step the
/// pin, its net, the time and the line's levels from then on, each
/// `[ns after at_ms, "high" | "low" | "release"]` (see [`crate::uart`]).
pub fn typed(stimuli: &[Stimulus], ports: &BTreeMap<String, String>) -> Vec<Value> {
    stimuli
        .iter()
        .filter_map(|s| {
            let StimulusKind::Type { name, text, baud } = &s.kind else {
                return None;
            };
            let net = ports.get(name)?;
            let steps: Vec<Value> = uart::steps(text.as_bytes(), *baud)
                .into_iter()
                .map(|(ns, level)| json!([ns, level.as_str()]))
                .collect();
            Some(json!({
                "pin": name,
                "net": net,
                "at_ms": s.at_ms,
                "steps": steps,
            }))
        })
        .collect()
}

/// The most nets sim86 observes in one run.
pub const MAX_NETS: usize = 64;

/// Whether a board pin is a supply or a ground, which has no level worth
/// showing.
fn is_power(pin: &str) -> bool {
    let pin = pin.to_ascii_uppercase();
    pin.starts_with("GND")
        || pin.ends_with("GND")
        || [
            "3V3", "3.3V", "5V", "U5V", "E5V", "VIN", "VCC", "VDD", "VDDA", "VBAT", "VBUS", "AVDD",
            "IOREF", "AREF", "VREF",
        ]
        .contains(&pin.as_str())
}

/// The programmed part's other wired pins, for a live run to show beside
/// the nets `plan` watches: each pin of `plan.mcu` with a wire to another
/// part, less supplies and grounds, in board order, each once, and only as many as sim86 observes beside `plan`'s nets. Never
/// judged: a run's checks stay on `plan`.
pub fn wired(board_json: &str, plan: &Plan) -> Vec<String> {
    let Ok(board) = serde_json::from_str::<Value>(board_json) else {
        return Vec::new();
    };
    let Ok(wires) = wires(&board) else {
        return Vec::new();
    };
    let ids: Vec<&str> = board
        .get("parts")
        .or_else(|| board.get("components"))
        .and_then(Value::as_array)
        .map(|parts| parts.iter().filter_map(|p| p["id"].as_str()).collect())
        .unwrap_or_default();
    let room = MAX_NETS.saturating_sub(plan.watch.len());
    let mut nets: Vec<String> = Vec::new();
    for [a, b] in &wires {
        for (end, other) in [(a, b), (b, a)] {
            if !plan.programmed().contains(&end.0.as_str())
                || other.0 == end.0
                || !ids.contains(&other.0.as_str())
            {
                continue;
            }
            if is_power(&end.1) {
                continue;
            }
            let net = format!("{}.{}", end.0, end.1);
            if nets.len() < room && !nets.contains(&net) && !plan.watch.iter().any(|w| w.net == net)
            {
                nets.push(net);
            }
        }
    }
    nets
}

/// The button or input a stimulus drives, and the value it sets: 1 for a
/// press, 0 for a release, `None` for nothing to sense. `None` for what
/// drives no control: sim86 runs have no power stimulus and one reset, at 0.
fn control_step<'a>(
    stimulus: &Stimulus,
    buttons: &'a BTreeMap<String, Button>,
) -> Option<(&'a Button, Option<f64>)> {
    let (name, value) = match &stimulus.kind {
        StimulusKind::Press { name } => (name, Some(1.0)),
        StimulusKind::Release { name } => (name, Some(0.0)),
        StimulusKind::Set { name, value } => (name, *value),
        StimulusKind::Type { .. } | StimulusKind::Reset | StimulusKind::Power { .. } => {
            return None;
        }
    };
    Some((buttons.get(name)?, value))
}

/// [`control_step`] for what the scenario does: a set at 0 ms is not in
/// it, as it is a start value (see [`start_sets`]).
fn scenario_step<'a>(
    stimulus: &Stimulus,
    buttons: &'a BTreeMap<String, Button>,
) -> Option<(&'a Button, Option<f64>)> {
    if matches!(stimulus.kind, StimulusKind::Set { .. }) && stimulus.at_ms == 0 {
        return None;
    }
    control_step(stimulus, buttons)
}

/// The presses, releases and sets of `stimuli` as a sim86 scenario,
/// planned before the board starts. `None` when there is nothing to do. A
/// set at 0 ms is not in it: it is a start value (see [`start_sets`]).
pub fn scenario(stimuli: &[Stimulus], buttons: &BTreeMap<String, Button>) -> Option<Value> {
    let events: Vec<Value> = stimuli
        .iter()
        .filter_map(|s| {
            let env = match scenario_step(s, buttons)? {
                (Button::Part { part }, value) => json!({
                    "part": part,
                    "action": if value.is_some_and(|v| v > 0.0) { "pressed" } else { "released" },
                }),
                (Button::Input { part, input }, value) => json!({
                    "part": part,
                    "input": input,
                    "value": value,
                }),
            };
            Some(json!({"at": format!("{}ms", s.at_ms), "env": env}))
        })
        .collect();
    (!events.is_empty()).then(|| json!({"name": "ter-setup", "events": events}))
}

/// A step of the scenario as a live run's page is told it, in the words it
/// is told of its own: the stream event (`input` or `action`) and its data
/// less the time, which is the step's `at_ms`.
#[derive(Debug, Clone, PartialEq)]
pub struct SetupControl {
    pub at_ms: u64,
    pub event: &'static str,
    pub data: Value,
}

/// The steps of [`scenario`] for `stimuli`, and the sets at 0 ms the board
/// starts with (see [`start_sets`]), in board-time order: an input set is
/// `input` with the part, input name and value, a part's press or release
/// is `action` with the part and `pressed` or `released`. Only told, never
/// sent to sim86.
pub fn setup_controls(
    stimuli: &[Stimulus],
    buttons: &BTreeMap<String, Button>,
) -> Vec<SetupControl> {
    let mut steps: Vec<SetupControl> = stimuli
        .iter()
        .filter_map(|s| {
            let (event, data) = match control_step(s, buttons)? {
                (Button::Part { part }, value) => (
                    "action",
                    json!({"part": part, "action": if value.is_some_and(|v| v > 0.0) { "pressed" } else { "released" }}),
                ),
                (Button::Input { part, input }, value) => {
                    ("input", json!({"part": part, "name": input, "value": value}))
                }
            };
            Some(SetupControl {
                at_ms: s.at_ms,
                event,
                data,
            })
        })
        .collect();
    steps.sort_by_key(|s| s.at_ms);
    steps
}

/// Every set of `stimuli`, for the helper to check against sim86's catalog
/// (a value outside the input's range is refused, naming the pin) and to
/// apply the ones at 0 ms while the board is paused there, after the
/// board file's own start inputs.
pub fn start_sets(stimuli: &[Stimulus], buttons: &BTreeMap<String, Button>) -> Vec<Value> {
    stimuli
        .iter()
        .filter_map(|s| {
            let StimulusKind::Set { name, value } = &s.kind else {
                return None;
            };
            let Some(Button::Input { part, input }) = buttons.get(name) else {
                return None;
            };
            Some(json!({
                "pin": name,
                "part": part,
                "input": input,
                "value": value,
                "at_ms": s.at_ms,
            }))
        })
        .collect()
}

/// What a helper call came to when it did not give what was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub kind: FailureKind,
    /// sim86's own words, or the helper's.
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// No sim86 key on this machine.
    NoKey,
    /// sim86 refused the key.
    Auth,
    /// The account has no credits left.
    Credits,
    /// sim86 does not take the board file.
    Board,
    /// sim86 does not take the program.
    Image,
    /// A `set` in check.yaml names an input the part does not have, or a
    /// value outside its range.
    Setup,
    /// No simulator came free.
    Busy,
    /// sim86 wants a newer package.
    Version,
    /// The installed package is older than [`OLDEST`]; the message is its
    /// version.
    Old,
    /// sim86 refused to start the run.
    Refused,
    /// The run ended before the check's time was up.
    Ended,
    /// The run did not start paused at 0, so its start was not recorded.
    NotPaused,
    /// A net's edges could not be read in full.
    Incomplete,
    /// A press or release was not applied at its time.
    NotApplied,
    /// The sim86 package is not in the Python ter uses.
    Missing,
    /// Any other error from sim86.
    Api,
    /// The helper itself failed, or printed no answer.
    Helper,
}

impl FailureKind {
    fn named(kind: &str) -> Self {
        match kind {
            "no_key" => Self::NoKey,
            "auth" => Self::Auth,
            "credits" => Self::Credits,
            "board" => Self::Board,
            "image" => Self::Image,
            "setup" => Self::Setup,
            "busy" => Self::Busy,
            "version" => Self::Version,
            "refused" => Self::Refused,
            "ended" => Self::Ended,
            "not_paused" => Self::NotPaused,
            "incomplete" => Self::Incomplete,
            "missing" => Self::Missing,
            "api" => Self::Api,
            _ => Self::Helper,
        }
    }
}

impl Failure {
    fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// One line: what happened and what to do about it.
    pub fn explain(&self) -> String {
        let said = self.message.trim();
        let said = said.lines().next().unwrap_or_default();
        match self.kind {
            FailureKind::NoKey => format!(
                "No sim86 key on this machine. sim86 runs on your own sim86 account: run ter at a terminal and it starts `sim86 login` for you, or set {KEY_ENV}"
            ),
            FailureKind::Auth => format!(
                "sim86 refused your key: it is wrong or revoked. Run ter at a terminal and it starts `sim86 login` again, or put a new key in {KEY_ENV}"
            ),
            FailureKind::Credits => format!(
                "Your sim86 account has no credits left for a run ({said}). Add credits on your sim86 account, then run again"
            ),
            FailureKind::Board => format!(
                "sim86 does not take this exercise's board ({said}). {BOARD_FILE} needs fixing in the curriculum"
            ),
            FailureKind::Image => format!("sim86 does not take the program as built ({said})"),
            FailureKind::Setup => format!(
                "sim86 cannot set an input as check.yaml asks ({said}). check.yaml needs fixing in the curriculum"
            ),
            FailureKind::Busy => {
                "Every sim86 simulator is busy. Try again in a few minutes".to_string()
            }
            FailureKind::Version => format!(
                "sim86 no longer takes the sim86 package installed here ({said}). ter updates it at the next run; if that does not help, update ter"
            ),
            FailureKind::Old => format!(
                "sim86 {said} is installed here, and ter needs {OLDEST} or newer. ter upgrades it at the next run (`ter install sim86` does it now)"
            ),
            FailureKind::Refused => format!("sim86 refused to start the run ({said})"),
            FailureKind::Ended => {
                format!("The sim86 run ended before the check's time was up ({said})")
            }
            FailureKind::NotPaused => format!(
                "sim86 did not hold the board at its start, so the first moments were not recorded and the run is not judged ({said})"
            ),
            FailureKind::Incomplete => format!(
                "sim86 could not give every edge of a watched pin, so the run is not judged ({said})"
            ),
            FailureKind::NotApplied => format!(
                "sim86 did not apply the setup's input at its time, so the run is not judged ({said})"
            ),
            FailureKind::Missing => format!(
                "The sim86 package is not installed where ter looks for it ({said}). ter installs it at the next run (`ter install sim86` does it now)"
            ),
            FailureKind::Api => format!("sim86 failed ({said})"),
            FailureKind::Helper => format!("ter's sim86 helper failed ({said})"),
        }
    }
}

/// The part types whose sim86 state carries a picture. Their picture is
/// read even when wired to a line shown: those lines carry a bus.
pub const DISPLAYS: [&str; 1] = ["MAX7219"];

/// The picture a display part shows, from its sim86 state, one string of
/// `0` and `1` per row, the top row first and the left pixel first: a
/// MAX7219's chips side by side, chip 0 on the left, digit register 0 the
/// top row, bit 7 the left pixel. A chip shut down is dark, one in test
/// mode lit, and the rows past its scan limit dark.
pub fn display_rows(state: &Value) -> Option<Vec<String>> {
    let chips = state.get("chips")?.as_array()?;
    if chips.is_empty() {
        return None;
    }
    let mut rows = vec![String::new(); 8];
    for chip in chips {
        let digits = chip.get("digits").and_then(Value::as_array);
        let shutdown = chip
            .get("shutdown")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let test = chip.get("test").and_then(Value::as_bool).unwrap_or(false);
        let scan = chip.get("scan_limit").and_then(Value::as_u64).unwrap_or(7);
        for (y, row) in rows.iter_mut().enumerate() {
            let byte = if test {
                0xff
            } else if shutdown || y as u64 > scan {
                0
            } else {
                digits
                    .and_then(|d| d.get(y))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    & 0xff
            };
            row.push_str(&format!("{byte:08b}"));
        }
    }
    Some(rows)
}

/// One watched net, as the helper read it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Net {
    /// The level at 0 ns: 0, 1, or unknown.
    pub initial: Option<u8>,
    /// `[time in ns, new level]`, in time order.
    pub edges: Vec<(u64, u8)>,
    /// `[from ns, to ns, changes]`: stretches too busy to read change by
    /// change, or no longer held by sim86, with how many times the net
    /// changed in each when sim86 said. Not in `edges`, but for the level
    /// it came out of each at.
    #[serde(default)]
    pub lost: Vec<(u64, u64, Option<u64>)>,
}

/// A scenario event sim86 reported.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Applied {
    #[serde(default, rename = "atNs")]
    pub at_ns: Option<u64>,
    #[serde(default)]
    pub event: Option<String>,
}

/// The account, from the helper's `balance`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Balance {
    /// One credit is one simulated minute.
    pub credits: i64,
    #[serde(default)]
    pub plan: String,
}

#[derive(Debug, Deserialize)]
struct RawError {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    message: String,
}

/// The helper's answer to any call.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Answer {
    #[serde(default)]
    pub helper: u64,
    /// The sim86 package's version.
    #[serde(default)]
    pub sim86: Option<String>,
    #[serde(default)]
    pub python: Option<String>,
    #[serde(default)]
    pub run: Option<String>,
    #[serde(default)]
    pub started_ns: Option<u64>,
    #[serde(default)]
    pub paused_at_start: Option<bool>,
    #[serde(default)]
    pub end_ns: Option<u64>,
    /// Why the recording ends before the timeout: `checked` (ter said
    /// stop once its checks were decided) or `limit` (sim86 ended the
    /// run at its time limit).
    #[serde(default)]
    pub cut: Option<String>,
    #[serde(default)]
    pub pins: BTreeMap<String, Net>,
    /// `[simulated ms, source, line]`.
    #[serde(default)]
    pub serial: Vec<(f64, String, String)>,
    #[serde(default)]
    pub applied: Vec<Applied>,
    /// What each of the request's `display_parts` and `state_fields`
    /// parts showed: `[simulated ms, sim86 state]`, each time it changed.
    #[serde(default)]
    pub displays: BTreeMap<String, Vec<(f64, Value)>>,
    #[serde(default)]
    pub balance: Option<Balance>,
    /// Whether the package finds a key, from the helper's `version`.
    #[serde(default)]
    pub key: Option<bool>,
    /// From the helper's `view`. It holds the key: never print or keep it.
    #[serde(default)]
    pub view: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Raw {
    ok: bool,
    #[serde(default)]
    error: Option<RawError>,
    #[serde(flatten)]
    answer: Answer,
}

/// Read what the helper printed: its last line that is a JSON object.
pub fn parse(stdout: &str) -> Result<Answer, Failure> {
    let raw: Raw = stdout
        .lines()
        .rev()
        .filter(|l| l.trim_start().starts_with('{'))
        .find_map(|l| serde_json::from_str(l).ok())
        .ok_or_else(|| Failure::new(FailureKind::Helper, "it printed no answer"))?;
    if raw.ok {
        return Ok(raw.answer);
    }
    let error = raw.error.unwrap_or(RawError {
        kind: String::new(),
        message: "it gave no reason".into(),
    });
    Err(Failure::new(FailureKind::named(&error.kind), error.message))
}

/// The events of a run the helper recorded, or why it is not judged.
/// `stimuli` are the ones ter planned; each must have been applied on time.
pub fn events(
    answer: &Answer,
    plan: &Plan,
    stimuli: &[Stimulus],
    timeout_ms: u64,
) -> Result<Vec<Event>, Failure> {
    let fail = |kind, message: String| Err(Failure::new(kind, message));
    if answer.paused_at_start != Some(true) || answer.started_ns != Some(0) {
        return fail(
            FailureKind::NotPaused,
            match answer.started_ns {
                Some(ns) => format!("the recording starts {:.3} ms in", ns as f64 / 1e6),
                None => "it did not say where the recording starts".into(),
            },
        );
    }
    let timeout_ns = timeout_ms * 1_000_000;
    // A recording cut short reaches where it was cut, and is judged as
    // far as it goes.
    let end_ns = match (answer.end_ns, &answer.cut) {
        (Some(ns), None) if ns == timeout_ns => ns,
        (Some(ns), Some(_)) if ns <= timeout_ns => ns,
        _ => {
            return fail(
                FailureKind::Ended,
                format!("the recording does not reach {timeout_ms} ms"),
            );
        }
    };
    // What the scenario holds; a set at 0 ms the helper made before the
    // board ran, or it would have refused the run.
    let pressed = |s: &Stimulus| match &s.kind {
        StimulusKind::Press { name } | StimulusKind::Release { name } => Some(name.clone()),
        StimulusKind::Set { name, .. } if s.at_ms > 0 => Some(name.clone()),
        StimulusKind::Set { .. }
        | StimulusKind::Type { .. }
        | StimulusKind::Reset
        | StimulusKind::Power { .. } => None,
    };
    // In a recording cut short, the stimuli that had time to take hold.
    let due = |s: &&Stimulus| {
        s.at_ms < timeout_ms && (answer.cut.is_none() || s.at_ms * 1_000_000 + TAIL_NS <= end_ns)
    };
    for s in stimuli.iter().filter(due) {
        let Some(name) = pressed(s) else { continue };
        let wanted = stimuli
            .iter()
            .filter(|x| x.at_ms == s.at_ms && pressed(x).is_some())
            .count();
        let acted = answer
            .applied
            .iter()
            .filter(|a| a.at_ns == Some(s.at_ms * 1_000_000) && a.event.as_deref() == Some("acted"))
            .count();
        if !plan.buttons.contains_key(&name) || acted < wanted {
            return fail(FailureKind::NotApplied, format!("{name} at {} ms", s.at_ms));
        }
    }
    // Each typed text is a drive of its net that sim86 says it applied.
    let typing = |s: &Stimulus| match &s.kind {
        StimulusKind::Type { name, .. } => Some(name.clone()),
        _ => None,
    };
    for s in stimuli.iter().filter(due) {
        let Some(name) = typing(s) else { continue };
        let wanted = stimuli
            .iter()
            .filter(|x| x.at_ms == s.at_ms && typing(x).is_some())
            .count();
        let applied = answer
            .applied
            .iter()
            .filter(|a| {
                a.at_ns == Some(s.at_ms * 1_000_000) && a.event.as_deref() == Some("applied")
            })
            .count();
        if !plan.ports.contains_key(&name) || applied < wanted {
            return fail(
                FailureKind::NotApplied,
                format!("typing into {name} at {} ms", s.at_ms),
            );
        }
    }

    let mut out = vec![Event::reset(0)];
    for watch in &plan.watch {
        let Some(net) = answer.pins.get(&watch.net) else {
            return fail(
                FailureKind::Incomplete,
                format!("{}: no recording came back", watch.net),
            );
        };
        let level = |v: u8| if v == 0 { Level::Low } else { Level::High };
        let mut last = net.initial.map(level);
        if let Some(initial) = last {
            out.push(Event::pin(0, &watch.pin, initial));
        }
        for &(at_ns, value) in &net.edges {
            if at_ns > end_ns || last == Some(level(value)) {
                continue;
            }
            last = Some(level(value));
            out.push(Event::pin((at_ns + 500) / 1_000, &watch.pin, level(value)));
        }
    }
    // A board can print the same line on two ports at once (the boot
    // messages of an ESP on its UART and its USB serial): once is enough.
    // Two boards printing the same line are two lines.
    let mut seen: Vec<(u64, &str, &str, Option<&str>)> = Vec::new();
    for (t_ms, source, line) in &answer.serial {
        let Some(board) = plan.source_board(source) else {
            continue;
        };
        let t_us = (t_ms.max(0.0) * 1_000.0) as u64;
        if t_us > end_ns / 1_000 {
            continue;
        }
        if seen.iter().any(|(t, s, l, b)| {
            *t == t_us && *l == line.as_str() && *s != source.as_str() && *b == board
        }) {
            continue;
        }
        seen.push((t_us, source, line, board));
        out.push(Event {
            t_us,
            kind: EventKind::Serial {
                text: format!("{line}\n"),
                span_us: SERIAL_SPAN_US,
                board: board.map(str::to_string),
            },
        });
    }
    for part in &plan.displays {
        let mut last: Option<Vec<String>> = None;
        for (t_ms, state) in answer.displays.get(part).into_iter().flatten() {
            let t_us = (t_ms.max(0.0) * 1_000.0).round() as u64;
            let Some(rows) = display_rows(state) else {
                continue;
            };
            if t_us > end_ns / 1_000 || last.as_ref() == Some(&rows) {
                continue;
            }
            last = Some(rows.clone());
            out.push(Event {
                t_us,
                kind: EventKind::Display {
                    part: part.clone(),
                    rows,
                },
            });
        }
    }
    for (part, field) in &plan.states {
        let mut last: Option<&Value> = None;
        for (t_ms, state) in answer.displays.get(part).into_iter().flatten() {
            let t_us = (t_ms.max(0.0) * 1_000.0).round() as u64;
            let Some(value) = state_field(state, field) else {
                continue;
            };
            if t_us > end_ns / 1_000 || last == Some(value) {
                continue;
            }
            last = Some(value);
            out.push(Event {
                t_us,
                kind: EventKind::PartState {
                    part: part.clone(),
                    field: field.clone(),
                    value: value.clone(),
                },
            });
        }
    }
    out.sort_by_key(|e| e.t_us);
    Ok(out)
}

/// The field `field` of a part's sim86 state: a key, or a dotted path
/// through objects and lists (`chips.0.intensity`).
pub fn state_field<'a>(state: &'a Value, field: &str) -> Option<&'a Value> {
    field.split('.').try_fold(state, |v, key| match v {
        Value::Array(items) => key.parse::<usize>().ok().and_then(|i| items.get(i)),
        _ => v.get(key),
    })
}

/// Where a run keeps the program of one board's binary `bin`, without its
/// debug info.
pub fn prepared_name(bin: &str) -> String {
    format!("program-{bin}-nodebug.elf")
}

/// The stretches of the watched nets the helper could not read change by
/// change, by pin and in µs, up to `end_ns`.
pub fn lost(answer: &Answer, plan: &Plan) -> Vec<Lost> {
    let end_ns = answer.end_ns.unwrap_or(u64::MAX);
    let mut out = Vec::new();
    for watch in &plan.watch {
        let Some(net) = answer.pins.get(&watch.net) else {
            continue;
        };
        for &(from_ns, to_ns, edges) in &net.lost {
            if from_ns >= end_ns || to_ns <= from_ns {
                continue;
            }
            out.push(Lost {
                pin: watch.pin.clone(),
                from_us: from_ns / 1_000,
                to_us: to_ns.min(end_ns).div_ceil(1_000),
                edges,
            });
        }
    }
    // A pin watched under two names is one net, said once.
    out.sort_by(|a, b| (a.from_us, &a.pin).cmp(&(b.from_us, &b.pin)));
    out.dedup();
    out
}

/// One line the helper's `live` mode prints while a run goes on.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveLine {
    /// The run exists and the board now runs from 0. `signals`: the
    /// programmed part's pins and the chip signal each is (`D12` is
    /// `PA6`), from sim86's catalog, when it answered. `controls`: each
    /// part with inputs or events, as the page is sent it
    /// (`{id, label, type, controls}`). `onboard`: the LEDs and buttons
    /// on the programmed part's own board (`{kind, name, pin}`, a button
    /// that reads low when pressed `active_low`), from its catalog
    /// description. `analog`: the watched and shown nets that carry volts.
    Started {
        run: String,
        signals: BTreeMap<String, String>,
        controls: Vec<Value>,
        onboard: Vec<Value>,
        analog: Vec<String>,
    },
    /// A net's level at `t_ns` of simulated time, and on an analog net
    /// its voltage (said when it changes, at most every 50 ms of
    /// simulated time).
    Pin {
        t_ns: u64,
        net: String,
        level: u8,
        volts: Option<f64>,
        /// Filled in behind the board: a busy net read in slices.
        late: bool,
        /// A lane net's (see [`LiveLine::Lane`]): for ter's record of the
        /// net only, as the net is shown from its buckets.
        record: bool,
    },
    /// The shown nets the helper measures in buckets of 100 ms, said
    /// before any of their pins (and again after a reset).
    Lane { nets: Vec<String> },
    /// One bucket of a lane net, `from_ns` to `to_ns` of simulated time,
    /// said in order once the board is past it: how many changes it
    /// holds, how many of them rise, the share of it the net is high,
    /// the level it starts and ends at, and while sim86 listed every
    /// change (up to 10,000), each of them; its rate from its periods,
    /// when sim86 measured one.
    Bucket {
        net: String,
        from_ns: u64,
        to_ns: u64,
        edges: u64,
        rises: u64,
        duty: f64,
        start: u8,
        level: u8,
        changes: Option<Vec<(u64, u8)>>,
        hz: Option<f64>,
    },
    /// What a part the request names in `data_parts` shows (a display's
    /// pixels, a servo's angle), whole, at `t_ms` of simulated time: said
    /// each time it changes.
    Data {
        part: String,
        t_ms: f64,
        state: Value,
    },
    /// A line a part printed, at `t_ms` of simulated time.
    Serial {
        t_ms: f64,
        source: String,
        line: String,
    },
    /// How far the board is, `t_ns` of simulated time: said after each
    /// look at the board that finds it further on, pin change or not.
    /// `behind`: the shown nets still being read in slices, each with how
    /// far it is said; their changes up to the board's time come later.
    Time {
        t_ns: u64,
        behind: BTreeMap<String, u64>,
    },
    /// A stretch of a shown net, `from_ns` to `to_ns` of simulated time,
    /// the helper skipped reading (too far behind, too busy, a read that
    /// failed): no change of it there is ever said.
    Gap {
        net: String,
        from_ns: u64,
        to_ns: u64,
    },
    /// The check's window, once its time is up: the shape a `run`
    /// answers with.
    Recording(Box<Answer>),
    /// The recording as far as it is read yet (its `end_ns`), said as
    /// it is read, so ter can judge it before the window is over.
    Part(Box<Answer>),
    /// The run is over: sim86's reason, or `stopped` when ter asked.
    Ended { reason: String },
    /// The answer to what ter asked under `id`: the helper's line (its
    /// `ev` says what was done) or why sim86 refused it.
    Reply {
        id: u64,
        answer: Result<Value, String>,
    },
    /// The helper's last line.
    Done(Result<(), Failure>),
}

/// Read one line of the helper's `live` mode; `None` for anything else.
pub fn live_line(line: &str) -> Option<LiveLine> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    match v.get("ev").and_then(Value::as_str) {
        Some("started") => Some(LiveLine::Started {
            run: text("run")?,
            signals: v
                .get("signals")
                .and_then(Value::as_object)
                .map(|pins| {
                    pins.iter()
                        .filter_map(|(pin, signal)| {
                            Some((pin.clone(), signal.as_str()?.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            controls: v
                .get("controls")
                .and_then(Value::as_array)
                .map(|parts| {
                    parts
                        .iter()
                        .filter(|p| p["id"].is_string() && p["controls"].is_array())
                        .cloned()
                        .collect()
                })
                .unwrap_or_default(),
            onboard: v
                .get("onboard")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter(|i| i["name"].is_string() && i["pin"].is_string())
                        .cloned()
                        .collect()
                })
                .unwrap_or_default(),
            analog: v
                .get("analog")
                .and_then(Value::as_array)
                .map(|nets| {
                    nets.iter()
                        .filter_map(|n| n.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
        }),
        Some("data") => Some(LiveLine::Data {
            part: text("part")?,
            t_ms: v.get("t_ms")?.as_f64()?,
            state: v.get("state").cloned().unwrap_or(Value::Null),
        }),
        Some("pin") => Some(LiveLine::Pin {
            t_ns: v.get("t_ns")?.as_u64()?,
            net: text("net")?,
            level: u8::from(v.get("level")?.as_u64()? != 0),
            volts: v.get("volts").and_then(Value::as_f64),
            late: v.get("late").and_then(Value::as_bool).unwrap_or(false),
            record: v.get("record").and_then(Value::as_bool).unwrap_or(false),
        }),
        Some("lane") => Some(LiveLine::Lane {
            nets: v
                .get("nets")?
                .as_array()?
                .iter()
                .filter_map(|n| n.as_str().map(str::to_string))
                .collect(),
        }),
        Some("gap") => Some(LiveLine::Gap {
            net: text("net")?,
            from_ns: v.get("from_ns")?.as_u64()?,
            to_ns: v.get("to_ns")?.as_u64()?,
        }),
        Some("bucket") => {
            let bit = |k: &str| v.get(k).and_then(Value::as_u64).map(|l| u8::from(l != 0));
            Some(LiveLine::Bucket {
                net: text("net")?,
                from_ns: v.get("from_ns")?.as_u64()?,
                to_ns: v.get("to_ns")?.as_u64()?,
                edges: v.get("edges")?.as_u64()?,
                rises: v.get("rises").and_then(Value::as_u64).unwrap_or(0),
                duty: v.get("duty")?.as_f64()?.clamp(0.0, 1.0),
                level: bit("level")?,
                start: bit("start").or_else(|| bit("level"))?,
                changes: v.get("changes").and_then(Value::as_array).map(|changes| {
                    changes
                        .iter()
                        .filter_map(|c| {
                            Some((c.get(0)?.as_u64()?, u8::from(c.get(1)?.as_u64()? != 0)))
                        })
                        .collect()
                }),
                hz: v.get("hz").and_then(Value::as_f64),
            })
        }
        Some("serial") => Some(LiveLine::Serial {
            t_ms: v.get("t_ms")?.as_f64()?,
            source: text("source")?,
            line: text("line")?,
        }),
        Some("time") => Some(LiveLine::Time {
            t_ns: v.get("t_ns")?.as_u64()?,
            behind: v
                .get("behind")
                .and_then(Value::as_object)
                .map(|nets| {
                    nets.iter()
                        .filter_map(|(net, t)| Some((net.clone(), t.as_u64()?)))
                        .collect()
                })
                .unwrap_or_default(),
        }),
        Some("recording") => serde_json::from_value(v)
            .ok()
            .map(|answer| LiveLine::Recording(Box::new(answer))),
        Some("part") => serde_json::from_value(v)
            .ok()
            .map(|answer| LiveLine::Part(Box::new(answer))),
        Some("ended") => Some(LiveLine::Ended {
            reason: text("reason").unwrap_or_default(),
        }),
        Some("refused") => Some(LiveLine::Reply {
            id: v.get("id")?.as_u64()?,
            answer: Err(text("message").unwrap_or_default()),
        }),
        Some(_) if v.get("id").is_some() => Some(LiveLine::Reply {
            id: v.get("id")?.as_u64()?,
            answer: Ok(v.clone()),
        }),
        Some(_) => None,
        None if v.get("ok").is_some() => Some(LiveLine::Done(parse(line).map(|_| ()))),
        None => None,
    }
}

/// Which of a live run's serial lines are the program's, each once: the
/// rule [`events`] applies to a recording, for lines as they come.
#[derive(Debug, Clone)]
pub struct ProgramLines {
    plan: Plan,
    /// The last few lines let through: time in µs, source, text.
    seen: std::collections::VecDeque<(u64, String, String)>,
}

impl ProgramLines {
    pub fn new(plan: &Plan) -> Self {
        Self {
            plan: plan.clone(),
            seen: Default::default(),
        }
    }

    /// The label of the board that printed a line from `source`, when the
    /// board has several programmed parts.
    pub fn board(&self, source: &str) -> Option<String> {
        self.plan.source_board(source).flatten().map(str::to_string)
    }

    /// Whether to show this line: the programmed part's, and not the same
    /// line again from another of its ports.
    pub fn take(&mut self, t_ms: f64, source: &str, line: &str) -> bool {
        let Some(board) = self.plan.source_board(source) else {
            return false;
        };
        let t_us = (t_ms.max(0.0) * 1_000.0) as u64;
        let part = |s: &str| s.split_once(':').map_or(s, |(p, _)| p).to_string();
        if self.seen.iter().any(|(t, s, l)| {
            *t == t_us && l == line && s != source && (board.is_none() || part(s) == part(source))
        }) {
            return false;
        }
        if self.seen.len() == 64 {
            self.seen.pop_front();
        }
        self.seen
            .push_back((t_us, source.to_string(), line.to_string()));
        true
    }
}

/// The Python that holds the sim86 package, ter's helper beside it, and
/// the learner's key when ter has it (else the package finds its own).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Helper {
    pub python: PathBuf,
    pub script: PathBuf,
    pub key: Option<String>,
}

impl Helper {
    /// Run the helper and read its answer. `log`: where to keep what it
    /// printed.
    pub fn call(
        &self,
        args: &[OsString],
        budget: Duration,
        log: Option<&Path>,
    ) -> Result<Answer, Failure> {
        let mut cmd = self.command(args, log);
        let output = run_with_budget(&mut cmd, budget).map_err(|e| {
            Failure::new(
                FailureKind::Missing,
                format!("could not run {}: {e}", self.python.display()),
            )
        })?;
        if let Some(dir) = log {
            let _ = std::fs::write(dir.join(OUTPUT_LOG), &output.stdout);
            let _ = std::fs::write(dir.join(ERROR_LOG), &output.stderr);
        }
        answered(
            &output.stdout,
            &output.stderr,
            matches!(output.status, Ended::Killed),
            budget,
        )
    }

    /// Run the helper with its stdin open, and hand `on_line` each line
    /// it prints as it prints it; once `on_line` says so, tell the helper
    /// `stop`. The answer is its last line, as [`Self::call`] reads it.
    pub fn call_streaming(
        &self,
        args: &[OsString],
        budget: Duration,
        log: Option<&Path>,
        on_line: &mut dyn FnMut(&str) -> bool,
    ) -> Result<Answer, Failure> {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::process::Stdio;
        use std::sync::mpsc::{RecvTimeoutError, channel};
        use std::time::Instant;

        let mut cmd = self.command(args, log);
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                Failure::new(
                    FailureKind::Missing,
                    format!("could not run {}: {e}", self.python.display()),
                )
            })?;
        let mut stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped");
        let mut stderr = child.stderr.take().expect("piped");
        let (tx, rx) = channel::<String>();
        let out = std::thread::spawn(move || {
            let mut all = Vec::new();
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            while reader.read_until(b'\n', &mut line).unwrap_or(0) > 0 {
                all.extend_from_slice(&line);
                let _ = tx.send(String::from_utf8_lossy(&line).into_owned());
                line.clear();
            }
            all
        });
        let err = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf);
            buf
        });
        let started = Instant::now();
        let mut killed = false;
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(line) => {
                    if on_line(&line)
                        && let Some(mut pipe) = stdin.take()
                    {
                        let _ = pipe.write_all(b"stop\n");
                        let _ = pipe.flush();
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if started.elapsed() > budget {
                let _ = child.kill();
                killed = true;
                break;
            }
        }
        drop(stdin);
        let _ = child.wait();
        let stdout = out.join().unwrap_or_default();
        let stderr = err.join().unwrap_or_default();
        if let Some(dir) = log {
            let _ = std::fs::write(dir.join(OUTPUT_LOG), &stdout);
            let _ = std::fs::write(dir.join(ERROR_LOG), &stderr);
        }
        answered(&stdout, &stderr, killed, budget)
    }

    /// The helper with `args`, run in `dir` when given; not started.
    pub fn command(&self, args: &[OsString], dir: Option<&Path>) -> Command {
        let mut cmd = Command::new(&self.python);
        cmd.arg(&self.script)
            .args(args)
            .env("SIM86_TELEMETRY", "0")
            .env("PYTHONIOENCODING", "utf-8");
        if let Some(key) = &self.key {
            cmd.env(KEY_ENV, key);
        }
        if let Some(dir) = dir {
            cmd.current_dir(dir);
        }
        cmd
    }

    /// The package and Python versions, and whether the package finds a
    /// key. Asks sim86 nothing.
    pub fn version(&self) -> Result<Answer, Failure> {
        self.call(&["version".into()], Duration::from_secs(30), None)
    }

    /// The account's plan and credits: one call to sim86. A package older
    /// than [`OLDEST`] is [`FailureKind::Old`], whatever sim86 said.
    pub fn balance(&self) -> Result<Balance, Failure> {
        let answer = self.call(&["balance".into()], Duration::from_secs(60), None)?;
        if let Some(version) = answer.sim86.as_deref().filter(|v| too_old(v)) {
            return Err(Failure::new(FailureKind::Old, version));
        }
        answer
            .balance
            .ok_or_else(|| Failure::new(FailureKind::Api, "sim86 gave no balance"))
    }

    /// The address of sim86's own page for run `run`, signed in: the key
    /// is in its `#fragment`, so it goes to the learner's browser and
    /// nowhere else. Never print or keep it. Asks sim86 nothing.
    pub fn view(&self, run: &str) -> Result<String, Failure> {
        self.call(&["view".into(), run.into()], Duration::from_secs(30), None)?
            .view
            .ok_or_else(|| Failure::new(FailureKind::Helper, "it gave no address"))
    }
}

/// The helper's answer from what it printed, or why there is none.
fn answered(
    stdout: &[u8],
    stderr: &[u8],
    killed: bool,
    budget: Duration,
) -> Result<Answer, Failure> {
    if killed {
        return Err(Failure::new(
            FailureKind::Helper,
            format!(
                "it did not finish within {} s and was stopped",
                budget.as_secs()
            ),
        ));
    }
    parse(&String::from_utf8_lossy(stdout)).map_err(|mut failure| {
        if failure.kind == FailureKind::Helper {
            let said = String::from_utf8_lossy(stderr);
            if let Some(line) = said.lines().rev().find(|l| !l.trim().is_empty()) {
                failure.message = format!("{}: {}", failure.message, line.trim());
            }
        }
        failure
    })
}

/// `path` from the root: the helper runs in the run folder, so a path
/// relative to where ter runs would name the wrong file there.
pub fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The form sim86 takes a program in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Image {
    /// The ELF as built.
    Elf,
    /// An ESP chip's merged flash image, made with espflash.
    EspMerged { espflash: PathBuf, chip: String },
}

/// sim86 as a venue for one run, in its run folder.
pub struct Sim86 {
    pub helper: Helper,
    /// The exercise's `sim86/board.json`.
    pub board: PathBuf,
    pub run_dir: PathBuf,
    pub plan: Plan,
    pub image: Image,
    pub timeout_ms: u64,
    /// Filled in by the caller: what the capture header carries.
    pub capture: Capture,
    /// The program in the form sim86 takes, once prepared.
    pub program: Option<PathBuf>,
    /// Judges the recording as it is read: once it says
    /// [`Decision::Done`], the run ends there. None: the run goes to the
    /// timeout.
    pub decide: Option<Decide>,
}

impl Sim86 {
    pub const PROVIDES: [Kind; 6] = [
        Kind::Serial,
        Kind::Pins,
        Kind::Reset,
        Kind::Stimulus,
        Kind::Display,
        Kind::PartState,
    ];

    /// How long sim86 may spend on `timeout_ms` of simulated time, on its
    /// own clock: the board runs at about real time, slower when a net is
    /// busy, and the recording is read back before the run is stopped.
    pub fn realtime_ms(timeout_ms: u64) -> u64 {
        Self::realtime_ms_on(timeout_ms, 1)
    }

    /// The same for `boards` programmed boards: a board of several runs
    /// slower than one, so each programmed board adds one board's time.
    pub fn realtime_ms_on(timeout_ms: u64, boards: usize) -> u64 {
        120_000 + timeout_ms * 10 * boards.max(1) as u64
    }

    /// How long ter waits for the helper: the run, and before it the
    /// upload and the wait for a free simulator.
    pub fn budget(timeout_ms: u64) -> Duration {
        Self::budget_on(timeout_ms, 1)
    }

    /// The same for `boards` programmed boards.
    pub fn budget_on(timeout_ms: u64, boards: usize) -> Duration {
        Duration::from_millis(Self::realtime_ms_on(timeout_ms, boards)) + Duration::from_secs(360)
    }

    /// The program each programmed part takes, as prepared: the board's own
    /// when the boards run different programs, else `program`.
    fn firmware(&self, program: &Path) -> serde_json::Map<String, Value> {
        self.plan
            .programmed()
            .iter()
            .map(|p| {
                let own = self
                    .plan
                    .programs
                    .get(*p)
                    .map(|bin| self.run_dir.join(prepared_name(bin)));
                (
                    p.to_string(),
                    json!(absolute(own.as_deref().unwrap_or(program))),
                )
            })
            .collect()
    }

    /// What the helper is asked to run.
    pub fn request(&self, stimuli: &[Stimulus], program: &Path) -> Value {
        let nets: Vec<&str> = self.plan.watch.iter().map(|w| w.net.as_str()).collect();
        let mut request = json!({
            "board": absolute(&self.board),
            "firmware": self.firmware(program),
            "watch": nets,
            "scenario": scenario(stimuli, &self.plan.buttons),
            "set": start_sets(stimuli, &self.plan.buttons),
            "display_parts": self.plan.displays,
            "timeout_ms": self.timeout_ms,
            "realtime_ms": Self::realtime_ms_on(self.timeout_ms, self.plan.programmed().len()),
        });
        // Only a run that types sends "type", so every other request is
        // the one it was before.
        let typing = typed(stimuli, &self.plan.ports);
        if !typing.is_empty() {
            request["type"] = json!(typing);
        }
        // Only a run whose checks read a part's state sends "state_fields".
        if !self.plan.states.is_empty() {
            let mut fields = serde_json::Map::new();
            for (part, field) in &self.plan.states {
                let list = fields.entry(part.clone()).or_insert_with(|| json!([]));
                if let Some(list) = list.as_array_mut() {
                    list.push(json!(field));
                }
            }
            request["state_fields"] = Value::Object(fields);
        }
        request
    }

    /// What the helper's `live` mode is asked to run: no simulated-time
    /// limit, and `realtime_ms` on sim86's own clock as the stop of last
    /// resort, for a run ter is no longer there to stop. `show`: nets
    /// streamed beside the watched ones, never read into the recording.
    pub fn live_request(
        &self,
        stimuli: &[Stimulus],
        program: &Path,
        realtime_ms: u64,
        show: &[String],
    ) -> Value {
        let mut request = self.request(stimuli, program);
        if let Some(fields) = request.as_object_mut() {
            fields.insert("realtime_ms".into(), json!(realtime_ms));
            fields.insert("show".into(), json!(show));
        }
        request
    }

    /// The recording of a run the helper answered with.
    pub fn recording(
        &self,
        answer: &Answer,
        stimuli: &[Stimulus],
        started_at: String,
    ) -> Result<Recording, Failure> {
        let events = events(answer, &self.plan, stimuli, self.timeout_ms)?;
        let mut capture = self.capture.clone();
        capture.venue = "sim86".into();
        capture.provides = self.provides();
        capture.pins = self.plan.watch.iter().map(|w| w.pin.clone()).collect();
        capture.stimuli = stimuli.to_vec();
        capture.cut = answer.cut.clone();
        capture.end_us = match &answer.cut {
            Some(_) => answer.end_ns.unwrap_or(0) / 1_000,
            None => self.timeout_ms * 1_000,
        };
        capture.lost = lost(answer, &self.plan);
        capture.started_at = started_at;
        capture.ended_at = crate::rfc3339_now();
        Ok(Recording { capture, events })
    }

    /// A helper failure as the venue's, with what the helper left in the
    /// run folder.
    pub fn failure(&self, failure: &Failure) -> VenueError {
        let read = |f| std::fs::read_to_string(self.run_dir.join(f)).unwrap_or_default();
        VenueError::unavailable(
            failure.explain(),
            format!(
                "{}\n{}{}",
                failure.message,
                read(ERROR_LOG),
                read(OUTPUT_LOG)
            ),
        )
    }
}

impl Venue for Sim86 {
    fn name(&self) -> &'static str {
        "sim86"
    }

    fn provides(&self) -> EventKinds {
        Self::PROVIDES.into()
    }

    fn prepare(&mut self, elf: &Path) -> Result<(), VenueError> {
        // Boards with programs of their own: each binary was built and kept
        // beside `elf`, and goes to its board without its debug info.
        if !self.plan.programs.is_empty() {
            if !matches!(self.image, Image::Elf) {
                return Err(VenueError::unavailable(
                    "A program per board runs on boards that take an ELF only",
                    String::new(),
                ));
            }
            let dir = elf.parent().unwrap_or(Path::new("."));
            for bin in self.plan.programs.values() {
                let built = dir.join(format!("{bin}{}", std::env::consts::EXE_SUFFIX));
                let built = if built.is_file() {
                    built
                } else {
                    dir.join(bin)
                };
                if !built.is_file() {
                    return Err(VenueError::unavailable(
                        format!(
                            "The program {bin} was not built: check.yaml gives it to a board, so src/bin/{bin}.rs has to build"
                        ),
                        String::new(),
                    ));
                }
                let small = self.run_dir.join(prepared_name(bin));
                if without_debug(&built, &small).is_err() {
                    std::fs::copy(&built, &small).map_err(|e| {
                        VenueError::unavailable(
                            format!("Could not copy the program {}: {e}", built.display()),
                            String::new(),
                        )
                    })?;
                }
            }
        }
        self.program = Some(match &self.image {
            // The debug info is most of a program and sim86 never reads
            // it: a copy without it uploads sooner. The program itself
            // stays as it is, for the board and the probe.
            Image::Elf => {
                let small = self.run_dir.join(NO_DEBUG);
                match without_debug(elf, &small) {
                    Ok(()) => small,
                    Err(_) => elf.to_path_buf(),
                }
            }
            Image::EspMerged { espflash, chip } => {
                let image = self.run_dir.join(FIRMWARE);
                let args: Vec<OsString> = vec![
                    "save-image".into(),
                    "--chip".into(),
                    chip.into(),
                    "--merge".into(),
                    elf.into(),
                    image.clone().into(),
                ];
                let made = ter_flash::run_tool(espflash, &args, Duration::from_secs(120)).map_err(
                    |e| {
                        VenueError::unavailable(
                            format!("Could not run {}: {e}", espflash.display()),
                            String::new(),
                        )
                    },
                )?;
                if !made.ok || !image.is_file() {
                    return Err(VenueError::unavailable(
                        "espflash could not make the flash image sim86 runs",
                        made.output,
                    ));
                }
                image
            }
        });
        Ok(())
    }

    fn reset(&mut self) -> Result<(), VenueError> {
        // Every simulation starts from reset.
        Ok(())
    }

    fn run(&mut self, stimuli: &[Stimulus], budget: Duration) -> Result<Recording, VenueError> {
        let program = self.program.clone().ok_or_else(|| {
            VenueError::unavailable("The program was not prepared for sim86", String::new())
        })?;
        let request = absolute(&self.run_dir.join(REQUEST_FILE));
        let mut asked = self.request(stimuli, &program);
        if self.decide.is_some() {
            asked["stream"] = json!(true);
        }
        let text = serde_json::to_string_pretty(&asked).expect("the request serialises");
        std::fs::write(&request, text).map_err(|e| {
            VenueError::unavailable(format!("Could not write {}: {e}", request.display()), "")
        })?;
        let started_at = crate::rfc3339_now();
        let args: [OsString; 2] = ["run".into(), request.into()];
        let answered = match self.decide.clone() {
            None => self.helper.call(&args, budget, Some(&self.run_dir)),
            Some(decide) => {
                // Each piece read is judged; once the checks are decided,
                // the run ends there.
                let mut stopping = false;
                let mut on_line = |line: &str| {
                    if stopping {
                        return false;
                    }
                    let Some(LiveLine::Part(mut part)) = live_line(line) else {
                        return false;
                    };
                    part.cut = Some(CUT_CHECKED.into());
                    stopping = self
                        .recording(&part, stimuli, started_at.clone())
                        .is_ok_and(|rec| decide(&rec) == Decision::Done);
                    stopping
                };
                self.helper
                    .call_streaming(&args, budget, Some(&self.run_dir), &mut on_line)
            }
        };
        // The image is made from the program in the build cache; a copy
        // per run would only fill the disk.
        let _ = std::fs::remove_file(self.run_dir.join(FIRMWARE));
        answered
            .and_then(|answer| {
                let recording = self.recording(&answer, stimuli, started_at)?;
                // A run sim86 ended short of the timeout is judged as far
                // as it went only when that decides something.
                let judged = match (&answer.cut, &self.decide) {
                    (None, _) => true,
                    (Some(cut), _) if cut == CUT_CHECKED => true,
                    (Some(_), Some(decide)) => decide(&recording) != Decision::Open,
                    (Some(_), None) => false,
                };
                if !judged {
                    return Err(Failure::new(
                        FailureKind::Ended,
                        format!(
                            "sim86 ended the run at {:.3} s, before the checks' {:.3} s",
                            answer.end_ns.unwrap_or(0) as f64 / 1e9,
                            self.timeout_ms as f64 / 1e3
                        ),
                    ));
                }
                Ok(recording)
            })
            .map_err(|failure| self.failure(&failure))
    }

    fn recover(&mut self) -> Recovery {
        Recovery::NotNeeded
    }
}

/// Writes `elf` to `to` without its `.debug_*` sections. Everything the
/// program loads, its symbols and its `.defmt` table stay as they are.
fn without_debug(elf: &Path, to: &Path) -> Result<(), String> {
    let data = std::fs::read(elf).map_err(|e| e.to_string())?;
    let mut builder = object::build::elf::Builder::read(&*data).map_err(|e| e.to_string())?;
    for section in builder.sections.iter_mut() {
        let name = String::from_utf8_lossy(&section.name);
        let debug = name
            .trim_start_matches(".rela")
            .trim_start_matches(".rel")
            .starts_with(".debug_");
        if debug && section.sh_flags & u64::from(object::elf::SHF_ALLOC) == 0 {
            section.delete = true;
        }
    }
    let mut out = Vec::with_capacity(data.len());
    builder.write(&mut out).map_err(|e| e.to_string())?;
    std::fs::write(to, out).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pilot's uFerris board: an LED on D1, a button on D3.
    const UFERRIS: &str = r#"{"name": "ter-uferris-c3-basic",
      "parts": [{"id": "mcu", "type": "XiaoESP32C3", "firmware": "fw.bin"},
                {"id": "led1", "type": "Led", "config": {"color": "red"}},
                {"id": "btn1", "type": "Btn"}],
      "wires": [["mcu.D1", "led1.+"], ["led1.-", "mcu.GND"],
                ["btn1.L1", "mcu.D3"], ["btn1.L2", "mcu.GND"]],
      "limits": {"duration": "30s"}}"#;
    const UFERRIS_PINS: &str = r#"{"user_led": "mcu.D1", "user_button": {"part": "btn1"},
      "buzzer": "mcu.D2", "level_user_led": {"part": "led1", "key": "intensity"}}"#;
    const NUCLEO: &str = r#"{"parts": [{"id": "mcu", "type": "NucleoF401RE", "firmware": "fw.elf"},
                {"id": "probe", "type": "Led"}],
      "wires": [{"from": "mcu.D13", "to": "probe.+"}, {"from": "probe.-", "to": "mcu.GND"}]}"#;
    const NUCLEO_PINS: &str =
        r#"{"user_led": "mcu.D13", "user_button": {"part": "mcu", "input": "button"}}"#;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn press(at_ms: u64, name: &str) -> Stimulus {
        Stimulus {
            at_ms,
            kind: StimulusKind::Press { name: name.into() },
        }
    }

    fn release(at_ms: u64, name: &str) -> Stimulus {
        Stimulus {
            at_ms,
            kind: StimulusKind::Release { name: name.into() },
        }
    }

    #[test]
    fn watched_pins_become_nets_and_pressed_ones_buttons() {
        let p = plan(
            UFERRIS,
            UFERRIS_PINS,
            &names(&["user_led", "user_led"]),
            &names(&["user_button"]),
            &[],
        )
        .unwrap();
        assert_eq!(p.mcu, "mcu");
        assert_eq!(
            p.watch,
            vec![Watch {
                pin: "user_led".into(),
                net: "mcu.D1".into()
            }]
        );
        assert_eq!(
            p.buttons["user_button"],
            Button::Part {
                part: "btn1".into()
            }
        );

        let p = plan(
            NUCLEO,
            NUCLEO_PINS,
            &names(&["user_led"]),
            &names(&["user_button"]),
            &[],
        )
        .unwrap();
        assert_eq!(p.watch[0].net, "mcu.D13");
        assert_eq!(
            p.buttons["user_button"],
            Button::Input {
                part: "mcu".into(),
                input: "button".into()
            }
        );
    }

    #[test]
    fn a_pin_with_no_wire_is_refused_naming_it() {
        // D2 is in the pin map, and no wire in the board takes it anywhere.
        let err = plan(UFERRIS, UFERRIS_PINS, &names(&["buzzer"]), &[], &[]).unwrap_err();
        assert_eq!(
            err,
            WiringError::NoWire {
                pin: "buzzer".into(),
                net: "mcu.D2".into()
            }
        );
        assert!(err.to_string().contains("no wire"), "{err}");
        assert_eq!(err.pin(), Some("buzzer"));
        // A bare board has no net at all.
        let bare = r#"{"parts": [{"id": "mcu", "type": "NucleoF401RE", "firmware": "fw.elf"}], "wires": []}"#;
        assert!(matches!(
            plan(bare, NUCLEO_PINS, &names(&["user_led"]), &[], &[]),
            Err(WiringError::NoWire { .. })
        ));
        // Serial checks need no net.
        assert!(plan(bare, "{}", &[], &[], &[]).unwrap().watch.is_empty());
    }

    #[test]
    fn a_pin_map_that_cannot_serve_the_check_is_named() {
        let watch =
            |pins: &str, pin: &str| plan(UFERRIS, pins, &names(&[pin]), &[], &[]).unwrap_err();
        assert_eq!(
            watch(UFERRIS_PINS, "ldr"),
            WiringError::NotInPins("ldr".into())
        );
        assert_eq!(
            watch(UFERRIS_PINS, "user_button"),
            WiringError::NotANet("user_button".into())
        );
        assert_eq!(
            watch(r#"{"user_led": "cpu.D1"}"#, "user_led"),
            WiringError::NoPart {
                pin: "user_led".into(),
                part: "cpu".into()
            }
        );
        assert_eq!(
            plan(UFERRIS, UFERRIS_PINS, &[], &names(&["user_led"]), &[]).unwrap_err(),
            WiringError::NotAButton("user_led".into())
        );
        assert_eq!(
            plan(
                UFERRIS,
                r#"{"b": {"part": "btn9"}}"#,
                &[],
                &names(&["b"]),
                &[]
            )
            .unwrap_err(),
            WiringError::NoPart {
                pin: "b".into(),
                part: "btn9".into()
            }
        );
        assert!(matches!(
            plan("nope", "{}", &[], &[], &[]),
            Err(WiringError::BadBoard(_))
        ));
        assert!(matches!(
            plan(UFERRIS, "[]", &[], &[], &[]),
            Err(WiringError::BadPins(_))
        ));
        let none = r#"{"parts": [{"id": "led1", "type": "Led"}], "wires": []}"#;
        assert_eq!(
            plan(none, "{}", &[], &[], &[]).unwrap_err(),
            WiringError::Programs(0)
        );
    }

    #[test]
    fn presses_become_a_scenario_planned_before_the_board_starts() {
        let part = plan(UFERRIS, UFERRIS_PINS, &[], &names(&["user_button"]), &[]).unwrap();
        let stimuli = [press(1500, "user_button"), release(1700, "user_button")];
        assert_eq!(
            scenario(&stimuli, &part.buttons).unwrap(),
            json!({"name": "ter-setup", "events": [
                {"at": "1500ms", "env": {"part": "btn1", "action": "pressed"}},
                {"at": "1700ms", "env": {"part": "btn1", "action": "released"}},
            ]})
        );
        let input = plan(NUCLEO, NUCLEO_PINS, &[], &names(&["user_button"]), &[]).unwrap();
        assert_eq!(
            scenario(&stimuli[..1], &input.buttons).unwrap()["events"][0]["env"],
            json!({"part": "mcu", "input": "button", "value": 1.0})
        );
        assert_eq!(scenario(&[], &part.buttons), None);
    }

    #[test]
    fn the_scenarios_presses_are_told_as_the_page_tells_its_own() {
        let input = plan(NUCLEO, NUCLEO_PINS, &[], &names(&["user_button"]), &[]).unwrap();
        // In board-time order, whatever the order in check.yaml.
        let stimuli = [
            press(9050, "user_button"),
            release(9200, "user_button"),
            press(6050, "user_button"),
            release(6200, "user_button"),
        ];
        let told = setup_controls(&stimuli, &input.buttons);
        let said: Vec<_> = told
            .iter()
            .map(|s| (s.at_ms, s.event, s.data.clone()))
            .collect();
        let b1 = |value: f64| json!({"part": "mcu", "name": "button", "value": value});
        assert_eq!(
            said,
            [
                (6050, "input", b1(1.0)),
                (6200, "input", b1(0.0)),
                (9050, "input", b1(1.0)),
                (9200, "input", b1(0.0)),
            ]
        );
        let part = plan(UFERRIS, UFERRIS_PINS, &[], &names(&["user_button"]), &[]).unwrap();
        let told = setup_controls(&stimuli[..2], &part.buttons);
        assert_eq!(
            told.iter()
                .map(|s| (s.event, s.data.clone()))
                .collect::<Vec<_>>(),
            [
                ("action", json!({"part": "btn1", "action": "pressed"})),
                ("action", json!({"part": "btn1", "action": "released"})),
            ]
        );
        assert!(setup_controls(&[], &part.buttons).is_empty());
    }

    const DIAL_PINS: &str = r#"{"pot": {"part": "rv1", "input": "position"},
      "pressed": {"part": "rv1"}, "wire": "mcu.A0"}"#;

    fn set(at_ms: u64, value: f64) -> Stimulus {
        Stimulus {
            at_ms,
            kind: StimulusKind::Set {
                name: "pot".into(),
                value: Some(value),
            },
        }
    }

    #[test]
    fn sets_become_input_events_and_the_start_value_is_set_before_the_run() {
        let p = plan(VOLTMETER, DIAL_PINS, &[], &[], &names(&["pot"])).unwrap();
        assert_eq!(
            p.buttons["pot"],
            Button::Input {
                part: "rv1".into(),
                input: "position".into()
            }
        );
        let stimuli = [set(0, 0.0), set(3000, 0.9)];
        assert_eq!(
            scenario(&stimuli, &p.buttons).unwrap(),
            json!({"name": "ter-setup", "events": [
                {"at": "3000ms", "env": {"part": "rv1", "input": "position", "value": 0.9}},
            ]})
        );
        assert_eq!(scenario(&stimuli[..1], &p.buttons), None);
        // The page is told of both, the start value at 0 ms too.
        assert_eq!(
            setup_controls(&stimuli, &p.buttons)
                .iter()
                .map(|s| (s.at_ms, s.data["value"].clone()))
                .collect::<Vec<_>>(),
            [(0, json!(0.0)), (3000, json!(0.9))]
        );
        assert_eq!(
            start_sets(&stimuli, &p.buttons),
            vec![
                json!({"pin": "pot", "part": "rv1", "input": "position", "value": 0.0, "at_ms": 0}),
                json!({"pin": "pot", "part": "rv1", "input": "position", "value": 0.9, "at_ms": 3000}),
            ]
        );
        assert!(start_sets(&[press(5, "pot")], &p.buttons).is_empty());

        // A set pin needs a part and its input; a net or a bare part is not one.
        for pin in ["pressed", "wire"] {
            assert_eq!(
                plan(VOLTMETER, DIAL_PINS, &[], &[], &names(&[pin])).unwrap_err(),
                WiringError::NotAnInput(pin.into())
            );
        }
        let err = plan(VOLTMETER, DIAL_PINS, &[], &[], &names(&["ldr"])).unwrap_err();
        assert_eq!(err, WiringError::NotInPins("ldr".into()));
        let elsewhere = r#"{"pot": {"part": "rv9", "input": "position"}}"#;
        assert!(matches!(
            plan(VOLTMETER, elsewhere, &[], &[], &names(&["pot"])).unwrap_err(),
            WiringError::NoPart { .. }
        ));
        assert!(
            WiringError::NotAnInput("pot".into())
                .to_string()
                .contains("pot")
        );
    }

    #[test]
    fn a_null_set_goes_to_sim86_as_null() {
        let p = plan(VOLTMETER, DIAL_PINS, &[], &[], &names(&["pot"])).unwrap();
        let none = |at_ms| Stimulus {
            at_ms,
            kind: StimulusKind::Set {
                name: "pot".into(),
                value: None,
            },
        };
        let stimuli = [none(0), set(1000, 0.5), none(2000)];
        assert_eq!(
            scenario(&stimuli, &p.buttons).unwrap(),
            json!({"name": "ter-setup", "events": [
                {"at": "1000ms", "env": {"part": "rv1", "input": "position", "value": 0.5}},
                {"at": "2000ms", "env": {"part": "rv1", "input": "position", "value": null}},
            ]})
        );
        assert_eq!(
            start_sets(&stimuli, &p.buttons)[0],
            json!({"pin": "pot", "part": "rv1", "input": "position", "value": null, "at_ms": 0})
        );
    }

    #[test]
    fn a_set_at_0_ms_is_told_to_the_page_but_not_in_the_scenario() {
        let p = plan(VOLTMETER, DIAL_PINS, &[], &[], &names(&["pot"])).unwrap();
        let none = Stimulus {
            at_ms: 0,
            kind: StimulusKind::Set {
                name: "pot".into(),
                value: None,
            },
        };
        let stimuli = [set(1500, 0.5), none, set(0, 0.2)];
        assert_eq!(
            scenario(&stimuli, &p.buttons).unwrap()["events"],
            json!([{"at": "1500ms", "env": {"part": "rv1", "input": "position", "value": 0.5}}])
        );
        let told: Vec<_> = setup_controls(&stimuli, &p.buttons)
            .into_iter()
            .map(|s| (s.at_ms, s.event, s.data))
            .collect();
        let pot = |value: Value| json!({"part": "rv1", "name": "position", "value": value});
        // The start values first, in check.yaml's order, then the rest.
        assert_eq!(
            told,
            [
                (0, "input", pot(Value::Null)),
                (0, "input", pot(json!(0.2))),
                (1500, "input", pot(json!(0.5))),
            ]
        );
        assert_eq!(scenario(&stimuli[1..], &p.buttons), None);
        assert_eq!(setup_controls(&stimuli[1..], &p.buttons).len(), 2);
    }

    #[test]
    fn a_displays_pictures_are_events_once_each_change() {
        let text = r#"{"helper": 20, "ok": true, "started_ns": 0, "paused_at_start": true, "end_ns": 1000000000,
          "pins": {}, "serial": [], "applied": [],
          "displays": {"u1": [
            [2.5, {"chips": [{"digits": [170, 85, 170, 85, 170, 85, 170, 85], "scan_limit": 7}]}],
            [3.0, {"chips": [{"digits": [170, 85, 170, 85, 170, 85, 170, 85], "scan_limit": 7, "intensity": 3}]}],
            [503.25, {"chips": [{"digits": [85, 170, 85, 170, 85, 170, 85, 170], "scan_limit": 7}]}],
            [1200, {"chips": [{"digits": [0, 0, 0, 0, 0, 0, 0, 0]}]}]
          ]}}"#;
        let answer = parse(&text.replace('\n', " ")).unwrap();
        let mut p = nucleo_plan();
        p.watch.clear();
        p.displays = vec!["u1".into()];
        let got = events(&answer, &p, &[], 1000).unwrap();
        let rows = |e: &Event| match &e.kind {
            EventKind::Display { part, rows } => (e.t_us, part.clone(), rows[0].clone()),
            other => panic!("{other:?}"),
        };
        assert_eq!(got[0], Event::reset(0));
        assert_eq!(
            got[1..].iter().map(rows).collect::<Vec<_>>(),
            vec![
                (2_500, "u1".to_string(), "10101010".to_string()),
                (503_250, "u1".to_string(), "01010101".to_string()),
            ]
        );
        // The request names the parts, so the helper keeps their pictures.
        let mut sim = Sim86 {
            helper: Helper {
                python: "python".into(),
                script: "ter_sim86.py".into(),
                key: None,
            },
            board: PathBuf::from("b.json"),
            run_dir: PathBuf::from("."),
            plan: p,
            image: Image::Elf,
            timeout_ms: 1000,
            capture: Capture::default(),
            program: None,
            decide: None,
        };
        assert_eq!(
            sim.request(&[], Path::new("x.elf"))["display_parts"],
            json!(["u1"])
        );
        sim.plan.displays.clear();
        assert_eq!(
            sim.request(&[], Path::new("x.elf"))["display_parts"],
            json!([])
        );
    }

    #[test]
    fn a_parts_state_fields_are_events_once_each_change() {
        let text = r#"{"helper": 23, "ok": true, "started_ns": 0, "paused_at_start": true, "end_ns": 1000000000,
          "pins": {}, "serial": [], "applied": [],
          "displays": {"u1": [
            [2.5, {"chips": [{"intensity": 0}], "display_buffer": "CAg="}],
            [40, {"chips": [{"intensity": 0}], "display_buffer": "CAg=", "powered": true}],
            [140, {"chips": [{"intensity": 1}], "display_buffer": "GBg="}],
            [1200, {"chips": [{"intensity": 2}], "display_buffer": "KCg="}]
          ]}}"#;
        let answer = parse(&text.replace('\n', " ")).unwrap();
        let mut p = nucleo_plan();
        p.watch.clear();
        p.states = vec![
            ("u1".into(), "display_buffer".into()),
            ("u1".into(), "chips.0.intensity".into()),
        ];
        let got = events(&answer, &p, &[], 1000).unwrap();
        let said = |e: &Event| match &e.kind {
            EventKind::PartState { part, field, value } => {
                (e.t_us, format!("{part}.{field}"), value.clone())
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(got[0], Event::reset(0));
        assert_eq!(
            got[1..].iter().map(said).collect::<Vec<_>>(),
            vec![
                (2_500, "u1.display_buffer".to_string(), json!("CAg=")),
                (2_500, "u1.chips.0.intensity".to_string(), json!(0)),
                (140_000, "u1.display_buffer".to_string(), json!("GBg=")),
                (140_000, "u1.chips.0.intensity".to_string(), json!(1)),
            ]
        );
        assert_eq!(
            state_field(&json!({"a": [{"b": 3}]}), "a.0.b"),
            Some(&json!(3))
        );
        assert_eq!(state_field(&json!({"a": [1]}), "a.1"), None);
        // Only a run whose checks read a state field asks for it.
        let mut sim = Sim86 {
            helper: Helper {
                python: "python".into(),
                script: "ter_sim86.py".into(),
                key: None,
            },
            board: PathBuf::from("b.json"),
            run_dir: PathBuf::from("."),
            plan: p,
            image: Image::Elf,
            timeout_ms: 1000,
            capture: Capture::default(),
            program: None,
            decide: None,
        };
        assert_eq!(
            sim.request(&[], Path::new("x.elf"))["state_fields"],
            json!({"u1": ["display_buffer", "chips.0.intensity"]})
        );
        sim.plan.states.clear();
        assert!(
            sim.request(&[], Path::new("x.elf"))
                .get("state_fields")
                .is_none()
        );
    }

    #[test]
    fn a_set_sim86_did_not_apply_is_never_judged() {
        let answer = parse(NUCLEO_RUN).unwrap();
        let mut p = nucleo_plan();
        p.buttons.insert(
            "pot".into(),
            Button::Input {
                part: "mcu".into(),
                input: "pot".into(),
            },
        );
        // sim86 acted at 1000 and 1200 ms, nothing at 2000 ms.
        let err = events(&answer, &p, &[set(2000, 1.0)], 3000).unwrap_err();
        assert_eq!(err.kind, FailureKind::NotApplied);
        assert!(err.message.contains("pot at 2000 ms"), "{}", err.message);
        assert!(events(&answer, &p, &[set(1000, 1.0)], 3000).is_ok());
        // A start value is the helper's to make before the run: not in the
        // scenario, so not looked for among the acted events.
        assert!(events(&answer, &p, &[set(0, 1.0)], 3000).is_ok());
    }

    /// A Nucleo whose D0 (the console's RX, PA3 with SB62 made) is wired
    /// to a test point, so ter can drive it.
    const NUCLEO_RX: &str = r#"{"parts": [{"id": "mcu", "type": "NucleoF401RE", "firmware": "fw.elf", "config": {"inputs": {"sb62": 1}}},
                {"id": "tp", "type": "TestPoint"}],
      "wires": [{"from": "mcu.D0", "to": "tp.1"}]}"#;
    const NUCLEO_RX_PINS: &str = r#"{"console_rx": "mcu.D0", "user_led": "mcu.D13", "loose": "mcu.D7",
      "user_button": {"part": "mcu", "input": "button"}}"#;

    fn typed_at(at_ms: u64, name: &str, text: &str) -> Stimulus {
        Stimulus {
            at_ms,
            kind: StimulusKind::Type {
                name: name.into(),
                text: text.into(),
                baud: 115_200,
            },
        }
    }

    #[test]
    fn a_type_step_goes_to_sim86_as_a_drive_of_its_net_bit_by_bit() {
        let ports = typing(NUCLEO_RX, NUCLEO_RX_PINS, &names(&["console_rx"])).unwrap();
        assert_eq!(ports["console_rx"], "mcu.D0");
        let stimuli = [press(500, "user_button"), typed_at(1000, "console_rx", "a")];
        assert_eq!(
            typed(&stimuli, &ports),
            vec![json!({
                "pin": "console_rx",
                "net": "mcu.D0",
                "at_ms": 1000,
                "steps": [[0, "high"], [86_806, "low"], [95_486, "high"], [104_167, "low"],
                          [138_889, "high"], [156_250, "low"], [164_931, "high"],
                          [173_611, "release"]],
            })]
        );
        // A typed port is not a button: no scenario event, no start value.
        assert_eq!(scenario(&stimuli[1..], &BTreeMap::new()), None);

        // A port with no wire, one that is a part, one not in the map.
        assert_eq!(
            typing(NUCLEO_RX, NUCLEO_RX_PINS, &names(&["loose"])).unwrap_err(),
            WiringError::NoWire {
                pin: "loose".into(),
                net: "mcu.D7".into()
            }
        );
        let part = typing(NUCLEO_RX, NUCLEO_RX_PINS, &names(&["user_button"])).unwrap_err();
        assert_eq!(part, WiringError::NotAPort("user_button".into()));
        assert_eq!(part.pin(), Some("user_button"));
        assert!(part.to_string().contains("user_button"), "{part}");
        assert!(typing(NUCLEO_RX, NUCLEO_RX_PINS, &names(&["cmd_rx"])).is_err());
    }

    #[test]
    fn typing_sim86_did_not_apply_is_never_judged() {
        let mut p = nucleo_plan();
        p.ports = typing(NUCLEO_RX, NUCLEO_RX_PINS, &names(&["console_rx"])).unwrap();
        let run = |applied: &str| {
            parse(&NUCLEO_RUN.replace(r#""applied": ["#, &format!(r#""applied": [{applied}"#)))
                .unwrap()
        };
        let typed_a = [typed_at(1500, "console_rx", "a")];
        let err = events(&run(""), &p, &typed_a, 3000).unwrap_err();
        assert_eq!(err.kind, FailureKind::NotApplied);
        assert!(
            err.message.contains("typing into console_rx at 1500 ms"),
            "{}",
            err.message
        );
        let applied = r#"{"atNs": 1500000000, "event": "applied", "plan": 3}, "#;
        assert!(events(&run(applied), &p, &typed_a, 3000).is_ok());
        // Past the run's end it was never due.
        assert!(events(&run(""), &p, &[typed_at(4000, "console_rx", "a")], 3000).is_ok());
    }

    /// What the helper printed for the pilot's Nucleo button toggle
    /// (sim86 0.1.4, 2026-11-23), the run id shortened.
    const NUCLEO_RUN: &str = r#"{"helper": 1, "ok": true, "python": "3.12.3", "sim86": "0.1.4", "run": "01a209b6", "started_ns": 0, "paused_at_start": true, "end_ns": 3000000000, "pins": {"mcu.D13": {"initial": 0, "edges": [[1000003063, 1]], "reads": 0}}, "serial": [], "applied": [{"atNs": 0, "event": "reached"}, {"atNs": 1000000000, "action": "input:button=1", "event": "acted"}, {"atNs": 1000000000, "event": "cleared"}, {"atNs": 1200000000, "action": "input:button=0", "event": "acted"}, {"atNs": 1200000000, "event": "cleared"}], "wall_s": 6.6}"#;

    #[test]
    fn two_boards_print_only_on_their_console_port() {
        let mut p = nucleo_plan();
        p.boards = vec![("A".into(), "boardA".into()), ("B".into(), "boardB".into())];
        p.console = Some("uart2".into());
        assert_eq!(p.source_board("boardA:uart2"), Some(Some("A")));
        assert_eq!(p.source_board("boardB:uart2"), Some(Some("B")));
        // the link between the boards is not a console
        assert_eq!(p.source_board("boardA:uart1"), None);
        p.console = None;
        assert_eq!(p.source_board("boardA:uart1"), Some(Some("A")));
    }

    fn nucleo_plan() -> Plan {
        plan(
            NUCLEO,
            NUCLEO_PINS,
            &names(&["user_led"]),
            &names(&["user_button"]),
            &[],
        )
        .unwrap()
    }

    #[test]
    fn a_recorded_answer_becomes_events_from_reset() {
        let answer = parse(NUCLEO_RUN).unwrap();
        assert_eq!(answer.sim86.as_deref(), Some("0.1.4"));
        let stimuli = [press(1000, "user_button"), release(1200, "user_button")];
        assert_eq!(
            events(&answer, &nucleo_plan(), &stimuli, 3000).unwrap(),
            vec![
                Event::reset(0),
                Event::pin(0, "user_led", Level::Low),
                // 1000.003063 ms, to the microsecond.
                Event::pin(1_000_003, "user_led", Level::High),
            ]
        );
    }

    #[test]
    fn serial_lines_are_the_program_parts_once_each_and_in_time() {
        let text = r#"{"helper": 1, "ok": true, "started_ns": 0, "paused_at_start": true, "end_ns": 1000000000,
          "pins": {"mcu.D1": {"initial": null, "edges": [[143324763, 1], [243325813, 0], [1000000001, 1]]}},
          "serial": [[129.0, "mcu:usbserial", "I (110) boot: ok"], [129.0, "mcu:uart0", "I (110) boot: ok"],
                     [140.0, "mcu:usbserial", "Hello"], [140.0, "mcu:usbserial", "Hello"],
                     [150.0, "led1", "not the program"], [1001.0, "mcu:usbserial", "late"]],
          "applied": [{"atNs": 0, "event": "reached"}]}"#
            .replace('\n', " ");
        let p = plan(UFERRIS, UFERRIS_PINS, &names(&["user_led"]), &[], &[]).unwrap();
        let got = events(&parse(&text).unwrap(), &p, &[], 1000).unwrap();
        let serial = |t_us, text: &str| Event {
            t_us,
            kind: EventKind::Serial {
                text: text.into(),
                span_us: 1_000,
                board: None,
            },
        };
        assert_eq!(
            got,
            vec![
                Event::reset(0),
                serial(129_000, "I (110) boot: ok\n"),
                // The same port printing a line twice is two lines.
                serial(140_000, "Hello\n"),
                serial(140_000, "Hello\n"),
                // No level is known before the first edge.
                Event::pin(143_325, "user_led", Level::High),
                Event::pin(243_326, "user_led", Level::Low),
            ]
        );
    }

    #[test]
    fn a_run_that_did_not_start_paused_at_zero_is_never_judged() {
        let late = NUCLEO_RUN.replace("\"started_ns\": 0", "\"started_ns\": 742000000");
        let err = events(&parse(&late).unwrap(), &nucleo_plan(), &[], 3000).unwrap_err();
        assert_eq!(err.kind, FailureKind::NotPaused);
        assert!(err.message.contains("742.000 ms"), "{}", err.message);
        let running = NUCLEO_RUN.replace("\"paused_at_start\": true", "\"paused_at_start\": false");
        assert_eq!(
            events(&parse(&running).unwrap(), &nucleo_plan(), &[], 3000)
                .unwrap_err()
                .kind,
            FailureKind::NotPaused
        );
        // An answer with no pins at all, as the helper gives when it stops there.
        let bare =
            r#"{"helper": 1, "ok": true, "run": "r", "started_ns": 900, "paused_at_start": true}"#;
        assert_eq!(
            events(&parse(bare).unwrap(), &nucleo_plan(), &[], 3000)
                .unwrap_err()
                .kind,
            FailureKind::NotPaused
        );
    }

    #[test]
    fn a_short_run_a_missing_net_or_an_unapplied_press_is_never_judged() {
        let answer = parse(NUCLEO_RUN).unwrap();
        let p = nucleo_plan();
        assert_eq!(
            events(&answer, &p, &[], 3500).unwrap_err().kind,
            FailureKind::Ended
        );
        let mut other = p.clone();
        other.watch[0].net = "mcu.PA5".into();
        assert_eq!(
            events(&answer, &other, &[], 3000).unwrap_err().kind,
            FailureKind::Incomplete
        );
        // The press ter planned at 500 ms is not among those sim86 applied.
        let err = events(&answer, &p, &[press(500, "user_button")], 3000).unwrap_err();
        assert_eq!(err.kind, FailureKind::NotApplied);
        assert!(
            err.message.contains("user_button at 500 ms"),
            "{}",
            err.message
        );
        // One past the end of the run is not waited for.
        assert!(events(&answer, &p, &[press(3000, "user_button")], 3000).is_ok());
    }

    #[test]
    fn every_error_kind_is_a_failure_with_its_fix() {
        let failed = |kind: &str, message: &str| {
            parse(&format!(
                r#"{{"helper": 1, "ok": false, "error": {{"kind": "{kind}", "message": "{message}"}}}}"#
            ))
            .unwrap_err()
        };
        let cases = [
            ("no_key", FailureKind::NoKey, "sim86 login"),
            ("auth", FailureKind::Auth, "refused your key"),
            ("credits", FailureKind::Credits, "no credits left"),
            ("board", FailureKind::Board, "sim86/board.json"),
            ("image", FailureKind::Image, "program as built"),
            ("busy", FailureKind::Busy, "busy"),
            (
                "version",
                FailureKind::Version,
                "updates it at the next run",
            ),
            ("refused", FailureKind::Refused, "refused to start"),
            ("ended", FailureKind::Ended, "ended before"),
            ("incomplete", FailureKind::Incomplete, "every edge"),
            ("missing", FailureKind::Missing, "ter install sim86"),
            ("setup", FailureKind::Setup, "check.yaml needs fixing"),
            ("api", FailureKind::Api, "sim86 failed"),
            ("something-new", FailureKind::Helper, "helper failed"),
        ];
        for (kind, want, words) in cases {
            let failure = failed(kind, "its own words");
            assert_eq!(failure.kind, want, "{kind}");
            let line = failure.explain();
            assert!(line.contains(words), "{kind}: {line}");
            assert_eq!(line.lines().count(), 1, "{line}");
        }
        // The key never appears: the helper is not given it on its command
        // line, and no message is built from it.
        assert_eq!(
            parse("Traceback (most recent call last):\n  boom\n")
                .unwrap_err()
                .kind,
            FailureKind::Helper
        );
        assert_eq!(parse("").unwrap_err().kind, FailureKind::Helper);
    }

    #[test]
    fn a_package_older_than_the_oldest_is_old_and_says_how_to_upgrade() {
        assert!(too_old("0.1.4") && too_old("0.1.9") && too_old("v0.1.4"));
        assert!(!too_old(OLDEST) && !too_old(TESTED) && !too_old("0.2.7"));
        assert!(!too_old("0.3.0") && !too_old("") && !too_old("dev"));
        assert_eq!(PACKAGE, format!("sim86>={OLDEST},<0.3"));
        let line = Failure::new(FailureKind::Old, "0.1.4").explain();
        assert_eq!(
            line,
            "sim86 0.1.4 is installed here, and ter needs 0.2.0 or newer. ter upgrades it at the next run (`ter install sim86` does it now)"
        );
    }

    #[test]
    fn the_balance_answer_reads() {
        let answer = parse(
            r#"{"helper": 1, "ok": true, "python": "3.12.3", "sim86": "0.1.4", "balance": {"credits": 20184, "plan": "free"}}"#,
        )
        .unwrap();
        assert_eq!(
            answer.balance,
            Some(Balance {
                credits: 20184,
                plan: "free".into()
            })
        );
    }

    #[test]
    fn the_request_names_the_board_the_program_and_the_nets() {
        let mut venue = Sim86 {
            helper: Helper {
                python: "python".into(),
                script: "ter_sim86.py".into(),
                key: None,
            },
            board: "ex/sim86/board.json".into(),
            run_dir: PathBuf::new(),
            plan: nucleo_plan(),
            image: Image::Elf,
            timeout_ms: 3000,
            capture: Capture::default(),
            program: None,
            decide: None,
        };
        let request = venue.request(&[press(1000, "user_button")], Path::new("t/exercise"));
        assert_eq!(
            request,
            json!({
                "board": absolute(Path::new("ex/sim86/board.json")),
                "firmware": {"mcu": absolute(Path::new("t/exercise"))},
                "watch": ["mcu.D13"],
                "scenario": {"name": "ter-setup", "events": [
                    {"at": "1000ms", "env": {"part": "mcu", "input": "button", "value": 1.0}}]},
                "set": [],
                "display_parts": [],
                "timeout_ms": 3000,
                "realtime_ms": 150_000,
            })
        );
        // A run that types sends what it types; one that does not, nothing.
        venue.plan.ports = typing(NUCLEO_RX, NUCLEO_RX_PINS, &names(&["console_rx"])).unwrap();
        let typing_a = [typed_at(1000, "console_rx", "a")];
        let request = venue.request(&typing_a, Path::new("t/exercise"));
        assert_eq!(request["type"], json!(typed(&typing_a, &venue.plan.ports)));
        assert_eq!(request["type"][0]["net"], "mcu.D0");
        assert_eq!(venue.name(), "sim86");
        assert!(venue.provides().contains(&Kind::Stimulus));
    }

    /// The voltmeter's board: four LEDs through resistors, a
    /// potentiometer on A0, and checks that read serial only.
    const VOLTMETER: &str = r#"{"parts": [{"id": "mcu", "type": "NucleoF401RE", "firmware": "fw.elf"},
        {"id": "r1", "type": "Resistor"}, {"id": "d1", "type": "Led"},
        {"id": "r2", "type": "Resistor"}, {"id": "r3", "type": "Resistor"},
        {"id": "r4", "type": "Resistor"}, {"id": "rv1", "type": "Potentiometer"}],
      "wires": [["mcu.D12", "r1.1"], ["r1.2", "d1.+"], ["d1.-", "mcu.GND"],
                ["mcu.D11", "r2.1"], ["r3.1", "mcu.D7"], ["mcu.D8", "r4.1"],
                ["mcu.D12", "d1.+"], ["mcu.D2", "mcu.D3"], ["mcu.D4", "nowhere.1"],
                ["rv1.1", "mcu.GND"], ["rv1.W", "mcu.A0"], ["rv1.3", "mcu.3V3"],
                ["rv1.3", "mcu.E5V"], ["rv1.3", "mcu.VIN"], ["rv1.3", "mcu.AGND"]]}"#;

    #[test]
    fn a_live_run_shows_every_wired_pin_of_the_program_part() {
        let serial_only = plan(VOLTMETER, "{}", &[], &[], &[]).unwrap();
        assert!(serial_only.watch.is_empty());
        // Board order, each once; no supply or ground, no wire back to
        // the part itself, no part that is not on the board. An analog
        // input is shown too: its pin may as well drive an LED, and a net
        // with no logic level sends no events.
        assert_eq!(
            wired(VOLTMETER, &serial_only),
            names(&["mcu.D12", "mcu.D11", "mcu.D7", "mcu.D8", "mcu.A0"])
        );
        // A watched net is the checks', not shown twice.
        let watched = plan(
            VOLTMETER,
            r#"{"buzzer": "mcu.D8"}"#,
            &names(&["buzzer"]),
            &[],
            &[],
        )
        .unwrap();
        assert_eq!(
            wired(VOLTMETER, &watched),
            names(&["mcu.D12", "mcu.D11", "mcu.D7", "mcu.A0"])
        );
        assert!(wired("not json", &serial_only).is_empty());
        for pin in [
            "GND", "GND2", "AGND", "3V3", "5V", "vin", "IOREF", "AVDD", "E5V",
        ] {
            assert!(is_power(pin), "{pin}");
        }
        for pin in ["D12", "PA6", "GPIO3", "NRST"] {
            assert!(!is_power(pin), "{pin}");
        }
    }

    #[test]
    fn a_live_run_shows_no_more_nets_than_sim86_observes() {
        let parts: Vec<String> = (0..80)
            .map(|i| format!(r#"{{"id": "led{i}", "type": "Led"}}"#))
            .collect();
        let wires: Vec<String> = (0..80)
            .map(|i| format!(r#"["mcu.P{i}", "led{i}.+"]"#))
            .collect();
        let board = format!(
            r#"{{"parts": [{{"id": "mcu", "type": "Big", "firmware": "fw"}}, {}], "wires": [{}]}}"#,
            parts.join(","),
            wires.join(",")
        );
        let p = plan(&board, r#"{"led": "mcu.P0"}"#, &names(&["led"]), &[], &[]).unwrap();
        let shown = wired(&board, &p);
        assert_eq!(shown.len(), MAX_NETS - 1);
        assert_eq!(shown[0], "mcu.P1");
    }

    #[test]
    fn the_live_request_streams_the_shown_nets_beside_the_watched() {
        let venue = Sim86 {
            helper: Helper {
                python: "python".into(),
                script: "ter_sim86.py".into(),
                key: None,
            },
            board: "ex/sim86/board.json".into(),
            run_dir: PathBuf::new(),
            plan: nucleo_plan(),
            image: Image::Elf,
            timeout_ms: 3000,
            capture: Capture::default(),
            program: None,
            decide: None,
        };
        let request =
            venue.live_request(&[], Path::new("t/exercise"), 720_000, &names(&["mcu.D12"]));
        assert_eq!(request["watch"], json!(["mcu.D13"]));
        assert_eq!(request["show"], json!(["mcu.D12"]));
        assert_eq!(request["realtime_ms"], json!(720_000));
        assert!(request.get("duration_ms").is_none());
        // The scored run asks for the watched nets only.
        assert!(
            venue
                .request(&[], Path::new("t/exercise"))
                .get("show")
                .is_none()
        );
    }

    #[test]
    fn the_helper_is_the_script_ter_ships() {
        assert!(HELPER.contains(&format!("HELPER = {HELPER_VERSION}")));
        // It stops every run it starts, whatever happens in between.
        assert!(HELPER.contains("finally:") && HELPER.contains("run.stop()"));
        assert!(HELPER.contains("paused=True"));
    }

    #[test]
    fn the_helpers_live_lines_read() {
        assert_eq!(
            live_line(r#"{"ev": "started", "run": "r1"}"#),
            Some(LiveLine::Started {
                run: "r1".into(),
                signals: BTreeMap::new(),
                controls: Vec::new(),
                onboard: Vec::new(),
                analog: Vec::new()
            })
        );
        let ldr = json!({"id": "ldr1", "label": "Photoresistor (LDR)", "type": "Ldr", "controls": [
            {"kind": "input", "name": "lux", "unit": "lux", "min": 0.1, "max": 10000.0, "value": 100.0}]});
        assert_eq!(
            live_line(
                &json!({"ev": "started", "run": "r1", "controls": [ldr, {"id": 3}]}).to_string()
            ),
            Some(LiveLine::Started {
                run: "r1".into(),
                signals: BTreeMap::new(),
                controls: vec![ldr.clone()],
                onboard: Vec::new(),
                analog: Vec::new()
            })
        );
        assert_eq!(
            live_line(r#"{"ev": "started", "run": "r1", "signals": {"D12": "PA6", "GND": null}}"#),
            Some(LiveLine::Started {
                run: "r1".into(),
                signals: BTreeMap::from([("D12".into(), "PA6".into())]),
                controls: Vec::new(),
                onboard: Vec::new(),
                analog: Vec::new()
            })
        );
        let led = json!({"kind": "led", "name": "LD2", "pin": "PA5"});
        assert_eq!(
            live_line(
                &json!({"ev": "started", "run": "r1", "onboard": [led, {"kind": "led"}],
                        "analog": ["mcu.A0", 3]})
                .to_string()
            ),
            Some(LiveLine::Started {
                run: "r1".into(),
                signals: BTreeMap::new(),
                controls: Vec::new(),
                onboard: vec![led.clone()],
                analog: vec!["mcu.A0".into()]
            })
        );
        assert_eq!(
            live_line(r#"{"ev": "pin", "t_ns": 9, "net": "mcu.D13", "level": 1, "record": true}"#),
            Some(LiveLine::Pin {
                t_ns: 9,
                net: "mcu.D13".into(),
                level: 1,
                volts: None,
                late: false,
                record: true
            })
        );
        assert_eq!(
            live_line(r#"{"ev": "lane", "nets": ["mcu.D13", "mcu.D11"]}"#),
            Some(LiveLine::Lane {
                nets: vec!["mcu.D13".into(), "mcu.D11".into()]
            })
        );
        assert_eq!(
            live_line(
                r#"{"ev": "bucket", "net": "mcu.D13", "from_ns": 100000000, "to_ns": 200000000,
                    "edges": 2, "rises": 1, "duty": 0.25, "start": 0, "level": 0,
                    "changes": [[150000000, 1], [175000000, 0]]}"#
            ),
            Some(LiveLine::Bucket {
                net: "mcu.D13".into(),
                from_ns: 100_000_000,
                to_ns: 200_000_000,
                edges: 2,
                rises: 1,
                duty: 0.25,
                start: 0,
                level: 0,
                changes: Some(vec![(150_000_000, 1), (175_000_000, 0)]),
                hz: None,
            })
        );
        // A bucket too busy for sim86 to list says no changes one by one.
        assert!(matches!(
            live_line(
                r#"{"ev": "bucket", "net": "mcu.D13", "from_ns": 0, "to_ns": 100000000,
                    "edges": 400, "rises": 200, "duty": 0.5, "start": 1, "level": 1}"#
            ),
            Some(LiveLine::Bucket {
                changes: None,
                edges: 400,
                ..
            })
        ));
        assert_eq!(
            live_line(r#"{"ev": "data", "part": "sv1", "t_ms": 120.5, "state": {"angle": 90}}"#),
            Some(LiveLine::Data {
                part: "sv1".into(),
                t_ms: 120.5,
                state: json!({"angle": 90})
            })
        );
        assert_eq!(
            live_line(r#"{"ev": "pin", "t_ns": 1513000, "net": "mcu.D13", "level": 1}"#),
            Some(LiveLine::Pin {
                t_ns: 1_513_000,
                net: "mcu.D13".into(),
                level: 1,
                volts: None,
                late: false,
                record: false
            })
        );
        assert_eq!(
            live_line(r#"{"ev": "pin", "t_ns": 0, "net": "mcu.A0", "level": 0, "volts": 1.65}"#),
            Some(LiveLine::Pin {
                t_ns: 0,
                net: "mcu.A0".into(),
                level: 0,
                volts: Some(1.65),
                late: false,
                record: false
            })
        );
        assert_eq!(
            live_line(r#"{"ev": "pin", "t_ns": 7, "net": "mcu.D15", "level": 1, "late": true}"#),
            Some(LiveLine::Pin {
                t_ns: 7,
                net: "mcu.D15".into(),
                level: 1,
                volts: None,
                late: true,
                record: false
            })
        );
        assert_eq!(
            live_line(r#"{"ev": "time", "t_ns": 2500000000}"#),
            Some(LiveLine::Time {
                t_ns: 2_500_000_000,
                behind: BTreeMap::new()
            })
        );
        assert_eq!(
            live_line(r#"{"ev": "time", "t_ns": 9, "behind": {"mcu.D15": 4}}"#),
            Some(LiveLine::Time {
                t_ns: 9,
                behind: BTreeMap::from([("mcu.D15".to_string(), 4)])
            })
        );
        assert_eq!(live_line(r#"{"ev": "time", "t_ns": "soon"}"#), None);
        assert_eq!(
            live_line(r#"{"ev": "gap", "net": "mcu.D13", "from_ns": 5, "to_ns": 9}"#),
            Some(LiveLine::Gap {
                net: "mcu.D13".to_string(),
                from_ns: 5,
                to_ns: 9
            })
        );
        assert_eq!(
            live_line(r#"{"ev": "serial", "t_ms": 12.0, "source": "mcu:uart0", "line": "hi"}"#),
            Some(LiveLine::Serial {
                t_ms: 12.0,
                source: "mcu:uart0".into(),
                line: "hi".into()
            })
        );
        assert_eq!(
            live_line(r#"{"ev": "ended", "reason": "user-stop"}"#),
            Some(LiveLine::Ended {
                reason: "user-stop".into()
            })
        );
        let Some(LiveLine::Recording(answer)) = live_line(
            r#"{"ev": "recording", "run": "r1", "started_ns": 0, "paused_at_start": true,
                "end_ns": 3000000000, "pins": {"mcu.D13": {"initial": 0, "edges": [[1513000, 1]]}},
                "serial": [], "applied": []}"#,
        ) else {
            panic!("a recording");
        };
        assert_eq!(answer.end_ns, Some(3_000_000_000));
        assert_eq!(answer.pins["mcu.D13"].edges, [(1_513_000, 1)]);
        assert_eq!(
            live_line(r#"{"ev": "paused", "id": 3, "t_ns": 1500000}"#),
            Some(LiveLine::Reply {
                id: 3,
                answer: Ok(json!({"ev": "paused", "id": 3, "t_ns": 1_500_000}))
            })
        );
        assert_eq!(
            live_line(r#"{"ev": "refused", "id": 4, "message": "run ended"}"#),
            Some(LiveLine::Reply {
                id: 4,
                answer: Err("run ended".into())
            })
        );
        assert_eq!(
            live_line(r#"{"helper": 3, "ok": true, "run": "r1"}"#),
            Some(LiveLine::Done(Ok(())))
        );
        let Some(LiveLine::Done(Err(failure))) =
            live_line(r#"{"ok": false, "error": {"kind": "credits", "message": "none left"}}"#)
        else {
            panic!("a failure");
        };
        assert_eq!(failure.kind, FailureKind::Credits);
        for other in [
            "",
            "sim86: waiting",
            r#"{"ev": "new"}"#,
            r#"{"ev": "pin"}"#,
            "[]",
        ] {
            assert_eq!(live_line(other), None, "{other}");
        }
    }

    #[test]
    fn a_live_runs_serial_is_the_programs_once_a_line() {
        let mut lines = ProgramLines::new(&nucleo_plan());
        assert!(lines.take(1.0, "mcu:uart0", "boot"));
        assert!(
            !lines.take(1.0, "mcu:usb", "boot"),
            "the same line on a second port"
        );
        assert!(
            lines.take(1.0, "mcu:uart0", "boot"),
            "printed twice on one port"
        );
        assert!(lines.take(2.0, "mcu:usb", "boot"));
        assert!(!lines.take(2.0, "node", "ready"));
        assert!(!lines.take(2.0, "mcu2:uart0", "other"));
    }

    fn venue_in(run: &Path) -> Sim86 {
        Sim86 {
            helper: Helper {
                python: "python".into(),
                script: "ter_sim86.py".into(),
                key: None,
            },
            board: "ex/sim86/board.json".into(),
            run_dir: run.to_path_buf(),
            plan: nucleo_plan(),
            image: Image::Elf,
            timeout_ms: 3000,
            capture: Capture::default(),
            program: None,
            decide: None,
        }
    }

    /// Each loaded segment's address and bytes, the symbols (but those
    /// that only name a debug section), and the sections' names, as read
    /// back from an ELF.
    #[derive(Debug, PartialEq)]
    struct ElfParts {
        segments: Vec<(u64, Vec<u8>)>,
        symbols: Vec<(String, u64, u64)>,
        sections: Vec<String>,
    }

    fn elf_parts(path: &Path) -> ElfParts {
        use object::read::elf::ElfFile32;
        use object::{Object, ObjectSection, ObjectSegment, ObjectSymbol, SymbolKind};
        let data = std::fs::read(path).unwrap();
        let file = ElfFile32::<object::Endianness>::parse(&*data).unwrap();
        let debug = |index| {
            file.section_by_index(index)
                .is_ok_and(|s| s.name().unwrap().starts_with(".debug_"))
        };
        let segments = file
            .segments()
            .map(|s| (s.address(), s.data().unwrap().to_vec()))
            .collect();
        let symbols = file
            .symbols()
            .filter(|s| s.kind() != SymbolKind::Section || !s.section_index().is_some_and(debug))
            .map(|s| (s.name().unwrap().to_string(), s.address(), s.size()))
            .collect();
        let sections = file
            .sections()
            .map(|s| s.name().unwrap().to_string())
            .collect();
        ElfParts {
            segments,
            symbols,
            sections,
        }
    }

    #[test]
    fn each_board_gets_its_own_program_when_the_plan_gives_one() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../ter-flash/tests/fixtures/hello_serial.elf");
        let built = tempfile::tempdir().unwrap();
        for bin in ["board_a", "board_b"] {
            std::fs::copy(&fixture, built.path().join(bin)).unwrap();
        }
        let run = tempfile::tempdir().unwrap();
        let mut venue = venue_in(run.path());
        venue.plan.boards = vec![("A".into(), "boardA".into()), ("B".into(), "boardB".into())];
        venue.plan.programs = BTreeMap::from([
            ("boardA".into(), "board_a".into()),
            ("boardB".into(), "board_b".into()),
        ]);
        venue.prepare(&built.path().join("board_a")).unwrap();
        let request = venue.request(&[], venue.program.as_deref().unwrap());
        for (part, bin) in [("boardA", "board_a"), ("boardB", "board_b")] {
            let small = run.path().join(prepared_name(bin));
            assert!(small.is_file(), "{bin} prepared");
            assert_eq!(request["firmware"][part], json!(absolute(&small)));
        }
        // Two boards are given twice one board's time on sim86's clock.
        assert_eq!(
            request["realtime_ms"],
            json!(Sim86::realtime_ms_on(3000, 2))
        );
        assert_eq!(Sim86::realtime_ms_on(3000, 2), 180_000);
        assert_eq!(Sim86::realtime_ms_on(3000, 1), Sim86::realtime_ms(3000));

        // A binary the plan names that was not built stops the run.
        std::fs::remove_file(built.path().join("board_b")).unwrap();
        let err = venue.prepare(&built.path().join("board_a")).unwrap_err();
        assert!(format!("{err:?}").contains("board_b"), "{err:?}");

        // One program on both boards, as before: the same file for each.
        venue.plan.programs.clear();
        venue.prepare(&built.path().join("board_a")).unwrap();
        let request = venue.request(&[], venue.program.as_deref().unwrap());
        assert_eq!(request["firmware"]["boardA"], request["firmware"]["boardB"]);
    }

    #[test]
    fn sim86_gets_the_program_without_its_debug_info() {
        let elf = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../ter-flash/tests/fixtures/hello_serial.elf");
        let run = tempfile::tempdir().unwrap();
        let mut venue = venue_in(run.path());
        venue.prepare(&elf).unwrap();
        let small = run.path().join(NO_DEBUG);
        assert_eq!(venue.program.as_deref(), Some(small.as_path()));

        let ElfParts {
            segments,
            symbols,
            sections,
        } = elf_parts(&elf);
        let small_parts = elf_parts(&small);
        assert!(sections.iter().any(|s| s.starts_with(".debug_")));
        assert!(!segments.is_empty() && symbols.len() > 100);
        assert_eq!(
            small_parts.segments, segments,
            "what the program loads is the same"
        );
        assert_eq!(small_parts.symbols, symbols);
        let kept: Vec<&String> = sections
            .iter()
            .filter(|s| !s.starts_with(".debug_"))
            .collect();
        assert_eq!(small_parts.sections.iter().collect::<Vec<_>>(), kept);
        assert!(std::fs::metadata(&small).unwrap().len() < std::fs::metadata(&elf).unwrap().len());
    }

    #[test]
    fn a_program_that_cannot_be_read_goes_to_sim86_as_it_is() {
        let run = tempfile::tempdir().unwrap();
        let elf = run.path().join("program");
        std::fs::write(&elf, b"not an elf").unwrap();
        let mut venue = venue_in(run.path());
        venue.prepare(&elf).unwrap();
        assert_eq!(venue.program.as_deref(), Some(elf.as_path()));
    }
}
