//! Judging a recording that does not hold every change: stretches of a
//! pin the venue could not record change by change (`capture.lost`), and
//! a recording cut short before the check's timeout (`capture.cut`).
//!
//! A lost stretch carries how many times the pin changed in it, when the
//! venue said. A check over it is judged only where that count, with the
//! changes recorded around it, already decides it: more changes than the
//! check allows, a level that does not hold, or at least as many changes
//! as a check with only a minimum asks for. Anything else over a lost
//! stretch (an exact count, a pulse width, a period, a share of time on)
//! is not judged, and says why.
//!
//! In a recording cut short, a check whose time is not over by the cut is
//! judged only when what was recorded already decides it, the same way;
//! the rest are not judged, and are what [`decided`] waits for.

use ter_telemetry::{Decision, Lost, Recording};

use crate::eval::{
    MS, Periods, Pin, Spread, counted, judge, num, outside, periods, readings, state_values,
    verdicts,
};
use crate::spec::{Check, CheckFile, Measure, What, When, Window};
use crate::{CheckStatus, words};

/// A serial line is said to ter a little after the board prints it: a
/// serial check in a recording cut short is judged only this long after
/// its time is over.
const SERIAL_MARGIN_US: u64 = 1_000_000;
/// A pin whose last lost stretch ends this close to the cut is still
/// changing too fast to read at the cut.
const FLOODING_US: u64 = 50_000;
/// Lost stretches this close are one stretch, in what is said: the
/// changes read one by one where the venue's pieces meet leave short
/// gaps in a pin that never stopped changing.
const JOIN_US: u64 = 50_000;

/// What the lost stretches or a cut make of a check, when they change
/// what the recording alone would say.
pub(crate) struct Special {
    pub(crate) status: CheckStatus,
    pub(crate) expected: Option<String>,
    pub(crate) observed: String,
    pub(crate) observed_raw: String,
    /// Not judged yet: more of the run could decide it.
    pub(crate) pending: bool,
}

/// What the checks make of a recording so far: [`Decision::Done`] once
/// every check is decided, or once one failed and each check still open
/// is on a pin that changes too fast to read at the cut (so running on
/// would leave it as undecided); [`Decision::Failed`] when one failed and
/// others are still open; else [`Decision::Open`].
pub fn decided(file: &CheckFile, rec: &Recording) -> Decision {
    let all = verdicts(file, rec);
    let pending: Vec<&Check> = file
        .checks
        .iter()
        .zip(&all)
        .filter(|(_, (_, pending))| *pending)
        .map(|(c, _)| c)
        .collect();
    if pending.is_empty() {
        return Decision::Done;
    }
    if !all.iter().any(|(v, _)| v.status == CheckStatus::Fail) {
        return Decision::Open;
    }
    let end = rec.capture.end_us;
    let flooding = |check: &Check| {
        let (a, _) = span_us(file, check, rec);
        check.pin().is_some_and(|pin| {
            a <= end
                && rec
                    .capture
                    .lost
                    .iter()
                    .any(|l| l.pin == pin && l.to_us + FLOODING_US >= end)
        })
    };
    if pending.iter().all(|c| flooding(c)) {
        Decision::Done
    } else {
        Decision::Failed
    }
}

/// The span of time a check looks at, in µs.
fn span_us(file: &CheckFile, check: &Check, rec: &Recording) -> (u64, u64) {
    let timeout = file.timeout_ms * MS;
    let when = |w: When| match w {
        When::Within(b) => (0, b * MS),
        When::After(a) => (a * MS, timeout.max(a * MS)),
        When::Between(a, b) => (a * MS, b * MS),
    };
    let window = |Window(a, b): Window| (a * MS, b * MS);
    match &check.what {
        What::SerialContains { when: w, .. } | What::Is { when: w, .. } => when(*w),
        What::EdgeCount {
            pin,
            window: w,
            from_first_rise: true,
            ..
        } => match Pin::of(rec, pin).first_rise() {
            Some(r) => (r + w.0 * MS, r + w.1 * MS),
            None => (0, timeout),
        },
        What::TogglesPerS { window: w, .. }
        | What::EdgeCount { window: w, .. }
        | What::PulseWidthMs { window: w, .. }
        | What::OffTimeMs { window: w, .. }
        | What::PeriodMs { window: w, .. }
        | What::DutyPct { window: w, .. }
        | What::SerialNumber { window: w, .. }
        | What::SerialCount { window: w, .. }
        | What::SerialSame { window: w, .. }
        | What::TurnsOnMs { window: w, .. }
        | What::Display { window: w, .. }
        | What::PartState { window: w, .. } => window(*w),
    }
}

/// How `check` is judged in `rec`, when its lost stretches or the cut
/// change it; `None` when the recording alone judges it.
pub(crate) fn special(file: &CheckFile, check: &Check, rec: &Recording) -> Option<Special> {
    let (a, b) = span_us(file, check, rec);
    let end = rec.capture.end_us;
    let serial = check.pin().is_none();
    let open = rec.capture.cut.is_some() && (b > end || (serial && b + SERIAL_MARGIN_US > end));
    let lost: Vec<&Lost> = check
        .pin()
        .map(|pin| {
            rec.capture
                .lost
                .iter()
                .filter(|l| l.pin == pin && l.from_us <= b && l.to_us >= a)
                .collect()
        })
        .unwrap_or_default();
    if lost.is_empty() && !open {
        return None;
    }
    if let Some(decisive) = decisive(file, check, rec, (a, b), &lost, open) {
        return Some(decisive);
    }
    let why = if open {
        cut_short(rec, a)
    } else {
        not_read(file, check, rec, &lost)
    };
    Some(Special {
        status: CheckStatus::NotObservable,
        expected: None,
        observed: why.clone(),
        observed_raw: why,
        pending: open,
    })
}

/// The changes of a pin in `[a, b]` µs, at least: the ones recorded, and
/// those the venue counted in each lost stretch wholly inside.
fn at_least(pin: &Pin, lost: &[&Lost], a: u64, b: u64) -> u64 {
    let inside: Vec<&&Lost> = lost
        .iter()
        .filter(|l| l.from_us >= a && l.to_us <= b)
        .collect();
    // The level a counted stretch came out at is recorded as a change at
    // its end, and is one of the changes it counted.
    let recorded = pin
        .changes(a, b)
        .iter()
        .filter(|(t, _)| !inside.iter().any(|l| l.edges.is_some() && *t == l.to_us))
        .count() as u64;
    recorded + inside.iter().filter_map(|l| l.edges).sum::<u64>()
}

fn decisive(
    file: &CheckFile,
    check: &Check,
    rec: &Recording,
    (a, b): (u64, u64),
    lost: &[&Lost],
    open: bool,
) -> Option<Special> {
    let end = rec.capture.end_us;
    let normal = |status: CheckStatus| {
        let (_, raw) = judge(check, rec);
        let (expected, observed) = words::said(file, check, rec);
        Some(Special {
            status,
            expected: Some(expected),
            observed,
            observed_raw: raw,
            pending: false,
        })
    };
    let by_count = |status: CheckStatus, n: u64| {
        if lost.is_empty() {
            return normal(status);
        }
        let observed = lost_changed(file, check, rec, lost, n);
        Some(Special {
            status,
            expected: None,
            observed_raw: format!(
                "at least {n} level changes, from {} ms (changes too fast to record one by one)",
                ms(first_run(rec, lost).0)
            ),
            observed,
            pending: false,
        })
    };
    match &check.what {
        What::EdgeCount {
            pin,
            bounds,
            from_first_rise,
            window,
        } => {
            let pin = Pin::of(rec, pin);
            if *from_first_rise && counted(&pin, *window, true).is_none() {
                return None;
            }
            let n = at_least(&pin, lost, a, b.min(end));
            if bounds.max.is_some_and(|m| n as f64 > m) {
                return by_count(CheckStatus::Fail, n);
            }
            if bounds.max.is_none() && bounds.min.is_some_and(|m| n as f64 >= m) {
                return by_count(CheckStatus::Pass, n);
            }
            None
        }
        What::TogglesPerS {
            pin,
            bounds,
            window,
        } => {
            let pin = Pin::of(rec, pin);
            let n = at_least(&pin, lost, a, b.min(end));
            let rate = n as f64 / ((window.1 - window.0) as f64 / 1000.0);
            if bounds.max.is_some_and(|m| rate > m) {
                return by_count(CheckStatus::Fail, n);
            }
            if bounds.max.is_none() && bounds.min.is_some_and(|m| rate >= m) {
                return by_count(CheckStatus::Pass, n);
            }
            None
        }
        What::Is { pin, level, when } => {
            let pinned = Pin::of(rec, pin);
            if let When::Within(_) = when {
                // Reached by its time, in what was recorded.
                let (pass, _) = judge(check, rec);
                return if pass {
                    normal(CheckStatus::Pass)
                } else {
                    None
                };
            }
            // A stretch inside the window where the pin changed: it did
            // not hold one level.
            let changed = lost
                .iter()
                .filter(|l| l.from_us >= a && l.to_us <= b.min(end))
                .find_map(|l| l.edges.filter(|n| *n >= 1));
            if changed.is_some() {
                return by_count(CheckStatus::Fail, at_least(&pinned, lost, a, b.min(end)));
            }
            // A wrong level recorded before the cut, from a start that
            // is not in a lost stretch.
            if a > end || lost.iter().any(|l| l.from_us <= a && l.to_us >= a) {
                return None;
            }
            let upto = b.min(end);
            let wrong = pinned.level_from(a, upto).is_some_and(|l| l != *level)
                || pinned.changes(a + 1, upto).iter().any(|(_, l)| l != level);
            if wrong {
                normal(CheckStatus::Fail)
            } else {
                None
            }
        }
        What::PulseWidthMs { pin, bounds, .. } if lost.is_empty() => {
            let pin = Pin::of(rec, pin);
            let out = pin
                .high_pulses_in(Window(a / MS, b.min(end) / MS))
                .iter()
                .any(|(_, w)| !bounds.contains(*w as f64 / 1000.0));
            if out { normal(CheckStatus::Fail) } else { None }
        }
        What::OffTimeMs { pin, bounds, .. } if lost.is_empty() => {
            let pin = Pin::of(rec, pin);
            let out = pin
                .low_pulses_in(Window(a / MS, b.min(end) / MS))
                .iter()
                .any(|(_, w)| !bounds.contains(*w as f64 / 1000.0));
            if out { normal(CheckStatus::Fail) } else { None }
        }
        What::PeriodMs {
            pin, bounds, rises, ..
        } if lost.is_empty() => {
            let seen = periods(
                &Pin::of(rec, pin),
                bounds,
                Window(a / MS, b.min(end) / MS),
                *rises,
            );
            if matches!(seen.found, Periods::Outside { .. }) {
                normal(CheckStatus::Fail)
            } else {
                None
            }
        }
        // Lines recorded by the cut are lines in the window: a count
        // already above max fails, and one at a min with no max passes.
        What::SerialCount {
            pattern, bounds, ..
        } => {
            let n = readings(rec, pattern, Window(a / MS, b.min(end) / MS))
                .0
                .len() as f64;
            if bounds.max.is_some_and(|m| n > m) {
                normal(CheckStatus::Fail)
            } else if bounds.max.is_none() && bounds.min.is_some_and(|m| n >= m) {
                normal(CheckStatus::Pass)
            } else {
                None
            }
        }
        // A value recorded by the cut out of bounds fails; as many
        // different values, or as wide a spread, as a min with no max asks
        // for passes.
        What::PartState {
            part,
            field,
            measure,
            window,
        } => {
            let seen = state_values(rec, part, field, *window);
            let b = measure.bounds();
            let reached = Spread::of(&seen).is_some_and(|s| match measure {
                Measure::Distinct(_) => b.contains(s.distinct as f64),
                Measure::Spread(_) => b.contains(s.hi - s.lo),
                Measure::Values(_) => false,
            });
            if matches!(measure, Measure::Values(_)) && outside(&seen, &b).is_some() {
                normal(CheckStatus::Fail)
            } else if reached && b.max.is_none() {
                normal(CheckStatus::Pass)
            } else {
                None
            }
        }
        What::SerialContains { .. } | What::Display { .. } => {
            let (pass, _) = judge(check, rec);
            if pass && open {
                normal(CheckStatus::Pass)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn ms(t_us: u64) -> String {
    num(t_us as f64 / 1000.0)
}

fn secs(t_us: u64) -> String {
    words::trimmed(t_us as f64 / 1e6, 2)
}

/// The lost stretch the check's ones begin, joined with those that run
/// on from it: from, to, and the changes counted in it (`None` when the
/// venue said none).
fn first_run(rec: &Recording, lost: &[&Lost]) -> (u64, u64, Option<u64>) {
    let Some(first) = lost.first() else {
        return (0, 0, None);
    };
    let mut on: Vec<&Lost> = rec
        .capture
        .lost
        .iter()
        .filter(|l| l.pin == first.pin)
        .collect();
    on.sort_by_key(|l| l.from_us);
    let at = on
        .iter()
        .position(|l| l.from_us == first.from_us)
        .unwrap_or(0);
    // Back to where the stretch starts, and on to where it ends.
    let mut start = at;
    while start > 0 && on[start - 1].to_us + JOIN_US >= on[start].from_us {
        start -= 1;
    }
    let mut stop = at;
    while stop + 1 < on.len() && on[stop].to_us + JOIN_US >= on[stop + 1].from_us {
        stop += 1;
    }
    let run = &on[start..=stop];
    let known: Vec<u64> = run.iter().filter_map(|l| l.edges).collect();
    (
        run[0].from_us,
        run[run.len() - 1].to_us,
        (!known.is_empty()).then(|| known.iter().sum()),
    )
}

/// "at least 40 times", "hundreds of times", "thousands of times".
fn many(n: Option<u64>) -> String {
    match n {
        None => "many times".into(),
        Some(1) => "at least once".into(),
        Some(n) if n < 100 => format!("at least {n} times"),
        Some(n) if n < 1_000 => "hundreds of times".into(),
        Some(n) if n < 1_000_000 => "thousands of times".into(),
        Some(_) => "millions of times".into(),
    }
}

/// When the check looks, as its sentence says it.
fn check_span(file: &CheckFile, check: &Check) -> String {
    match &check.what {
        What::SerialContains { when, .. } | What::Is { when, .. } => words::when_span(file, *when),
        What::EdgeCount {
            pin,
            window,
            from_first_rise: true,
            ..
        } => words::from_turn_on(file.label(pin), *window),
        What::TogglesPerS { window, .. }
        | What::EdgeCount { window, .. }
        | What::PulseWidthMs { window, .. }
        | What::OffTimeMs { window, .. }
        | What::PeriodMs { window, .. }
        | What::DutyPct { window, .. }
        | What::SerialNumber { window, .. }
        | What::SerialCount { window, .. }
        | What::SerialSame { window, .. }
        | What::TurnsOnMs { window, .. }
        | What::Display { window, .. }
        | What::PartState { window, .. } => words::span(file, *window, false),
    }
}

/// "LD2 changed thousands of times while B1 is held down, from 1.01 s on".
fn lost_changed(
    file: &CheckFile,
    check: &Check,
    rec: &Recording,
    lost: &[&Lost],
    n: u64,
) -> String {
    let label = file.label(check.pin().unwrap_or_default());
    let (from, _, _) = first_run(rec, lost);
    format!(
        "{label} changed {} {}, from {} s on",
        many(Some(n)),
        check_span(file, check),
        secs(from)
    )
}

/// Why a check over a lost stretch is not judged.
fn not_read(file: &CheckFile, check: &Check, rec: &Recording, lost: &[&Lost]) -> String {
    let label = file.label(check.pin().unwrap_or_default());
    let what = match &check.what {
        What::EdgeCount { .. } | What::TogglesPerS { .. } => "exact count of changes",
        What::PulseWidthMs { .. } | What::OffTimeMs { .. } | What::PeriodMs { .. } => "timing",
        What::DutyPct { .. } => "time on",
        _ => "level",
    };
    let (from, to, known) = first_run(rec, lost);
    let Some(known) = known else {
        return format!(
            "not judged: {label}'s changes from {} to {} s were not recorded in time, so its {what} there is not known",
            secs(from),
            secs(to)
        );
    };
    format!(
        "not judged: {label} changed {} from {} to {} s, too fast to record each change, so its {what} there is not known",
        many(Some(known)),
        secs(from),
        secs(to)
    )
}

/// Why a check in a recording cut short is not judged.
fn cut_short(rec: &Recording, a: u64) -> String {
    let at = secs(rec.capture.end_us);
    let time = if a < rec.capture.end_us {
        "before this check's time was over"
    } else {
        "before this check's time"
    };
    match rec.capture.cut.as_deref() {
        Some(ter_telemetry::sim86::CUT_LIMIT) => format!(
            "not judged: {} ended the run at {at} s (its time limit), {time}",
            rec.capture.venue
        ),
        _ => format!(
            "not judged: the run was ended at {at} s, once another check had failed, {time}"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CheckVerdict, evaluate};
    use ter_telemetry::{Capture, Event, Kind, Level};

    use CheckStatus::{Fail, NotObservable, Pass};

    /// Two presses of B1, 1 to 4 s and 5 to 5.2 s; LD2 should flip on
    /// each press and nowhere else.
    const TOGGLE: &str = "timeout_ms: 6500
setup:
  - press: user_button
    at_ms: 1000
    hold_ms: 3000
  - press: user_button
    at_ms: 5000
    hold_ms: 200
labels:
  user_led: LD2
  user_button: B1
assert:
  - id: off-from-reset
    pin: user_led
    is: low
    between_ms: [200, 800]
  - id: flips-on-the-press
    pin: user_led
    edge_count: { min: 1, max: 1 }
    window_ms: [800, 1150]
  - id: no-flip-while-held
    pin: user_led
    edge_count: { max: 0 }
    window_ms: [1150, 3950]
  - id: no-flip-on-the-release
    pin: user_led
    edge_count: { max: 0 }
    window_ms: [3950, 4800]
  - id: on-after-first-press
    pin: user_led
    is: high
    between_ms: [4200, 4800]
  - id: off-after-second-press
    pin: user_led
    is: low
    between_ms: [5300, 6200]
";

    fn file(extra: &str) -> CheckFile {
        CheckFile::parse(&format!("{TOGGLE}{extra}")).unwrap()
    }

    fn led(t_us: u64, level: Level) -> Event {
        Event::pin(t_us, "user_led", level)
    }

    /// A recording of `file`'s run to `end_ms`, cut there by `cut`.
    fn rec(
        file: &CheckFile,
        events: Vec<Event>,
        lost: Vec<Lost>,
        end_ms: u64,
        cut: Option<&str>,
    ) -> Recording {
        Recording {
            capture: Capture {
                venue: "sim86".into(),
                target: "nucleo-f401re".into(),
                provides: [Kind::Serial, Kind::Pins, Kind::Reset, Kind::Stimulus].into(),
                pins: vec!["user_led".into()],
                stimuli: file.stimuli(),
                end_us: end_ms * MS,
                lost,
                cut: cut.map(str::to_string),
                ..Capture::default()
            },
            events,
        }
    }

    /// LD2 changing 250 times a millisecond from `from` to `to` ms, as
    /// the venue gives it: 20 ms stretches, each counted, and the level
    /// it came out at recorded at the end.
    fn flood(from: u64, to: u64, out: Level, events: &mut Vec<Event>, lost: &mut Vec<Lost>) {
        let mut a = from * MS + 100;
        while a < to * MS {
            let b = (a + 20 * MS).min(to * MS);
            lost.push(Lost {
                pin: "user_led".into(),
                from_us: a,
                to_us: b,
                edges: Some((b - a) / 4),
            });
            a = b;
        }
        events.push(led(to * MS, out));
    }

    /// A level test that does not wait: LD2 flips at core speed while B1
    /// is held, and comes out of the first hold on.
    fn level_test(end_ms: u64) -> (Vec<Event>, Vec<Lost>) {
        let mut events = vec![
            Event::reset(0),
            led(10 * MS, Level::Low),
            led(1000 * MS, Level::High),
        ];
        let mut lost = Vec::new();
        flood(1000, 4000.min(end_ms), Level::High, &mut events, &mut lost);
        if end_ms > 5000 {
            flood(5000, 5200.min(end_ms), Level::Low, &mut events, &mut lost);
        }
        events.retain(|e| e.t_us <= end_ms * MS);
        lost.retain(|l| l.from_us <= end_ms * MS);
        (events, lost)
    }

    /// The reference: a flip at each press.
    fn reference() -> Vec<Event> {
        vec![
            Event::reset(0),
            led(10 * MS, Level::Low),
            led(1000 * MS, Level::High),
            led(5000 * MS, Level::Low),
        ]
    }

    fn by_id<'a>(v: &'a [CheckVerdict], id: &str) -> &'a CheckVerdict {
        v.iter().find(|v| v.id == id).unwrap()
    }

    #[test]
    fn a_stretch_too_fast_to_read_fails_the_checks_it_breaks() {
        let f = file("");
        let (events, lost) = level_test(6500);
        let v = evaluate(&f, &rec(&f, events, lost, 6500, None));
        let s: Vec<CheckStatus> = v.iter().map(|v| v.status).collect();
        assert_eq!(s, [Pass, Fail, Fail, Fail, Pass, Pass]);
        assert_eq!(
            by_id(&v, "no-flip-while-held").observed,
            "LD2 changed thousands of times while B1 is held down, from 1 s on"
        );
        assert!(
            by_id(&v, "flips-on-the-press").observed.starts_with(
                "LD2 changed thousands of times from 0.8 to 1.15 s, as B1 is pressed at 1 s"
            ),
            "{}",
            by_id(&v, "flips-on-the-press").observed
        );
        assert!(
            by_id(&v, "no-flip-while-held")
                .observed_raw
                .starts_with("at least ")
        );
    }

    #[test]
    fn exact_counts_and_timing_over_a_lost_stretch_are_not_judged() {
        let f = file(
            "  - id: many-while-held
    pin: user_led
    edge_count: { min: 1, max: 100000000 }
    window_ms: [1150, 3950]
  - id: duty-while-held
    pin: user_led
    duty_pct: { min: 40, max: 60 }
    window_ms: [1150, 3950]
  - id: on-while-held
    pin: user_led
    is: high
    between_ms: [3990, 4000]
",
        );
        let (events, lost) = level_test(6500);
        let v = evaluate(&f, &rec(&f, events, lost, 6500, None));
        let many = by_id(&v, "many-while-held");
        assert_eq!(many.status, NotObservable);
        assert_eq!(
            many.observed,
            "not judged: LD2 changed thousands of times from 1 to 4 s, too fast to record each change, so its exact count of changes there is not known"
        );
        let duty = by_id(&v, "duty-while-held");
        assert_eq!(duty.status, NotObservable);
        assert!(duty.observed.ends_with("so its time on there is not known"));
        // A level window that starts inside a stretch, with no stretch
        // wholly inside, is not known either.
        let on = by_id(&v, "on-while-held");
        assert_eq!(on.status, NotObservable, "{}", on.observed);
        assert!(on.observed.ends_with("so its level there is not known"));
    }

    #[test]
    fn a_stretch_with_no_count_is_said_as_not_recorded() {
        let f = file("");
        let (events, mut lost) = level_test(6500);
        for l in &mut lost {
            l.edges = None;
        }
        let v = evaluate(&f, &rec(&f, events, lost, 6500, None));
        let held = by_id(&v, "no-flip-while-held");
        assert_eq!(held.status, NotObservable);
        assert_eq!(
            held.observed,
            "not judged: LD2's changes from 1 to 4 s were not recorded in time, so its exact count of changes there is not known"
        );
        assert_eq!(by_id(&v, "off-from-reset").status, Pass);
    }

    #[test]
    fn a_cut_recording_judges_what_it_holds_and_waits_for_the_rest() {
        let f = file("");
        let (events, lost) = level_test(2000);
        let r = rec(
            &f,
            events,
            lost,
            2000,
            Some(ter_telemetry::sim86::CUT_CHECKED),
        );
        let v = evaluate(&f, &r);
        let s: Vec<CheckStatus> = v.iter().map(|v| v.status).collect();
        // The hold has already flipped LD2 thousands of times; the rest
        // comes later in the run.
        assert_eq!(
            s,
            [
                Pass,
                Fail,
                Fail,
                NotObservable,
                NotObservable,
                NotObservable
            ]
        );
        assert_eq!(
            by_id(&v, "no-flip-on-the-release").observed,
            "not judged: the run was ended at 2 s, once another check had failed, before this check's time"
        );
        // Waiting would judge the checks after the hold: run on.
        assert_eq!(decided(&f, &r), Decision::Failed);
    }

    #[test]
    fn a_check_left_on_a_pin_still_flooding_ends_the_run() {
        let f = CheckFile::parse(
            "timeout_ms: 6500
setup:
  - press: user_button
    at_ms: 1000
    hold_ms: 3000
labels:
  user_led: LD2
  user_button: B1
assert:
  - id: no-flip-while-held
    pin: user_led
    edge_count: { max: 0 }
    window_ms: [1150, 3950]
  - id: half-on
    pin: user_led
    duty_pct: { min: 40, max: 60 }
    window_ms: [1000, 6000]
",
        )
        .unwrap();
        let (events, lost) = level_test(2000);
        let r = rec(
            &f,
            events,
            lost,
            2000,
            Some(ter_telemetry::sim86::CUT_CHECKED),
        );
        assert_eq!(decided(&f, &r), Decision::Done);
    }

    #[test]
    fn a_passing_run_is_open_until_every_check_is_over() {
        let f = file("");
        let early = rec(
            &f,
            reference(),
            vec![],
            3000,
            Some(ter_telemetry::sim86::CUT_CHECKED),
        );
        assert_eq!(decided(&f, &early), Decision::Open);
        let v = evaluate(&f, &early);
        assert_eq!(by_id(&v, "off-from-reset").status, Pass);
        assert_eq!(by_id(&v, "no-flip-while-held").status, NotObservable);
        assert_eq!(
            by_id(&v, "no-flip-while-held").observed,
            "not judged: the run was ended at 3 s, once another check had failed, before this check's time was over"
        );
        let late = rec(
            &f,
            reference(),
            vec![],
            6300,
            Some(ter_telemetry::sim86::CUT_CHECKED),
        );
        assert_eq!(decided(&f, &late), Decision::Done);
        assert!(evaluate(&f, &late).iter().all(|v| v.status == Pass));
    }

    #[test]
    fn a_run_the_venue_ended_says_so() {
        let f = file("");
        let r = rec(
            &f,
            reference(),
            vec![],
            4500,
            Some(ter_telemetry::sim86::CUT_LIMIT),
        );
        let v = evaluate(&f, &r);
        assert_eq!(
            by_id(&v, "off-after-second-press").observed,
            "not judged: sim86 ended the run at 4.5 s (its time limit), before this check's time"
        );
        assert_eq!(by_id(&v, "no-flip-while-held").status, Pass);
    }

    #[test]
    fn a_line_count_cut_short_fails_only_once_it_is_over_its_max() {
        let f = CheckFile::parse(
            "timeout_ms: 4300\nassert:\n  - id: rate\n    serial_count: '^P'\n    count: { min: 3, max: 3 }\n    window_ms: [500, 3500]\n  - id: some\n    serial_count: '^P'\n    count: { min: 2 }\n    window_ms: [500, 3500]\n",
        )
        .unwrap();
        let cut = |lines: &[u64], end_ms: u64| {
            let mut events = vec![Event::reset(0)];
            events.extend(lines.iter().map(|t| Event::serial(t * MS, "P = 1\r\n")));
            Recording {
                capture: Capture {
                    venue: "sim86".into(),
                    provides: [Kind::Serial, Kind::Reset].into(),
                    end_us: end_ms * MS,
                    cut: Some(ter_telemetry::sim86::CUT_CHECKED.into()),
                    ..Capture::default()
                },
                events,
            }
        };
        // Two lines by 2 s: the exact count is still open, the minimum met.
        let v = evaluate(&f, &cut(&[1020, 2030], 2100));
        assert_eq!(v[0].status, NotObservable);
        assert_eq!(v[1].status, Pass);
        // Four lines by 2 s: over the max whatever comes next.
        let fast = cut(&[600, 900, 1200, 1500], 2100);
        let v = evaluate(&f, &fast);
        assert_eq!(v[0].status, Fail);
        assert_eq!(
            v[0].observed,
            "the program printed 4 matching lines, the first at 0.6 s and the last at 1.5 s"
        );
        assert_eq!(decided(&f, &fast), Decision::Done);
    }

    #[test]
    fn counts_say_roughly_how_many() {
        assert_eq!(many(Some(1)), "at least once");
        assert_eq!(many(Some(40)), "at least 40 times");
        assert_eq!(many(Some(400)), "hundreds of times");
        assert_eq!(many(Some(700_000)), "thousands of times");
        assert_eq!(many(Some(7_000_000)), "millions of times");
        assert_eq!(many(None), "many times");
    }
}
