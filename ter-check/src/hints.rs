//! Layer 1 hints: a template per check kind, read off a failed verdict.
//!
//! The site composes the same hints from the run record; these are for
//! `ter telemetry check`, which works with no account.

use crate::spec::{Check, CheckFile, What};
use crate::{CheckStatus, CheckVerdict};

/// A hint for a failed check: the evidence, then the author's hint, or
/// one question when the check has none. `None` for a check that did not
/// fail.
pub fn hint(file: &CheckFile, check: &Check, verdict: &CheckVerdict) -> Option<String> {
    if verdict.status != CheckStatus::Fail {
        return None;
    }
    let evidence = format!(
        "{}: seen {}; expected {}.",
        verdict.id, verdict.observed, verdict.expected
    );
    Some(format!("{evidence} {}", advice(file, check)))
}

/// What to look at when `check` fails: the author's hint, else the
/// template question for its kind.
pub fn advice(file: &CheckFile, check: &Check) -> String {
    if let Some(h) = &check.hint {
        return h.clone();
    }
    let pin = check.pin().map(|p| file.label(p)).unwrap_or_default();
    match &check.what {
        What::SerialContains { text, .. } => format!(
            "Does your program print {text:?} exactly, spelling and spaces included, and does it get to that line in time? A panic or a loop that never ends stops the output early."
        ),
        What::Is { level, .. } => format!(
            "Which line of your program turns {pin} {}, and has it run by the time the check looks? Follow the program from reset to that moment.",
            match level {
                ter_telemetry::Level::High => "on",
                ter_telemetry::Level::Low => "off",
            }
        ),
        What::TogglesPerS { .. } => format!(
            "One blink is {pin} turning on and then off. How long does {pin} stay on, and off, on each pass of your loop?"
        ),
        What::EdgeCount {
            from_first_rise: true,
            ..
        } => format!(
            "The check counts every time {pin} turns on or off, from the moment it first turns on. Which waits in your program come first after that, and do they fit that time?"
        ),
        What::EdgeCount { .. } => format!(
            "The check counts every time {pin} turns on or off. Does your program change it once per event, or on every pass of the loop while a condition holds?"
        ),
        What::PulseWidthMs { .. } => format!(
            "This is how long {pin} stays on before it turns off again. Which wait in your program sets that time?"
        ),
        What::OffTimeMs { .. } => format!(
            "This is how long {pin} stays off before it turns on again. Which wait in your program sets that time, and is it the same as the one before {pin} turns off?"
        ),
        What::PeriodMs { rises, .. } if *rises > 1 => format!(
            "A new beat starts every {rises} times {pin} turns on, so this is the whole beat: every time on and off in it, and the pause. Which waits in your program add up to it on each pass of your loop?"
        ),
        What::PeriodMs { .. } => format!(
            "A new flash starts each time {pin} turns on, so this is the time on plus the time off. Which waits in your program add up to it on each pass of your loop?"
        ),
        What::DutyPct { .. } => format!(
            "This is the share of the time {pin} is on. Which value in your program sets it, and does it follow the input the check changes?"
        ),
        What::SerialNumber { .. } => "The check reads the number your program prints in that time. Where does that number come from, and does your program read the input again each time it prints?".to_string(),
        What::Display { .. } => "The check reads the rows the display shows: row 0 at the top, the left pixel first. Which bytes does your program send for each row, and in which order are the bits?".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluate;
    use ter_telemetry::{Capture, Event, Kind, Level, Recording};

    fn slow_blink() -> Recording {
        let mut events = vec![Event::reset(0), Event::pin(0, "user_led", Level::Low)];
        for i in 1..=4u64 {
            let level = if i % 2 == 1 { Level::High } else { Level::Low };
            events.push(Event::pin(i * 500_000, "user_led", level));
        }
        Recording {
            capture: Capture {
                venue: "sim86".into(),
                provides: [Kind::Pins, Kind::Reset].into(),
                pins: vec!["user_led".into()],
                end_us: 2_500_000,
                ..Capture::default()
            },
            events,
        }
    }

    const BLINK: &str = "timeout_ms: 2500\nlabels:\n  user_led: LD2\nassert:\n  - id: blink\n    pin: user_led\n    toggles_per_s: {min: 3.6, max: 4.4}\n    window_ms: [0, 2500]\n";

    #[test]
    fn a_failed_check_gets_its_evidence_and_the_template_question() {
        let f = CheckFile::parse(BLINK).unwrap();
        let v = evaluate(&f, &slow_blink()).remove(0);
        let h = hint(&f, &f.checks[0], &v).unwrap();
        assert_eq!(
            h,
            "blink: seen LD2 blinked about 0.8 times a second (on for 0.5 s each time); \
             expected blinks 1.8 to 2.2 times a second, in the first 2.5 s. \
             One blink is LD2 turning on and then off. How long does LD2 stay on, and off, on each pass of your loop?"
        );
        let pass = CheckVerdict {
            status: CheckStatus::Pass,
            ..v
        };
        assert_eq!(hint(&f, &f.checks[0], &pass), None);
    }

    #[test]
    fn a_failed_period_gets_the_on_plus_off_question() {
        let f = CheckFile::parse("timeout_ms: 2500\nlabels:\n  user_led: LD2\nassert:\n  - id: every\n    pin: user_led\n    period_ms: {min: 200, max: 400}\n    window_ms: [0, 2500]\n").unwrap();
        let v = evaluate(&f, &slow_blink()).remove(0);
        assert_eq!(
            hint(&f, &f.checks[0], &v).unwrap(),
            "every: seen LD2 started a new flash every 1 s; \
             expected a new flash starts every 0.2 to 0.4 s, in the first 2.5 s. \
             A new flash starts each time LD2 turns on, so this is the time on plus the time off. \
             Which waits in your program add up to it on each pass of your loop?"
        );
    }

    #[test]
    fn the_authors_hint_takes_the_place_of_the_question() {
        let yaml =
            format!("{BLINK}    hint: \"Each wait is half a blink. Wait 125 ms, not 500.\"\n");
        let f = CheckFile::parse(&yaml).unwrap();
        let v = evaluate(&f, &slow_blink()).remove(0);
        assert_eq!(
            v.hint.as_deref(),
            Some("Each wait is half a blink. Wait 125 ms, not 500.")
        );
        let h = hint(&f, &f.checks[0], &v).unwrap();
        assert!(
            h.ends_with("in the first 2.5 s. Each wait is half a blink. Wait 125 ms, not 500."),
            "{h}"
        );
        assert!(!h.contains("How long"), "{h}");
        assert_eq!(
            advice(&f, &f.checks[0]),
            "Each wait is half a blink. Wait 125 ms, not 500."
        );
    }
}
