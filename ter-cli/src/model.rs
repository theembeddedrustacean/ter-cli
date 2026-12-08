//! A live run's model: one document ter keeps for each live run and
//! publishes to the lesson page, which draws nothing but what it says.
//!
//! The manifest says what the board is, once per run: its parts, wires,
//! the lines (nets) shown with their names, chip pins and the parts each
//! drives, and the inputs the page may press or set. It is built from
//! sim86/board.json, sim86/pins.json, ter.toml, check.yaml (its labels and
//! `live.inputs`) and sim86's catalog, as the helper tells it.
//!
//! The state is what the board shows at one board time, `shown_ms`: each
//! line's level and recent edges, each input's value, each part's data,
//! the serial lines, the run's status and its score. What the producer
//! hears goes into a heard buffer stamped with its board time and moves
//! into the state only once the shown clock passes that time, so the LED,
//! the analyzer and the serial log all show the same moment. Each change
//! is an op; ops are sent as diffs, numbered by `seq`, and the last 2000
//! diffs are kept so a page that reconnects gets what it missed.
//!
//! What the learner types to the board (`/live/<id>/type`) is an op too,
//! at the board time sim86 took it: `["typed", t_ms, text, id]`, `text`
//! as it was sent (Enter and all) and `id` the one `/type` answered as
//! `accepted`. The snapshot keeps them in `typed`, `[t_ms, text, id]`
//! each. A line accepted and then not typed is `["type_refused", id,
//! code, message]`, sent at once.
//!
//! The shown clock runs at the board's measured speed, `playout_ms` behind
//! the latest board time heard, and never past the time everything is
//! known to have been heard up to. `playout_ms` follows how late what is
//! heard really arrives (its p95 over 5 s plus 50 ms, 400 to begin with):
//! the clock slows when it rises and runs 5% fast when it falls, and never
//! jumps or goes back within an epoch.
//!
//! A fast line's edges are not lost: every change of every line is also
//! written to the run's record on disk (see `edges.rs`) as the shown clock
//! passes it, for the whole epoch, and the page reads a window of it
//! (`/live/<id>/edges`) when it is zoomed in far enough to draw them. The
//! ops and the snapshot do not carry them.
//!
//! A line the producer measures in buckets (a lane line, see
//! [`Model::heard_bucket`]) is sent ahead of the shown clock: a fast
//! bucket's summary as soon as it is heard, a slow one's changes in the
//! diff right after the clock passes them. The shown clock never passes
//! the end of the last bucket heard of any lane line, so the page has each
//! lane line's summary or changes before it draws that time, and never
//! draws a stretch one way and then again another.
//!
//! What the page has of a line is complete only so far: `["upto", line,
//! t]` (and `upto` in the snapshot) says a line is known only up to board
//! time `t` though the shown clock is past it (a lane line the clock gave
//! up waiting for, a net the producer is behind on, a fast line's bucket
//! not closed yet), and `["upto", line, null]` that it is known up to the
//! shown time again. `["gap", line, from, to]` (and `gaps`) is a stretch
//! the producer skipped and will never send: the page draws neither as a
//! level. The record keeps its own gaps (a lane line's are only there) and
//! answers a window only as far as the record is known whole.
//!
//! The producer is the live run's helper today (see `live.rs`); a
//! hardware run would be another, calling the same `heard_*` methods with
//! device times. Lines a venue cannot see are `observed: false`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use ter_remote::serve::{LiveControl, ModelEvent};
use tokio::sync::broadcast;

/// How far behind the shown time a line's edges are kept.
pub const HISTORY_MS: f64 = 10_000.0;
/// The most edges kept per line.
const EDGES_KEPT: usize = 2_000;
/// The most serial lines kept.
const SERIAL_KEPT: usize = 500;
/// The most diffs kept for a page that reconnects.
const RING: usize = 2_000;
/// The playout delay until there are enough samples to measure it.
const PLAYOUT_START_MS: f64 = 400.0;
const PLAYOUT_MARGIN_MS: f64 = 50.0;
const PLAYOUT_SAMPLES: usize = 10;
/// How long lateness samples are kept, in s.
const LATE_WINDOW_S: f64 = 5.0;
/// How long board time reports are kept to measure the board's speed, in s.
const SPEED_WINDOW_S: f64 = 3.0;
/// How recent a report must be for the board time to be extrapolated
/// from it, in s.
const FRESH_S: f64 = 2.0;
/// How fast the shown clock catches up when playout falls.
const CATCH_UP: f64 = 1.05;
/// Board time reports this close in wall time came together.
const TOGETHER_S: f64 = 0.02;
/// A line is fast above this many edges per bucket of board time
/// (200 a second), and slow again below half.
const BUCKET_MS: f64 = 100.0;
/// The check's marks kept for a snapshot.
const MARKS_KEPT: usize = 200;
const FAST_EDGES: usize = 20;
const SLOW_EDGES: usize = 10;
/// How far the shown clock may run past a lane line's last bucket before
/// it stops waiting for it: a producer that stops measuring never holds
/// the clock for good.
const LANE_GIVE_UP_MS: f64 = 3_000.0;
/// The most gaps a line keeps for its record.
const GAPS_KEPT: usize = 10_000;
/// A fast lane bucket alike enough to the one before is sent with the
/// same duty and rate, so the page joins them into one band that is never
/// drawn again in another shade: the page joins two under 0.02 of duty
/// apart (and close in rate), and these are a little wider.
const SAME_DUTY: f64 = 0.021;

pub mod edges;

/// What a live run's page may press or set, and how ter does it.
#[derive(Debug, Clone, PartialEq)]
pub struct Input {
    /// The manifest id: `<part>.<input>` or `<part>.pressed`.
    pub id: String,
    pub part: String,
    /// `button`, `toggle`, `number` or `event`.
    pub kind: &'static str,
    pub how: How,
    /// Its value as the board starts.
    pub start: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum How {
    /// A part input set to a value (a button input: 1 pressed, 0 not).
    Set { name: String },
    /// A part's `pressed` and `released` events.
    Presses,
    /// One other event of a part.
    Event { action: String },
}

impl Input {
    /// What `op` with `value` asks of the board, and the value the input
    /// takes; `Err` with why when the input does not take it.
    pub fn control(&self, op: &str, value: Option<&Value>) -> Result<(LiveControl, Value), String> {
        let part = self.part.clone();
        let input = |name: &str, sent: Value| LiveControl::Input {
            part: part.clone(),
            name: name.to_string(),
            value: sent,
        };
        let pressed = match (op, value) {
            ("press", _) => Some(true),
            ("release", _) => Some(false),
            ("set", Some(Value::Bool(b))) if self.kind != "number" => Some(*b),
            _ => None,
        };
        match (&self.how, self.kind, pressed) {
            (How::Set { name }, "button" | "toggle", Some(on)) => {
                Ok((input(name, json!(u8::from(on))), json!(on)))
            }
            (How::Set { name }, "toggle", None) if op == "set" => {
                let on = value.and_then(Value::as_f64).is_some_and(|v| v != 0.0);
                Ok((input(name, json!(u8::from(on))), json!(on)))
            }
            (How::Set { name }, "number", None) if op == "set" => {
                let value = value.cloned().unwrap_or(Value::Null);
                Ok((input(name, value.clone()), value))
            }
            (How::Presses, _, Some(on)) => Ok((
                LiveControl::Action {
                    part,
                    action: if on { "pressed" } else { "released" }.into(),
                },
                json!(on),
            )),
            (How::Event { action }, _, Some(true)) => Ok((
                LiveControl::Action {
                    part,
                    action: action.clone(),
                },
                Value::Null,
            )),
            _ => Err(format!("{} ({}) does not take {op}.", self.id, self.kind)),
        }
    }

    /// The value this input takes when `control` is done, if it is this
    /// input's: `t_ms` for an event.
    fn took(&self, control: &LiveControl, t_ms: f64) -> Option<Value> {
        match (control, &self.how) {
            (LiveControl::Input { part, name, value }, How::Set { name: own })
                if *part == self.part && name == own =>
            {
                Some(match self.kind {
                    "button" | "toggle" => json!(value.as_f64().is_some_and(|v| v != 0.0)),
                    _ => value.clone(),
                })
            }
            (LiveControl::Action { part, action }, How::Presses) if *part == self.part => {
                match action.as_str() {
                    "pressed" => Some(json!(true)),
                    "released" => Some(json!(false)),
                    _ => None,
                }
            }
            (LiveControl::Action { part, action }, How::Event { action: own })
                if *part == self.part && action == own =>
            {
                Some(json!(t_ms))
            }
            _ => None,
        }
    }
}

/// What the manifest is built from.
pub struct Sources<'a> {
    pub venue: &'a str,
    pub exercise: Option<&'a str>,
    pub board_json: &'a str,
    /// The programmed part's id.
    pub mcu: &'a str,
    /// The nets shown, as the live run names them: `(name, chip pin)`.
    pub nets: &'a BTreeMap<String, (String, Option<String>)>,
    /// The check names of the nets the checks watch.
    pub checked: &'a [String],
    pub pins_json: &'a str,
    /// ter.toml's chip pins by name.
    pub chip: &'a BTreeMap<String, String>,
    /// check.yaml's labels.
    pub labels: &'a [(String, String)],
    /// The helper's `controls`, `onboard` and `analog`.
    pub controls: &'a [Value],
    pub onboard: &'a [Value],
    pub analog: &'a [String],
    /// check.yaml's `live.inputs`.
    pub live_inputs: Option<&'a [String]>,
    /// On a board with several programmed parts, each one's label and part
    /// id (`("A", "boardA")`); empty with one.
    pub boards: &'a [(String, String)],
}

/// A run's manifest, and what the model reads from it.
#[derive(Debug, Clone)]
pub struct Manifest {
    pub json: Value,
    /// Each line's name by the net sim86 names it by.
    pub lines: BTreeMap<String, String>,
    pub inputs: Vec<Input>,
}

impl Manifest {
    pub fn input(&self, id: &str) -> Option<&Input> {
        self.inputs.iter().find(|i| i.id == id)
    }

    /// The input `control` changes, and the value it takes.
    pub fn took(&self, control: &LiveControl, t_ms: f64) -> Option<(&Input, Value)> {
        self.inputs
            .iter()
            .find_map(|i| i.took(control, t_ms).map(|v| (i, v)))
    }
}

fn wire_ends(board: &Value) -> Vec<[(String, String); 2]> {
    // Every form sim86 reads: pairs, from/to, source/target with handles.
    ter_telemetry::sim86::wires(board).unwrap_or_default()
}

fn board_parts(board: &Value) -> Vec<&Value> {
    board
        .get("parts")
        .or_else(|| board.get("components"))
        .and_then(Value::as_array)
        .map(|p| p.iter().collect())
        .unwrap_or_default()
}

/// Parts that pass a signal on or only hold the board together: never
/// drawn from a line, never sent data for.
const PASSIVE: [&str; 5] = ["Resistor", "TestPoint", "Supply", "Ground", "Wire"];

/// The picture a display part shows, from its sim86 state, as the
/// `display` op says it (see [`ter_telemetry::sim86::display_rows`]).
pub fn display_frame(part: &str, t: f64, data: &Value) -> Option<Value> {
    let rows = ter_telemetry::sim86::display_rows(data)?;
    let w = rows.first().map_or(0, String::len);
    Some(json!({"part": part, "w": w, "h": rows.len(), "rows": rows, "t": round3(t)}))
}

/// The parts wired to `net`, directly or through one resistor.
fn wired_to(net: &str, mcu: &str, board: &Value) -> Vec<String> {
    let wires = wire_ends(board);
    let type_of = |id: &str| -> String {
        board_parts(board)
            .iter()
            .find(|p| p["id"] == id)
            .and_then(|p| p["type"].as_str())
            .unwrap_or_default()
            .to_string()
    };
    let joined = |end: &(String, String)| -> Vec<(String, String)> {
        wires
            .iter()
            .filter_map(|[a, b]| {
                if a == end {
                    Some(b.clone())
                } else if b == end {
                    Some(a.clone())
                } else {
                    None
                }
            })
            .collect()
    };
    let Some((part, pin)) = net.split_once('.') else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for (other, other_pin) in joined(&(part.to_string(), pin.to_string())) {
        if other == mcu {
            continue;
        }
        if type_of(&other) == "Resistor" {
            // On through the resistor's other leg.
            for [a, b] in &wires {
                for (end, far) in [(a, b), (b, a)] {
                    if end.0 == other && end.1 != other_pin && far.0 != mcu && far.0 != other {
                        found.push(far.0.clone());
                    }
                }
            }
        } else {
            found.push(other);
        }
    }
    found.sort();
    found.dedup();
    found
}

/// The board's other parts whose data sim86 should forward: those not
/// wired to any of `nets` (through one resistor), and not passive. A part
/// a line drives is drawn from the line.
pub fn data_parts(board_json: &str, mcu: &str, nets: &[String]) -> Vec<String> {
    let Ok(board) = serde_json::from_str::<Value>(board_json) else {
        return Vec::new();
    };
    let driven: Vec<String> = nets
        .iter()
        .flat_map(|net| wired_to(net, mcu, &board))
        .collect();
    board_parts(&board)
        .into_iter()
        .filter_map(|p| {
            let id = p["id"].as_str()?;
            let kind = p["type"].as_str().unwrap_or_default();
            let shown =
                ter_telemetry::sim86::DISPLAYS.contains(&kind) || !driven.iter().any(|d| d == id);
            (id != mcu && !PASSIVE.contains(&kind) && shown).then(|| id.to_string())
        })
        .collect()
}

/// The manifest of a run.
pub fn manifest(src: &Sources) -> Manifest {
    let board: Value = serde_json::from_str(src.board_json).unwrap_or(Value::Null);
    let pins: BTreeMap<String, Value> = serde_json::from_str(src.pins_json).unwrap_or_default();
    let label_of = |name: &str| {
        src.labels
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, l)| l.clone())
    };
    // With several boards a chip pin carries its board's label (`A.PA5`),
    // and each board has the same onboard LEDs and buttons.
    let two = !src.boards.is_empty();
    let unboard = |pin: &str| -> String {
        match pin.split_once('.') {
            Some((label, bare)) if src.boards.iter().any(|(l, _)| l == label) => bare.to_string(),
            _ => pin.to_string(),
        }
    };
    let programmed = |part: &str| {
        if two {
            src.boards.iter().any(|(_, p)| p == part)
        } else {
            part == src.mcu
        }
    };
    // The programmed part a net is on, and its label.
    let board_of_net = |net: &str| -> (&str, Option<&str>) {
        src.boards
            .iter()
            .find(|(_, p)| net.split_once('.').is_some_and(|(part, _)| part == p))
            .map_or((src.mcu, None), |(l, p)| (p.as_str(), Some(l.as_str())))
    };
    let onboard_on = |kind: &str, pin: &str| -> Option<String> {
        let pin = unboard(pin);
        src.onboard
            .iter()
            .find(|o| o["kind"] == kind && o["pin"] == pin.as_str())
            .and_then(|o| o["name"].as_str())
            .map(str::to_string)
    };
    let has_controls = |id: &str| src.controls.iter().any(|p| p["id"] == id);

    // Lines: the nets as named, a pins.json name in place of a bare board
    // pin. sim86 shows only wired nets: a board input on a pin nothing is
    // wired to (the Nucleo's B1 on PC13) is an input with no line.
    let mut lines: Vec<Value> = Vec::new();
    let mut by_net: BTreeMap<String, String> = BTreeMap::new();
    let mut add_line = |net: &str, name: String, pin: Option<String>, checked: bool| {
        if by_net.contains_key(net) || by_net.values().any(|n| *n == name) {
            return;
        }
        let (mcu, on_board) = board_of_net(net);
        let mut drives: Vec<String> = wired_to(net, mcu, &board)
            .into_iter()
            .filter(|p| !has_controls(p) && !programmed(p))
            .filter(|p| {
                let kind = board_parts(&board)
                    .iter()
                    .find(|b| b["id"] == p.as_str())
                    .and_then(|b| b["type"].as_str())
                    .unwrap_or_default()
                    .to_string();
                !PASSIVE.contains(&kind.as_str())
            })
            .collect();
        let onboard = pin.as_deref().and_then(|p| onboard_on("led", p));
        if let Some(led) = &onboard {
            drives.push(format!("{mcu}.{led}"));
        }
        let label = label_of(&name)
            .or(onboard)
            .or_else(|| pin.as_deref().and_then(|p| onboard_on("button", p)));
        let mut line = json!({
            "name": name, "net": net, "pin": pin,
            "analog": src.analog.iter().any(|a| a == net),
            "checked": checked, "drives": drives, "observed": true,
        });
        if let Some(label) = label {
            line["label"] = json!(label);
        }
        if let Some(on_board) = on_board {
            line["board"] = json!(on_board);
        }
        by_net.insert(net.to_string(), name);
        lines.push(line);
    };
    for (net, (name, pin)) in src.nets {
        if src.checked.contains(name) {
            add_line(net, name.clone(), pin.clone(), true);
        }
    }
    for (net, (name, pin)) in src.nets {
        if src.checked.contains(name) {
            continue;
        }
        let named = pins
            .iter()
            .find(|(_, v)| v.as_str() == Some(net.as_str()))
            .map(|(k, _)| k.clone());
        add_line(
            net,
            named.unwrap_or_else(|| name.clone()),
            pin.clone(),
            false,
        );
    }

    // Parts: the board's, then the programmed board's own LEDs and buttons.
    let mut parts: Vec<Value> = board_parts(&board)
        .into_iter()
        .filter_map(|p| {
            let id = p["id"].as_str()?;
            let label = p["label"].as_str().unwrap_or(id);
            Some(json!({"id": id, "type": p["type"], "label": label}))
        })
        .collect();

    // Inputs: the programmed part's that pins.json names, then each other
    // part's, less what the catalog marks advanced.
    let mut inputs: Vec<(Input, Value)> = Vec::new();
    let control_of = |part: &str, name: &str| -> Option<Value> {
        src.controls
            .iter()
            .filter(|p| p["id"] == part)
            .filter_map(|p| p["controls"].as_array())
            .flatten()
            .find(|c| c["kind"] == "input" && c["name"] == name)
            .cloned()
    };
    let number_input = |part: &str, c: &Value| -> (Input, Value) {
        let name = c["name"].as_str().unwrap_or_default().to_string();
        let kind = match c["widget"].as_str() {
            Some("button") => "button",
            Some("toggle") => "toggle",
            _ => "number",
        };
        let start = match kind {
            "number" => c["value"].clone(),
            _ => json!(c["value"].as_f64().is_some_and(|v| v != 0.0)),
        };
        let id = format!("{part}.{name}");
        let mut spec = json!({"id": id, "part": part, "kind": kind, "start": start});
        for key in ["label", "unit", "min", "max", "step", "nullable", "axes"] {
            if (kind == "number" || key == "label")
                && let Some(v) = c.get(key).filter(|v| !v.is_null())
            {
                spec[key] = v.clone();
            }
        }
        (
            Input {
                id,
                part: part.to_string(),
                kind,
                how: How::Set { name },
                start,
            },
            spec,
        )
    };
    for (name, v) in &pins {
        let (Some(part), Some(input)) = (v["part"].as_str(), v["input"].as_str()) else {
            continue;
        };
        if !programmed(part) {
            continue;
        }
        let Some(c) = control_of(part, input) else {
            continue;
        };
        let (input, mut spec) = number_input(part, &c);
        let pin = src.chip.get(name);
        let onboard = pin.and_then(|p| onboard_on("button", p));
        if let Some(label) = label_of(name).or(onboard.clone()) {
            spec["label"] = json!(label);
        }
        if by_net.values().any(|n| n == name) {
            spec["line"] = json!(name);
        }
        if let (Some(button), Some(pin)) = (onboard, pin) {
            let mut part_json = json!({"id": format!("{part}.{button}"), "type": "onboard-button",
                              "label": button, "pin": pin, "input": input.id});
            if let Some(label) = src.boards.iter().find(|(_, p)| p == part).map(|(l, _)| l) {
                part_json["board"] = json!(label);
            }
            parts.push(part_json);
        }
        inputs.push((input, spec));
    }
    if two {
        for (label, part) in src.boards {
            for led in src.onboard.iter().filter(|o| o["kind"] == "led") {
                let name = led["name"].as_str().unwrap_or_default();
                let pin = led["pin"].as_str().map(|p| format!("{label}.{p}"));
                parts.push(
                    json!({"id": format!("{part}.{name}"), "type": "onboard-led",
                                  "label": name, "pin": pin, "board": label}),
                );
            }
        }
    } else {
        for led in src.onboard.iter().filter(|o| o["kind"] == "led") {
            let name = led["name"].as_str().unwrap_or_default();
            parts.push(
                json!({"id": format!("{}.{name}", src.mcu), "type": "onboard-led",
                              "label": name, "pin": led["pin"]}),
            );
        }
    }
    for part in src
        .controls
        .iter()
        .filter(|p| !p["id"].as_str().is_some_and(programmed))
    {
        let id = part["id"].as_str().unwrap_or_default();
        for c in part["controls"].as_array().into_iter().flatten() {
            if c["advanced"] == true {
                continue;
            }
            if c["kind"] == "input" {
                inputs.push(number_input(id, c));
                continue;
            }
            let actions: Vec<&str> = c["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if actions.contains(&"pressed") {
                let input = Input {
                    id: format!("{id}.pressed"),
                    part: id.to_string(),
                    kind: "button",
                    how: How::Presses,
                    start: json!(false),
                };
                let spec = json!({"id": input.id, "part": id, "kind": "button", "start": false});
                inputs.push((input, spec));
            }
            for action in actions
                .into_iter()
                .filter(|a| !["pressed", "released"].contains(a))
            {
                let input = Input {
                    id: format!("{id}.{action}"),
                    part: id.to_string(),
                    kind: "event",
                    how: How::Event {
                        action: action.to_string(),
                    },
                    start: Value::Null,
                };
                let spec = json!({"id": input.id, "part": id, "kind": "event", "start": null});
                inputs.push((input, spec));
            }
        }
    }
    if let Some(wanted) = src.live_inputs {
        // An input is kept when check.yaml names it, its part, or the
        // pins.json name of either.
        inputs.retain(|(input, _)| {
            wanted.iter().any(|w| {
                *w == input.id
                    || *w == input.part
                    || pins.get(w).is_some_and(|v| match (&input.how, v) {
                        (_, Value::Object(o))
                            if o.get("part").and_then(Value::as_str) == Some(&input.part) =>
                        {
                            match (o.get("input").and_then(Value::as_str), &input.how) {
                                (Some(name), How::Set { name: own }) => name == own,
                                (Some(_), _) => false,
                                (None, _) => true,
                            }
                        }
                        _ => false,
                    })
            })
        });
    }
    let mut json = json!({
        "v": 1, "venue": src.venue, "exercise": src.exercise,
        "parts": parts,
        // As `["part.pin", "part.pin"]` pairs, whatever form the board has.
        "wires": wire_ends(&board)
            .iter()
            .map(|[(ap, an), (bp, bn)]| json!([format!("{ap}.{an}"), format!("{bp}.{bn}")]))
            .collect::<Vec<_>>(),
        "lines": lines,
        "inputs": inputs.iter().map(|(_, spec)| spec.clone()).collect::<Vec<_>>(),
        "history_ms": HISTORY_MS,
        "action": Value::Null,
    });
    if two {
        json["boards"] = src
            .boards
            .iter()
            .map(|(label, part)| json!({"label": label, "part": part}))
            .collect();
    }
    Manifest {
        json,
        lines: by_net,
        inputs: inputs.into_iter().map(|(input, _)| input).collect(),
    }
}

/// The one board clock the page is shown: `shown` moves on in wall time
/// at the board's measured speed, `playout` behind the board time heard.
#[derive(Debug, Clone)]
pub struct Clock {
    shown: f64,
    playout: f64,
    /// The board time everything is known to have been heard up to.
    complete: f64,
    /// The latest board time of anything heard.
    latest: f64,
    /// Board time reports, `(wall s, board ms)`.
    reports: VecDeque<(f64, f64)>,
    /// How late what was heard arrived, `(wall s, ms)`.
    late: VecDeque<(f64, f64)>,
    last: Option<f64>,
    /// The board time it is held at, while paused or restarting.
    held: Option<f64>,
    /// The board time it plays out to, once the run is over.
    ending: Option<f64>,
    /// The board time every lane line is heard up to: the shown time
    /// stays there while the run goes on.
    known: Option<f64>,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            shown: 0.0,
            playout: PLAYOUT_START_MS,
            complete: 0.0,
            latest: 0.0,
            reports: VecDeque::new(),
            late: VecDeque::new(),
            last: None,
            held: None,
            ending: None,
            known: None,
        }
    }
}

impl Clock {
    #[cfg(test)]
    pub fn shown(&self) -> f64 {
        self.shown
    }

    #[cfg(test)]
    pub fn playout(&self) -> f64 {
        self.playout
    }

    /// Board ms per wall ms, from the reports of the last few seconds.
    pub fn speed(&self) -> f64 {
        match (self.reports.front(), self.reports.back()) {
            (Some(a), Some(b)) if b.0 - a.0 >= 1.0 => {
                ((b.1 - a.1) / ((b.0 - a.0) * 1000.0)).clamp(0.05, 4.0)
            }
            _ => 1.0,
        }
    }

    /// The board time now, as best known: the recent reports run on at
    /// the board's speed, never past where it is held.
    fn ideal(&self, now: f64) -> f64 {
        let speed = self.speed();
        let run_on = self
            .reports
            .iter()
            .filter(|(w, _)| now - w <= FRESH_S)
            .map(|(w, b)| b + (now - w).max(0.0) * 1000.0 * speed)
            .fold(self.complete, f64::max);
        match self.held {
            Some(at) => run_on.min(at.max(self.complete)),
            None => run_on,
        }
    }

    /// Everything up to board time `t` has been heard, at wall time `now`.
    pub fn report(&mut self, now: f64, t: f64) {
        // Reports that come together say one time, the latest: a burst
        // of them is not the board running fast.
        match self.reports.back_mut() {
            Some(last) if now - last.0 < TOGETHER_S => last.1 = last.1.max(t),
            _ => self.reports.push_back((now, t)),
        }
        while self.reports.len() > 2
            && self
                .reports
                .front()
                .is_some_and(|(w, _)| now - w > SPEED_WINDOW_S)
        {
            self.reports.pop_front();
        }
        self.complete = self.complete.max(t);
        self.arrived(now, t);
    }

    /// Something of board time `t` arrived, filled in late or on a line
    /// too fast to time: it does not set the playout delay.
    pub fn seen(&mut self, t: f64) {
        self.latest = self.latest.max(t);
    }

    /// Something of board time `t` arrived at `now`: how late it is sets
    /// the playout delay.
    pub fn arrived(&mut self, now: f64, t: f64) {
        self.latest = self.latest.max(t);
        let late = (self.ideal(now) - t).max(0.0);
        self.late.push_back((now, late));
        while self
            .late
            .front()
            .is_some_and(|(w, _)| now - w > LATE_WINDOW_S)
        {
            self.late.pop_front();
        }
        if self.late.len() >= PLAYOUT_SAMPLES {
            let mut lates: Vec<f64> = self.late.iter().map(|(_, l)| *l).collect();
            lates.sort_by(f64::total_cmp);
            let at = ((lates.len() as f64) * 0.95).ceil() as usize;
            let p95 = lates[at.clamp(1, lates.len()) - 1];
            self.playout = (p95 + PLAYOUT_MARGIN_MS).clamp(PLAYOUT_MARGIN_MS, 5_000.0);
        }
    }

    /// Hold the board at `t`: paused, or restarting.
    pub fn hold(&mut self, t: f64) {
        self.complete = self.complete.max(t);
        self.latest = self.latest.max(t);
        self.held = Some(t);
    }

    /// The board runs on from where it was held, at `now`.
    pub fn release(&mut self, now: f64) {
        if let Some(at) = self.held.take() {
            self.reports.clear();
            self.reports.push_back((now, at.max(self.complete)));
        }
    }

    /// Move the shown time on to wall time `now`.
    pub fn advance(&mut self, now: f64) {
        let Some(last) = self.last.replace(now) else {
            return;
        };
        let dt = (now - last).max(0.0) * 1000.0;
        let step = if let Some(end) = self.ending {
            // Over: what was heard plays out at the board's speed, a
            // little faster, to its end.
            (end - self.shown).clamp(0.0, dt * self.speed() * CATCH_UP)
        } else if let Some(at) = self.held {
            // Held: shown runs on to where the board stopped, and stops.
            (at - self.shown).clamp(0.0, dt)
        } else {
            let target = self.ideal(now) - self.playout;
            let rate = if self.shown < target - 10.0 {
                CATCH_UP
            } else if self.shown > target + 10.0 {
                (1.0 - (self.shown - target) / self.playout).clamp(0.0, 1.0)
            } else {
                1.0
            };
            dt * self.speed() * rate
        };
        let mut cap = self.complete;
        if let (Some(known), None, None) = (self.known, self.held, self.ending) {
            cap = cap.min(known.max(self.complete - LANE_GIVE_UP_MS));
        }
        self.shown = (self.shown + step).min(cap).max(self.shown);
    }

    /// The run is over: what was heard plays out to its end, at most
    /// board time `upto`.
    pub fn finish(&mut self, upto: f64) {
        let end = self.lane_end(self.complete.max(self.latest).max(upto));
        self.complete = end;
        self.ending = Some(end);
    }

    /// The end of a run is no later than its lane lines are heard (one
    /// given up waiting for aside): the board's last stretch past its
    /// last whole bucket has no buckets, so neither its LED nor its
    /// analyzer could show it.
    fn lane_end(&self, end: f64) -> f64 {
        match self.known {
            Some(known) => end.min(known.max(end - LANE_GIVE_UP_MS)).max(self.shown),
            None => end,
        }
    }

    /// Whether the run is over and all of it shown.
    pub fn finished(&self) -> bool {
        self.ending.is_some_and(|end| self.shown >= end)
    }

    /// The run is over: everything heard is shown, at once.
    pub fn end(&mut self) {
        self.shown = self.lane_end(self.complete.max(self.latest));
        self.ending = Some(self.shown);
        self.held = Some(self.shown);
    }
}

/// What was heard, waiting for the shown time to reach it.
#[derive(Debug, Clone)]
enum Heard {
    Edge {
        line: String,
        level: u8,
    },
    /// A change of a lane line, from its bucket: sent as it is shown.
    Lane {
        line: String,
        level: u8,
    },
    /// A change of a lane line for its record only: the page has it from
    /// the line's buckets.
    Record {
        line: String,
        level: u8,
    },
    Volts {
        line: String,
        volts: f64,
    },
    /// A line, and on a board with several, which one printed it.
    Serial(String, Option<String>),
    /// What the learner typed, under the id it was accepted as.
    Typed {
        text: String,
        id: u64,
    },
    Part {
        part: String,
        data: Value,
    },
    Input {
        id: String,
        value: Value,
        cmd: Option<String>,
    },
    Scored(Value),
    Mark(Value),
}

#[derive(Debug, Clone, Default)]
struct Line {
    level: Option<u8>,
    /// The level the page was last sent: a fast line's changes only
    /// with its summaries.
    sent: Option<u8>,
    volts: Option<f64>,
    edges: VecDeque<(f64, u8)>,
    summary: Option<Value>,
    fast: bool,
    /// When it went fast: its changes up to then are sent, so the level
    /// the page holds until its first summary is the one it is at.
    fast_at: f64,
    /// The bucket of board time being counted, from its start.
    bucket: f64,
    count: usize,
    rises: usize,
    /// The first and the last rise in the bucket: its rate is the cycles
    /// between them, not its rises counted in 100 ms (steps of 10 Hz).
    rise_span: Option<(f64, f64)>,
    high_ms: f64,
    /// When the level last changed, in this bucket.
    since: f64,
    /// How far it is heard, while the producer is behind on it (a busy
    /// net read in slices); `None` while it is up with the board.
    heard_to: Option<f64>,
    /// The bucket its changes are counted in as they are heard, and how
    /// many it holds; whether the bucket before was fast.
    heard_bucket: f64,
    heard_count: usize,
    heard_fast: bool,
    /// Shown from its buckets (a lane line): how far they are heard, the
    /// level the last ends at, whether it was fast, and the duty and rate
    /// the last fast one was sent with.
    lane: bool,
    lane_to: f64,
    lane_level: Option<u8>,
    lane_fast: bool,
    band: Option<(f64, f64)>,
    /// The level its record last took.
    rec_level: Option<u8>,
    /// How far the page was last told it is known (`["upto"]`): `None`
    /// up to the shown time.
    upto: Option<f64>,
    /// The stretches the producer skipped, for the page while they are
    /// in its history, and for the record for the whole epoch.
    gaps: VecDeque<(f64, f64)>,
    rec_gaps: VecDeque<(f64, f64)>,
}

impl Line {
    /// A change heard at `t`: whether the line is fast as it is heard.
    fn heard(&mut self, t: f64) -> bool {
        let bucket = (t / BUCKET_MS).floor() * BUCKET_MS;
        if bucket > self.heard_bucket {
            self.heard_fast = (bucket - self.heard_bucket - BUCKET_MS).abs() < 1e-6
                && self.heard_count > FAST_EDGES;
            self.heard_bucket = bucket;
            self.heard_count = 0;
        }
        self.heard_count += 1;
        self.heard_fast || self.heard_count > FAST_EDGES
    }
}

#[derive(Debug, Clone)]
struct InputState {
    value: Value,
    pending: Option<String>,
    asked: Option<Value>,
}

/// The run's status as its `run` op says it.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub status: &'static str,
    pub ends_at: u64,
    pub reason: Option<String>,
    pub detail: Option<String>,
    pub pause_ends_at: Option<u64>,
}

impl Run {
    fn json(&self) -> Value {
        json!({"status": self.status, "ends_at": self.ends_at, "reason": self.reason,
               "detail": self.detail, "pause_ends_at": self.pause_ends_at})
    }
}

/// A live run's model.
pub struct Model {
    manifest: Manifest,
    pub seq: u64,
    pub epoch: u64,
    /// The seq of the snapshot the epoch began with.
    epoch_seq: u64,
    pub run: Run,
    pub clock: Clock,
    heard: Vec<(f64, u64, Heard)>,
    heard_n: u64,
    lines: BTreeMap<String, Line>,
    inputs: BTreeMap<String, InputState>,
    parts: BTreeMap<String, (f64, Value)>,
    /// Each display part's last picture.
    displays: BTreeMap<String, Value>,
    /// The check's own inputs, as they happened.
    marks: Vec<Value>,
    serial: VecDeque<(f64, String, Option<String>)>,
    typed: VecDeque<(f64, String, u64)>,
    scored: Value,
    ops: Vec<Value>,
    ring: VecDeque<ModelEvent>,
    sent_clock: (f64, f64),
    tx: broadcast::Sender<ModelEvent>,
    /// Where each epoch's record of its lines is kept, and how many
    /// changes a line keeps; `None` keeps none.
    keep: Option<(PathBuf, u64)>,
    record: Option<edges::Record>,
    /// Why the run ended, while what was heard still plays out.
    ending: Option<(String, String)>,
    /// The lines the producer measures in buckets, for the whole run.
    lane: BTreeSet<String>,
}

impl Model {
    pub fn new(manifest: Manifest, ends_at: u64) -> Self {
        let (tx, _) = broadcast::channel(1024);
        let mut model = Self {
            manifest,
            seq: 1,
            epoch: 1,
            epoch_seq: 1,
            run: Run {
                status: "running",
                ends_at,
                reason: None,
                detail: None,
                pause_ends_at: None,
            },
            clock: Clock::default(),
            heard: Vec::new(),
            heard_n: 0,
            lines: BTreeMap::new(),
            inputs: BTreeMap::new(),
            parts: BTreeMap::new(),
            displays: BTreeMap::new(),
            marks: Vec::new(),
            serial: VecDeque::new(),
            typed: VecDeque::new(),
            scored: Value::Null,
            ops: Vec::new(),
            ring: VecDeque::new(),
            sent_clock: (-1.0, -1.0),
            tx,
            keep: None,
            record: None,
            ending: None,
            lane: BTreeSet::new(),
        };
        model.clear();
        model
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The exercise the run is of, in the manifest.
    pub fn set_exercise(&mut self, exercise: &str) {
        self.manifest.json["exercise"] = json!(exercise);
    }

    /// The run's action (`play`, `check`; null for a page that sent none),
    /// in the manifest.
    pub fn set_action(&mut self, action: Option<&str>) {
        self.manifest.json["action"] = json!(action);
    }

    /// Keep each epoch's record of its lines in a folder of `dir`, from
    /// this epoch on.
    pub fn keep_edges(&mut self, dir: PathBuf) {
        self.keep_edges_upto(dir, edges::KEPT_PER_LINE);
    }

    /// The same, keeping at most `cap` changes a line.
    pub fn keep_edges_upto(&mut self, dir: PathBuf, cap: u64) {
        self.keep = Some((dir, cap));
        self.new_record();
    }

    /// A new record for the epoch; the one before goes, folder and all.
    fn new_record(&mut self) {
        self.record = None;
        if let Some((dir, cap)) = &self.keep {
            let names = self.lines.keys().cloned();
            self.record = Some(edges::Record::new(
                dir.join(format!("epoch-{}", self.epoch)),
                names,
                *cap,
            ));
        }
    }

    /// Line `line`'s record in this epoch, as far as it is shown, with the
    /// shown time; `None` for a line not shown or a model keeping none.
    pub fn record_of(&mut self, line: &str) -> Option<(edges::LineRecord, f64)> {
        let kept = self.record.as_mut()?.line(line)?;
        Some((kept, self.clock.shown))
    }

    /// How far line `line`'s record is known whole (the shown time, or
    /// less while the producer is behind on the line), and the stretches
    /// it skipped.
    pub fn record_whole(&self, line: &str) -> (f64, Vec<(f64, f64)>) {
        let shown = self.clock.shown;
        match self.lines.get(line) {
            // A lane line's record is its buckets', kept as the shown
            // clock passes them.
            Some(l) if l.lane => (l.lane_to.min(shown), l.rec_gaps.iter().copied().collect()),
            Some(l) => (
                l.heard_to.map_or(shown, |t| t.min(shown)),
                l.rec_gaps.iter().copied().collect(),
            ),
            None => (shown, Vec::new()),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ModelEvent> {
        self.tx.subscribe()
    }

    /// The state as the epoch starts: nothing heard, inputs at their starts.
    fn clear(&mut self) {
        self.clock = Clock::default();
        self.ending = None;
        self.heard.clear();
        self.ops.clear();
        self.ring.clear();
        self.serial.clear();
        self.typed.clear();
        self.parts.clear();
        self.displays.clear();
        self.marks.clear();
        self.sent_clock = (-1.0, -1.0);
        self.lines = self
            .manifest
            .lines
            .values()
            .map(|name| {
                let line = Line {
                    lane: self.lane.contains(name),
                    ..Line::default()
                };
                (name.clone(), line)
            })
            .collect();
        self.lane_known();
        self.inputs = self
            .manifest
            .inputs
            .iter()
            .map(|i| {
                (
                    i.id.clone(),
                    InputState {
                        value: i.start.clone(),
                        pending: None,
                        asked: None,
                    },
                )
            })
            .collect();
        self.new_record();
    }

    fn hear(&mut self, t: f64, what: Heard) {
        self.heard_n += 1;
        let key = (t, self.heard_n);
        let at = self.heard.partition_point(|(ht, hn, _)| (*ht, *hn) <= key);
        self.heard.insert(at, (t, self.heard_n, what));
    }

    /// A level (and on an analog line, volts) on net `net` at board time
    /// `t`, heard at wall time `now`; `late` when the producer filled it
    /// in behind the board (a busy net read in slices). A net not shown
    /// is left out. A late change, or one of a line too fast to time,
    /// does not set the playout delay.
    pub fn heard_edge(
        &mut self,
        now: f64,
        net: &str,
        t: f64,
        level: u8,
        volts: Option<f64>,
        late: bool,
    ) {
        let Some(line) = self.manifest.lines.get(net).cloned() else {
            return;
        };
        let fast = self.lines.get_mut(&line).is_some_and(|l| l.heard(t));
        if late || fast {
            self.clock.seen(t);
        } else {
            self.clock.arrived(now, t);
        }
        if let Some(volts) = volts {
            self.hear(
                t,
                Heard::Volts {
                    line: line.clone(),
                    volts,
                },
            );
        }
        self.hear(t, Heard::Edge { line, level });
    }

    /// A change of net `net` at board time `t` said for the record only:
    /// a lane line has its record from its buckets, the one source of all
    /// it shows, and leaves it out. On a line that is not a lane line, it
    /// is a change as [`Self::heard_edge`] takes it, late.
    pub fn heard_record(&mut self, now: f64, net: &str, t: f64, level: u8) {
        let Some(line) = self.manifest.lines.get(net).cloned() else {
            return;
        };
        if !self.lane.contains(&line) {
            self.heard_edge(now, net, t, level, None, true);
        }
    }

    /// The producer measures nets `nets` in buckets from now on, for the
    /// whole run: each is shown from its buckets (see [`Self::heard_bucket`]).
    pub fn heard_lane(&mut self, nets: &[String]) {
        for net in nets {
            let Some(name) = self.manifest.lines.get(net).cloned() else {
                continue;
            };
            if let Some(line) = self.lines.get_mut(&name) {
                line.lane = true;
            }
            self.lane.insert(name);
        }
        self.lane_known();
    }

    /// One bucket of lane net `net`, board time `from` to `to`, heard at
    /// wall time `now`, in order: `edges` changes, `rises` of them rising,
    /// high for `duty` of it, starting at level `start` and ending at
    /// `level`; `changes`, each with its time, while it holds few; `hz`,
    /// its rate as sim86 measured it from its periods, when it did. A fast
    /// one (FAST_EDGES changes or more, or SLOW_EDGES or more right after
    /// a fast one, or one with no changes said) is sent at once as its
    /// summary; a slow one's changes are sent as the shown clock passes
    /// them, after the level it starts at, at its start, whenever the line
    /// was fast or that level is news. Its changes are the line's record
    /// too, kept as the shown clock passes them: what the analyzer reads
    /// back is what the board and the bands showed. One with no changes
    /// said is a hole in the record. The shown clock waits for buckets:
    /// how late they arrive sets the playout delay.
    #[allow(clippy::too_many_arguments)]
    pub fn heard_bucket(
        &mut self,
        now: f64,
        net: &str,
        from: f64,
        to: f64,
        edges: u64,
        rises: u64,
        duty: f64,
        start: u8,
        level: u8,
        changes: Option<&[(f64, u8)]>,
        hz: Option<f64>,
    ) {
        let Some(name) = self.manifest.lines.get(net).cloned() else {
            return;
        };
        let Some(line) = self.lines.get_mut(&name) else {
            return;
        };
        if !line.lane || from < line.lane_to - 1e-6 || to <= from {
            return;
        }
        let edges = edges as usize;
        match changes {
            Some(changes) => {
                let mut was = start;
                let mut kept = vec![(from, start)];
                for &(t, new) in changes {
                    if t >= from && t < to && new != was {
                        kept.push((t, new));
                        was = new;
                    }
                }
                for (t, level) in kept {
                    self.hear(
                        t,
                        Heard::Record {
                            line: name.clone(),
                            level,
                        },
                    );
                }
            }
            None => self.record_gap(&name, from, to),
        }
        let Some(line) = self.lines.get_mut(&name) else {
            return;
        };
        let fast =
            changes.is_none() || edges >= FAST_EDGES || (line.lane_fast && edges >= SLOW_EDGES);
        if fast {
            let hz = match hz {
                Some(hz) if hz.is_finite() && hz > 0.0 && rises > 1 => (hz * 10.0).round() / 10.0,
                _ => rises as f64 * 1000.0 / (to - from),
            };
            let duty = round3(duty.clamp(0.0, 1.0));
            let (duty, hz) = match line.band {
                Some((d0, h0))
                    if line.lane_fast
                        && (from - line.lane_to).abs() < 1.0
                        && (duty - d0).abs() < SAME_DUTY
                        && (hz - h0).abs() <= (hz.max(h0) * 0.02).max(1.0) + 0.5 =>
                {
                    (d0, h0)
                }
                _ => (duty, hz),
            };
            line.band = Some((duty, hz));
            line.sent = Some(level);
            line.summary = Some(json!({"from_ms": round3(from), "to_ms": round3(to),
                                       "duty": duty, "hz": hz}));
            line.lane_fast = true;
            self.ops.push(json!([
                "summary",
                name,
                round3(from),
                round3(to),
                duty,
                hz,
                level
            ]));
        } else {
            let mut at = Vec::new();
            if line.lane_fast || line.lane_level != Some(start) {
                at.push((from, start));
            }
            let mut now_level = start;
            for &(t, new) in changes.unwrap_or_default() {
                if t >= from && t < to && new != now_level {
                    at.push((t, new));
                    now_level = new;
                }
            }
            line.lane_fast = false;
            line.band = None;
            for (t, level) in at {
                self.hear(
                    t,
                    Heard::Lane {
                        line: name.clone(),
                        level,
                    },
                );
            }
        }
        if let Some(line) = self.lines.get_mut(&name) {
            line.lane_level = Some(level);
            line.lane_to = to;
        }
        self.clock.arrived(now, from);
        self.lane_known();
    }

    /// Whether line `line` is shown from its buckets.
    pub fn lane_line(&self, line: &str) -> bool {
        self.lane.contains(line)
    }

    /// The shown clock waits for the lane line heard least far.
    fn lane_known(&mut self) {
        let known = self
            .lines
            .values()
            .filter(|l| l.lane)
            .map(|l| l.lane_to)
            .fold(f64::INFINITY, f64::min);
        self.clock.known = known.is_finite().then_some(known);
    }

    /// Everything up to board time `t` has been heard.
    pub fn heard_time(&mut self, now: f64, t: f64) {
        self.clock.report(now, t);
    }

    /// The nets the producer is behind on, each with how far it is heard;
    /// every other line is up with the board. A line behind is summed up
    /// only as far as it is heard, and its changes are let in as they
    /// come, at their own times. A lane line is never behind: its
    /// buckets are all it shows and keeps.
    pub fn heard_behind(&mut self, behind: &BTreeMap<String, f64>) {
        let to: BTreeMap<String, f64> = behind
            .iter()
            .filter_map(|(net, t)| Some((self.manifest.lines.get(net)?.clone(), *t)))
            .collect();
        for (name, line) in self.lines.iter_mut() {
            line.heard_to = to.get(name).copied();
        }
    }

    /// The producer skipped net `net` from board time `from` to `to`: no
    /// change of it there is ever heard. Kept for the record; a line not
    /// shown from its buckets is sent it too, at once.
    pub fn heard_gap(&mut self, net: &str, from: f64, to: f64) {
        let Some(name) = self.manifest.lines.get(net).cloned() else {
            return;
        };
        let Some(line) = self.lines.get_mut(&name) else {
            return;
        };
        if to <= from {
            return;
        }
        let lane = line.lane;
        self.record_gap(&name, from, to);
        if !lane {
            let Some(line) = self.lines.get_mut(&name) else {
                return;
            };
            line.gaps.push_back((from, to));
            self.ops
                .push(json!(["gap", name, round3(from), round3(to)]));
        }
    }

    /// Line `name`'s record holds nothing from `from` to `to`: joined to
    /// the hole before it when they meet.
    fn record_gap(&mut self, name: &str, from: f64, to: f64) {
        let Some(line) = self.lines.get_mut(name) else {
            return;
        };
        match line.rec_gaps.back_mut() {
            Some(last) if (last.1 - from).abs() < 1e-6 => last.1 = last.1.max(to),
            _ => line.rec_gaps.push_back((from, to)),
        }
        while line.rec_gaps.len() > GAPS_KEPT {
            line.rec_gaps.pop_front();
        }
    }

    /// `board`: the label of the board that printed it, when there are
    /// several.
    pub fn heard_serial(&mut self, now: f64, t: f64, text: &str, board: Option<&str>) {
        self.clock.arrived(now, t);
        self.hear(
            t,
            Heard::Serial(text.to_string(), board.map(str::to_string)),
        );
    }

    /// The board took `text`, typed as `/type`'s `id`, at board time `t`.
    pub fn heard_typed(&mut self, t: f64, text: &str, id: u64) {
        self.hear(
            t,
            Heard::Typed {
                text: text.to_string(),
                id,
            },
        );
    }

    /// `/type`'s `id` was accepted and then not typed.
    pub fn type_refused(&mut self, id: u64, code: &str, message: &str) {
        self.ops.push(json!(["type_refused", id, code, message]));
    }

    pub fn heard_part(&mut self, now: f64, part: &str, t: f64, data: Value) {
        self.clock.arrived(now, t);
        self.hear(
            t,
            Heard::Part {
                part: part.to_string(),
                data,
            },
        );
    }

    /// The board did `control` at board time `t`: the page's command
    /// `cmd`, or check.yaml's own (`None`).
    /// check.yaml's own ones are also marked `by: "check"`, input or not.
    pub fn heard_control(&mut self, control: &LiveControl, t: f64, cmd: Option<String>) {
        let took = self
            .manifest
            .took(control, t)
            .map(|(i, v)| (i.id.clone(), i.kind, v));
        if cmd.is_none() {
            let input = took.as_ref().map(|(id, _, _)| id.clone());
            let kind = took.as_ref().map(|(_, k, _)| *k).unwrap_or_default();
            let mut mark = json!({"t": round3(t), "by": "check", "input": input});
            match control {
                LiveControl::Input { part, name, value } => {
                    mark["part"] = json!(part);
                    mark["name"] = json!(name);
                    let on = value.as_f64().is_some_and(|v| v != 0.0);
                    mark["op"] = json!(match kind {
                        "button" | "toggle" if on => "press",
                        "button" | "toggle" => "release",
                        _ => "set",
                    });
                    mark["value"] = value.clone();
                }
                LiveControl::Action { part, action } => {
                    mark["part"] = json!(part);
                    mark["op"] = json!(match action.as_str() {
                        "pressed" => "press",
                        "released" => "release",
                        _ => "action",
                    });
                    mark["action"] = json!(action);
                }
                _ => return,
            }
            self.hear(t, Heard::Mark(mark));
        }
        if let Some((id, _, value)) = took {
            self.hear(t, Heard::Input { id, value, cmd });
        }
    }

    /// The page asked for `input` to take `value`, as command `cmd`.
    pub fn pending(&mut self, input: &str, cmd: &str, value: Value) {
        if let Some(state) = self.inputs.get_mut(input) {
            state.pending = Some(cmd.to_string());
            state.asked = Some(value.clone());
        }
        self.ops.push(json!(["pending", input, cmd, value]));
    }

    /// The command `cmd` (for `input`, if any) was not done.
    pub fn refused(&mut self, input: Option<&str>, cmd: Option<&str>, code: &str, message: &str) {
        let input = input.map(str::to_string).or_else(|| {
            let cmd = cmd?;
            self.inputs
                .iter()
                .find(|(_, s)| s.pending.as_deref() == Some(cmd))
                .map(|(id, _)| id.clone())
        });
        if let Some(state) = input.as_ref().and_then(|i| self.inputs.get_mut(i))
            && state.pending.as_deref() == cmd
        {
            state.pending = None;
            state.asked = None;
        }
        self.ops.push(json!(["refused", input, cmd, code, message]));
    }

    fn set_run(&mut self) {
        let run = self.run.json();
        self.ops.push(json!(["run", run]));
    }

    pub fn paused(&mut self, t: f64, pause_ends_at: u64) {
        self.clock.hold(t);
        self.run.status = "paused";
        self.run.pause_ends_at = Some(pause_ends_at);
        self.set_run();
    }

    pub fn resumed(&mut self, now: f64, ends_at: u64) {
        self.clock.release(now);
        self.run.status = "running";
        self.run.ends_at = ends_at;
        self.run.pause_ends_at = None;
        self.set_run();
    }

    pub fn limit(&mut self, ends_at: u64) {
        self.run.ends_at = ends_at;
        self.set_run();
    }

    /// The board is being started again: what it showed stays until it is.
    pub fn restarting(&mut self) {
        let t = self.clock.complete;
        self.clock.hold(t);
        self.run.status = "restarting";
        self.run.pause_ends_at = None;
        self.set_run();
    }

    /// The board starts again from its time 0: a new epoch, sent to every
    /// listener as a snapshot. `scored` stays until a new attempt is.
    pub fn reset(&mut self, ends_at: u64) {
        self.epoch += 1;
        self.clear();
        self.run.status = "running";
        self.run.ends_at = ends_at;
        self.run.pause_ends_at = None;
        self.seq += 1;
        self.epoch_seq = self.seq;
        let snapshot = self.snapshot_event();
        let _ = self.tx.send(snapshot);
    }

    /// The window was judged: shown once the board reaches its end.
    pub fn scored(&mut self, answer: &Value, at_ms: f64) {
        let checks = answer.get("verdicts").cloned().unwrap_or_else(|| json!([]));
        let status = answer
            .get("check_status")
            .and_then(Value::as_str)
            .unwrap_or(if answer.get("error").is_some() {
                "error"
            } else {
                "unknown"
            });
        let scored = json!({"status": status, "checks": checks, "at_ms": at_ms, "answer": answer});
        self.hear(at_ms, Heard::Scored(scored));
    }

    /// The producer is done: the run is over. A running board's last
    /// stretch, heard but not shown yet, plays out at its speed first,
    /// and the run is `ended` (its score with it) once the shown clock is
    /// at its end; one the learner stopped, or that was not running,
    /// ends at once.
    pub fn ended(&mut self, reason: &str, detail: &str) {
        if self.run.status == "ended" || self.ending.is_some() {
            return;
        }
        // Nothing more comes: every line is heard to the end.
        for line in self.lines.values_mut() {
            line.heard_to = None;
        }
        // The window's score can be past the last board time heard.
        let upto = self.heard.last().map_or(0.0, |(t, _, _)| *t);
        self.clock.finish(upto);
        self.ending = Some((reason.to_string(), detail.to_string()));
        if self.run.status != "running" || matches!(reason, "user-stop" | "replaced") {
            self.end_now();
        } else {
            self.flush();
        }
    }

    /// Whether the run is over and its last stretch still plays out.
    pub fn finishing(&self) -> bool {
        self.ending.is_some() && self.run.status != "ended"
    }

    /// End the run now: what is left of it is shown at once.
    pub fn end_now(&mut self) {
        let Some((reason, detail)) = self.ending.clone() else {
            return;
        };
        if self.run.status == "ended" {
            return;
        }
        self.clock.end();
        self.release_upto(f64::INFINITY);
        self.roll_lines(self.clock.shown);
        self.push_uptos();
        self.push_clock(true);
        self.run.status = "ended";
        self.run.reason = Some(reason);
        self.run.detail = Some(detail);
        self.run.pause_ends_at = None;
        self.set_run();
        self.flush();
    }

    /// Move the shown clock on to `now`, let what it passed into the
    /// state, and send the diff; a run over ends once all of it is shown.
    pub fn tick(&mut self, now: f64) {
        if self.run.status != "ended" {
            if !self.lane.is_empty() {
                // The lane lines' summaries heard since go out before the
                // clock that reaches them, and the clock before the
                // changes it passed: the page places each at its own time.
                self.flush();
                self.clock.advance(now);
                self.push_clock(false);
                self.flush();
            } else {
                self.clock.advance(now);
            }
            let shown = self.clock.shown;
            self.release_upto(shown);
            self.roll_lines(shown);
            self.push_uptos();
            self.push_clock(false);
            if self.clock.finished() {
                self.end_now();
            }
        }
        self.flush();
    }

    fn push_clock(&mut self, always: bool) {
        let now = (self.clock.shown, self.clock.playout.round());
        if always || now != self.sent_clock {
            self.sent_clock = now;
            self.ops.push(json!(["clock", round3(now.0), now.1]));
        }
    }

    /// Tell the page of each line known short of the shown time how far
    /// it is known, and of each known up to it again.
    fn push_uptos(&mut self) {
        let shown = self.clock.shown;
        for (name, line) in self.lines.iter_mut() {
            let mut upto = f64::INFINITY;
            if line.lane {
                // Given up waiting for: past its last bucket.
                upto = line.lane_to;
            } else {
                if let Some(heard) = line.heard_to {
                    upto = heard;
                }
                if line.fast {
                    // Its open bucket's summary is sent as it closes.
                    upto = upto.min(line.bucket);
                }
            }
            let upto = (upto < shown).then(|| round3(upto));
            if upto != line.upto {
                line.upto = upto;
                self.ops.push(json!(["upto", name, upto]));
            }
        }
    }

    fn release_upto(&mut self, shown: f64) {
        let due = self.heard.partition_point(|(t, _, _)| *t <= shown);
        let items: Vec<_> = self.heard.drain(..due).collect();
        for (t, _, what) in items {
            match what {
                Heard::Edge { line, level } => self.edge(&line, t, level),
                Heard::Lane { line, level } => self.lane_edge(&line, t, level),
                Heard::Record { line, level } => {
                    if let Some(l) = self.lines.get_mut(&line)
                        && l.rec_level != Some(level)
                    {
                        l.rec_level = Some(level);
                        if let Some(record) = self.record.as_mut() {
                            record.edge(&line, t, level);
                        }
                    }
                }
                Heard::Volts { line, volts } => {
                    if let Some(l) = self.lines.get_mut(&line)
                        && l.volts.is_none_or(|v| (v - volts).abs() > 1e-3)
                    {
                        l.volts = Some(volts);
                        self.ops
                            .push(json!(["volts", line, round3(t), round3(volts)]));
                    }
                }
                Heard::Serial(text, board) => {
                    self.serial.push_back((t, text.clone(), board.clone()));
                    while self.serial.len() > SERIAL_KEPT {
                        self.serial.pop_front();
                    }
                    let mut op = json!(["serial", round3(t), text]);
                    if let (Some(board), Some(op)) = (board, op.as_array_mut()) {
                        op.push(json!(board));
                    }
                    self.ops.push(op);
                }
                Heard::Typed { text, id } => {
                    self.typed.push_back((t, text.clone(), id));
                    while self.typed.len() > SERIAL_KEPT {
                        self.typed.pop_front();
                    }
                    self.ops.push(json!(["typed", round3(t), text, id]));
                }
                Heard::Part { part, data } => {
                    if let Some(frame) = display_frame(&part, t, &data)
                        && self.displays.get(&part).map(|f| &f["rows"]) != Some(&frame["rows"])
                    {
                        self.displays.insert(part.clone(), frame.clone());
                        self.ops.push(json!(["display", frame]));
                    }
                    self.parts.insert(part.clone(), (t, data.clone()));
                    self.ops.push(json!(["part", part, round3(t), data]));
                }
                Heard::Mark(mark) => {
                    self.marks.push(mark.clone());
                    while self.marks.len() > MARKS_KEPT {
                        self.marks.remove(0);
                    }
                    self.ops.push(json!(["mark", mark]));
                }
                Heard::Input { id, value, cmd } => {
                    if let Some(state) = self.inputs.get_mut(&id) {
                        state.value = value.clone();
                        if cmd.is_some() && state.pending == cmd {
                            state.pending = None;
                            state.asked = None;
                        }
                    }
                    let by = if cmd.is_some() { "learner" } else { "check" };
                    self.ops
                        .push(json!(["input", id, round3(t), value, cmd, by]));
                }
                Heard::Scored(scored) => {
                    self.scored = scored.clone();
                    self.ops.push(json!(["scored", scored]));
                }
            }
        }
    }

    /// A level on a line at `t`, in the order of board time.
    fn edge(&mut self, name: &str, t: f64, level: u8) {
        self.roll_line(name, t);
        let Some(line) = self.lines.get_mut(name) else {
            return;
        };
        if line.level == Some(level) {
            return;
        }
        if line.level == Some(1) {
            line.high_ms += t - line.since.max(line.bucket);
        }
        line.since = t;
        line.level = Some(level);
        if let Some(record) = self.record.as_mut() {
            record.edge(name, t, level);
        }
        line.count += 1;
        if level == 1 {
            line.rises += 1;
            line.rise_span = Some((line.rise_span.map_or(t, |s| s.0), t));
        }
        if !line.fast && line.count > FAST_EDGES {
            line.fast = true;
            line.fast_at = t;
        }
        // The change that makes it fast is sent, with any at the same
        // time: a zero-length pulse is never cut in two.
        if !line.fast || t <= line.fast_at {
            line.sent = Some(level);
            line.edges.push_back((t, level));
            self.ops.push(json!(["edge", name, round3(t), level]));
        }
    }

    /// A lane line's change from its bucket, as the shown clock passes
    /// it: always sent, as the page ends the line's band with it.
    fn lane_edge(&mut self, name: &str, t: f64, level: u8) {
        let Some(line) = self.lines.get_mut(name) else {
            return;
        };
        line.level = Some(level);
        line.sent = Some(level);
        line.summary = None;
        if line.edges.back().is_none_or(|(_, l)| *l != level) {
            line.edges.push_back((t, level));
        }
        self.ops.push(json!(["edge", name, round3(t), level]));
    }

    fn roll_lines(&mut self, upto: f64) {
        let names: Vec<(String, f64)> = self
            .lines
            .iter()
            .filter(|(_, l)| !l.lane)
            .map(|(name, l)| (name.clone(), upto.min(l.heard_to.unwrap_or(upto))))
            .collect();
        for (name, upto) in names {
            self.roll_line(&name, upto);
        }
        let from = upto - HISTORY_MS;
        for line in self.lines.values_mut() {
            while line.edges.front().is_some_and(|(t, _)| *t < from)
                || line.edges.len() > EDGES_KEPT
            {
                line.edges.pop_front();
            }
            while line.gaps.front().is_some_and(|(_, to)| *to < from) {
                line.gaps.pop_front();
            }
        }
    }

    /// Close the line's buckets that end by `upto`: a fast line sends its
    /// summary for each, and is slow again after a quiet one.
    fn roll_line(&mut self, name: &str, upto: f64) {
        let Some(line) = self.lines.get_mut(name) else {
            return;
        };
        while upto >= line.bucket + BUCKET_MS {
            let end = line.bucket + BUCKET_MS;
            if line.fast {
                if line.level == Some(1) {
                    line.high_ms += end - line.since.max(line.bucket);
                }
                let duty = (line.high_ms / BUCKET_MS).clamp(0.0, 1.0);
                let hz = rate(line.rises, line.rise_span, BUCKET_MS);
                let level = line.level.unwrap_or(0);
                line.sent = Some(level);
                line.summary = Some(json!({"from_ms": round3(line.bucket), "to_ms": round3(end),
                                           "duty": round3(duty), "hz": hz}));
                self.ops.push(json!([
                    "summary",
                    name,
                    round3(line.bucket),
                    round3(end),
                    round3(duty),
                    hz,
                    level
                ]));
                if line.count < SLOW_EDGES {
                    line.fast = false;
                    line.summary = None;
                    // Its edges start again from the level it is at.
                    line.edges.clear();
                    if let Some(level) = line.level {
                        line.edges.push_back((end, level));
                        self.ops.push(json!(["edge", name, round3(end), level]));
                    }
                }
            }
            line.count = 0;
            line.rises = 0;
            line.rise_span = None;
            line.high_ms = 0.0;
            // A quiet stretch is skipped whole.
            line.bucket = if line.fast {
                end
            } else {
                (upto / BUCKET_MS).floor() * BUCKET_MS
            };
        }
    }

    /// Send what changed since the last diff, if anything did.
    pub fn flush(&mut self) {
        if self.ops.is_empty() {
            return;
        }
        self.seq += 1;
        let ops = std::mem::take(&mut self.ops);
        let data = json!({"seq": self.seq, "epoch": self.epoch, "ops": ops}).to_string();
        let event = ModelEvent {
            id: self.seq,
            name: "diff",
            data: Arc::from(data),
        };
        self.ring.push_back(event.clone());
        while self.ring.len() > RING {
            self.ring.pop_front();
        }
        let _ = self.tx.send(event);
    }

    pub fn state(&self) -> Value {
        let lines: serde_json::Map<String, Value> = self
            .lines
            .iter()
            .map(|(name, l)| {
                let edges: Vec<Value> = l
                    .edges
                    .iter()
                    .map(|(t, v)| json!([round3(*t), v]))
                    .collect();
                let gaps: Vec<Value> = l
                    .gaps
                    .iter()
                    .map(|(a, b)| json!([round3(*a), round3(*b)]))
                    .collect();
                (
                    name.clone(),
                    json!({"level": l.sent, "volts": l.volts, "edges": edges, "summary": l.summary,
                           "upto": l.upto, "gaps": gaps}),
                )
            })
            .collect();
        let inputs: serde_json::Map<String, Value> = self
            .inputs
            .iter()
            .map(|(id, s)| {
                (
                    id.clone(),
                    json!({"value": s.value, "pending": s.pending, "asked": s.asked}),
                )
            })
            .collect();
        let parts: serde_json::Map<String, Value> = self
            .parts
            .iter()
            .map(|(id, (t, data))| (id.clone(), json!({"t_ms": round3(*t), "data": data})))
            .collect();
        let serial: Vec<Value> = self
            .serial
            .iter()
            .map(|(t, text, board)| match board {
                Some(board) => json!([round3(*t), text, board]),
                None => json!([round3(*t), text]),
            })
            .collect();
        let typed: Vec<Value> = self
            .typed
            .iter()
            .map(|(t, text, id)| json!([round3(*t), text, id]))
            .collect();
        json!({
            "seq": self.seq, "epoch": self.epoch,
            "run": self.run.json(),
            "clock": {"shown_ms": round3(self.clock.shown), "playout_ms": self.clock.playout.round()},
            "lines": lines, "inputs": inputs, "parts": parts, "serial": serial, "typed": typed,
            "scored": self.scored, "displays": self.displays, "marks": self.marks,
        })
    }

    fn snapshot_event(&self) -> ModelEvent {
        let data = json!({"manifest": self.manifest.json, "state": self.state()}).to_string();
        ModelEvent {
            id: self.seq,
            name: "snapshot",
            data: Arc::from(data),
        }
    }

    /// What a page that last had seq `last` is sent first: the diffs
    /// after it while they are all kept in this epoch, else a snapshot.
    pub fn since(&mut self, last: Option<u64>) -> Vec<ModelEvent> {
        self.flush();
        if let Some(last) = last
            && last >= self.epoch_seq
            && last <= self.seq
        {
            if last == self.seq {
                return Vec::new();
            }
            if self.ring.front().is_some_and(|e| e.id <= last + 1) {
                return self.ring.iter().filter(|e| e.id > last).cloned().collect();
            }
        }
        vec![self.snapshot_event()]
    }
}

/// A bucket's rate: the cycles from its first rise to its last, so a note of
/// 262 Hz reads 262 and not 260 or 270; its rises over its length while it
/// has fewer than 2.
fn rate(rises: usize, span: Option<(f64, f64)>, length: f64) -> f64 {
    match span {
        Some((a, b)) if rises > 1 && b > a => {
            ((rises - 1) as f64 * 10_000.0 / (b - a)).round() / 10.0
        }
        _ => rises as f64 * 1000.0 / length,
    }
}

pub fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

#[cfg(test)]
mod tests;
