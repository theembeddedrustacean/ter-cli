//! How `ter` reports results and failures, as text or as `--json`.

use std::ffi::OsString;
use std::io::{BufRead, IsTerminal, Write};

use serde::Serialize;
use serde_json::json;

/// A failure with the stable code `ter` prints and exits on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    pub code: String,
    pub message: String,
    /// The command already printed its `--json` answer, with this error in
    /// it; only the exit status is left to do.
    pub in_json_answer: bool,
}

impl CliError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            in_json_answer: false,
        }
    }
}

impl From<ter_sdk::Error> for CliError {
    fn from(e: ter_sdk::Error) -> Self {
        Self::new(e.code(), e.to_string())
    }
}

impl From<ter_sdk::project::ProjectError> for CliError {
    fn from(e: ter_sdk::project::ProjectError) -> Self {
        Self::new(e.code, e.message)
    }
}

/// With `--json` the error goes to stdout as `{"error": {code, message}}`,
/// the same envelope the site uses; otherwise to stderr.
pub fn print_error(err: &CliError, json: bool) {
    if json && err.in_json_answer {
        return;
    }
    if json {
        println!(
            "{}",
            json!({"error": {"code": err.code, "message": err.message}})
        );
    } else {
        eprintln!("error[{}]: {}", err.code, err.message);
    }
}

pub fn print_json<T: Serialize>(value: &T) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).expect("output serialises")
    );
}

/// A line for whoever is looking into what `ter` did, on stderr when
/// `TER_DEBUG` is set; nothing otherwise.
pub fn debug(message: impl AsRef<str>) {
    if std::env::var_os("TER_DEBUG").is_some_and(|v| !v.is_empty()) {
        eprintln!("debug: {}", message.as_ref());
    }
}

/// Whether ter may ask the learner a question: not `--json`, and standard
/// input and standard error are terminals.
pub fn can_ask(json: bool) -> bool {
    !json && std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Ask `question` on stderr. Enter, `y` or `yes` is yes; anything else, or
/// no answer at all, is no.
pub fn ask_yes(question: &str) -> bool {
    eprint!("{question} [Y/n] ");
    std::io::stderr().flush().ok();
    let mut answer = String::new();
    match std::io::stdin().lock().read_line(&mut answer) {
        Ok(0) | Err(_) => {
            eprintln!();
            false
        }
        Ok(_) => matches!(
            answer.trim().to_ascii_lowercase().as_str(),
            "" | "y" | "yes"
        ),
    }
}

/// Whether text on stdout may carry colour: stdout is a terminal and
/// `NO_COLOR` is unset or empty (<https://no-color.org>). `--json` output
/// never does.
pub fn stdout_colour() -> bool {
    colour_allowed(
        std::io::stdout().is_terminal(),
        std::env::var_os("NO_COLOR"),
    )
}

fn colour_allowed(terminal: bool, no_color: Option<OsString>) -> bool {
    terminal && no_color.is_none_or(|v| v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_only_on_a_terminal_without_no_color() {
        assert!(colour_allowed(true, None));
        assert!(colour_allowed(true, Some("".into())));
        assert!(!colour_allowed(true, Some("1".into())));
        assert!(!colour_allowed(false, None));
        assert!(!colour_allowed(false, Some("1".into())));
    }
}
