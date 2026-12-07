//! `check.yaml`: what a run must show.
//!
//! ```yaml
//! timeout_ms: 4000
//! setup:
//!   - press: user_button     # a pin name from target.yaml
//!     at_ms: 1000
//!     hold_ms: 1500
//! assert:
//!   - id: led-on-through-hold
//!     pin: user_led
//!     is: high
//!     between_ms: [1200, 2400]
//! ```
//!
//! Check kinds: `serial_contains` and `is` take one of `within_ms`,
//! `after_ms`, `between_ms`; `toggles_per_s`, `edge_count`,
//! `pulse_width_ms`, `off_time_ms` and `duty_pct` take `{min, max}`
//! (either or both) and `window_ms`; `period_ms` takes `{min, max}` (max always) and a
//! `window_ms` at least twice max long; `serial_number` takes a regex whose first group is the
//! number, `min` and `max` (either or both) and `window_ms`; `serial_count` takes a regex,
//! `count: {min, max}` (either or both) and `window_ms`.
//!
//! `period_ms` may take `rises: n`, to time a beat of n flashes: each
//! period is then from one turn-on to the nth after it. `edge_count` may
//! take `from_first_rise: true`, to count its window from the moment the
//! pin first turns on rather than from reset:
//!
//! ```yaml
//! assert:
//!   - id: second-pulse-close
//!     pin: user_led
//!     edge_count: { min: 3 }
//!     window_ms: [0, 300]
//!     from_first_rise: true
//!   - id: beat-every
//!     pin: user_led
//!     period_ms: { min: 800, max: 2000 }
//!     rises: 2
//!     window_ms: [1000, 7000]
//! ```
//!
//! `serial_count` counts the serial lines in the window the regex
//! matches, the serial twin of `edge_count`: a line is the text up to its
//! `\n`, without the line end (`\r\n` or `\n`), and counts when the whole of
//! it is in the window. An empty line is `'^$'`. "Once every second" and
//! "a blank line after each round of four":
//!
//! ```yaml
//! assert:
//!   - id: a-reading-every-second
//!     serial_count: '^Pressure *= *-?\d+ Pa'
//!     count: { min: 3, max: 3 }
//!     window_ms: [500, 3500]
//!   - id: blank-line-after-the-round
//!     serial_count: '^$'
//!     count: { min: 1, max: 1 }
//!     window_ms: [0, 4300]
//! ```
//!
//! A setup step may also `set` an input to a `value` (a dial's position, a
//! sensor's reading), and a file may name its `requirements`, each tested
//! by the asserts that give its id as `req`:
//!
//! ```yaml
//! requirements:
//!   R1: "The program prints the voltage in mV."
//! setup:
//!   - set: pot
//!     value: 1.0
//!     at_ms: 3000
//! assert:
//!   - id: reads-high
//!     req: R1
//!     serial_number: '(\d+) mV'
//!     min: 2900
//!     window_ms: [3500, 5000]
//! ```
//!
//! A setup step may `type` text into the board's serial input, as a
//! person at a terminal would: its bytes go to the receive pin as 8N1
//! frames at `baud` (115200 when not given), the first from `at_ms` on.
//! `port` is a pin name of the exercise, the receive pin; without it, the
//! console's, `console_rx`. `"\r"` is Enter; `\r`, `\n`, `\t` and `\\`
//! are the byte they stand for in any quoting:
//!
//! ```yaml
//! setup:
//!   - type: "stop\r"
//!     at_ms: 1500
//!   - type: 'a'
//!     at_ms: 3000
//!     port: uart_rx
//!     baud: 115200
//! ```
//!
//! A board ter hears through serial only, and Wokwi, do not type: as with
//! `set`, a check the typing acts on is the simulator's to judge.
//!
//! A check may carry a `hint`, one or two sentences from the author that
//! point at the likely fix, shown when it fails. `labels` names a pin as
//! the board and the lesson call it, for the sentences that say what a
//! run saw:
//!
//! ```yaml
//! labels:
//!   user_led: LD2
//!   user_button: B1
//! assert:
//!   - id: slow-blink
//!     pin: user_led
//!     pulse_width_ms: { min: 90, max: 200 }
//!     window_ms: [250, 690]
//!     hint: "Count to the largest of the three numbers first."
//! ```
//!
//! `pulse_width_ms` times each whole time on in the window, turn-on to
//! turn-off; `off_time_ms` each whole time off, turn-off to turn-on. The
//! two together say "on about a second, off about as long":
//!
//! ```yaml
//! assert:
//!   - id: on-about-1-s
//!     pin: user_led
//!     pulse_width_ms: { min: 800, max: 1300 }
//!     window_ms: [300, 5500]
//!   - id: off-about-1-s
//!     pin: user_led
//!     off_time_ms: { min: 800, max: 1200 }
//!     window_ms: [300, 5500]
//! ```
//!
//! `display` looks at the picture a display part (a board part id, a
//! MAX7219 matrix) shows: `rows` are its rows, top first, `1` a lit
//! pixel, left first, and the check passes when that picture is on the
//! display at some moment in `window_ms`. `inverted_of` names another
//! display check and asks for its picture with every pixel flipped;
//! `not` names one and asks for any other picture:
//!
//! ```yaml
//! assert:
//!   - id: shows-checkerboard
//!     display: u1
//!     rows: ["10101010", "01010101", "10101010", "01010101",
//!            "10101010", "01010101", "10101010", "01010101"]
//!     window_ms: [300, 700]
//!   - id: then-inverted
//!     display: u1
//!     inverted_of: shows-checkerboard
//!     window_ms: [800, 1200]
//! ```
//!
//! `part_state` reads a field of a part's state as the simulator gives
//! it, over the run (sim86 only): `field` is a key of the state, or a
//! dotted path into it (`chips.0.intensity`). A number reads as itself; a
//! list of numbers, or a buffer in base64 (a MAX7219 matrix's
//! `display_buffer`, one byte per dot), reads as its largest number, the
//! brightest dot, and a buffer of zeros (nothing lit) as no value. The
//! value on as the window opens counts. One of three asks, each
//! `{min, max}` (either or both): `values`, every value in the window
//! (and there is one); `distinct`, how many different values it takes;
//! `spread`, its largest less its smallest. "The brightness goes through
//! all 16 levels":
//!
//! ```yaml
//! labels:
//!   u1.display_buffer: "the matrix's brightness"
//! assert:
//!   - id: r2-brightness-fades
//!     part_state: u1
//!     field: display_buffer
//!     distinct: { min: 16 }
//!     window_ms: [0, 3200]
//! ```
//!
//! `live.inputs` names what the page may press or set while the board runs
//! live, when that is less than every input the board has: an input
//! (`btn1.pressed`), a part (`us1`) or a pins.json name (`user_button`).
//! It is for the live view only; nothing is judged by it.
//!
//! ```yaml
//! live:
//!   inputs: [user_button]
//! ```

use std::collections::BTreeSet;

use serde::Deserialize;
use ter_telemetry::uart;
use ter_telemetry::{Kind, Level, Stimulus, StimulusKind};

/// The pin a `type` step with no `port` types into: the console's receive
/// pin, as the exercise's pin map names it.
pub const CONSOLE_RX: &str = "console_rx";

/// A parsed, validated `check.yaml`.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckFile {
    pub timeout_ms: u64,
    /// Requirement id and text, in file order.
    pub requirements: Vec<(String, String)>,
    /// What the board and the lesson call a pin, in file order.
    pub labels: Vec<(String, String)>,
    pub setup: Vec<Setup>,
    pub checks: Vec<Check>,
    /// What a live run's page may press or set, when check.yaml narrows
    /// it (`live.inputs`): input ids, part ids or pins.json names.
    pub live_inputs: Option<Vec<String>>,
    /// The board labels of a run on two or more boards (`boards: [A, B]`),
    /// in file order; empty for one board. Every check is then judged on
    /// each board, and each setup step names its board.
    pub boards: Vec<String>,
    /// The setup steps whose time is a range (`at_ms: [lo, hi]`): the
    /// step's index and the range. A run picks a time in it.
    pub at_ranges: Vec<(usize, u64, u64)>,
    /// The program each board runs, when they run different ones
    /// (`programs: {A: board_a, B: board_b}`): board label and the name of
    /// the binary cargo builds for it. Empty: one program on every board.
    pub programs: Vec<(String, String)>,
    /// How long a run of the file takes in the simulator, in whole minutes
    /// of wall time (`run_minutes`), when that is longer than a run is
    /// otherwise given.
    pub run_minutes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Setup {
    /// Held for `hold_ms`, or to the end of the run.
    Press {
        pin: String,
        at_ms: u64,
        hold_ms: Option<u64>,
    },
    Release {
        pin: String,
        at_ms: u64,
    },
    /// An input set to `value`, in its own unit, from `at_ms` on; `None`
    /// (`value: null`) is nothing to sense, for an input that has that
    /// (a ranger with no object in front of it).
    Set {
        pin: String,
        value: Option<f64>,
        at_ms: u64,
    },
    /// `text` typed into the serial input `port` (the console's when
    /// `None`) at `baud`, from `at_ms` on. The text is the bytes sent,
    /// escapes already read.
    Type {
        text: String,
        port: Option<String>,
        baud: u32,
        at_ms: u64,
    },
}

impl Setup {
    /// The pin a `type` step types into.
    pub fn port(&self) -> Option<&str> {
        match self {
            Setup::Type { port, .. } => Some(port.as_deref().unwrap_or(CONSOLE_RX)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub id: String,
    /// The requirement the check tests, an id from `requirements`.
    pub req: Option<String>,
    /// The author's pointer at the likely fix, shown when the check fails.
    pub hint: Option<String>,
    pub what: What,
}

#[derive(Debug, Clone, PartialEq)]
pub enum What {
    SerialContains {
        text: String,
        when: When,
    },
    Is {
        pin: String,
        level: Level,
        when: When,
    },
    TogglesPerS {
        pin: String,
        bounds: Bounds,
        window: Window,
    },
    /// With `from_first_rise`, the window is counted from the pin's first
    /// turn-on, and that turn-on is one of the changes it can count.
    EdgeCount {
        pin: String,
        bounds: Bounds,
        window: Window,
        from_first_rise: bool,
    },
    PulseWidthMs {
        pin: String,
        bounds: Bounds,
        window: Window,
    },
    /// Every whole time the pin is low inside the window, from a
    /// turn-off to the turn-on after it, in ms.
    OffTimeMs {
        pin: String,
        bounds: Bounds,
        window: Window,
    },
    /// The time from one turn-on of the pin to the `rises`th after it
    /// (the next, for 1), in ms: every such period inside the window is
    /// inside `bounds`, and the window holds as many as it can at
    /// `bounds.max`.
    PeriodMs {
        pin: String,
        bounds: Bounds,
        window: Window,
        rises: usize,
    },
    /// The share of the window the pin is high, in percent.
    DutyPct {
        pin: String,
        bounds: Bounds,
        window: Window,
    },
    /// Every serial line in the window that `pattern` matches carries a
    /// number (its first group) inside `bounds`, and there is one.
    SerialNumber {
        pattern: String,
        bounds: Bounds,
        window: Window,
    },
    /// The count of serial lines in the window that `pattern` matches is
    /// inside `bounds`.
    SerialCount {
        pattern: String,
        bounds: Bounds,
        window: Window,
    },
    /// The display part `part` shows `rows` at some moment in the window
    /// (with `not`, any picture but `rows`). `of`: the check the picture
    /// comes from, for `inverted_of` and `not`.
    Display {
        part: String,
        rows: Vec<String>,
        not: bool,
        of: Option<String>,
        window: Window,
    },
    /// Every board prints a serial line in the window that `pattern`
    /// matches, and its first group is the same on all of them (two boards
    /// showing one pairing code). For files with boards only.
    SerialSame {
        pattern: String,
        window: Window,
    },
    /// The pin turns on inside the window for the first time at a moment
    /// in `bounds`, in ms after reset, and stays on to the window's end.
    TurnsOnMs {
        pin: String,
        bounds: Bounds,
        window: Window,
    },
    /// The values the field `field` of the part `part`'s state takes in
    /// the window (see [`crate::eval::state_value`]) meet `measure`.
    PartState {
        part: String,
        field: String,
        measure: Measure,
        window: Window,
    },
}

/// What a `part_state` check asks of the values its field takes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Measure {
    /// Every value in the window is inside the bounds, and there is one.
    Values(Bounds),
    /// The count of different values in the window is inside the bounds.
    Distinct(Bounds),
    /// The largest value less the smallest is inside the bounds.
    Spread(Bounds),
}

impl Measure {
    pub fn bounds(&self) -> Bounds {
        match self {
            Measure::Values(b) | Measure::Distinct(b) | Measure::Spread(b) => *b,
        }
    }

    /// The ask as `check.yaml` spells it.
    pub fn name(&self) -> &'static str {
        match self {
            Measure::Values(_) => "values",
            Measure::Distinct(_) => "distinct",
            Measure::Spread(_) => "spread",
        }
    }
}

/// When a `serial_contains` or `is` check applies, in ms after reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Within(u64),
    After(u64),
    Between(u64, u64),
}

/// `window_ms: [start, end]`, in ms after reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window(pub u64, pub u64);

/// Inclusive bounds; at least one is set.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bounds {
    pub min: Option<f64>,
    pub max: Option<f64>,
}

impl Bounds {
    pub fn contains(&self, v: f64) -> bool {
        self.min.is_none_or(|m| v >= m) && self.max.is_none_or(|m| v <= m)
    }
}

impl Check {
    fn pin_mut(&mut self) -> Option<&mut String> {
        match &mut self.what {
            What::SerialContains { .. }
            | What::SerialNumber { .. }
            | What::SerialCount { .. }
            | What::SerialSame { .. }
            | What::Display { .. }
            | What::PartState { .. } => None,
            What::Is { pin, .. }
            | What::TurnsOnMs { pin, .. }
            | What::TogglesPerS { pin, .. }
            | What::EdgeCount { pin, .. }
            | What::PulseWidthMs { pin, .. }
            | What::OffTimeMs { pin, .. }
            | What::PeriodMs { pin, .. }
            | What::DutyPct { pin, .. } => Some(pin),
        }
    }

    /// The pin the check watches, if it watches one.
    pub fn pin(&self) -> Option<&str> {
        match &self.what {
            What::SerialContains { .. }
            | What::SerialNumber { .. }
            | What::SerialCount { .. }
            | What::SerialSame { .. }
            | What::Display { .. }
            | What::PartState { .. } => None,
            What::Is { pin, .. }
            | What::TurnsOnMs { pin, .. }
            | What::TogglesPerS { pin, .. }
            | What::EdgeCount { pin, .. }
            | What::PulseWidthMs { pin, .. }
            | What::OffTimeMs { pin, .. }
            | What::PeriodMs { pin, .. }
            | What::DutyPct { pin, .. } => Some(pin),
        }
    }

    /// The kind name as `check.yaml` spells it.
    pub fn kind_name(&self) -> &'static str {
        match self.what {
            What::SerialContains { .. } => "serial_contains",
            What::Is { .. } => "is",
            What::TogglesPerS { .. } => "toggles_per_s",
            What::EdgeCount { .. } => "edge_count",
            What::PulseWidthMs { .. } => "pulse_width_ms",
            What::OffTimeMs { .. } => "off_time_ms",
            What::PeriodMs { .. } => "period_ms",
            What::DutyPct { .. } => "duty_pct",
            What::SerialNumber { .. } => "serial_number",
            What::SerialCount { .. } => "serial_count",
            What::Display { .. } => "display",
            What::SerialSame { .. } => "serial_same",
            What::TurnsOnMs { .. } => "turns_on_ms",
            What::PartState { .. } => "part_state",
        }
    }

    /// The last moment the check looks at, in ms after reset; `None` for
    /// a check that looks to the end of the run.
    pub fn ends_ms(&self) -> Option<u64> {
        let when = |w: &When| match w {
            When::Within(t) | When::Between(_, t) => Some(*t),
            When::After(_) => None,
        };
        match &self.what {
            What::SerialContains { when: w, .. } | What::Is { when: w, .. } => when(w),
            // Its window moves with the first turn-on, so it may look
            // anywhere in the run.
            What::EdgeCount {
                from_first_rise: true,
                ..
            } => None,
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
            | What::PartState { window, .. } => Some(window.1),
        }
    }
}

impl CheckFile {
    pub fn parse(yaml: &str) -> Result<Self, String> {
        let raw: RawFile = serde_norway::from_str(yaml).map_err(|e| e.to_string())?;
        raw.validate()
    }

    /// What `check` needs to be seen: its own event kind, and stimulus
    /// when the setup acts on it: any press or release (every check is
    /// judged under it), or a `set` or `type` at or before the check's
    /// last moment. A check that ends before the first `set` sees the
    /// start values, as a board does, and one that ends before the first
    /// `type` has had nothing typed.
    pub fn needs(&self, check: &Check) -> BTreeSet<Kind> {
        let mut kinds = BTreeSet::new();
        kinds.insert(match check.what {
            What::SerialContains { .. }
            | What::SerialNumber { .. }
            | What::SerialCount { .. }
            | What::SerialSame { .. } => Kind::Serial,
            What::Display { .. } => Kind::Display,
            What::PartState { .. } => Kind::PartState,
            _ => Kind::Pins,
        });
        let acts = self.setup.iter().any(|s| match s {
            Setup::Press { .. } | Setup::Release { .. } => true,
            Setup::Set { at_ms, .. } | Setup::Type { at_ms, .. } => {
                check.ends_ms().is_none_or(|end| *at_ms <= end)
            }
        });
        if acts {
            kinds.insert(Kind::Stimulus);
        }
        kinds
    }

    /// What the board calls `pin`: its label, else the pin's own name.
    pub fn label<'a>(&'a self, pin: &'a str) -> &'a str {
        let own = self.unboarded(pin);
        self.labels
            .iter()
            .find(|(p, _)| p == pin || p == own)
            .map_or(pin, |(_, l)| l.as_str())
    }

    /// `pin` without the board label in front of it (`user_led` for
    /// `A.user_led`), when the file has boards.
    fn unboarded<'a>(&self, pin: &'a str) -> &'a str {
        match pin.split_once('.') {
            Some((b, rest)) if self.boards.iter().any(|x| x == b) => rest,
            _ => pin,
        }
    }

    /// The text of requirement `req`, if the file names it.
    pub fn requirement(&self, req: &str) -> Option<&str> {
        self.requirements
            .iter()
            .find(|(id, _)| id == req)
            .map(|(_, text)| text.as_str())
    }

    /// Whether a bare board, which ter hears through serial only, can grade
    /// `check`: a serial check the setup does not act on (see
    /// [`CheckFile::needs`]). A pin check can still be watched on the board
    /// (the LED blinks), but only the simulator grades it.
    pub fn board_grades(&self, check: &Check) -> bool {
        self.needs(check).iter().all(|k| *k == Kind::Serial)
    }

    /// Whether only the simulator can pass this file: any check that is not
    /// serial, or any `setup:`. The lesson page's sentence on where an
    /// exercise passes comes from the same rule (`check_needs_sim` in the
    /// curriculum's `tools/ter_sync.py`); change both together.
    pub fn needs_sim(&self) -> bool {
        !self.setup.is_empty() || !self.checks.iter().all(|c| self.board_grades(c))
    }

    /// The pins the checks watch, in check order, each once.
    /// With boards, each pin once per board, as `A.user_led`.
    pub fn watched_pins(&self) -> Vec<String> {
        let mut pins: Vec<String> = Vec::new();
        for pin in self.checks.iter().filter_map(Check::pin) {
            let each: Vec<String> = if self.boards.is_empty() {
                vec![pin.to_string()]
            } else {
                self.boards.iter().map(|b| format!("{b}.{pin}")).collect()
            };
            for pin in each {
                if !pins.contains(&pin) {
                    pins.push(pin);
                }
            }
        }
        pins
    }

    /// The setup with a time picked in each `at_ms` range, from `seed`:
    /// a run's press timing changes from one run to the next. Times are
    /// whole 10 ms.
    pub fn pick(&mut self, seed: u64) {
        let mut x = seed | 1;
        for &(i, lo, hi) in &self.at_ranges {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let steps = (hi - lo) / 10 + 1;
            set_at(&mut self.setup[i], lo + (x % steps) * 10);
        }
    }

    /// The file with the times a run picked in its `at_ms` ranges, read
    /// back from the stimuli the run applied: each ranged step takes the
    /// time of the stimulus on its pin that lies in its range. A step with
    /// none keeps its time (the run then differs from the setup).
    pub fn adopt(&self, applied: &[Stimulus]) -> CheckFile {
        let mut file = self.clone();
        for &(i, lo, hi) in &self.at_ranges {
            let pin = setup_pin(&self.setup[i]);
            let found = applied.iter().find(|s| {
                (lo..=hi).contains(&s.at_ms)
                    && match (&s.kind, &self.setup[i]) {
                        (StimulusKind::Press { name }, Setup::Press { .. })
                        | (StimulusKind::Release { name }, Setup::Release { .. })
                        | (StimulusKind::Set { name, .. }, Setup::Set { .. }) => Some(name.as_str()) == pin,
                        (StimulusKind::Type { name, .. }, Setup::Type { .. }) => {
                            Some(name.as_str()) == self.setup[i].port()
                        }
                        _ => false,
                    }
            });
            if let Some(s) = found {
                set_at(&mut file.setup[i], s.at_ms);
            }
        }
        file
    }

    /// The file as judged on board `board` alone: no boards, and every
    /// check's pin that board's (`A.user_led`), labelled as the file
    /// labels the pin.
    pub fn for_board(&self, board: &str) -> CheckFile {
        let mut file = self.clone();
        file.boards = Vec::new();
        file.at_ranges = Vec::new();
        file.programs = Vec::new();
        for check in &mut file.checks {
            if let Some(pin) = check.pin_mut() {
                *pin = format!("{board}.{pin}");
            }
        }
        let mut labels = Vec::new();
        for (pin, label) in &self.labels {
            labels.push((pin.clone(), label.clone()));
            if !pin.contains('.') {
                labels.push((format!("{board}.{pin}"), label.clone()));
            }
        }
        file.labels = labels;
        file
    }

    /// The display parts the checks look at, each once.
    pub fn display_parts(&self) -> Vec<String> {
        let mut parts: Vec<String> = Vec::new();
        for c in &self.checks {
            if let What::Display { part, .. } = &c.what
                && !parts.contains(part)
            {
                parts.push(part.clone());
            }
        }
        parts
    }

    /// The part state fields the checks read, `(part, field)`, each once.
    pub fn state_fields(&self) -> Vec<(String, String)> {
        let mut fields: Vec<(String, String)> = Vec::new();
        for c in &self.checks {
            if let What::PartState { part, field, .. } = &c.what
                && !fields.iter().any(|(p, f)| p == part && f == field)
            {
                fields.push((part.clone(), field.clone()));
            }
        }
        fields
    }

    /// The pins the setup presses and releases, each once.
    pub fn driven_pins(&self) -> Vec<String> {
        let mut pins: Vec<String> = Vec::new();
        for s in &self.setup {
            if let Setup::Press { pin, .. } | Setup::Release { pin, .. } = s
                && !pins.contains(pin)
            {
                pins.push(pin.clone());
            }
        }
        pins
    }

    /// The inputs the setup sets, each once.
    pub fn set_pins(&self) -> Vec<String> {
        let mut pins: Vec<String> = Vec::new();
        for s in &self.setup {
            if let Setup::Set { pin, .. } = s
                && !pins.contains(pin)
            {
                pins.push(pin.clone());
            }
        }
        pins
    }

    /// The serial inputs the setup types into, each once.
    pub fn typed_ports(&self) -> Vec<String> {
        let mut ports: Vec<String> = Vec::new();
        for port in self.setup.iter().filter_map(Setup::port) {
            if !ports.iter().any(|p| p == port) {
                ports.push(port.to_string());
            }
        }
        ports
    }

    /// Whether every serial input the setup types into is one of `pins`,
    /// the exercise's pin names; else what is wrong, naming the step.
    pub fn ports_known(&self, pins: &[String]) -> Result<(), String> {
        for (i, step) in self.setup.iter().enumerate() {
            let Some(port) = step.port() else { continue };
            if pins.iter().any(|p| p == port) {
                continue;
            }
            let which = match step {
                Setup::Type { port: None, .. } => format!(
                    "setup[{i}] types into the console, {CONSOLE_RX}, and the exercise has no pin of that name; give the step a port"
                ),
                _ => format!(
                    "setup[{i}] types into {port}, and the exercise has no pin of that name"
                ),
            };
            return Err(format!("{which} (its pins: {})", pins.join(", ")));
        }
        Ok(())
    }

    /// The setup as timed stimuli: a press with `hold_ms` is a press and a
    /// release. In time order; at one instant, in file order.
    pub fn stimuli(&self) -> Vec<Stimulus> {
        let mut out = Vec::new();
        for s in &self.setup {
            match s {
                Setup::Press {
                    pin,
                    at_ms,
                    hold_ms,
                } => {
                    out.push(Stimulus {
                        at_ms: *at_ms,
                        kind: StimulusKind::Press { name: pin.clone() },
                    });
                    if let Some(hold) = hold_ms {
                        out.push(Stimulus {
                            at_ms: at_ms + hold,
                            kind: StimulusKind::Release { name: pin.clone() },
                        });
                    }
                }
                Setup::Release { pin, at_ms } => out.push(Stimulus {
                    at_ms: *at_ms,
                    kind: StimulusKind::Release { name: pin.clone() },
                }),
                Setup::Set { pin, value, at_ms } => out.push(Stimulus {
                    at_ms: *at_ms,
                    kind: StimulusKind::Set {
                        name: pin.clone(),
                        value: *value,
                    },
                }),
                Setup::Type {
                    text, baud, at_ms, ..
                } => out.push(Stimulus {
                    at_ms: *at_ms,
                    kind: StimulusKind::Type {
                        name: s.port().unwrap_or(CONSOLE_RX).to_string(),
                        text: text.clone(),
                        baud: *baud,
                    },
                }),
            }
        }
        out.sort_by_key(|s| s.at_ms);
        out
    }
}

/// The time of setup step `step`.
fn set_at(step: &mut Setup, t: u64) {
    match step {
        Setup::Press { at_ms, .. }
        | Setup::Release { at_ms, .. }
        | Setup::Set { at_ms, .. }
        | Setup::Type { at_ms, .. } => *at_ms = t,
    }
}

/// The pin a press, release or set acts on.
fn setup_pin(step: &Setup) -> Option<&str> {
    match step {
        Setup::Press { pin, .. } | Setup::Release { pin, .. } | Setup::Set { pin, .. } => {
            Some(pin)
        }
        Setup::Type { .. } => None,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    timeout_ms: u64,
    #[serde(default)]
    boards: Vec<String>,
    #[serde(default)]
    programs: std::collections::BTreeMap<String, String>,
    run_minutes: Option<u64>,
    #[serde(default)]
    requirements: serde_norway::Mapping,
    #[serde(default)]
    labels: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    setup: Vec<RawSetup>,
    #[serde(rename = "assert", default)]
    asserts: Vec<RawCheck>,
    live: Option<RawLive>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLive {
    inputs: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSetup {
    press: Option<String>,
    release: Option<String>,
    set: Option<String>,
    #[serde(rename = "type")]
    typed: Option<String>,
    port: Option<String>,
    baud: Option<u32>,
    /// Absent, or present as a number or null.
    #[serde(default, deserialize_with = "present")]
    value: Option<Option<f64>>,
    at_ms: RawAt,
    hold_ms: Option<u64>,
    /// The board the step acts on, in a file with boards.
    board: Option<String>,
}

/// A setup time: a moment, or a range a run picks a moment in.
#[derive(Deserialize, Clone, Copy)]
#[serde(untagged)]
enum RawAt {
    At(u64),
    Range([u64; 2]),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCheck {
    id: String,
    req: Option<String>,
    hint: Option<String>,
    pin: Option<String>,
    serial_contains: Option<String>,
    is: Option<Level>,
    toggles_per_s: Option<Bounds>,
    edge_count: Option<Bounds>,
    pulse_width_ms: Option<Bounds>,
    off_time_ms: Option<Bounds>,
    period_ms: Option<Bounds>,
    rises: Option<usize>,
    from_first_rise: Option<bool>,
    duty_pct: Option<Bounds>,
    serial_number: Option<String>,
    serial_count: Option<String>,
    count: Option<Bounds>,
    serial_same: Option<String>,
    turns_on_ms: Option<Bounds>,
    display: Option<String>,
    part_state: Option<String>,
    field: Option<String>,
    values: Option<Bounds>,
    distinct: Option<Bounds>,
    spread: Option<Bounds>,
    rows: Option<Vec<String>>,
    inverted_of: Option<String>,
    not: Option<String>,
    min: Option<f64>,
    max: Option<f64>,
    within_ms: Option<u64>,
    after_ms: Option<u64>,
    between_ms: Option<[u64; 2]>,
    window_ms: Option<[u64; 2]>,
}

/// The longest `hint`, in characters: one or two sentences.
pub const HINT_MAX: usize = 400;

fn is_slug(s: &str) -> bool {
    !s.is_empty()
        && s.split('-').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

impl RawFile {
    fn validate(self) -> Result<CheckFile, String> {
        if self.timeout_ms == 0 {
            return Err("timeout_ms must be a positive number of milliseconds".into());
        }
        let boards = self.boards;
        if boards.len() == 1 {
            return Err("boards: name two boards or more, or leave it out for one".into());
        }
        for (n, b) in boards.iter().enumerate() {
            if b.len() != 1 || !b.chars().all(|c| c.is_ascii_uppercase()) {
                return Err(format!("boards: {b:?} is not one capital letter"));
            }
            if boards[..n].contains(b) {
                return Err(format!("boards: {b} repeats"));
            }
        }
        if !self.programs.is_empty() {
            let named: Vec<&String> = self.programs.keys().collect();
            let mut want: Vec<&String> = boards.iter().collect();
            want.sort();
            if named != want {
                return Err(format!(
                    "programs: name a program for each board ({}) and no other",
                    boards.join(", ")
                ));
            }
            if let Some(bad) = self.programs.values().find(|name| {
                !name.starts_with(|c: char| c.is_ascii_lowercase())
                    || !name
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            }) {
                return Err(format!("programs: {bad:?} is not a binary name"));
            }
        }
        // boards order, so A's program is first.
        let programs: Vec<(String, String)> = boards
            .iter()
            .filter_map(|b| self.programs.get(b).map(|p| (b.clone(), p.clone())))
            .collect();
        if self.run_minutes.is_some_and(|m| !(1..=9).contains(&m)) {
            return Err("run_minutes: a whole number of minutes, 1 to 9".into());
        }
        let mut at_ranges = Vec::new();
        let mut setup = Vec::new();
        for (i, raw) in self.setup.into_iter().enumerate() {
            let board = raw.board.clone();
            match (&board, boards.is_empty()) {
                (Some(_), true) => {
                    return Err(format!("setup[{i}]: board is for a file with boards"));
                }
                (None, false) => {
                    return Err(format!(
                        "setup[{i}] needs a board, one of {}",
                        boards.join(", ")
                    ));
                }
                (Some(b), false) if !boards.contains(b) => {
                    return Err(format!(
                        "setup[{i}]: board {b} is not one of {}",
                        boards.join(", ")
                    ));
                }
                _ => {}
            }
            if let RawAt::Range([lo, hi]) = raw.at_ms {
                if lo >= hi {
                    return Err(format!("setup[{i}]: at_ms must be [earliest, latest]"));
                }
                at_ranges.push((i, lo, hi));
            }
            let mut step = raw.validate(i)?;
            if let Some(b) = board {
                match &mut step {
                    Setup::Press { pin, .. } | Setup::Release { pin, .. } | Setup::Set { pin, .. } => {
                        *pin = format!("{b}.{pin}")
                    }
                    Setup::Type { port, .. } => {
                        *port = Some(format!("{b}.{}", port.as_deref().unwrap_or(CONSOLE_RX)))
                    }
                }
            }
            setup.push(step);
        }
        overlapping_typing(&setup)?;
        if self.asserts.is_empty() {
            return Err("the assert list is empty".into());
        }
        let mut requirements: Vec<(String, String)> = Vec::new();
        for (id, text) in self.requirements {
            let (Some(id), Some(text)) = (id.as_str(), text.as_str()) else {
                return Err("requirements: write each as `R1: \"what the program does\"`".into());
            };
            if id.is_empty()
                || !id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return Err(format!(
                    "requirement id {id:?} is not letters, digits, - and _"
                ));
            }
            if text.trim().is_empty() {
                return Err(format!("requirement {id} has no text"));
            }
            requirements.push((id.to_string(), text.trim().to_string()));
        }
        let mut ids = BTreeSet::new();
        let mut checks = Vec::new();
        for raw in self.asserts {
            if !is_slug(&raw.id) {
                return Err(format!("check id {:?} is not a slug", raw.id));
            }
            if !ids.insert(raw.id.clone()) {
                return Err(format!("check id {} repeats", raw.id));
            }
            match &raw.req {
                Some(req) if !requirements.iter().any(|(id, _)| id == req) => {
                    return Err(format!(
                        "check {}: req {req} is not in requirements",
                        raw.id
                    ));
                }
                None if !requirements.is_empty() => {
                    return Err(format!(
                        "check {}: needs a req, as the file has requirements",
                        raw.id
                    ));
                }
                _ => {}
            }
            if raw.serial_same.is_some() && boards.is_empty() {
                return Err(format!(
                    "check {}: serial_same compares boards; the file has none",
                    raw.id
                ));
            }
            checks.push(raw.validate()?);
        }
        if let Some((id, _)) = requirements
            .iter()
            .find(|(id, _)| !checks.iter().any(|c| c.req.as_ref() == Some(id)))
        {
            return Err(format!("requirement {id} has no assert that tests it"));
        }
        let checks = pictures(checks)?;
        let file = CheckFile {
            timeout_ms: self.timeout_ms,
            requirements,
            labels: Vec::new(),
            setup,
            checks,
            live_inputs: None,
            boards,
            at_ranges,
            programs,
            run_minutes: self.run_minutes,
        };
        let live_inputs = match self.live.and_then(|live| live.inputs) {
            Some(inputs) => {
                let mut kept: Vec<String> = Vec::new();
                for input in inputs {
                    let input = input.trim().to_string();
                    if input.is_empty() || input.len() > 64 || input.contains(char::is_whitespace) {
                        return Err(format!(
                            "live.inputs: {input:?} is not an input, part or pin name"
                        ));
                    }
                    if !kept.contains(&input) {
                        kept.push(input);
                    }
                }
                Some(kept)
            }
            None => None,
        };
        let pins = [
            file.watched_pins(),
            file.driven_pins(),
            file.set_pins(),
            file.display_parts(),
            file.state_fields()
                .into_iter()
                .flat_map(|(part, field)| [format!("{part}.{field}"), part])
                .collect(),
        ]
        .concat();
        let mut labels = Vec::new();
        for (pin, label) in self.labels {
            let boarded = |b: &String| pins.contains(&format!("{b}.{pin}"));
            if !pins.contains(&pin) && !file.boards.iter().any(boarded) {
                return Err(format!(
                    "labels: {pin} is not a pin a check watches or the setup drives"
                ));
            }
            let label = label.trim();
            if label.is_empty() || label.len() > 32 {
                return Err(format!("labels: {pin} needs a short label"));
            }
            labels.push((pin, label.to_string()));
        }
        Ok(CheckFile {
            labels,
            live_inputs,
            ..file
        })
    }
}

/// Display checks with the picture of the check they name
/// (`inverted_of`, `not`) filled in.
fn pictures(mut checks: Vec<Check>) -> Result<Vec<Check>, String> {
    let own: Vec<(String, Vec<String>)> = checks
        .iter()
        .filter_map(|c| match &c.what {
            What::Display { rows, of: None, .. } => Some((c.id.clone(), rows.clone())),
            _ => None,
        })
        .collect();
    for check in &mut checks {
        if let What::Display {
            rows,
            not,
            of: Some(of),
            ..
        } = &mut check.what
        {
            let Some((_, theirs)) = own.iter().find(|(id, _)| id == of) else {
                return Err(format!(
                    "check {}: {of} is not a display check with rows",
                    check.id
                ));
            };
            *rows = if *not {
                theirs.clone()
            } else {
                theirs
                    .iter()
                    .map(|r| {
                        r.chars()
                            .map(|c| if c == '1' { '0' } else { '1' })
                            .collect()
                    })
                    .collect()
            };
        }
    }
    Ok(checks)
}

/// A field that may be null, as `Some(None)`, apart from one left out.
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<f64>>, D::Error> {
    Option::<f64>::deserialize(d).map(Some)
}

/// The baud rates a `type` step may name.
const BAUDS: std::ops::RangeInclusive<u32> = 300..=4_000_000;

/// Two `type` steps on one port must not hold the line at once: the
/// second starts once the first has sent its last stop bit.
fn overlapping_typing(setup: &[Setup]) -> Result<(), String> {
    let spans: Vec<(usize, &str, u64, u64)> = setup
        .iter()
        .enumerate()
        .filter_map(|(i, s)| match s {
            Setup::Type {
                text, baud, at_ms, ..
            } => {
                let start = at_ms * 1_000_000;
                let end = start + uart::span_ns(text.len(), *baud);
                Some((i, s.port()?, start, end))
            }
            _ => None,
        })
        .collect();
    for (n, (i, port, start, end)) in spans.iter().enumerate() {
        for (j, other, o_start, o_end) in &spans[n + 1..] {
            if port == other && start < o_end && o_start < end {
                return Err(format!(
                    "setup[{i}] and setup[{j}] type into {port} at once: the text of setup[{i}] takes {:.3} ms",
                    (end - start) as f64 / 1e6
                ));
            }
        }
    }
    Ok(())
}

impl RawSetup {
    fn validate(self, i: usize) -> Result<Setup, String> {
        let at_ms = match self.at_ms {
            RawAt::At(t) | RawAt::Range([t, _]) => t,
        };
        let one_of = || format!("setup[{i}] needs exactly one of press, release, set, type");
        if let Some(text) = self.typed {
            if self.press.is_some() || self.release.is_some() || self.set.is_some() {
                return Err(one_of());
            }
            if self.hold_ms.is_some() {
                return Err(format!("setup[{i}]: hold_ms is for press only"));
            }
            if self.value.is_some() {
                return Err(format!("setup[{i}]: value is for set only"));
            }
            if text.is_empty() {
                return Err(format!("setup[{i}]: type needs the text to send"));
            }
            if self.port.as_deref().is_some_and(|p| p.trim().is_empty()) {
                return Err(format!(
                    "setup[{i}]: port is empty; leave it out for the console"
                ));
            }
            let baud = self.baud.unwrap_or(uart::DEFAULT_BAUD);
            if !BAUDS.contains(&baud) {
                return Err(format!(
                    "setup[{i}]: baud {baud} is not a serial rate ({} to {})",
                    BAUDS.start(),
                    BAUDS.end()
                ));
            }
            let bytes = uart::unescape(&text);
            return Ok(Setup::Type {
                text: String::from_utf8(bytes).expect("escapes are ASCII"),
                port: self.port,
                baud,
                at_ms,
            });
        }
        if self.port.is_some() || self.baud.is_some() {
            return Err(format!("setup[{i}]: port and baud are for type only"));
        }
        if let Some(pin) = self.set {
            if self.press.is_some() || self.release.is_some() {
                return Err(one_of());
            }
            if self.hold_ms.is_some() {
                return Err(format!("setup[{i}]: hold_ms is for press only"));
            }
            return match self.value {
                Some(value) if value.is_none_or(f64::is_finite) => Ok(Setup::Set {
                    pin,
                    value,
                    at_ms,
                }),
                Some(_) => Err(format!("setup[{i}]: value must be a number")),
                None => Err(format!("setup[{i}]: set needs a value")),
            };
        }
        if self.value.is_some() {
            return Err(format!("setup[{i}]: value is for set only"));
        }
        match (self.press, self.release) {
            (Some(pin), None) => {
                if self.hold_ms == Some(0) {
                    return Err(format!("setup[{i}]: hold_ms must be positive"));
                }
                Ok(Setup::Press {
                    pin,
                    at_ms,
                    hold_ms: self.hold_ms,
                })
            }
            (None, Some(pin)) if self.hold_ms.is_none() => Ok(Setup::Release {
                pin,
                at_ms,
            }),
            (None, Some(_)) => Err(format!("setup[{i}]: hold_ms is for press only")),
            _ => Err(one_of()),
        }
    }
}

impl RawCheck {
    fn validate(self) -> Result<Check, String> {
        let id = self.id;
        let req = self.req;
        let err = |m: String| format!("check {id}: {m}");
        let hint = match self.hint.as_deref().map(str::trim) {
            None => None,
            Some("") => return Err(err("hint is empty".into())),
            Some(h) if h.chars().count() > HINT_MAX => {
                return Err(err(format!(
                    "hint is longer than {HINT_MAX} characters; one or two sentences"
                )));
            }
            Some(h) => Some(h.to_string()),
        };
        let kinds = [
            self.serial_contains.is_some(),
            self.is.is_some(),
            self.toggles_per_s.is_some(),
            self.edge_count.is_some(),
            self.pulse_width_ms.is_some(),
            self.off_time_ms.is_some(),
            self.period_ms.is_some(),
            self.duty_pct.is_some(),
            self.serial_number.is_some(),
            self.serial_count.is_some(),
            self.display.is_some(),
            self.serial_same.is_some(),
            self.turns_on_ms.is_some(),
            self.part_state.is_some(),
        ];
        if kinds.iter().filter(|k| **k).count() != 1 {
            return Err(err(
                "needs exactly one of serial_contains, is, toggles_per_s, edge_count, pulse_width_ms, off_time_ms, period_ms, duty_pct, serial_number, serial_count, serial_same, turns_on_ms, display, part_state"
                    .into(),
            ));
        }
        if self.part_state.is_none()
            && (self.field.is_some()
                || self.values.is_some()
                || self.distinct.is_some()
                || self.spread.is_some())
        {
            return Err(err(
                "field, values, distinct and spread are for part_state".into()
            ));
        }
        if self.display.is_none()
            && (self.rows.is_some() || self.inverted_of.is_some() || self.not.is_some())
        {
            return Err(err("rows, inverted_of and not are for display".into()));
        }
        if self.rises.is_some() && self.period_ms.is_none() {
            return Err(err("rises is for period_ms".into()));
        }
        if self.rises == Some(0) {
            return Err(err("rises must be 1 or more".into()));
        }
        if self.from_first_rise.is_some() && self.edge_count.is_none() {
            return Err(err("from_first_rise is for edge_count".into()));
        }
        if self.count.is_some() && self.serial_count.is_none() {
            return Err(err("count is for serial_count".into()));
        }
        if self.serial_number.is_none() && (self.min.is_some() || self.max.is_some()) {
            return Err(err(
                "min and max are for serial_number; other kinds take {min, max}".into(),
            ));
        }

        let when = || -> Result<When, String> {
            let set = [
                self.within_ms.map(When::Within),
                self.after_ms.map(When::After),
                self.between_ms.map(|[a, b]| When::Between(a, b)),
            ];
            let set: Vec<When> = set.into_iter().flatten().collect();
            if set.len() != 1 || self.window_ms.is_some() {
                return Err(err(
                    "needs exactly one of within_ms, after_ms, between_ms".into()
                ));
            }
            if let When::Between(a, b) = set[0]
                && a > b
            {
                return Err(err("between_ms must be [start, end]".into()));
            }
            Ok(set[0])
        };
        let window = || -> Result<Window, String> {
            if self.within_ms.is_some() || self.after_ms.is_some() || self.between_ms.is_some() {
                return Err(err(
                    "takes window_ms, not within_ms, after_ms or between_ms".into(),
                ));
            }
            match self.window_ms {
                Some([a, b]) if a < b => Ok(Window(a, b)),
                Some(_) => Err(err("window_ms must be [start, end] with start < end".into())),
                None => Err(err("needs window_ms".into())),
            }
        };
        let pin = || -> Result<String, String> {
            self.pin.clone().ok_or_else(|| err("needs a pin".into()))
        };
        let bounds = |b: Bounds| -> Result<Bounds, String> {
            let ok = |v: Option<f64>| v.is_none_or(|v| v.is_finite() && v >= 0.0);
            if (b.min.is_none() && b.max.is_none()) || !ok(b.min) || !ok(b.max) {
                return Err(err("bounds must be {min, max}, non-negative".into()));
            }
            if let (Some(lo), Some(hi)) = (b.min, b.max)
                && lo > hi
            {
                return Err(err("min is above max".into()));
            }
            Ok(b)
        };

        let what = if let Some(part) = self.part_state.clone() {
            if self.pin.is_some() {
                return Err(err("part_state takes no pin; it names the part".into()));
            }
            let part = part.trim().to_string();
            let named = |s: &str| {
                !s.is_empty()
                    && s.split('.').all(|k| {
                        !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    })
            };
            if part.is_empty() || part.contains(['.', ' ']) {
                return Err(err("part_state names a part id of the board, as u1".into()));
            }
            let Some(field) = self.field.clone().filter(|f| named(f)) else {
                return Err(err(
                    "part_state needs a field of the part's state: a key, or a dotted path as chips.0.intensity"
                        .into(),
                ));
            };
            let measure = match (self.values, self.distinct, self.spread) {
                (Some(b), None, None) => Measure::Values(bounds(b)?),
                (None, Some(b), None) => Measure::Distinct(bounds(b)?),
                (None, None, Some(b)) => Measure::Spread(bounds(b)?),
                _ => {
                    return Err(err(
                        "part_state needs exactly one of values, distinct, spread".into(),
                    ));
                }
            };
            What::PartState {
                part,
                field,
                measure,
                window: window()?,
            }
        } else if let Some(part) = self.display.clone() {
            if self.pin.is_some() {
                return Err(err("display takes no pin; it names the part".into()));
            }
            let picked = [
                self.rows.is_some(),
                self.inverted_of.is_some(),
                self.not.is_some(),
            ];
            if picked.iter().filter(|p| **p).count() != 1 {
                return Err(err(
                    "display needs exactly one of rows, inverted_of, not".into()
                ));
            }
            let rows = self.rows.clone().unwrap_or_default();
            if self.rows.is_some() {
                let w = rows.first().map_or(0, String::len);
                if rows.is_empty()
                    || w == 0
                    || rows
                        .iter()
                        .any(|r| r.len() != w || !r.chars().all(|c| c == '0' || c == '1'))
                {
                    return Err(err(
                        "rows are strings of 0 and 1, one per row, all as long".into()
                    ));
                }
            }
            What::Display {
                part,
                rows,
                not: self.not.is_some(),
                of: self.inverted_of.clone().or_else(|| self.not.clone()),
                window: window()?,
            }
        } else if let Some(pattern) = self.serial_number.clone() {
            if self.pin.is_some() {
                return Err(err("serial_number takes no pin".into()));
            }
            let groups = regex::Regex::new(&pattern)
                .map_err(|e| err(format!("serial_number is not a regex: {e}")))?
                .captures_len();
            if groups < 2 {
                return Err(err(
                    "serial_number needs a group around the number, as in '(\\d+) mV'".into(),
                ));
            }
            let finite = |v: Option<f64>| v.is_none_or(f64::is_finite);
            if (self.min.is_none() && self.max.is_none()) || !finite(self.min) || !finite(self.max)
            {
                return Err(err("serial_number needs min, max or both".into()));
            }
            if let (Some(lo), Some(hi)) = (self.min, self.max)
                && lo > hi
            {
                return Err(err("min is above max".into()));
            }
            What::SerialNumber {
                pattern,
                bounds: Bounds {
                    min: self.min,
                    max: self.max,
                },
                window: window()?,
            }
        } else if let Some(pattern) = self.serial_count.clone() {
            if self.pin.is_some() {
                return Err(err("serial_count takes no pin".into()));
            }
            regex::Regex::new(&pattern)
                .map_err(|e| err(format!("serial_count is not a regex: {e}")))?;
            let Some(b) = self.count else {
                return Err(err(
                    "serial_count needs count: {min, max}, the number of matching lines".into(),
                ));
            };
            What::SerialCount {
                pattern,
                bounds: bounds(b)?,
                window: window()?,
            }
        } else if let Some(pattern) = self.serial_same.clone() {
            if self.pin.is_some() {
                return Err(err("serial_same takes no pin".into()));
            }
            let groups = regex::Regex::new(&pattern)
                .map_err(|e| err(format!("serial_same is not a regex: {e}")))?
                .captures_len();
            if groups < 2 {
                return Err(err(
                    "serial_same needs a group around the part to compare, as in 'code (\\d{6})'"
                        .into(),
                ));
            }
            What::SerialSame {
                pattern,
                window: window()?,
            }
        } else if let Some(b) = self.turns_on_ms {
            What::TurnsOnMs {
                pin: pin()?,
                bounds: bounds(b)?,
                window: window()?,
            }
        } else if let Some(b) = self.period_ms {
            let b = bounds(b)?;
            let Some(max) = b.max else {
                return Err(err(
                    "period_ms needs a max: the longest time from one turn-on to the next".into(),
                ));
            };
            if max == 0.0 {
                return Err(err("period_ms max must be positive".into()));
            }
            let window = window()?;
            if ((window.1 - window.0) as f64) < 2.0 * max {
                return Err(err(
                    "period_ms needs a window_ms at least twice max long, to hold a whole period"
                        .into(),
                ));
            }
            What::PeriodMs {
                pin: pin()?,
                bounds: b,
                window,
                rises: self.rises.unwrap_or(1),
            }
        } else if let Some(b) = self.off_time_ms {
            What::OffTimeMs {
                pin: pin()?,
                bounds: bounds(b)?,
                window: window()?,
            }
        } else if let Some(b) = self.duty_pct {
            let b = bounds(b)?;
            if b.min.is_some_and(|v| v > 100.0) || b.max.is_some_and(|v| v > 100.0) {
                return Err(err("duty_pct bounds are from 0 to 100".into()));
            }
            What::DutyPct {
                pin: pin()?,
                bounds: b,
                window: window()?,
            }
        } else if let Some(text) = self.serial_contains.clone() {
            if self.pin.is_some() {
                return Err(err("serial_contains takes no pin".into()));
            }
            if text.trim().is_empty() {
                return Err(err("serial_contains must not be empty".into()));
            }
            What::SerialContains {
                text,
                when: when()?,
            }
        } else if let Some(level) = self.is {
            What::Is {
                pin: pin()?,
                level,
                when: when()?,
            }
        } else if let Some(b) = self.toggles_per_s {
            What::TogglesPerS {
                pin: pin()?,
                bounds: bounds(b)?,
                window: window()?,
            }
        } else if let Some(b) = self.edge_count {
            What::EdgeCount {
                pin: pin()?,
                bounds: bounds(b)?,
                window: window()?,
                from_first_rise: self.from_first_rise.unwrap_or(false),
            }
        } else {
            What::PulseWidthMs {
                pin: pin()?,
                bounds: bounds(self.pulse_width_ms.expect("one kind is set"))?,
                window: window()?,
            }
        };
        Ok(Check {
            id,
            req,
            hint,
            what,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUTTON_BLINK: &str = "\
timeout_ms: 4000
setup:
  - press: user_button
    at_ms: 1000
    hold_ms: 1500
assert:
  - id: led-off-at-start
    pin: user_led
    is: low
    between_ms: [600, 950]
  - id: led-toggles-once-on-press
    pin: user_led
    edge_count: { min: 1, max: 1 }
    window_ms: [950, 1150]
  - id: banner
    serial_contains: \"ready\"
    within_ms: 2000
";

    #[test]
    fn only_serial_checks_without_setup_can_pass_on_a_board() {
        let serial = CheckFile::parse(
            "timeout_ms: 2000\nassert:\n  - id: banner\n    serial_contains: \"ready\"\n    within_ms: 2000\n",
        )
        .unwrap();
        assert!(serial.board_grades(&serial.checks[0]));
        assert!(!serial.needs_sim());

        let button = CheckFile::parse(BUTTON_BLINK).unwrap();
        assert!(button.needs_sim());
        // Under a `setup:` even the serial check needs the simulator's press.
        assert!(button.checks.iter().all(|c| !button.board_grades(c)));

        let pin = CheckFile::parse(
            "timeout_ms: 2000\nassert:\n  - id: banner\n    serial_contains: \"ready\"\n    within_ms: 2000\n  - id: on\n    pin: user_led\n    is: high\n    between_ms: [100, 200]\n",
        )
        .unwrap();
        assert!(pin.needs_sim());
        assert!(pin.board_grades(&pin.checks[0]));
        assert!(!pin.board_grades(&pin.checks[1]));
    }

    #[test]
    fn two_boards_may_each_have_a_program_and_say_how_long_a_run_takes() {
        let file = |extra: &str| {
            CheckFile::parse(&format!(
                "timeout_ms: 2000\nboards: [A, B]\n{extra}assert:\n  - id: on\n    pin: user_led\n    is: high\n    between_ms: [100, 200]\n"
            ))
        };
        let f = file("programs: {B: board_b, A: board_a}\nrun_minutes: 3\n").unwrap();
        assert_eq!(
            f.programs,
            vec![("A".into(), "board_a".into()), ("B".into(), "board_b".into())]
        );
        assert_eq!(f.run_minutes, Some(3));
        assert!(f.for_board("A").programs.is_empty());

        let plain = file("").unwrap();
        assert!(plain.programs.is_empty());
        assert_eq!(plain.run_minutes, None);

        for bad in [
            "programs: {A: board_a}\n",
            "programs: {A: board_a, B: board_b, C: board_c}\n",
            "programs: {A: board_a, B: Board-B}\n",
            "run_minutes: 0\n",
            "run_minutes: 10\n",
        ] {
            assert!(file(bad).is_err(), "{bad}");
        }
        assert!(
            CheckFile::parse("timeout_ms: 2000\nprograms: {A: a}\nassert:\n  - id: on\n    pin: user_led\n    is: high\n    between_ms: [100, 200]\n").is_err(),
            "programs without boards"
        );
    }

    #[test]
    fn a_curriculum_check_parses() {
        let f = CheckFile::parse(BUTTON_BLINK).unwrap();
        assert_eq!(f.timeout_ms, 4000);
        assert_eq!(f.checks.len(), 3);
        assert_eq!(
            f.checks[0].what,
            What::Is {
                pin: "user_led".into(),
                level: Level::Low,
                when: When::Between(600, 950)
            }
        );
        assert_eq!(
            f.checks[1].what,
            What::EdgeCount {
                pin: "user_led".into(),
                bounds: Bounds {
                    min: Some(1.0),
                    max: Some(1.0)
                },
                window: Window(950, 1150),
                from_first_rise: false,
            }
        );
        assert_eq!(f.watched_pins(), vec!["user_led".to_string()]);
        assert_eq!(f.driven_pins(), vec!["user_button".to_string()]);
    }

    #[test]
    fn a_press_with_hold_is_scheduled_as_press_then_release() {
        let f = CheckFile::parse(BUTTON_BLINK).unwrap();
        let press = |at_ms| Stimulus {
            at_ms,
            kind: StimulusKind::Press {
                name: "user_button".into(),
            },
        };
        let release = |at_ms| Stimulus {
            at_ms,
            kind: StimulusKind::Release {
                name: "user_button".into(),
            },
        };
        assert_eq!(f.stimuli(), vec![press(1000), release(2500)]);

        let two = "timeout_ms: 9000\nsetup:\n  - press: b\n    at_ms: 3000\n  - release: b\n    at_ms: 5000\n  - press: b\n    at_ms: 1000\n    hold_ms: 200\nassert:\n  - id: x\n    serial_contains: y\n    within_ms: 1\n";
        let f = CheckFile::parse(two).unwrap();
        let t: Vec<u64> = f.stimuli().iter().map(|s| s.at_ms).collect();
        assert_eq!(t, vec![1000, 1200, 3000, 5000], "time order");
    }

    #[test]
    fn needs_follow_the_kind_and_the_setup() {
        let f = CheckFile::parse(BUTTON_BLINK).unwrap();
        assert_eq!(f.needs(&f.checks[0]), [Kind::Pins, Kind::Stimulus].into());
        assert_eq!(f.needs(&f.checks[2]), [Kind::Serial, Kind::Stimulus].into());
        let plain = CheckFile::parse(
            "timeout_ms: 1\nassert:\n  - id: a\n    serial_contains: x\n    after_ms: 0\n",
        )
        .unwrap();
        assert_eq!(plain.needs(&plain.checks[0]), [Kind::Serial].into());
    }

    #[test]
    fn authoring_mistakes_are_refused() {
        let bad = |body: &str| {
            CheckFile::parse(&format!("timeout_ms: 5000\nassert:\n{body}")).unwrap_err()
        };
        assert!(bad("  - id: A\n    serial_contains: x\n    within_ms: 1\n").contains("slug"));
        assert!(bad("  - id: a\n    pin: p\n    is: high\n").contains("exactly one of within"));
        assert!(
            bad("  - id: a\n    pin: p\n    edge_count: {min: 1}\n").contains("needs window_ms")
        );
        assert!(
            bad("  - id: a\n    pin: p\n    edge_count: {}\n    window_ms: [0, 1]\n")
                .contains("bounds")
        );
        assert!(bad("  - id: a\n    is: high\n    after_ms: 1\n").contains("needs a pin"));
        assert!(bad("  - id: a\n    pin: p\n    is: middle\n    after_ms: 1\n").contains("middle"));
        assert!(
            bad("  - id: a\n    serial_contains: x\n    within_ms: 1\n  - id: a\n    serial_contains: y\n    within_ms: 1\n")
                .contains("repeats")
        );
        assert!(
            bad("  - id: a\n    pin: p\n    toggles_per_s: {min: 1}\n    window_ms: [5, 5]\n")
                .contains("start < end")
        );
        assert!(
            bad("  - id: a\n    serial_contains: x\n    within_ms: 1\n    colour: red\n")
                .contains("colour")
        );
        assert!(CheckFile::parse("timeout_ms: 5\nassert: []\n").is_err());
        assert!(
            CheckFile::parse("timeout_ms: 5\nsetup:\n  - release: b\n    at_ms: 1\n    hold_ms: 2\nassert:\n  - id: a\n    serial_contains: x\n    within_ms: 1\n")
                .unwrap_err()
                .contains("press only")
        );
    }

    #[test]
    fn a_period_check_parses_and_its_mistakes_are_refused() {
        let parse = |body: &str| CheckFile::parse(&format!("timeout_ms: 8000\nassert:\n{body}"));
        let f = parse(
            "  - id: flash-every\n    pin: user_led\n    period_ms: {min: 600, max: 1600}\n    window_ms: [1000, 7000]\n",
        )
        .unwrap();
        let c = &f.checks[0];
        assert_eq!(
            c.what,
            What::PeriodMs {
                pin: "user_led".into(),
                bounds: Bounds {
                    min: Some(600.0),
                    max: Some(1600.0)
                },
                window: Window(1000, 7000),
                rises: 1,
            }
        );
        assert_eq!(c.kind_name(), "period_ms");
        assert_eq!(c.pin(), Some("user_led"));
        assert_eq!(c.ends_ms(), Some(7000));
        assert!(f.needs_sim());
        let bad = |body: &str| parse(body).unwrap_err();
        assert!(
            bad("  - id: a\n    pin: p\n    period_ms: {min: 600}\n    window_ms: [0, 7000]\n")
                .contains("needs a max")
        );
        assert!(
            bad("  - id: a\n    pin: p\n    period_ms: {max: 0}\n    window_ms: [0, 7000]\n")
                .contains("positive")
        );
        assert!(
            bad("  - id: a\n    pin: p\n    period_ms: {max: 1600}\n    window_ms: [0, 3199]\n")
                .contains("twice max")
        );
        assert!(
            parse("  - id: a\n    pin: p\n    period_ms: {max: 1600}\n    window_ms: [0, 3200]\n")
                .is_ok()
        );
        assert!(
            bad("  - id: a\n    period_ms: {max: 100}\n    window_ms: [0, 1000]\n")
                .contains("needs a pin")
        );
        assert!(
            bad("  - id: a\n    pin: p\n    period_ms: {max: 100}\n    within_ms: 1000\n")
                .contains("takes window_ms")
        );
        assert!(
            bad("  - id: a\n    pin: p\n    period_ms: {max: 100}\n    toggles_per_s: {max: 1}\n    window_ms: [0, 1000]\n")
                .contains("exactly one of")
        );
    }

    #[test]
    fn a_beat_and_a_first_rise_window_parse_and_are_kept_to_their_kinds() {
        let parse = |body: &str| CheckFile::parse(&format!("timeout_ms: 8000\nassert:\n{body}"));
        let f = parse(
            "  - id: beat\n    pin: user_led\n    period_ms: {min: 800, max: 2000}\n    rises: 2\n    window_ms: [1000, 7000]\n  - id: pair\n    pin: user_led\n    edge_count: {min: 3}\n    window_ms: [0, 300]\n    from_first_rise: true\n",
        )
        .unwrap();
        assert!(matches!(f.checks[0].what, What::PeriodMs { rises: 2, .. }));
        assert_eq!(f.checks[0].ends_ms(), Some(7000));
        assert!(matches!(
            f.checks[1].what,
            What::EdgeCount {
                from_first_rise: true,
                window: Window(0, 300),
                ..
            }
        ));
        // Its window moves with the pin, so it may see any setup step.
        assert_eq!(f.checks[1].ends_ms(), None);
        let bad = |body: &str| parse(body).unwrap_err();
        assert!(
            bad("  - id: a\n    pin: p\n    period_ms: {max: 100}\n    rises: 0\n    window_ms: [0, 1000]\n")
                .contains("1 or more")
        );
        assert!(
            bad("  - id: a\n    pin: p\n    edge_count: {max: 1}\n    rises: 2\n    window_ms: [0, 1000]\n")
                .contains("rises is for period_ms")
        );
        assert!(
            bad("  - id: a\n    pin: p\n    period_ms: {max: 100}\n    from_first_rise: true\n    window_ms: [0, 1000]\n")
                .contains("from_first_rise is for edge_count")
        );
    }

    const DIAL: &str = "\
timeout_ms: 5000
requirements:
  R1: \"The program prints the voltage in mV.\"
  R2: \"Turning the dial to the top raises the reading.\"
setup:
  - set: pot
    value: 0.0
    at_ms: 0
  - set: pot
    value: 1.0
    at_ms: 3000
assert:
  - id: reads-low
    req: R1
    serial_number: '(\\d+) mV'
    max: 300
    window_ms: [500, 2900]
  - id: reads-high
    req: R2
    serial_number: '(\\d+) mV'
    min: 2900
    max: 3300
    window_ms: [3500, 5000]
  - id: dims
    req: R2
    pin: user_led
    duty_pct: {min: 70}
    window_ms: [3500, 5000]
";

    #[test]
    fn requirements_sets_and_value_checks_parse() {
        let f = CheckFile::parse(DIAL).unwrap();
        assert_eq!(
            f.requirements,
            vec![
                ("R1".into(), "The program prints the voltage in mV.".into()),
                (
                    "R2".into(),
                    "Turning the dial to the top raises the reading.".into()
                ),
            ]
        );
        assert_eq!(f.requirement("R2"), Some(f.requirements[1].1.as_str()));
        assert_eq!(f.requirement("R9"), None);
        assert_eq!(
            f.setup[1],
            Setup::Set {
                pin: "pot".into(),
                value: Some(1.0),
                at_ms: 3000
            }
        );
        assert_eq!(f.checks[1].req.as_deref(), Some("R2"));
        assert_eq!(
            f.checks[1].what,
            What::SerialNumber {
                pattern: r"(\d+) mV".into(),
                bounds: Bounds {
                    min: Some(2900.0),
                    max: Some(3300.0)
                },
                window: Window(3500, 5000)
            }
        );
        assert_eq!(f.checks[2].kind_name(), "duty_pct");
        assert_eq!(f.checks[2].pin(), Some("user_led"));
        assert_eq!(f.set_pins(), vec!["pot".to_string()]);
        assert!(f.driven_pins().is_empty());
        let set = |at_ms, value| Stimulus {
            at_ms,
            kind: StimulusKind::Set {
                name: "pot".into(),
                value,
            },
        };
        assert_eq!(f.stimuli(), vec![set(0, Some(0.0)), set(3000, Some(1.0))]);
        assert!(f.needs_sim());
    }

    #[test]
    fn a_set_acts_on_the_checks_that_end_at_or_after_it() {
        let f = CheckFile::parse(
            "timeout_ms: 5000\nsetup:\n  - set: pot\n    value: 1\n    at_ms: 3000\nassert:\n  - id: early\n    serial_number: '(\\d+)'\n    max: 1\n    window_ms: [0, 2999]\n  - id: edge\n    serial_contains: x\n    within_ms: 3000\n  - id: late\n    serial_contains: x\n    between_ms: [3500, 4000]\n  - id: open\n    serial_contains: x\n    after_ms: 0\n",
        )
        .unwrap();
        let [early, edge, late, open] = &f.checks[..] else {
            panic!()
        };
        assert_eq!(f.needs(early), [Kind::Serial].into());
        assert!(f.board_grades(early));
        assert_eq!(f.needs(edge), [Kind::Serial, Kind::Stimulus].into());
        assert_eq!(f.needs(late), [Kind::Serial, Kind::Stimulus].into());
        // `after_ms` has no end, so a set at any time acts on it.
        assert_eq!(f.needs(open), [Kind::Serial, Kind::Stimulus].into());
        // A setup still makes the file pass only in simulation.
        assert!(f.needs_sim());
    }

    #[test]
    fn requirement_mistakes_are_refused() {
        let file = |reqs: &str, asserts: &str| {
            CheckFile::parse(&format!(
                "timeout_ms: 5000\nrequirements:\n{reqs}assert:\n{asserts}"
            ))
        };
        let a = |id: &str, req: &str| {
            format!("  - id: {id}\n    req: {req}\n    serial_contains: x\n    within_ms: 1\n")
        };
        assert!(file("  R1: \"x\"\n", &a("a", "R1")).is_ok());
        assert_eq!(
            file("  R1: \"x\"\n", &a("a", "R2")).unwrap_err(),
            "check a: req R2 is not in requirements"
        );
        assert_eq!(
            file(
                "  R1: \"x\"\n  R2: \"y\"\n",
                &format!("{}{}", a("a", "R1"), a("b", "R1"))
            )
            .unwrap_err(),
            "requirement R2 has no assert that tests it"
        );
        assert_eq!(
            file(
                "  R1: \"x\"\n",
                &format!(
                    "{}  - id: b\n    serial_contains: y\n    within_ms: 1\n",
                    a("a", "R1")
                )
            )
            .unwrap_err(),
            "check b: needs a req, as the file has requirements"
        );
        assert!(
            file("  R1: \"\"\n", &a("a", "R1"))
                .unwrap_err()
                .contains("no text")
        );
        assert!(
            file("  \"R 1\": \"x\"\n", &a("a", "R 1"))
                .unwrap_err()
                .contains("not letters")
        );
        assert!(file("  R1: [x]\n", &a("a", "R1")).is_err());
        // A req with no requirements at all is not defined either.
        assert!(
            CheckFile::parse(&format!("timeout_ms: 5\nassert:\n{}", a("a", "R1")))
                .unwrap_err()
                .contains("not in requirements")
        );
    }

    #[test]
    fn set_and_value_check_mistakes_are_refused() {
        let setup = |step: &str| {
            CheckFile::parse(&format!(
                "timeout_ms: 5000\nsetup:\n{step}assert:\n  - id: a\n    serial_contains: x\n    within_ms: 1\n"
            ))
            .unwrap_err()
        };
        assert!(setup("  - set: pot\n    at_ms: 1\n").contains("set needs a value"));
        // serde refuses a word where the number goes.
        assert!(setup("  - set: pot\n    value: high\n    at_ms: 1\n").contains("value"));
        assert!(
            setup("  - set: pot\n    value: .nan\n    at_ms: 1\n")
                .contains("value must be a number")
        );
        assert!(
            setup("  - set: pot\n    value: 1\n    at_ms: 1\n    hold_ms: 5\n")
                .contains("press only")
        );
        assert!(setup("  - press: b\n    value: 1\n    at_ms: 1\n").contains("set only"));
        assert!(
            setup("  - press: b\n    set: pot\n    value: 1\n    at_ms: 1\n")
                .contains("exactly one of press, release, set")
        );

        let bad = |body: &str| {
            CheckFile::parse(&format!("timeout_ms: 5000\nassert:\n  - id: a\n{body}")).unwrap_err()
        };
        let window = "    window_ms: [0, 1000]\n";
        assert!(
            bad(&format!("    serial_number: '(\\d+'\n    min: 1\n{window}"))
                .contains("not a regex")
        );
        assert!(
            bad(&format!(
                "    serial_number: '\\d+ mV'\n    min: 1\n{window}"
            ))
            .contains("group")
        );
        assert!(
            bad(&format!("    serial_number: '(\\d+)'\n{window}")).contains("min, max or both")
        );
        assert!(
            bad(&format!(
                "    serial_number: '(\\d+)'\n    min: 5\n    max: 1\n{window}"
            ))
            .contains("min is above max")
        );
        assert!(bad("    serial_number: '(\\d+)'\n    min: 1\n").contains("needs window_ms"));
        assert!(
            bad(&format!(
                "    serial_number: '(\\d+)'\n    pin: p\n    min: 1\n{window}"
            ))
            .contains("takes no pin")
        );
        assert!(
            bad(&format!(
                "    pin: p\n    edge_count: {{min: 1}}\n    min: 1\n{window}"
            ))
            .contains("min and max are for serial_number")
        );
        assert!(
            bad(&format!(
                "    pin: p\n    duty_pct: {{min: 50, max: 101}}\n{window}"
            ))
            .contains("0 to 100")
        );
        assert!(bad(&format!("    duty_pct: {{min: 50}}\n{window}")).contains("needs a pin"));
    }

    /// Every check file in the curriculum still parses. Read only; skipped
    /// where the curriculum is not checked out beside this repo.
    #[test]
    fn a_hint_and_labels_parse_and_their_mistakes_are_refused() {
        let f = CheckFile::parse(
            "timeout_ms: 2000\nlabels:\n  user_led: LD2\n  user_button: B1\nsetup:\n  - press: user_button\n    at_ms: 700\nassert:\n  - id: blink\n    pin: user_led\n    toggles_per_s: { min: 1 }\n    window_ms: [0, 1000]\n    hint: \"  Is LD2 set up as an output?  \"\n  - id: plain\n    serial_contains: x\n    within_ms: 1\n",
        )
        .unwrap();
        assert_eq!(
            f.checks[0].hint.as_deref(),
            Some("Is LD2 set up as an output?")
        );
        assert_eq!(f.checks[1].hint, None);
        assert_eq!(f.label("user_led"), "LD2");
        assert_eq!(f.label("user_button"), "B1");
        assert_eq!(f.label("buzzer"), "buzzer");
        let bad = |head: &str, extra: &str| {
            CheckFile::parse(&format!(
                "timeout_ms: 2000\n{head}assert:\n  - id: a\n    pin: user_led\n    is: high\n    after_ms: 1\n{extra}"
            ))
            .unwrap_err()
        };
        assert!(bad("", "    hint: \"  \"\n").contains("hint is empty"));
        let long = "x".repeat(HINT_MAX + 1);
        assert!(bad("", &format!("    hint: {long}\n")).contains("longer than 400"));
        assert!(bad("", "    hint: [a, b]\n").contains("hint"));
        assert!(bad("labels:\n  buzzer: BZ\n", "").contains("buzzer is not a pin"));
        assert!(bad("labels:\n  user_led: \"\"\n", "").contains("short label"));
        let wide = "L".repeat(33);
        assert!(bad(&format!("labels:\n  user_led: {wide}\n"), "").contains("short label"));
        assert!(bad("labels: [LD2]\n", "").contains("labels"));
    }

    #[test]
    fn live_inputs_parse_and_are_for_the_live_view_only() {
        let head = "timeout_ms: 1000\nassert:\n  - id: a\n    pin: user_led\n    is: high\n    after_ms: 1\n";
        let f = CheckFile::parse(head).unwrap();
        assert_eq!(f.live_inputs, None);
        let f = CheckFile::parse(&format!(
            "{head}live:\n  inputs: [user_button, \" btn1.pressed\", user_button]\n"
        ))
        .unwrap();
        assert_eq!(
            f.live_inputs,
            Some(vec!["user_button".to_string(), "btn1.pressed".to_string()])
        );
        assert_eq!(
            CheckFile::parse(&format!("{head}live:\n  inputs: []\n"))
                .unwrap()
                .live_inputs,
            Some(Vec::new())
        );
        let bad = |live: &str| CheckFile::parse(&format!("{head}{live}")).unwrap_err();
        assert!(bad("live:\n  inputs: [\"\"]\n").contains("live.inputs"));
        assert!(bad("live:\n  inputs: [\"a b\"]\n").contains("live.inputs"));
        assert!(bad("live:\n  shown: [a]\n").contains("shown"));
    }

    #[test]
    fn the_curriculum_check_files_still_parse() {
        let root = std::env::var_os("TER_CURRICULUM_EXERCISES")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| "/workspace/group/ter-curriculum/exercises".into());
        if !root.is_dir() {
            eprintln!("skipped: no curriculum at {}", root.display());
            return;
        }
        fn walk(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, found);
                } else if path.file_name().is_some_and(|n| n == "check.yaml") {
                    found.push(path);
                }
            }
        }
        let mut found = Vec::new();
        walk(&root, &mut found);
        assert!(!found.is_empty(), "no check.yaml under {}", root.display());
        let failed: Vec<String> = found
            .iter()
            .filter_map(|path| {
                let text = std::fs::read_to_string(path).unwrap();
                CheckFile::parse(&text)
                    .err()
                    .map(|e| format!("{}: {e}", path.display()))
            })
            .collect();
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    #[test]
    fn a_part_state_check_names_a_part_a_field_and_one_ask() {
        let f = CheckFile::parse(
            r#"timeout_ms: 3200
labels:
  u1.display_buffer: "the matrix's brightness"
assert:
  - id: fades
    part_state: u1
    field: display_buffer
    distinct: { min: 16 }
    window_ms: [0, 3200]
  - id: swings
    part_state: u1
    field: chips.0.intensity
    spread: { min: 15, max: 15 }
    window_ms: [0, 3200]
  - id: in-range
    part_state: u1
    field: display_buffer
    values: { max: 247 }
    window_ms: [0, 3200]
"#,
        )
        .unwrap();
        assert_eq!(
            f.checks[0].what,
            What::PartState {
                part: "u1".into(),
                field: "display_buffer".into(),
                measure: Measure::Distinct(Bounds {
                    min: Some(16.0),
                    max: None
                }),
                window: Window(0, 3200),
            }
        );
        assert!(matches!(
            f.checks[1].what,
            What::PartState {
                measure: Measure::Spread(_),
                ..
            }
        ));
        assert!(matches!(
            f.checks[2].what,
            What::PartState {
                measure: Measure::Values(_),
                ..
            }
        ));
        assert_eq!(
            f.state_fields(),
            [
                ("u1".to_string(), "display_buffer".to_string()),
                ("u1".to_string(), "chips.0.intensity".to_string()),
            ]
        );
        assert!(f.display_parts().is_empty());
        assert_eq!(f.needs(&f.checks[0]), [Kind::PartState].into());
        assert!(f.needs_sim());
        assert_eq!(f.checks[0].kind_name(), "part_state");
        assert_eq!(f.checks[0].ends_ms(), Some(3200));
        assert_eq!(f.label("u1.display_buffer"), "the matrix's brightness");

        let bad =
            |a: &str| CheckFile::parse(&format!("timeout_ms: 3200\nassert:\n{a}")).unwrap_err();
        let w = "window_ms: [0, 3200]";
        assert!(
            bad(&format!(
                "  - {{id: a, part_state: u1, distinct: {{min: 2}}, {w}}}"
            ))
            .contains("needs a field")
        );
        assert!(
            bad(&format!(
                "  - {{id: a, part_state: u1, field: 'a..b', distinct: {{min: 2}}, {w}}}"
            ))
            .contains("needs a field")
        );
        assert!(
            bad(&format!("  - {{id: a, part_state: u1, field: f, {w}}}"))
                .contains("exactly one of values, distinct, spread")
        );
        assert!(
            bad(&format!(
                "  - {{id: a, part_state: u1, field: f, values: {{min: 1}}, spread: {{min: 1}}, {w}}}"
            ))
            .contains("exactly one of values, distinct, spread")
        );
        assert!(
            bad(&format!(
                "  - {{id: a, part_state: u1, field: f, distinct: {{}}, {w}}}"
            ))
            .contains("bounds must be")
        );
        assert!(
            bad("  - {id: a, part_state: u1, field: f, distinct: {min: 2}}").contains("window_ms")
        );
        assert!(
            bad(&format!(
                "  - {{id: a, part_state: u1, pin: p, field: f, distinct: {{min: 2}}, {w}}}"
            ))
            .contains("takes no pin")
        );
        assert!(
            bad(&format!(
                "  - {{id: a, part_state: u1.x, field: f, distinct: {{min: 2}}, {w}}}"
            ))
            .contains("part id")
        );
        assert!(
            bad(&format!(
                "  - {{id: a, display: u1, rows: [\"1\"], field: f, {w}}}"
            ))
            .contains("are for part_state")
        );
        // A label names the field as part.field.
        assert!(
            CheckFile::parse(&format!(
                "timeout_ms: 3200\nlabels:\n  u1.other: x\nassert:\n  - {{id: a, part_state: u1, field: f, distinct: {{min: 2}}, {w}}}"
            ))
            .unwrap_err()
            .contains("labels: u1.other")
        );
    }

    #[test]
    fn a_display_check_reads_rows_or_the_check_it_comes_from() {
        let f = CheckFile::parse(
            "timeout_ms: 2000
assert:
  - id: a
    display: u1
    rows: [\"1100\", \"0011\"]
    window_ms: [100, 200]
  - id: b
    display: u1
    inverted_of: a
    window_ms: [300, 400]
  - id: c
    display: u1
    not: a
    window_ms: [300, 400]
",
        )
        .unwrap();
        let rows = |c: &Check| match &c.what {
            What::Display { rows, not, .. } => (rows.join("/"), *not),
            _ => panic!(),
        };
        assert_eq!(rows(&f.checks[0]), ("1100/0011".into(), false));
        assert_eq!(rows(&f.checks[1]), ("0011/1100".into(), false));
        assert_eq!(rows(&f.checks[2]), ("1100/0011".into(), true));
        assert_eq!(f.display_parts(), ["u1"]);
        assert_eq!(f.needs(&f.checks[0]), [Kind::Display].into());
        assert!(f.needs_sim());
        assert_eq!(f.checks[0].kind_name(), "display");

        let bad = |yaml: &str| {
            CheckFile::parse(&format!("timeout_ms: 2000\nassert:\n{yaml}")).unwrap_err()
        };
        assert!(
            bad("  - {id: a, display: u1, rows: [\"12\"], window_ms: [0, 1]}").contains("rows")
        );
        assert!(
            bad("  - {id: a, display: u1, rows: [\"10\", \"1\"], window_ms: [0, 1]}")
                .contains("rows")
        );
        assert!(bad("  - {id: a, display: u1, window_ms: [0, 1]}").contains("exactly one of rows"));
        assert!(
            bad("  - {id: a, display: u1, inverted_of: z, window_ms: [0, 1]}").contains("z is not")
        );
        assert!(bad("  - {id: a, display: u1, rows: [\"1\"]}").contains("window_ms"));
        assert!(
            bad("  - {id: a, pin: x, is: high, within_ms: 1, rows: [\"1\"]}")
                .contains("for display")
        );
    }

    #[test]
    fn a_set_may_be_null_for_nothing_to_sense() {
        let f = CheckFile::parse(
            "timeout_ms: 2000
setup:
  - set: dist
    value: 20
    at_ms: 0
  - set: dist
    value: null
    at_ms: 1000
assert:
  - id: a
    serial_contains: x
    within_ms: 2000
",
        )
        .unwrap();
        assert_eq!(
            f.setup[1],
            Setup::Set {
                pin: "dist".into(),
                value: None,
                at_ms: 1000
            }
        );
        assert_eq!(
            f.stimuli()[1].kind,
            StimulusKind::Set {
                name: "dist".into(),
                value: None
            }
        );
        let missing = CheckFile::parse(
            "timeout_ms: 2000\nsetup:\n  - {set: dist, at_ms: 0}\nassert:\n  - {id: a, serial_contains: x, within_ms: 1}",
        )
        .unwrap_err();
        assert!(missing.contains("set needs a value"), "{missing}");
    }
    #[test]
    fn a_type_step_parses_and_its_mistakes_are_refused() {
        let f = CheckFile::parse(
            "timeout_ms: 3000
setup:
  - type: a
    at_ms: 1000
  - type: 'stop\\r'
    port: cmd_rx
    baud: 9600
    at_ms: 2000
assert:
  - id: a
    serial_contains: Key A
    within_ms: 3000
",
        )
        .unwrap();
        assert_eq!(
            f.setup[0],
            Setup::Type {
                text: "a".into(),
                port: None,
                baud: 115_200,
                at_ms: 1000
            }
        );
        // `\r` written out in a single-quoted string is the one byte.
        assert_eq!(
            f.setup[1],
            Setup::Type {
                text: "stop\r".into(),
                port: Some("cmd_rx".into()),
                baud: 9600,
                at_ms: 2000
            }
        );
        assert_eq!(f.typed_ports(), ["console_rx", "cmd_rx"]);
        assert_eq!(
            f.stimuli()[0].kind,
            StimulusKind::Type {
                name: "console_rx".into(),
                text: "a".into(),
                baud: 115_200
            }
        );
        // A setup step needs the simulator, as a set does.
        assert!(f.needs_sim());
        assert!(f.needs(&f.checks[0]).contains(&Kind::Stimulus));
        assert_eq!(
            f.ports_known(&["console_rx".into(), "cmd_rx".into(), "led".into()]),
            Ok(())
        );
        let unknown = f
            .ports_known(&["console_rx".into(), "led".into()])
            .unwrap_err();
        assert_eq!(
            unknown,
            "setup[1] types into cmd_rx, and the exercise has no pin of that name (its pins: console_rx, led)"
        );
        let console = f.ports_known(&["cmd_rx".into()]).unwrap_err();
        assert!(
            console.starts_with("setup[0] types into the console, console_rx"),
            "{console}"
        );

        let setup = |step: &str| {
            CheckFile::parse(&format!(
                "timeout_ms: 5000\nsetup:\n{step}assert:\n  - id: a\n    serial_contains: x\n    within_ms: 1\n"
            ))
            .unwrap_err()
        };
        assert_eq!(
            setup("  - type: ''\n    at_ms: 1\n"),
            "setup[0]: type needs the text to send"
        );
        assert!(setup("  - type: a\n    port: ' '\n    at_ms: 1\n").contains("port is empty"));
        assert!(
            setup("  - type: a\n    baud: 0\n    at_ms: 1\n")
                .contains("baud 0 is not a serial rate")
        );
        assert!(setup("  - type: a\n    value: 1\n    at_ms: 1\n").contains("set only"));
        assert!(setup("  - type: a\n    hold_ms: 1\n    at_ms: 1\n").contains("press only"));
        assert!(
            setup("  - type: a\n    press: b\n    at_ms: 1\n")
                .contains("exactly one of press, release, set, type")
        );
        assert!(setup("  - press: b\n    baud: 9600\n    at_ms: 1\n").contains("for type only"));
        // Ten bytes at 115200 hold the line 0.955 ms: 1 ms later is free.
        assert!(
            setup("  - type: abcdefghij\n    at_ms: 1\n  - type: k\n    at_ms: 1\n")
                .contains("setup[0] and setup[1] type into console_rx at once")
        );
        CheckFile::parse(
            "timeout_ms: 5000\nsetup:\n  - type: abcdefghij\n    at_ms: 1\n  - type: k\n    at_ms: 2\n  - type: k\n    port: other\n    at_ms: 2\nassert:\n  - id: a\n    serial_contains: x\n    within_ms: 1\n",
        )
        .unwrap();
    }

    #[test]
    fn serial_count_parses_and_refuses_what_it_cannot_judge() {
        let f = CheckFile::parse(
            "timeout_ms: 4300\nassert:\n  - id: rate\n    serial_count: '^Pressure *= *-?\\d+ Pa'\n    count: { min: 3, max: 4 }\n    window_ms: [500, 4300]\n  - id: gap\n    serial_count: '^$'\n    count: { min: 1, max: 1 }\n    window_ms: [0, 4300]\n",
        )
        .unwrap();
        assert_eq!(
            f.checks[0].what,
            What::SerialCount {
                pattern: "^Pressure *= *-?\\d+ Pa".into(),
                bounds: Bounds {
                    min: Some(3.0),
                    max: Some(4.0)
                },
                window: Window(500, 4300),
            }
        );
        assert_eq!(f.checks[0].kind_name(), "serial_count");
        assert_eq!(f.needs(&f.checks[1]), [Kind::Serial].into());
        assert!(f.checks.iter().all(|c| f.board_grades(c)));
        assert!(!f.needs_sim());

        let bad = |body: &str| {
            CheckFile::parse(&format!("timeout_ms: 5000\nassert:\n  - id: a\n{body}")).unwrap_err()
        };
        assert!(
            bad("    serial_count: '(x'\n    count: {min: 1}\n    window_ms: [0, 1000]\n")
                .contains("serial_count is not a regex")
        );
        assert!(
            bad("    serial_count: x\n    window_ms: [0, 1000]\n")
                .contains("serial_count needs count")
        );
        assert!(
            bad("    serial_count: x\n    count: {min: 4, max: 3}\n    window_ms: [0, 1000]\n")
                .contains("min is above max")
        );
        assert!(
            bad("    serial_count: x\n    count: {min: -1}\n    window_ms: [0, 1000]\n")
                .contains("non-negative")
        );
        assert!(
            bad("    serial_count: x\n    count: {min: 1}\n    window_ms: [1000, 1000]\n")
                .contains("start < end")
        );
        assert!(
            bad("    serial_count: x\n    count: {min: 1}\n    window_ms: [2000, 1000]\n")
                .contains("start < end")
        );
        assert!(bad("    serial_count: x\n    count: {min: 1}\n").contains("needs window_ms"));
        assert!(
            bad("    serial_count: x\n    pin: p\n    count: {min: 1}\n    window_ms: [0, 1000]\n")
                .contains("serial_count takes no pin")
        );
        assert!(
            bad("    serial_number: '(\\d+)'\n    min: 1\n    count: {min: 1}\n    window_ms: [0, 1000]\n")
                .contains("count is for serial_count")
        );
        assert!(
            bad("    serial_count: x\n    serial_contains: y\n    count: {min: 1}\n    window_ms: [0, 1000]\n")
                .contains("exactly one of")
        );
    }
}
