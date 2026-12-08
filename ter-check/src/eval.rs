//! Judging a recording against a `check.yaml`.
//!
//! Every time in `check.yaml` is milliseconds after reset; every event is
//! microseconds after reset. Windows include both ends. A toggle, or an
//! edge, is one change of level: a 1 Hz blink toggles twice a second. A
//! pulse is a high pulse whose rise and fall both lie inside the window.
//! A period is the time from one rise to the next, both inside the
//! window, or with `rises: n` from one rise to the nth after it (a beat of
//! n flashes); the stretch from the window's start to the first rise, and
//! from the last rise to its end, may be no longer than the longest period
//! either, and the window must hold as many periods as it can at that
//! longest one: n times its length over max, less one, as where the first
//! rise falls moves one beat out.
//! A window that opens before a pin's first recorded level is judged from
//! that first level, as long as it comes before the window closes: a pin
//! is recorded once the program sets it up. An `edge_count` window counted
//! `from_first_rise` starts at the pin's first turn-on, which it counts as
//! a change; with no turn-on at all it fails.
//! Serial bytes a venue could only place within a span of time are judged
//! strictly: they count as `within` a limit only if the whole span is, and
//! as `after` a time only if the whole span is. A serial line is in a
//! window when the whole of it is; a line that crosses an end is in
//! neither. A serial line is the text up to its `\n`, judged without its
//! line end, so an empty line is the empty text. The duty cycle is the
//! time high over the window's length. A part's state field counts from
//! the value on as its window opens, and reads as [`state_value`] says.

use ter_telemetry::{EventKind, Kind, Level, Recording};

use crate::spec::{Bounds, Check, CheckFile, Measure, What, When, Window};
use crate::{BoardVerdict, CheckStatus, CheckVerdict, partial, words};

/// One verdict per check, in `check.yaml` order.
pub fn evaluate(file: &CheckFile, rec: &Recording) -> Vec<CheckVerdict> {
    verdicts(file, rec).into_iter().map(|(v, _)| v).collect()
}

/// One board's recording and its verdicts.
type BoardVerdicts = (String, Recording, Vec<(CheckVerdict, bool)>);

/// One verdict per check, each with whether it is still to be judged:
/// not judged in a recording cut short, before the check's time was over.
/// The times a run picked in the setup's `at_ms` ranges are read back from
/// the stimuli it applied. With boards, every check is judged on each
/// board, from that board's serial and pins, and the verdicts summed up.
pub(crate) fn verdicts(file: &CheckFile, rec: &Recording) -> Vec<(CheckVerdict, bool)> {
    let file = file.adopt(&rec.capture.stimuli);
    if file.boards.is_empty() {
        return one_board(&file, rec);
    }
    let per: Vec<BoardVerdicts> = file
        .boards
        .iter()
        .map(|b| {
            let r = board_recording(rec, b);
            let v = one_board(&file.for_board(b), &r);
            (b.clone(), r, v)
        })
        .collect();
    file.checks
        .iter()
        .enumerate()
        .map(|(i, check)| {
            let mut each: Vec<(String, CheckVerdict, bool)> = per
                .iter()
                .map(|(b, _, v)| (b.clone(), v[i].0.clone(), v[i].1))
                .collect();
            if let What::SerialSame { pattern, window } = &check.what {
                let values: Vec<Option<String>> = per
                    .iter()
                    .map(|(_, r, _)| first_group(r, pattern, *window).0.map(|(g, _)| g))
                    .collect();
                if values.iter().all(Option::is_some) && values.windows(2).any(|w| w[0] != w[1]) {
                    for (n, (_, v, _)) in each.iter_mut().enumerate() {
                        let others: Vec<String> = per
                            .iter()
                            .zip(&values)
                            .enumerate()
                            .filter(|(m, _)| *m != n)
                            .map(|(_, ((b, _, _), g))| {
                                format!("board {b} {}", g.as_deref().unwrap_or_default())
                            })
                            .collect();
                        let why = format!(", not the same as {}", others.join(", "));
                        v.status = CheckStatus::Fail;
                        v.observed.push_str(&why);
                        v.observed_raw.push_str(&why);
                        v.hint = check.hint.clone();
                    }
                }
            }
            let status = if each.iter().any(|e| e.1.status == CheckStatus::Fail) {
                CheckStatus::Fail
            } else if each
                .iter()
                .any(|e| e.1.status == CheckStatus::NotObservable)
            {
                CheckStatus::NotObservable
            } else {
                CheckStatus::Pass
            };
            let joined = |f: fn(&CheckVerdict) -> &str| {
                each.iter()
                    .map(|(b, v, _)| format!("Board {b}: {}", f(v)))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            let observed = joined(|v| &v.observed);
            let observed_raw = joined(|v| &v.observed_raw);
            let hint = each
                .iter()
                .find(|e| e.1.status == CheckStatus::Fail)
                .and_then(|e| e.1.hint.clone());
            let pending = each.iter().any(|e| e.2);
            let boards = each
                .iter()
                .map(|(b, v, _)| BoardVerdict {
                    board: b.clone(),
                    status: v.status,
                    observed: v.observed.clone(),
                })
                .collect();
            let first = each.remove(0).1;
            (
                CheckVerdict {
                    status,
                    observed,
                    expected_raw: expected(check),
                    observed_raw,
                    hint,
                    boards,
                    ..first
                },
                pending,
            )
        })
        .collect()
}

/// `rec` as board `board` alone shows it: its own serial only. Its pins
/// keep their board's name (`A.user_led`), as the board's checks do.
fn board_recording(rec: &Recording, board: &str) -> Recording {
    let mut r = rec.clone();
    r.events.retain(|e| match &e.kind {
        EventKind::Serial { board: b, .. } => b.as_deref() == Some(board),
        _ => true,
    });
    r
}

fn one_board(file: &CheckFile, rec: &Recording) -> Vec<(CheckVerdict, bool)> {
    let stimuli_differ = rec.capture.stimuli != file.stimuli();
    file.checks
        .iter()
        .map(|check| {
            let expected_raw = expected(check);
            let req = check.req.clone();
            let requirement = req
                .as_deref()
                .and_then(|r| file.requirement(r))
                .map(str::to_string);
            // Only a check the setup acts on is judged under it.
            let differ = stimuli_differ && file.needs(check).contains(&Kind::Stimulus);
            if let Some(why) = unseen(file, check, rec, differ) {
                return (
                    CheckVerdict {
                        id: check.id.clone(),
                        title: words::title(file, &check.id),
                        req,
                        requirement,
                        status: CheckStatus::NotObservable,
                        expected: words::expected(file, check),
                        observed: why.clone(),
                        expected_raw,
                        observed_raw: why,
                        hint: None,
                        boards: Vec::new(),
                    },
                    false,
                );
            }
            if let Some(s) = partial::special(file, check, rec) {
                let failed = s.status == CheckStatus::Fail;
                return (
                    CheckVerdict {
                        id: check.id.clone(),
                        title: words::title(file, &check.id),
                        req,
                        requirement,
                        status: s.status,
                        expected: s.expected.unwrap_or_else(|| words::expected(file, check)),
                        observed: s.observed,
                        expected_raw,
                        observed_raw: s.observed_raw,
                        hint: if failed { check.hint.clone() } else { None },
                        boards: Vec::new(),
                    },
                    s.pending,
                );
            }
            let (pass, observed_raw) = judge(check, rec);
            let (expected, observed) = words::said(file, check, rec);
            (
                CheckVerdict {
                    id: check.id.clone(),
                    title: words::title(file, &check.id),
                    req,
                    requirement,
                    status: if pass {
                        CheckStatus::Pass
                    } else {
                        CheckStatus::Fail
                    },
                    expected,
                    observed,
                    expected_raw,
                    observed_raw,
                    hint: if pass { None } else { check.hint.clone() },
                    boards: Vec::new(),
                },
                false,
            )
        })
        .collect()
}

/// Why `check` could not be seen in `rec`, if it could not.
pub fn unseen(
    file: &CheckFile,
    check: &Check,
    rec: &Recording,
    stimuli_differ: bool,
) -> Option<String> {
    let missing: Vec<String> = file
        .needs(check)
        .into_iter()
        .filter(|k| !rec.capture.provides.contains(k))
        .map(|k| k.to_string())
        .collect();
    if !missing.is_empty() {
        return Some(format!(
            "not seen on {}: it cannot see {}",
            rec.capture.venue,
            missing.join(" or ")
        ));
    }
    if let Some(pin) = check.pin()
        && !rec.capture.pins.iter().any(|p| p == pin)
    {
        return Some(format!(
            "not seen on {}: {pin} was not recorded",
            rec.capture.venue
        ));
    }
    if stimuli_differ {
        return Some("not seen: the run's stimuli are not this check.yaml's setup".into());
    }
    None
}

/// The expected half of the sentence in the check's own terms: what the
/// check asks for.
pub fn expected(check: &Check) -> String {
    match &check.what {
        What::SerialContains { text, when } => {
            format!("{text:?} on serial {}", when_text(*when))
        }
        What::Is { level, when, .. } => format!("{level} {}", when_text(*when)),
        What::TogglesPerS { bounds, window, .. } => format!(
            "{} toggles per second {}",
            bounds_text(bounds),
            window_text(*window)
        ),
        What::EdgeCount {
            bounds,
            window,
            from_first_rise,
            ..
        } => format!(
            "{} {} {}{}",
            bounds_text(bounds),
            if single(bounds) {
                "level change"
            } else {
                "level changes"
            },
            window_text(*window),
            if *from_first_rise {
                " after the first rise"
            } else {
                ""
            }
        ),
        What::PulseWidthMs { bounds, window, .. } => format!(
            "every high pulse {} ms wide {}",
            bounds_text(bounds),
            window_text(*window)
        ),
        What::OffTimeMs { bounds, window, .. } => format!(
            "every low stretch {} ms long {}",
            bounds_text(bounds),
            window_text(*window)
        ),
        What::PeriodMs {
            bounds,
            window,
            rises,
            ..
        } => format!(
            "every period from {} {} ms, at least {} {} {}",
            if *rises == 1 {
                "rise to rise".to_string()
            } else {
                format!("a rise to the {} rise after it", ordinal(*rises))
            },
            bounds_text(bounds),
            periods_wanted(bounds, *window, *rises),
            if periods_wanted(bounds, *window, *rises) == 1 {
                "period"
            } else {
                "periods"
            },
            window_text(*window)
        ),
        What::DutyPct { bounds, window, .. } => format!(
            "high {}% of the time {}",
            bounds_text(bounds),
            window_text(*window)
        ),
        What::SerialNumber {
            pattern,
            bounds,
            window,
        } => {
            let range = match (bounds.min, bounds.max) {
                (Some(lo), Some(hi)) if lo == hi => num(lo),
                (Some(lo), Some(hi)) => format!("{}..{}", num(lo), num(hi)),
                (Some(lo), None) => format!("at least {}", num(lo)),
                (None, Some(hi)) => format!("at most {}", num(hi)),
                (None, None) => "a number".into(),
            };
            match unit(pattern) {
                Some(unit) => format!("{range} {unit} {}", window_text(*window)),
                None => format!("{range} on serial {}", window_text(*window)),
            }
        }
        What::SerialCount {
            pattern,
            bounds,
            window,
        } => format!(
            "{} {} matching \"{pattern}\" {}",
            bounds_text(bounds),
            if single(bounds) { "line" } else { "lines" },
            window_text(*window)
        ),
        What::Display {
            part,
            rows,
            not,
            window,
            ..
        } => format!(
            "{part} shows {}{} {}",
            if *not { "anything but " } else { "" },
            rows.join("/"),
            window_text(*window)
        ),
        What::SerialSame { pattern, window } => format!(
            "the first group of {pattern:?} the same on every board {}",
            window_text(*window)
        ),
        What::TurnsOnMs { bounds, window, .. } => format!(
            "first high at {} ms, then high {}",
            bounds_text(bounds),
            window_text(*window)
        ),
        What::PartState {
            part,
            field,
            measure,
            window,
        } => {
            let b = measure.bounds();
            let ask = match measure {
                Measure::Values(_) => format!("every value {}", bounds_text(&b)),
                Measure::Distinct(_) => format!("{} different values", bounds_text(&b)),
                Measure::Spread(_) => format!("largest less smallest {}", bounds_text(&b)),
            };
            format!("{part} {field}: {ask} {}", window_text(*window))
        }
    }
}

/// The unit a `serial_number` pattern ends in, for the sentence: the plain
/// text after its last group (`'(\d+) mV'` is in mV).
pub(crate) fn unit(pattern: &str) -> Option<&str> {
    let tail = pattern.rsplit_once(')')?.1;
    let tail = tail.strip_suffix('$').unwrap_or(tail).trim();
    (!tail.is_empty()
        && tail
            .chars()
            .all(|c| c.is_alphanumeric() || c == ' ' || c == '%' || c == '\u{b0}'))
    .then_some(tail)
}

fn when_text(when: When) -> String {
    match when {
        When::Within(w) => format!("within {w} ms"),
        When::After(a) => format!("from {a} ms on"),
        When::Between(a, b) => format!("between {a} and {b} ms"),
    }
}

fn window_text(Window(a, b): Window) -> String {
    format!("between {a} and {b} ms")
}

fn bounds_text(b: &Bounds) -> String {
    match (b.min, b.max) {
        (Some(lo), Some(hi)) if lo == hi => format!("exactly {}", num(lo)),
        (Some(lo), Some(hi)) => format!("{} to {}", num(lo), num(hi)),
        (Some(lo), None) => format!("at least {}", num(lo)),
        (None, Some(hi)) => format!("at most {}", num(hi)),
        (None, None) => "any number of".into(),
    }
}

fn single(b: &Bounds) -> bool {
    matches!((b.min, b.max), (Some(1.0), Some(1.0)) | (None, Some(1.0)))
}

/// A number as a person writes it: `4`, `3.6`, `0.85`.
pub fn num(v: f64) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

/// "2nd", "3rd", "11th".
pub(crate) fn ordinal(n: usize) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

fn ms(t_us: u64) -> String {
    num(t_us as f64 / 1000.0)
}

pub(crate) const MS: u64 = 1_000;

pub(crate) fn judge(check: &Check, rec: &Recording) -> (bool, String) {
    let end_us = rec.capture.end_us;
    match &check.what {
        What::SerialContains { text, when } => serial(rec, text, *when),
        What::Is { pin, level, when } => level_check(&Pin::of(rec, pin), *level, *when, end_us),
        What::TogglesPerS {
            pin,
            bounds,
            window,
        } => {
            let edges = Pin::of(rec, pin).edges_in(*window);
            let seconds = (window.1 - window.0) as f64 / 1000.0;
            let rate = edges.len() as f64 / seconds;
            (
                bounds.contains(rate),
                format!(
                    "{} toggles per second ({} level {})",
                    num(rate),
                    edges.len(),
                    if edges.len() == 1 {
                        "change"
                    } else {
                        "changes"
                    }
                ),
            )
        }
        What::EdgeCount {
            pin,
            bounds,
            window,
            from_first_rise,
        } => {
            let Some((_, edges)) = counted(&Pin::of(rec, pin), *window, *from_first_rise) else {
                return (false, "no rise".into());
            };
            let observed = match edges.first() {
                None => "no level changes".to_string(),
                Some((t, _)) if edges.len() == 1 => format!("1 level change, at {} ms", ms(*t)),
                Some((t, _)) => {
                    format!("{} level changes, the first at {} ms", edges.len(), ms(*t))
                }
            };
            (bounds.contains(edges.len() as f64), observed)
        }
        What::PulseWidthMs {
            pin,
            bounds,
            window,
        } => {
            let pulses = Pin::of(rec, pin).high_pulses_in(*window);
            if pulses.is_empty() {
                return (false, "no complete high pulse in the window".into());
            }
            if let Some((t, w)) = pulses
                .iter()
                .find(|(_, w)| !bounds.contains(*w as f64 / 1000.0))
            {
                return (false, format!("a {} ms pulse at {} ms", ms(*w), ms(*t)));
            }
            let lo = pulses.iter().map(|p| p.1).min().expect("not empty");
            let hi = pulses.iter().map(|p| p.1).max().expect("not empty");
            let widths = if lo == hi {
                format!("{} ms", ms(lo))
            } else {
                format!("{} to {} ms", ms(lo), ms(hi))
            };
            let n = pulses.len();
            (
                true,
                format!("{n} {}, {widths}", if n == 1 { "pulse" } else { "pulses" }),
            )
        }
        What::OffTimeMs {
            pin,
            bounds,
            window,
        } => {
            let gaps = Pin::of(rec, pin).low_pulses_in(*window);
            if gaps.is_empty() {
                return (false, "no complete low stretch in the window".into());
            }
            if let Some((t, w)) = gaps
                .iter()
                .find(|(_, w)| !bounds.contains(*w as f64 / 1000.0))
            {
                return (
                    false,
                    format!("a {} ms low stretch at {} ms", ms(*w), ms(*t)),
                );
            }
            let lo = gaps.iter().map(|p| p.1).min().expect("not empty");
            let hi = gaps.iter().map(|p| p.1).max().expect("not empty");
            let lengths = if lo == hi {
                format!("{} ms", ms(lo))
            } else {
                format!("{} to {} ms", ms(lo), ms(hi))
            };
            let n = gaps.len();
            (
                true,
                format!(
                    "{n} low {}, {lengths}",
                    if n == 1 { "stretch" } else { "stretches" }
                ),
            )
        }
        What::PeriodMs {
            pin,
            bounds,
            window,
            rises,
        } => {
            let seen = periods(&Pin::of(rec, pin), bounds, *window, *rises);
            let n = seen.periods.len();
            let observed = match seen.found {
                Periods::NoChange => "no level changes".to_string(),
                Periods::NoRise => "no rise".to_string(),
                Periods::Few(t) if seen.rises.len() == 1 => format!("1 rise, at {} ms", ms(t)),
                Periods::Few(t) => {
                    format!("{} rises, the first at {} ms", seen.rises.len(), ms(t))
                }
                Periods::Outside { rise, period } => {
                    format!(
                        "a {} ms period from the rise at {} ms{}",
                        ms(period),
                        ms(rise),
                        if *rises == 1 {
                            String::new()
                        } else {
                            format!(" to the {} after it", ordinal(*rises))
                        }
                    )
                }
                Periods::LateStart(t) => {
                    format!("no rise from {} to {} ms", window.0, ms(t))
                }
                Periods::EarlyStop(t) => {
                    format!("no rise from {} to {} ms", ms(t), window.1)
                }
                Periods::TooFew => format!(
                    "{n} {}, at least {} wanted",
                    if n == 1 { "period" } else { "periods" },
                    periods_wanted(bounds, *window, *rises)
                ),
                Periods::Ok => {
                    let lo = seen.periods.iter().min().expect("at least one");
                    let hi = seen.periods.iter().max().expect("at least one");
                    let spread = if lo == hi {
                        format!("{} ms", ms(*lo))
                    } else {
                        format!("{} to {} ms", ms(*lo), ms(*hi))
                    };
                    format!(
                        "{n} {}, {spread}",
                        if n == 1 { "period" } else { "periods" }
                    )
                }
            };
            (seen.found == Periods::Ok, observed)
        }
        What::DutyPct {
            pin,
            bounds,
            window,
        } => match Pin::of(rec, pin).duty_pct(*window) {
            None => (false, "no level recorded".into()),
            Some(pct) => (
                bounds.contains(pct),
                format!("high {}% of the time", num(pct)),
            ),
        },
        What::SerialNumber {
            pattern,
            bounds,
            window,
        } => serial_number(rec, pattern, bounds, *window),
        What::SerialCount {
            pattern,
            bounds,
            window,
        } => {
            let (found, any) = readings(rec, pattern, *window);
            let observed = match &found[..] {
                [] if !any => "nothing on serial".to_string(),
                [] => "no matching line".to_string(),
                [(_, _, at)] => format!("1 matching line, at {} ms", ms(*at)),
                [(_, _, first), .., (_, _, last)] => format!(
                    "{} matching lines, the first at {} ms, the last at {} ms",
                    found.len(),
                    ms(*first),
                    ms(*last)
                ),
            };
            (bounds.contains(found.len() as f64), observed)
        }
        What::SerialSame { pattern, window } => match first_group(rec, pattern, *window) {
            (Some((g, at)), _) => (true, format!("{g} at {} ms", ms(at))),
            (None, false) => (false, "nothing on serial".into()),
            (None, true) => (false, "no matching line".into()),
        },
        What::TurnsOnMs {
            pin,
            bounds,
            window,
        } => {
            let p = Pin::of(rec, pin);
            match turns_on(&p, *window) {
                TurnOn::Never => (false, "never high".into()),
                TurnOn::At(t, None) => (
                    bounds.contains(t as f64 / MS as f64),
                    format!("high at {} ms to the end", ms(t)),
                ),
                TurnOn::At(t, Some(off)) => (
                    false,
                    format!("high at {} ms, low again at {} ms", ms(t), ms(off)),
                ),
            }
        }
        What::Display {
            part,
            rows,
            not,
            window,
            ..
        } => match shown(rec, part, *window)
            .iter()
            .find(|(_, r)| (*r == rows) != *not)
        {
            Some((t, r)) => (true, format!("shown at {} ms: {}", ms(*t), r.join("/"))),
            None => match shown(rec, part, *window).first() {
                None => (false, "nothing shown".into()),
                Some((t, r)) => (false, format!("shown at {} ms: {}", ms(*t), r.join("/"))),
            },
        },
        What::PartState {
            part,
            field,
            measure,
            window,
        } => {
            let seen = state_values(rec, part, field, *window);
            let Some(spread) = Spread::of(&seen) else {
                let observed = if seen.is_empty() {
                    "nothing recorded"
                } else {
                    "no value: nothing lit"
                };
                return (false, observed.into());
            };
            let b = measure.bounds();
            match measure {
                Measure::Values(_) => match outside(&seen, &b) {
                    Some((t, v)) => (false, format!("{} at {} ms", num(v), ms(t))),
                    None => (true, spread.text()),
                },
                Measure::Distinct(_) => (b.contains(spread.distinct as f64), spread.text()),
                Measure::Spread(_) => (b.contains(spread.hi - spread.lo), spread.text()),
            }
        }
    }
}

/// The number a part's state value reads as: a number as itself, `true`
/// and `false` as 1 and 0, a list of numbers or a text (a buffer in
/// base64, one byte a dot) as its largest number, the brightest dot. A
/// list or buffer with nothing above 0 (nothing lit), and any other
/// value, reads as none.
pub fn state_value(v: &serde_json::Value) -> Option<f64> {
    use base64::Engine;
    use serde_json::Value;
    let largest = |items: &mut dyn Iterator<Item = f64>| {
        items
            .fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.max(x))))
            .filter(|m| *m > 0.0)
    };
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Array(items) => largest(&mut items.iter().filter_map(Value::as_f64)),
        Value::String(text) => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(text.trim())
                .ok()?;
            largest(&mut bytes.into_iter().map(f64::from))
        }
        _ => None,
    }
}

/// The values field `field` of part `part` takes in the window, each from
/// when it is on in it (the one on as the window opens, at the window's
/// start), in µs; `None` where it reads as no value.
pub(crate) fn state_values(
    rec: &Recording,
    part: &str,
    field: &str,
    Window(a, b): Window,
) -> Vec<(u64, Option<f64>)> {
    let mut out: Vec<(u64, Option<f64>)> = Vec::new();
    for e in &rec.events {
        let EventKind::PartState {
            part: p,
            field: f,
            value,
        } = &e.kind
        else {
            continue;
        };
        if p != part || f != field || e.t_us > b * MS {
            continue;
        }
        if e.t_us <= a * MS {
            out.clear();
            out.push((a * MS, state_value(value)));
        } else {
            out.push((e.t_us, state_value(value)));
        }
    }
    out
}

/// The first value outside `bounds`, and when it came.
pub(crate) fn outside(seen: &[(u64, Option<f64>)], bounds: &Bounds) -> Option<(u64, f64)> {
    seen.iter()
        .find_map(|(t, v)| v.filter(|v| !bounds.contains(*v)).map(|v| (*t, v)))
}

/// The values a part state field took: the smallest, the largest and how
/// many different ones.
pub(crate) struct Spread {
    pub(crate) lo: f64,
    pub(crate) hi: f64,
    pub(crate) distinct: usize,
}

impl Spread {
    /// `None` when no value was seen.
    pub(crate) fn of(seen: &[(u64, Option<f64>)]) -> Option<Spread> {
        let mut values: Vec<f64> = seen.iter().filter_map(|(_, v)| *v).collect();
        values.sort_by(f64::total_cmp);
        values.dedup();
        Some(Spread {
            lo: *values.first()?,
            hi: *values.last()?,
            distinct: values.len(),
        })
    }

    fn text(&self) -> String {
        if self.distinct == 1 {
            format!("1 value: {}", num(self.lo))
        } else {
            format!(
                "{} different values, {} to {}",
                self.distinct,
                num(self.lo),
                num(self.hi)
            )
        }
    }
}

/// When a pin first turns on in a window, in µs, and when it turns off
/// again in it, if it does.
pub(crate) enum TurnOn {
    Never,
    At(u64, Option<u64>),
}

/// The pin's first time high in `window` (its start, when it is high as
/// the window opens), and its first time low after that.
pub(crate) fn turns_on(pin: &Pin, Window(a, b): Window) -> TurnOn {
    let (a, b) = (a * MS, b * MS);
    let on = match pin.level_from(a, b) {
        Some(Level::High) => Some(a),
        _ => pin
            .changes(a, b)
            .iter()
            .find(|(_, l)| *l == Level::High)
            .map(|(t, _)| *t),
    };
    match on {
        None => TurnOn::Never,
        Some(t) => TurnOn::At(
            t,
            pin.changes(t + 1, b)
                .iter()
                .find(|(_, l)| *l == Level::Low)
                .map(|(t, _)| *t),
        ),
    }
}

/// The first group of the first serial line in the window that `pattern`
/// matches, and when the match could have started; and whether serial
/// carried anything at all.
pub(crate) fn first_group(
    rec: &Recording,
    pattern: &str,
    window: Window,
) -> (Option<(String, u64)>, bool) {
    let re = regex::Regex::new(pattern).expect("checked when check.yaml was read");
    let (found, any) = readings(rec, pattern, window);
    let first = found.into_iter().find_map(|(text, _, at)| {
        let caps = re.captures(&text)?;
        Some((caps.get(1)?.as_str().to_string(), at))
    });
    (first, any)
}

/// The pictures display `part` shows in the window, each from when it is
/// on in it (the one on as the window opens, at the window's start), in µs.
pub(crate) fn shown<'a>(
    rec: &'a Recording,
    part: &str,
    Window(a, b): Window,
) -> Vec<(u64, &'a Vec<String>)> {
    let mut out: Vec<(u64, &Vec<String>)> = Vec::new();
    for e in &rec.events {
        let EventKind::Display { part: p, rows } = &e.kind else {
            continue;
        };
        if p != part || e.t_us > b * MS {
            continue;
        }
        if e.t_us <= a * MS {
            out.clear();
            out.push((a * MS, rows));
        } else {
            out.push((e.t_us, rows));
        }
    }
    out
}

/// The fewest periods a `period_ms` window must hold: as many beats as
/// fit at max, less the one that where the first rise falls can move out,
/// each beat `rises` rises long.
pub(crate) fn periods_wanted(bounds: &Bounds, Window(a, b): Window, rises: usize) -> usize {
    let max = bounds.max.expect("period_ms has a max");
    let fit = ((b - a) as f64 / max).floor() as usize;
    (fit.saturating_sub(1) * rises).max(1)
}

/// What a `period_ms` check found, the first failure in the order judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Periods {
    /// The pin never changed in the window.
    NoChange,
    /// It changed but never rose.
    NoRise,
    /// It rose no more than `rises` times, the first at this µs: no whole
    /// period.
    Few(u64),
    /// The period from the rise at `rise` to the next (or the `rises`th
    /// after it) is out of bounds.
    Outside {
        rise: u64,
        period: u64,
    },
    /// No rise from the window's start to this one, longer than max.
    LateStart(u64),
    /// No rise from this one to the window's end, longer than max.
    EarlyStop(u64),
    /// Fewer periods than [`periods_wanted`].
    TooFew,
    Ok,
}

/// A `period_ms` check's look at a pin: its rises and periods inside the
/// window, in µs, and what they come to.
pub(crate) struct PeriodSeen {
    pub(crate) rises: Vec<u64>,
    pub(crate) periods: Vec<u64>,
    pub(crate) found: Periods,
}

pub(crate) fn periods(pin: &Pin, bounds: &Bounds, window: Window, k: usize) -> PeriodSeen {
    let edges = pin.edges_in(window);
    let rises: Vec<u64> = edges
        .iter()
        .filter(|(_, l)| *l == Level::High)
        .map(|(t, _)| *t)
        .collect();
    let periods: Vec<u64> = rises.windows(k + 1).map(|w| w[k] - w[0]).collect();
    let max = bounds.max.expect("period_ms has a max");
    let longer = |us: u64| us as f64 / 1000.0 > max;
    let found = if edges.is_empty() {
        Periods::NoChange
    } else if rises.is_empty() {
        Periods::NoRise
    } else if rises.len() <= k {
        Periods::Few(rises[0])
    } else if let Some((rise, period)) = rises
        .iter()
        .zip(&periods)
        .find(|(_, p)| !bounds.contains(**p as f64 / 1000.0))
    {
        Periods::Outside {
            rise: *rise,
            period: *period,
        }
    } else if longer(rises[0] - window.0 * MS) {
        Periods::LateStart(rises[0])
    } else if longer(window.1 * MS - rises[rises.len() - 1]) {
        Periods::EarlyStop(rises[rises.len() - 1])
    } else if periods.len() < periods_wanted(bounds, window, k) {
        Periods::TooFew
    } else {
        Periods::Ok
    };
    PeriodSeen {
        rises,
        periods,
        found,
    }
}

/// The changes an `edge_count` counts, and the moment its window is
/// counted from, in µs: reset, or with `from_first_rise` the pin's first
/// turn-on, which counts as a change. `None` when it is counted from a
/// turn-on that never came.
pub(crate) fn counted(
    pin: &Pin,
    window: Window,
    from_first_rise: bool,
) -> Option<(u64, Vec<(u64, Level)>)> {
    if !from_first_rise {
        return Some((0, pin.edges_in(window)));
    }
    let r = pin.first_rise()?;
    let (a, b) = (r + window.0 * MS, r + window.1 * MS);
    let edges = pin
        .levels
        .iter()
        .filter(|(t, _)| *t >= r && *t >= a && *t <= b)
        .copied()
        .collect();
    Some((r, edges))
}

/// One pin's recorded levels, in time order.
pub(crate) struct Pin {
    pub(crate) levels: Vec<(u64, Level)>,
}

impl Pin {
    pub(crate) fn of(rec: &Recording, name: &str) -> Self {
        let mut levels: Vec<(u64, Level)> = Vec::new();
        for e in &rec.events {
            if let EventKind::PinEdge { name: n, level } = &e.kind
                && n == name
                && levels.last().is_none_or(|(_, l)| l != level)
            {
                levels.push((e.t_us, *level));
            }
        }
        Pin { levels }
    }

    /// The level at `t`, if one was recorded by then.
    pub(crate) fn at(&self, t: u64) -> Option<Level> {
        self.levels
            .iter()
            .take_while(|(at, _)| *at <= t)
            .last()
            .map(|(_, l)| *l)
    }

    /// The level the pin is judged to start `[a, b]` µs with: its level at
    /// `a`, or, for a window that opens before anything was recorded, the
    /// first recorded level if it comes by `b`.
    pub(crate) fn level_from(&self, a: u64, b: u64) -> Option<Level> {
        self.at(a).or_else(|| {
            self.levels
                .first()
                .filter(|(t, _)| *t <= b)
                .map(|(_, l)| *l)
        })
    }

    /// When the pin first turns on, in µs: its first high level, the first
    /// recorded one included.
    pub(crate) fn first_rise(&self) -> Option<u64> {
        self.levels
            .iter()
            .find(|(_, l)| *l == Level::High)
            .map(|(t, _)| *t)
    }

    /// Changes of level (not the first recorded level) in `[a, b]` µs.
    pub(crate) fn changes(&self, a: u64, b: u64) -> Vec<(u64, Level)> {
        self.levels
            .iter()
            .skip(1)
            .filter(|(t, _)| *t >= a && *t <= b)
            .copied()
            .collect()
    }

    pub(crate) fn edges_in(&self, Window(a, b): Window) -> Vec<(u64, Level)> {
        self.changes(a * MS, b * MS)
    }

    /// The share of `[a, b]` ms the pin is high, in percent, from its
    /// [`Pin::level_from`]; `None` when no level was recorded by the
    /// window's end.
    pub(crate) fn duty_pct(&self, Window(a, b): Window) -> Option<f64> {
        let (a, b) = (a * MS, b * MS);
        let mut level = self.level_from(a, b)?;
        let mut since = a;
        let mut high = 0;
        for (t, l) in self.changes(a + 1, b) {
            if level == Level::High {
                high += t - since;
            }
            level = l;
            since = t;
        }
        if level == Level::High {
            high += b - since;
        }
        Some(high as f64 * 100.0 / (b - a) as f64)
    }

    /// `(rise, width)` in µs of each high pulse inside the window.
    pub(crate) fn high_pulses_in(&self, window: Window) -> Vec<(u64, u64)> {
        self.pulses_in(window, Level::High)
    }

    /// `(fall, length)` in µs of each time low inside the window, from a
    /// turn-off to the turn-on after it.
    pub(crate) fn low_pulses_in(&self, window: Window) -> Vec<(u64, u64)> {
        self.pulses_in(window, Level::Low)
    }

    fn pulses_in(&self, Window(a, b): Window, level: Level) -> Vec<(u64, u64)> {
        let changes = self.changes(a * MS, b * MS);
        changes
            .windows(2)
            .filter_map(|w| match (w[0], w[1]) {
                ((from, l), (to, next)) if l == level && next != level => Some((from, to - from)),
                _ => None,
            })
            .collect()
    }
}

fn level_check(pin: &Pin, want: Level, when: When, end_us: u64) -> (bool, String) {
    let (a, b) = match when {
        When::Within(w) => {
            // Reached at some moment by `w`.
            let reached = pin
                .levels
                .iter()
                .find(|(t, l)| *l == want && *t <= w * MS)
                .map(|(t, _)| *t);
            return match (reached, pin.at(w * MS)) {
                (Some(t), _) => (true, format!("{want} at {} ms", ms(t))),
                (None, None) => (false, "no level recorded".into()),
                (None, Some(l)) => (false, format!("{l} for the whole window")),
            };
        }
        When::After(a) => (a * MS, end_us.max(a * MS)),
        When::Between(a, b) => (a * MS, b * MS),
    };
    let Some(start) = pin.level_from(a, b) else {
        return (false, "no level recorded".into());
    };
    let changes = pin.changes(a + 1, b);
    if start != want {
        return if changes.is_empty() {
            (false, format!("{start} for the whole window"))
        } else {
            (false, format!("{start} at {} ms", ms(a)))
        };
    }
    match changes.iter().find(|(_, l)| *l != want) {
        Some((t, l)) => (false, format!("{l} at {} ms", ms(*t))),
        None => (true, format!("{want} for the whole window")),
    }
}

/// Serial bytes, each with the span it was sent in.
pub(crate) struct Serial {
    pub(crate) bytes: Vec<u8>,
    /// Per byte: earliest and latest time it could have been sent.
    times: Vec<(u64, u64)>,
}

impl Serial {
    pub(crate) fn of(rec: &Recording) -> Self {
        let mut s = Serial {
            bytes: Vec::new(),
            times: Vec::new(),
        };
        for e in &rec.events {
            if let EventKind::Serial { text, span_us, .. } = &e.kind {
                // Judged as a terminal shows it: colour codes are not text.
                let text = ter_telemetry::strip_ansi(text);
                s.bytes.extend_from_slice(text.as_bytes());
                s.times
                    .extend(std::iter::repeat_n((e.t_us, e.t_us + span_us), text.len()));
            }
        }
        s
    }

    /// Each occurrence of `needle`: when its first byte could have started
    /// and when its last byte had certainly been sent.
    pub(crate) fn occurrences(&self, needle: &str) -> Vec<(u64, u64)> {
        let n = needle.as_bytes();
        if n.is_empty() || n.len() > self.bytes.len() {
            return Vec::new();
        }
        self.bytes
            .windows(n.len())
            .enumerate()
            .filter(|(_, w)| *w == n)
            .map(|(i, _)| (self.times[i].0, self.times[i + n.len() - 1].1))
            .collect()
    }
}

fn at_text(first: u64, last: u64) -> String {
    if first == last {
        format!("at {} ms", ms(first))
    } else {
        format!("between {} and {} ms", ms(first), ms(last))
    }
}

/// Judge the serial lines in the window that `pattern` matches: each is
/// taken as the matched text, the number its first group holds (none when
/// that is not a number) and when the match could have started.
/// A reading: the matched text, its number (none when the first group is
/// not a number) and when the match could have started.
pub(crate) type Reading = (String, Option<f64>, u64);

/// The serial lines in the window that `pattern` matches, as readings, and
/// whether serial carried anything at all.
pub(crate) fn readings(rec: &Recording, pattern: &str, window: Window) -> (Vec<Reading>, bool) {
    let serial = Serial::of(rec);
    let re = regex::Regex::new(pattern).expect("checked when check.yaml was read");
    let (a, b) = (window.0 * MS, window.1 * MS);
    let mut found: Vec<Reading> = Vec::new();
    let mut start = 0;
    while start < serial.bytes.len() {
        let end = serial.bytes[start..]
            .iter()
            .position(|c| *c == b'\n')
            .map_or(serial.bytes.len(), |p| start + p + 1);
        let (first, last) = (serial.times[start].0, serial.times[end - 1].1);
        if first >= a && last <= b {
            let line = String::from_utf8_lossy(&serial.bytes[start..end]);
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some(caps) = re.captures(line) {
                let whole = caps.get(0).expect("a match has group 0");
                let number = caps
                    .get(1)
                    .and_then(|g| g.as_str().trim().parse::<f64>().ok());
                // When the match's own first byte could have been sent.
                let at = serial.times[(start + whole.start()).min(end - 1)].0;
                found.push((whole.as_str().trim().to_string(), number, at));
            }
        }
        start = end;
    }
    (found, !serial.bytes.is_empty())
}

fn serial_number(
    rec: &Recording,
    pattern: &str,
    bounds: &Bounds,
    window: Window,
) -> (bool, String) {
    let (found, any) = readings(rec, pattern, window);
    if found.is_empty() {
        let observed = if !any {
            "nothing on serial"
        } else {
            "no matching line"
        };
        return (false, observed.into());
    }
    if let Some((text, number, at)) = found
        .iter()
        .find(|(_, n, _)| n.is_none_or(|n| !bounds.contains(n)))
    {
        let why = if number.is_none() {
            ", not a number"
        } else {
            ""
        };
        return (false, format!("{text} at {} ms{why}", ms(*at)));
    }
    if let [(text, _, at)] = &found[..] {
        return (true, format!("{text} at {} ms", ms(*at)));
    }
    let numbers = found.iter().filter_map(|f| f.1);
    let lo = numbers.clone().fold(f64::INFINITY, f64::min);
    let hi = numbers.fold(f64::NEG_INFINITY, f64::max);
    let unit = unit(pattern).map(|u| format!(" {u}")).unwrap_or_default();
    let values = if lo == hi {
        format!("all {}{unit}", num(lo))
    } else {
        format!("{} to {}{unit}", num(lo), num(hi))
    };
    (true, format!("{} matching lines, {values}", found.len()))
}

fn serial(rec: &Recording, text: &str, when: When) -> (bool, String) {
    let serial = Serial::of(rec);
    let found = serial.occurrences(text);
    let nothing = || {
        if serial.bytes.is_empty() {
            "nothing on serial".to_string()
        } else {
            "not printed".to_string()
        }
    };
    let pass = |(first, last): (u64, u64)| match when {
        When::Within(w) => last <= w * MS,
        When::After(a) => first >= a * MS,
        When::Between(a, b) => first >= a * MS && last <= b * MS,
    };
    if let Some(&hit) = found.iter().find(|o| pass(**o)) {
        return (true, format!("printed {}", at_text(hit.0, hit.1)));
    }
    let observed = match (when, found.first(), found.last()) {
        (_, None, _) => nothing(),
        (When::After(_), _, Some(last)) => format!("last printed {}", at_text(last.0, last.1)),
        (_, Some(first), _) => format!("first printed {}", at_text(first.0, first.1)),
    };
    (false, observed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ter_telemetry::{Capture, Event, Kind, Stimulus, StimulusKind};

    fn rec(events: Vec<Event>, end_ms: u64) -> Recording {
        Recording {
            capture: Capture {
                venue: "wokwi".into(),
                target: "xiao-esp32c3-nostd".into(),
                provides: [Kind::Serial, Kind::Pins, Kind::Reset].into(),
                pins: vec!["user_led".into(), "buzzer".into()],
                end_us: end_ms * MS,
                ..Capture::default()
            },
            events,
        }
    }

    fn check(yaml_assert: &str) -> CheckFile {
        CheckFile::parse(&format!("timeout_ms: 10000\nassert:\n{yaml_assert}")).unwrap()
    }

    fn led(t_ms: f64, level: Level) -> Event {
        Event::pin((t_ms * 1000.0) as u64, "user_led", level)
    }

    /// The LED starts low and toggles at each of `times` (ms).
    fn toggling(times: &[f64]) -> Vec<Event> {
        let mut events = vec![Event::reset(0), led(0.0, Level::Low)];
        let mut level = Level::Low;
        for &t in times {
            level = if level == Level::Low {
                Level::High
            } else {
                Level::Low
            };
            events.push(led(t, level));
        }
        events
    }

    fn one(file: &CheckFile, rec: &Recording) -> CheckVerdict {
        let mut v = evaluate(file, rec);
        assert_eq!(v.len(), 1);
        v.remove(0)
    }

    fn verdict(
        status: CheckStatus,
        expected: &str,
        observed: &str,
    ) -> (CheckStatus, String, String) {
        (status, expected.into(), observed.into())
    }

    fn got(v: CheckVerdict) -> (CheckStatus, String, String) {
        (v.status, v.expected_raw, v.observed_raw)
    }

    use CheckStatus::{Fail, NotObservable, Pass};

    #[test]
    fn is_between_holds_for_the_whole_window_with_its_ends_included() {
        let f =
            check("  - id: on\n    pin: user_led\n    is: high\n    between_ms: [1050, 1450]\n");
        // High from exactly 1050 to exactly 1450: passes, both ends included.
        let r = rec(toggling(&[1050.0, 1450.001]), 3000);
        assert_eq!(
            got(one(&f, &r)),
            verdict(
                Pass,
                "high between 1050 and 1450 ms",
                "high for the whole window"
            )
        );
        // Falls at 1450 exactly: the end is inside the window, so it fails.
        let r = rec(toggling(&[1050.0, 1450.0]), 3000);
        assert_eq!(
            got(one(&f, &r)),
            verdict(Fail, "high between 1050 and 1450 ms", "low at 1450 ms")
        );
        // Rises a microsecond late.
        let r = rec(toggling(&[1050.001]), 3000);
        assert_eq!(one(&f, &r).observed_raw, "low at 1050 ms");
        // Never rises: the its-flow sentence.
        let r = rec(toggling(&[]), 3000);
        assert_eq!(
            got(one(&f, &r)),
            verdict(
                Fail,
                "high between 1050 and 1450 ms",
                "low for the whole window"
            )
        );
    }

    #[test]
    fn is_after_holds_to_the_end_of_the_capture() {
        let f = check("  - id: off\n    pin: user_led\n    is: low\n    after_ms: 1600\n");
        let r = rec(toggling(&[1000.0, 1600.0]), 4000);
        assert_eq!(
            got(one(&f, &r)),
            verdict(Pass, "low from 1600 ms on", "low for the whole window")
        );
        let r = rec(toggling(&[1000.0, 1600.0, 3999.0]), 4000);
        assert_eq!(one(&f, &r).observed_raw, "high at 3999 ms");
        let r = rec(toggling(&[1000.0, 1600.0, 4000.5]), 4000);
        assert_eq!(
            one(&f, &r).status,
            Pass,
            "after the capture ended counts for nothing"
        );
    }

    #[test]
    fn is_within_needs_the_level_by_the_limit() {
        let f = check("  - id: up\n    pin: user_led\n    is: high\n    within_ms: 500\n");
        let r = rec(toggling(&[500.0]), 1000);
        assert_eq!(
            got(one(&f, &r)),
            verdict(Pass, "high within 500 ms", "high at 500 ms")
        );
        let r = rec(toggling(&[500.001]), 1000);
        assert_eq!(one(&f, &r).observed_raw, "low for the whole window");
        let r = rec(vec![Event::reset(0)], 1000);
        assert_eq!(one(&f, &r).observed_raw, "no level recorded");
    }

    #[test]
    fn toggles_per_s_counts_level_changes_over_the_window() {
        let f = check(
            "  - id: blink\n    pin: user_led\n    toggles_per_s: { min: 1.8, max: 2.2 }\n    window_ms: [600, 6600]\n",
        );
        // 1 Hz blink, toggling every 500 ms from 500: 12 changes in the
        // window [600, 6600] (1000 ... 6500).
        let times: Vec<f64> = (1..=14).map(|i| i as f64 * 500.0).collect();
        let r = rec(toggling(&times), 7000);
        assert_eq!(
            got(one(&f, &r)),
            verdict(
                Pass,
                "1.8 to 2.2 toggles per second between 600 and 6600 ms",
                "2 toggles per second (12 level changes)"
            )
        );
        // The lesson's slower blink: every 1000 ms.
        let times: Vec<f64> = (1..=7).map(|i| i as f64 * 1000.0).collect();
        let r = rec(toggling(&times), 7000);
        assert_eq!(
            got(one(&f, &r)),
            verdict(
                Fail,
                "1.8 to 2.2 toggles per second between 600 and 6600 ms",
                "1 toggles per second (6 level changes)"
            )
        );
    }

    #[test]
    fn toggle_windows_include_edges_on_their_boundaries() {
        let f = check(
            "  - id: w\n    pin: user_led\n    toggles_per_s: { min: 2 }\n    window_ms: [1000, 2000]\n",
        );
        let r = rec(toggling(&[999.999, 1000.0, 2000.0, 2000.001]), 3000);
        assert_eq!(
            one(&f, &r).observed_raw,
            "2 toggles per second (2 level changes)"
        );
    }

    #[test]
    fn edge_count_sentences() {
        let f = check(
            "  - id: once\n    pin: user_led\n    edge_count: { min: 1, max: 1 }\n    window_ms: [950, 1150]\n",
        );
        let r = rec(toggling(&[1000.0]), 3000);
        assert_eq!(
            got(one(&f, &r)),
            verdict(
                Pass,
                "exactly 1 level change between 950 and 1150 ms",
                "1 level change, at 1000 ms"
            )
        );
        let r = rec(toggling(&[1000.0, 1010.0, 1020.0]), 3000);
        assert_eq!(
            got(one(&f, &r)),
            verdict(
                Fail,
                "exactly 1 level change between 950 and 1150 ms",
                "3 level changes, the first at 1000 ms"
            )
        );
        let r = rec(toggling(&[]), 3000);
        assert_eq!(one(&f, &r).observed_raw, "no level changes");

        let at_most = check(
            "  - id: steady\n    pin: user_led\n    edge_count: { max: 2 }\n    window_ms: [600, 5000]\n",
        );
        assert_eq!(
            one(&at_most, &rec(toggling(&[]), 5000)).expected_raw,
            "at most 2 level changes between 600 and 5000 ms"
        );
    }

    #[test]
    fn the_first_recorded_level_is_not_an_edge() {
        let f = check(
            "  - id: none\n    pin: user_led\n    edge_count: { max: 0 }\n    window_ms: [0, 1000]\n",
        );
        let r = rec(
            vec![
                Event::reset(0),
                led(0.0, Level::High),
                led(0.0, Level::High),
            ],
            1000,
        );
        assert_eq!(one(&f, &r).status, Pass);
    }

    #[test]
    fn pulse_width_bounds_whole_high_pulses_inside_the_window() {
        let f = check(
            "  - id: width\n    pin: user_led\n    pulse_width_ms: { min: 80, max: 120 }\n    window_ms: [900, 2000]\n",
        );
        // A long pulse cut by the window start is ignored; two 100 ms flashes.
        let r = rec(
            toggling(&[500.0, 950.0, 1000.0, 1100.0, 1200.0, 1300.0]),
            2000,
        );
        assert_eq!(
            got(one(&f, &r)),
            verdict(
                Pass,
                "every high pulse 80 to 120 ms wide between 900 and 2000 ms",
                "2 pulses, 100 ms"
            )
        );
        let r = rec(toggling(&[1000.0, 1100.0, 1200.0, 1450.0]), 2000);
        assert_eq!(
            got(one(&f, &r)),
            verdict(
                Fail,
                "every high pulse 80 to 120 ms wide between 900 and 2000 ms",
                "a 250 ms pulse at 1200 ms"
            )
        );
        // A pulse still high at the window end is not complete.
        let r = rec(toggling(&[1000.0]), 2000);
        assert_eq!(
            one(&f, &r).observed_raw,
            "no complete high pulse in the window"
        );
    }

    #[test]
    fn sub_millisecond_pulses_keep_their_width() {
        let f = check(
            "  - id: servo\n    pin: user_led\n    pulse_width_ms: { max: 1.5 }\n    window_ms: [600, 800]\n",
        );
        let r = rec(toggling(&[620.0, 621.2, 640.0, 641.6]), 1000);
        assert_eq!(
            got(one(&f, &r)),
            verdict(
                Fail,
                "every high pulse at most 1.5 ms wide between 600 and 800 ms",
                "a 1.6 ms pulse at 640 ms"
            )
        );
    }

    fn serial_rec(chunks: &[(u64, &str, u64)]) -> Recording {
        let mut events = vec![Event::reset(0)];
        for (t_ms, text, span_ms) in chunks {
            events.push(Event {
                t_us: t_ms * MS,
                kind: EventKind::Serial {
                    text: text.to_string(),
                    span_us: span_ms * MS,
                    board: None,
                },
            });
        }
        rec(events, 5000)
    }

    #[test]
    fn serial_contains_within_after_and_between() {
        let r = serial_rec(&[
            (400, "boot\nReadi", 0),
            (450, "ng: 5\n", 50),
            (3100, "Reading: 6\n", 50),
        ]);
        let within = check("  - id: a\n    serial_contains: \"Reading: \"\n    within_ms: 500\n");
        assert_eq!(
            got(one(&within, &r)),
            verdict(
                Pass,
                "\"Reading: \" on serial within 500 ms",
                "printed between 400 and 500 ms"
            )
        );
        let tight = check("  - id: a\n    serial_contains: \"Reading: \"\n    within_ms: 480\n");
        assert_eq!(
            got(one(&tight, &r)),
            verdict(
                Fail,
                "\"Reading: \" on serial within 480 ms",
                "first printed between 400 and 500 ms"
            ),
            "a span that ends past the limit is not within it"
        );
        let after = check("  - id: a\n    serial_contains: \"Reading: \"\n    after_ms: 3000\n");
        assert_eq!(
            got(one(&after, &r)),
            verdict(
                Pass,
                "\"Reading: \" on serial from 3000 ms on",
                "printed between 3100 and 3150 ms"
            )
        );
        let late = check("  - id: a\n    serial_contains: \"Reading: \"\n    after_ms: 3120\n");
        assert_eq!(
            one(&late, &r).observed_raw,
            "last printed between 3100 and 3150 ms",
            "a span that starts before the time is not after it"
        );
        let between =
            check("  - id: a\n    serial_contains: \"ng: 6\"\n    between_ms: [3000, 3200]\n");
        assert_eq!(one(&between, &r).status, Pass);
        let coloured = serial_rec(&[(400, "\u{1b}[32mINFO - Hello world!\u{1b}[0m\n", 50)]);
        let line =
            check("  - id: a\n    serial_contains: \"Hello world!\\n\"\n    within_ms: 500\n");
        assert_eq!(
            one(&line, &coloured).status,
            Pass,
            "colour codes are not text"
        );
        let never = check("  - id: a\n    serial_contains: \"panic\"\n    within_ms: 5000\n");
        assert_eq!(one(&never, &r).observed_raw, "not printed");
        assert_eq!(
            one(&never, &serial_rec(&[])).observed_raw,
            "nothing on serial"
        );
    }

    #[test]
    fn a_check_the_venue_cannot_see_is_not_observable_and_named() {
        let f = check("  - id: on\n    pin: user_led\n    is: high\n    after_ms: 0\n");
        let mut r = rec(toggling(&[]), 1000);
        r.capture.venue = "local".into();
        r.capture.provides = [Kind::Serial, Kind::Reset].into();
        r.capture.pins.clear();
        assert_eq!(
            got(one(&f, &r)),
            verdict(
                NotObservable,
                "high from 0 ms on",
                "not seen on local: it cannot see pins"
            )
        );

        let buzzer =
            check("  - id: tone\n    pin: ldr\n    edge_count: {min: 1}\n    window_ms: [0, 1]\n");
        assert_eq!(
            one(&buzzer, &rec(vec![], 1000)).observed_raw,
            "not seen on wokwi: ldr was not recorded"
        );
    }

    #[test]
    fn a_setup_the_venue_cannot_drive_or_did_not_apply_is_not_observable() {
        let f = CheckFile::parse(
            "timeout_ms: 4000\nsetup:\n  - press: user_button\n    at_ms: 1000\n    hold_ms: 500\nassert:\n  - id: on\n    pin: user_led\n    is: high\n    after_ms: 1100\n",
        )
        .unwrap();
        let mut r = rec(toggling(&[1050.0]), 4000);
        assert_eq!(
            one(&f, &r).observed_raw,
            "not seen on wokwi: it cannot see stimulus"
        );
        r.capture.provides.insert(Kind::Stimulus);
        r.capture.stimuli = vec![Stimulus {
            at_ms: 1000,
            kind: StimulusKind::Press {
                name: "user_button".into(),
            },
        }];
        assert_eq!(one(&f, &r).status, NotObservable, "the release is missing");
        r.capture.stimuli = f.stimuli();
        assert_eq!(one(&f, &r).status, Pass);
    }

    #[test]
    fn numbers_read_naturally() {
        assert_eq!(num(4.0), "4");
        assert_eq!(num(3.6), "3.6");
        assert_eq!(num(0.8), "0.8");
        assert_eq!(num(1200.0), "1200");
        assert_eq!(num(1.2346), "1.235");
    }

    fn number_check(bounds: &str, window: &str) -> CheckFile {
        check(&format!(
            "  - id: reads\n    serial_number: '(\\d+) mV'\n{bounds}    window_ms: {window}\n"
        ))
    }

    #[test]
    fn serial_number_needs_a_line_in_the_window_and_every_one_in_bounds() {
        let r = serial_rec(&[
            (100, "boot\n", 0),
            (1000, "Reading: 120 mV\n", 0),
            (1500, "Reading: 3100 mV\n", 0),
            (2000, "Reading: 3200 mV\n", 0),
        ]);
        let high = number_check("    min: 2900\n    max: 3300\n", "[1500, 2000]");
        assert_eq!(
            got(one(&high, &r)),
            verdict(
                Pass,
                "2900..3300 mV between 1500 and 2000 ms",
                "2 matching lines, 3100 to 3200 mV"
            )
        );
        let from_start = number_check("    min: 2900\n    max: 3300\n", "[1000, 2000]");
        assert_eq!(
            got(one(&from_start, &r)),
            verdict(
                Fail,
                "2900..3300 mV between 1000 and 2000 ms",
                "120 mV at 1000 ms"
            )
        );
        let low = number_check("    max: 300\n", "[0, 1499]");
        assert_eq!(
            got(one(&low, &r)),
            verdict(
                Pass,
                "at most 300 mV between 0 and 1499 ms",
                "120 mV at 1000 ms"
            )
        );
        let at_least = number_check("    min: 3150\n", "[1600, 2000]");
        assert_eq!(
            got(one(&at_least, &r)),
            verdict(
                Pass,
                "at least 3150 mV between 1600 and 2000 ms",
                "3200 mV at 2000 ms"
            )
        );
        let steady = serial_rec(&[(1000, "Reading: 33 mV\n", 0), (1100, "Reading: 33 mV\n", 0)]);
        assert_eq!(
            one(&low, &steady).observed_raw,
            "2 matching lines, all 33 mV"
        );
        let exact = number_check("    min: 120\n    max: 120\n", "[900, 1100]");
        assert_eq!(
            one(&exact, &r).expected_raw,
            "120 mV between 900 and 1100 ms"
        );
        assert_eq!(one(&exact, &r).status, Pass);
    }

    #[test]
    fn serial_number_with_no_line_says_so() {
        let f = number_check("    min: 1\n", "[0, 5000]");
        assert_eq!(
            got(one(&f, &serial_rec(&[]))),
            verdict(
                Fail,
                "at least 1 mV between 0 and 5000 ms",
                "nothing on serial"
            )
        );
        let r = serial_rec(&[(100, "boot\n", 0), (6000, "Reading: 5 mV\n", 0)]);
        assert_eq!(one(&f, &r).observed_raw, "no matching line");
        // A line outside the window is not judged, in or out of bounds.
        let late = number_check("    max: 1\n", "[0, 5000]");
        assert_eq!(one(&late, &r).observed_raw, "no matching line");
    }

    #[test]
    fn serial_number_windows_include_their_ends_and_lines_must_lie_inside() {
        // The line is sent from 1000 to 1010 ms.
        let r = serial_rec(&[(1000, "Reading: 50 mV\n", 10)]);
        let both_ends = number_check("    max: 100\n", "[1000, 1010]");
        assert_eq!(one(&both_ends, &r).status, Pass);
        let starts_too_soon = number_check("    max: 100\n", "[1001, 2000]");
        assert_eq!(one(&starts_too_soon, &r).observed_raw, "no matching line");
        let ends_too_late = number_check("    max: 100\n", "[0, 1009]");
        assert_eq!(one(&ends_too_late, &r).observed_raw, "no matching line");

        // A line split over two writes is one line, judged from its first byte.
        let split = serial_rec(&[(1000, "Reading: 3", 0), (1020, "30 mV\n", 0)]);
        let f = number_check("    min: 2900\n", "[1000, 1020]");
        assert_eq!(
            got(one(&f, &split)),
            verdict(
                Fail,
                "at least 2900 mV between 1000 and 1020 ms",
                "330 mV at 1000 ms"
            )
        );
        // A line still open at the end of the run counts once inside.
        let open = serial_rec(&[(1000, "Reading: 3000 mV", 0)]);
        assert_eq!(one(&f, &open).status, Pass);
    }

    #[test]
    fn serial_count_counts_the_matching_lines_wholly_in_the_window() {
        let f = |bounds: &str| {
            check(&format!(
                "  - id: rate\n    serial_count: '^Pressure *= *-?\\d+ Pa'\n    count: {bounds}\n    window_ms: [500, 3500]\n"
            ))
        };
        // A reading a second; the 3.49 s one ends after the window does.
        let r = serial_rec(&[
            (10, "Pressure = 101325 Pa\r\n", 1),
            (1020, "Pressure = 101326 Pa\r\n", 1),
            (1500, "Temperature = 21 C\r\n", 1),
            (2030, "Pressure = -5 Pa\r\n", 1),
            (3040, "Pressure = 101327 Pa\r\n", 1),
            (3499, "Pressure = 101328 Pa\r\n", 2),
        ]);
        assert_eq!(
            got(one(&f("{ min: 3, max: 3 }"), &r)),
            verdict(
                Pass,
                "exactly 3 lines matching \"^Pressure *= *-?\\d+ Pa\" between 500 and 3500 ms",
                "3 matching lines, the first at 1020 ms, the last at 3040 ms"
            )
        );
        assert_eq!(one(&f("{ min: 4 }"), &r).status, Fail);
        assert_eq!(one(&f("{ max: 2 }"), &r).status, Fail);
        assert_eq!(one(&f("{ min: 2, max: 4 }"), &r).status, Pass);
        // No pause: many more than the bounds allow.
        let fast: Vec<(u64, String, u64)> = (0..300)
            .map(|i| (i * 10, format!("Pressure = {i} Pa\r\n"), 1))
            .collect();
        let fast: Vec<(u64, &str, u64)> =
            fast.iter().map(|(t, s, d)| (*t, s.as_str(), *d)).collect();
        assert_eq!(
            got(one(&f("{ min: 3, max: 3 }"), &serial_rec(&fast))),
            verdict(
                Fail,
                "exactly 3 lines matching \"^Pressure *= *-?\\d+ Pa\" between 500 and 3500 ms",
                "250 matching lines, the first at 500 ms, the last at 2990 ms"
            )
        );
        // Once and stopped.
        let once = serial_rec(&[(10, "Pressure = 101325 Pa\r\n", 1)]);
        assert_eq!(
            one(&f("{ min: 3, max: 3 }"), &once).observed_raw,
            "no matching line"
        );
        assert_eq!(
            one(&f("{ min: 3, max: 3 }"), &serial_rec(&[])).observed_raw,
            "nothing on serial"
        );
        let single = serial_rec(&[(1000, "Pressure = 1 Pa\n", 1)]);
        assert_eq!(
            got(one(&f("{ min: 1, max: 1 }"), &single)),
            verdict(
                Pass,
                "exactly 1 line matching \"^Pressure *= *-?\\d+ Pa\" between 500 and 3500 ms",
                "1 matching line, at 1000 ms"
            )
        );
    }

    #[test]
    fn serial_count_sees_a_blank_line_with_or_without_its_carriage_return() {
        let f = check(
            "  - id: gap\n    serial_count: '^$'\n    count: { min: 1, max: 1 }\n    window_ms: [0, 4300]\n",
        );
        let round = |blank: &str| {
            serial_rec(&[
                (10, "Pressure = 1 Pa\r\n", 1),
                (1020, "Pressure = 2 Pa\r\n", 1),
                (4070, blank, 1),
                (4090, "Pressure = 3 Pa\r\n", 1),
            ])
        };
        assert_eq!(
            got(one(&f, &round("\r\n"))),
            verdict(
                Pass,
                "exactly 1 line matching \"^$\" between 0 and 4300 ms",
                "1 matching line, at 4070 ms"
            )
        );
        assert_eq!(one(&f, &round("\n")).status, Pass);
        // Split across chunks, as a venue may hand it over.
        let split = serial_rec(&[
            (10, "Pressure = 1 Pa\r\n\r", 1),
            (11, "\nPressure", 1),
            (12, " = 2 Pa\r\n", 1),
        ]);
        assert_eq!(one(&f, &split).observed_raw, "1 matching line, at 10 ms");
        // No blank line, or one after every reading.
        assert_eq!(
            one(&f, &round("Pressure = 9 Pa\r\n")).observed_raw,
            "no matching line"
        );
        let every = serial_rec(&[
            (10, "Pressure = 1 Pa\r\n\r\n", 1),
            (1020, "Pressure = 2 Pa\r\n\r\n", 1),
        ]);
        assert_eq!(one(&f, &every).status, Fail);
        // A line with text is not blank, spaces included.
        assert_eq!(one(&f, &round(" \r\n")).status, Fail);
    }

    #[test]
    fn serial_number_that_is_not_a_number_fails() {
        let f = check(
            "  - id: reads\n    serial_number: 'Reading: (\\S+)'\n    min: 0\n    window_ms: [0, 5000]\n",
        );
        let r = serial_rec(&[(100, "Reading: ???\n", 0)]);
        assert_eq!(
            got(one(&f, &r)),
            verdict(
                Fail,
                "at least 0 on serial between 0 and 5000 ms",
                "Reading: ??? at 100 ms, not a number"
            )
        );
        let decimal = serial_rec(&[(100, "Reading: 1.25\r\n", 0)]);
        assert_eq!(one(&f, &decimal).observed_raw, "Reading: 1.25 at 100 ms");
    }

    #[test]
    fn duty_pct_is_the_time_high_over_the_window() {
        let duty = |bounds: &str, window: &str| {
            check(&format!(
                "  - id: d\n    pin: user_led\n    duty_pct: {bounds}\n    window_ms: {window}\n"
            ))
        };
        // Low until 1000, high to 1750, low to 2000, high from 2000 on.
        let r = rec(toggling(&[1000.0, 1750.0, 2000.0]), 4000);
        let f = duty("{min: 70, max: 80}", "[1000, 2000]");
        assert_eq!(
            got(one(&f, &r)),
            verdict(
                Pass,
                "high 70 to 80% of the time between 1000 and 2000 ms",
                "high 75% of the time"
            )
        );
        // The level before the window holds at its start.
        assert_eq!(
            one(&duty("{min: 100}", "[2000, 4000]"), &r).observed_raw,
            "high 100% of the time"
        );
        assert_eq!(
            got(one(&duty("{min: 1}", "[0, 999]"), &r)),
            verdict(
                Fail,
                "high at least 1% of the time between 0 and 999 ms",
                "high 0% of the time"
            )
        );
        assert_eq!(
            one(&duty("{min: 50}", "[500, 1500]"), &r).observed_raw,
            "high 50% of the time"
        );
        let nothing = rec(vec![Event::reset(0)], 4000);
        assert_eq!(
            got(one(&f, &nothing)),
            verdict(
                Fail,
                "high 70 to 80% of the time between 1000 and 2000 ms",
                "no level recorded"
            )
        );
    }

    /// A board cannot set an input: the checks that end before the first
    /// `set` are judged on it, the rest are not, which is a partial pass.
    #[test]
    fn a_board_judges_only_the_checks_before_the_first_set() {
        let f = CheckFile::parse(
            "timeout_ms: 5000\nrequirements:\n  R1: \"It prints the reading.\"\n  R2: \"The dial moves it.\"\nsetup:\n  - set: pot\n    value: 0.5\n    at_ms: 0\n  - set: pot\n    value: 1.0\n    at_ms: 3000\nassert:\n  - id: banner\n    req: R1\n    serial_contains: \"mV\"\n    within_ms: 2000\n  - id: reads-high\n    req: R2\n    serial_number: '(\\d+) mV'\n    min: 2900\n    window_ms: [3500, 5000]\n",
        )
        .unwrap();
        let mut r = serial_rec(&[
            (500, "Reading: 1650 mV\n", 0),
            (3600, "Reading: 1650 mV\n", 0),
        ]);
        r.capture.venue = "local".into();
        r.capture.provides = [Kind::Serial, Kind::Reset].into();
        r.capture.pins.clear();
        // A set at 0 is the start value, which a board has no say in either.
        let v = evaluate(&f, &r);
        assert_eq!(v[0].status, NotObservable);
        assert_eq!(v[1].status, NotObservable);

        let f = CheckFile::parse(&f_without_start_set()).unwrap();
        let v = evaluate(&f, &r);
        assert_eq!(v[0].status, Pass);
        assert_eq!(v[0].req.as_deref(), Some("R1"));
        assert_eq!(v[0].requirement.as_deref(), Some("It prints the reading."));
        assert_eq!(
            (v[1].status, v[1].observed_raw.as_str()),
            (NotObservable, "not seen on local: it cannot see stimulus")
        );

        // In the simulator, with the set applied, the late check is judged.
        r.capture.venue = "sim86".into();
        r.capture.provides.insert(Kind::Stimulus);
        r.capture.stimuli = f.stimuli();
        let v = evaluate(&f, &r);
        assert_eq!(
            (v[1].status, v[1].observed_raw.as_str()),
            (Fail, "1650 mV at 3600 ms")
        );
    }

    fn f_without_start_set() -> String {
        "timeout_ms: 5000\nrequirements:\n  R1: \"It prints the reading.\"\n  R2: \"The dial moves it.\"\nsetup:\n  - set: pot\n    value: 1.0\n    at_ms: 3000\nassert:\n  - id: banner\n    req: R1\n    serial_contains: \"mV\"\n    within_ms: 2000\n  - id: reads-high\n    req: R2\n    serial_number: '(\\d+) mV'\n    min: 2900\n    window_ms: [3500, 5000]\n".into()
    }

    const CHECKER: [&str; 8] = [
        "10101010", "01010101", "10101010", "01010101", "10101010", "01010101", "10101010",
        "01010101",
    ];

    fn picture(t_ms: u64, rows: &[&str]) -> Event {
        Event {
            t_us: t_ms * MS,
            kind: EventKind::Display {
                part: "u1".into(),
                rows: rows.iter().map(|r| r.to_string()).collect(),
            },
        }
    }

    fn inverted() -> Vec<String> {
        CHECKER
            .iter()
            .map(|r| {
                r.chars()
                    .map(|c| if c == '1' { '0' } else { '1' })
                    .collect()
            })
            .collect()
    }

    const DISPLAY_CHECKS: &str = r#"timeout_ms: 2300
labels:
  u1: the matrix
assert:
  - id: shows-checkerboard
    display: u1
    rows: ["10101010", "01010101", "10101010", "01010101", "10101010", "01010101", "10101010", "01010101"]
    window_ms: [300, 700]
  - id: then-inverted
    display: u1
    inverted_of: shows-checkerboard
    window_ms: [800, 1200]
  - id: changes
    display: u1
    not: shows-checkerboard
    window_ms: [800, 1200]
"#;

    fn display_rec(events: Vec<Event>) -> Recording {
        let mut r = rec(events, 2300);
        r.capture.venue = "sim86".into();
        r.capture.provides.insert(Kind::Display);
        r
    }

    #[test]
    fn a_display_check_finds_its_picture_in_the_window() {
        let file = CheckFile::parse(DISPLAY_CHECKS).unwrap();
        let inv = inverted();
        let inv: Vec<&str> = inv.iter().map(String::as_str).collect();
        // The checkerboard from 5 ms, its inverse from 510 ms, and back.
        let good = display_rec(vec![
            Event::reset(0),
            picture(5, &CHECKER),
            picture(510, &inv),
            picture(1010, &CHECKER),
        ]);
        let v = evaluate(&file, &good);
        assert_eq!(v[0].status, Pass, "{:?}", v[0]);
        assert_eq!(
            v[0].observed_raw,
            format!("shown at 300 ms: {}", CHECKER.join("/"))
        );
        assert_eq!(v[0].observed, "the matrix showed it at 0.3 s");
        assert_eq!(v[1].status, Pass, "{:?}", v[1]);
        assert_eq!(v[1].observed, "the matrix showed it at 0.8 s");
        assert_eq!(v[2].status, Pass);
        assert_eq!(
            v[1].expected,
            "the matrix shows the picture of \"Shows checkerboard\" with every pixel flipped, from 0.8 to 1.2 s after reset"
        );

        // A program that never inverts.
        let stuck = display_rec(vec![Event::reset(0), picture(5, &CHECKER)]);
        let v = evaluate(&file, &stuck);
        assert_eq!(v[0].status, Pass);
        assert_eq!(v[1].status, Fail);
        assert_eq!(
            v[1].observed,
            format!("the matrix showed {} at 0.8 s", CHECKER.join("/"))
        );
        assert_eq!(v[2].status, Fail);
        assert_eq!(v[2].observed, "the matrix kept showing that picture");

        // Nothing on the matrix at all.
        let dark = display_rec(vec![Event::reset(0)]);
        let v = evaluate(&file, &dark);
        assert!(v.iter().all(|v| v.status == Fail));
        assert_eq!(v[0].observed_raw, "nothing shown");
        assert_eq!(v[0].observed, "the matrix showed nothing");

        // A venue that cannot see a display does not judge it.
        let mut wokwi = display_rec(vec![Event::reset(0), picture(5, &CHECKER)]);
        wokwi.capture.provides.remove(&Kind::Display);
        assert!(
            evaluate(&file, &wokwi)
                .iter()
                .all(|v| v.status == NotObservable)
        );
    }

    const FADE_CHECKS: &str = r#"timeout_ms: 3200
labels:
  u1: the matrix
  u1.display_buffer: "the matrix's brightness"
assert:
  - id: r2-brightness-fades
    part_state: u1
    field: display_buffer
    distinct: { min: 16 }
    window_ms: [0, 3200]
  - id: dots-in-range
    part_state: u1
    field: display_buffer
    values: { min: 8, max: 247 }
    window_ms: [100, 3200]
  - id: swings
    part_state: u1
    field: chips.0.intensity
    spread: { min: 15 }
    window_ms: [0, 3200]
"#;

    /// The matrix with its diagonal lit at MAX7219 intensity `n`, as
    /// sim86 says it: a dot's level is (2n+1)/32 of 255, one byte a dot.
    fn lit(t_ms: u64, n: u8) -> Vec<Event> {
        use base64::Engine;
        let level = (((2 * u32::from(n) + 1) * 255 * 2 + 32) / 64) as u8;
        let mut buffer = [0u8; 64];
        for i in 0..8 {
            buffer[i * 8 + i] = level;
        }
        let at = |field: &str, value: serde_json::Value| Event {
            t_us: t_ms * MS,
            kind: EventKind::PartState {
                part: "u1".into(),
                field: field.into(),
                value,
            },
        };
        vec![
            at(
                "display_buffer",
                serde_json::json!(base64::engine::general_purpose::STANDARD.encode(buffer)),
            ),
            at("chips.0.intensity", serde_json::json!(n)),
        ]
    }

    /// Dots at level 5, dimmer than any MAX7219 intensity, as a list.
    fn dim(t_ms: u64) -> Event {
        Event {
            t_us: t_ms * MS,
            kind: EventKind::PartState {
                part: "u1".into(),
                field: "display_buffer".into(),
                value: serde_json::json!([0, 5]),
            },
        }
    }

    fn state_rec(events: Vec<Event>) -> Recording {
        let mut r = rec(events, 3200);
        r.capture.venue = "sim86".into();
        r.capture.provides.insert(Kind::PartState);
        r
    }

    /// Intensity 0 up to 15 and back, one step every 100 ms.
    fn fade() -> Vec<Event> {
        let mut events = vec![Event::reset(0)];
        for (i, n) in (0..=15u8).chain((0..15).rev()).enumerate() {
            events.extend(lit(5 + 100 * i as u64, n));
        }
        events
    }

    #[test]
    fn a_state_value_is_a_number_or_the_largest_in_a_list_or_buffer() {
        use serde_json::json;
        assert_eq!(state_value(&json!(7)), Some(7.0));
        assert_eq!(state_value(&json!(true)), Some(1.0));
        assert_eq!(state_value(&json!([3, 9, 1])), Some(9.0));
        // "CAAY" is the bytes 8, 0, 24: the brightest dot is 24.
        assert_eq!(state_value(&json!("CAAY")), Some(24.0));
        // Nothing lit, or nothing to read, is no value.
        assert_eq!(state_value(&json!("AAAA")), None);
        assert_eq!(state_value(&json!([0, 0])), None);
        assert_eq!(state_value(&json!("not base64!")), None);
        assert_eq!(state_value(&json!({"a": 1})), None);
    }

    #[test]
    fn a_part_state_check_judges_the_values_in_its_window() {
        let file = CheckFile::parse(FADE_CHECKS).unwrap();
        let v = evaluate(&file, &state_rec(fade()));
        assert!(v.iter().all(|v| v.status == Pass), "{v:?}");
        assert_eq!(v[0].observed_raw, "16 different values, 8 to 247");
        assert_eq!(
            v[0].observed,
            "the matrix's brightness took 16 different values, from 8 to 247"
        );
        assert_eq!(
            v[0].expected,
            "the matrix's brightness takes at least 16 different values, in the first 3.2 s"
        );
        assert_eq!(v[0].title, "R2: brightness fades");
        assert_eq!(v[2].observed_raw, "16 different values, 0 to 15");

        // One brightness all run long: the fade is missing.
        let mut constant = vec![Event::reset(0)];
        constant.extend(lit(5, 0));
        let v = evaluate(&file, &state_rec(constant));
        assert_eq!(v[0].status, Fail);
        assert_eq!(v[0].observed_raw, "1 value: 8");
        assert_eq!(
            v[0].observed,
            "the matrix's brightness never changed: it stayed at 8"
        );
        assert_eq!(v[1].status, Pass);
        assert_eq!(v[2].status, Fail);
        assert_eq!(
            v[2].observed,
            "the matrix's chips.0.intensity never changed: it stayed at 0"
        );
        assert!(
            crate::hints::hint(&file, &file.checks[0], &v[0])
                .unwrap()
                .contains("Which writes in your program set it")
        );

        // Dots dimmer than the min: 5 from the window's start on.
        let v = evaluate(&file, &state_rec(vec![Event::reset(0), dim(5)]));
        assert_eq!(v[1].status, Fail);
        assert_eq!(v[1].observed_raw, "5 at 100 ms");
        assert_eq!(v[1].observed, "the matrix's brightness was 5 at 0.1 s");

        // A dark matrix has no brightness; a part never seen says so.
        let dark = state_rec(vec![
            Event::reset(0),
            Event {
                t_us: 5 * MS,
                kind: EventKind::PartState {
                    part: "u1".into(),
                    field: "display_buffer".into(),
                    value: serde_json::json!("AAAA"),
                },
            },
        ]);
        let v = evaluate(&file, &dark);
        assert_eq!(v[0].status, Fail);
        assert_eq!(v[0].observed_raw, "no value: nothing lit");
        assert_eq!(v[0].observed, "nothing on the matrix was lit");
        assert_eq!(
            v[2].observed,
            "the matrix's chips.0.intensity was never seen"
        );

        // A venue that cannot see a part's state does not judge it.
        let mut wokwi = state_rec(fade());
        wokwi.capture.provides.remove(&Kind::PartState);
        assert!(
            evaluate(&file, &wokwi)
                .iter()
                .all(|v| v.status == NotObservable)
        );
    }

    #[test]
    fn a_part_state_check_in_a_recording_cut_short_waits_passes_or_fails() {
        let file = CheckFile::parse(FADE_CHECKS).unwrap();
        // Cut at 1.2 s: 12 levels so far, none out of range.
        let mut r = state_rec(
            fade()
                .into_iter()
                .filter(|e| e.t_us <= 1_200 * MS)
                .collect(),
        );
        r.capture.cut = Some("checked".into());
        r.capture.end_us = 1_200 * MS;
        let v = verdicts(&file, &r);
        assert!(
            v.iter()
                .all(|(v, pending)| *pending && v.status == NotObservable),
            "{v:?}"
        );
        // Cut at 1.7 s: all 16 levels are in, the dots stay in range.
        let mut r = state_rec(
            fade()
                .into_iter()
                .filter(|e| e.t_us <= 1_700 * MS)
                .collect(),
        );
        r.capture.cut = Some("checked".into());
        r.capture.end_us = 1_700 * MS;
        let v = verdicts(&file, &r);
        assert_eq!((v[0].0.status, v[0].1), (Pass, false));
        assert!(v[1].1);
        assert_eq!((v[2].0.status, v[2].1), (Pass, false));
        // A dot out of range by the cut fails at once.
        let mut r = state_rec(vec![Event::reset(0), dim(5)]);
        r.capture.cut = Some("checked".into());
        r.capture.end_us = 500 * MS;
        let v = verdicts(&file, &r);
        assert_eq!((v[1].0.status, v[1].1), (Fail, false));
    }

    #[test]
    fn a_display_check_in_a_recording_cut_short_waits_or_passes() {
        let file = CheckFile::parse(DISPLAY_CHECKS).unwrap();
        let mut r = display_rec(vec![Event::reset(0), picture(5, &CHECKER)]);
        r.capture.cut = Some("checked".into());
        r.capture.end_us = 900 * MS;
        let v = verdicts(&file, &r);
        assert_eq!(v[0].0.status, Pass);
        assert!(!v[0].1);
        // The inverse may still come before 1.2 s.
        assert!(v[1].1);
        assert_eq!(v[1].0.status, NotObservable);
    }
}
