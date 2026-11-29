//! What a check asks for and what a run showed, in the words a person
//! uses at the board.
//!
//! A pin that is high is on and a pin that is low is off. A blink is two
//! level changes, so a pin that changes 8 times a second blinks 4 times a
//! second. Durations are seconds, rounded to what tells the result: a
//! number is made finer only when rounding it would move it by more than
//! 15%, put min at or above max, or put a value on the wrong side of a
//! bound. Times in check.yaml are said as they are written, from reset or
//! from the setup step they follow: "in the first 0.69 s", "while B1 is
//! held down", "in the 0.29 s after B1 is pressed at 0.7 s".

use ter_telemetry::{Level, Recording};

use crate::eval::{MS, Pin, Serial, num, readings, unit};
use crate::spec::{Bounds, Check, CheckFile, Setup, What, When, Window};

/// What `check` asks for, in board words.
pub fn expected(file: &CheckFile, check: &Check) -> String {
    say(file, check, None).0
}

/// What `check` asks for and what `rec` showed, in board words.
pub fn said(file: &CheckFile, check: &Check, rec: &Recording) -> (String, String) {
    let (expected, observed) = say(file, check, Some(rec));
    (expected, observed.expect("a recording is described"))
}

fn say(file: &CheckFile, check: &Check, rec: Option<&Recording>) -> (String, Option<String>) {
    let label = check.pin().map(|p| file.label(p)).unwrap_or_default();
    let pin = |rec: &Recording| Pin::of(rec, check.pin().expect("a pin check"));
    match &check.what {
        What::TogglesPerS { bounds, window, .. } => {
            let blinks = halved(bounds);
            let seen = rec.map(|r| {
                let pin = pin(r);
                let edges = pin.edges_in(*window);
                let rate = edges.len() as f64 / 2.0 / seconds(*window);
                (pin, edges, rate)
            });
            let values: Vec<f64> = seen.iter().map(|s| s.2).collect();
            let shown = Shown::pick(Scale::Rate, Some(&blinks), &values);
            let expected = if blinks.max == Some(0.0) {
                "does not blink".to_string()
            } else {
                format!("blinks {} a second", times(&range(&blinks, &shown, "")))
            };
            let expected = format!("{expected}, {}", span(file, *window, true));
            let observed = seen.map(|(pin, edges, rate)| match edges.len() {
                0 => never(label, pin.at(window.0 * MS)),
                1 => format!(
                    "{label} changed only once: it turned {} at {} s",
                    on(edges[0].1),
                    moment(edges[0].0, *window)
                ),
                _ => {
                    let mut out =
                        format!("{label} blinked about {} a second", times(&shown.s(rate)));
                    let widths = widths(&pin.high_pulses_in(*window));
                    if !widths.is_empty() {
                        let shown = Shown::pick(Scale::Seconds, None, &widths);
                        out.push_str(&format!(" ({})", on_for(&widths, &shown)));
                    }
                    out
                }
            });
            (expected, observed)
        }
        What::EdgeCount { bounds, window, .. } => {
            let expected = format!("{}, {}", changes_wanted(bounds), span(file, *window, false));
            let observed = rec.map(|r| {
                let pin = pin(r);
                let edges = pin.edges_in(*window);
                if edges.is_empty() {
                    never(label, pin.at(window.0 * MS))
                } else {
                    format!("{label} {}", changes(&edges, *window))
                }
            });
            (expected, observed)
        }
        What::PulseWidthMs { bounds, window, .. } => {
            let secs = Bounds {
                min: bounds.min.map(|v| v / 1000.0),
                max: bounds.max.map(|v| v / 1000.0),
            };
            let seen = rec.map(|r| {
                let pin = pin(r);
                let pulses = pin.high_pulses_in(*window);
                (pin, pulses)
            });
            let values = seen.as_ref().map(|s| widths(&s.1)).unwrap_or_default();
            let shown = Shown::pick(Scale::Seconds, Some(&secs), &values);
            let expected = format!(
                "on for {} each time, {}",
                range(&secs, &shown, " s"),
                span(file, *window, true)
            );
            let observed = seen.map(|(pin, pulses)| {
                let edges = pin.edges_in(*window);
                if edges.is_empty() {
                    return never(label, pin.at(window.0 * MS));
                }
                if pulses.is_empty() {
                    return format!(
                        "{label} was never on and then off again in that time: it {}",
                        changes(&edges, *window)
                    );
                }
                let widths = widths(&pulses);
                if let [(rise, _)] = pulses[..] {
                    return format!(
                        "{label} was on once, for {} s from {} s",
                        shown.s(widths[0]),
                        moment(rise, *window)
                    );
                }
                let rate = edges.len() as f64 / 2.0 / seconds(*window);
                let rate = Shown::pick(Scale::Rate, None, &[rate]).s(rate);
                let mut out = format!(
                    "{label} blinked about {} a second ({})",
                    times(&rate),
                    on_for(&widths, &shown)
                );
                let uniform = widths.iter().all(|w| shown.s(*w) == shown.s(widths[0]));
                if !uniform
                    && let Some((rise, w)) =
                        pulses.iter().find(|(_, w)| !secs.contains(*w as f64 / 1e6))
                {
                    out.push_str(&format!(
                        "; the one at {} s was on for {} s",
                        moment(*rise, *window),
                        shown.s(*w as f64 / 1e6)
                    ));
                }
                out
            });
            (expected, observed)
        }
        What::DutyPct { bounds, window, .. } => {
            let seen = rec.map(|r| pin(r).duty_pct(*window));
            let values: Vec<f64> = seen.iter().flatten().copied().collect();
            let shown = Shown::pick(Scale::Percent, Some(bounds), &values);
            let expected = format!(
                "on {} of the time, {}",
                range(bounds, &shown, "%"),
                span(file, *window, true)
            );
            let observed = seen.map(|pct| match pct {
                None => format!("nothing was recorded for {label}"),
                Some(0.0) => format!("{label} stayed off the whole time"),
                Some(100.0) => format!("{label} stayed on the whole time"),
                Some(p) => format!("{label} was on {}% of the time", shown.s(p)),
            });
            (expected, observed)
        }
        What::Is { level, when, .. } => {
            let want = on(*level);
            let expected = match when {
                When::Within(w) => {
                    format!("{want} at some point, {}", span(file, Window(0, *w), false))
                }
                When::After(a) => format!("{want} the whole time, {}", after(file, *a)),
                When::Between(a, b) => {
                    format!(
                        "{want} the whole time, {}",
                        span(file, Window(*a, *b), false)
                    )
                }
            };
            let observed = rec.map(|r| level_seen(&pin(r), label, *level, *when, r.capture.end_us));
            (expected, observed)
        }
        What::SerialContains { text, when } => {
            let expected = format!("prints {text:?}, {}", when_span(file, *when));
            let observed = rec.map(|r| serial_seen(r, text, *when));
            (expected, observed)
        }
        What::SerialNumber {
            pattern,
            bounds,
            window,
        } => {
            let unit = unit(pattern).map(|u| format!(" {u}")).unwrap_or_default();
            let wanted = match (bounds.min, bounds.max) {
                (Some(lo), Some(hi)) if lo == hi && unit.is_empty() => {
                    format!("the number {}", num(lo))
                }
                (Some(lo), Some(hi)) if lo == hi => format!("{}{unit}", num(lo)),
                (Some(lo), Some(hi)) if unit.is_empty() => {
                    format!("a number from {} to {}", num(lo), num(hi))
                }
                (Some(lo), Some(hi)) => format!("{} to {}{unit}", num(lo), num(hi)),
                (Some(lo), None) => format!("at least {}{unit}", num(lo)),
                (None, Some(hi)) => format!("at most {}{unit}", num(hi)),
                (None, None) => "a number".into(),
            };
            let expected = format!("prints {wanted}, {}", span(file, *window, false));
            let observed = rec.map(|r| number_seen(r, pattern, bounds, *window, &unit));
            (expected, observed)
        }
    }
}

fn on(level: Level) -> &'static str {
    match level {
        Level::High => "on",
        Level::Low => "off",
    }
}

fn seconds(Window(a, b): Window) -> f64 {
    (b - a) as f64 / 1000.0
}

/// Bounds on level changes as bounds on blinks.
fn halved(b: &Bounds) -> Bounds {
    Bounds {
        min: b.min.map(|v| v / 2.0),
        max: b.max.map(|v| v / 2.0),
    }
}

/// `n` as a count of times: "once", "4 times", "1.8 to 2.2 times".
fn times(n: &str) -> String {
    match n {
        "1" => "once".into(),
        "at most 1" => "at most once".into(),
        "at least 1" => "at least once".into(),
        n => format!("{n} times"),
    }
}

/// An author's time in ms, as seconds, exactly: 690 is 0.69.
fn secs(ms: u64) -> String {
    num(ms as f64 / 1000.0)
}

/// A measured moment in µs, as seconds: to the hundredth, or to the
/// millisecond in a window shorter than 0.1 s.
fn moment(t_us: u64, Window(a, b): Window) -> String {
    let decimals = if b - a < 100 { 3 } else { 2 };
    trimmed(t_us as f64 / 1e6, decimals)
}

fn trimmed(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    let s = if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        &s
    };
    if s == "-0" { "0".into() } else { s.into() }
}

#[derive(Clone, Copy)]
enum Scale {
    Seconds,
    Rate,
    Percent,
}

/// How one quantity is rounded: the scale's decimals plus `finer`.
struct Shown {
    scale: Scale,
    finer: usize,
}

impl Shown {
    /// The coarsest rounding that moves no number by more than 15%, keeps
    /// min below max and leaves every value on its own side of the bounds.
    fn pick(scale: Scale, bounds: Option<&Bounds>, values: &[f64]) -> Self {
        for finer in 0..6 {
            let shown = Shown { scale, finer };
            let r = |v: f64| shown.r(v);
            let close = |v: f64| v == 0.0 || ((r(v) - v) / v).abs() <= 0.15;
            let mut ok = values.iter().all(|v| close(*v));
            if let Some(b) = bounds {
                ok &= b.min.is_none_or(close) && b.max.is_none_or(close);
                if let (Some(lo), Some(hi)) = (b.min, b.max) {
                    ok &= lo == hi || r(lo) < r(hi);
                }
                let rounded = Bounds {
                    min: b.min.map(r),
                    max: b.max.map(r),
                };
                ok &= values
                    .iter()
                    .all(|v| rounded.contains(r(*v)) == b.contains(*v));
            }
            if ok {
                return shown;
            }
        }
        Shown { scale, finer: 6 }
    }

    fn decimals(&self, v: f64) -> usize {
        let start = match self.scale {
            Scale::Seconds if v >= 1.0 => 1,
            Scale::Seconds => 2,
            Scale::Rate if v >= 10.0 => 0,
            Scale::Rate => 1,
            Scale::Percent => 0,
        };
        start + self.finer
    }

    fn r(&self, v: f64) -> f64 {
        let f = 10f64.powi(self.decimals(v) as i32);
        (v * f).round() / f
    }

    fn s(&self, v: f64) -> String {
        trimmed(v, self.decimals(v))
    }
}

/// Bounds as a range, each end rounded by `shown`, with `unit` after.
fn range(b: &Bounds, shown: &Shown, unit: &str) -> String {
    match (b.min, b.max) {
        (Some(lo), Some(hi)) if lo == hi => format!("{}{unit}", shown.s(lo)),
        (Some(lo), Some(hi)) => format!("{} to {}{unit}", shown.s(lo), shown.s(hi)),
        (Some(lo), None) => format!("at least {}{unit}", shown.s(lo)),
        (None, Some(hi)) => format!("at most {}{unit}", shown.s(hi)),
        (None, None) => "any".into(),
    }
}

/// The widths of high pulses, in seconds.
fn widths(pulses: &[(u64, u64)]) -> Vec<f64> {
    pulses.iter().map(|(_, w)| *w as f64 / 1e6).collect()
}

/// "on for 0.02 s each time", or the spread when the widths differ.
fn on_for(widths: &[f64], shown: &Shown) -> String {
    let lo = widths.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = widths.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if shown.s(lo) == shown.s(hi) {
        format!("on for {} s each time", shown.s(lo))
    } else {
        format!("on for {} to {} s", shown.s(lo), shown.s(hi))
    }
}

/// A pin with no change: "LD2 never changed: it stayed off".
fn never(label: &str, level: Option<Level>) -> String {
    match level {
        Some(l) => format!("{label} never changed: it stayed {}", on(l)),
        None => format!("nothing was recorded for {label}"),
    }
}

/// What a pin's changes were, after its name: "turned on at 0.7 s",
/// "changed 2 times: on at 0.7 s, off at 0.71 s", "changed 40 times, the
/// first turning on at 0.7 s".
fn changes(edges: &[(u64, Level)], window: Window) -> String {
    match edges {
        [] => "never changed".into(),
        [(t, l)] => format!("turned {} at {} s", on(*l), moment(*t, window)),
        [_, _] | [_, _, _] => format!(
            "changed {} times: {}",
            edges.len(),
            edges
                .iter()
                .map(|(t, l)| format!("{} at {} s", on(*l), moment(*t, window)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        [(t, l), ..] => format!(
            "changed {} times, the first turning {} at {} s",
            edges.len(),
            on(*l),
            moment(*t, window)
        ),
    }
}

/// What an `edge_count` asks for: a change is the pin turning on or off.
fn changes_wanted(b: &Bounds) -> String {
    let n = |v: f64| num(v);
    match (b.min, b.max) {
        (_, Some(0.0)) => "stays as it is".into(),
        (Some(lo), Some(hi)) if lo == hi => {
            format!("turns on or off {}", times(&n(lo)))
        }
        (Some(0.0), Some(hi)) => {
            format!("turns on or off {}", times(&format!("at most {}", n(hi))))
        }
        (Some(lo), Some(hi)) => format!("turns on or off {} to {} times", n(lo), n(hi)),
        (Some(lo), None) => format!("turns on or off {}", times(&format!("at least {}", n(lo)))),
        (None, Some(hi)) => format!("turns on or off {}", times(&format!("at most {}", n(hi)))),
        (None, None) => "turns on or off any number of times".into(),
    }
}

/// The setup steps as moments a window can be said against.
struct Moment {
    at_ms: u64,
    /// "B1 is pressed", "B1 is let go", "pot is set to 1".
    clause: String,
    /// The end of a short tap: said as the press it ends.
    tap_end: bool,
}

/// A tap shorter than this is one moment, its press.
const TAP_MS: u64 = 100;

fn moments(file: &CheckFile) -> Vec<Moment> {
    let mut out = Vec::new();
    for (i, step) in file.setup.iter().enumerate() {
        match step {
            Setup::Press {
                pin,
                at_ms,
                hold_ms,
            } => {
                let l = file.label(pin);
                out.push(Moment {
                    at_ms: *at_ms,
                    clause: format!("{l} is pressed"),
                    tap_end: false,
                });
                if let Some(hold) = hold_ms {
                    out.push(Moment {
                        at_ms: at_ms + hold,
                        clause: format!("{l} is let go"),
                        tap_end: *hold < TAP_MS,
                    });
                }
            }
            Setup::Release { pin, at_ms } => {
                let pressed = file.setup[..i].iter().rev().find_map(|s| match s {
                    Setup::Press {
                        pin: p,
                        at_ms: t,
                        hold_ms: None,
                    } if p == pin => Some(*t),
                    _ => None,
                });
                out.push(Moment {
                    at_ms: *at_ms,
                    clause: format!("{} is let go", file.label(pin)),
                    tap_end: pressed.is_some_and(|t| at_ms - t < TAP_MS),
                });
            }
            Setup::Set { pin, value, at_ms } => out.push(Moment {
                at_ms: *at_ms,
                clause: format!("{} is set to {}", file.label(pin), num(*value)),
                tap_end: false,
            }),
        }
    }
    out.sort_by_key(|m| m.at_ms);
    out
}

/// The pin held down over all of `[a, b]` (`b` none: to the end), if one is.
fn held(file: &CheckFile, a: u64, b: Option<u64>) -> Option<&str> {
    file.setup.iter().enumerate().find_map(|(i, s)| {
        let Setup::Press {
            pin,
            at_ms,
            hold_ms,
        } = s
        else {
            return None;
        };
        let until = match hold_ms {
            Some(h) => Some(at_ms + h),
            None => file.setup[i + 1..].iter().find_map(|s| match s {
                Setup::Release { pin: p, at_ms: t } if p == pin && t >= at_ms => Some(*t),
                _ => None,
            }),
        };
        let covers = match (until, b) {
            (None, _) => true,
            (Some(u), Some(b)) => u >= b,
            (Some(_), None) => false,
        };
        (*at_ms <= a && covers).then(|| file.label(pin))
    })
}

/// A step that came at most this long before a window opens is what the
/// window follows.
const CLOSE_MS: u64 = 50;

/// When a window is: "in the first 0.69 s", "while B1 is held down", "in
/// the 0.29 s after B1 is pressed at 0.7 s". `loose`: a window that
/// opens in the first 0.3 s after reset, with nothing before it, is said
/// as the first part of the run (a rate or a width, not a single moment).
fn span(file: &CheckFile, Window(a, b): Window, loose: bool) -> String {
    if let Some(l) = held(file, a, Some(b)) {
        return format!("while {l} is held down");
    }
    let ms = moments(file);
    if let Some(m) = ms
        .iter()
        .find(|m| m.at_ms > a && m.at_ms <= b && !m.tap_end)
    {
        return format!(
            "from {} to {} s, as {} at {} s",
            secs(a),
            secs(b),
            m.clause,
            secs(m.at_ms)
        );
    }
    match ms.iter().rev().find(|m| m.at_ms <= a && !m.tap_end) {
        Some(m) if a - m.at_ms <= CLOSE_MS => format!(
            "in the {} s after {} at {} s",
            secs(b - m.at_ms),
            m.clause,
            secs(m.at_ms)
        ),
        Some(m) => format!(
            "from {} to {} s, after {} at {} s",
            secs(a),
            secs(b),
            m.clause,
            secs(m.at_ms)
        ),
        None if a == 0 || (loose && a <= 300) => format!("in the first {} s", secs(b)),
        None => format!("from {} to {} s after reset", secs(a), secs(b)),
    }
}

/// From `a` ms to the end of the run.
fn after(file: &CheckFile, a: u64) -> String {
    if let Some(l) = held(file, a, None) {
        return format!("while {l} is held down");
    }
    match moments(file)
        .iter()
        .rev()
        .find(|m| m.at_ms <= a && !m.tap_end)
    {
        Some(m) if a - m.at_ms <= CLOSE_MS => {
            format!("after {} at {} s", m.clause, secs(m.at_ms))
        }
        Some(m) => format!(
            "from {} s on, after {} at {} s",
            secs(a),
            m.clause,
            secs(m.at_ms)
        ),
        None if a == 0 => "the whole run".into(),
        None => format!("from {} s on", secs(a)),
    }
}

fn when_span(file: &CheckFile, when: When) -> String {
    match when {
        When::Within(w) => span(file, Window(0, w), false),
        When::After(a) => after(file, a),
        When::Between(a, b) => span(file, Window(a, b), false),
    }
}

fn level_seen(pin: &Pin, label: &str, want: Level, when: When, end_us: u64) -> String {
    let nothing = || format!("nothing was recorded for {label}");
    let (a, b) = match when {
        When::Within(w) => {
            let reached = pin
                .levels
                .iter()
                .position(|(t, l)| *l == want && *t <= w * MS);
            let window = Window(0, w);
            return match (reached, pin.at(w * MS)) {
                (Some(0), _) => format!("{label} was {} from the start", on(want)),
                (Some(i), _) => format!(
                    "{label} turned {} at {} s",
                    on(want),
                    moment(pin.levels[i].0, window)
                ),
                (None, None) => nothing(),
                (None, Some(l)) => format!("{label} stayed {} the whole time", on(l)),
            };
        }
        When::After(a) => (a * MS, end_us.max(a * MS)),
        When::Between(a, b) => (a * MS, b * MS),
    };
    let window = Window(a / MS, b.div_ceil(MS).max(a / MS + 1));
    let Some(start) = pin.at(a) else {
        return nothing();
    };
    let changes = pin.changes(a + 1, b);
    if start != want {
        return if changes.is_empty() {
            format!("{label} stayed {} the whole time", on(start))
        } else {
            format!("{label} was still {} at {} s", on(start), moment(a, window))
        };
    }
    match changes.iter().find(|(_, l)| *l != want) {
        Some((t, l)) => format!("{label} turned {} at {} s", on(*l), moment(*t, window)),
        None => format!("{label} stayed {} the whole time", on(want)),
    }
}

fn serial_seen(rec: &Recording, text: &str, when: When) -> String {
    let serial = Serial::of(rec);
    let found = serial.occurrences(text);
    let window = match when {
        When::Within(w) => Window(0, w.max(1)),
        When::After(a) => Window(a, (rec.capture.end_us / MS).max(a + 1)),
        When::Between(a, b) => Window(a, b.max(a + 1)),
    };
    let pass = |(first, last): (u64, u64)| match when {
        When::Within(w) => last <= w * MS,
        When::After(a) => first >= a * MS,
        When::Between(a, b) => first >= a * MS && last <= b * MS,
    };
    if let Some(&(first, _)) = found.iter().find(|o| pass(**o)) {
        return format!(
            "the program printed {text:?} at {} s",
            moment(first, window)
        );
    }
    match (when, found.first(), found.last()) {
        (_, None, _) if serial.bytes.is_empty() => "the program printed nothing".into(),
        (_, None, _) => format!("the program never printed {text:?}"),
        (When::After(_), _, Some(last)) => format!(
            "the program last printed {text:?} at {} s",
            moment(last.0, window)
        ),
        (_, Some(first), _) => format!(
            "the program first printed {text:?} at {} s",
            moment(first.0, window)
        ),
    }
}

fn number_seen(
    rec: &Recording,
    pattern: &str,
    bounds: &Bounds,
    window: Window,
    unit: &str,
) -> String {
    let (found, any) = readings(rec, pattern, window);
    if found.is_empty() {
        return if any {
            "the program printed no line with a reading in that time".into()
        } else {
            "the program printed nothing".into()
        };
    }
    if let Some((text, number, at)) = found
        .iter()
        .find(|(_, n, _)| n.is_none_or(|n| !bounds.contains(n)))
    {
        let why = if number.is_none() {
            ", with no number where the check reads one"
        } else {
            ""
        };
        return format!(
            "the program printed {text:?} at {} s{why}",
            moment(*at, window)
        );
    }
    if let [(text, _, at)] = &found[..] {
        return format!("the program printed {text:?} at {} s", moment(*at, window));
    }
    let numbers = found.iter().filter_map(|f| f.1);
    let lo = numbers.clone().fold(f64::INFINITY, f64::min);
    let hi = numbers.fold(f64::NEG_INFINITY, f64::max);
    let values = if lo == hi {
        format!("all {}{unit}", num(lo))
    } else {
        format!("from {} to {}{unit}", num(lo), num(hi))
    };
    format!("the program printed {} readings, {values}", found.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ter_telemetry::{Capture, Event, Kind};

    const MS_US: f64 = 1000.0;

    fn rec(events: Vec<Event>, end_ms: u64) -> Recording {
        Recording {
            capture: Capture {
                venue: "sim86".into(),
                target: "nucleo-f401re-nostd".into(),
                provides: [Kind::Serial, Kind::Pins, Kind::Reset].into(),
                pins: vec!["user_led".into()],
                end_us: end_ms * MS,
                ..Capture::default()
            },
            events,
        }
    }

    /// The LED starts off and changes at each of `times` (ms).
    fn led(times: &[f64]) -> Vec<Event> {
        let mut events = vec![Event::reset(0), Event::pin(0, "user_led", Level::Low)];
        let mut level = Level::Low;
        for &t in times {
            level = if level == Level::Low {
                Level::High
            } else {
                Level::Low
            };
            events.push(Event::pin((t * MS_US) as u64, "user_led", level));
        }
        events
    }

    /// An even blink: on for `on_ms` every `period_ms`, from `from` to `to`.
    fn blink(from: f64, to: f64, period_ms: f64, on_ms: f64) -> Vec<f64> {
        let mut out = Vec::new();
        let mut t = from;
        while t + on_ms < to {
            out.extend([t, t + on_ms]);
            t += period_ms;
        }
        out
    }

    fn file(head: &str, asserts: &str) -> CheckFile {
        let mut labels = String::new();
        if asserts.contains("user_led") {
            labels.push_str("  user_led: LD2\n");
        }
        if head.contains("user_button") {
            labels.push_str("  user_button: B1\n");
        }
        if !labels.is_empty() {
            labels.insert_str(0, "labels:\n");
        }
        CheckFile::parse(&format!(
            "timeout_ms: 3000\n{labels}{head}assert:\n{asserts}"
        ))
        .unwrap()
    }

    fn words(f: &CheckFile, r: &Recording) -> (String, String) {
        said(f, &f.checks[0], r)
    }

    #[test]
    fn a_rate_is_blinks_a_second_with_the_time_each_is_on() {
        let f = file(
            "",
            "  - id: r\n    pin: user_led\n    toggles_per_s: { min: 7, max: 9 }\n    window_ms: [250, 690]\n",
        );
        let fast = rec(led(&blink(100.0, 3000.0, 43.0, 21.5)), 3000);
        assert_eq!(
            words(&f, &fast),
            (
                "blinks 3.5 to 4.5 times a second, in the first 0.69 s".into(),
                "LD2 blinked about 24 times a second (on for 0.02 s each time)".into()
            )
        );
        assert_eq!(expected(&f, &f.checks[0]), words(&f, &fast).0);
        let once = rec(led(&[400.0]), 3000);
        assert_eq!(
            words(&f, &once).1,
            "LD2 changed only once: it turned on at 0.4 s"
        );
        let none = rec(led(&[]), 3000);
        assert_eq!(words(&f, &none).1, "LD2 never changed: it stayed off");
        let still = file(
            "",
            "  - id: r\n    pin: user_led\n    toggles_per_s: { max: 0 }\n    window_ms: [500, 900]\n",
        );
        assert_eq!(
            expected(&still, &still.checks[0]),
            "does not blink, from 0.5 to 0.9 s after reset"
        );
    }

    #[test]
    fn a_count_is_the_times_the_pin_turns_on_or_off() {
        let presses = "setup:\n  - press: user_button\n    at_ms: 700\n    hold_ms: 5\n  - press: user_button\n    at_ms: 1000\n    hold_ms: 600\n";
        let one = file(
            presses,
            "  - id: c\n    pin: user_led\n    edge_count: { min: 1, max: 1 }\n    window_ms: [700, 715]\n",
        );
        assert_eq!(
            expected(&one, &one.checks[0]),
            "turns on or off once, in the 0.015 s after B1 is pressed at 0.7 s"
        );
        assert_eq!(
            words(&one, &rec(led(&[705.0]), 3000)).1,
            "LD2 turned on at 0.705 s"
        );
        assert_eq!(
            words(&one, &rec(led(&[702.0, 709.0]), 3000)).1,
            "LD2 changed 2 times: on at 0.702 s, off at 0.709 s"
        );
        assert_eq!(
            words(&one, &rec(led(&[702.0, 704.0, 706.0, 708.0]), 3000)).1,
            "LD2 changed 4 times, the first turning on at 0.702 s"
        );
        // Zero edges: the level it kept.
        assert_eq!(
            words(&one, &rec(led(&[100.0]), 3000)).1,
            "LD2 never changed: it stayed on"
        );
        let held = file(
            presses,
            "  - id: c\n    pin: user_led\n    edge_count: { max: 0 }\n    window_ms: [1010, 1590]\n",
        );
        assert_eq!(
            expected(&held, &held.checks[0]),
            "stays as it is, while B1 is held down"
        );
        let at_release = file(
            presses,
            "  - id: c\n    pin: user_led\n    edge_count: { min: 1, max: 1 }\n    window_ms: [1590, 1615]\n",
        );
        assert_eq!(
            expected(&at_release, &at_release.checks[0]),
            "turns on or off once, from 1.59 to 1.615 s, as B1 is let go at 1.6 s"
        );
        let some = file(
            "",
            "  - id: c\n    pin: user_led\n    edge_count: { min: 2 }\n    window_ms: [0, 1000]\n",
        );
        assert_eq!(
            expected(&some, &some.checks[0]),
            "turns on or off at least 2 times, in the first 1 s"
        );
    }

    #[test]
    fn a_width_is_how_long_the_pin_is_on_each_time() {
        let f = file(
            "",
            "  - id: w\n    pin: user_led\n    pulse_width_ms: { min: 91, max: 200 }\n    window_ms: [250, 690]\n",
        );
        assert_eq!(
            expected(&f, &f.checks[0]),
            "on for 0.09 to 0.2 s each time, in the first 0.69 s"
        );
        let fast = rec(led(&blink(100.0, 3000.0, 43.0, 21.5)), 3000);
        assert_eq!(
            words(&f, &fast),
            (
                "on for 0.09 to 0.2 s each time, in the first 0.69 s".into(),
                "LD2 blinked about 24 times a second (on for 0.02 s each time)".into()
            )
        );
        // One pulse in the window.
        assert_eq!(
            words(&f, &rec(led(&[300.0, 400.0]), 3000)).1,
            "LD2 was on once, for 0.1 s from 0.3 s"
        );
        // No complete pulse: it changed, but was never on and then off.
        assert_eq!(
            words(&f, &rec(led(&[200.0, 400.0]), 3000)).1,
            "LD2 was never on and then off again in that time: it turned off at 0.4 s"
        );
        assert_eq!(
            words(&f, &rec(led(&[]), 3000)).1,
            "LD2 never changed: it stayed off"
        );
        // Widths that differ name the one out of bounds.
        let mixed = rec(led(&[300.0, 420.0, 500.0, 530.0]), 3000);
        assert_eq!(
            words(&f, &mixed).1,
            "LD2 blinked about 4.5 times a second (on for 0.03 to 0.12 s); \
             the one at 0.5 s was on for 0.03 s"
        );
    }

    #[test]
    fn rounding_keeps_a_value_on_its_side_of_the_bound() {
        let f = file(
            "",
            "  - id: w\n    pin: user_led\n    pulse_width_ms: { min: 90.5, max: 200 }\n    window_ms: [250, 690]\n",
        );
        // A 0.093 s pulse is inside: two decimals tell it.
        let inside = rec(led(&blink(260.0, 690.0, 186.0, 93.0)), 3000);
        assert_eq!(
            words(&f, &inside),
            (
                "on for 0.09 to 0.2 s each time, in the first 0.69 s".into(),
                "LD2 blinked about 4.5 times a second (on for 0.09 s each time)".into()
            )
        );
        // A 0.089 s pulse is outside, but 0.09 at two decimals: the words go
        // to the millisecond so it reads as outside.
        let outside = rec(led(&blink(260.0, 690.0, 180.0, 89.0)), 3000);
        assert_eq!(
            words(&f, &outside),
            (
                "on for 0.09 to 0.2 s each time, in the first 0.69 s".into(),
                "LD2 blinked about 4.5 times a second (on for 0.089 s each time)".into()
            )
        );
    }

    #[test]
    fn a_duty_is_the_share_of_time_on() {
        let f = file(
            "",
            "  - id: d\n    pin: user_led\n    duty_pct: { min: 40, max: 60 }\n    window_ms: [1000, 2000]\n",
        );
        assert_eq!(
            expected(&f, &f.checks[0]),
            "on 40 to 60% of the time, from 1 to 2 s after reset"
        );
        let quarter = rec(led(&blink(1000.0, 2100.0, 100.0, 25.0)), 3000);
        assert_eq!(words(&f, &quarter).1, "LD2 was on 25% of the time");
        assert_eq!(
            words(&f, &rec(led(&[]), 3000)).1,
            "LD2 stayed off the whole time"
        );
        assert_eq!(
            words(&f, &rec(led(&[10.0]), 3000)).1,
            "LD2 stayed on the whole time"
        );
    }

    #[test]
    fn a_level_is_on_or_off_over_its_time() {
        let presses = "setup:\n  - press: user_button\n    at_ms: 1000\n    hold_ms: 500\n";
        let held = file(
            presses,
            "  - id: on\n    pin: user_led\n    is: high\n    between_ms: [1050, 1450]\n",
        );
        assert_eq!(
            expected(&held, &held.checks[0]),
            "on the whole time, while B1 is held down"
        );
        assert_eq!(
            words(&held, &rec(led(&[1200.0]), 3000)).1,
            "LD2 was still off at 1.05 s"
        );
        assert_eq!(
            words(&held, &rec(led(&[1010.0, 1300.0]), 3000)).1,
            "LD2 turned off at 1.3 s"
        );
        assert_eq!(
            words(&held, &rec(led(&[1010.0]), 3000)).1,
            "LD2 stayed on the whole time"
        );
        let up = file(
            "",
            "  - id: up\n    pin: user_led\n    is: high\n    within_ms: 500\n",
        );
        assert_eq!(
            expected(&up, &up.checks[0]),
            "on at some point, in the first 0.5 s"
        );
        assert_eq!(
            words(&up, &rec(led(&[120.0]), 3000)).1,
            "LD2 turned on at 0.12 s"
        );
        assert_eq!(
            words(&up, &rec(led(&[]), 3000)).1,
            "LD2 stayed off the whole time"
        );
        let after = file(
            presses,
            "  - id: off\n    pin: user_led\n    is: low\n    after_ms: 1520\n",
        );
        assert_eq!(
            expected(&after, &after.checks[0]),
            "off the whole time, after B1 is let go at 1.5 s"
        );
        let run = file(
            "",
            "  - id: off\n    pin: user_led\n    is: low\n    after_ms: 0\n",
        );
        assert_eq!(
            expected(&run, &run.checks[0]),
            "off the whole time, the whole run"
        );
        let unrecorded = rec(vec![Event::reset(0)], 3000);
        assert_eq!(words(&run, &unrecorded).1, "nothing was recorded for LD2");
    }

    #[test]
    fn printed_text_says_when_it_came() {
        let f = file(
            "",
            "  - id: s\n    serial_contains: \"Hello\"\n    within_ms: 2000\n",
        );
        assert_eq!(
            expected(&f, &f.checks[0]),
            "prints \"Hello\", in the first 2 s"
        );
        let early = rec(
            vec![Event::reset(0), Event::serial(400_000, "Hello\n")],
            3000,
        );
        assert_eq!(
            words(&f, &early).1,
            "the program printed \"Hello\" at 0.4 s"
        );
        let late = rec(
            vec![Event::reset(0), Event::serial(2_500_000, "Hello\n")],
            3000,
        );
        assert_eq!(
            words(&f, &late).1,
            "the program first printed \"Hello\" at 2.5 s"
        );
        let other = rec(vec![Event::reset(0), Event::serial(400_000, "Bye\n")], 3000);
        assert_eq!(words(&f, &other).1, "the program never printed \"Hello\"");
        assert_eq!(
            words(&f, &rec(vec![Event::reset(0)], 3000)).1,
            "the program printed nothing"
        );
        let after = file(
            "",
            "  - id: s\n    serial_contains: \"Hello\"\n    after_ms: 1000\n",
        );
        assert_eq!(
            words(&after, &early).1,
            "the program last printed \"Hello\" at 0.4 s"
        );
    }

    #[test]
    fn a_printed_number_names_the_reading_out_of_bounds() {
        let f = file(
            "",
            "  - id: n\n    serial_number: '(\\d+) mV'\n    min: 2900\n    max: 3300\n    window_ms: [1000, 2000]\n",
        );
        assert_eq!(
            expected(&f, &f.checks[0]),
            "prints 2900 to 3300 mV, from 1 to 2 s after reset"
        );
        let lines = |texts: &[(u64, &str)]| {
            let mut e = vec![Event::reset(0)];
            e.extend(texts.iter().map(|(t, s)| Event::serial(t * 1000, s)));
            rec(e, 3000)
        };
        assert_eq!(
            words(&f, &lines(&[(1200, "3000 mV\n"), (1500, "1650 mV\n")])).1,
            "the program printed \"1650 mV\" at 1.5 s"
        );
        assert_eq!(
            words(&f, &lines(&[(1200, "3000 mV\n"), (1500, "3100 mV\n")])).1,
            "the program printed 2 readings, from 3000 to 3100 mV"
        );
        assert_eq!(
            words(&f, &lines(&[(1200, "3000 mV\n")])).1,
            "the program printed \"3000 mV\" at 1.2 s"
        );
        assert_eq!(
            words(&f, &lines(&[(1200, "ready\n")])).1,
            "the program printed no line with a reading in that time"
        );
        assert_eq!(words(&f, &lines(&[])).1, "the program printed nothing");
        let exact = file(
            "",
            "  - id: n\n    serial_number: 'n=(\\d+)'\n    min: 3\n    max: 3\n    window_ms: [0, 1000]\n",
        );
        assert_eq!(
            expected(&exact, &exact.checks[0]),
            "prints the number 3, in the first 1 s"
        );
    }

    #[test]
    fn a_window_is_said_against_the_setup_step_it_follows() {
        let head = "setup:\n  - press: user_button\n    at_ms: 700\n    hold_ms: 5\n  - press: user_button\n    at_ms: 1000\n    hold_ms: 600\n";
        let at = |w: &str| {
            let f = file(
                head,
                &format!(
                    "  - id: c\n    pin: user_led\n    edge_count: {{ min: 1 }}\n    window_ms: {w}\n"
                ),
            );
            expected(&f, &f.checks[0])
        };
        // A short tap is one moment, its press; a window 10 ms on still follows it.
        assert_eq!(
            at("[715, 990]"),
            "turns on or off at least once, in the 0.29 s after B1 is pressed at 0.7 s"
        );
        // More than 50 ms after the step, the window names its own times.
        assert_eq!(
            at("[800, 990]"),
            "turns on or off at least once, from 0.8 to 0.99 s, after B1 is pressed at 0.7 s"
        );
        // A window that ends at a press holds it.
        assert_eq!(
            at("[800, 1000]"),
            "turns on or off at least once, from 0.8 to 1 s, as B1 is pressed at 1 s"
        );
        // Before any step: from reset.
        assert_eq!(
            at("[0, 690]"),
            "turns on or off at least once, in the first 0.69 s"
        );
        assert_eq!(
            at("[250, 690]"),
            "turns on or off at least once, from 0.25 to 0.69 s after reset"
        );
    }
}
