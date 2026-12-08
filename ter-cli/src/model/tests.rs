use super::*;
use ter_telemetry::sim86::{self, LiveLine};

const EXERCISES: [&str; 8] = [
    "blinky",
    "button-toggle",
    "first-build",
    "inline-delay",
    "interrupt-alarm",
    "interrupt-slow-down",
    "loop-flash",
    "poll-variation",
];

/// A recorded live run of one STM32 exercise: what ter had as the run
/// started, then each helper line with the wall time it came.
struct Tape {
    head: Value,
    lines: Vec<(f64, String)>,
}

fn tape(exercise: &str) -> Tape {
    let path = format!(
        "{}/tests/fixtures/live-model/{exercise}.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let mut rows = text.lines().filter(|l| !l.trim().is_empty());
    let head: Value = serde_json::from_str(rows.next().unwrap()).unwrap();
    let lines = rows
        .map(|row| {
            let row: Value = serde_json::from_str(row).unwrap();
            (
                row["w"].as_f64().unwrap(),
                row["line"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    Tape { head, lines }
}

/// The manifest ter builds for the tape's run, from what it had.
fn tape_manifest(tape: &Tape) -> Manifest {
    let head = &tape.head;
    let recorded = head["manifest"]["lines"].as_array().unwrap();
    let nets: BTreeMap<String, (String, Option<String>)> = recorded
        .iter()
        .map(|l| {
            let pin = l["pin"].as_str().map(str::to_string);
            (
                l["net"].as_str().unwrap().to_string(),
                (l["name"].as_str().unwrap().to_string(), pin),
            )
        })
        .collect();
    let checked: Vec<String> = recorded
        .iter()
        .filter(|l| l["checked"] == true)
        .map(|l| l["name"].as_str().unwrap().to_string())
        .collect();
    // ter.toml's pins of the Nucleo exercises.
    let chip: BTreeMap<String, String> = [("user_led", "PA5"), ("user_button", "PC13")]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    let analog: Vec<String> = serde_json::from_value(head["analog"].clone()).unwrap();
    manifest(&Sources {
        venue: "sim86",
        exercise: head["exercise"].as_str(),
        board_json: head["board_json"].as_str().unwrap(),
        mcu: "mcu",
        nets: &nets,
        checked: &checked,
        pins_json: head["pins_json"].as_str().unwrap(),
        chip: &chip,
        labels: &[],
        controls: head["controls"].as_array().unwrap(),
        onboard: head["onboard"].as_array().unwrap(),
        analog: &analog,
        live_inputs: None,
        boards: &[],
    })
}

/// What the page holds: a snapshot's state with diffs applied as the
/// page applies them.
fn apply(state: &mut Value, diff: &Value) {
    state["seq"] = diff["seq"].clone();
    state["epoch"] = diff["epoch"].clone();
    for op in diff["ops"].as_array().unwrap() {
        let op = op.as_array().unwrap();
        match op[0].as_str().unwrap() {
            "clock" => state["clock"] = json!({"shown_ms": op[1], "playout_ms": op[2]}),
            "edge" => {
                let l = &mut state["lines"][op[1].as_str().unwrap()];
                if !l["summary"].is_null() {
                    l["summary"] = Value::Null;
                    l["edges"] = json!([]);
                }
                l["level"] = op[3].clone();
                l["edges"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!([op[2], op[3]]));
            }
            "volts" => state["lines"][op[1].as_str().unwrap()]["volts"] = op[3].clone(),
            "upto" => state["lines"][op[1].as_str().unwrap()]["upto"] = op[2].clone(),
            "gap" => state["lines"][op[1].as_str().unwrap()]["gaps"]
                .as_array_mut()
                .unwrap()
                .push(json!([op[2], op[3]])),
            "summary" => {
                let l = &mut state["lines"][op[1].as_str().unwrap()];
                l["summary"] =
                    json!({"from_ms": op[2], "to_ms": op[3], "duty": op[4], "hz": op[5]});
                l["level"] = op[6].clone();
            }
            "serial" => {
                let serial = state["serial"].as_array_mut().unwrap();
                serial.push(json!([op[1], op[2]]));
                if serial.len() > SERIAL_KEPT {
                    serial.remove(0);
                }
            }
            "typed" => {
                let typed = state["typed"].as_array_mut().unwrap();
                typed.push(json!([op[1], op[2], op[3]]));
                if typed.len() > SERIAL_KEPT {
                    typed.remove(0);
                }
            }
            "type_refused" => {}
            "input" => {
                let s = &mut state["inputs"][op[1].as_str().unwrap()];
                s["value"] = op[3].clone();
                if !op[4].is_null() && s["pending"] == op[4] {
                    s["pending"] = Value::Null;
                    s["asked"] = Value::Null;
                }
            }
            "pending" => {
                let s = &mut state["inputs"][op[1].as_str().unwrap()];
                s["pending"] = op[2].clone();
                s["asked"] = op[3].clone();
            }
            "refused" => {
                let id = op[1].as_str().map(str::to_string).or_else(|| {
                    state["inputs"]
                        .as_object()
                        .unwrap()
                        .iter()
                        .find(|(_, s)| s["pending"] == op[2])
                        .map(|(id, _)| id.clone())
                });
                if let Some(id) = id {
                    let s = &mut state["inputs"][&id];
                    if s["pending"] == op[2] {
                        s["pending"] = Value::Null;
                        s["asked"] = Value::Null;
                    }
                }
            }
            "part" => {
                state["parts"][op[1].as_str().unwrap()] = json!({"t_ms": op[2], "data": op[3]})
            }
            "run" => state["run"] = op[1].clone(),
            "scored" => state["scored"] = op[1].clone(),
            "display" => state["displays"][op[1]["part"].as_str().unwrap()] = op[1].clone(),
            "mark" => {
                let marks = state["marks"].as_array_mut().unwrap();
                marks.push(op[1].clone());
                if marks.len() > MARKS_KEPT {
                    marks.remove(0);
                }
            }
            other => panic!("unknown op {other}"),
        }
    }
    // The page trims what is older than its history.
    let from = state["clock"]["shown_ms"].as_f64().unwrap() - HISTORY_MS;
    for l in state["lines"].as_object_mut().unwrap().values_mut() {
        let edges = l["edges"].as_array_mut().unwrap();
        edges.retain(|e| e[0].as_f64().unwrap() >= from);
        while edges.len() > EDGES_KEPT {
            edges.remove(0);
        }
        let gaps = l["gaps"].as_array_mut().unwrap();
        gaps.retain(|g| g[1].as_f64().unwrap() >= from);
    }
}

/// The board time of a timed op, the latest when it spans some.
fn op_time(op: &[Value]) -> Option<f64> {
    match op[0].as_str().unwrap() {
        "edge" | "volts" | "input" | "part" => op[2].as_f64(),
        "summary" => op[3].as_f64(),
        "serial" | "typed" => op[1].as_f64(),
        "display" | "mark" => op[1]["t"].as_f64(),
        _ => None,
    }
}

struct Replayed {
    model: Model,
    /// The state at each seq the model was at after a tick.
    states: Vec<Value>,
    diffs: Vec<Value>,
    shown: Vec<f64>,
}

/// Feed a tape to a model as live.rs does, ticking it every 33 ms of the
/// tape's wall time.
fn replay(tape: &Tape) -> Replayed {
    let mut model = Model::new(tape_manifest(tape), 0);
    let mut rx = model.subscribe();
    let manifest = model.manifest().clone();
    let control = |input: &str, op: &str| manifest.input(input).unwrap().control(op, None).unwrap();
    for step in tape.head["planned"].as_array().unwrap() {
        let op = if step[2] == true { "press" } else { "release" };
        let (c, _) = control(step[1].as_str().unwrap(), op);
        model.heard_control(&c, step[0].as_f64().unwrap(), None);
    }
    let mut out = Replayed {
        model,
        states: Vec::new(),
        diffs: Vec::new(),
        shown: Vec::new(),
    };
    let drain = |out: &mut Replayed, rx: &mut broadcast::Receiver<ModelEvent>| {
        while let Ok(event) = rx.try_recv() {
            assert_eq!(event.name, "diff");
            out.diffs.push(serde_json::from_str(&event.data).unwrap());
        }
    };
    let mut wall = 0.0;
    for (w, line) in &tape.lines {
        while wall + 0.033 <= *w {
            wall += 0.033;
            let seq = out.model.seq;
            out.model.tick(wall);
            out.shown.push(out.model.clock.shown());
            drain(&mut out, &mut rx);
            if out.model.seq != seq {
                out.states.push(out.model.state());
            }
        }
        let now = *w;
        match sim86::live_line(line) {
            Some(LiveLine::Pin {
                t_ns,
                net,
                level,
                volts,
                late,
                record: false,
            }) => out
                .model
                .heard_edge(now, &net, t_ns as f64 / 1e6, level, volts, late),
            Some(LiveLine::Pin {
                t_ns, net, level, ..
            }) => out.model.heard_record(now, &net, t_ns as f64 / 1e6, level),
            Some(LiveLine::Lane { nets }) => out.model.heard_lane(&nets),
            Some(LiveLine::Bucket {
                net,
                from_ns,
                to_ns,
                edges,
                rises,
                duty,
                start,
                level,
                changes,
                hz,
            }) => {
                let changes: Option<Vec<(f64, u8)>> =
                    changes.map(|c| c.into_iter().map(|(t, l)| (t as f64 / 1e6, l)).collect());
                out.model.heard_bucket(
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
                )
            }
            Some(LiveLine::Time { t_ns, behind }) => {
                out.model.heard_time(now, t_ns as f64 / 1e6);
                let behind = behind
                    .into_iter()
                    .map(|(net, t)| (net, t as f64 / 1e6))
                    .collect();
                out.model.heard_behind(&behind);
            }
            Some(LiveLine::Serial { t_ms, line, .. }) => {
                out.model.heard_serial(now, t_ms, &line, None)
            }
            Some(LiveLine::Data { part, t_ms, state }) => {
                out.model.heard_part(now, &part, t_ms, state)
            }
            Some(LiveLine::Reply { id, answer: Ok(v) }) => {
                let asked = &tape.head["asked"][id.to_string()];
                let (input, op, cmd) = (
                    asked[0].as_str().unwrap(),
                    asked[1].as_str().unwrap(),
                    asked[2].as_str().unwrap(),
                );
                let (c, value) = control(input, op);
                out.model.pending(input, cmd, value);
                out.model.heard_control(
                    &c,
                    v["t_ns"].as_f64().unwrap() / 1e6,
                    Some(cmd.to_string()),
                );
            }
            Some(LiveLine::Ended { reason }) => {
                out.model.ended(&reason, "");
                // What was heard plays out to its end, as live.rs ticks it.
                while out.model.run.status != "ended" {
                    wall += 0.033;
                    let seq = out.model.seq;
                    out.model.tick(wall);
                    out.shown.push(out.model.clock.shown());
                    drain(&mut out, &mut rx);
                    if out.model.seq != seq {
                        out.states.push(out.model.state());
                    }
                }
                out.states.push(out.model.state());
            }
            other => panic!("unexpected line {other:?}: {line}"),
        }
    }
    out
}

#[test]
fn the_manifest_of_each_stm32_exercise_has_one_b1_and_no_other_input() {
    for exercise in EXERCISES {
        let tape = tape(exercise);
        let manifest = tape_manifest(&tape);
        let ids: Vec<&str> = manifest.inputs.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["mcu.button"], "{exercise}");
        let json = &manifest.json;
        assert_eq!(json["inputs"].as_array().unwrap().len(), 1, "{exercise}");
        // B1 is drawn as the Nucleo's own button, and it has no line.
        let b1: Vec<&Value> = json["parts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["input"] == "mcu.button")
            .collect();
        assert_eq!(b1.len(), 1, "{exercise}");
        assert_eq!(b1[0]["label"], "B1");
        assert!(json["inputs"][0].get("line").is_none(), "{exercise}");
        // LD2 is lit by the user_led line.
        let led = &json["lines"][0];
        assert_eq!(led["name"], "user_led");
        assert_eq!(led["drives"], json!(["mcu.LD2"]));
        // What the run's page was sent is what the manifest is.
        let mut recorded = tape.head["manifest"].clone();
        recorded["history_ms"] = json!(HISTORY_MS);
        // Tapes from before the run action have none: a legacy run.
        if recorded.get("action").is_none() {
            recorded["action"] = Value::Null;
        }
        assert_eq!(*json, recorded, "{exercise}");
    }
}

#[test]
fn a_snapshot_at_any_seq_plus_the_later_diffs_is_the_final_state() {
    for exercise in EXERCISES {
        let run = replay(&tape(exercise));
        let last = run.states.last().unwrap();
        assert_eq!(last["run"]["status"], "ended", "{exercise}");
        assert!(
            run.states.len() > 10,
            "{exercise}: {} states",
            run.states.len()
        );
        // The diffs are each seq once, in order.
        for pair in run.diffs.windows(2) {
            assert_eq!(
                pair[1]["seq"].as_u64(),
                Some(pair[0]["seq"].as_u64().unwrap() + 1)
            );
        }
        for state in &run.states {
            let seq = state["seq"].as_u64().unwrap();
            let mut page = state.clone();
            for diff in run
                .diffs
                .iter()
                .filter(|d| d["seq"].as_u64().unwrap() > seq)
            {
                apply(&mut page, diff);
            }
            assert_eq!(page, *last, "{exercise}: snapshot at seq {seq}");
        }
        // And from nothing, the page sees every edge the board made.
        let edges = run
            .diffs
            .iter()
            .flat_map(|d| d["ops"].as_array().unwrap().clone())
            .filter(|op| op[0] == "edge")
            .count();
        let heard = tape(exercise)
            .lines
            .iter()
            .filter(|(_, l)| l.contains("\"ev\": \"pin\""))
            .count();
        assert!(
            edges > 0 && edges <= heard,
            "{exercise}: {edges} edges of {heard}"
        );
    }
}

#[test]
fn no_published_op_is_past_the_shown_time() {
    for exercise in EXERCISES {
        let run = replay(&tape(exercise));
        let mut shown = 0.0;
        for diff in &run.diffs {
            let ops = diff["ops"].as_array().unwrap();
            for op in ops {
                if op[0] == "clock" {
                    shown = op[1].as_f64().unwrap();
                }
            }
            for op in ops {
                if let Some(t) = op_time(op.as_array().unwrap()) {
                    assert!(t <= shown + 1e-6, "{exercise}: {op} sent at shown {shown}");
                }
            }
        }
    }
}

#[test]
fn the_shown_clock_of_a_recorded_run_only_moves_forward() {
    for exercise in EXERCISES {
        let run = replay(&tape(exercise));
        for pair in run.shown.windows(2) {
            assert!(
                pair[1] >= pair[0],
                "{exercise}: {} then {}",
                pair[0],
                pair[1]
            );
        }
        // The page's presses: each pending, then the board's answer.
        let ops: Vec<Value> = run
            .diffs
            .iter()
            .flat_map(|d| d["ops"].as_array().unwrap().clone())
            .collect();
        let pending = ops.iter().filter(|o| o[0] == "pending").count();
        let answered = ops
            .iter()
            .filter(|o| o[0] == "input" && !o[4].is_null())
            .count();
        assert_eq!((pending, answered), (4, 4), "{exercise}");
        let last = run.states.last().unwrap();
        assert_eq!(
            last["inputs"]["mcu.button"]["pending"],
            Value::Null,
            "{exercise}"
        );
        assert_eq!(last["inputs"]["mcu.button"]["value"], false, "{exercise}");
    }
}

#[test]
fn a_reconnect_gets_the_diffs_after_its_seq_or_a_snapshot() {
    let tape = tape("button-toggle");
    let mut run = replay(&tape);
    let seq = run.model.seq;
    assert!(run.model.since(Some(seq)).is_empty());
    let later = run.model.since(Some(seq - 3));
    assert_eq!(
        later.iter().map(|e| e.id).collect::<Vec<_>>(),
        [seq - 2, seq - 1, seq]
    );
    assert!(later.iter().all(|e| e.name == "diff"));
    for last in [None, Some(0), Some(seq + 5)] {
        let first = run.model.since(last);
        assert_eq!((first.len(), first[0].name), (1, "snapshot"), "{last:?}");
    }
    // A reset starts an epoch: what was before it gets a snapshot.
    run.model.reset(0);
    let first = run.model.since(Some(seq));
    assert_eq!(first[0].name, "snapshot");
    let snapshot: Value = serde_json::from_str(&first[0].data).unwrap();
    let state = &snapshot["state"];
    assert_eq!(state["epoch"], 2);
    assert!(state["seq"].as_u64().unwrap() > seq);
    assert_eq!(state["clock"]["shown_ms"], 0.0);
    assert_eq!(state["lines"]["user_led"]["edges"], json!([]));
    assert_eq!(state["inputs"]["mcu.button"]["value"], false);
    assert_eq!(state["run"]["status"], "running");
    assert_eq!(snapshot["manifest"]["inputs"][0]["id"], "mcu.button");
}

/// A board at `speed` whose looks reach ter in bursts: every `burst` s,
/// all it did since, each look `look` s apart.
fn bursty(speed: f64, look: f64, burst: f64, seconds: f64) -> (Clock, Vec<(f64, f64, f64, f64)>) {
    let mut clock = Clock::default();
    let mut trace = Vec::new();
    let (mut looks, mut bursts) = (0.0, 1.0);
    let mut wall = 0.0;
    while wall < seconds {
        wall += 0.033;
        while bursts * burst <= wall {
            while looks * look <= bursts * burst + 1e-9 {
                clock.report(bursts * burst, looks * look * 1000.0 * speed);
                looks += 1.0;
            }
            bursts += 1.0;
        }
        clock.advance(wall);
        trace.push((wall, clock.shown(), clock.playout(), clock.complete));
    }
    (clock, trace)
}

#[test]
fn the_clock_moves_forward_does_not_stall_and_settles_with_bursty_arrival() {
    for (speed, look, burst) in [
        (1.0, 0.1, 0.5),
        (0.66, 0.1, 0.3),
        (1.0, 0.05, 1.0),
        (2.0, 0.1, 0.2),
    ] {
        let (_, trace) = bursty(speed, look, burst, 30.0);
        let what = format!("speed {speed}, looks {look} s, bursts {burst} s");
        for pair in trace.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            // Only forward.
            assert!(b.1 >= a.1, "{what}: {a:?} then {b:?}");
            // Never stalls while what it has not shown is buffered.
            if b.0 > 2.0 && a.1 < a.3 - 1.0 {
                assert!(b.1 > a.1, "{what}: stalled at {a:?}");
            }
        }
        // It settles: in the last 10 s the playout holds still, and the
        // shown time runs at the board's speed, its playout behind it.
        let tail: Vec<_> = trace.iter().filter(|t| t.0 >= 20.0).collect();
        let playouts: Vec<f64> = tail.iter().map(|t| t.2).collect();
        let (lo, hi) = (
            playouts.iter().cloned().fold(f64::MAX, f64::min),
            playouts.iter().cloned().fold(f64::MIN, f64::max),
        );
        assert!(hi - lo <= 0.2 * hi, "{what}: playout {lo}..{hi}");
        // ... and the shown time never jumps.
        for pair in tail.windows(2) {
            let step = (pair[1].1 - pair[0].1) / ((pair[1].0 - pair[0].0) * 1000.0);
            assert!(
                step <= speed * 1.1,
                "{what}: a step of {step} at {:?}",
                pair[1]
            );
        }
        assert!(
            hi <= burst * 1000.0 * speed.max(1.0) + 150.0,
            "{what}: playout {hi}"
        );
        let (first, last) = (tail[0], tail[tail.len() - 1]);
        let rate = (last.1 - first.1) / ((last.0 - first.0) * 1000.0);
        assert!(
            (rate / speed - 1.0).abs() < 0.03,
            "{what}: shown runs at {rate}"
        );
        // Nothing heard is ever shown before it is complete.
        assert!(tail.iter().all(|t| t.1 <= t.3), "{what}");
    }
}

#[test]
fn the_playout_comes_down_when_the_bursts_stop() {
    let mut clock = Clock::default();
    let mut wall: f64 = 0.0;
    let mut shown = Vec::new();
    // 10 s of 1 s bursts, then a look every 0.1 s as it comes: the
    // shown time catches up 5% fast.
    while wall < 40.0 {
        wall += 0.1;
        if wall < 10.0 {
            if ((wall * 10.0).round() as u64).is_multiple_of(10) {
                for i in 0..10 {
                    clock.report(wall, (wall - 1.0 + 0.1 * (i + 1) as f64) * 1000.0);
                }
            }
        } else {
            clock.report(wall, wall * 1000.0);
        }
        clock.advance(wall);
        shown.push(clock.shown());
    }
    assert!(shown.windows(2).all(|p| p[1] >= p[0]));
    assert!(clock.playout() < 200.0, "playout {}", clock.playout());
    assert!(
        wall * 1000.0 - clock.shown() < 300.0,
        "shown {}",
        clock.shown()
    );
}

#[test]
fn a_paused_board_is_shown_up_to_its_pause_and_runs_on_after() {
    let mut clock = Clock::default();
    for i in 0..=50 {
        let wall = i as f64 * 0.1;
        clock.report(wall, wall * 1000.0);
        clock.advance(wall);
    }
    clock.hold(5000.0);
    let mut wall = 5.0;
    while wall < 8.0 {
        wall += 0.033;
        clock.advance(wall);
    }
    assert_eq!(clock.shown(), 5000.0);
    clock.release(wall);
    let before = clock.shown();
    let resumed = wall;
    for _ in 0..30 {
        wall += 0.033;
        clock.report(wall, 5000.0 + (wall - resumed) * 1000.0);
        clock.advance(wall);
    }
    assert!(
        clock.shown() > before + 500.0,
        "{} after {before}",
        clock.shown()
    );
}

fn led_model() -> Model {
    let tape = tape("blinky");
    Model::new(tape_manifest(&tape), 0)
}

#[test]
fn a_press_is_pending_until_the_board_does_it_at_the_shown_time() {
    let mut model = led_model();
    let input = model.manifest().input("mcu.button").unwrap().clone();
    let (control, value) = input.control("press", None).unwrap();
    assert_eq!(
        control,
        LiveControl::Input {
            part: "mcu".into(),
            name: "button".into(),
            value: json!(1)
        }
    );
    model.pending("mcu.button", "c1", value);
    model.flush();
    assert_eq!(model.state()["inputs"]["mcu.button"]["pending"], "c1");
    model.heard_control(&control, 1500.0, Some("c1".into()));
    let mut wall = 0.0;
    while wall < 1.0 {
        wall += 0.033;
        model.heard_time(wall, wall * 1000.0);
        model.tick(wall);
    }
    // Not shown yet: the board did it at 1.5 s.
    assert_eq!(model.state()["inputs"]["mcu.button"]["pending"], "c1");
    while wall < 3.0 {
        wall += 0.033;
        model.heard_time(wall, wall * 1000.0);
        model.tick(wall);
    }
    let state = model.state();
    assert_eq!(state["inputs"]["mcu.button"]["value"], true);
    assert_eq!(state["inputs"]["mcu.button"]["pending"], Value::Null);
    // A refused one clears its pending.
    model.pending("mcu.button", "c2", json!(false));
    model.refused(None, Some("c2"), "sim_error", "no");
    assert_eq!(
        model.state()["inputs"]["mcu.button"]["pending"],
        Value::Null
    );
    assert!(input.control("set", Some(&json!(true))).is_ok());
    assert!(input.control("set", Some(&json!(3))).is_err());
    assert!(input.control("extend", None).is_err());
}

#[test]
fn a_fast_line_is_sent_as_summaries_and_its_edges_again_once_slow() {
    let mut model = led_model();
    let mut rx = model.subscribe();
    let mut first = None;
    let mut wall = 0.0;
    // 1 kHz, 25% high, for 1 s of board time, then a slow 2 Hz blink.
    let mut t = 0.0;
    while t < 3000.0 {
        if t < 1000.0 {
            model.heard_edge(wall, "mcu.D13", t, 1, None, false);
            model.heard_edge(wall, "mcu.D13", t + 0.25, 0, None, false);
            t += 1.0;
        } else {
            model.heard_edge(wall, "mcu.D13", t, 1, None, false);
            model.heard_edge(wall, "mcu.D13", t + 250.0, 0, None, false);
            t += 500.0;
        }
        model.heard_time(wall, t);
        if (t as u64).is_multiple_of(33) || t >= 1000.0 {
            wall = t / 1000.0;
            model.tick(wall);
            if first.is_none() {
                first = Some(model.state());
            }
        }
    }
    for _ in 0..200 {
        wall += 0.033;
        model.tick(wall);
    }
    let mut ops = Vec::new();
    let mut page = first.unwrap();
    while let Ok(event) = rx.try_recv() {
        let diff: Value = serde_json::from_str(&event.data).unwrap();
        if diff["seq"].as_u64() > page["seq"].as_u64() {
            apply(&mut page, &diff);
        }
        ops.extend(diff["ops"].as_array().unwrap().clone());
    }
    let summaries: Vec<&Value> = ops.iter().filter(|o| o[0] == "summary").collect();
    assert!(summaries.len() >= 8, "{} summaries", summaries.len());
    let mid = summaries[3];
    assert_eq!(
        (mid[4].as_f64(), mid[5].as_f64()),
        (Some(0.25), Some(1000.0)),
        "{mid}"
    );
    let edges = ops.iter().filter(|o| o[0] == "edge").count();
    assert!(edges < 40, "{edges} edges sent");
    let state = model.state();
    assert_eq!(state["lines"]["user_led"]["summary"], Value::Null);
    assert_eq!(page, state);
}

/// A fast line's every change is kept on disk as the shown clock passes
/// it, none past it, while the ops carry only its summaries; a reset
/// starts a new record and the old one goes.
#[test]
fn a_fast_lines_changes_are_kept_on_disk_up_to_the_shown_time() {
    let tmp = tempfile::tempdir().unwrap();
    let mut model = led_model();
    model.keep_edges(tmp.path().to_path_buf());
    let mut rx = model.subscribe();
    // 1 kHz, 25% high, for 2 s of board time, all heard at once.
    for i in 0..2000 {
        let t = f64::from(i);
        model.heard_edge(0.0, "mcu.D13", t, 1, None, false);
        model.heard_edge(0.0, "mcu.D13", t + 0.25, 0, None, false);
    }
    model.heard_time(0.0, 2000.0);
    let mut wall = 0.0;
    while model.clock.shown < 600.0 {
        wall += 0.033;
        model.heard_time(wall, 2000.0);
        model.tick(wall);
    }
    let (kept, shown) = model.record_of("user_led").unwrap();
    assert!((600.0..700.0).contains(&shown), "{shown}");
    // Every change up to the shown time, none after it.
    let edges::Window::Edges { level, edges } = kept.window(0.0, 2000.0, 100_000).unwrap() else {
        panic!()
    };
    // The change at 0 is the level the window starts at.
    assert_eq!(level, Some(1));
    assert!(edges.iter().all(|(t, _)| *t <= shown));
    let whole_ms = shown.floor();
    assert!(
        edges.len() as f64 >= 2.0 * whole_ms - 1.0,
        "{} for {shown}",
        edges.len()
    );
    assert_eq!(edges[..2], [(0.25, 0), (1.0, 1)]);
    assert_eq!(kept.n as usize, edges.len() + 1);
    // A 5 ms window of it: the level at its start, then the PWM as it was.
    let edges::Window::Edges { level, edges } = kept.window(100.5, 105.5, 100_000).unwrap() else {
        panic!()
    };
    assert_eq!(level, Some(0));
    assert_eq!(
        edges[..4],
        [(101.0, 1), (101.25, 0), (102.0, 1), (102.25, 0)]
    );
    assert_eq!(edges.len(), 10);
    // The ops sent none of them.
    let mut edge_ops = 0;
    while let Ok(event) = rx.try_recv() {
        let diff: Value = serde_json::from_str(&event.data).unwrap();
        edge_ops += diff["ops"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o[0] == "edge")
            .count();
    }
    assert!(edge_ops <= 21, "{edge_ops} edge ops");
    // A line not shown has no record.
    assert!(model.record_of("nope").is_none());

    let first = kept.path.parent().unwrap().to_path_buf();
    assert!(first.ends_with("epoch-1"), "{first:?}");
    model.reset(0);
    assert!(!first.exists(), "the old epoch's record is gone");
    let (kept, _) = model.record_of("user_led").unwrap();
    assert_eq!(kept.n, 0);
    assert!(kept.path.parent().unwrap().ends_with("epoch-2"));
    drop(model);
    assert!(!tmp.path().join("epoch-2").exists());
}

/// A Nucleo with a MAX7219 matrix, an LED behind a resistor and a button,
/// its wires in the object forms sim86 also reads.
const OBJECT_WIRES: &str = r#"{
  "parts": [
    {"id": "mcu", "type": "NucleoF401RE", "firmware": "x.elf"},
    {"id": "u1", "type": "MAX7219"},
    {"id": "r1", "type": "Resistor"},
    {"id": "led1", "type": "LED"},
    {"id": "btn1", "type": "Button"}
  ],
  "wires": [
    {"from": "u1.DIN", "to": "mcu.D11"},
    {"from": "u1.CS", "to": "mcu.D12"},
    {"from": "u1.CLK", "to": "mcu.D13"},
    {"from": "mcu.D5", "to": "r1.1"},
    {"from": "r1.2", "to": "led1.A"},
    {"source": "btn1", "sourceHandle": "1", "target": "mcu", "targetHandle": "D2"}
  ]
}"#;

#[test]
fn object_wires_are_read_like_pairs() {
    let nets = [
        "mcu.D5".to_string(),
        "mcu.D2".to_string(),
        "mcu.D12".to_string(),
    ];
    // The LED is drawn from D5 through the resistor and the button from
    // D2; the matrix is a picture, so it is forwarded though D12 is shown.
    assert_eq!(data_parts(OBJECT_WIRES, "mcu", &nets), vec!["u1"]);
    let board: Value = serde_json::from_str(OBJECT_WIRES).unwrap();
    assert_eq!(wired_to("mcu.D5", "mcu", &board), vec!["led1"]);
    assert_eq!(wired_to("mcu.D2", "mcu", &board), vec!["btn1"]);
    assert_eq!(wire_ends(&board).len(), 6);
}

#[test]
fn a_matrix_state_is_a_picture_of_rows() {
    let checker = json!({"chips": [{"decode": 0, "digits": [170, 85, 170, 85, 170, 85, 170, 85],
        "intensity": 7, "scan_limit": 7, "shutdown": false, "test": false}], "devices": 1});
    let frame = display_frame("u1", 512.25, &checker).unwrap();
    assert_eq!(frame["w"], 8);
    assert_eq!(frame["h"], 8);
    assert_eq!(frame["rows"][0], "10101010");
    assert_eq!(frame["rows"][1], "01010101");
    assert_eq!(frame["t"], 512.25);
    let mut dark = checker.clone();
    dark["chips"][0]["shutdown"] = json!(true);
    assert_eq!(
        display_frame("u1", 0.0, &dark).unwrap()["rows"][0],
        "00000000"
    );
    let mut short = checker.clone();
    short["chips"][0]["scan_limit"] = json!(3);
    assert_eq!(
        display_frame("u1", 0.0, &short).unwrap()["rows"][4],
        "00000000"
    );
    let two = json!({"chips": [{"digits": [255]}, {"digits": [1]}]});
    let frame = display_frame("u1", 0.0, &two).unwrap();
    assert_eq!(frame["w"], 16);
    assert_eq!(frame["rows"][0], "1111111100000001");
    assert!(display_frame("u1", 0.0, &json!({"value": 3})).is_none());

    // The model says a picture once, when it changes.
    let mut model = led_model();
    let mut rx = model.subscribe();
    model.heard_part(0.1, "u1", 100.0, checker.clone());
    model.heard_part(0.2, "u1", 200.0, checker.clone());
    model.heard_part(0.3, "u1", 300.0, dark);
    model.ended("user-stop", "");
    let mut displays = 0;
    while let Ok(event) = rx.try_recv() {
        let diff: Value = serde_json::from_str(&event.data).unwrap();
        for op in diff["ops"].as_array().into_iter().flatten() {
            if op[0] == "display" {
                displays += 1;
            }
        }
    }
    assert_eq!(displays, 2);
    assert_eq!(model.state()["displays"]["u1"]["rows"][0], "00000000");
}

#[test]
fn the_checks_inputs_are_marked_by_check_and_the_pages_by_learner() {
    let mut model = led_model();
    let input = model.manifest().input("mcu.button").unwrap().clone();
    let (press, _) = input.control("press", None).unwrap();
    let (release, value) = input.control("release", None).unwrap();
    let mut rx = model.subscribe();
    model.heard_control(&press, 100.0, None);
    model.pending("mcu.button", "c1", value);
    model.heard_control(&release, 200.0, Some("c1".into()));
    model.ended("user-stop", "");
    let marks = model.state()["marks"].clone();
    assert_eq!(marks.as_array().unwrap().len(), 1);
    assert_eq!(marks[0]["by"], "check");
    assert_eq!(marks[0]["op"], "press");
    assert_eq!(marks[0]["input"], "mcu.button");
    assert_eq!(marks[0]["t"], 100.0);
    let mut by = Vec::new();
    while let Ok(event) = rx.try_recv() {
        let diff: Value = serde_json::from_str(&event.data).unwrap();
        for op in diff["ops"].as_array().into_iter().flatten() {
            if op[0] == "input" {
                by.push(op[5].as_str().unwrap().to_string());
            }
        }
    }
    assert_eq!(by, ["check", "learner"]);
}

fn ops_of(rx: &mut broadcast::Receiver<ModelEvent>) -> Vec<Value> {
    let mut ops = Vec::new();
    while let Ok(event) = rx.try_recv() {
        let diff: Value = serde_json::from_str(&event.data).unwrap();
        ops.extend(diff["ops"].as_array().cloned().unwrap_or_default());
    }
    ops
}

/// A board heard well ahead of what is shown when its run ends: the
/// shown clock plays the rest out at the board's speed (a little faster),
/// never jumps, and the run is `ended`, its score with it, only at the end.
#[test]
fn an_end_with_the_playout_behind_plays_out_to_the_end_at_board_speed() {
    let mut model = led_model();
    let mut rx = model.subscribe();
    let mut wall = 0.0;
    // A 1 Hz blink, heard in bursts a second apart: the playout grows.
    while wall < 2.0 {
        wall += 0.033;
        let t = wall * 1000.0;
        if ((wall * 1000.0) as u64) % 1000 < 33 {
            model.heard_time(wall, t);
            model.heard_edge(
                wall,
                "mcu.D13",
                t,
                u8::from(t as u64 % 2000 < 1000),
                None,
                false,
            );
        }
        model.tick(wall);
    }
    // All of the 2 s run is heard, then it is over.
    model.heard_time(wall, 2000.0);
    model.scored(&json!({"check_status": "pass", "verdicts": []}), 2000.0);
    let before = model.clock.shown();
    assert!(before < 1700.0, "shown {before}");
    model.ended("checked", "");
    let speed = model.clock.speed();
    let mut ops = ops_of(&mut rx);
    assert!(
        !ops.iter().any(|o| o[0] == "run" || o[0] == "scored"),
        "ended at once"
    );
    let mut last = before;
    let mut ended_at = None;
    while model.run.status != "ended" {
        wall += 0.033;
        model.tick(wall);
        let shown = model.clock.shown();
        assert!(shown >= last, "{last} then {shown}");
        assert!(
            shown - last <= 33.0 * speed * CATCH_UP + 1e-6,
            "jumped {last} -> {shown}"
        );
        last = shown;
        let now = ops_of(&mut rx);
        if model.run.status == "ended" {
            ended_at = Some(shown);
            assert!(now.iter().any(|o| o[0] == "scored"));
            assert!(
                now.iter()
                    .any(|o| o[0] == "run" && o[1]["status"] == "ended")
            );
        } else {
            assert!(!now.iter().any(|o| o[0] == "scored" || o[0] == "run"));
            assert_eq!(model.state()["run"]["status"], "running");
        }
        ops.extend(now);
        assert!(wall < 10.0, "never ended");
    }
    // The end is the last time heard, 2 s or the last burst's.
    let end = ended_at.unwrap();
    assert!((2000.0..2034.0).contains(&end), "ended at {end}");
    assert_eq!(model.state()["run"]["reason"], "checked");
    assert_eq!(model.state()["scored"]["status"], "pass");
}

/// The learner's stop, or a run that was not running, ends at once; so
/// does a stop while the end still plays out.
#[test]
fn a_stop_by_the_learner_ends_at_once() {
    for (reason, pause) in [("user-stop", false), ("limit", true), ("checked", false)] {
        let mut model = led_model();
        let mut wall = 0.0;
        while wall < 1.0 {
            wall += 0.033;
            model.heard_time(wall, wall * 1000.0 + 1500.0);
            model.tick(wall);
        }
        if pause {
            model.paused(2500.0, 0);
        }
        model.ended(reason, "");
        if reason == "checked" {
            assert!(model.finishing());
            model.end_now();
        }
        assert_eq!(model.run.status, "ended", "{reason}");
        assert!(model.clock.shown() >= 2500.0 - 1e-6, "{reason}");
        assert!(!model.finishing());
    }
}

/// A PWM at 0% made of zero-length pulses: the change that makes the line
/// fast is sent, with the rest of its instant, so the last level the page
/// has before the first summary is low (the LED does not flash).
#[test]
fn a_zero_duty_pwm_leaves_the_line_low_before_its_first_summary() {
    let mut model = led_model();
    let mut rx = model.subscribe();
    model.heard_edge(0.0, "mcu.D13", 1.582, 0, None, false);
    // Zero-length pulses every 3.5 ms, a rise then a fall at one time.
    let mut t = 5.0;
    while t < 400.0 {
        model.heard_edge(0.0, "mcu.D13", t, 1, None, false);
        model.heard_edge(0.0, "mcu.D13", t, 0, None, false);
        t += 3.5;
    }
    model.heard_time(0.0, 400.0);
    let mut wall = 0.0;
    let mut checked = 0;
    let mut ops = Vec::new();
    while wall < 0.6 {
        wall += 0.01;
        model.tick(wall);
        ops.extend(ops_of(&mut rx));
        // Every diff leaves the line at its true level: low.
        if let Some(level) = ops
            .iter()
            .rev()
            .find(|o| (o[0] == "edge" || o[0] == "summary") && o[1] == "user_led")
            .map(|o| {
                if o[0] == "edge" {
                    o[3].clone()
                } else {
                    o[6].clone()
                }
            })
        {
            assert_eq!(level, 0, "at {}", model.clock.shown());
            checked += 1;
        }
        assert_ne!(model.state()["lines"]["user_led"]["level"], 1);
    }
    assert!(checked > 10);
    let summaries: Vec<&Value> = ops.iter().filter(|o| o[0] == "summary").collect();
    assert!(!summaries.is_empty());
    assert_eq!(summaries[0][4], 0.0);
}

/// Changes filled in late, and those of a line too fast to time, do not
/// raise the playout delay; a line heard behind the board is summed up
/// as its changes come, at their own times, never past the shown time.
#[test]
fn late_and_fast_changes_do_not_grow_the_playout() {
    let mut model = led_model();
    let mut rx = model.subscribe();
    let mut wall: f64 = 0.0;
    let step = |model: &mut Model, wall: f64| {
        model.heard_time(wall, wall * 1000.0);
        model.tick(wall);
    };
    while wall < 4.0 {
        wall += 0.1;
        step(&mut model, wall);
    }
    let settled = model.clock.playout();
    // The producer is behind on D13 from just past the shown time, then
    // fills in a second of it at 1 kHz,
    // late, in one batch.
    let from = (model.clock.shown() / 100.0).ceil() * 100.0 + 100.0;
    let behind = BTreeMap::from([("mcu.D13".to_string(), from)]);
    model.heard_behind(&behind);
    while wall < 5.0 {
        wall += 0.1;
        step(&mut model, wall);
        model.heard_behind(&behind);
    }
    let mut t = from;
    while t < from + 1000.0 {
        model.heard_edge(wall, "mcu.D13", t, 1, None, true);
        model.heard_edge(wall, "mcu.D13", t + 0.25, 0, None, true);
        t += 1.0;
    }
    // And a line fast as heard, though on time.
    model.heard_behind(&BTreeMap::new());
    let mut t = from + 1000.0;
    while wall < 7.0 {
        wall += 0.1;
        let upto = wall * 1000.0 - 1500.0;
        while t < upto {
            model.heard_edge(wall, "mcu.D13", t, 1, None, false);
            model.heard_edge(wall, "mcu.D13", t + 0.25, 0, None, false);
            t += 1.0;
        }
        step(&mut model, wall);
        assert!(
            model.clock.playout() <= settled + 1.0,
            "playout {} from {settled}",
            model.clock.playout()
        );
    }
    let mut shown: f64 = 0.0;
    let mut summaries = Vec::new();
    while let Ok(event) = rx.try_recv() {
        let diff: Value = serde_json::from_str(&event.data).unwrap();
        let ops = diff["ops"].as_array().cloned().unwrap_or_default();
        for op in &ops {
            if op[0] == "clock" {
                shown = op[1].as_f64().unwrap();
            }
        }
        for op in &ops {
            if let Some(t) = op_time(op.as_array().unwrap()) {
                assert!(t <= shown + 1e-6, "{op} at shown {shown}");
            }
            if op[0] == "summary" {
                summaries.push(op.clone());
            }
        }
    }
    // The late second is summed up whole, 25% at 1 kHz, bucket by bucket.
    let late: Vec<&Value> = summaries
        .iter()
        .filter(|s| s[2].as_f64().unwrap() >= from && s[3].as_f64().unwrap() <= from + 1000.0)
        .collect();
    assert!(late.len() >= 9, "{} late summaries", late.len());
    for s in &late[1..] {
        assert_eq!(
            (s[4].as_f64(), s[5].as_f64()),
            (Some(0.25), Some(1000.0)),
            "{s}"
        );
    }
}

/// A typed line is shown at the board time sim86 took it, in order with
/// the serial line it brings about, kept by the snapshot and dropped by a
/// restart; a refusal of one is sent at once.
#[test]
fn a_typed_line_is_shown_at_its_board_time_and_kept_by_the_snapshot() {
    let mut model = led_model();
    let mut rx = model.subscribe();
    let mut wall = 0.0;
    let mut ops = Vec::new();
    let mut typed_at = None;
    while wall < 4.0 {
        wall += 0.033;
        let t = wall * 1000.0;
        model.heard_time(wall, t);
        if typed_at.is_none() && t >= 1600.0 {
            // The answer to /type comes once the board is past it.
            model.heard_typed(1500.0, "a", 3);
            model.heard_serial(wall, 1501.0, "Key A 00", None);
            typed_at = Some(model.clock.shown());
        }
        model.tick(wall);
        for op in ops_of(&mut rx) {
            if op[0] == "typed" || op[0] == "serial" {
                // Never ahead of the shown time.
                assert!(op[1].as_f64().unwrap() <= model.clock.shown() + 1e-6);
            }
            ops.push(op);
        }
    }
    assert!(typed_at.unwrap() < 1500.0, "heard before shown");
    let typed: Vec<&Value> = ops.iter().filter(|o| o[0] == "typed").collect();
    assert_eq!(typed, [&json!(["typed", 1500.0, "a", 3])]);
    let at = |kind: &str| ops.iter().position(|o| o[0] == kind).unwrap();
    assert!(at("typed") < at("serial"));
    let state = model.state();
    assert_eq!(state["typed"], json!([[1500.0, "a", 3]]));
    let snapshot = model.since(None);
    let snapshot: Value = serde_json::from_str(&snapshot[0].data).unwrap();
    assert_eq!(snapshot["state"]["typed"], json!([[1500.0, "a", 3]]));
    model.type_refused(4, "sim_error", "no console");
    model.flush();
    assert_eq!(
        ops_of(&mut rx),
        [json!(["type_refused", 4, "sim_error", "no console"])]
    );
    model.reset(0);
    assert_eq!(model.state()["typed"], json!([]));
}

/// The board's LED for the lane tests: a slow blink (a change every
/// 150 ms) for the first second, 1 kHz at 25% for the second, slow again
/// after; its changes in [a, b).
fn lane_changes(a: f64, b: f64) -> Vec<(f64, u8)> {
    let mut out = Vec::new();
    let mut t = 0.0;
    while t < b {
        let fast = (1000.0..2000.0).contains(&t);
        let (step, high) = if fast { (1.0, 0.25) } else { (300.0, 150.0) };
        for (at, level) in [(t, 1), (t + high, 0)] {
            if at >= a && at < b {
                out.push((at, level));
            }
        }
        t += step;
    }
    out
}

/// The LED's bucket [a, a + 100) as the producer says it.
fn lane_bucket(model: &mut Model, now: f64, a: f64) {
    let b = a + 100.0;
    let changes = lane_changes(a, b);
    let mut level = lane_changes(0.0, a).last().map_or(0, |c| c.1);
    let start = level;
    let (mut high, mut at) = (0.0, a);
    for &(t, l) in &changes {
        high += (t - at) * f64::from(level);
        (at, level) = (t, l);
    }
    high += (b - at) * f64::from(level);
    let rises = changes.iter().filter(|c| c.1 == 1).count() as u64;
    model.heard_bucket(
        now,
        "mcu.D13",
        a,
        b,
        changes.len() as u64,
        rises,
        high / 100.0,
        start,
        level,
        Some(changes.as_slice()),
        None,
    );
}

/// A lane line's buckets arrive in bursts, 150 to 400 ms after the board
/// is past them, its changes for the record as they happen. Returns the
/// ops of each tick, with the lane's known end at that tick.
fn lane_run(seconds: f64, lag: f64) -> (Model, Vec<(f64, f64, Vec<Value>)>) {
    let mut model = led_model();
    model.heard_lane(&["mcu.D13".to_string()]);
    let mut rx = model.subscribe();
    let mut ticks = Vec::new();
    let (mut wall, mut next, mut look) = (0.0, 0.0, 0.0);
    while wall < seconds {
        wall += 0.033;
        let board = wall * 1000.0;
        model.heard_time(wall, board);
        for (t, level) in lane_changes(board - 33.0, board) {
            model.heard_record(wall, "mcu.D13", t, level);
        }
        // A look every 250 ms, answered `lag` later: every bucket whole by
        // then.
        if wall >= look + 0.25 {
            look = wall;
            while next + 100.0 <= board - lag {
                lane_bucket(&mut model, wall, next);
                next += 100.0;
            }
        }
        model.tick(wall);
        ticks.push((wall, next, ops_of(&mut rx)));
    }
    (model, ticks)
}

/// A lane line is drawn in step with the shown clock and never again:
/// each summary is sent before the clock reaches it, each change once the
/// clock has just passed it, the clock never runs past the buckets heard,
/// and a slow bucket never sends a fast line's changes one by one.
#[test]
fn a_lane_line_is_sent_by_the_time_the_shown_clock_passes_it() {
    let (model, ticks) = lane_run(6.0, 150.0);
    let (mut clock, mut before) = (0.0_f64, 0.0_f64);
    let mut moved = Vec::new();
    let (mut summaries, mut edges) = (0, 0);
    let mut per_bucket = std::collections::BTreeMap::<u64, usize>::new();
    for (wall, known, ops) in &ticks {
        for op in ops {
            match op[0].as_str() {
                Some("clock") => {
                    let shown = op[1].as_f64().unwrap();
                    assert!(shown >= clock, "the clock went back");
                    assert!(
                        shown <= known + 1e-6,
                        "clock {shown} past the buckets heard ({known})"
                    );
                    if shown > clock {
                        (before, clock) = (clock, shown);
                        moved.push((*wall, shown));
                    }
                }
                Some("summary") if op[1] == "user_led" => {
                    summaries += 1;
                    let from = op[2].as_f64().unwrap();
                    assert!(
                        from >= clock - 1e-6,
                        "summary at {from} sent with the clock at {clock}"
                    );
                }
                Some("edge") if op[1] == "user_led" => {
                    edges += 1;
                    let t = op[2].as_f64().unwrap();
                    assert!(
                        t > before - 1e-6 && t <= clock + 1e-6,
                        "edge at {t} sent with the clock at {clock} (before {before})"
                    );
                    *per_bucket.entry((t / 100.0) as u64).or_default() += 1;
                }
                _ => {}
            }
        }
    }
    assert!(summaries >= 8, "{summaries} summaries");
    assert!(edges >= 10, "{edges} edges");
    assert!(
        per_bucket.values().all(|n| *n < FAST_EDGES),
        "{per_bucket:?}"
    );
    // The clock starts within a look and a lag, and runs on smoothly.
    let started = moved.first().unwrap().0;
    assert!(started < 0.8, "started at {started} s");
    let end = moved.last().unwrap().1;
    assert!(end > 5000.0, "only {end} ms shown");
    for pair in moved.windows(2) {
        let step = pair[1].1 - pair[0].1;
        assert!(step < 150.0, "the clock jumped {step} ms at {}", pair[1].0);
    }
    drop(model);
}

/// A run that ends mid-bucket (a checks run once judged, or its time
/// limit) ends where its lane lines are heard: its last stretch has no
/// bucket, so the page shows no time with an LED and no trace.
#[test]
fn a_run_with_lane_lines_ends_at_its_last_whole_bucket() {
    let (mut model, ticks) = lane_run(3.0, 150.0);
    let mut rx = model.subscribe();
    let (wall, known, _) = ticks.last().cloned().unwrap();
    // The board ran on 70 ms past the buckets heard.
    model.heard_time(wall + 0.01, known + 70.0);
    model.ended("checked", "");
    let mut last = 0.0_f64;
    for i in 1..200 {
        model.tick(wall + 0.01 + f64::from(i) * 0.033);
        for op in ops_of(&mut rx) {
            if op[0] == "clock" {
                last = op[1].as_f64().unwrap();
                assert!(
                    last <= known + 1e-6,
                    "clock {last} past the buckets heard ({known})"
                );
            }
        }
    }
    assert_eq!(model.state()["run"]["status"], "ended");
    assert!(last > known - 100.0, "ended at {last}, heard to {known}");
}

/// Buckets alike are sent with the same duty and frequency, so the page
/// draws them as one band; a real change of duty is a new band.
#[test]
fn alike_buckets_of_a_lane_line_keep_one_duty() {
    let mut model = led_model();
    model.heard_lane(&["mcu.D13".to_string()]);
    let mut rx = model.subscribe();
    for (i, (duty, rises)) in [
        (0.25, 100),
        (0.26, 101),
        (0.245, 99),
        (0.30, 100),
        (0.29, 100),
    ]
    .into_iter()
    .enumerate()
    {
        let a = i as f64 * 100.0;
        model.heard_bucket(
            0.0,
            "mcu.D13",
            a,
            a + 100.0,
            2 * rises,
            rises,
            duty,
            0,
            0,
            None,
            None,
        );
    }
    model.flush();
    let sent: Vec<(f64, f64)> = ops_of(&mut rx)
        .iter()
        .filter(|o| o[0] == "summary")
        .map(|o| (o[4].as_f64().unwrap(), o[5].as_f64().unwrap()))
        .collect();
    assert_eq!(
        sent,
        [
            (0.25, 1000.0),
            (0.25, 1000.0),
            (0.25, 1000.0),
            (0.3, 1000.0),
            (0.3, 1000.0)
        ]
    );
}

/// A fast line's summary says the rate it runs at, not its rises counted
/// in 100 ms: a scale's notes of 262 and 294 Hz read as such, not 260, 270
/// or 290 (4-1, the analyzer and the buzzer follow each note).
#[test]
fn a_summary_says_the_rate_of_its_cycles() {
    let mut model = led_model();
    let mut rx = model.subscribe();
    let mut t = 0.0;
    for (hz, until) in [(262.0, 300.0), (294.0, 600.0)] {
        let period = 1000.0 / hz;
        while t < until {
            model.heard_edge(0.0, "mcu.D13", t, 1, None, false);
            model.heard_edge(0.0, "mcu.D13", t + period / 2.0, 0, None, false);
            t += period;
        }
    }
    model.heard_time(0.0, 700.0);
    let mut wall = 0.0;
    while model.clock.shown < 650.0 {
        wall += 0.033;
        model.heard_time(wall, 700.0);
        model.tick(wall);
    }
    let sent: Vec<(f64, f64)> = ops_of(&mut rx)
        .iter()
        .filter(|o| o[0] == "summary")
        .map(|o| (o[2].as_f64().unwrap(), o[5].as_f64().unwrap()))
        .collect();
    // From the bucket it went fast in on, each at its note's rate.
    assert!(sent.len() >= 5, "{sent:?}");
    for (from, hz) in sent {
        let note = if from < 300.0 { 262.0 } else { 294.0 };
        assert!((hz - note).abs() < 0.5, "{hz} Hz at {from} ms");
    }

    // A lane line's bucket: the rate sim86 measured, else its rises.
    let mut model = led_model();
    model.heard_lane(&["mcu.D13".to_string()]);
    let mut rx = model.subscribe();
    model.heard_bucket(
        0.0,
        "mcu.D13",
        0.0,
        100.0,
        52,
        26,
        0.5,
        0,
        0,
        None,
        Some(261.626),
    );
    model.heard_bucket(0.0, "mcu.D13", 100.0, 200.0, 60, 30, 0.5, 0, 0, None, None);
    model.flush();
    let sent: Vec<f64> = ops_of(&mut rx)
        .iter()
        .filter(|o| o[0] == "summary")
        .map(|o| o[5].as_f64().unwrap())
        .collect();
    assert_eq!(sent, [261.6, 300.0]);
}

/// A lane line whose buckets stop coming does not hold the shown clock
/// for good: it runs on, LANE_GIVE_UP_MS behind the board.
#[test]
fn the_clock_gives_up_waiting_for_a_lane_line() {
    let mut model = led_model();
    model.heard_lane(&["mcu.D13".to_string()]);
    let mut wall = 0.0;
    while wall < 6.0 {
        wall += 0.033;
        model.heard_time(wall, wall * 1000.0);
        model.tick(wall);
    }
    let shown = model.clock.shown;
    assert!((2500.0..3200.0).contains(&shown), "shown {shown}");
}

/// A lane line's record is its buckets' changes, kept change by change
/// as the shown clock passes them and never sent as edges: the one source
/// the board, the bands and the analyzer all read. Pins said for the
/// record alone are left out.
#[test]
fn a_lane_lines_record_is_its_buckets() {
    let tmp = tempfile::tempdir().unwrap();
    let mut model = led_model();
    model.keep_edges(tmp.path().to_path_buf());
    model.heard_lane(&["mcu.D13".to_string()]);
    let mut rx = model.subscribe();
    let mut wall = 0.0;
    let mut next = 0.0;
    while wall < 2.0 {
        wall += 0.033;
        let board = wall * 1000.0;
        model.heard_time(wall, board);
        for (t, level) in lane_changes(board - 33.0, board) {
            model.heard_record(wall, "mcu.D13", t, level);
        }
        while next + 100.0 <= board {
            lane_bucket(&mut model, wall, next);
            next += 100.0;
        }
        model.tick(wall);
    }
    let ops = ops_of(&mut rx);
    let edge_ops = ops.iter().filter(|o| o[0] == "edge").count();
    assert!(edge_ops < 30, "{edge_ops} edge ops");
    let (kept, shown) = model.record_of("user_led").unwrap();
    let (whole, gaps) = model.record_whole("user_led");
    assert!(
        whole > 1500.0 && whole <= shown,
        "whole {whole} shown {shown}"
    );
    assert!(gaps.is_empty());
    let edges::Window::Edges { level, edges } = kept.window(0.0, 1000.0, 100).unwrap() else {
        panic!("the slow second is a few changes")
    };
    let mut want = lane_changes(0.0, 1000.0);
    want.retain(|c| c.0 > 0.0);
    assert_eq!(level, Some(1));
    assert_eq!(edges, want);
    let edges::Window::TooMany { count } = kept.window(0.0, whole, 100).unwrap() else {
        panic!("the fast second is kept change by change")
    };
    let want = lane_changes(0.0, whole).len() as u64;
    assert!(count + 2 >= want && count <= want, "{count} kept of {want}");
}

/// A bucket with no changes said (more than sim86 lists) is a hole in its
/// line's record, joined to the one before it.
#[test]
fn a_bucket_with_no_changes_is_a_hole_in_the_record() {
    let mut model = led_model();
    model.heard_lane(&["mcu.D13".to_string()]);
    for a in [0.0, 100.0] {
        model.heard_bucket(
            0.1,
            "mcu.D13",
            a,
            a + 100.0,
            30_000,
            15_000,
            0.5,
            0,
            0,
            None,
            None,
        );
    }
    model.heard_time(3.0, 300.0);
    model.tick(3.0);
    assert_eq!(model.record_whole("user_led").1, [(0.0, 200.0)]);
}

/// A lane line the clock gave up waiting for is sent how far it is known.
#[test]
fn a_lane_line_given_up_is_sent_how_far_it_is_known() {
    let mut model = led_model();
    model.heard_lane(&["mcu.D13".to_string()]);
    let mut rx = model.subscribe();
    let mut wall = 0.0;
    while wall < 6.0 {
        wall += 0.033;
        model.heard_time(wall, wall * 1000.0);
        model.tick(wall);
    }
    let ops = ops_of(&mut rx);
    let uptos: Vec<&Value> = ops.iter().filter(|o| o[0] == "upto").collect();
    assert_eq!(uptos.len(), 1, "{uptos:?}");
    assert_eq!(uptos[0][1], "user_led");
    assert_eq!(uptos[0][2], 0.0);
    assert_eq!(model.state()["lines"]["user_led"]["upto"], 0.0);
}

/// A net the producer is behind on is known only as far as it is heard,
/// and up to the shown time again once it is caught up.
#[test]
fn a_net_behind_is_sent_how_far_it_is_heard() {
    let mut model = led_model();
    let mut rx = model.subscribe();
    let mut wall = 0.0;
    let step = |model: &mut Model, wall: f64| {
        model.heard_time(wall, wall * 1000.0);
        model.tick(wall);
    };
    while wall < 2.0 {
        wall += 0.1;
        step(&mut model, wall);
    }
    let behind = BTreeMap::from([("mcu.D13".to_string(), 1000.0)]);
    while wall < 4.0 {
        wall += 0.1;
        model.heard_behind(&behind);
        step(&mut model, wall);
    }
    model.heard_behind(&BTreeMap::new());
    wall += 0.1;
    step(&mut model, wall);
    let ops = ops_of(&mut rx);
    let uptos: Vec<Value> = ops
        .iter()
        .filter(|o| o[0] == "upto")
        .map(|o| o[2].clone())
        .collect();
    assert_eq!(uptos, [json!(1000.0), Value::Null]);
}

/// A fast line's open bucket is not known until its summary is sent.
#[test]
fn a_fast_line_is_known_up_to_its_last_summary() {
    let mut model = led_model();
    let mut rx = model.subscribe();
    let mut wall = 0.0;
    let mut t = 0.0;
    while wall < 3.0 {
        wall += 0.05;
        while t < wall * 1000.0 {
            model.heard_edge(wall, "mcu.D13", t, 1, None, false);
            model.heard_edge(wall, "mcu.D13", t + 0.25, 0, None, false);
            t += 1.0;
        }
        model.heard_time(wall, wall * 1000.0);
        model.tick(wall);
        let state = model.state();
        let line = &state["lines"]["user_led"];
        let shown = state["clock"]["shown_ms"].as_f64().unwrap();
        let known = line["upto"].as_f64().unwrap_or(shown);
        let summed = line["summary"]["to_ms"].as_f64();
        if let Some(summed) = summed {
            assert!(
                (known - summed).abs() < 1e-6,
                "known {known} summed {summed}"
            );
        }
    }
    assert!(ops_of(&mut rx).iter().any(|o| o[0] == "upto"));
}

/// A stretch the producer skipped is sent on a line shown from its
/// changes, and kept for the record of every line.
#[test]
fn a_skipped_stretch_is_a_gap() {
    let mut model = led_model();
    let mut rx = model.subscribe();
    model.heard_gap("mcu.D13", 100.0, 400.0);
    model.heard_gap("mcu.D99", 100.0, 400.0);
    model.tick(0.1);
    let ops = ops_of(&mut rx);
    let gaps: Vec<&Value> = ops.iter().filter(|o| o[0] == "gap").collect();
    assert_eq!(gaps, [&json!(["gap", "user_led", 100.0, 400.0])]);
    assert_eq!(
        model.state()["lines"]["user_led"]["gaps"],
        json!([[100.0, 400.0]])
    );
    assert_eq!(model.record_whole("user_led").1, [(100.0, 400.0)]);

    let mut lane = led_model();
    lane.heard_lane(&["mcu.D13".to_string()]);
    let mut rx = lane.subscribe();
    lane.heard_gap("mcu.D13", 100.0, 400.0);
    // Never behind: its buckets are its record.
    lane.heard_behind(&BTreeMap::from([("mcu.D13".to_string(), 50.0)]));
    let mut wall = 0.0;
    let mut next = 0.0;
    while wall < 2.0 {
        wall += 0.033;
        lane.heard_time(wall, wall * 1000.0);
        while next + 100.0 <= wall * 1000.0 {
            lane_bucket(&mut lane, wall, next);
            next += 100.0;
        }
        lane.tick(wall);
    }
    assert!(lane.clock.shown() > 50.0);
    assert!(!ops_of(&mut rx).iter().any(|o| o[0] == "gap"));
    let (whole, gaps) = lane.record_whole("user_led");
    assert!(whole > 50.0 && whole <= lane.clock.shown(), "whole {whole}");
    assert_eq!(gaps, [(100.0, 400.0)]);
}
