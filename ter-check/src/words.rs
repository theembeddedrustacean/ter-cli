//! What a check asks for and what a run showed, in the words a person
//! uses at the board.
//!
//! A pin that is high is on and a pin that is low is off. A blink is two
//! level changes, so a pin that changes 8 times a second blinks 4 times a
//! second. A flash starts each time the pin turns on, so a period is the
//! time from one turn-on to the next; a beat of two or more flashes starts
//! every so often, timed from a flash to the same flash of the next beat.
//! A pin not yet recorded when a window opens is said at its first
//! recorded level: it stayed off. Durations are seconds, rounded to what tells the result: a
//! number is made finer only when rounding it would move it by more than
//! 15%, put min at or above max, or put a value on the wrong side of a
//! bound. Times in check.yaml are said as they are written, from reset or
//! from the setup step they follow: "in the first 0.69 s", "while B1 is
//! held down", "in the 0.29 s after B1 is pressed at 0.7 s".
//!
//! A pin the check file asks to change faster than [`SIGNAL_HZ`] cycles a
//! second, in a `toggles_per_s` or one-flash `period_ms` check on it, is a
//! signal (PWM, a tone, a servo line), too fast to see as a blink. Its
//! checks are said as a signal: a frequency, the time high in each period
//! in ms, a duty cycle. A slow line keeps blinks and flashes, whatever a
//! wrong program makes of it.

use ter_telemetry::{Level, Recording};

use crate::eval::{
    MS, Periods, Pin, Serial, Spread, TurnOn, counted, first_group, num, outside, periods,
    readings, shown, state_values, turns_on, unit,
};
use crate::spec::{Bounds, Check, CheckFile, Measure, Setup, What, When, Window};

/// A check's name as the lesson page shows it, from its id: a leading
/// requirement id is set off ("r2-..." is "R2: ..."), hyphens are spaces,
/// two single digits in a row are a decimal ("0 8" is "0.8"), a word that
/// is a pin's label takes the label's case ("ld2" is "LD2"), and the first
/// letter is a capital.
pub fn title(file: &CheckFile, id: &str) -> String {
    let words: Vec<&str> = id.split('-').collect();
    let digit = |w: &str| w.len() == 1 && w.chars().all(|c| c.is_ascii_digit());
    let mut said: Vec<String> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        if digit(w) && words.get(i + 1).is_some_and(|n| digit(n)) {
            said.push(format!("{w}.{}", words[i + 1]));
            i += 2;
            continue;
        }
        let labelled = file
            .labels
            .iter()
            .find(|(_, l)| l.eq_ignore_ascii_case(w))
            .map(|(_, l)| l.clone());
        said.push(labelled.unwrap_or_else(|| w.to_string()));
        i += 1;
    }
    let req = |w: &str| {
        w.len() > 1 && w.starts_with(['r', 'R']) && w[1..].chars().all(|c| c.is_ascii_digit())
    };
    let text = match words.first() {
        Some(first) if req(first) && words.len() > 1 => {
            format!("{}: {}", first.to_uppercase(), said[1..].join(" "))
        }
        _ => said.join(" "),
    };
    let mut chars = text.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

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
    if check.pin().is_some_and(|p| signal(file, p))
        && let Some(said) = say_signal(file, check, rec)
    {
        return said;
    }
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
                0 => never(label, pin.level_from(window.0 * MS, window.1 * MS)),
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
        What::EdgeCount {
            bounds,
            window,
            from_first_rise,
            ..
        } => {
            let when = if *from_first_rise {
                from_turn_on(label, *window)
            } else {
                span(file, *window, false)
            };
            let expected = format!("{}, {when}", changes_wanted(bounds));
            let observed = rec.map(|r| {
                let pin = pin(r);
                let Some((from, edges)) = counted(&pin, *window, *from_first_rise) else {
                    return never(label, pin.levels.first().map(|(_, l)| *l));
                };
                let (a, b) = (from + window.0 * MS, from + window.1 * MS);
                if edges.is_empty() {
                    never(label, pin.level_from(a, b))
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
                    return never(label, pin.level_from(window.0 * MS, window.1 * MS));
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
        What::OffTimeMs { bounds, window, .. } => {
            let secs = Bounds {
                min: bounds.min.map(|v| v / 1000.0),
                max: bounds.max.map(|v| v / 1000.0),
            };
            let seen = rec.map(|r| {
                let pin = pin(r);
                let gaps = pin.low_pulses_in(*window);
                (pin, gaps)
            });
            let values = seen.as_ref().map(|s| widths(&s.1)).unwrap_or_default();
            let shown = Shown::pick(Scale::Seconds, Some(&secs), &values);
            let expected = format!(
                "off for {} each time, {}",
                range(&secs, &shown, " s"),
                span(file, *window, true)
            );
            let observed = seen.map(|(pin, gaps)| {
                let edges = pin.edges_in(*window);
                if edges.is_empty() {
                    return never(label, pin.level_from(window.0 * MS, window.1 * MS));
                }
                if gaps.is_empty() {
                    return format!(
                        "{label} was never off and then on again in that time: it {}",
                        changes(&edges, *window)
                    );
                }
                let lengths = widths(&gaps);
                if let [(fall, _)] = gaps[..] {
                    return format!(
                        "{label} was off once, for {} s from {} s",
                        shown.s(lengths[0]),
                        moment(fall, *window)
                    );
                }
                let lo = lengths.iter().copied().fold(f64::INFINITY, f64::min);
                let hi = lengths.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let uniform = shown.s(lo) == shown.s(hi);
                let mut out = if uniform {
                    format!("{label} stayed off {} s between flashes", shown.s(lo))
                } else {
                    format!(
                        "{label} stayed off {} to {} s between flashes",
                        shown.s(lo),
                        shown.s(hi)
                    )
                };
                if !uniform
                    && let Some((fall, w)) =
                        gaps.iter().find(|(_, w)| !secs.contains(*w as f64 / 1e6))
                {
                    out.push_str(&format!(
                        "; the one from {} s was {} s",
                        moment(*fall, *window),
                        shown.s(*w as f64 / 1e6)
                    ));
                }
                out
            });
            (expected, observed)
        }
        What::PeriodMs {
            bounds,
            window,
            rises,
            ..
        } => {
            // A beat of flashes, said as a beat, or one flash.
            let beat = *rises > 1;
            let what = if beat { "beat" } else { "flash" };
            let secs = Bounds {
                min: bounds.min.map(|v| v / 1000.0),
                max: bounds.max.map(|v| v / 1000.0),
            };
            let seen = rec.map(|r| {
                let pin = pin(r);
                let seen = periods(&pin, bounds, *window, *rises);
                (pin, seen)
            });
            let values: Vec<f64> = seen
                .as_ref()
                .map(|(_, s)| s.periods.iter().map(|p| *p as f64 / 1e6).collect())
                .unwrap_or_default();
            let shown = Shown::pick(Scale::Period, Some(&secs), &values);
            let wanted = match (secs.min, secs.max) {
                (None, Some(hi)) => format!("within {} s of the one before", shown.s(hi)),
                _ => format!("every {}", range(&secs, &shown, " s")),
            };
            let expected = if beat {
                format!(
                    "a new beat of {rises} flashes starts {wanted}, {}",
                    span(file, *window, true)
                )
            } else {
                format!("a new flash starts {wanted}, {}", span(file, *window, true))
            };
            let observed = seen.map(|(pin, seen)| {
                let every = || every(&values, &shown);
                let gap = |us: u64| {
                    let v = us as f64 / 1e6;
                    Shown::pick(Scale::Period, None, &[v]).s(v)
                };
                match seen.found {
                    Periods::NoChange => never(label, pin.level_from(window.0 * MS, window.1 * MS)),
                    Periods::NoRise => format!(
                        "{label} never turned on in that time: it {}",
                        changes(&pin.edges_in(*window), *window)
                    ),
                    Periods::Few(t) if seen.rises.len() == 1 => format!(
                        "only one flash started in that time, at {} s",
                        moment(t, *window)
                    ),
                    Periods::Few(t) => format!(
                        "only {} flashes started in that time, the first at {} s",
                        seen.rises.len(),
                        moment(t, *window)
                    ),
                    Periods::Outside { rise, period } => {
                        let mut out = format!("{label} started a new {what} {}", every());
                        if values.len() > 1
                            && values.iter().any(|v| shown.s(*v) != shown.s(values[0]))
                        {
                            out.push_str(&format!(
                                "; the {} at {} s came {} s after the one before",
                                if beat { "beat" } else { "one" },
                                moment(rise + period, *window),
                                shown.s(period as f64 / 1e6)
                            ));
                        }
                        out
                    }
                    Periods::LateStart(t) => format!(
                        "{label} started no flash until {} s, {} s into that time",
                        moment(t, *window),
                        gap(t - window.0 * MS)
                    ),
                    Periods::EarlyStop(t) => format!(
                        "{label} started a new {what} {} until {} s, then {} for {} s",
                        every(),
                        moment(t, *window),
                        if beat { "no flash" } else { "none" },
                        gap(window.1 * MS - t)
                    ),
                    Periods::TooFew if beat => format!(
                        "only {} flashes started in that time, a new beat {}",
                        seen.rises.len(),
                        every()
                    ),
                    Periods::TooFew => format!(
                        "only {} flashes started in that time, {}",
                        seen.rises.len(),
                        every()
                    ),
                    Periods::Ok => format!("{label} started a new {what} {}", every()),
                }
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
        What::SerialCount {
            pattern,
            bounds,
            window,
        } => {
            let expected = format!(
                "prints {}, {}",
                lines_wanted(pattern, bounds),
                span(file, *window, false)
            );
            let observed = rec.map(|r| lines_seen(r, pattern, *window));
            (expected, observed)
        }
        What::SerialSame { pattern, window } => {
            let noun = noun(pattern);
            let expected = format!(
                "both boards print the same {noun}, {}",
                span(file, *window, false)
            );
            let observed = rec.map(|r| match first_group(r, pattern, *window) {
                (Some((g, at)), _) => format!("printed {noun} {g} at {} s", moment(at, *window)),
                (None, false) => "printed nothing".to_string(),
                (None, true) => format!("printed no {noun}"),
            });
            (expected, observed)
        }
        What::TurnsOnMs { bounds, window, .. } => {
            let when = match (bounds.min, bounds.max) {
                (Some(lo), Some(hi)) => {
                    format!("between {} and {} s", num(lo / 1000.0), num(hi / 1000.0))
                }
                (Some(lo), None) => format!("after {} s", num(lo / 1000.0)),
                (None, Some(hi)) => format!("by {} s", num(hi / 1000.0)),
                (None, None) => "at some point".into(),
            };
            let expected = format!(
                "{label} turns on {when} and stays on to {} s",
                secs(window.1)
            );
            let observed = rec.map(|r| match turns_on(&pin(r), *window) {
                TurnOn::Never => format!("{label} never turned on"),
                TurnOn::At(t, None) => {
                    format!(
                        "{label} turned on at {} s and stayed on",
                        moment(t, *window)
                    )
                }
                TurnOn::At(t, Some(off)) => format!(
                    "{label} turned on at {} s and off again at {} s",
                    moment(t, *window),
                    moment(off, *window)
                ),
            });
            (expected, observed)
        }
        What::Display {
            part,
            rows,
            not,
            of,
            window,
        } => {
            let label = file.label(part);
            let picture = match (of, not) {
                (Some(of), false) => format!(
                    "the picture of \"{}\" with every pixel flipped",
                    title(file, of)
                ),
                (Some(of), true) => format!("a picture other than \"{}\"", title(file, of)),
                (None, true) => format!("a picture other than {}", rows.join("/")),
                (None, false) => format!("the picture {}", rows.join("/")),
            };
            let expected = format!("{label} shows {picture}, {}", span(file, *window, false));
            let observed = rec.map(|r| {
                let seen = shown(r, part, *window);
                if let Some((t, _)) = seen.iter().find(|(_, s)| (*s == rows) != *not) {
                    return format!("{label} showed it at {} s", moment(*t, *window));
                }
                match &seen[..] {
                    [] => format!("{label} showed nothing"),
                    [(_, _), ..] if *not => format!("{label} kept showing that picture"),
                    [(t, s)] => format!(
                        "{label} showed {} at {} s",
                        s.join("/"),
                        moment(*t, *window)
                    ),
                    [(t, s), more @ ..] => format!(
                        "{label} showed {} other pictures, the first {} at {} s",
                        more.len() + 1,
                        s.join("/"),
                        moment(*t, *window)
                    ),
                }
            });
            (expected, observed)
        }
        What::PartState {
            part,
            field,
            measure,
            window,
        } => {
            let key = format!("{part}.{field}");
            let label = if file.labels.iter().any(|(p, _)| *p == key) {
                file.label(&key).to_string()
            } else {
                format!("{}'s {field}", file.label(part))
            };
            let b = measure.bounds();
            let ask = match measure {
                Measure::Values(_) => format!("stays {}", value_range(&b)),
                Measure::Distinct(_) => format!(
                    "takes {} different {}",
                    count_range(&b),
                    if single(&b) { "value" } else { "values" }
                ),
                Measure::Spread(_) => format!(
                    "changes by {} from its lowest to its highest",
                    count_range(&b)
                ),
            };
            let expected = format!("{label} {ask}, {}", span(file, *window, false));
            let observed = rec.map(|r| {
                let seen = state_values(r, part, field, *window);
                let Some(s) = Spread::of(&seen) else {
                    return if seen.is_empty() {
                        format!("{label} was never seen")
                    } else {
                        format!("nothing on {} was lit", file.label(part))
                    };
                };
                if let Measure::Values(_) = measure
                    && let Some((t, v)) = outside(&seen, &b)
                {
                    return format!("{label} was {} at {} s", num(v), moment(t, *window));
                }
                if s.distinct == 1 {
                    format!("{label} never changed: it stayed at {}", num(s.lo))
                } else {
                    format!(
                        "{label} took {} different values, from {} to {}",
                        s.distinct,
                        num(s.lo),
                        num(s.hi)
                    )
                }
            });
            (expected, observed)
        }
    }
}

/// "between 8 and 247", "at least 8", "at 0".
fn value_range(b: &Bounds) -> String {
    match (b.min, b.max) {
        (Some(lo), Some(hi)) if lo == hi => format!("at {}", num(lo)),
        (Some(lo), Some(hi)) => format!("between {} and {}", num(lo), num(hi)),
        (Some(lo), None) => format!("at {} or more", num(lo)),
        (None, Some(hi)) => format!("at {} or less", num(hi)),
        (None, None) => "at any value".into(),
    }
}

/// "at least 16", "2 to 4", "exactly 1".
fn count_range(b: &Bounds) -> String {
    match (b.min, b.max) {
        (Some(lo), Some(hi)) if lo == hi => num(lo),
        (Some(lo), Some(hi)) => format!("{} to {}", num(lo), num(hi)),
        (Some(lo), None) => format!("at least {}", num(lo)),
        (None, Some(hi)) => format!("at most {}", num(hi)),
        (None, None) => "any number of".into(),
    }
}

fn single(b: &Bounds) -> bool {
    matches!((b.min, b.max), (Some(1.0), Some(1.0)) | (None, Some(1.0)))
}

/// Cycles a second above which a line is too fast to see as a blink.
pub const SIGNAL_HZ: f64 = 20.0;

/// Whether the check file asks `pin` to run faster than [`SIGNAL_HZ`]: a
/// `toggles_per_s` whose min is more than two changes a cycle at that
/// rate, or a one-flash `period_ms` whose max is shorter than its period.
fn signal(file: &CheckFile, pin: &str) -> bool {
    file.checks.iter().any(|c| match &c.what {
        What::TogglesPerS { pin: p, bounds, .. } => {
            p == pin && bounds.min.is_some_and(|m| m / 2.0 > SIGNAL_HZ)
        }
        What::PeriodMs {
            pin: p,
            bounds,
            rises: 1,
            ..
        } => p == pin && bounds.max.is_some_and(|m| m < 1000.0 / SIGNAL_HZ),
        _ => false,
    })
}

/// A check on a signal pin in signal words, or `None` for a kind that
/// reads the same either way.
fn say_signal(
    file: &CheckFile,
    check: &Check,
    rec: Option<&Recording>,
) -> Option<(String, Option<String>)> {
    let label = file.label(check.pin()?);
    let pin = |rec: &Recording| Pin::of(rec, check.pin().expect("a pin check"));
    // Cycles a second from the changes in a window.
    let rate = |edges: usize, window: Window| edges as f64 / 2.0 / seconds(window);
    // Cycles a second from the first turn-on to the last, the changes
    // when it turned on fewer than twice.
    let freq = |pin: &Pin, window: Window| {
        let edges = pin.edges_in(window);
        let rises: Vec<u64> = edges
            .iter()
            .filter(|(_, l)| *l == Level::High)
            .map(|(t, _)| *t)
            .collect();
        match rises[..] {
            [first, .., last] if last > first => {
                (rises.len() - 1) as f64 * 1e6 / (last - first) as f64
            }
            _ => rate(edges.len(), window),
        }
    };
    Some(match &check.what {
        What::TogglesPerS { bounds, window, .. } => {
            let hz = halved(bounds);
            let seen = rec.map(|r| {
                let pin = pin(r);
                let edges = pin.edges_in(*window);
                let f = rate(edges.len(), *window);
                (pin, edges, f)
            });
            let values: Vec<f64> = seen.iter().map(|s| s.2).collect();
            let shown = Hz::pick(Some(&hz), &values);
            let expected = if hz.max == Some(0.0) {
                "carries no signal".to_string()
            } else {
                format!("a PWM signal at {}", shown.range(&hz))
            };
            let expected = format!("{expected}, {}", span(file, *window, true));
            let observed = seen.map(|(pin, edges, f)| match edges.len() {
                0 => never(label, pin.level_from(window.0 * MS, window.1 * MS)),
                1 => format!(
                    "{label} changed only once: it turned {} at {} s",
                    on(edges[0].1),
                    moment(edges[0].0, *window)
                ),
                _ => {
                    let mut out = format!("a PWM signal at {} on {label}", shown.s(f));
                    let widths = widths(&pin.high_pulses_in(*window));
                    if !widths.is_empty() {
                        out.push_str(&format!(", {}", duty(&widths, f)));
                    }
                    out
                }
            });
            (expected, observed)
        }
        What::PulseWidthMs { bounds, window, .. } | What::OffTimeMs { bounds, window, .. } => {
            let high = matches!(check.what, What::PulseWidthMs { .. });
            let (state, level) = if high { ("high", "on") } else { ("low", "off") };
            let seen = rec.map(|r| {
                let pin = pin(r);
                let pulses = if high {
                    pin.high_pulses_in(*window)
                } else {
                    pin.low_pulses_in(*window)
                };
                (pin, pulses)
            });
            let values: Vec<f64> = seen
                .as_ref()
                .map(|s| s.1.iter().map(|(_, w)| *w as f64 / 1000.0).collect())
                .unwrap_or_default();
            // Milliseconds, rounded as a period in seconds is.
            let shown = Shown::pick(Scale::Period, Some(bounds), &values);
            let expected = format!(
                "{state} for {} each period, {}",
                range(bounds, &shown, " ms"),
                span(file, *window, true)
            );
            let observed = seen.map(|(pin, pulses)| {
                let edges = pin.edges_in(*window);
                if edges.is_empty() {
                    return never(label, pin.level_from(window.0 * MS, window.1 * MS));
                }
                if pulses.is_empty() {
                    return format!(
                        "{label} was never {level} and then {} again in that time: it {}",
                        if high { "off" } else { "on" },
                        changes(&edges, *window)
                    );
                }
                if let [(at, w)] = pulses[..] {
                    return format!(
                        "{label} was {state} once, for {} ms from {} s",
                        shown.s(w as f64 / 1000.0),
                        moment(at, *window)
                    );
                }
                let f = freq(&pin, *window);
                let lo = values.iter().copied().fold(f64::INFINITY, f64::min);
                let hi = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let uniform = shown.s(lo) == shown.s(hi);
                let mut out = format!(
                    "a PWM signal at {} on {label}, {state} for {} ms",
                    Hz::pick(None, &[f]).s(f),
                    if uniform {
                        shown.s(lo)
                    } else {
                        format!("{} to {}", shown.s(lo), shown.s(hi))
                    }
                );
                if !uniform
                    && let Some((at, w)) = pulses
                        .iter()
                        .find(|(_, w)| !bounds.contains(*w as f64 / 1000.0))
                {
                    out.push_str(&format!(
                        "; the one at {} s was {state} for {} ms",
                        moment(*at, *window),
                        shown.s(*w as f64 / 1000.0)
                    ));
                }
                out
            });
            (expected, observed)
        }
        What::PeriodMs {
            bounds,
            window,
            rises: 1,
            ..
        } => {
            let hz = Bounds {
                min: bounds.max.map(|v| 1000.0 / v),
                max: bounds.min.filter(|v| *v > 0.0).map(|v| 1000.0 / v),
            };
            let seen = rec.map(|r| {
                let pin = pin(r);
                let seen = periods(&pin, bounds, *window, 1);
                (pin, seen)
            });
            let values: Vec<f64> = seen
                .as_ref()
                .map(|(_, s)| s.periods.iter().map(|p| *p as f64 / 1000.0).collect())
                .unwrap_or_default();
            let shown = Shown::pick(Scale::Period, Some(bounds), &values);
            let freq = Hz::pick(Some(&hz), &[]);
            let expected = format!(
                "a PWM signal with a period of {} ({}), {}",
                range(bounds, &shown, " ms"),
                freq.range(&hz),
                span(file, *window, true)
            );
            let observed = seen.map(|(pin, seen)| {
                let lo = values.iter().copied().fold(f64::INFINITY, f64::min);
                let hi = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let period = || {
                    if shown.s(lo) == shown.s(hi) {
                        format!("period {} ms", shown.s(lo))
                    } else {
                        format!("period {} to {} ms", shown.s(lo), shown.s(hi))
                    }
                };
                let at = || {
                    let mean = values.iter().sum::<f64>() / values.len() as f64;
                    let f = 1000.0 / mean;
                    format!(
                        "a PWM signal at {} on {label}",
                        Hz::pick(Some(&hz), &[f]).s(f)
                    )
                };
                let gap = |us: u64| {
                    let v = us as f64 / 1e6;
                    Shown::pick(Scale::Period, None, &[v]).s(v)
                };
                match seen.found {
                    Periods::NoChange => never(label, pin.level_from(window.0 * MS, window.1 * MS)),
                    Periods::NoRise => format!(
                        "{label} never turned on in that time: it {}",
                        changes(&pin.edges_in(*window), *window)
                    ),
                    Periods::Few(t) if seen.rises.len() == 1 => format!(
                        "only one pulse started in that time, at {} s",
                        moment(t, *window)
                    ),
                    Periods::Few(t) => format!(
                        "only {} pulses started in that time, the first at {} s",
                        seen.rises.len(),
                        moment(t, *window)
                    ),
                    Periods::Outside { rise, period: p } => {
                        let mut out = format!("{}, {}", at(), period());
                        if shown.s(lo) != shown.s(hi) {
                            out.push_str(&format!(
                                "; the pulse at {} s came {} ms after the one before",
                                moment(rise + p, *window),
                                shown.s(p as f64 / 1000.0)
                            ));
                        }
                        out
                    }
                    Periods::LateStart(t) => format!(
                        "{label} started no pulse until {} s, {} s into that time",
                        moment(t, *window),
                        gap(t - window.0 * MS)
                    ),
                    Periods::EarlyStop(t) => format!(
                        "{}, {}, until {} s, then none for {} s",
                        at(),
                        period(),
                        moment(t, *window),
                        gap(window.1 * MS - t)
                    ),
                    Periods::TooFew => format!(
                        "only {} pulses started in that time, {}",
                        seen.rises.len(),
                        period()
                    ),
                    Periods::Ok => format!("{}, {}", at(), period()),
                }
            });
            (expected, observed)
        }
        What::DutyPct { bounds, window, .. } => {
            let seen = rec.map(|r| {
                let pin = pin(r);
                let edges = pin.edges_in(*window).len();
                (pin.duty_pct(*window), edges, freq(&pin, *window))
            });
            let values: Vec<f64> = seen.iter().filter_map(|s| s.0).collect();
            let shown = Shown::pick(Scale::Percent, Some(bounds), &values);
            let expected = format!(
                "a duty cycle of {}, {}",
                range(bounds, &shown, "%"),
                span(file, *window, true)
            );
            let observed = seen.map(|(pct, edges, f)| match pct {
                None => format!("nothing was recorded for {label}"),
                Some(0.0) => format!("{label} stayed off the whole time"),
                Some(100.0) => format!("{label} stayed on the whole time"),
                Some(p) if edges < 2 => format!("{label} was on {}% of the time", shown.s(p)),
                Some(p) => {
                    format!(
                        "a PWM signal at {} on {label}, duty {}%",
                        Hz::pick(None, &[f]).s(f),
                        shown.s(p)
                    )
                }
            });
            (expected, observed)
        }
        _ => return None,
    })
}

/// A frequency in Hz as a signal's words: "495 Hz", "1.2 kHz" from
/// 1000 Hz, one unit for every number of a check.
struct Hz {
    per: f64,
    unit: &'static str,
    shown: Shown,
}

impl Hz {
    fn pick(bounds: Option<&Bounds>, values: &[f64]) -> Self {
        let top = values
            .iter()
            .copied()
            .chain(bounds.into_iter().flat_map(|b| [b.min, b.max]).flatten())
            .fold(0.0, f64::max);
        let (per, unit) = if top >= 1000.0 {
            (1000.0, "kHz")
        } else {
            (1.0, "Hz")
        };
        let scaled = bounds.map(|b| Hz::scaled(b, per));
        let values: Vec<f64> = values.iter().map(|v| v / per).collect();
        Hz {
            per,
            unit,
            shown: Shown::pick(Scale::Rate, scaled.as_ref(), &values),
        }
    }

    fn scaled(b: &Bounds, per: f64) -> Bounds {
        Bounds {
            min: b.min.map(|v| v / per),
            max: b.max.map(|v| v / per),
        }
    }

    fn s(&self, hz: f64) -> String {
        // A value below 1000 Hz among bounds in kHz is said in Hz.
        if hz < 1000.0 && self.per > 1.0 {
            return Hz::pick(None, &[hz]).s(hz);
        }
        format!("{} {}", self.shown.s(hz / self.per), self.unit)
    }

    fn range(&self, b: &Bounds) -> String {
        range(
            &Hz::scaled(b, self.per),
            &self.shown,
            &format!(" {}", self.unit),
        )
    }
}

/// The duty cycle of each pulse of `widths` (s) at `rate` cycles a
/// second: "duty 50%", "duty 3 to 97%".
fn duty(widths: &[f64], rate: f64) -> String {
    let pct = |w: f64| (w * rate * 100.0).min(100.0);
    let lo = pct(widths.iter().copied().fold(f64::INFINITY, f64::min));
    let hi = pct(widths.iter().copied().fold(f64::NEG_INFINITY, f64::max));
    let shown = Shown::pick(Scale::Percent, None, &[lo, hi]);
    if shown.s(lo) == shown.s(hi) {
        format!("duty {}%", shown.s(lo))
    } else {
        format!("duty {} to {}%", shown.s(lo), shown.s(hi))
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

/// What a `serial_same` pattern compares, for the sentence: the words
/// before its group (`'code (\d{6})'` compares a code), else "value".
fn noun(pattern: &str) -> String {
    let head = pattern.split('(').next().unwrap_or_default().trim();
    let head = head.trim_start_matches('^').trim();
    if !head.is_empty() && head.chars().all(|c| c.is_ascii_alphabetic() || c == ' ') {
        head.to_lowercase()
    } else {
        "value".into()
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

pub(crate) fn trimmed(v: f64, decimals: usize) -> String {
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
    /// A period: to the hundredth of a second, to the tenth from 10 s.
    Period,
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
            Scale::Period if v >= 10.0 => 1,
            Scale::Period => 2,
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

/// The widths of high (or low) pulses, in seconds.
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

/// How far apart flashes started: "every 1.68 s", "every 0.98 to 1.02 s".
fn every(periods: &[f64], shown: &Shown) -> String {
    let lo = periods.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = periods.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if shown.s(lo) == shown.s(hi) {
        format!("every {} s", shown.s(lo))
    } else {
        format!("every {} to {} s", shown.s(lo), shown.s(hi))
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
    /// A press held long enough to be let go as a moment of its own: when
    /// it is let go.
    let_go_ms: Option<u64>,
    /// A let go: what a window after a held press follows.
    release: bool,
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
                let until = match hold_ms {
                    Some(hold) => Some(at_ms + hold),
                    None => file.setup[i + 1..].iter().find_map(|s| match s {
                        Setup::Release { pin: p, at_ms: t } if p == pin && t >= at_ms => Some(*t),
                        _ => None,
                    }),
                };
                out.push(Moment {
                    at_ms: *at_ms,
                    clause: format!("{l} is pressed"),
                    tap_end: false,
                    let_go_ms: until.filter(|t| t - at_ms >= TAP_MS),
                    release: false,
                });
                if let Some(hold) = hold_ms {
                    out.push(Moment {
                        at_ms: at_ms + hold,
                        clause: format!("{l} is let go"),
                        tap_end: *hold < TAP_MS,
                        let_go_ms: None,
                        release: true,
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
                    let_go_ms: None,
                    release: true,
                });
            }
            Setup::Set { pin, value, at_ms } => out.push(Moment {
                at_ms: *at_ms,
                clause: match value {
                    Some(value) => format!("{} is set to {}", file.label(pin), num(*value)),
                    None => format!("{} senses nothing", file.label(pin)),
                },
                tap_end: false,
                let_go_ms: None,
                release: false,
            }),
            Setup::Type { text, at_ms, .. } => out.push(Moment {
                at_ms: *at_ms,
                clause: typed(text),
                tap_end: false,
                let_go_ms: None,
                release: false,
            }),
        }
    }
    out.sort_by_key(|m| m.at_ms);
    out
}

/// "`stop` and Enter are typed", "`a` is typed": a line end at the end
/// of the text is Enter, any other control byte is written as its escape.
fn typed(text: &str) -> String {
    let body = text.trim_end_matches(['\r', '\n']);
    let shown: String = body.escape_debug().collect();
    match (shown.is_empty(), body.len() < text.len()) {
        (true, _) => "Enter is typed".into(),
        (false, true) => format!("`{shown}` and Enter are typed"),
        (false, false) => format!("`{shown}` is typed"),
    }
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
/// the 0.29 s after B1 is pressed at 0.7 s", "from 7.85 to 9.64 s, as B1
/// is pressed at 9.05 s and let go at 9.2 s" (a window that holds both
/// edges of a press names both, the press alone would hide the let go
/// the board may answer to), "from 7.85 to 9.64 s, after B1 is let go at
/// 6.2 s, as B1 is pressed at 9.05 s and let go at 9.2 s" (a window that
/// follows a let go names it first). `loose`: a window that
/// opens in the first 0.3 s after reset, with nothing before it, is said
/// as the first part of the run (a rate or a width, not a single moment).
pub(crate) fn span(file: &CheckFile, Window(a, b): Window, loose: bool) -> String {
    if let Some(l) = held(file, a, Some(b)) {
        return format!("while {l} is held down");
    }
    let ms = moments(file);
    if let Some(m) = ms
        .iter()
        .find(|m| m.at_ms > a && m.at_ms <= b && !m.tap_end)
    {
        let let_go = match m.let_go_ms {
            Some(t) if t <= b => format!(" and let go at {} s", secs(t)),
            _ => String::new(),
        };
        // A window after a held press is let go follows the let go, and
        // names it first, else the step inside it reads as what the window
        // answers to.
        let follows = match ms.iter().rev().find(|p| p.at_ms <= a && !p.tap_end) {
            Some(p) if p.release => format!(" after {} at {} s,", p.clause, secs(p.at_ms)),
            _ => String::new(),
        };
        return format!(
            "from {} to {} s,{follows} as {} at {} s{let_go}",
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

/// A window counted from the pin's first turn-on: "in the 0.3 s from
/// when LD2 first turns on", "from 0.2 to 0.79 s after LD2 first turns on".
pub(crate) fn from_turn_on(label: &str, Window(a, b): Window) -> String {
    if a == 0 {
        format!("in the {} s from when {label} first turns on", secs(b))
    } else {
        format!(
            "from {} to {} s after {label} first turns on",
            secs(a),
            secs(b)
        )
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

pub(crate) fn when_span(file: &CheckFile, when: When) -> String {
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
    let Some(start) = pin.level_from(a, b) else {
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

/// Whether a `serial_count` pattern matches only an empty line.
pub(crate) fn blank(pattern: &str) -> bool {
    matches!(pattern, "^$" | "^\\s*$" | "^ *$")
}

/// What a `serial_count` asks for: "3 lines that match "^Pressure"",
/// "one blank line", "no blank line".
fn lines_wanted(pattern: &str, b: &Bounds) -> String {
    let n = match (b.min, b.max) {
        (_, Some(0.0)) => "no".to_string(),
        (Some(lo), Some(hi)) if lo == hi && lo == 1.0 => "one".to_string(),
        (Some(lo), Some(hi)) if lo == hi => num(lo),
        (Some(0.0), Some(hi)) | (None, Some(hi)) => format!("at most {}", num(hi)),
        (Some(lo), Some(hi)) => format!("{} to {}", num(lo), num(hi)),
        (Some(lo), None) => format!("at least {}", num(lo)),
        (None, None) => "any number of".to_string(),
    };
    let one = matches!(n.as_str(), "no" | "one" | "at most 1" | "at least 1");
    match (blank(pattern), one) {
        (true, true) => format!("{n} blank line"),
        (true, false) => format!("{n} blank lines"),
        (false, true) => format!("{n} line that matches \"{pattern}\""),
        (false, false) => format!("{n} lines that match \"{pattern}\""),
    }
}

/// What a `serial_count` saw: how many lines matched, and when the first
/// and the last began.
fn lines_seen(rec: &Recording, pattern: &str, window: Window) -> String {
    let (found, any) = readings(rec, pattern, window);
    let what = if blank(pattern) {
        "blank line"
    } else {
        "matching line"
    };
    match &found[..] {
        [] if !any => "the program printed nothing".into(),
        [] => format!("the program printed no {what} in that time"),
        [(_, _, at)] => format!(
            "the program printed one {what}, at {} s",
            moment(*at, window)
        ),
        [(_, _, first), .., (_, _, last)] => format!(
            "the program printed {} {what}s, the first at {} s and the last at {} s",
            found.len(),
            moment(*first, window),
            moment(*last, window)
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

    const FLASH_EVERY: &str = "  - id: p\n    pin: user_led\n    period_ms: { min: 600, max: 1600 }\n    window_ms: [1000, 7000]\n";

    /// Flashes of 192 ms starting at each of `rises` (ms).
    fn flashes(rises: &[f64]) -> Vec<f64> {
        rises.iter().flat_map(|r| [*r, r + 192.0]).collect()
    }

    /// Rises every `period_ms` from `from` while before `to`.
    fn every_ms(from: f64, to: f64, period_ms: f64) -> Vec<f64> {
        let mut out = Vec::new();
        let mut t = from;
        while t < to {
            out.push(t);
            t += period_ms;
        }
        out
    }

    /// The status, the raw observed and the board words of one period check.
    fn period(f: &CheckFile, rises: &[f64]) -> (crate::CheckStatus, String, String) {
        let r = rec(led(&flashes(rises)), 9000);
        let v = crate::evaluate(f, &r).remove(0);
        assert_eq!(v.observed, words(f, &r).1);
        (v.status, v.observed_raw, v.observed)
    }

    #[test]
    fn a_period_is_from_one_flash_to_the_next() {
        use crate::CheckStatus::{Fail, Pass};
        let f = file("", FLASH_EVERY);
        assert_eq!(
            expected(&f, &f.checks[0]),
            "a new flash starts every 0.6 to 1.6 s, from 1 to 7 s after reset"
        );
        assert_eq!(
            crate::eval::expected(&f.checks[0]),
            "every period from rise to rise 600 to 1600 ms, at least 2 periods between 1000 and 7000 ms"
        );
        let status = |rises: &[f64]| period(&f, rises).0;
        // At the bounds, both ends included, a rise on the window's start.
        assert_eq!(status(&every_ms(1000.0, 8000.0, 600.0)), Pass);
        assert_eq!(status(&every_ms(1000.0, 8000.0, 1600.0)), Pass);
        // The 1600 ms phase that leaves the fewest whole periods inside.
        assert_eq!(status(&every_ms(2599.0, 8000.0, 1600.0)), Pass);
        // Just inside and just outside.
        assert_eq!(status(&every_ms(1100.0, 8000.0, 601.0)), Pass);
        assert_eq!(status(&every_ms(1100.0, 8000.0, 1599.0)), Pass);
        assert_eq!(
            period(&f, &every_ms(1100.0, 8000.0, 599.0)),
            (
                Fail,
                "a 599 ms period from the rise at 1100 ms".into(),
                "LD2 started a new flash every 0.599 s".into()
            )
        );
        assert_eq!(
            period(&f, &every_ms(1100.0, 8000.0, 1601.0)),
            (
                Fail,
                "a 1601 ms period from the rise at 1100 ms".into(),
                "LD2 started a new flash every 1.601 s".into()
            )
        );
        // The two cycles a rate over 6 s gets wrong.
        assert_eq!(
            period(&f, &every_ms(300.0, 8000.0, 610.0)),
            (
                Pass,
                "8 periods, 610 ms".into(),
                "LD2 started a new flash every 0.61 s".into()
            )
        );
        assert_eq!(
            period(&f, &every_ms(300.0, 8000.0, 1680.0)),
            (
                Fail,
                "a 1680 ms period from the rise at 1980 ms".into(),
                "LD2 started a new flash every 1.68 s".into()
            )
        );
    }

    #[test]
    fn a_period_check_says_what_kept_the_flashes_apart() {
        use crate::CheckStatus::{Fail, Pass};
        let f = file("", FLASH_EVERY);
        // Jitter inside the bounds passes and reads as a spread.
        let jitter: Vec<f64> = (0..8)
            .map(|i| 1050.0 + i as f64 * 1000.0 + if i % 2 == 0 { 0.0 } else { 50.0 })
            .collect();
        assert_eq!(
            period(&f, &jitter),
            (
                Pass,
                "5 periods, 950 to 1050 ms".into(),
                "LD2 started a new flash every 0.95 to 1.05 s".into()
            )
        );
        // One late flash in a jittery run is named.
        assert_eq!(
            period(&f, &[1100.0, 2100.0, 3050.0, 4750.0, 5700.0, 6650.0]),
            (
                Fail,
                "a 1700 ms period from the rise at 3050 ms".into(),
                "LD2 started a new flash every 0.95 to 1.7 s; the one at 4.75 s came 1.7 s after the one before"
                    .into()
            )
        );
        // No edges, and a single one either way.
        assert_eq!(
            period(&f, &[]),
            (
                Fail,
                "no level changes".into(),
                "LD2 never changed: it stayed off".into()
            )
        );
        let r = rec(led(&[2300.0]), 9000);
        let v = crate::evaluate(&f, &r).remove(0);
        assert_eq!(
            (v.status, v.observed_raw.as_str(), v.observed.as_str()),
            (
                Fail,
                "1 rise, at 2300 ms",
                "only one flash started in that time, at 2.3 s"
            )
        );
        let r = rec(led(&[500.0, 2300.0]), 9000);
        let v = crate::evaluate(&f, &r).remove(0);
        assert_eq!(
            (v.status, v.observed_raw.as_str(), v.observed.as_str()),
            (
                Fail,
                "no rise",
                "LD2 never turned on in that time: it turned off at 2.3 s"
            )
        );
        // A period that straddles an end is not judged, but a stretch
        // without a flash longer than max is.
        assert_eq!(
            status_of(
                &f,
                &[1700.0, 2700.0, 3700.0, 4700.0, 5700.0, 6700.0, 9500.0]
            ),
            Pass
        );
        assert_eq!(
            status_of(&f, &[0.0, 1500.0, 2500.0, 3500.0, 4500.0, 5500.0, 6500.0]),
            Pass
        );
        assert_eq!(
            period(&f, &[1000.0, 2000.0, 3000.0, 4000.0, 5000.0, 7200.0]),
            (
                Fail,
                "no rise from 5000 to 7000 ms".into(),
                "LD2 started a new flash every 1 s until 5 s, then none for 2 s".into()
            )
        );
        assert_eq!(
            period(&f, &[2700.0, 3700.0, 4700.0, 5700.0, 6700.0]),
            (
                Fail,
                "no rise from 1000 to 2700 ms".into(),
                "LD2 started no flash until 2.7 s, 1.7 s into that time".into()
            )
        );
        // Every stretch at max, yet fewer periods than the window holds.
        let few = file(
            "",
            "  - id: p\n    pin: user_led\n    period_ms: { max: 1600 }\n    window_ms: [0, 6400]\n",
        );
        assert_eq!(
            expected(&few, &few.checks[0]),
            "a new flash starts within 1.6 s of the one before, in the first 6.4 s"
        );
        assert_eq!(
            period(&few, &[1600.0, 3200.0, 4800.0]),
            (
                Fail,
                "2 periods, at least 3 wanted".into(),
                "only 3 flashes started in that time, every 1.6 s".into()
            )
        );
    }

    fn status_of(f: &CheckFile, rises: &[f64]) -> crate::CheckStatus {
        period(f, rises).0
    }

    const BEAT_EVERY: &str = "  - id: r2-beat\n    pin: user_led\n    period_ms: { min: 800, max: 2000 }\n    rises: 2\n    window_ms: [1000, 7000]\n";

    /// A heartbeat every `beat_ms` from `from` to 9 s: 80 ms on, 120 ms
    /// off, 80 ms on, then the pause. Level-change times in ms.
    fn beats(from: f64, beat_ms: f64) -> Vec<f64> {
        let mut out = Vec::new();
        let mut t = from;
        while t < 9000.0 {
            out.extend([t, t + 80.0, t + 200.0, t + 280.0]);
            t += beat_ms;
        }
        out
    }

    /// The status, the raw observed and the board words of the first check.
    fn first(f: &CheckFile, r: &Recording) -> (crate::CheckStatus, String, String) {
        let v = crate::evaluate(f, r).remove(0);
        assert_eq!(v.observed, words(f, r).1);
        (v.status, v.observed_raw, v.observed)
    }

    #[test]
    fn a_beat_is_from_one_flash_to_the_same_flash_of_the_next_beat() {
        use crate::CheckStatus::{Fail, Pass};
        let f = file("", BEAT_EVERY);
        assert_eq!(
            expected(&f, &f.checks[0]),
            "a new beat of 2 flashes starts every 0.8 to 2 s, from 1 to 7 s after reset"
        );
        assert_eq!(
            crate::eval::expected(&f.checks[0]),
            "every period from a rise to the 2nd rise after it 800 to 2000 ms, at least 4 periods between 1000 and 7000 ms"
        );
        let beat = |from: f64, ms: f64| first(&f, &rec(led(&beats(from, ms)), 9000));
        // Both bounds, edge-exact, at every phase of the beat in the window.
        for phase in (0..2000).step_by(10) {
            let from = 2.0 + phase as f64;
            assert_eq!(beat(from, 800.0).0, Pass, "800 ms from {from}");
            assert_eq!(beat(from, 2000.0).0, Pass, "2000 ms from {from}");
            assert_eq!(beat(from, 799.0).0, Fail, "799 ms from {from}");
            assert_eq!(beat(from, 2001.0).0, Fail, "2001 ms from {from}");
        }
        assert_eq!(
            beat(1.6, 1300.0),
            (
                Pass,
                "8 periods, 1300 ms".into(),
                "LD2 started a new beat every 1.3 s".into()
            )
        );
        assert_eq!(
            beat(1.6, 2100.0),
            (
                Fail,
                "a 2100 ms period from the rise at 2101.6 ms to the 2nd after it".into(),
                "LD2 started a new beat every 2.1 s".into()
            )
        );
        assert_eq!(
            beat(1.6, 750.0),
            (
                Fail,
                "a 750 ms period from the rise at 1501.6 ms to the 2nd after it".into(),
                "LD2 started a new beat every 0.75 s".into()
            )
        );
        // One beat only: no whole period.
        let one = rec(led(&[3000.0, 3080.0, 3200.0, 3280.0]), 9000);
        assert_eq!(
            first(&f, &one),
            (
                Fail,
                "2 rises, the first at 3000 ms".into(),
                "only 2 flashes started in that time, the first at 3 s".into()
            )
        );
        // Beats that stop: the stretch after the last flash is said.
        let stop: Vec<f64> = beats(1000.0, 1300.0)
            .into_iter()
            .filter(|t| *t < 4000.0)
            .collect();
        assert_eq!(
            first(&f, &rec(led(&stop), 9000)),
            (
                Fail,
                "no rise from 3800 to 7000 ms".into(),
                "LD2 started a new beat every 1.3 s until 3.8 s, then no flash for 3.2 s".into()
            )
        );
        let hint = crate::hints::advice(&f, &f.checks[0]);
        assert!(
            hint.starts_with("A new beat starts every 2 times LD2 turns on"),
            "{hint}"
        );
    }

    const PAIR: &str = "  - id: r2-pair\n    pin: user_led\n    edge_count: { min: 3 }\n    window_ms: [0, 300]\n    from_first_rise: true\n";

    #[test]
    fn a_window_from_the_first_turn_on_moves_with_it() {
        use crate::CheckStatus::{Fail, Pass};
        let f = file("", PAIR);
        assert_eq!(
            expected(&f, &f.checks[0]),
            "turns on or off at least 3 times, in the 0.3 s from when LD2 first turns on"
        );
        assert_eq!(
            crate::eval::expected(&f.checks[0]),
            "at least 3 level changes between 0 and 300 ms after the first rise"
        );
        // The second pulse at 300 ms from the first is in, at 301 it is out.
        let pair = |from: f64, gap: f64| {
            let t = vec![from, from + 80.0, from + gap, from + gap + 80.0];
            first(&f, &rec(led(&t), 3000))
        };
        assert_eq!(pair(1.6, 300.0).0, Pass);
        assert_eq!(
            pair(1.6, 301.0),
            (
                Fail,
                "2 level changes, the first at 1.6 ms".into(),
                "LD2 changed 2 times: on at 0 s, off at 0.08 s".into()
            )
        );
        // A program that starts with the pause passes all the same.
        assert_eq!(
            pair(901.6, 200.0),
            (
                Pass,
                "4 level changes, the first at 901.6 ms".into(),
                "LD2 changed 4 times, the first turning on at 0.9 s".into()
            )
        );
        // A first recorded level that is on is the first turn-on.
        let on_first = rec(
            vec![
                Event::reset(0),
                Event::pin(1555, "user_led", Level::High),
                Event::pin(81_555, "user_led", Level::Low),
                Event::pin(201_555, "user_led", Level::High),
            ],
            3000,
        );
        assert_eq!(first(&f, &on_first).0, Pass);
        // No turn-on at all.
        assert_eq!(
            first(&f, &rec(led(&[]), 3000)),
            (
                Fail,
                "no rise".into(),
                "LD2 never changed: it stayed off".into()
            )
        );
        let later = file(
            "",
            "  - id: r2-pause\n    pin: user_led\n    edge_count: { min: 4, max: 4 }\n    window_ms: [200, 790]\n    from_first_rise: true\n",
        );
        assert_eq!(
            expected(&later, &later.checks[0]),
            "turns on or off 4 times, from 0.2 to 0.79 s after LD2 first turns on"
        );
    }

    #[test]
    fn a_window_that_opens_before_the_first_level_starts_from_it() {
        use crate::CheckStatus::{Fail, Pass};
        // The program sets LD2 up 1.555 ms after reset, off.
        let late = |changes: &[(u64, Level)]| {
            let mut events = vec![Event::reset(0), Event::pin(1555, "user_led", Level::Low)];
            events.extend(changes.iter().map(|(t, l)| Event::pin(*t, "user_led", *l)));
            rec(events, 3000)
        };
        let still = late(&[]);
        for asserts in [
            "  - id: c\n    pin: user_led\n    edge_count: { min: 3 }\n    window_ms: [0, 360]\n",
            "  - id: c\n    pin: user_led\n    toggles_per_s: { min: 1 }\n    window_ms: [0, 360]\n",
            "  - id: c\n    pin: user_led\n    pulse_width_ms: { min: 40 }\n    window_ms: [0, 360]\n",
            "  - id: c\n    pin: user_led\n    period_ms: { max: 100 }\n    window_ms: [0, 360]\n",
        ] {
            let f = file("", asserts);
            assert_eq!(
                first(&f, &still).2,
                "LD2 never changed: it stayed off",
                "{asserts}"
            );
        }
        let duty = file(
            "",
            "  - id: d\n    pin: user_led\n    duty_pct: { max: 10 }\n    window_ms: [0, 360]\n",
        );
        assert_eq!(
            first(&duty, &still),
            (
                Pass,
                "high 0% of the time".into(),
                "LD2 stayed off the whole time".into()
            )
        );
        let off = file(
            "",
            "  - id: o\n    pin: user_led\n    is: low\n    between_ms: [0, 500]\n",
        );
        assert_eq!(
            first(&off, &still),
            (
                Pass,
                "low for the whole window".into(),
                "LD2 stayed off the whole time".into()
            )
        );
        let on = file(
            "",
            "  - id: o\n    pin: user_led\n    is: high\n    between_ms: [0, 500]\n",
        );
        assert_eq!(
            first(&on, &late(&[(100_000, Level::High)])),
            (
                Fail,
                "low at 0 ms".into(),
                "LD2 was still off at 0 s".into()
            )
        );
        // A first level after the window closes is still nothing.
        let f = file(
            "",
            "  - id: c\n    pin: user_led\n    edge_count: { min: 1 }\n    window_ms: [0, 1]\n",
        );
        assert_eq!(first(&f, &still).2, "nothing was recorded for LD2");
        assert_eq!(first(&duty, &rec(vec![Event::reset(0)], 3000)).0, Fail);
    }

    #[test]
    fn a_title_reads_as_the_lesson_page_names_the_check() {
        let f = file("", FLASH_EVERY);
        assert_eq!(title(&f, "r2-beat-is-0-8-to-2-s"), "R2: beat is 0.8 to 2 s");
        assert_eq!(
            title(&f, "r1-pulse-is-40-to-200-ms"),
            "R1: pulse is 40 to 200 ms"
        );
        assert_eq!(title(&f, "r3-ld2-on-while-held"), "R3: LD2 on while held");
        assert_eq!(title(&f, "led-on-through-hold"), "Led on through hold");
        assert_eq!(title(&f, "r12"), "R12");
        assert_eq!(title(&f, "a-1-2-3"), "A 1.2 3");
        let v = crate::evaluate(&f, &rec(led(&[]), 9000)).remove(0);
        assert_eq!((v.id.as_str(), v.title.as_str()), ("p", "P"));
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

    /// A PWM line: `period_ms` periods, high for `high(i)` ms in period i,
    /// from `from` to `to` ms.
    fn pwm(from: f64, to: f64, period_ms: f64, high: impl Fn(usize) -> f64) -> Vec<f64> {
        let mut out = Vec::new();
        let (mut t, mut i) = (from, 0);
        while t + period_ms <= to {
            let h = high(i);
            if h > 0.0 {
                out.extend([t, t + h]);
            }
            t += period_ms;
            i += 1;
        }
        out
    }

    #[test]
    fn a_fast_line_is_said_as_a_signal_not_as_blinks() {
        // 1 kHz with the duty climbing 3% a period, then a fixed 50%.
        let sweep = |i: usize| ((i % 33) as f64 * 0.03).max(0.03);
        let line = rec(led(&pwm(0.0, 2000.0, 1.0, sweep)), 2000);
        let rate = file(
            "",
            "  - id: r1\n    pin: user_led\n    toggles_per_s: { min: 1800, max: 2200 }\n    window_ms: [100, 900]\n",
        );
        assert_eq!(
            words(&rate, &line),
            (
                "a PWM signal at 0.9 to 1.1 kHz, in the first 0.9 s".into(),
                "a PWM signal at 1 kHz on LD2, duty 3 to 96%".into()
            )
        );
        let slow = rec(led(&pwm(0.0, 2000.0, 2.2, |_| 1.1)), 2000);
        assert_eq!(
            words(&rate, &slow).1,
            "a PWM signal at 455 Hz on LD2, duty 50%"
        );
        assert_eq!(
            crate::evaluate(&rate, &slow).remove(0).status,
            crate::CheckStatus::Fail
        );
        // The other checks on that pin read as the signal too.
        let more = file(
            "",
            "  - id: r1\n    pin: user_led\n    toggles_per_s: { min: 1800, max: 2200 }\n    window_ms: [100, 900]\n  - id: r2\n    pin: user_led\n    duty_pct: { min: 40, max: 60 }\n    window_ms: [100, 900]\n  - id: r3\n    pin: user_led\n    pulse_width_ms: { min: 0.4, max: 0.6 }\n    window_ms: [100, 900]\n",
        );
        let half = rec(led(&pwm(0.0, 2000.0, 1.0, |_| 0.5)), 2000);
        let v = crate::evaluate(&more, &half);
        assert_eq!(
            v[1].expected,
            "a duty cycle of 40 to 60%, in the first 0.9 s"
        );
        assert_eq!(v[1].observed, "a PWM signal at 1 kHz on LD2, duty 50%");
        assert_eq!(
            v[2].expected,
            "high for 0.4 to 0.6 ms each period, in the first 0.9 s"
        );
        assert_eq!(
            v[2].observed,
            "a PWM signal at 1 kHz on LD2, high for 0.5 ms"
        );
        let wide = rec(led(&pwm(0.0, 2000.0, 1.0, |_| 0.8)), 2000);
        let v = crate::evaluate(&more, &wide);
        assert_eq!(v[1].status, crate::CheckStatus::Fail);
        assert_eq!(v[1].observed, "a PWM signal at 1 kHz on LD2, duty 80%");
        assert_eq!(
            v[2].observed,
            "a PWM signal at 1 kHz on LD2, high for 0.8 ms"
        );
        // A line held still is still said as a level.
        let off = rec(led(&[]), 2000);
        assert_eq!(
            crate::evaluate(&more, &off)[1].observed,
            "LD2 stayed off the whole time"
        );
    }

    #[test]
    fn a_servo_line_is_said_in_ms_high_each_period() {
        let f = file(
            "",
            "  - id: r1\n    pin: user_led\n    toggles_per_s: { min: 95, max: 105 }\n    window_ms: [0, 1000]\n  - id: r2\n    pin: user_led\n    pulse_width_ms: { min: 0.9, max: 1.15 }\n    window_ms: [0, 200]\n",
        );
        let sweep = rec(
            led(&pwm(0.0, 1000.0, 20.0, |i| 1.0 + i as f64 * 0.01)),
            1000,
        );
        let v = crate::evaluate(&f, &sweep);
        assert_eq!(
            v[0].expected,
            "a PWM signal at 48 to 52 Hz, in the first 1 s"
        );
        assert_eq!(v[0].observed, "a PWM signal at 50 Hz on LD2, duty 5 to 7%");
        assert_eq!(
            v[1].expected,
            "high for 0.9 to 1.15 ms each period, in the first 0.2 s"
        );
        assert_eq!(v[1].status, crate::CheckStatus::Pass);
        assert_eq!(
            v[1].observed,
            "a PWM signal at 50 Hz on LD2, high for 1 to 1.09 ms"
        );
        let late = rec(
            led(&pwm(0.0, 1000.0, 20.0, |i| 1.1 + i as f64 * 0.01)),
            1000,
        );
        let v = crate::evaluate(&f, &late);
        assert_eq!(v[1].status, crate::CheckStatus::Fail);
        assert_eq!(
            v[1].observed,
            "a PWM signal at 50 Hz on LD2, high for 1.1 to 1.19 ms; the one at 0.12 s was high for 1.16 ms"
        );
    }

    #[test]
    fn a_tone_is_said_as_a_frequency_and_its_period() {
        let f = file(
            "",
            "  - id: r1\n    pin: user_led\n    period_ms: { min: 2.9, max: 3.15 }\n    window_ms: [100, 400]\n",
        );
        assert_eq!(
            expected(&f, &f.checks[0]),
            "a PWM signal with a period of 2.9 to 3.15 ms (317 to 345 Hz), in the first 0.4 s"
        );
        let e = rec(led(&pwm(0.0, 500.0, 3.03, |_| 1.515)), 500);
        let v = crate::evaluate(&f, &e).remove(0);
        assert_eq!(v.status, crate::CheckStatus::Pass);
        assert_eq!(v.observed, "a PWM signal at 330 Hz on LD2, period 3.03 ms");
        let g = rec(led(&pwm(0.0, 500.0, 2.55, |_| 1.275)), 500);
        let v = crate::evaluate(&f, &g).remove(0);
        assert_eq!(v.status, crate::CheckStatus::Fail);
        assert_eq!(v.observed, "a PWM signal at 392 Hz on LD2, period 2.55 ms");
        let none = rec(led(&[]), 500);
        assert_eq!(
            crate::evaluate(&f, &none)[0].observed,
            "LD2 never changed: it stayed off"
        );
    }

    #[test]
    fn a_slow_line_keeps_its_blinks_even_when_a_run_goes_fast() {
        let f = file(
            "",
            "  - id: r\n    pin: user_led\n    toggles_per_s: { min: 7, max: 9 }\n    window_ms: [250, 690]\n  - id: w\n    pin: user_led\n    duty_pct: { min: 40, max: 60 }\n    window_ms: [250, 690]\n",
        );
        let fast = rec(led(&pwm(0.0, 1000.0, 1.0, |_| 0.5)), 1000);
        let v = crate::evaluate(&f, &fast);
        assert_eq!(
            v[0].observed,
            "LD2 blinked about 1001 times a second (on for 0.0005 s each time)"
        );
        assert_eq!(
            v[1].expected,
            "on 40 to 60% of the time, in the first 0.69 s"
        );
        assert_eq!(v[1].observed, "LD2 was on 50% of the time");
    }

    #[test]
    fn a_window_that_holds_a_press_and_its_let_go_names_both() {
        let at = |setup: &str, w: &str| {
            let f = file(
                setup,
                &format!(
                    "  - id: c\n    pin: user_led\n    edge_count: {{ min: 4, max: 4 }}\n    window_ms: {w}\n"
                ),
            );
            expected(&f, &f.checks[0])
        };
        let held = "setup:\n  - press: user_button\n    at_ms: 9050\n    hold_ms: 150\n";
        assert_eq!(
            at(held, "[7850, 9640]"),
            "turns on or off 4 times, from 7.85 to 9.64 s, as B1 is pressed at 9.05 s and let go at 9.2 s"
        );
        // A release of its own is the same let go.
        let released = "setup:\n  - press: user_button\n    at_ms: 9050\n  - release: user_button\n    at_ms: 9200\n";
        assert_eq!(at(released, "[7850, 9640]"), at(held, "[7850, 9640]"));
        // Only the let go in the window: it alone.
        assert_eq!(
            at(held, "[9100, 9640]"),
            "turns on or off 4 times, from 9.1 to 9.64 s, as B1 is let go at 9.2 s"
        );
        // Let go after the window: the press alone, as before.
        assert_eq!(
            at(held, "[7850, 9150]"),
            "turns on or off 4 times, from 7.85 to 9.15 s, as B1 is pressed at 9.05 s"
        );
        // A short tap is still one moment, its press.
        let tap = "setup:\n  - press: user_button\n    at_ms: 9050\n    hold_ms: 50\n";
        assert_eq!(
            at(tap, "[7850, 9640]"),
            "turns on or off 4 times, from 7.85 to 9.64 s, as B1 is pressed at 9.05 s"
        );
    }

    #[test]
    fn a_window_after_a_held_press_names_its_let_go_first() {
        let at = |setup: &str, w: &str| {
            let f = file(
                setup,
                &format!(
                    "  - id: c\n    pin: user_led\n    edge_count: {{ min: 4, max: 4 }}\n    window_ms: {w}\n"
                ),
            );
            expected(&f, &f.checks[0])
        };
        let two = "setup:\n  - press: user_button\n    at_ms: 6050\n    hold_ms: 150\n  - press: user_button\n    at_ms: 9050\n    hold_ms: 150\n";
        assert_eq!(
            at(two, "[7850, 9640]"),
            "turns on or off 4 times, from 7.85 to 9.64 s, after B1 is let go at 6.2 s, as B1 is pressed at 9.05 s and let go at 9.2 s"
        );
        // With nothing inside, the let go alone, as before.
        assert_eq!(
            at(two, "[7850, 9000]"),
            "turns on or off 4 times, from 7.85 to 9 s, after B1 is let go at 6.2 s"
        );
        // A release step is the same let go.
        let released = "setup:\n  - press: user_button\n    at_ms: 6050\n  - release: user_button\n    at_ms: 6200\n  - press: user_button\n    at_ms: 9050\n    hold_ms: 150\n";
        assert_eq!(at(released, "[7850, 9640]"), at(two, "[7850, 9640]"));
        // A tap before the window is not a hold: the press inside alone.
        let taps = "setup:\n  - press: user_button\n    at_ms: 6050\n    hold_ms: 50\n  - press: user_button\n    at_ms: 9050\n    hold_ms: 50\n";
        assert_eq!(
            at(taps, "[7850, 9640]"),
            "turns on or off 4 times, from 7.85 to 9.64 s, as B1 is pressed at 9.05 s"
        );
        // A press still held into the window: its let go alone.
        let long = "setup:\n  - press: user_button\n    at_ms: 7000\n    hold_ms: 2200\n";
        assert_eq!(
            at(long, "[7850, 9640]"),
            "turns on or off 4 times, from 7.85 to 9.64 s, as B1 is let go at 9.2 s"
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

    /// Two Rates' slow and fast windows, each timed on and off.
    const TWO_RATES: &str = "timeout_ms: 14800\nlabels:\n  user_led: LD2\nassert:
  - id: r1-on-about-1-s
    pin: user_led
    pulse_width_ms: { min: 800, max: 1300 }
    window_ms: [300, 5500]
  - id: r1-off-as-long-as-on
    pin: user_led
    off_time_ms: { min: 800, max: 1200 }
    window_ms: [300, 5500]
    hint: \"LD2 should be off about as long as it is on.\"
  - id: r2-on-about-0-2-s
    pin: user_led
    pulse_width_ms: { min: 160, max: 260 }
    window_ms: [6600, 8800]
  - id: r2-off-as-long-as-on
    pin: user_led
    off_time_ms: { min: 160, max: 240 }
    window_ms: [6600, 8800]
";

    /// LD2 on `slow_on` and off `slow_off` ms to 5.5 s, then on `fast_on`
    /// and off `fast_off`.
    fn two_rates(slow_on: f64, slow_off: f64, fast_on: f64, fast_off: f64) -> Recording {
        let mut times = Vec::new();
        let mut t = 0.0;
        while t < 5500.0 {
            times.extend([t, t + slow_on]);
            t += slow_on + slow_off;
        }
        let mut t = 6500.0;
        while t < 9000.0 {
            times.extend([t, t + fast_on]);
            t += fast_on + fast_off;
        }
        times.retain(|&t| t > 0.0);
        let mut events = led(&[]);
        events.push(Event::pin(0, "user_led", Level::High));
        let mut level = Level::High;
        for t in times {
            level = if level == Level::Low {
                Level::High
            } else {
                Level::Low
            };
            events.push(Event::pin((t * MS_US) as u64, "user_led", level));
        }
        rec(events, 14800)
    }

    #[test]
    fn an_off_time_catches_a_blink_off_longer_or_shorter_than_on() {
        use crate::CheckStatus::{Fail, Pass};
        let f = CheckFile::parse(TWO_RATES).unwrap();
        let status = |r: &Recording| -> Vec<(String, crate::CheckStatus)> {
            crate::evaluate(&f, r)
                .into_iter()
                .map(|v| (v.id, v.status))
                .collect()
        };
        let all = |s: crate::CheckStatus| -> Vec<(String, crate::CheckStatus)> {
            f.checks.iter().map(|c| (c.id.clone(), s)).collect()
        };
        // On as long as off passes, and so does a little either way.
        assert_eq!(status(&two_rates(1000.0, 1000.0, 200.0, 200.0)), all(Pass));
        assert_eq!(status(&two_rates(900.0, 1150.0, 180.0, 230.0)), all(Pass));
        // 75/25: on 1.5 s, off 0.5 s; fast on 0.3 s, off 0.1 s.
        let duty_75 = status(&two_rates(1500.0, 500.0, 300.0, 100.0));
        assert_eq!(duty_75, all(Fail));
        // Off 1.3 times as long as on: the on times pass, the off times fail.
        let off_long = status(&two_rates(1000.0, 1300.0, 200.0, 260.0));
        assert_eq!(
            off_long,
            [
                ("r1-on-about-1-s".to_string(), Pass),
                ("r1-off-as-long-as-on".to_string(), Fail),
                ("r2-on-about-0-2-s".to_string(), Pass),
                ("r2-off-as-long-as-on".to_string(), Fail),
            ]
        );
        // A run whose duty_pct was 38 to 62% passes that, and fails this.
        let v = crate::evaluate(&f, &two_rates(1000.0, 1300.0, 200.0, 260.0));
        let off = &v[1];
        assert_eq!(
            off.expected_raw,
            "every low stretch 800 to 1200 ms long between 300 and 5500 ms"
        );
        assert_eq!(off.observed_raw, "a 1300 ms low stretch at 1000 ms");
        assert_eq!(
            off.expected,
            "off for 0.8 to 1.2 s each time, in the first 5.5 s"
        );
        assert_eq!(off.observed, "LD2 stayed off 1.3 s between flashes");
        assert_eq!(
            off.hint.as_deref(),
            Some("LD2 should be off about as long as it is on.")
        );
        let v = crate::evaluate(&f, &two_rates(1500.0, 500.0, 300.0, 100.0));
        assert_eq!(v[1].observed, "LD2 stayed off 0.5 s between flashes");
        assert_eq!(v[3].observed, "LD2 stayed off 0.1 s between flashes");
        let v = crate::evaluate(&f, &two_rates(1000.0, 1000.0, 200.0, 200.0));
        assert_eq!(v[1].observed_raw, "2 low stretches, 1000 ms");
        assert_eq!(v[1].observed, "LD2 stayed off 1 s between flashes");
    }

    #[test]
    fn an_off_time_says_how_long_the_pin_was_off() {
        let f = file(
            "",
            "  - id: o\n    pin: user_led\n    off_time_ms: { min: 100, max: 200 }\n    window_ms: [250, 2500]\n",
        );
        assert_eq!(
            expected(&f, &f.checks[0]),
            "off for 0.1 to 0.2 s each time, in the first 2.5 s"
        );
        // Off once, between two flashes.
        assert_eq!(
            first(&f, &rec(led(&[300.0, 400.0, 550.0, 650.0]), 3000)),
            (
                crate::CheckStatus::Pass,
                "1 low stretch, 150 ms".into(),
                "LD2 was off once, for 0.15 s from 0.4 s".into()
            )
        );
        // On, then off to the end: never off and then on again.
        assert_eq!(
            words(&f, &rec(led(&[300.0, 400.0]), 3000)).1,
            "LD2 was never off and then on again in that time: it changed 2 times: on at 0.3 s, off at 0.4 s"
        );
        assert_eq!(
            words(&f, &rec(led(&[]), 3000)).1,
            "LD2 never changed: it stayed off"
        );
        // Lengths that differ name the one out of bounds.
        let mixed = rec(led(&[300.0, 400.0, 550.0, 650.0, 1600.0, 1700.0]), 3000);
        assert_eq!(
            first(&f, &mixed),
            (
                crate::CheckStatus::Fail,
                "a 950 ms low stretch at 650 ms".into(),
                "LD2 stayed off 0.15 to 0.95 s between flashes; the one from 0.65 s was 0.95 s"
                    .into()
            )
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
    fn a_line_count_says_how_many_and_when() {
        let lines = |texts: &[(u64, &str)]| {
            let mut e = vec![Event::reset(0)];
            e.extend(texts.iter().map(|(t, s)| Event::serial(t * 1000, s)));
            rec(e, 5000)
        };
        let rate = file(
            "",
            "  - id: r\n    serial_count: '^Pressure'\n    count: { min: 3, max: 3 }\n    window_ms: [500, 3500]\n",
        );
        assert_eq!(
            expected(&rate, &rate.checks[0]),
            "prints 3 lines that match \"^Pressure\", from 0.5 to 3.5 s after reset"
        );
        let readings = lines(&[
            (10, "Pressure = 1 Pa\r\n"),
            (1020, "Pressure = 2 Pa\r\n"),
            (2030, "Pressure = 3 Pa\r\n"),
            (3040, "Pressure = 4 Pa\r\n"),
        ]);
        assert_eq!(
            words(&rate, &readings).1,
            "the program printed 3 matching lines, the first at 1.02 s and the last at 3.04 s"
        );
        assert_eq!(
            words(&rate, &lines(&[(10, "Pressure = 1 Pa\r\n")])).1,
            "the program printed no matching line in that time"
        );
        assert_eq!(words(&rate, &lines(&[])).1, "the program printed nothing");
        let gap = file(
            "",
            "  - id: g\n    serial_count: '^$'\n    count: { min: 1, max: 1 }\n    window_ms: [0, 4300]\n",
        );
        assert_eq!(
            expected(&gap, &gap.checks[0]),
            "prints one blank line, in the first 4.3 s"
        );
        assert_eq!(
            words(&gap, &lines(&[(10, "Pressure = 1 Pa\r\n"), (4070, "\r\n")])).1,
            "the program printed one blank line, at 4.07 s"
        );
        let wanted = |b: &str| {
            let f = file(
                "",
                &format!(
                    "  - id: g\n    serial_count: '^$'\n    count: {b}\n    window_ms: [0, 1000]\n"
                ),
            );
            expected(&f, &f.checks[0])
        };
        assert_eq!(
            wanted("{ max: 0 }"),
            "prints no blank line, in the first 1 s"
        );
        assert_eq!(
            wanted("{ min: 2 }"),
            "prints at least 2 blank lines, in the first 1 s"
        );
        assert_eq!(
            wanted("{ max: 4 }"),
            "prints at most 4 blank lines, in the first 1 s"
        );
        assert_eq!(
            wanted("{ min: 2, max: 4 }"),
            "prints 2 to 4 blank lines, in the first 1 s"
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
