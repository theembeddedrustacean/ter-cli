//! The `check.yaml` evaluator.
//!
//! `ter-check` reads a recorded event stream and a `check.yaml` and returns
//! one [`CheckVerdict`] per check. It knows nothing about the site, the
//! learner's source or where the run happened: turning verdicts into a run
//! record is the caller's job.
//!
//! This crate must never depend on anything that reaches the network; the
//! local check enforces it.

use serde::{Deserialize, Serialize};
use ter_telemetry::Recording;

pub mod eval;
pub mod hints;
mod partial;
pub mod report;
pub mod spec;
pub mod words;

pub use eval::evaluate;
pub use partial::decided;
pub use report::{REPORT_FILE, Report};
pub use spec::CheckFile;

/// The outcome of one check in `check.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Fail,
    /// The venue and its instruments could not see what this check needs.
    NotObservable,
}

/// The verdict for one check, in the order the checks appear in `check.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckVerdict {
    pub id: String,
    /// The check's name as the lesson page shows it, from its id: "R2:
    /// beat is 0.8 to 2 s" for `r2-beat-is-0-8-to-2-s`.
    #[serde(default)]
    pub title: String,
    /// The requirement the check tests and its text, when check.yaml
    /// names requirements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub req: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requirement: Option<String>,
    pub status: CheckStatus,
    /// What the check asks for and what the run showed, in board words: a
    /// blink, on and off, seconds.
    pub expected: String,
    pub observed: String,
    /// The same in the check's own terms: level changes, ms, high and low.
    #[serde(default)]
    pub expected_raw: String,
    #[serde(default)]
    pub observed_raw: String,
    /// The author's hint, on a failed check that has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// In a run on two boards or more, the check on each board; `status`
    /// and `observed` above sum them up.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boards: Vec<BoardVerdict>,
}

/// One check as judged on one board of a run on several.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardVerdict {
    /// The board's label, `A`.
    pub board: String,
    pub status: CheckStatus,
    pub observed: String,
}

/// Judge `rec` against the text of a `check.yaml`: the report `ter run`
/// writes and `ter telemetry check` prints.
pub fn check(check_yaml: &str, rec: &Recording) -> Result<Report, String> {
    let file = CheckFile::parse(check_yaml)?;
    let verdicts = evaluate(&file, rec);
    Ok(Report::new(&rec.capture, check_yaml.as_bytes(), verdicts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_serialises_with_snake_case_status() {
        let v = CheckVerdict {
            id: "led-blinks".into(),
            title: "Led blinks".into(),
            req: None,
            requirement: None,
            status: CheckStatus::NotObservable,
            expected: "LED toggles 2 times per second".into(),
            observed: "no pin events on this venue".into(),
            expected_raw: "2 toggles per second".into(),
            observed_raw: "no pin events on this venue".into(),
            hint: None,
            boards: Vec::new(),
        };
        let json = serde_json::to_value(&v).unwrap();
        assert_eq!(json["status"], "not_observable");
        assert_eq!(json["title"], "Led blinks");
        assert!(json.get("req").is_none(), "no req, no field: {json}");
        assert!(json.get("hint").is_none(), "no hint, no field: {json}");
        assert_eq!(json["observed_raw"], "no pin events on this venue");
        let back: CheckVerdict = serde_json::from_value(json).unwrap();
        assert_eq!(back, v);

        let tested = CheckVerdict {
            req: Some("R2".into()),
            requirement: Some("The reading follows the dial.".into()),
            hint: Some("Read the dial again on every pass.".into()),
            ..v
        };
        let json = serde_json::to_value(&tested).unwrap();
        assert_eq!(json["req"], "R2");
        assert_eq!(json["requirement"], "The reading follows the dial.");
        assert_eq!(json["hint"], "Read the dial again on every pass.");
        let back: CheckVerdict = serde_json::from_value(json).unwrap();
        assert_eq!(back, tested);
    }
}
