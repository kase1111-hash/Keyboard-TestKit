//! Session report: what was tested, on which keyboard, and what was found
//!
//! A [`SessionReport`] is the record of a session: made for a warranty claim,
//! to compare two keyboards, or to ask somebody for help. The export key
//! writes it twice (see [`SessionReport::save`]): as JSON for programs, and
//! as plain text, which opens with a double click on every system and can be
//! pasted into a ticket or a mail as it is.
//!
//! ## Supported Formats
//!
//! | Format | Method | Description |
//! |--------|--------|-------------|
//! | JSON | [`SessionReport::export_json`] | Everything, as structured data |
//! | Text | [`SessionReport::export_text`] | Everything, to read and to paste |
//! | Markdown | [`SessionReport::export_markdown`] | The same as headings and tables |
//! | CSV | [`SessionReport::export_csv`] | The same as rows for a spreadsheet |
//!
//! Reports are passed on to strangers, so nothing in them says who made them:
//! no paths, no host name, and keyboards that carry their owner's name lose it
//! (see [`without_owner`]).
//!
//! ## Example
//!
//! ```no_run
//! use keyboard_testkit::ui::App;
//! use std::path::Path;
//!
//! let mut app = App::default();
//! // ... feed it key events, then:
//! app.refresh_findings();
//! let report = app.generate_report();
//! println!("{}", report.to_text());
//! report.export_json(Path::new("report.json"))?;
//! # Ok::<(), std::io::Error>(())
//! ```

use crate::keyboard::coverage::reading_order;
use crate::keyboard::{key_name, FormFactor, InputPath, KeyCode, KeyboardState, KeyboardUse};
use crate::tests::polling::rate_label;
use crate::tests::{
    AutoTest, AutoTestState, Finding, ResultStatus, StepKind, StepOutcome, TestResult,
    GOOD_ROLLOVER,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as FmtWrite;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;
use std::time::SystemTime;

/// Version of the JSON layout. Raise it when a field changes its meaning or
/// goes away; new fields are added without. Version 1 had no version field.
pub const SCHEMA_VERSION: u32 = 2;

/// The version of a report that does not say.
fn first_schema_version() -> u32 {
    1
}

/// Complete session report
///
/// The parts version 1 did not have default to empty, so its reports still
/// load.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionReport {
    /// Version of this layout (see [`SCHEMA_VERSION`])
    #[serde(default = "first_schema_version")]
    pub schema_version: u32,
    /// Report metadata
    pub metadata: ReportMetadata,
    /// Summary statistics
    pub summary: SessionSummary,
    /// The keyboard that was tested, as far as it is known
    #[serde(default)]
    pub keyboard: KeyboardInfo,
    /// How far the guided auto test got
    #[serde(default)]
    pub auto_test: AutoTestInfo,
    /// Which keys were tested, and how they did
    #[serde(default)]
    pub keys: KeyCoverage,
    /// What the diagnostic found, most severe first
    #[serde(default)]
    pub findings: Vec<FindingEntry>,
    /// Test results by category
    pub tests: TestResults,
}

/// Report metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportMetadata {
    /// Report generation timestamp (RFC 3339, UTC)
    pub generated_at: String,
    /// Application version
    pub version: String,
    /// Operating system the test ran on
    #[serde(default)]
    pub os: String,
    /// Session duration in seconds
    pub duration_secs: f64,
}

/// Session summary statistics
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    /// The outcome in a sentence: the issues, and what was checked for them
    #[serde(default)]
    pub result: String,
    /// Total keyboard events processed
    pub total_events: u64,
    /// Maximum simultaneous keys pressed; `None` (JSON `null`) when the input
    /// source cannot measure it (press-only terminal input guesses releases)
    #[serde(default)]
    pub max_rollover: Option<usize>,
    /// Estimated polling rate in Hz
    pub estimated_polling_rate_hz: Option<f64>,
    /// Number of issues detected
    pub issues_detected: u32,
}

/// The keyboard that was tested, and what was assumed about it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KeyboardInfo {
    /// Where the key events came from, which limits what can be measured
    pub input_source: String,
    /// The keyboards the key presses came from: the one under test first,
    /// then the most used. Empty when the input source does not say.
    pub devices: Vec<DeviceEntry>,
    /// Physical layout, e.g. "ISO (EU)"
    pub layout: String,
    /// How the layout is known, e.g. "guessed from the system language"
    pub layout_source: String,
    /// Size as in config.toml: "full", "60", "auto", ...
    pub size: String,
    /// The language of the legends that key names in this report follow
    pub key_names: String,
}

impl KeyboardInfo {
    /// Whether the key events came from a terminal, which passes on only part
    /// of what the keyboard sends.
    fn is_terminal(&self) -> bool {
        self.input_source.starts_with("terminal")
    }
}

/// A keyboard that key presses came from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceEntry {
    /// Product name, without its owner's (see [`without_owner`])
    pub name: String,
    /// "USB", "Bluetooth", ...
    pub connection: String,
    /// USB or Bluetooth ids, four hex digits as on the web and in `lsusb`
    pub vendor_id: Option<String>,
    pub product_id: Option<String>,
    /// Key presses since the tests were last reset
    pub presses: u64,
}

impl From<&KeyboardUse> for DeviceEntry {
    fn from(used: &KeyboardUse) -> Self {
        let id = |id: u16| (used.id.vendor != 0).then(|| format!("{id:04x}"));
        Self {
            name: without_owner(&used.id.name),
            connection: used.id.link.name().to_string(),
            vendor_id: id(used.id.vendor),
            product_id: id(used.id.product),
            presses: used.presses,
        }
    }
}

/// A keyboard's name without its owner's.
///
/// Bluetooth keyboards are often named after the user, by the system or by
/// hand: "Kim's Magic Keyboard", "Magic Keyboard von Kim".
pub fn without_owner(name: &str) -> String {
    // The last three are Japanese, Korean and Chinese
    let after = [
        "'s ",
        "\u{2019}s ",
        "s' ",
        "s\u{2019} ",
        "\u{306e}",
        "\u{c758} ",
        "\u{7684}",
    ]
    .iter()
    .find_map(|owned| name.split_once(owned).map(|(_, product)| product));
    let before = || {
        [
            " von ",
            " de ",
            " di ",
            " van ",
            " da ",
            " do ",
            " d'",
            " d\u{2019}",
        ]
        .iter()
        .find_map(|of| name.split_once(of).map(|(product, _)| product))
    };
    match after.or_else(before).map(str::trim) {
        Some("") => "keyboard".to_string(),
        Some(product) => product.to_string(),
        None => name.to_string(),
    }
}

/// How the guided auto test went.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AutoTestInfo {
    /// "not_run", "running", "complete" or "aborted"
    pub state: String,
    /// Every step of the run, in order; empty if it was not run
    pub steps: Vec<StepEntry>,
}

/// How one step of the auto test ended.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepEntry {
    pub step: String,
    /// "completed" (it ran to its end: what it found is in the findings),
    /// "timed_out", "skipped", "unsupported" (the input source cannot do
    /// it), "aborted", "in_progress" or "not_reached"
    pub outcome: String,
}

impl AutoTestInfo {
    pub fn new(auto_test: &AutoTest) -> Self {
        let state = match auto_test.state() {
            AutoTestState::Idle => "not_run",
            AutoTestState::Running => "running",
            AutoTestState::Complete => "complete",
            AutoTestState::Aborted => "aborted",
        };
        let outcome = |step: StepKind| match auto_test.outcomes().iter().find(|(s, _)| *s == step) {
            Some((_, StepOutcome::Passed)) => "completed",
            Some((_, StepOutcome::TimedOut)) => "timed_out",
            Some((_, StepOutcome::Skipped)) => "skipped",
            Some((_, StepOutcome::Unsupported)) => "unsupported",
            Some((_, StepOutcome::Aborted)) => "aborted",
            None if auto_test.current_step() == Some(step) => "in_progress",
            None => "not_reached",
        };
        let steps = match auto_test.state() {
            AutoTestState::Idle => Vec::new(),
            _ => [
                StepKind::Idle,
                StepKind::Sweep,
                StepKind::Hold,
                StepKind::Rollover,
                StepKind::RapidTap,
            ]
            .map(|step| StepEntry {
                step: step.title().to_string(),
                outcome: outcome(step).to_string(),
            })
            .to_vec(),
        };
        Self {
            state: state.to_string(),
            steps,
        }
    }

    /// Whether `step` ended with `outcome`.
    fn step_was(&self, step: StepKind, outcome: &str) -> bool {
        let mut steps = self.steps.iter();
        steps.any(|s| s.step == step.title() && s.outcome == outcome)
    }

    /// "Key sweep skipped, Rollover not reached" for the steps with one of
    /// `outcomes`; empty if there are none.
    fn steps_with(&self, outcomes: &[&str]) -> String {
        self.steps
            .iter()
            .filter(|s| outcomes.contains(&s.outcome.as_str()))
            .map(|s| format!("{} {}", s.step, outcome_in_words(&s.outcome)))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// A step's outcome in words.
fn outcome_in_words(outcome: &str) -> String {
    match outcome {
        "unsupported" => "not possible with this input".to_string(),
        "aborted" => "stopped".to_string(),
        other => other.replace('_', " "),
    }
}

/// A key, by its code and by what is printed on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEntry {
    /// Linux evdev code, which stands for the position on the keyboard
    pub code: u16,
    /// What is printed on the key (see [`KeyboardInfo::key_names`])
    pub name: String,
}

impl From<KeyCode> for KeyEntry {
    fn from(key: KeyCode) -> Self {
        Self {
            code: key.0,
            name: key_name(key).into_owned(),
        }
    }
}

/// `keys` in the order they are on the keyboard, each once.
fn key_entries(keys: impl IntoIterator<Item = KeyCode>) -> Vec<KeyEntry> {
    let mut keys: Vec<KeyCode> = keys.into_iter().collect();
    keys.sort_by_key(|k| reading_order(*k));
    keys.dedup();
    keys.into_iter().map(KeyEntry::from).collect()
}

fn names(keys: &[KeyEntry]) -> String {
    let names: Vec<&str> = keys.iter().map(|k| k.name.as_str()).collect();
    names.join(", ")
}

/// Which keys registered, and which did not or were not tried.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KeyCoverage {
    /// Whether the auto test's key sweep asked for every key. If not, the
    /// keys below are just those that were typed.
    pub swept: bool,
    /// The keys by block; every key the keyboard may have is in one list
    pub sections: Vec<SectionEntry>,
    /// Keys that registered but belong to no section (media and vendor keys)
    pub other: Vec<KeyEntry>,
    /// The press counts are approximate: without key releases taps are told
    /// from a held key's autorepeat by their timing
    pub presses_approximate: bool,
    /// Numbers for each key that registered
    pub per_key: Vec<KeyStats>,
}

/// The keys of one block of the keyboard.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SectionEntry {
    pub section: String,
    /// The keyboard has the section going by its size. Otherwise it was only
    /// asked for in case it does.
    pub expected: bool,
    /// Keys that sent at least one press
    pub registered: Vec<KeyEntry>,
    /// Keys that should have registered in the sweep but did not: those an
    /// issue names
    pub missing: Vec<KeyEntry>,
    /// Keys that did not register either, which is no sign of a fault: the
    /// keyboard may not have them, or the terminal may not pass them on
    pub unconfirmed: Vec<KeyEntry>,
    /// Keys nobody pressed as far as is known
    pub not_tested: Vec<KeyEntry>,
    /// Keys the input source never reports
    pub not_checkable: Vec<KeyEntry>,
}

/// Numbers for one key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyStats {
    pub code: u16,
    pub name: String,
    pub presses: u64,
    /// Longest time from a press to its release; `None` when the input source
    /// does not report releases, or none came yet
    pub longest_hold_ms: Option<u64>,
    /// Presses that registered twice; `None` when the input source cannot
    /// tell
    pub bounces: Option<u32>,
}

impl KeyCoverage {
    /// Sort the keys by what is known about them. What did not register is
    /// taken from `findings`, so that the report never contradicts them.
    /// `bounces` are the keys that bounced, if that can be measured. Keys
    /// typed on a keyboard that is not under test are left out.
    pub fn new(
        auto_test: &AutoTest,
        keyboard: &KeyboardState,
        input: &InputPath,
        findings: &[Finding],
        bounces: Option<&[(KeyCode, u32)]>,
    ) -> Self {
        let source = auto_test.input_source();
        let mut pressed: Vec<KeyCode> = auto_test
            .working_keys(keyboard, input)
            .into_iter()
            .collect();
        let unproven = auto_test.unproven_keys();
        pressed.sort_by_key(|k| reading_order(*k));
        let missing = AutoTest::failed_keys(findings);
        let unconfirmed: HashSet<KeyCode> = findings
            .iter()
            .filter(|f| !f.is_issue() && f.category == "Not registered")
            .flat_map(|f| f.keys.iter().copied())
            .collect();

        let sections: Vec<SectionEntry> = auto_test
            .key_plan()
            .iter()
            .map(|plan| {
                let mut entry = SectionEntry {
                    section: plan.section.name().to_string(),
                    expected: plan.expected,
                    ..SectionEntry::default()
                };
                for key in &plan.keys {
                    // (On a layout nobody knows, a press may have been taken
                    // for a key that the findings say cannot be checked)
                    let list = if missing.contains(key) {
                        &mut entry.missing
                    } else if !auto_test.can_report(*key) {
                        &mut entry.not_checkable
                    } else if pressed.contains(key)
                        || (auto_test.verified_keys().contains(key) && !unproven.contains(key))
                    {
                        &mut entry.registered
                    } else if unconfirmed.contains(key) {
                        &mut entry.unconfirmed
                    } else {
                        &mut entry.not_tested
                    };
                    list.push(KeyEntry::from(*key));
                }
                entry
            })
            .collect();

        let bounces: Option<HashMap<KeyCode, u32>> = bounces.map(|b| b.iter().copied().collect());
        let per_key = pressed
            .iter()
            .filter_map(|key| {
                let state = keyboard.get_key_state(*key)?;
                Some(KeyStats {
                    code: key.0,
                    name: key_name(*key).into_owned(),
                    presses: state.press_count,
                    longest_hold_ms: state
                        .max_press_duration
                        .filter(|_| source.has_release_events())
                        .map(|held| held.as_millis() as u64),
                    bounces: bounces
                        .as_ref()
                        .map(|b| b.get(key).copied().unwrap_or_default()),
                })
            })
            .collect();
        // The list of a pad's keys is that of its sweep: what else was pressed
        // are keys of the keyboard that the app is used with
        let steps = auto_test.outcomes().iter().map(|(step, _)| *step);
        let pad = auto_test.key_plan().is_empty()
            && steps
                .chain(auto_test.current_step())
                .any(|s| s == StepKind::Sweep);
        let in_a_section = |key: &KeyCode| {
            let mut plan = auto_test.key_plan().iter();
            plan.any(|s| s.keys.contains(key)) || (pad && !auto_test.arrived_in_sweep(*key))
        };
        Self {
            swept: auto_test.current_step() == Some(StepKind::Sweep)
                || auto_test.outcomes().iter().any(|(step, outcome)| {
                    *step == StepKind::Sweep && *outcome != StepOutcome::Unsupported
                }),
            sections,
            // (Hotkeys have no numbers, but the sweep heard them. A key of a
            // pad may send nothing but a shortcut)
            other: key_entries(
                pressed
                    .iter()
                    .chain(auto_test.verified_keys())
                    .chain(keyboard.all_keys().map(|(key, _)| key).filter(|_| pad))
                    .copied()
                    .filter(|k| !in_a_section(k) && !unproven.contains(k)),
            ),
            presses_approximate: !source.has_release_events(),
            per_key,
        }
    }

    /// How many keys registered.
    fn registered(&self) -> usize {
        self.sections
            .iter()
            .map(|s| s.registered.len())
            .sum::<usize>()
            + self.other.len()
    }
}

impl SectionEntry {
    /// How the section did, in words. `swept` is whether the user was asked
    /// to press every key, `terminal` whether the keys came through one.
    fn describe(&self, swept: bool, terminal: bool) -> String {
        let tried = self.registered.len() + self.missing.len() + self.unconfirmed.len();
        let checkable = tried + self.not_tested.len();
        if checkable == 0 {
            return "cannot be checked with this input".to_string();
        }
        if tried == 0 {
            return if self.expected {
                "not tested".to_string()
            } else {
                "not tested (if the keyboard has it)".to_string()
            };
        }
        if self.registered.is_empty() && self.missing.is_empty() && !terminal {
            return format!("none of its {checkable} keys registered (if the keyboard has it)");
        }
        // Without a sweep nearly every key is one nobody pressed: too many
        // for a sentence to name
        const NAMED: usize = 12;
        let mut parts = vec![format!(
            "{} of {checkable} keys registered",
            self.registered.len()
        )];
        for (what, keys) in [
            ("did not register", &self.missing),
            (
                if terminal {
                    "not seen, but the terminal may not pass them on"
                } else {
                    "not seen, but the keyboard may not have them"
                },
                &self.unconfirmed,
            ),
            ("not tested", &self.not_tested),
            ("cannot be checked with this input", &self.not_checkable),
        ] {
            if what == "not tested" && !swept && keys.len() > NAMED {
                parts.push(format!("{} not tested", keys.len()));
            } else if !keys.is_empty() {
                parts.push(format!("{what}: {}", names(keys)));
            }
        }
        parts.join("; ")
    }
}

/// One finding of the diagnostic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingEntry {
    /// "critical" (a fault), "warning" (worth a look) or "info" (no issue)
    pub severity: String,
    /// What it is about, e.g. "Dead keys"
    pub category: String,
    pub title: String,
    pub detail: String,
    /// What to do about it
    pub advice: String,
    /// The keys it is about, if it is about particular keys
    pub keys: Vec<KeyEntry>,
}

impl FindingEntry {
    /// `device_names` are the names of keyboards that the finding may mention.
    pub fn new(finding: &Finding, device_names: &[&str]) -> Self {
        // The longest first: one name may contain another
        let mut names: Vec<&str> = device_names.to_vec();
        names.sort_by_key(|name| std::cmp::Reverse(name.len()));
        let text = |text: &str| {
            names
                .iter()
                .filter(|name| !name.is_empty())
                .fold(text.to_string(), |text, name| {
                    text.replace(name, &without_owner(name))
                })
        };
        Self {
            severity: finding.severity.label().to_string(),
            category: finding.category.to_string(),
            title: text(&finding.title),
            detail: text(&finding.detail),
            advice: text(&finding.advice),
            keys: key_entries(finding.keys.iter().copied()),
        }
    }

    /// Whether this finding counts as an issue (warning or critical).
    pub fn is_issue(&self) -> bool {
        self.severity != "info"
    }

    /// The status of a result row that stands for the finding.
    fn status(&self) -> &'static str {
        match self.severity.as_str() {
            "critical" => "error",
            "warning" => "warning",
            _ => "info",
        }
    }
}

/// All test results
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestResults {
    pub polling: Vec<ResultEntry>,
    pub hold_release: Vec<ResultEntry>,
    pub stickiness: Vec<ResultEntry>,
    pub rollover: Vec<ResultEntry>,
    pub event_timing: Vec<ResultEntry>,
    pub shortcuts: Vec<ResultEntry>,
    pub virtual_detect: Vec<ResultEntry>,
    pub oem_keys: Vec<ResultEntry>,
    /// The findings in short, a row each (see [`SessionReport::findings`])
    #[serde(default)]
    pub diagnostics: Vec<ResultEntry>,
}

/// Single result entry
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultEntry {
    pub label: String,
    pub value: String,
    pub status: String,
}

impl ResultEntry {
    fn new(label: impl Into<String>, value: impl Into<String>, status: &str) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            status: status.to_string(),
        }
    }
}

impl From<&TestResult> for ResultEntry {
    fn from(result: &TestResult) -> Self {
        let status = match result.status {
            ResultStatus::Ok => "ok",
            ResultStatus::Warning => "warning",
            ResultStatus::Error => "error",
            ResultStatus::Info => "info",
        };
        Self::new(&result.label, &result.value, status)
    }
}

/// What a view measured: its rows without the headings, explanations and
/// blank lines that only make sense on the screen. Indented rows belong to
/// the row or heading above them, whose name they get.
pub fn measured_rows(view: &[TestResult]) -> Vec<ResultEntry> {
    let mut rows = Vec::new();
    let mut parent = String::new();
    let mut in_help = false;
    for row in view {
        let label = row.label.trim();
        if label.starts_with("---") || label.starts_with("===") {
            parent = label.trim_matches(['-', '=', ' ']).to_string();
            in_help = row.hint;
            continue;
        }
        if label.is_empty() && row.value.trim().is_empty() {
            in_help = false;
            continue;
        }
        if in_help || row.hint {
            continue;
        }
        let mut entry = ResultEntry::from(row);
        entry.value = entry.value.trim().to_string();
        if label.is_empty() {
            entry.label = parent.clone();
        } else if row.label.starts_with(' ') && !parent.is_empty() {
            entry.label = format!("{parent}: {label}");
        } else {
            parent = label.to_string();
        }
        rows.push(entry);
    }
    rows
}

/// Input to `SessionReport::new` — bundles all test results to avoid long arg lists
pub struct ReportInput {
    pub start_time: Instant,
    pub total_events: u64,
    /// Peak keys held at once, modifiers not counted (as the rollover
    /// rating counts them); `None` when releases are guessed (press-only
    /// terminal input) and the peak is not a measurement
    pub max_rollover: Option<usize>,
    /// Polling rate inferred from timestamp quantization, if available
    pub polling_rate_hz: Option<f64>,
    pub keyboard: KeyboardInfo,
    pub auto_test: AutoTestInfo,
    pub keys: KeyCoverage,
    /// Findings from the automatic diagnostic
    pub findings: Vec<FindingEntry>,
    /// The rows of each view (see [`measured_rows`])
    pub polling: Vec<TestResult>,
    pub hold_release: Vec<TestResult>,
    pub stickiness: Vec<TestResult>,
    pub rollover: Vec<TestResult>,
    pub event_timing: Vec<TestResult>,
    pub shortcuts: Vec<TestResult>,
    pub virtual_detect: Vec<TestResult>,
    pub oem_keys: Vec<TestResult>,
}

/// Seconds since 1970, by the system's clock.
fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// A Unix time as year, month, day, hour, minute and second in UTC.
fn utc(secs: u64) -> [u64; 6] {
    // Days since 1 March of year 0 (years then end with the leap day), in
    // the 400-year cycles of the calendar
    let days = secs / 86_400 + 719_468;
    let (cycle, day_of_cycle) = (days / 146_097, days % 146_097);
    let year_of_cycle = (day_of_cycle - day_of_cycle / 1_460 + day_of_cycle / 36_524
        - day_of_cycle / 146_096)
        / 365;
    let day_of_year =
        day_of_cycle - (365 * year_of_cycle + year_of_cycle / 4 - year_of_cycle / 100);
    // Months since March; five of them have 153 days
    let march_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_month + 2) / 5 + 1;
    let (month, next_year) = if march_month < 10 {
        (march_month + 3, 0)
    } else {
        (march_month - 9, 1)
    };
    let year = cycle * 400 + year_of_cycle + next_year;
    let time = secs % 86_400;
    [year, month, day, time / 3600, time / 60 % 60, time % 60]
}

/// A Unix time as an RFC 3339 timestamp.
fn rfc3339(secs: u64) -> String {
    let [year, month, day, h, m, s] = utc(secs);
    format!("{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}Z")
}

/// Name for the JSON file of a report made now. Names sort by time.
pub fn new_file_name() -> String {
    let [year, month, day, h, m, s] = utc(now_secs());
    format!("keyboard_report_{year:04}-{month:02}-{day:02}_{h:02}{m:02}{s:02}Z.json")
}

/// The outcome in a sentence. It never says "no issues" without saying what
/// that covers.
fn result_text(issues: u32, total_events: u64, auto_test: &AutoTestInfo, keys: usize) -> String {
    let found = match issues {
        0 => "No issues found".to_string(),
        1 => "1 issue found".to_string(),
        n => format!("{n} issues found"),
    };
    let plural = if keys == 1 { "" } else { "s" };
    let missed = auto_test.steps_with(&["skipped", "unsupported", "not_reached", "in_progress"]);
    let missed = if missed.is_empty() {
        String::new()
    } else {
        format!(". Not covered: {missed}")
    };
    match auto_test.state.as_str() {
        "not_run" if total_events == 0 && issues == 0 => {
            "Nothing was tested: no key press was received".to_string()
        }
        "not_run" => format!(
            "{found} in the {keys} key{plural} pressed, but the auto test was not run: nothing is \
             known about the other keys"
        ),
        "complete" if keys == 0 => {
            format!("{found}, but no key was tested{missed}")
        }
        "complete" if auto_test.step_was(StepKind::Sweep, "unsupported") => {
            format!("{found}, but the keys could not be checked{missed}")
        }
        "complete" if auto_test.steps.iter().any(|s| s.outcome == "skipped") => format!(
            "{found}, but the auto test is not complete: {keys} key{plural} registered{missed}"
        ),
        "complete" => {
            format!("{found}: auto test complete, {keys} key{plural} registered{missed}")
        }
        _ => format!(
            "{found} before the auto test was stopped: {keys} key{plural} registered{missed}"
        ),
    }
}

impl SessionReport {
    /// Create a new session report from all 8 test results
    pub fn new(input: ReportInput) -> Self {
        let duration_secs = input.start_time.elapsed().as_secs_f64();
        let issues = input.findings.iter().filter(|f| f.is_issue()).count() as u32;

        Self {
            schema_version: SCHEMA_VERSION,
            metadata: ReportMetadata {
                generated_at: rfc3339(now_secs()),
                version: env!("CARGO_PKG_VERSION").to_string(),
                os: std::env::consts::OS.to_string(),
                duration_secs,
            },
            summary: SessionSummary {
                result: result_text(
                    issues,
                    input.total_events,
                    &input.auto_test,
                    input.keys.registered(),
                ),
                total_events: input.total_events,
                max_rollover: input.max_rollover,
                estimated_polling_rate_hz: input.polling_rate_hz,
                issues_detected: issues,
            },
            keyboard: input.keyboard,
            auto_test: input.auto_test,
            keys: input.keys,
            tests: TestResults {
                polling: measured_rows(&input.polling),
                hold_release: measured_rows(&input.hold_release),
                stickiness: measured_rows(&input.stickiness),
                rollover: measured_rows(&input.rollover),
                event_timing: measured_rows(&input.event_timing),
                shortcuts: measured_rows(&input.shortcuts),
                virtual_detect: measured_rows(&input.virtual_detect),
                oem_keys: measured_rows(&input.oem_keys),
                diagnostics: input
                    .findings
                    .iter()
                    .map(|f| ResultEntry::new(&f.category, &f.title, f.status()))
                    .collect(),
            },
            findings: input.findings,
        }
    }

    /// Write the report as `json_path` and, for people, as text next to it.
    /// Returns the path of the text file.
    ///
    /// Existing files are left alone: under sudo, writing through a link
    /// somebody put there would overwrite any file of the system. The files
    /// belong to the user who ran sudo.
    pub fn save(&self, json_path: &Path) -> std::io::Result<PathBuf> {
        let text_path = json_path.with_extension("txt");
        let json = self.to_json()?;
        for (path, content) in [(json_path, json), (&text_path, self.to_text())] {
            File::create_new(path)
                .and_then(|mut file| file.write_all(content.as_bytes()))
                .map_err(|e| {
                    std::io::Error::new(e.kind(), format!("cannot write {}: {e}", path.display()))
                })?;
            crate::config::give_to_invoking_user(path);
        }
        Ok(text_path)
    }

    /// Export report to JSON file
    pub fn export_json(&self, path: &Path) -> std::io::Result<()> {
        std::fs::write(path, self.to_json()?)
    }

    /// Export report to JSON string
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    // ========================================================================
    // What the readable formats show
    // ========================================================================

    /// The summary's rollover for the human-readable formats: once a few keys
    /// were held, the rating as the section on rollover has it.
    fn max_rollover_text(&self) -> String {
        let rollover = StepKind::Rollover.title();
        let tried = self
            .auto_test
            .steps
            .iter()
            .any(|s| s.step == rollover && matches!(&*s.outcome, "completed" | "timed_out"));
        match self.summary.max_rollover {
            // Typing holds a key or two at once: that is no limit of the
            // keyboard, unless the user was asked for more
            Some(n @ 0..=2) if !tried => format!("not tested (at most {n} held at once)"),
            Some(0) => "no key registered".to_string(),
            Some(n) => {
                let mut rows = self.tests.rollover.iter();
                match rows.find(|r| r.label == "Max Rollover") {
                    Some(row) if n > 2 => row.value.clone(),
                    _ if n > GOOD_ROLLOVER => "NKRO".to_string(),
                    _ => format!("{n}KRO"),
                }
            }
            None => "n/a (terminal input)".to_string(),
        }
    }

    /// Which keyboard was tested, and how it was read.
    fn keyboard_rows(&self) -> Vec<ResultEntry> {
        let info = |label: &str, value: String| ResultEntry::new(label, value, "info");
        let keyboard = &self.keyboard;
        let mut rows: Vec<ResultEntry> = keyboard
            .devices
            .iter()
            .map(|d| {
                let id = match (&d.vendor_id, &d.product_id) {
                    (Some(vendor), Some(product)) => format!(", {vendor}:{product}"),
                    _ => String::new(),
                };
                info(
                    "Keyboard",
                    format!(
                        "{} ({}{id}), {} key press(es)",
                        d.name, d.connection, d.presses
                    ),
                )
            })
            .collect();
        if rows.is_empty() {
            let why = if keyboard.is_terminal() {
                " (a terminal does not say which keyboard the keys came from)"
            } else {
                ""
            };
            rows.push(info("Keyboard", format!("not identified{why}")));
        }
        rows.push(info("Input", keyboard.input_source.clone()));
        rows.push(info(
            "Layout",
            format!("{}, {}", keyboard.layout, keyboard.layout_source),
        ));
        let size = FormFactor::from_id(&keyboard.size).unwrap_or_default();
        rows.push(info("Size", size.name().to_string()));
        rows.push(info(
            "Key names",
            format!("{} (what is printed on the keys)", keyboard.key_names),
        ));
        rows
    }

    /// How each step of the auto test went.
    fn auto_test_rows(&self) -> Vec<ResultEntry> {
        let steps = self.auto_test.steps.iter();
        let state = match self.auto_test.state.as_str() {
            "not_run" => "not run".to_string(),
            "aborted" => "stopped before the end".to_string(),
            "complete" => match steps.filter(|s| s.outcome == "skipped").count() {
                0 => "complete".to_string(),
                n => format!("over, {n} step(s) skipped"),
            },
            state => state.to_string(),
        };
        let mut rows = vec![ResultEntry::new("Auto test", state, "info")];
        rows.extend(
            self.auto_test
                .steps
                .iter()
                .map(|s| ResultEntry::new(&s.step, outcome_in_words(&s.outcome), "info")),
        );
        rows
    }

    /// Which keys were tested, by section.
    fn coverage_rows(&self) -> Vec<ResultEntry> {
        let terminal = self.keyboard.is_terminal();
        let mut rows: Vec<ResultEntry> = self
            .keys
            .sections
            .iter()
            .map(|s| {
                let status = if !s.missing.is_empty() {
                    "warning"
                } else if s.registered.is_empty() || !s.not_tested.is_empty() {
                    "info"
                } else {
                    "ok"
                };
                ResultEntry::new(&s.section, s.describe(self.keys.swept, terminal), status)
            })
            .collect();
        if !self.keys.other.is_empty() {
            // Where any key may be missing they are all there is to list
            let pad = self.keyboard.size == FormFactor::Pad.id();
            rows.push(ResultEntry::new(
                if pad { "Keys" } else { "Other keys" },
                format!("registered: {}", names(&self.keys.other)),
                "info",
            ));
        }
        rows
    }

    /// The numbers of each key that registered.
    fn per_key_rows(&self) -> Vec<ResultEntry> {
        let approximate = if self.keys.presses_approximate {
            " (approximate)"
        } else {
            ""
        };
        self.keys
            .per_key
            .iter()
            .map(|k| {
                let mut value = format!("code {}, {} press(es){approximate}", k.code, k.presses);
                if let Some(held) = k.longest_hold_ms {
                    write!(value, ", longest hold {held} ms").unwrap();
                }
                if let Some(bounces) = k.bounces.filter(|b| *b > 0) {
                    write!(value, ", {bounces} bounce(s)").unwrap();
                }
                ResultEntry::new(&k.name, value, "info")
            })
            .collect()
    }

    /// Every part of the report but the metadata, the summary and the
    /// findings, under its title.
    fn sections(&self) -> Vec<(&'static str, Vec<ResultEntry>)> {
        let mut sections = self.outline();
        sections.extend([
            ("Polling Rate", self.tests.polling.clone()),
            ("Hold/Release", self.tests.hold_release.clone()),
            ("Stickiness", self.tests.stickiness.clone()),
            ("Rollover", self.tests.rollover.clone()),
            ("Event Timing", self.tests.event_timing.clone()),
            ("Shortcuts", self.tests.shortcuts.clone()),
            ("Virtual Detect", self.tests.virtual_detect.clone()),
            ("OEM Keys", self.tests.oem_keys.clone()),
            ("Key Statistics", self.per_key_rows()),
        ]);
        sections.retain(|(_, rows)| !rows.is_empty());
        sections
    }

    /// What was tested: the parts to read before any result.
    fn outline(&self) -> Vec<(&'static str, Vec<ResultEntry>)> {
        vec![
            ("Keyboard", self.keyboard_rows()),
            ("Auto Test", self.auto_test_rows()),
            ("Key Coverage", self.coverage_rows()),
        ]
    }

    /// What was tested and what is wrong, for the shell when the session
    /// ends: the issues with their advice, but none of the measurements.
    pub fn outcome_text(&self) -> String {
        let mut text = format!("{}.\n\n", self.summary.result);
        for (_, rows) in self.outline() {
            for row in rows {
                writeln!(text, "  {}: {}", row.label, row.value).unwrap();
            }
        }
        for finding in &self.findings {
            // Why some checks are missing from the list, and how to get them
            if finding.is_issue() || finding.category == "Limited capture" {
                text.push('\n');
                Self::write_finding(&mut text, finding);
            }
        }
        text
    }

    /// A finding as indented lines of text.
    fn write_finding(text: &mut String, finding: &FindingEntry) {
        writeln!(
            text,
            "  [{}] {}: {}",
            finding.severity, finding.category, finding.title
        )
        .unwrap();
        if !finding.detail.is_empty() {
            writeln!(text, "      {}", finding.detail).unwrap();
        }
        if !finding.advice.is_empty() {
            writeln!(text, "      What to do: {}", finding.advice).unwrap();
        }
    }

    // ========================================================================
    // CSV Export
    // ========================================================================

    /// Export report to CSV file
    ///
    /// Creates a CSV with columns: Category, Label, Value, Status
    pub fn export_csv(&self, path: &Path) -> std::io::Result<()> {
        std::fs::write(path, self.to_csv())
    }

    /// Export report to CSV string
    pub fn to_csv(&self) -> String {
        let info = |label: &str, value: String| ResultEntry::new(label, value, "info");
        let mut report = vec![
            info("Generated", self.metadata.generated_at.clone()),
            info("Version", self.metadata.version.clone()),
            info("System", self.metadata.os.clone()),
            info("Result", self.summary.result.clone()),
            info("Issues Detected", self.summary.issues_detected.to_string()),
            info("Total Events", self.summary.total_events.to_string()),
            info("Max Rollover", self.max_rollover_text()),
        ];
        if let Some(hz) = self.summary.estimated_polling_rate_hz {
            report.push(info("Polling Rate", rate_label(hz)));
        }
        report.retain(|row| !row.value.is_empty());
        let mut diagnostics = Vec::new();
        for finding in &self.findings {
            let row = |part: &str, text: &str| {
                ResultEntry::new(
                    format!("{}{part}", finding.category),
                    text,
                    finding.status(),
                )
            };
            diagnostics.push(row("", &finding.title));
            if !finding.detail.is_empty() {
                diagnostics.push(row(": details", &finding.detail));
            }
            if !finding.advice.is_empty() {
                diagnostics.push(row(": what to do", &finding.advice));
            }
        }

        let mut csv = "Category,Label,Value,Status\n".to_string();
        let mut sections = vec![("Report", report), ("Diagnostics", diagnostics)];
        sections.extend(self.sections());
        for (title, rows) in sections {
            // The category's name in this format since version 1
            let title = if title == "Polling Rate" {
                "Polling"
            } else {
                title
            };
            for row in rows {
                writeln!(
                    csv,
                    "{title},{},{},{}",
                    Self::csv_escape(&row.label),
                    Self::csv_escape(&row.value),
                    row.status
                )
                .unwrap();
            }
        }
        csv
    }

    /// Escape a value for CSV format (RFC 4180)
    fn csv_escape(value: &str) -> String {
        if value.contains([',', '"', '\n', '\r']) {
            format!("\"{}\"", value.replace('"', "\"\""))
        } else {
            value.to_string()
        }
    }

    // ========================================================================
    // Markdown Export
    // ========================================================================

    /// Export report to Markdown file
    pub fn export_markdown(&self, path: &Path) -> std::io::Result<()> {
        std::fs::write(path, self.to_markdown())
    }

    /// Export report to Markdown string
    pub fn to_markdown(&self) -> String {
        let mut md = String::new();

        // Title
        writeln!(md, "# Keyboard TestKit Report\n").unwrap();

        // Metadata
        writeln!(md, "## Session Information\n").unwrap();
        writeln!(md, "| Property | Value |").unwrap();
        writeln!(md, "|----------|-------|").unwrap();
        writeln!(md, "| Generated | {} |", self.metadata.generated_at).unwrap();
        writeln!(md, "| Version | {} |", self.metadata.version).unwrap();
        if !self.metadata.os.is_empty() {
            writeln!(md, "| System | {} |", self.metadata.os).unwrap();
        }
        writeln!(md, "| Duration | {:.1}s |", self.metadata.duration_secs).unwrap();
        writeln!(md).unwrap();

        // Summary
        writeln!(md, "## Summary\n").unwrap();
        if !self.summary.result.is_empty() {
            writeln!(md, "**{}.**\n", self.summary.result).unwrap();
        }
        writeln!(md, "| Metric | Value |").unwrap();
        writeln!(md, "|--------|-------|").unwrap();
        writeln!(md, "| Total Events | {} |", self.summary.total_events).unwrap();
        writeln!(md, "| Max Rollover | {} |", self.max_rollover_text()).unwrap();
        if let Some(hz) = self.summary.estimated_polling_rate_hz {
            writeln!(md, "| Polling Rate | {} |", rate_label(hz)).unwrap();
        }
        writeln!(md, "| Issues Detected | {} |", self.summary.issues_detected).unwrap();
        writeln!(md).unwrap();

        // Findings, with what to do about them
        if !self.findings.is_empty() {
            writeln!(md, "## Diagnostics\n").unwrap();
            for f in &self.findings {
                writeln!(
                    md,
                    "- {} **{}** ({}): {}",
                    status_emoji(f.status()),
                    f.category,
                    f.severity,
                    f.title
                )
                .unwrap();
                if !f.detail.is_empty() {
                    writeln!(md, "  - {}", f.detail).unwrap();
                }
                if !f.advice.is_empty() {
                    writeln!(md, "  - What to do: {}", f.advice).unwrap();
                }
            }
            writeln!(md).unwrap();
        }

        for (title, rows) in self.sections() {
            Self::write_markdown_section(&mut md, title, &rows);
        }

        md
    }

    fn write_markdown_section(md: &mut String, title: &str, results: &[ResultEntry]) {
        writeln!(md, "## {}\n", title).unwrap();
        writeln!(md, "| Metric | Value | Status |").unwrap();
        writeln!(md, "|--------|-------|--------|").unwrap();

        // A bar in a value (it is a key name on some layouts) ends the cell
        let cell = |text: &str| text.replace('|', "\\|");
        for entry in results {
            writeln!(
                md,
                "| {} | {} | {} |",
                cell(&entry.label),
                cell(&entry.value),
                status_emoji(&entry.status)
            )
            .unwrap();
        }
        writeln!(md).unwrap();
    }

    // ========================================================================
    // Plain Text Export
    // ========================================================================

    /// Export report to plain text file
    pub fn export_text(&self, path: &Path) -> std::io::Result<()> {
        std::fs::write(path, self.to_text())
    }

    /// Export report to plain text string
    ///
    /// Nothing is lined up in columns, which a proportional font (a mail, a
    /// web form) would push out of line.
    pub fn to_text(&self) -> String {
        let mut text = String::new();

        // Header
        writeln!(text, "KEYBOARD TESTKIT REPORT").unwrap();
        writeln!(text, "=======================\n").unwrap();

        // Metadata
        writeln!(text, "Generated: {}", self.metadata.generated_at).unwrap();
        writeln!(text, "Version:   {}", self.metadata.version).unwrap();
        if !self.metadata.os.is_empty() {
            writeln!(text, "System:    {}", self.metadata.os).unwrap();
        }
        writeln!(
            text,
            "Duration:  {:.1} seconds\n",
            self.metadata.duration_secs
        )
        .unwrap();

        // Summary
        writeln!(text, "SUMMARY").unwrap();
        writeln!(text, "-------").unwrap();
        if !self.summary.result.is_empty() {
            writeln!(text, "{}.\n", self.summary.result).unwrap();
        }
        writeln!(text, "Total Events:    {}", self.summary.total_events).unwrap();
        writeln!(text, "Max Rollover:    {}", self.max_rollover_text()).unwrap();
        if let Some(hz) = self.summary.estimated_polling_rate_hz {
            writeln!(text, "Polling Rate:    {}", rate_label(hz)).unwrap();
        }
        writeln!(text, "Issues Detected: {}\n", self.summary.issues_detected).unwrap();

        // Findings, with what to do about them
        if !self.findings.is_empty() {
            writeln!(text, "DIAGNOSTICS").unwrap();
            writeln!(text, "-----------\n").unwrap();
            for finding in &self.findings {
                Self::write_finding(&mut text, finding);
            }
            writeln!(text).unwrap();
        }

        for (title, rows) in self.sections() {
            Self::write_text_section(&mut text, title, &rows);
        }

        text
    }

    fn write_text_section(text: &mut String, title: &str, results: &[ResultEntry]) {
        writeln!(text, "{}", title.to_uppercase()).unwrap();
        writeln!(text, "{}\n", "-".repeat(title.len())).unwrap();

        for entry in results {
            let status = match entry.status.as_str() {
                "ok" => "[OK] ",
                "warning" => "[WARN] ",
                "error" => "[ERR] ",
                _ => "",
            };
            writeln!(text, "  {status}{}: {}", entry.label, entry.value).unwrap();
        }
        writeln!(text).unwrap();
    }
}

fn status_emoji(status: &str) -> &'static str {
    match status {
        "ok" => "✅",
        "warning" => "⚠️",
        "error" => "❌",
        _ => "ℹ️",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_report() -> SessionReport {
        let key = |code: u16| KeyEntry::from(KeyCode(code));
        SessionReport {
            schema_version: SCHEMA_VERSION,
            metadata: ReportMetadata {
                generated_at: "2024-01-15T12:00:00Z".to_string(),
                version: "0.1.0".to_string(),
                os: "linux".to_string(),
                duration_secs: 30.5,
            },
            keyboard: KeyboardInfo {
                input_source: "evdev (raw device)".to_string(),
                devices: Vec::new(),
                layout: "ANSI (US)".to_string(),
                layout_source: "assumed".to_string(),
                size: "auto".to_string(),
                key_names: "US".to_string(),
            },
            auto_test: AutoTestInfo {
                state: "complete".to_string(),
                steps: vec![StepEntry {
                    step: "Key sweep".to_string(),
                    outcome: "timed_out".to_string(),
                }],
            },
            keys: KeyCoverage {
                swept: true,
                sections: vec![SectionEntry {
                    section: "Main block".to_string(),
                    expected: true,
                    registered: vec![key(30), key(31)],
                    missing: vec![key(48)],
                    ..SectionEntry::default()
                }],
                ..KeyCoverage::default()
            },
            findings: vec![FindingEntry {
                severity: "critical".to_string(),
                category: "Dead keys".to_string(),
                title: "1 key(s) never registered".to_string(),
                detail: "Keys: B".to_string(),
                advice: "Clean the switch, or replace it.".to_string(),
                keys: vec![key(48)],
            }],
            summary: SessionSummary {
                result: "1 issue found".to_string(),
                total_events: 1500,
                max_rollover: Some(6),
                estimated_polling_rate_hz: Some(1000.0),
                issues_detected: 2,
            },
            tests: TestResults {
                polling: vec![
                    ResultEntry {
                        label: "Average Rate".to_string(),
                        value: "1000 Hz".to_string(),
                        status: "ok".to_string(),
                    },
                    ResultEntry {
                        label: "Jitter".to_string(),
                        value: "50 µs".to_string(),
                        status: "warning".to_string(),
                    },
                ],
                hold_release: vec![],
                stickiness: vec![],
                rollover: vec![ResultEntry {
                    label: "Max Rollover".to_string(),
                    value: "6KRO".to_string(),
                    status: "ok".to_string(),
                }],
                event_timing: vec![],
                shortcuts: vec![],
                virtual_detect: vec![],
                oem_keys: vec![],
                diagnostics: vec![ResultEntry {
                    label: "Summary".to_string(),
                    value: "No issues detected".to_string(),
                    status: "info".to_string(),
                }],
            },
        }
    }

    #[test]
    fn result_entry_from_test_result() {
        let test_result = TestResult::ok("Test Label", "Test Value");
        let entry = ResultEntry::from(&test_result);

        assert_eq!(entry.label, "Test Label");
        assert_eq!(entry.value, "Test Value");
        assert_eq!(entry.status, "ok");
    }

    #[test]
    fn result_entry_status_mapping() {
        let ok = ResultEntry::from(&TestResult::ok("", ""));
        let warn = ResultEntry::from(&TestResult::warning("", ""));
        let err = ResultEntry::from(&TestResult::error("", ""));
        let info = ResultEntry::from(&TestResult::info("", ""));

        assert_eq!(ok.status, "ok");
        assert_eq!(warn.status, "warning");
        assert_eq!(err.status, "error");
        assert_eq!(info.status, "info");
    }

    #[test]
    fn timestamps_are_calendar_dates() {
        for (secs, expected) in [
            (0, "1970-01-01T00:00:00Z"),
            (951_782_399, "2000-02-28T23:59:59Z"),
            (951_782_400, "2000-02-29T00:00:00Z"),
            (951_868_800, "2000-03-01T00:00:00Z"),
            (1_735_689_599, "2024-12-31T23:59:59Z"),
            (1_798_241_068, "2026-12-25T23:24:28Z"),
            (4_107_542_400, "2100-03-01T00:00:00Z"),
        ] {
            assert_eq!(rfc3339(secs), expected);
        }
    }

    #[test]
    fn a_numpad_is_not_listed_as_a_keyboard_with_dozens_of_keys_missing() {
        let keys = |codes: &[u16]| codes.iter().map(|k| KeyCode(*k).into()).collect();
        let main = SectionEntry {
            section: "Main block".into(),
            expected: true,
            unconfirmed: keys(&(2..40).collect::<Vec<_>>()),
            not_tested: keys(&[126]),
            ..SectionEntry::default()
        };
        assert_eq!(
            main.describe(true, false),
            "none of its 39 keys registered (if the keyboard has it)"
        );
    }

    #[test]
    fn a_keyboard_named_after_its_owner_loses_the_name() {
        for (name, expected) in [
            ("Kim's Magic Keyboard", "Magic Keyboard"),
            ("Kim Doe\u{2019}s Keyboard", "Keyboard"),
            ("James' Keyboard", "Keyboard"),
            ("Magic Keyboard von Kim", "Magic Keyboard"),
            ("Clavier de Kim", "Clavier"),
            ("Kim's ", "keyboard"),
            ("Keychron V3", "Keychron V3"),
            ("Das Keyboard 4", "Das Keyboard 4"),
            ("Logitech USB Receiver", "Logitech USB Receiver"),
        ] {
            assert_eq!(without_owner(name), expected, "{name}");
        }
        // Findings on a lost connection name the keyboard too
        let finding = Finding {
            severity: crate::tests::Severity::Warning,
            category: "Connection",
            title: String::new(),
            detail: "Kim's Magic Keyboard. Keys pressed while it was gone".into(),
            advice: String::new(),
            keys: Vec::new(),
        };
        let entry = FindingEntry::new(&finding, &["", "Kim's Magic Keyboard"]);
        assert_eq!(
            entry.detail,
            "Magic Keyboard. Keys pressed while it was gone"
        );
    }

    #[test]
    fn view_rows_keep_what_they_belong_to_and_lose_the_explanations() {
        let view = [
            TestResult::hint("--- What This Measures ---", ""),
            TestResult::info("Look for: 0 bounces,", "stable hold times"),
            TestResult::info("", ""),
            TestResult::info("Total Presses", "12"),
            TestResult::hint("Terminal timestamps", "are read times, too coarse;"),
            TestResult::error("Stuck Keys", "1 still down"),
            TestResult::error("  A", "down 3.2s"),
            TestResult::hint("  Not holding it?", "the switch is stuck"),
            TestResult::warning("--- Bouncy Keys ---", ""),
            TestResult::warning("  E", "2 bounces"),
            TestResult::info("--- Recent Shortcuts ---", ""),
            TestResult::info("  ", "Ctrl+C (Copy / Interrupt)"),
            TestResult::hint("--- Tips ---", ""),
            TestResult::hint("Press unknown keys to", "capture their scancodes"),
        ];
        let rows: Vec<String> = measured_rows(&view)
            .iter()
            .map(|r| format!("{} = {} [{}]", r.label, r.value, r.status))
            .collect();
        assert_eq!(
            rows,
            [
                "Total Presses = 12 [info]",
                "Stuck Keys = 1 still down [error]",
                "Stuck Keys: A = down 3.2s [error]",
                "Bouncy Keys: E = 2 bounces [warning]",
                "Recent Shortcuts = Ctrl+C (Copy / Interrupt) [info]",
            ]
        );
    }

    #[test]
    fn the_result_never_says_no_issues_without_what_it_covers() {
        let run = |state: &str, steps: &[(&str, &str)]| AutoTestInfo {
            state: state.to_string(),
            steps: steps
                .iter()
                .map(|(step, outcome)| StepEntry {
                    step: step.to_string(),
                    outcome: outcome.to_string(),
                })
                .collect(),
        };
        let not_run = run("not_run", &[]);
        assert_eq!(
            result_text(0, 0, &not_run, 0),
            "Nothing was tested: no key press was received"
        );
        // A keyboard that dropped off before any key was pressed
        assert!(result_text(1, 0, &not_run, 0).starts_with("1 issue found"));
        assert!(result_text(0, 8, &not_run, 4).contains("the auto test was not run"));
        assert_eq!(
            result_text(0, 200, &run("complete", &[("Key sweep", "completed")]), 87),
            "No issues found: auto test complete, 87 keys registered"
        );
        assert_eq!(
            result_text(
                2,
                200,
                &run(
                    "complete",
                    &[("Key sweep", "timed_out"), ("Rollover", "unsupported")]
                ),
                60
            ),
            "2 issues found: auto test complete, 60 keys registered. Not covered: Rollover not \
             possible with this input"
        );
        assert!(
            result_text(0, 0, &run("complete", &[("Key sweep", "skipped")]), 0)
                .contains("but no key was tested")
        );
        let skipped = run(
            "complete",
            &[("Key sweep", "completed"), ("Rollover", "skipped")],
        );
        assert_eq!(
            result_text(0, 90, &skipped, 45),
            "No issues found, but the auto test is not complete: 45 keys registered. Not covered: \
             Rollover skipped"
        );
        assert_eq!(
            result_text(
                0,
                20,
                &run(
                    "aborted",
                    &[("Key sweep", "aborted"), ("Rapid tap", "not_reached")]
                ),
                9
            ),
            "No issues found before the auto test was stopped: 9 keys registered. Not covered: \
             Rapid tap not reached"
        );
    }

    #[test]
    fn section_coverage_names_the_keys() {
        let keys = |codes: &[u16]| -> Vec<KeyEntry> {
            codes.iter().map(|c| KeyEntry::from(KeyCode(*c))).collect()
        };
        let numpad = SectionEntry {
            section: "Numpad".into(),
            not_tested: keys(&[71, 72]),
            ..SectionEntry::default()
        };
        assert_eq!(
            numpad.describe(true, false),
            "not tested (if the keyboard has it)"
        );
        let main = SectionEntry {
            section: "Main block".into(),
            expected: true,
            registered: keys(&[30, 31, 32]),
            missing: keys(&[48]),
            not_tested: keys(&[49]),
            not_checkable: keys(&[42]),
            ..SectionEntry::default()
        };
        assert_eq!(
            main.describe(true, false),
            "3 of 5 keys registered; did not register: B; not tested: N; cannot be checked with \
             this input: LeftShift"
        );
        // Why a key that was not seen is no issue depends on the input
        let unconfirmed = SectionEntry {
            registered: keys(&[30]),
            unconfirmed: keys(&[126]),
            ..SectionEntry::default()
        };
        assert_eq!(
            unconfirmed.describe(true, false),
            "1 of 2 keys registered; not seen, but the keyboard may not have them: RightMeta"
        );
        assert!(unconfirmed.describe(true, true).contains("the terminal"));
        // A key typed: naming the other forty tells nobody anything
        let typed = SectionEntry {
            registered: keys(&[30]),
            not_tested: keys(&(2..40).collect::<Vec<_>>()),
            ..SectionEntry::default()
        };
        assert_eq!(
            typed.describe(false, false),
            "1 of 39 keys registered; 38 not tested"
        );
    }

    #[test]
    fn every_readable_format_says_what_was_tested_and_what_to_do() {
        let report = create_test_report();
        for text in [report.to_text(), report.to_markdown(), report.to_csv()] {
            for expected in [
                "1 issue found",
                "ANSI (US), assumed",
                "Key sweep",
                "timed out",
                "2 of 3 keys registered; did not register: B",
                "Clean the switch, or replace it.",
            ] {
                assert!(text.contains(expected), "no '{expected}' in:\n{text}");
            }
        }
    }

    #[test]
    fn a_report_of_the_first_version_still_loads() {
        let old = r#"{
            "metadata": { "generated_at": "1789766772Z", "version": "0.1.0", "duration_secs": 1.0 },
            "summary": { "total_events": 2, "estimated_polling_rate_hz": null, "issues_detected": 0 },
            "tests": { "polling": [], "hold_release": [], "stickiness": [], "rollover": [],
                       "event_timing": [], "shortcuts": [], "virtual_detect": [], "oem_keys": [] }
        }"#;
        let report: SessionReport = serde_json::from_str(old).unwrap();
        assert_eq!(report.schema_version, 1);
        assert!(report.findings.is_empty());
        // ... and what this version writes is read back whole
        let new = create_test_report();
        let back: SessionReport = serde_json::from_str(&new.to_json().unwrap()).unwrap();
        assert_eq!(back.schema_version, SCHEMA_VERSION);
        assert_eq!(back.findings, new.findings);
        assert_eq!(back.keys.sections[0].missing, new.keys.sections[0].missing);
    }

    // JSON tests

    #[test]
    fn to_json_produces_valid_json() {
        let report = create_test_report();
        let json = report.to_json().expect("Failed to serialize");

        assert!(json.contains("\"generated_at\""));
        assert!(json.contains("\"total_events\": 1500"));
        assert!(json.contains("\"max_rollover\": 6"));
        assert!(json.contains("\"Average Rate\""));
    }

    // CSV tests

    #[test]
    fn to_csv_has_header() {
        let report = create_test_report();
        let csv = report.to_csv();

        let first_line = csv.lines().next().unwrap();
        assert_eq!(first_line, "Category,Label,Value,Status");
    }

    #[test]
    fn to_csv_includes_all_results() {
        let report = create_test_report();
        let csv = report.to_csv();

        assert!(csv.contains("Polling,Average Rate,1000 Hz,ok"));
        assert!(csv.contains("Polling,Jitter,50 µs,warning"));
        assert!(csv.contains("Rollover,Max Rollover,6KRO,ok"));
    }

    #[test]
    fn csv_escape_handles_commas() {
        let escaped = SessionReport::csv_escape("value, with, commas");
        assert_eq!(escaped, "\"value, with, commas\"");
    }

    #[test]
    fn csv_escape_handles_quotes() {
        let escaped = SessionReport::csv_escape("value with \"quotes\"");
        assert_eq!(escaped, "\"value with \"\"quotes\"\"\"");
    }

    #[test]
    fn csv_escape_no_special_chars() {
        let escaped = SessionReport::csv_escape("normal value");
        assert_eq!(escaped, "normal value");
    }

    // Markdown tests

    #[test]
    fn to_markdown_has_title() {
        let report = create_test_report();
        let md = report.to_markdown();

        assert!(md.starts_with("# Keyboard TestKit Report"));
    }

    #[test]
    fn to_markdown_includes_metadata() {
        let report = create_test_report();
        let md = report.to_markdown();

        assert!(md.contains("## Session Information"));
        assert!(md.contains("2024-01-15T12:00:00Z"));
        assert!(md.contains("0.1.0"));
        assert!(md.contains("30.5s"));
    }

    #[test]
    fn to_markdown_includes_summary() {
        let report = create_test_report();
        let md = report.to_markdown();

        assert!(md.contains("## Summary"));
        assert!(md.contains("1500"));
        assert!(md.contains("6KRO"));
        assert!(md.contains("1000 Hz"));
    }

    #[test]
    fn a_bar_in_a_value_does_not_split_the_table() {
        let mut report = create_test_report();
        report.tests.polling[0].value = "a|b".to_string();
        assert!(report.to_markdown().contains("| Average Rate | a\\|b |"));
    }

    #[test]
    fn to_markdown_uses_status_emojis() {
        let report = create_test_report();
        let md = report.to_markdown();

        assert!(md.contains("✅")); // ok status
        assert!(md.contains("⚠️")); // warning status
    }

    // Plain text tests

    #[test]
    fn to_text_has_header() {
        let report = create_test_report();
        let text = report.to_text();

        assert!(text.starts_with("KEYBOARD TESTKIT REPORT"));
    }

    #[test]
    fn to_text_includes_summary() {
        let report = create_test_report();
        let text = report.to_text();

        assert!(text.contains("SUMMARY"));
        assert!(text.contains("Total Events:    1500"));
        assert!(text.contains("Max Rollover:    6KRO"));
    }

    #[test]
    fn unmeasured_rollover_is_not_reported_as_a_number() {
        let mut report = create_test_report();
        report.summary.max_rollover = None;
        let json = report.to_json().unwrap();
        assert!(json.contains("\"max_rollover\": null"), "{}", json);
        assert!(report
            .to_markdown()
            .contains("| Max Rollover | n/a (terminal input) |"));
        assert!(report
            .to_text()
            .contains("Max Rollover:    n/a (terminal input)"));
        // Reports exported by earlier versions (always a number) still load
        let old = json.replace("\"max_rollover\": null,", "\"max_rollover\": 6,");
        let parsed: SessionReport = serde_json::from_str(&old).unwrap();
        assert_eq!(parsed.summary.max_rollover, Some(6));
        let missing = json.replace("\"max_rollover\": null,", "");
        let parsed: SessionReport = serde_json::from_str(&missing).unwrap();
        assert_eq!(parsed.summary.max_rollover, None);
    }

    #[test]
    fn typing_is_not_reported_as_the_limit_of_the_keyboard() {
        let mut report = create_test_report();
        report.summary.max_rollover = Some(1);
        for text in [report.to_text(), report.to_markdown()] {
            assert!(
                text.contains("not tested (at most 1 held at once)"),
                "{text}"
            );
            assert!(!text.contains("1KRO"), "{text}");
        }
        // Asked to hold more, two is what the keyboard managed
        report.summary.max_rollover = Some(2);
        report.auto_test.steps.push(StepEntry {
            step: "Rollover".to_string(),
            outcome: "timed_out".to_string(),
        });
        assert!(report.to_text().contains("Max Rollover:    2KRO"));
    }

    #[test]
    fn to_text_uses_status_tags() {
        let report = create_test_report();
        let text = report.to_text();

        assert!(text.contains("[OK]"));
        assert!(text.contains("[WARN]"));
    }

    #[test]
    fn to_text_includes_sections() {
        let report = create_test_report();
        let text = report.to_text();

        assert!(text.contains("POLLING RATE"));
        assert!(text.contains("ROLLOVER"));
    }

    #[test]
    fn export_json_to_invalid_path_returns_error() {
        let report = create_test_report();
        let result = report.export_json(Path::new("/nonexistent/dir/report.json"));
        assert!(result.is_err());
    }

    #[test]
    fn export_csv_to_invalid_path_returns_error() {
        let report = create_test_report();
        let result = report.export_csv(Path::new("/nonexistent/dir/report.csv"));
        assert!(result.is_err());
    }

    #[test]
    fn export_markdown_to_invalid_path_returns_error() {
        let report = create_test_report();
        let result = report.export_markdown(Path::new("/nonexistent/dir/report.md"));
        assert!(result.is_err());
    }

    #[test]
    fn export_text_to_invalid_path_returns_error() {
        let report = create_test_report();
        let result = report.export_text(Path::new("/nonexistent/dir/report.txt"));
        assert!(result.is_err());
    }

    #[test]
    fn owners_are_recognised_in_the_languages_systems_name_keyboards_in() {
        for (name, expected) in [
            ("\u{592a}\u{90ce}\u{306e}Magic Keyboard", "Magic Keyboard"),
            ("\u{c9c0}\u{bbfc}\u{c758} Magic Keyboard", "Magic Keyboard"),
            (
                "\u{5c0f}\u{660e}\u{7684}\u{5999}\u{63a7}\u{952e}\u{76d8}",
                "\u{5999}\u{63a7}\u{952e}\u{76d8}",
            ),
            ("Clavier d\u{2019}Anne", "Clavier"),
            ("Clavier d'Anne", "Clavier"),
            ("Teclado da Ana", "Teclado"),
            ("Teclado do Rui", "Teclado"),
            ("Magic Keyboard de Ana", "Magic Keyboard"),
            // No product loses a part of its name
            (
                "AT Translated Set 2 keyboard",
                "AT Translated Set 2 keyboard",
            ),
            ("Royal Kludge RK61", "Royal Kludge RK61"),
            ("Adafruit Macropad", "Adafruit Macropad"),
            ("Dell KB216 Wired Keyboard", "Dell KB216 Wired Keyboard"),
            ("Do\u{f3}sKeyboard", "Do\u{f3}sKeyboard"),
        ] {
            assert_eq!(without_owner(name), expected, "{name}");
        }
    }

    #[test]
    fn a_name_that_contains_another_loses_its_owner_too() {
        let finding = Finding {
            severity: crate::tests::Severity::Info,
            category: "Input path",
            title: String::new(),
            detail: "Read here: Keyboard von Kim, Keyboard von Kim Doe".into(),
            advice: String::new(),
            keys: Vec::new(),
        };
        for names in [
            ["Keyboard von Kim", "Keyboard von Kim Doe"],
            ["Keyboard von Kim Doe", "Keyboard von Kim"],
        ] {
            let entry = FindingEntry::new(&finding, &names);
            assert_eq!(entry.detail, "Read here: Keyboard, Keyboard");
        }
    }

    #[test]
    fn every_format_gives_the_polling_rate_as_the_views_do() {
        let mut report = create_test_report();
        report.summary.estimated_polling_rate_hz = Some(62.5);
        assert!(report.to_text().contains("Polling Rate:    62.5 Hz"));
        assert!(report.to_markdown().contains("| Polling Rate | 62.5 Hz |"));
        assert!(report.to_csv().contains("Report,Polling Rate,62.5 Hz,info"));
        report.summary.estimated_polling_rate_hz = Some(1000.0);
        assert!(report.to_csv().contains("Report,Polling Rate,1000 Hz,info"));
    }
}
