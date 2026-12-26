//! Automatic diagnostic test
//!
//! Drives a short guided sequence of steps and then analyses everything the
//! other tests collected to produce a ranked list of [`Finding`]s, so the user
//! does not have to visit every tab and interpret raw numbers.
//!
//! The steps are:
//!
//! 1. **Idle** – hands off the keyboard; any event is a phantom key press,
//!    and a key already held down when the run started shows up as stuck.
//! 2. **Sweep** – press every key once; keys that never register are
//!    reported as dead, keys that stay down as stuck. What counts as every
//!    key follows the keyboard (see [`crate::keyboard::coverage`]): the main
//!    block, and each other section (function row, navigation, arrows,
//!    numpad) the keyboard turns out to have. Sections nobody touched are
//!    listed as not tested. Only keys the input source can report are
//!    expected, and only evdev can call a key dead (a terminal may simply
//!    not pass it on).
//! 3. **Hold** – hold one key for about a second; verifies release reporting,
//!    and that the contact stays closed under the finger.
//! 4. **Rollover** – hold six keys that a keyboard with limited rollover
//!    cannot all register, then as many as possible; measures N-key rollover.
//!    The step waits for [`GOOD_ROLLOVER`] keys (or its timeout), and for a
//!    further attempt after them, so a first half-hearted attempt is not
//!    taken as the keyboard's limit.
//! 5. **Rapid tap** – tap one key quickly; switch chatter shows up as bounce
//!    in [`HoldReleaseTest`] (evdev only), and the taps' key events feed the
//!    polling-interval estimate from timestamp quantization.
//!
//! Steps 3 and 4 need real key-release events and are skipped automatically
//! when the input source cannot provide them (see [`InputSource`]).
//!
//! [`AutoTest::analyze`] can also be run at any time, without the guided
//! sequence, to get live findings from whatever has been typed so far.

use super::bounce::KeyBounces;
use super::{
    EventTimingTest, HoldReleaseTest, KeyboardTest, OemKeyTest, PollingRateTest, ResultStatus,
    RolloverTest, ShortcutTest, StickinessTest, TestResult, VirtualKeyboardTest,
};
use crate::keyboard::chord::{Chord, ChordDetector};
use crate::keyboard::coverage::{
    is_letter, key_plan, may_be_absent, reading_order, replaces_function_key, section_of,
    smaller_size, FormFactor, KeySection, SectionPlan, DELETE, INSERT, PAUSE, SCROLL_LOCK,
};
use crate::keyboard::layout::KeyboardLayout;
use crate::keyboard::{
    is_other_script, key_name, keymap, InputPath, KeyCode, KeyEvent, KeyEventType, KeyboardId,
    KeyboardState, KeyboardUse, LayoutTrust, Legend, Link, NoRawInput, TerminalKeys, TerminalKind,
};
use crate::tests::virtual_detect::DiagnosticResult;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

// ============================================================================
// Input source
// ============================================================================

/// Where key events come from, which determines what can be measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputSource {
    /// Linux evdev: raw scancodes, kernel timestamps, real releases.
    Evdev,
    /// Terminal that reports key releases (kitty keyboard protocol, Windows console).
    TerminalWithRelease,
    /// Terminal that only reports key presses; releases are synthesized.
    TerminalPressOnly,
}

impl InputSource {
    /// Whether key release events are real (not synthesized on a timer).
    pub fn has_release_events(&self) -> bool {
        !matches!(self, Self::TerminalPressOnly)
    }

    /// Whether timestamps are precise enough for polling-interval analysis.
    pub fn has_precise_timestamps(&self) -> bool {
        matches!(self, Self::Evdev)
    }

    /// Short human-readable name.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Evdev => "evdev (raw device)",
            Self::TerminalWithRelease => "terminal (press+release)",
            Self::TerminalPressOnly => "terminal (press only)",
        }
    }

    /// Whether this source can identify `key` at all, on the layout key names
    /// follow.
    ///
    /// Evdev sees every scancode. Terminals identify a key by what it types
    /// (see [`TerminalKeys`]), so keys that type nothing (modifiers, CapsLock)
    /// are only reported with the kitty keyboard protocol, and numpad keys
    /// are only told from the main block's there. On Windows,
    /// `TerminalWithRelease` is the console API, which drops Shift/Ctrl/Alt and
    /// gives CapsLock and the Windows key no character.
    pub fn can_report(&self, key: KeyCode) -> bool {
        match self {
            Self::Evdev => true,
            _ => self.terminal_keys().can_report(key),
        }
    }

    /// How the terminal names keys, before anything is typed. (With evdev it
    /// is only read for commands, in its normal mode.)
    pub fn terminal_keys(&self) -> TerminalKeys {
        let kind = match self {
            Self::TerminalWithRelease if cfg!(windows) => TerminalKind::Console,
            Self::TerminalWithRelease => TerminalKind::Kitty,
            Self::TerminalPressOnly | Self::Evdev => TerminalKind::PressOnly,
        };
        // Key names follow the US legend also where no layout is known
        let set = Some(Legend::active()).filter(|l| *l != Legend::us());
        TerminalKeys::new(kind, set.as_slice())
    }
}

// ============================================================================
// Findings
// ============================================================================

/// How serious a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Informational: nothing wrong, or a limitation of the test setup.
    Info,
    /// Something worth looking at.
    Warning,
    /// A defect that will affect normal use.
    Critical,
}

impl Severity {
    /// Map to the result status used for colouring in the UI.
    pub fn to_status(self) -> ResultStatus {
        match self {
            Self::Info => ResultStatus::Info,
            Self::Warning => ResultStatus::Warning,
            Self::Critical => ResultStatus::Error,
        }
    }

    /// Short label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }
}

/// A single issue (or notable observation) produced by the analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Severity of the finding
    pub severity: Severity,
    /// Short category, e.g. "Stuck key"
    pub category: &'static str,
    /// One-line summary
    pub title: String,
    /// Supporting detail (which keys, measured values)
    pub detail: String,
    /// What the user can do about it
    pub advice: String,
    /// The keys it is about, if it is about particular keys
    pub keys: Vec<KeyCode>,
}

impl Finding {
    fn new(
        severity: Severity,
        category: &'static str,
        title: impl Into<String>,
        detail: impl Into<String>,
        advice: impl Into<String>,
    ) -> Self {
        Self {
            severity,
            category,
            title: title.into(),
            detail: detail.into(),
            advice: advice.into(),
            keys: Vec::new(),
        }
    }

    /// Name the keys the finding is about.
    fn about(mut self, keys: impl IntoIterator<Item = KeyCode>) -> Self {
        self.keys = keys.into_iter().collect();
        self
    }

    /// Whether this finding counts as an issue (warning or critical).
    pub fn is_issue(&self) -> bool {
        self.severity >= Severity::Warning
    }

    /// Render as result rows for the results panel.
    pub fn to_results(&self) -> Vec<TestResult> {
        let status = self.severity.to_status();
        let mut rows = vec![TestResult::new(self.category, &self.title, status)];
        if !self.detail.is_empty() {
            rows.push(TestResult::info("", format!("  {}", self.detail)));
        }
        if !self.advice.is_empty() {
            rows.push(TestResult::info("", format!("  → {}", self.advice)));
        }
        rows
    }
}

// ============================================================================
// Steps
// ============================================================================

/// The individual steps of the guided sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Idle,
    Sweep,
    Hold,
    Rollover,
    RapidTap,
}

impl StepKind {
    /// Title shown in the UI.
    pub fn title(&self) -> &'static str {
        match self {
            Self::Idle => "Idle check",
            Self::Sweep => "Key sweep",
            Self::Hold => "Hold & release",
            Self::Rollover => "Rollover",
            Self::RapidTap => "Rapid tap",
        }
    }

    /// Instruction shown to the user, for a keyboard with letters (see
    /// [`AutoTest::instruction`]).
    pub fn instruction(&self) -> &'static str {
        match self {
            Self::Idle => "Hands off the keyboard. Do not press anything.",
            Self::Sweep => {
                "Press every key once, in any order: letters, function row, arrows, numpad - \
                 all your keyboard has."
            }
            Self::Hold => "Hold a letter key or Space for about one second, then release it.",
            Self::Rollover => {
                "Hold Q, W, E, A, S and D down together for a second, then let go. Then \
                 hold as many keys as you can."
            }
            Self::RapidTap => "Tap one key with one finger as fast as you can for a few seconds.",
        }
    }

    /// How long the step may run before it is considered timed out. The
    /// sweep runs longer while keys keep registering (see [`SWEEP_GRACE`]).
    pub fn timeout(&self) -> Duration {
        match self {
            Self::Idle => IDLE_DURATION,
            Self::Sweep => Duration::from_secs(120),
            Self::Hold => Duration::from_secs(20),
            Self::Rollover => Duration::from_secs(30),
            Self::RapidTap => Duration::from_secs(20),
        }
    }
}

/// How long the idle step listens for phantom input.
pub const IDLE_DURATION: Duration = Duration::from_secs(3);
/// How long after the idle check a key pressed in it may come up and still be
/// a keystroke rather than a key that stays down: a terminal without releases
/// takes most of a second to tell.
const IDLE_TAIL: Duration = Duration::from_secs(1);
/// A hold this long (or longer) satisfies the hold step.
pub const MIN_HOLD: Duration = Duration::from_millis(800);
/// How long the rapid-tap step records after the first press.
pub const RAPID_TAP_DURATION: Duration = Duration::from_secs(5);
/// A sweep that is still verifying new keys runs past its timeout until this
/// long after the latest one, so a slow but steady user is not cut off and
/// told the keys they had not reached yet are dead.
pub const SWEEP_GRACE: Duration = Duration::from_secs(30);
/// How long the sweep waits for more keys once every key it knows the
/// keyboard to have is verified: the time to move on to a section it does not
/// know of yet (a numpad), or to notice there is nothing left to press.
pub const SWEEP_SETTLE: Duration = Duration::from_secs(10);
/// A sweep that ends this long after the latest key press ended in silence:
/// the user gave up on the keys that are missing, or the keyboard did.
const SWEEP_SILENCE: Duration = Duration::from_secs(20);
/// The sweep view says that no key arrives after this long.
const QUIET_HINT: Duration = Duration::from_secs(10);
/// The sweep view lists the missing keys of a section when there are no more
/// than these: few enough to look for, or a dead row.
const LISTED: usize = 14;
const GRAVE: KeyCode = KeyCode(41);
const CAPS_LOCK: KeyCode = KeyCode(58);
const NUMPAD_ENTER: KeyCode = KeyCode(96);

/// Rollover considered good (typical gaming/mechanical keyboards). It is also
/// the USB boot-protocol limit, so every keyboard should reach it.
pub const GOOD_ROLLOVER: usize = 6;

/// How long the hold step waits after the key was let go, for one that comes
/// back by itself (see [`DROPOUT_GAP`]).
pub const HOLD_SETTLE: Duration = Duration::from_millis(100);
/// A key held at least this long ([`DROPOUT_HOLD`]) that is down again this
/// soon after its release was most likely never let go: a finger needs longer
/// to come off a key it rested on and press it again.
const DROPOUT_GAP: Duration = Duration::from_millis(80);
const DROPOUT_HOLD: Duration = Duration::from_millis(250);
/// How long the rollover step waits for another attempt once enough keys
/// registered and were let go.
pub const ROLLOVER_GRACE: Duration = Duration::from_secs(3);
/// Taps of a key further apart than this are not one run of rapid tapping.
const RAPID_TAP_PAUSE: Duration = Duration::from_secs(1);

/// A tapped key is down for 50-150 ms. One that stays down this long, and
/// [`SLOW_RELEASE_FACTOR`] times as long as the user's other taps, came up
/// slowly or the finger stayed on it.
const SLOW_RELEASE: Duration = Duration::from_millis(400);
const SLOW_RELEASE_FACTOR: u32 = 4;
/// How many other keys it takes to say how long the user's taps are.
const SLOW_RELEASE_MIN_KEYS: usize = 10;

/// Six keys to hold for the rollover step: ones that block each other on a
/// keyboard with limited rollover (see
/// [`super::rollover::can_block_each_other`]). The first group is on every
/// keyboard with letters, the last one on a numpad.
const ROLLOVER_KEYS: [[u16; 6]; 3] = [
    [16, 17, 18, 30, 31, 32],
    [22, 23, 24, 36, 37, 38],
    [75, 76, 77, 79, 80, 81],
];

/// How a key behaved each time it was tapped in the sweep.
#[derive(Debug, Clone, Copy)]
struct SweepTaps {
    count: u32,
    /// The shortest it was down
    shortest: Duration,
}

/// A key that let go in the hold step and was down again at once.
#[derive(Debug, Clone, Copy)]
struct Dropouts {
    count: u32,
    /// The longest of the gaps
    gap: Duration,
}

/// Taps of one key without a pause in the rapid-tap step.
#[derive(Debug, Clone, Copy)]
struct TapRun {
    key: KeyCode,
    count: u32,
    first: Instant,
    last: Instant,
}

/// Taps per second between the first and last of `presses` taps spanning `span`.
pub fn tap_rate(presses: u32, span: Duration) -> Option<f64> {
    (presses >= 2 && !span.is_zero()).then(|| (presses - 1) as f64 / span.as_secs_f64())
}

/// Lifecycle state of the auto test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoTestState {
    /// Not started yet
    Idle,
    /// A step is in progress
    Running,
    /// All steps finished
    Complete,
    /// Stopped by the user before finishing
    Aborted,
}

/// How a step ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutcome {
    /// Completion criteria met
    Passed,
    /// Ran out of time before the criteria were met
    TimedOut,
    /// Skipped by the user
    Skipped,
    /// Skipped automatically because the input source cannot support it
    Unsupported,
    /// The run was aborted while this step was in progress
    Aborted,
}

/// Borrowed view of everything the analysis looks at.
pub struct AnalysisContext<'a> {
    pub polling: &'a PollingRateTest,
    pub hold_release: &'a HoldReleaseTest,
    pub stickiness: &'a StickinessTest,
    pub rollover: &'a RolloverTest,
    pub event_timing: &'a EventTimingTest,
    pub shortcuts: &'a ShortcutTest,
    pub virtual_detect: &'a VirtualKeyboardTest,
    pub oem_keys: &'a OemKeyTest,
    pub keyboard_state: &'a KeyboardState,
    /// The keyboards the input came from (evdev only)
    pub keyboards: &'a [KeyboardUse],
    /// What is known about the way the keys take to this program
    pub input: &'a InputPath,
    /// Times the keyboard dropped off (evdev saw its device go away)
    pub keyboard_disconnects: u32,
    /// Names of the devices that went away
    pub disconnected_devices: &'a [String],
}

/// The automatic diagnostic test.
pub struct AutoTest {
    input_source: InputSource,
    /// Which keys the terminal's events stand for, unless the input is evdev
    terminal_keys: TerminalKeys,
    state: AutoTestState,
    steps: Vec<StepKind>,
    current: usize,
    step_started: Option<Instant>,
    started_at: Option<Instant>,
    finished_at: Option<Instant>,
    outcomes: Vec<(StepKind, StepOutcome)>,

    // --- observations ---
    /// Events seen during the idle step
    phantom_events: Vec<(KeyCode, KeyEventType)>,
    /// Keys pressed during the idle step (releases of other keys are the tail
    /// of the gesture that started the test, not phantom input)
    idle_pressed: HashSet<KeyCode>,
    /// The keys the keyboard may have, by section
    plan: Vec<SectionPlan>,
    /// The size the plan is for
    size: FormFactor,
    /// The layout the plan is for, if it is only a guess
    guessed_layout: Option<KeyboardLayout>,
    /// The keyboard being swept is built in (see [`AutoTest::set_built_in`])
    built_in: bool,
    /// Keys of the sections the keyboard is known to have that the input
    /// source can report: what the sweep waits for
    expected_keys: Vec<KeyCode>,
    /// Keys pressed during the sweep
    seen_keys: HashSet<KeyCode>,
    /// Keys that only arrived as part of a command given on another keyboard
    /// than the one under test: they are not among `seen_keys`
    command_keys: HashSet<KeyCode>,
    /// How often each was pressed, not counting presses that came from
    /// another key sending a shortcut
    sweep_presses: HashMap<KeyCode, u32>,
    /// The same for presses outside the sweep, after the run too
    other_presses: HashMap<KeyCode, u32>,
    /// Keys that another key pressed by sending a shortcut
    chord_keys: HashSet<KeyCode>,
    /// Finds the keys that send a shortcut, such as the Copilot key
    chords: ChordDetector,
    /// The shortcuts such keys sent during the sweep
    sweep_chords: Vec<Chord>,
    /// Whether any key release arrived during the run
    releases_seen: bool,
    /// When a key was last pressed that the sweep had not seen before
    sweep_progress_at: Option<Instant>,
    /// The latest key press of the sweep, of any key
    sweep_last_press: Option<(KeyCode, Instant)>,
    /// When the sweep ended
    sweep_ended: Option<Instant>,
    /// The latest key press of the run, or the first after the sweep
    last_press: Option<Instant>,
    /// The run was stopped in the sweep because a keyboard went away
    keyboard_gone: bool,
    /// Keys down in the sweep, and since when
    sweep_down: HashMap<KeyCode, Instant>,
    /// How long keys were down when tapped in the sweep
    sweep_taps: HashMap<KeyCode, SweepTaps>,
    /// Press timestamps for hold measurement
    press_times: HashMap<KeyCode, Instant>,
    /// Longest completed hold in the hold step
    longest_hold: Option<(KeyCode, Duration)>,
    /// Whether any key was pressed in the hold step
    hold_pressed: bool,
    /// The latest release in the hold step: key, how long it had been held
    /// (across dropouts), and when
    hold_released: Option<(KeyCode, Duration, Instant)>,
    /// Keys that let go in the hold step and were down again at once
    hold_dropouts: HashMap<KeyCode, Dropouts>,
    /// Keys held at once during the rollover step
    rollover: RolloverTest,
    /// When the last key but modifiers was let go in the rollover step
    rollover_released_at: Option<Instant>,
    /// Keys that were down at some point since none was, and the most of
    /// them at once
    rollover_attempt: (HashSet<KeyCode>, Vec<KeyCode>),
    /// The most keys that registered in an attempt with the keys the step
    /// asks for and no others
    rollover_asked_got: Vec<KeyCode>,
    /// Runs of taps in the rapid-tap step
    tap_runs: Vec<TapRun>,
    /// Presses that occurred in any step
    presses_during_run: u64,
}

impl AutoTest {
    /// Create an auto test for the given input source.
    pub fn new(input_source: InputSource) -> Self {
        let mut test = Self {
            input_source,
            terminal_keys: input_source.terminal_keys(),
            state: AutoTestState::Idle,
            steps: Vec::new(),
            current: 0,
            step_started: None,
            started_at: None,
            finished_at: None,
            outcomes: Vec::new(),
            phantom_events: Vec::new(),
            idle_pressed: HashSet::new(),
            plan: key_plan(KeyboardLayout::Ansi, false, FormFactor::Auto),
            size: FormFactor::Auto,
            guessed_layout: None,
            built_in: false,
            expected_keys: Vec::new(),
            seen_keys: HashSet::new(),
            command_keys: HashSet::new(),
            sweep_presses: HashMap::new(),
            other_presses: HashMap::new(),
            chord_keys: HashSet::new(),
            chords: ChordDetector::new(),
            sweep_chords: Vec::new(),
            releases_seen: false,
            sweep_progress_at: None,
            sweep_last_press: None,
            sweep_ended: None,
            last_press: None,
            keyboard_gone: false,
            sweep_down: HashMap::new(),
            sweep_taps: HashMap::new(),
            press_times: HashMap::new(),
            longest_hold: None,
            hold_pressed: false,
            hold_released: None,
            hold_dropouts: HashMap::new(),
            rollover: RolloverTest::new(),
            rollover_released_at: None,
            rollover_attempt: Default::default(),
            rollover_asked_got: Vec::new(),
            tap_runs: Vec::new(),
            presses_during_run: 0,
        };
        test.filter_expected_keys();
        test
    }

    /// Change the input source (e.g. once the main loop knows what it got).
    pub fn set_input_source(&mut self, source: InputSource) {
        self.input_source = source;
        self.terminal_keys = source.terminal_keys();
        self.filter_expected_keys();
    }

    /// Take over what the terminal listener knows about the layout, which
    /// decides what the sweep can check.
    ///
    /// The characters typed so far are placed anew when the layout turns out
    /// to be another one: a `-` credited to the key next to the 0 before an
    /// `ü` arrived was the key next to the right Shift.
    pub fn set_terminal_keys(&mut self, keys: &TerminalKeys) {
        if self.terminal_keys == *keys {
            return;
        }
        let known = |k: &TerminalKeys| (k.legend(), k.stray_char().is_some());
        let changed = known(keys) != known(&self.terminal_keys);
        self.terminal_keys = keys.clone();
        if changed && self.input_source != InputSource::Evdev && !self.seen_keys.is_empty() {
            for key in Legend::typing_keys() {
                self.seen_keys.remove(&key);
            }
            self.seen_keys.extend(keys.typed_keys());
        }
        self.filter_expected_keys();
    }

    /// Which keys the terminal's events stand for.
    pub fn terminal_keys(&self) -> &TerminalKeys {
        &self.terminal_keys
    }

    /// Whether the input source can report `key`, on the layout in use.
    pub fn can_report(&self, key: KeyCode) -> bool {
        self.input_source == InputSource::Evdev || self.terminal_keys.can_report(key)
    }

    /// Keys that presses were taken for, but that may not be the ones that were
    /// pressed: from before it showed which layout is in use, because it is
    /// none that is set, or because another key types the same.
    pub fn unproven_keys(&self) -> Vec<KeyCode> {
        if self.input_source == InputSource::Evdev {
            return Vec::new();
        }
        let mut keys = self.terminal_keys.misplaced_keys();
        keys.retain(|key| !self.seen_keys.contains(key));
        keys.extend(self.terminal_keys.twin_keys());
        // On a layout that turned out to be another one `-` is anywhere (a
        // pad's list is for the user to compare)
        if self.terminal_keys.stray_char().is_some() && self.size != FormFactor::Pad {
            let typed = self.terminal_keys.typed_keys().into_iter();
            keys.extend(typed.filter(|key| !self.can_report(*key)));
        }
        keys
    }

    /// Whether the sweep has nothing to ask for, because the input source can
    /// tell none of the keyboard's keys: a numpad through a terminal that
    /// takes its keys for the main block's.
    fn nothing_checkable(&self) -> bool {
        self.plan_keys().is_empty() && !self.unreportable_keys().is_empty()
    }

    /// Whether numpad keys arrive as the main block's: `5` is `5`. Then they
    /// cannot be checked, and they would vouch for keys nobody pressed.
    fn numpad_looks_like_main_block(&self) -> bool {
        self.plan.iter().any(|s| s.section == KeySection::Numpad) && !self.can_report(NUMPAD_ENTER)
    }

    /// The input source this test assumes.
    pub fn input_source(&self) -> InputSource {
        self.input_source
    }

    /// Set the keys the sweep step should check, by section (see
    /// [`key_plan`]). Keys the input source cannot report are left out of the
    /// sweep (see [`AutoTest::unreportable_keys`]).
    pub fn set_key_plan(&mut self, plan: Vec<SectionPlan>) {
        self.plan = plan;
        self.filter_expected_keys();
    }

    /// Say which keyboard size the key plan is for: with one that was chosen,
    /// a section it has must work.
    pub fn set_size(&mut self, size: FormFactor) {
        self.size = size;
    }

    /// Say that the key plan is for a guessed layout, so that the report can
    /// name the key it may have left out.
    pub fn set_guessed_layout(&mut self, layout: Option<KeyboardLayout>) {
        self.guessed_layout = layout;
    }

    /// Say whether the keyboard being swept is built in. For all the system
    /// says, so is one on PS/2, and any in a virtual machine.
    pub fn set_built_in(&mut self, built_in: bool) {
        self.built_in = built_in;
    }

    /// Whether the keyboard being swept is a laptop's own with a function row
    /// that sends media keys.
    fn laptop_media_row(&self) -> bool {
        self.built_in && self.media_keys_seen()
    }

    /// Whether keys arrived that function rows send instead of F1-F12. (One
    /// alone is a knob's or a button's.)
    fn media_keys_seen(&self) -> bool {
        let media_keys = self.seen_keys.iter().filter(|k| replaces_function_key(**k));
        media_keys.count() > 1
    }

    /// Set a plain list of keys to check, all on a keyboard known to have
    /// them but for those not every keyboard has.
    pub fn set_expected_keys(&mut self, keys: Vec<KeyCode>) {
        let may_lack = keys.iter().copied().filter(|k| may_be_absent(*k)).collect();
        self.set_key_plan(vec![SectionPlan {
            section: KeySection::Main,
            keys,
            may_lack,
            expected: true,
        }]);
    }

    fn filter_expected_keys(&mut self) {
        self.expected_keys = self
            .plan
            .iter()
            .filter(|s| s.expected || self.section_started(s))
            .flat_map(|s| self.reportable(s))
            .collect();
    }

    /// The keys of `section` the input source can report.
    fn reportable(&self, section: &SectionPlan) -> Vec<KeyCode> {
        section
            .keys
            .iter()
            .copied()
            .filter(|k| self.can_report(*k))
            .collect()
    }

    /// Whether a key of `section` registered in the sweep.
    fn section_started(&self, section: &SectionPlan) -> bool {
        section.keys.iter().any(|k| self.seen_keys.contains(k))
    }

    /// Keys the sweep step expects: the keys the input source can report of
    /// every section the keyboard is known to have so far.
    pub fn expected_keys(&self) -> &[KeyCode] {
        &self.expected_keys
    }

    /// The keys the keyboard may have, by section.
    pub fn key_plan(&self) -> &[SectionPlan] {
        &self.plan
    }

    /// Every key the sweep would check, whether or not the keyboard has shown
    /// to have its section.
    pub fn plan_keys(&self) -> Vec<KeyCode> {
        self.plan.iter().flat_map(|s| self.reportable(s)).collect()
    }

    /// The sections to draw: those of the key plan, or all where any key may
    /// be pressed.
    pub fn key_sections(&self) -> Vec<KeySection> {
        if self.size == FormFactor::Pad {
            return KeySection::ALL.to_vec();
        }
        self.plan.iter().map(|s| s.section).collect()
    }

    /// Keys the sweep cannot check because the input source never reports
    /// them (e.g. modifiers through a plain terminal).
    pub fn unreportable_keys(&self) -> Vec<KeyCode> {
        self.plan
            .iter()
            .flat_map(|s| s.keys.iter().copied())
            .filter(|k| !self.can_report(*k))
            .collect()
    }

    /// How much of each section the sweep has verified.
    pub fn coverage(&self) -> Vec<SectionCoverage> {
        self.coverage_knowing(&HashSet::new())
    }

    /// [`AutoTest::coverage`], where keys that `registered` at another time
    /// say what the keyboard has too: with Pause it has Print Screen.
    fn coverage_knowing(&self, registered: &HashSet<KeyCode>) -> Vec<SectionCoverage> {
        // Japanese Apple keyboards have these two instead of Henkan & co. (and
        // so have Korean ones). Their number row starts with the 1, and the
        // small ones have neither the right Option nor the right Control key.
        let jis = self.plan.iter().any(|s| s.keys.contains(&KeyCode(124)));
        let apple_jis = jis
            && [122, 123]
                .iter()
                .any(|k| self.seen_keys.contains(&KeyCode(*k)));
        // Without a function row, Esc usually sits where the grave key is. A few
        // F keys may be on a layer
        let no_function_row = !self.laptop_media_row()
            && self.plan.iter().any(|s| {
                let seen = s.keys.iter().filter(|k| self.seen_keys.contains(k));
                s.section == KeySection::FunctionRow
                    && !s.expected
                    && seen.count() * 3 < s.keys.len()
            });
        let numpad_alone = self.numpad_alone();
        self.plan
            .iter()
            .map(|plan| {
                let checkable = self.reportable(plan);
                let missing: Vec<KeyCode> = checkable
                    .iter()
                    .copied()
                    .filter(|k| !self.seen_keys.contains(k))
                    .collect();
                let mut absent = missing.clone();
                absent.retain(|k| !registered.contains(k));
                if self.input_source != InputSource::Evdev {
                    // The desktop may keep Print Screen to itself, whichever
                    // keys there are besides
                    absent.extend(plan.may_lack.iter().filter(|k| **k != INSERT));
                }
                let lacked = plan.lacked(&absent);
                let (may_lack, required) = missing.iter().partition(|k| {
                    lacked.contains(k)
                        || (no_function_row && **k == GRAVE)
                        || (numpad_alone && **k == keymap::KEY_NUMLOCK)
                        || (apple_jis
                            && (matches!(k.0, 41 | 92..=94)
                                || (k.0 == 100 && missing.contains(&keymap::KEY_RCTRL))))
                });
                SectionCoverage {
                    section: plan.section,
                    expected: plan.expected,
                    doubtful: match plan.section {
                        KeySection::Main => numpad_alone,
                        KeySection::FunctionRow => {
                            self.media_keys_seen()
                                && (checkable.len() - missing.len()) * 3 < checkable.len()
                        }
                        _ => false,
                    },
                    checkable: checkable.len(),
                    verified: checkable.len() - missing.len(),
                    required,
                    may_lack,
                }
            })
            .collect()
    }

    /// Keys the finished (or stopped) sweep says do not work: those a
    /// "Dead keys" or "Not registered" issue names.
    pub fn failed_keys(findings: &[Finding]) -> HashSet<KeyCode> {
        findings
            .iter()
            .filter(|f| f.is_issue() && matches!(f.category, "Dead keys" | "Not registered"))
            .flat_map(|f| f.keys.iter().copied())
            .collect()
    }

    /// How many of the keys to check registered in the sweep.
    pub fn checked_keys(&self) -> usize {
        if self.size == FormFactor::Pad {
            return self.seen_keys.len() + self.sweep_chords.len();
        }
        self.coverage().iter().map(|c| c.verified).sum()
    }

    /// Keys verified so far in the sweep step.
    pub fn verified_keys(&self) -> &HashSet<KeyCode> {
        &self.seen_keys
    }

    /// Whether `key` registered in the sweep, be it as part of a shortcut that
    /// another key sent.
    pub fn arrived_in_sweep(&self, key: KeyCode) -> bool {
        let sent = |chord: &Chord| chord.keys().contains(&key);
        self.seen_keys.contains(&key) || self.sweep_chords.iter().any(sent)
    }

    /// Current lifecycle state.
    pub fn state(&self) -> AutoTestState {
        self.state
    }

    /// Whether a step is currently in progress.
    pub fn is_running(&self) -> bool {
        self.state == AutoTestState::Running
    }

    /// Whether the sequence ran to completion.
    pub fn is_complete(&self) -> bool {
        self.state == AutoTestState::Complete
    }

    /// The step currently in progress, if any.
    pub fn current_step(&self) -> Option<StepKind> {
        if self.is_running() {
            self.steps.get(self.current).copied()
        } else {
            None
        }
    }

    /// Steps in this run (empty before the first start).
    pub fn steps(&self) -> &[StepKind] {
        &self.steps
    }

    /// How each finished step ended.
    pub fn outcomes(&self) -> &[(StepKind, StepOutcome)] {
        &self.outcomes
    }

    /// When the run completed or was stopped (None while it runs or before
    /// the first start).
    pub fn finished_at(&self) -> Option<Instant> {
        self.finished_at
    }

    /// When the sweep ran its course or was skipped (None before that, and
    /// when the run was stopped in it).
    pub fn sweep_ended(&self) -> Option<Instant> {
        self.sweep_ended
    }

    /// Whether a key pressed at `at` that arrives now is part of the sweep.
    pub fn sweeping_at(&self, at: Instant) -> bool {
        self.current_step() == Some(StepKind::Sweep)
            && self.step_started.is_some_and(|start| at >= start)
    }

    /// Time spent in the current step.
    pub fn step_elapsed(&self) -> Duration {
        self.step_started.map(|t| t.elapsed()).unwrap_or_default()
    }

    /// Overall progress, 0.0 to 1.0.
    pub fn progress(&self) -> f64 {
        match self.state {
            AutoTestState::Idle => 0.0,
            AutoTestState::Complete => 1.0,
            _ => {
                if self.steps.is_empty() {
                    return 0.0;
                }
                let step = self
                    .current_step()
                    .map(|s| self.step_fraction(s))
                    .unwrap_or(0.0);
                ((self.current as f64 + step) / self.steps.len() as f64).clamp(0.0, 1.0)
            }
        }
    }

    /// Progress within the current step, 0.0 to 1.0.
    fn step_fraction(&self, step: StepKind) -> f64 {
        match step {
            StepKind::Idle => {
                (self.step_elapsed().as_secs_f64() / IDLE_DURATION.as_secs_f64()).min(1.0)
            }
            StepKind::Sweep => {
                if self.size == FormFactor::Pad {
                    // No telling how many keys there are: the time until it
                    // ends by itself
                    let quiet = self.sweep_progress_at.map_or(0.0, |t| {
                        t.elapsed().as_secs_f64() / SWEEP_SETTLE.as_secs_f64()
                    });
                    quiet.min(1.0)
                } else if self.expected_keys.is_empty() {
                    1.0
                } else {
                    self.sweep_seen_count() as f64 / self.expected_keys.len() as f64
                }
            }
            StepKind::Hold => {
                if self.longest_hold.is_some() {
                    1.0
                } else {
                    0.0
                }
            }
            StepKind::Rollover => {
                (self.rollover.max_keys() as f64 / self.rollover_target() as f64).min(1.0)
            }
            StepKind::RapidTap => self
                .rapid_taps()
                .map(|t| {
                    (t.first.elapsed().as_secs_f64() / RAPID_TAP_DURATION.as_secs_f64()).min(1.0)
                })
                .unwrap_or(0.0),
        }
    }

    /// Number of expected keys seen in the sweep.
    pub fn sweep_seen_count(&self) -> usize {
        self.expected_keys
            .iter()
            .filter(|k| self.seen_keys.contains(k))
            .count()
    }

    /// Expected keys not yet seen in the sweep.
    pub fn sweep_missing(&self) -> Vec<KeyCode> {
        self.expected_keys
            .iter()
            .filter(|k| !self.seen_keys.contains(k))
            .copied()
            .collect()
    }

    /// Whether the keyboard of unknown size is a numpad of its own, as it
    /// looks so far: a third of a numpad was pressed, and of the main block
    /// only a few keys that numpads have too (Esc, Tab, Backspace), if any,
    /// no F key, no laptop's media keys and nothing that shows a whole
    /// navigation block.
    fn numpad_alone(&self) -> bool {
        /// Keys besides those of the numpad
        const FEW: usize = 6;
        let seen = |section| {
            let plan = self.plan.iter().find(|s| s.section == section);
            let keys = plan.map(|s| self.reportable(s)).unwrap_or_default();
            let seen = keys.iter().filter(|k| self.seen_keys.contains(k)).count();
            (seen, keys.len())
        };
        let (numpad, all) = seen(KeySection::Numpad);
        let has = |key| self.seen_keys.contains(&key);
        let whole_block = has(INSERT) && (has(SCROLL_LOCK) || has(PAUSE));
        self.size == FormFactor::Auto
            && !whole_block
            && !self.laptop_media_row()
            && numpad > 0
            && numpad * 3 >= all
            && seen(KeySection::Main).0 <= FEW
            && !self
                .seen_keys
                .iter()
                .any(|k| is_letter(*k) || section_of(*k) == KeySection::FunctionRow)
    }

    /// Whether the sweep ran its course and found keys but no letter among
    /// them: a numpad, a macro pad.
    fn is_pad(&self) -> bool {
        matches!(
            self.outcome_of(StepKind::Sweep),
            Some(StepOutcome::Passed | StepOutcome::TimedOut)
        ) && !self.seen_keys.is_empty()
            && !self.seen_keys.iter().any(|k| is_letter(*k))
    }

    /// The keys to ask for in the rollover step: the first group the sweep
    /// found to work, so that a dead key is not taken for a blocked one.
    /// None on a pad without such a group.
    fn rollover_keys(&self) -> Vec<KeyCode> {
        ROLLOVER_KEYS
            .iter()
            .map(|group| group.map(KeyCode))
            .find(|group| group.iter().all(|k| self.seen_keys.contains(k)))
            .or_else(|| {
                let any_letters = !self.is_pad() && self.size != FormFactor::Pad;
                any_letters.then(|| ROLLOVER_KEYS[0].map(KeyCode))
            })
            .map(Vec::from)
            .unwrap_or_default()
    }

    /// How many keys at once the rollover step waits for: all there are on a
    /// pad with fewer than [`GOOD_ROLLOVER`].
    fn rollover_target(&self) -> usize {
        let few_keys = self.size == FormFactor::Pad && !self.seen_keys.is_empty();
        if !self.is_pad() && !few_keys {
            return GOOD_ROLLOVER;
        }
        let keys = self.seen_keys.iter().filter(|k| !keymap::is_modifier(**k));
        keys.count().clamp(1, GOOD_ROLLOVER)
    }

    /// The longest run of taps in the rapid-tap step: a key struck by the way
    /// neither ends the step early nor counts.
    fn rapid_taps(&self) -> Option<&TapRun> {
        // (The first of them if there are several)
        self.tap_runs.iter().rev().max_by_key(|run| run.count)
    }

    /// Instruction for `step`, for the keys this keyboard turned out to have
    /// and what the input source can tell.
    pub fn instruction(&self, step: StepKind) -> String {
        match step {
            StepKind::Sweep if self.numpad_looks_like_main_block() => {
                "Press every key except the numpad once, in any order (use the main block's \
                 digits and Enter)."
                    .to_string()
            }
            StepKind::Sweep if self.size == FormFactor::Pad => {
                "Press every key once, in any order, and see that it is in the list below."
                    .to_string()
            }
            StepKind::Hold if self.is_pad() || self.size == FormFactor::Pad => {
                "Hold one key for about one second, then release it.".to_string()
            }
            StepKind::Rollover => {
                let keys = self.rollover_keys();
                let target = self.rollover_target();
                if keys.is_empty() && target < GOOD_ROLLOVER {
                    format!("Hold all {target} keys down together for a second, then let go.")
                } else if keys.is_empty() {
                    "Hold as many keys as you can down together for a second, then let go."
                        .to_string()
                } else {
                    format!(
                        "Hold {} down together for a second, then let go. Then hold as many \
                         keys as you can.",
                        key_sentence(&keys)
                    )
                }
            }
            _ => step.instruction().to_string(),
        }
    }

    /// Keys that came up slowly every time they were tapped in the sweep:
    /// how often that was, and the shortest time they were down. Longest
    /// first.
    fn slow_releases(&self) -> Vec<(KeyCode, SweepTaps)> {
        if !self.input_source.has_release_events() {
            return Vec::new();
        }
        // Modifiers and Caps Lock are pressed with more of a pause
        let tapped = |k: &KeyCode| !keymap::is_modifier(*k) && *k != CAPS_LOCK;
        let mut holds: Vec<Duration> = self
            .sweep_taps
            .iter()
            .filter(|(k, _)| tapped(k))
            .map(|(_, t)| t.shortest)
            .collect();
        if holds.len() <= SLOW_RELEASE_MIN_KEYS {
            return Vec::new();
        }
        holds.sort_unstable();
        let usual = holds[holds.len() / 2];
        let mut slow: Vec<(KeyCode, SweepTaps)> = self
            .sweep_taps
            .iter()
            .map(|(k, t)| (*k, *t))
            .filter(|(k, t)| {
                tapped(k) && t.shortest > SLOW_RELEASE && t.shortest > usual * SLOW_RELEASE_FACTOR
            })
            .collect();
        slow.sort_by_key(|(k, t)| (std::cmp::Reverse(t.shortest), k.0));
        slow
    }

    /// Start (or restart) the guided sequence.
    pub fn start(&mut self) {
        self.start_at(Instant::now());
    }

    fn start_at(&mut self, now: Instant) {
        self.reset_observations();
        self.steps = vec![StepKind::Idle, StepKind::Sweep];
        if self.input_source.has_release_events() {
            self.steps.push(StepKind::Hold);
            self.steps.push(StepKind::Rollover);
        } else {
            self.outcomes
                .push((StepKind::Hold, StepOutcome::Unsupported));
            self.outcomes
                .push((StepKind::Rollover, StepOutcome::Unsupported));
        }
        self.steps.push(StepKind::RapidTap);
        self.current = 0;
        self.state = AutoTestState::Running;
        self.started_at = Some(now);
        self.finished_at = None;
        self.step_started = Some(now);
    }

    /// Stop the sequence early. Observations so far are kept for analysis.
    pub fn abort(&mut self) {
        if self.state == AutoTestState::Running {
            if let Some(step) = self.current_step() {
                self.forget_command_on_a_pad(step);
                self.outcomes.push((step, StepOutcome::Aborted));
            }
            self.state = AutoTestState::Aborted;
            self.finished_at = Some(Instant::now());
        }
    }

    /// [`AutoTest::abort`] because the keyboard went away: the keys that are
    /// missing in the sweep were not reached, rather than given up on.
    pub fn abort_without_keyboard(&mut self) {
        self.keyboard_gone = self.current_step() == Some(StepKind::Sweep);
        self.abort();
    }

    /// Skip the current step.
    pub fn skip_step(&mut self) {
        self.skip_step_at(Instant::now());
    }

    fn skip_step_at(&mut self, now: Instant) {
        if let Some(step) = self.current_step() {
            self.forget_command_on_a_pad(step);
            // Going on without the settle time misses nothing
            let outcome = if step == StepKind::Sweep && self.sweep_only_settling() {
                StepOutcome::Passed
            } else {
                StepOutcome::Skipped
            };
            self.finish_step(step, outcome, now);
        }
    }

    /// Say which keys of the sweep only arrived in a command given on another
    /// keyboard, such as the Ctrl+N of a laptop where the N of the keyboard
    /// under test is dead. They do not count, until they arrive from that one
    /// or the other proves to be a part of it.
    pub fn set_command_keys(&mut self, commands: HashSet<KeyCode>) {
        if commands.is_empty() && self.command_keys.is_empty() {
            return;
        }
        self.seen_keys
            .extend(self.command_keys.difference(&commands));
        self.command_keys = commands;
        for key in &self.command_keys {
            self.seen_keys.remove(key);
        }
        self.filter_expected_keys();
    }

    /// Take the Ctrl+N or Ctrl+C that ends the sweep of a pad out of the list
    /// of its keys: hardly a pad has them, so they come from another keyboard.
    fn forget_command_on_a_pad(&mut self, step: StepKind) {
        if step != StepKind::Sweep || self.size != FormFactor::Pad {
            return;
        }
        let ctrl = [keymap::KEY_LCTRL, keymap::KEY_RCTRL];
        let Some(since) = ctrl.iter().filter_map(|k| self.sweep_down.get(k)).min() else {
            return;
        };
        for (key, at) in &self.sweep_down {
            // (Not a key that was also pressed for the sweep)
            if at >= since && self.sweep_presses.get(key) == Some(&1) {
                self.seen_keys.remove(key);
            }
        }
    }

    /// Reset to the not-started state and clear all observations.
    pub fn reset(&mut self) {
        self.reset_observations();
        self.steps.clear();
        self.current = 0;
        self.state = AutoTestState::Idle;
        self.started_at = None;
        self.finished_at = None;
        self.step_started = None;
    }

    fn reset_observations(&mut self) {
        self.outcomes.clear();
        self.phantom_events.clear();
        self.idle_pressed.clear();
        self.seen_keys.clear();
        self.command_keys.clear();
        self.sweep_presses.clear();
        self.other_presses.clear();
        self.chord_keys.clear();
        self.chords.reset();
        self.sweep_chords.clear();
        // Which sections the keyboard has is worked out anew
        self.filter_expected_keys();
        self.releases_seen = false;
        self.sweep_progress_at = None;
        self.sweep_last_press = None;
        self.sweep_ended = None;
        self.last_press = None;
        self.keyboard_gone = false;
        self.sweep_down.clear();
        self.sweep_taps.clear();
        self.press_times.clear();
        self.longest_hold = None;
        self.hold_pressed = false;
        self.hold_released = None;
        self.hold_dropouts.clear();
        self.rollover.reset();
        self.rollover_released_at = None;
        self.rollover_attempt = Default::default();
        self.rollover_asked_got.clear();
        self.tap_runs.clear();
        self.presses_during_run = 0;
    }

    /// Advance timers and step completion. Returns `true` when the whole
    /// sequence just finished on this call.
    pub fn tick(&mut self) -> bool {
        self.tick_at(Instant::now())
    }

    /// [`AutoTest::tick`] at a given time (deterministic tests, replays).
    pub fn tick_at(&mut self, now: Instant) -> bool {
        let Some(step) = self.current_step() else {
            return false;
        };
        if step == StepKind::Sweep && self.nothing_checkable() {
            self.finish_step(step, StepOutcome::Unsupported, now);
            return false;
        }
        let elapsed = now.saturating_duration_since(self.step_started.unwrap_or(now));

        let passed = match step {
            StepKind::Idle => elapsed >= IDLE_DURATION,
            StepKind::Sweep => self.sweep_done(now),
            // A contact that drops out shows right after a release
            StepKind::Hold => {
                self.longest_hold.is_some()
                    && self.press_times.is_empty()
                    && self
                        .hold_released
                        .is_some_and(|(_, _, at)| now.saturating_duration_since(at) >= HOLD_SETTLE)
            }
            // Done once the user has let go after reaching a good peak and
            // does not try again. A lower peak keeps the step open (until it
            // times out or is skipped): the first attempt is often just a few
            // keys.
            StepKind::Rollover => {
                self.rollover.max_keys() >= self.rollover_target()
                    && self.rollover.held_keys().is_empty()
                    && self
                        .rollover_released_at
                        .is_some_and(|t| now.saturating_duration_since(t) >= ROLLOVER_GRACE)
            }
            StepKind::RapidTap => self
                .rapid_taps()
                .is_some_and(|t| now.saturating_duration_since(t.first) >= RAPID_TAP_DURATION),
        };

        if passed {
            // The idle step "passing" just means the time elapsed; whether it
            // found phantom input is judged in the analysis.
            self.finish_step(step, StepOutcome::Passed, now);
        } else if self.step_deadline(step).is_some_and(|d| now >= d) {
            self.finish_step(step, StepOutcome::TimedOut, now);
        } else {
            return false;
        }
        self.state == AutoTestState::Complete
    }

    /// Whether the sweep has nothing left to wait for (see
    /// [`AutoTest::sweep_settles_at`]).
    fn sweep_done(&self, now: Instant) -> bool {
        // The key that seems to complete it may be the start of a chord
        if self.chords.undecided(now) {
            return false;
        }
        let every_key = self.size != FormFactor::Pad
            && self.coverage().iter().all(|c| c.verified == c.checkable);
        every_key || self.sweep_settles_at().is_some_and(|at| now >= at)
    }

    /// When the sweep ends by itself unless another key is verified first;
    /// `None` while keys are missing that the keyboard is known to have (the
    /// step then runs until its timeout).
    ///
    /// A section nobody touched, or only brushed, may not exist: those get
    /// [`SWEEP_GRACE`] if there is reason to expect them (a numpad's user has
    /// not touched the main block), else just [`SWEEP_SETTLE`].
    fn sweep_settles_at(&self) -> Option<Instant> {
        let latest = self.sweep_progress_at?;
        let mut wait = SWEEP_SETTLE;
        for section in self.coverage() {
            if section.required.is_empty() {
                continue;
            }
            if section.verified > 0 && (section.expected || section.swept()) && !section.doubtful {
                return None;
            }
            if section.verified > 0 || section.expected {
                wait = SWEEP_GRACE;
            }
        }
        Some(latest + wait)
    }

    /// Whether every section the keyboard has is checked, so that the sweep
    /// only waits for the user to be done.
    fn sweep_only_settling(&self) -> bool {
        if self.size == FormFactor::Pad {
            return self.checked_keys() > 0;
        }
        let coverage = self.coverage();
        coverage.iter().any(|c| c.verified > 0 && c.swept())
            && coverage
                .iter()
                .all(|c| c.required.is_empty() || (c.verified == 0 && !c.expected))
    }

    /// When the current step times out. The sweep is extended while keys
    /// keep registering (see [`SWEEP_GRACE`]).
    fn step_deadline(&self, step: StepKind) -> Option<Instant> {
        let deadline = self.step_started? + step.timeout();
        Some(match self.sweep_progress_at {
            Some(at) if step == StepKind::Sweep => deadline.max(at + SWEEP_GRACE),
            _ => deadline,
        })
    }

    fn finish_step(&mut self, step: StepKind, outcome: StepOutcome, now: Instant) {
        if step == StepKind::Sweep {
            self.sweep_ended = Some(now);
        }
        self.outcomes.push((step, outcome));
        self.current += 1;
        self.step_started = Some(now);
        if self.current >= self.steps.len() {
            self.state = AutoTestState::Complete;
            self.finished_at = Some(now);
        }
    }

    /// Feed a hotkey of a device that has nothing else (see
    /// `App::process_hotkey`): it registered, but that does not show that the
    /// keyboard under test still sends anything.
    pub fn process_hotkey(&mut self, event: &KeyEvent) {
        let heard = (self.sweep_last_press, self.last_press);
        self.process_event(event);
        (self.sweep_last_press, self.last_press) = heard;
    }

    /// Feed a key event. Outside of a running step it only shows that the
    /// key works.
    pub fn process_event(&mut self, event: &KeyEvent) {
        // Evdev events carry kernel timestamps (CLOCK_MONOTONIC, the clock
        // behind `Instant`). The evdev copy of the keystroke that started the
        // test is read only after the terminal delivered it, so it predates
        // the start and is not part of the run.
        if self.started_at.is_none_or(|start| event.timestamp < start) {
            return;
        }
        let step = self.current_step();
        if step != Some(StepKind::Sweep) {
            self.count_press(event);
        }
        let Some(step) = step else {
            return;
        };

        // (Switch chatter is judged by HoldReleaseTest, which sees the same
        // events and leaves out keys whose releases come from the driver.)
        match event.event_type {
            KeyEventType::Press => self.presses_during_run += 1,
            KeyEventType::Release => self.releases_seen = true,
        }

        // A key pressed as the idle check ended: the user began the sweep a
        // moment early, and has let go now.
        if step == StepKind::Sweep
            && event.event_type == KeyEventType::Release
            && keys_left_down(&self.phantom_events).contains(&event.key)
            && self
                .step_started
                .is_some_and(|start| event.timestamp < start + IDLE_TAIL)
        {
            self.phantom_events.push((event.key, event.event_type));
        }

        // Likewise the evdev copy of the Ctrl+N that skipped the previous
        // step is read after the skip: it belongs to that step, not this one
        // (it would start the rapid-tap timer before the user taps).
        if self
            .step_started
            .is_some_and(|start| event.timestamp < start)
        {
            return;
        }
        if event.event_type == KeyEventType::Press {
            let ended = self.sweep_ended;
            if ended.is_none_or(|ended| self.last_press <= Some(ended)) {
                self.last_press = Some(event.timestamp);
            }
            if step == StepKind::Sweep {
                self.sweep_last_press = Some((event.key, event.timestamp));
            }
        }

        match step {
            StepKind::Idle => {
                match event.event_type {
                    KeyEventType::Press => {
                        self.idle_pressed.insert(event.key);
                    }
                    // A release for a key that was not pressed during this
                    // step belongs to the keystroke that started the test.
                    KeyEventType::Release if !self.idle_pressed.contains(&event.key) => {
                        return;
                    }
                    KeyEventType::Release => {}
                }
                self.phantom_events.push((event.key, event.event_type));
            }
            StepKind::Sweep => {
                self.time_sweep_tap(event);
                if event.event_type == KeyEventType::Press && self.seen_keys.insert(event.key) {
                    self.sweep_progress_at = Some(event.timestamp);
                    // The key may show that the keyboard has its section
                    self.filter_expected_keys();
                }
                self.count_press(event);
            }
            StepKind::Hold => self.record_hold(event),
            StepKind::Rollover => self.record_rollover(event),
            StepKind::RapidTap => {
                if event.event_type == KeyEventType::Press {
                    self.record_tap(event.key, event.timestamp);
                }
            }
        }
    }

    /// Count a press, unless it came from another key sending a shortcut.
    fn count_press(&mut self, event: &KeyEvent) {
        let sweeping = self.current_step() == Some(StepKind::Sweep);
        let chord = match event.event_type {
            KeyEventType::Press => {
                let presses = if sweeping {
                    &mut self.sweep_presses
                } else {
                    &mut self.other_presses
                };
                *presses.entry(event.key).or_insert(0) += 1;
                self.chords.press(event.key, event.timestamp)
            }
            KeyEventType::Release if self.input_source.has_precise_timestamps() => {
                self.chords.release(event.key, event.timestamp)
            }
            KeyEventType::Release => None,
        };
        let Some(chord) = chord else {
            return;
        };
        self.chord_keys.extend(chord.keys());
        if sweeping {
            self.discount_chord(chord);
        } else {
            for key in chord.keys() {
                if let Some(presses) = self.other_presses.get_mut(key) {
                    *presses = presses.saturating_sub(1);
                }
            }
        }
    }

    /// Take back the credit for keys that another key pressed by sending a
    /// shortcut, unless they were also pressed on their own.
    fn discount_chord(&mut self, chord: Chord) {
        for key in chord.keys() {
            let Some(presses) = self.sweep_presses.get_mut(key) else {
                continue;
            };
            *presses = presses.saturating_sub(1);
            if *presses == 0 {
                self.seen_keys.remove(key);
            }
        }
        self.filter_expected_keys();
        if !self.sweep_chords.contains(&chord) {
            self.sweep_chords.push(chord);
        }
    }

    /// Whether every press of `key` since the run started came as part of a
    /// shortcut that another key sent, or from a keyboard that is not under
    /// test.
    fn only_in_chords(&self, key: KeyCode, input: &InputPath) -> bool {
        let count = |presses: &HashMap<KeyCode, u32>| presses.get(&key).copied().unwrap_or(0);
        self.chord_keys.contains(&key)
            && count(&self.sweep_presses) == 0
            && count(&self.other_presses) <= count(&input.foreign_presses)
    }

    /// Keys the sweep expects that arrived in it only as part of a shortcut
    /// that another key sent, and never by themselves since: they may not
    /// work.
    fn keys_only_in_chords(&self, input: &InputPath) -> Vec<KeyCode> {
        self.expected_keys
            .iter()
            .copied()
            .filter(|k| self.sweep_presses.contains_key(k) && self.only_in_chords(*k, input))
            .collect()
    }

    /// The keys that were pressed, as far as that shows that they work: not
    /// those another key sent as part of a shortcut, nor those that were
    /// only pressed on a keyboard that is not under test, nor the
    /// [`AutoTest::unproven_keys`].
    pub fn working_keys(&self, state: &KeyboardState, input: &InputPath) -> HashSet<KeyCode> {
        let unproven = self.unproven_keys();
        state
            .all_keys()
            .filter(|(key, state)| state.press_count > 0 && !unproven.contains(key))
            .map(|(key, _)| *key)
            .filter(|key| self.vouched_for(*key, input))
            .collect()
    }

    /// Whether the presses of `key` say something about it. (F23 always
    /// comes in a shortcut, that of the Copilot key.)
    fn vouched_for(&self, key: KeyCode, input: &InputPath) -> bool {
        !input.foreign.contains(&key)
            && (key == keymap::KEY_F23 || !self.only_in_chords(key, input))
    }

    /// Keys pressed in the sweep that are none of those it checks: media and
    /// macro keys, or a section the chosen keyboard size does not have.
    fn other_keys(&self) -> Vec<KeyCode> {
        let unproven = self.unproven_keys();
        let mut keys: Vec<KeyCode> = self
            .seen_keys
            .iter()
            .copied()
            .filter(|k| !self.plan.iter().any(|s| s.keys.contains(k)) && !unproven.contains(k))
            .collect();
        keys.sort_by_key(|k| reading_order(*k));
        keys
    }

    /// Note how long a key was down when tapped in the sweep.
    fn time_sweep_tap(&mut self, event: &KeyEvent) {
        match event.event_type {
            KeyEventType::Press => {
                self.sweep_down.insert(event.key, event.timestamp);
            }
            KeyEventType::Release => {
                if let Some(start) = self.sweep_down.remove(&event.key) {
                    let held = event.timestamp.saturating_duration_since(start);
                    let taps = self.sweep_taps.entry(event.key).or_insert(SweepTaps {
                        count: 0,
                        shortest: held,
                    });
                    taps.count += 1;
                    taps.shortest = taps.shortest.min(held);
                }
            }
        }
    }

    fn record_hold(&mut self, event: &KeyEvent) {
        let (key, now) = (event.key, event.timestamp);
        match event.event_type {
            KeyEventType::Press => {
                self.hold_pressed = true;
                let mut start = now;
                if let Some((last_key, held, released)) = self.hold_released {
                    let gap = now.saturating_duration_since(released);
                    // (A terminal's timestamps say when it was read: a busy
                    // moment makes any gap short)
                    if self.input_source.has_precise_timestamps()
                        && last_key == key
                        && held >= DROPOUT_HOLD
                        && gap < DROPOUT_GAP
                    {
                        let dropouts = self
                            .hold_dropouts
                            .entry(key)
                            .or_insert(Dropouts { count: 0, gap });
                        dropouts.count += 1;
                        dropouts.gap = dropouts.gap.max(gap);
                        // The finger is still on it: one hold
                        start = released.checked_sub(held).unwrap_or(released);
                    }
                }
                self.press_times.insert(key, start);
            }
            KeyEventType::Release => {
                if let Some(start) = self.press_times.remove(&key) {
                    let held = now.saturating_duration_since(start);
                    self.hold_released = Some((key, held, now));
                    if held >= MIN_HOLD && self.longest_hold.is_none_or(|(_, best)| held > best) {
                        self.longest_hold = Some((key, held));
                    }
                }
            }
        }
    }

    fn record_rollover(&mut self, event: &KeyEvent) {
        self.rollover.process_event(event);
        let held = self.rollover.held_keys();
        if !held.is_empty() {
            let (keys, most) = &mut self.rollover_attempt;
            keys.extend(held.iter().copied());
            if held.len() > most.len() {
                *most = held;
            }
        } else if event.event_type == KeyEventType::Release && !keymap::is_modifier(event.key) {
            self.rollover_released_at = Some(event.timestamp);
            let (keys, most) = std::mem::take(&mut self.rollover_attempt);
            let asked = self.rollover_keys();
            if keys.iter().all(|k| asked.contains(k)) && most.len() > self.rollover_asked_got.len()
            {
                self.rollover_asked_got = most;
            }
        }
    }

    fn record_tap(&mut self, key: KeyCode, now: Instant) {
        if self.tap_runs.is_empty() {
            // The time to do it restarts at the first tap
            self.step_started = Some(now);
        }
        let run = self.tap_runs.iter_mut().rev().find(|run| run.key == key);
        match run {
            Some(run) if now.saturating_duration_since(run.last) < RAPID_TAP_PAUSE => {
                run.count += 1;
                run.last = now;
            }
            _ => self.tap_runs.push(TapRun {
                key,
                count: 1,
                first: now,
                last: now,
            }),
        }
    }

    fn outcome_of(&self, step: StepKind) -> Option<StepOutcome> {
        self.outcomes
            .iter()
            .find(|(s, _)| *s == step)
            .map(|(_, o)| *o)
    }

    /// Whether the step collected observations (ran to an end or was aborted mid-way).
    fn step_was_run(&self, step: StepKind) -> bool {
        matches!(
            self.outcome_of(step),
            Some(StepOutcome::Passed | StepOutcome::TimedOut | StepOutcome::Aborted)
        )
    }

    /// The silence the sweep ended in, if it did. What was typed on a
    /// keyboard that had no part in the sweep does not break it, as far as
    /// `input` tells the keyboards apart.
    fn silence_at_sweep_end(&self, input: &InputPath) -> Option<Silence> {
        let last = self.sweep_last_press;
        let (after, at) = input.sweep_last_press.or(last)?;
        let ended = self.sweep_ended?;
        let heard = input.last_press.or(self.last_press);
        (ended.saturating_duration_since(at) >= SWEEP_SILENCE).then(|| Silence {
            after,
            broken: heard.is_some_and(|t| t > ended && t <= ended + SWEEP_SILENCE),
            others_heard: last.is_some_and(|(_, latest)| latest > at),
        })
    }

    // ------------------------------------------------------------------------
    // Analysis
    // ------------------------------------------------------------------------

    /// Analyse the test data and produce findings, most severe first.
    ///
    /// Findings from the guided steps are only included for steps that ran;
    /// everything else is derived from the continuous tests and can be
    /// requested at any time.
    pub fn analyze(&self, ctx: &AnalysisContext<'_>) -> Vec<Finding> {
        let mut findings = Vec::new();
        let releases = self.input_source.has_release_events();
        let main = ctx.input.main_keyboard(ctx.keyboards);
        let link = main.map(|k| k.id.link).unwrap_or_default();

        // --- Connection ---------------------------------------------------
        findings.extend(disconnect_finding(
            ctx.keyboard_disconnects,
            ctx.disconnected_devices,
        ));
        findings.extend(input_path_finding(self.input_source, main, ctx.input));
        if let Some(main) = main.filter(|_| self.state != AutoTestState::Idle) {
            // Keys that registered, or that do not count as missing any more
            let mut elsewhere = ctx.input.elsewhere.clone();
            elsewhere.retain(|k| self.seen_keys.contains(k) || self.expected_keys.contains(k));
            // Keys that did not register, and why pressing them did not help
            let mut foreign: Vec<KeyCode> = ctx.input.foreign.iter().copied().collect();
            foreign.retain(|k| {
                self.sweep_ended.is_some()
                    && self.expected_keys.contains(k)
                    && !self.seen_keys.contains(k)
                    && ctx.input.foreign_presses.contains_key(k)
            });
            foreign.sort_by_key(|k| reading_order(*k));
            findings.extend(two_keyboards_finding(main, ctx, &elsewhere, &foreign));
        }

        // --- Input source limitations -------------------------------------
        if !releases {
            // A limitation of the setup, not of the keyboard.
            findings.push(Finding::new(
                Severity::Info,
                "Limited capture",
                "Terminal reports key presses only",
                "Releases are synthesized, so hold, rollover, stuck-key, bounce and \
                 chatter checks are skipped.",
                // (What to do about keys that only reach the terminal is said
                // with the finding on the input path)
                match (ctx.input.raw_input_advice(), ctx.input.release_advice()) {
                    (_, release)
                        if !cfg!(target_os = "linux")
                            || ctx.input.no_raw_input == Some(NoRawInput::OnlyTerminal) =>
                    {
                        release.to_string()
                    }
                    // The simplest way out first
                    (raw, release) if ctx.input.multiplexer => format!("{release} {raw}"),
                    (raw, release) => format!("{raw} {release}"),
                },
            ));
        }

        // --- Idle step: phantom input -------------------------------------
        match self.outcome_of(StepKind::Idle) {
            Some(StepOutcome::Passed | StepOutcome::TimedOut) => {
                findings.extend(phantom_finding(&self.phantom_events));
            }
            Some(StepOutcome::Aborted) => {
                // Stopped before the step ran its course, usually with
                // Ctrl+C: the Ctrl (and with evdev the C) pressed for it is
                // read before the terminal delivers the chord. Keys still down
                // when the run stopped are that gesture; anything earlier is
                // noted, not judged.
                let down = keys_left_down(&self.phantom_events);
                let earlier: Vec<KeyCode> = self
                    .phantom_events
                    .iter()
                    .map(|(k, _)| *k)
                    .filter(|k| !down.contains(k))
                    .collect();
                if !earlier.is_empty() {
                    findings.push(
                        Finding::new(
                            Severity::Info,
                            "Phantom input",
                            format!(
                                "{} event(s) before the idle check was stopped (not judged)",
                                earlier.len()
                            ),
                            format!("Keys: {}", key_list(earlier.iter().copied())),
                            "Run the auto test again with hands off the keyboard for the idle \
                             check.",
                        )
                        .about(earlier),
                    );
                }
            }
            _ => {}
        }

        // --- Sweep step: dead and untested keys ----------------------------
        if let Some(outcome) = self.outcome_of(StepKind::Sweep) {
            // A key held down through the sweep (jammed, or down since
            // before the run) cannot send a new press, but it did register:
            // it is a stuck key or a long hold, not dead. Neither is a key
            // passed over in the sweep that registered in a later step, or
            // when the user tried it again after the run.
            let held_down: HashSet<KeyCode> = ctx
                .stickiness
                .flagged_keys()
                .into_iter()
                .map(|(k, _, _)| k)
                .filter(|k| self.vouched_for(*k, ctx.input))
                .collect();
            let mut registered = self.working_keys(ctx.keyboard_state, ctx.input);
            registered.extend(&held_down);
            for key in self.unproven_keys() {
                registered.remove(&key);
            }
            let coverage = self.coverage_knowing(&registered);
            let other_keys = self.other_keys();
            let pad = self.size == FormFactor::Pad;
            if !other_keys.is_empty() && !pad {
                findings.push(
                    Finding::new(
                        Severity::Info,
                        "Other keys",
                        format!("{} more key(s) registered in the sweep", other_keys.len()),
                        format!("Keys: {}", key_list(other_keys.iter().copied())),
                        "",
                    )
                    .about(other_keys.iter().copied()),
                );
            }
            let late: Vec<KeyCode> = coverage
                .iter()
                .flat_map(|c| c.required.iter().chain(&c.may_lack))
                .copied()
                .filter(|k| registered.contains(k))
                .collect();
            // These did not register themselves, but they are not dead for
            // certain either
            let mut borrowed = Vec::new();
            if self.input_source == InputSource::Evdev {
                borrowed = self.keys_only_in_chords(ctx.input);
                registered.extend(&borrowed);
            }
            findings.extend(shortcut_key_findings(&self.sweep_chords, &borrowed));
            let judged = !self.keyboard_gone
                && (!matches!(outcome, StepOutcome::Skipped | StepOutcome::Aborted)
                    || coverage.iter().any(|c| c.swept()));
            findings.extend(borrowed_keys_finding(borrowed, &self.sweep_chords, judged));
            // Where all that arrived is characters of an unknown layout, the
            // keys do work, and the finding on that says all there is to say
            let untraced = self.untraced_finding();
            if untraced.is_none() || self.checked_keys() > 0 {
                findings.extend(sweep_findings(&Sweep {
                    source: self.input_source,
                    outcome,
                    size: self.size,
                    coverage: &coverage,
                    others: &other_keys,
                    chords: &self.sweep_chords,
                    others_seen: !other_keys.is_empty() || !self.sweep_chords.is_empty(),
                    seen: &self.seen_keys,
                    registered: &registered,
                    late: &late,
                    keys: &self.terminal_keys,
                    input: ctx.input,
                    main,
                    // Too many keys missing at once, and nothing since: not
                    // that many switches. (Keys pressed later do not make it
                    // a few.)
                    silence: self
                        .silence_at_sweep_end(ctx.input)
                        .filter(|_| !few_missing(&coverage, &held_down)),
                    keyboard_gone: self.keyboard_gone,
                }));
            }
            // Pressing the key would have corrected the guess; a dead one
            // goes unnoticed unless the user is told to look for it
            let main_block = coverage
                .iter()
                .any(|c| c.section == KeySection::Main && c.verified > 0);
            if let Some(layout) = self.guessed_layout.filter(|l| !l.has_iso_key()) {
                let iso_key = KeyCode(86);
                let registered = registered.contains(&iso_key) || self.seen_keys.contains(&iso_key);
                if self.input_source == InputSource::Evdev && main_block && !registered {
                    findings.push(Finding::new(
                        Severity::Info,
                        "Not checked",
                        format!(
                            "The key between left Shift and {}, if there is one",
                            key_name(KeyCode(44))
                        ),
                        format!(
                            "The keyboard was taken for {}, which has none, and no such key \
                             registered.",
                            layout.name()
                        ),
                        "If your keyboard has one and you pressed it, it is dead. Settings has \
                         the layout to expect.",
                    ));
                }
            }
            let unreportable = self.unreportable_keys();
            if !unreportable.is_empty() {
                findings.push(
                    Finding::new(
                        Severity::Info,
                        "Not checked",
                        format!(
                            "{} key(s) cannot be checked via {}",
                            unreportable.len(),
                            self.input_source.name()
                        ),
                        format!("Keys: {}", key_list(unreportable.iter().copied())),
                        unreportable_advice(self.input_source, ctx.input),
                    )
                    .about(unreportable),
                );
            }
        }
        findings.extend(self.untraced_finding());

        // Keys that came up slowly each time, however slowly: the worse the
        // spring, the less it is a long hold. (One that is down now is stuck.)
        let mut slow = match self.outcome_of(StepKind::Sweep) {
            Some(_) => self.slow_releases(),
            None => Vec::new(),
        };
        let stuck = ctx.stickiness.stuck_keys();
        slow.retain(|(k, _)| !stuck.iter().any(|(s, _)| s == k));

        // --- Stuck keys (continuous) --------------------------------------
        // Only a key that is *still* down past the threshold is stuck; one
        // that was held long and then released is a normal long hold. The
        // hold and rollover steps ask the user to hold keys, so keys held
        // during them are not judged until the step is over. (A key merely
        // down right now, below the threshold, is someone holding it: a
        // sweep key held into the next step, the Ctrl of Ctrl+C.)
        if releases {
            let threshold = ctx.stickiness.threshold();
            let holding_on_purpose = matches!(
                self.current_step(),
                Some(StepKind::Hold | StepKind::Rollover)
            );
            if !stuck.is_empty() && !holding_on_purpose {
                let detail = stuck
                    .iter()
                    .map(|(k, held)| {
                        // Which keyboard, if there is a choice
                        let on = match ctx.input.held_on.get(k) {
                            Some(name) if ctx.input.attached.len() > 1 => format!(" on {name}"),
                            _ => String::new(),
                        };
                        format!("{}{} ({:.1}s)", key_name(*k), on, held.as_secs_f64())
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                findings.push(
                    Finding::new(
                        Severity::Critical,
                        "Stuck key",
                        format!(
                            "{} key(s) held down for more than {} ms",
                            stuck.len(),
                            threshold.as_millis()
                        ),
                        detail,
                        "If you are not holding it, the key is stuck: remove the keycap and \
                         clean the switch. If it persists, the switch or controller is faulty.",
                    )
                    .about(stuck.iter().map(|(k, _)| *k)),
                );
            }
            // Holds that ended in a release (a key that is down again now is
            // judged above, not listed twice, and one that is slow to come up
            // below)
            let mut long_holds: Vec<(KeyCode, Duration, u32)> = ctx
                .stickiness
                .long_holds()
                .into_iter()
                .filter(|(k, _, _)| !stuck.iter().any(|(s, _)| s == k))
                .filter(|(k, _, _)| !slow.iter().any(|(s, _)| s == k))
                .collect();
            if !long_holds.is_empty() {
                long_holds.sort_by_key(|(k, longest, _)| (std::cmp::Reverse(*longest), k.0));
                let detail = long_holds
                    .iter()
                    .map(|(k, longest, n)| {
                        format!(
                            "{} ({}x, longest {:.1}s)",
                            key_name(*k),
                            n,
                            longest.as_secs_f64()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                findings.push(
                    Finding::new(
                        Severity::Info,
                        "Long hold",
                        format!(
                            "{} key(s) were held past the stuck-key threshold, then released",
                            long_holds.len()
                        ),
                        detail,
                        "Normal if you were holding them. If a key stayed down after you let \
                         go, it is sticking: watch it in the Sticky view.",
                    )
                    .about(long_holds.iter().map(|(k, _, _)| *k)),
                );
            }
        }

        // --- Sweep step: keys slow to come up -------------------------------
        findings.extend(slow_release_finding(&slow));

        // --- Bounce / chatter (continuous) --------------------------------
        // Both need kernel timestamps: a terminal stamps events when the app
        // reads them, so a press and release read in one burst look like a
        // bounce (e.g. over SSH or while the app is busy drawing).
        if self.input_source.has_precise_timestamps() {
            findings.extend(bounce_finding(&ctx.hold_release.bounces(), link));
            findings.extend(short_tap_finding(&ctx.hold_release.short_taps()));
        } else {
            if self.step_was_run(StepKind::RapidTap) && !self.tap_runs.is_empty() {
                findings.push(Finding::new(
                    Severity::Info,
                    "Key chatter",
                    "Chatter and bounce cannot be measured with terminal input",
                    "Terminal timestamps are taken when the app reads the event, so a \
                     switch firing twice cannot be told from a fast tap.",
                    if cfg!(target_os = "linux") {
                        ctx.input.raw_input_advice()
                    } else {
                        ""
                    },
                ));
            }
        }

        // --- Hold step ----------------------------------------------------
        // A dropout of a few ms is among the bounces above
        let bounced = ctx.hold_release.bouncy_keys();
        let bounced = |key: &KeyCode| {
            self.input_source.has_precise_timestamps() && bounced.iter().any(|(k, _)| k == key)
        };
        let dropouts: Vec<(KeyCode, Dropouts)> = self
            .hold_dropouts
            .iter()
            .filter(|(k, _)| !bounced(k))
            .map(|(k, d)| (*k, *d))
            .collect();
        if let Some(finding) = dropout_finding(dropouts, link) {
            findings.push(finding);
        } else {
            match (self.outcome_of(StepKind::Hold), self.longest_hold) {
                (Some(StepOutcome::Passed | StepOutcome::TimedOut), Some((key, held))) => {
                    if !self.hold_dropouts.contains_key(&key) {
                        findings.push(Finding::new(
                            Severity::Info,
                            "Hold/release",
                            "Key hold and release reported correctly",
                            format!("{} held for {:.2}s", key_name(key), held.as_secs_f64()),
                            "",
                        ));
                    }
                }
                (Some(StepOutcome::TimedOut), None) => findings.push(hold_timeout_finding(
                    self.input_source,
                    self.hold_pressed,
                    self.releases_seen,
                )),
                _ => {}
            }
        }

        // --- Rollover -----------------------------------------------------
        findings.extend(rollover_finding(
            self.outcome_of(StepKind::Rollover),
            &RolloverAttempts {
                step: &self.rollover,
                asked: self.rollover_keys(),
                asked_got: &self.rollover_asked_got,
                target: self.rollover_target(),
                pad: self.is_pad(),
            },
        ));
        if ctx.rollover.ghost_count() > 0 {
            findings.push(Finding::new(
                Severity::Critical,
                "Ghosting",
                format!("{} ghost key event(s) detected", ctx.rollover.ghost_count()),
                "Keys registered that were not pressed while several others were held.",
                "This is a keyboard matrix limitation; avoid the affected combinations \
                 or use a keyboard with anti-ghosting.",
            ));
        } else if self.step_was_run(StepKind::Rollover) {
            // Nothing tells the rollover test which keys are really held, so
            // a ghost is indistinguishable from a press: say so, not "none".
            findings.push(Finding::new(
                Severity::Info,
                "Ghosting",
                "Not measured",
                "A ghost key arrives as an ordinary key press, so it cannot be told \
                 apart automatically.",
                "While holding several keys, watch the keyboard view: a key that lights \
                 up without being pressed is a ghost.",
            ));
        }

        // --- Polling / timing --------------------------------------------
        if self.input_source.has_precise_timestamps() {
            // (The Polling view words it the same way)
            if let Some(timing) = ctx.polling.report_timing() {
                findings.push(Finding::new(
                    Severity::Info,
                    "Polling rate",
                    timing.title,
                    timing.detail,
                    timing.advice,
                ));
            }
        } else if self.step_was_run(StepKind::RapidTap) && !self.tap_runs.is_empty() {
            findings.push(Finding::new(
                Severity::Info,
                "Polling rate",
                "Polling rate cannot be inferred from terminal input",
                "Terminal timestamps carry too much jitter for quantization analysis.",
                "Use the evdev input path (Linux) for a polling-rate estimate.",
            ));
        }
        let taps = self
            .rapid_taps()
            .filter(|_| self.step_was_run(StepKind::RapidTap));
        if let Some(taps) = taps {
            let span = taps.last.saturating_duration_since(taps.first);
            let title = match tap_rate(taps.count, span) {
                Some(rate) => format!(
                    "{} presses in {:.1}s ({:.1} per second)",
                    taps.count,
                    span.as_secs_f64(),
                    rate
                ),
                None => format!("{} press(es), too few to measure a rate", taps.count),
            };
            let tapped = format!("Key tapped: {}.", key_name(taps.key));
            findings.push(Finding::new(
                Severity::Info,
                "Rapid tap",
                title,
                if self.input_source.has_precise_timestamps() {
                    tapped
                } else if self.input_source.has_release_events() {
                    // Every tap is counted (each has its release), but each
                    // is stamped when it was read.
                    format!(
                        "{tapped} Timed from when the terminal delivered the taps, so the \
                         rate is approximate."
                    )
                } else {
                    // Without releases the terminal listener tells taps from
                    // autorepeat by their timing alone: taps resuming faster
                    // than ~8 per second after a 0.2-2 s pause read as a held
                    // key's autorepeat (as fast as some repeat rates) and are
                    // not counted.
                    format!(
                        "{tapped} Without key releases taps are told from a held key's \
                         autorepeat by their timing: fast taps after a pause can be missed, \
                         so the count and the rate are approximate."
                    )
                },
                if self.input_source.has_release_events() {
                    "If you are sure you tapped it more often than that, the switch misses \
                     presses: clean or replace it."
                } else {
                    ""
                },
            ));
        }

        // --- Shortcuts / OEM / virtual ------------------------------------
        if ctx.shortcuts.conflict_count() > 0 {
            findings.push(Finding::new(
                Severity::Info,
                "Shortcuts",
                format!(
                    "{} known system shortcut combo(s) were pressed",
                    ctx.shortcuts.conflict_count()
                ),
                "The desktop or terminal may have intercepted them before this app.",
                "See the Shortcuts view for the combinations.",
            ));
        }
        let unknown = ctx.oem_keys.detected_unknown();
        if !unknown.is_empty() {
            let detail = unknown
                .iter()
                .map(|(key, n)| format!("{} ({}x)", key_name(*key), n))
                .collect::<Vec<_>>()
                .join(", ");
            findings.push(
                Finding::new(
                    Severity::Info,
                    "Unnamed keys",
                    format!("{} key(s) this program has no name for", unknown.len()),
                    detail,
                    "The keys work. If one of them is your Fn key, press it in the OEM/FN view \
                 and then a, and it counts as Fn.",
                )
                .about(unknown.iter().map(|(key, _)| *key)),
            );
        }
        match ctx.virtual_detect.diagnostic() {
            DiagnosticResult::HardwareIssue => findings.push(Finding::new(
                Severity::Critical,
                "Hardware",
                "Virtual keys work but physical keys do not",
                "Software path is fine; the keyboard hardware or its connection is at fault.",
                "Try another USB port/cable or keyboard.",
            )),
            DiagnosticResult::SoftwareIssue => findings.push(Finding::new(
                Severity::Warning,
                "Software",
                "Neither physical nor virtual keys were received",
                "Points at a driver, permission or focus problem rather than the keyboard.",
                "Check input permissions and that this window has focus.",
            )),
            _ => {}
        }

        // --- Nothing wrong? -----------------------------------------------
        if !findings.iter().any(Finding::is_issue) {
            let scope = if self.state == AutoTestState::Complete {
                self.clean_run_summary()
            } else if self.presses_during_run > 0
                || ctx.keyboard_state.total_events() > 0
                || self.untraced().is_some()
            {
                "No issues detected so far".to_string()
            } else {
                "No input yet".to_string()
            };
            findings.insert(
                0,
                Finding::new(
                    Severity::Info,
                    "Summary",
                    scope,
                    format!(
                        "{} events analysed via {}.",
                        ctx.keyboard_state.total_events(),
                        self.input_source.name()
                    ),
                    "",
                ),
            );
        }

        findings.sort_by_key(|f| std::cmp::Reverse(f.severity));
        findings
    }

    /// Characters that arrived but are on no key of the layout, if any: a
    /// limitation of the setup, not of the keyboard.
    fn untraced_finding(&self) -> Option<Finding> {
        let (chars, presses) = self.untraced()?;
        let layout = self.terminal_keys.legend().name;
        Some(Finding::new(
            Severity::Info,
            "Layout",
            format!("{presses} key press(es) could not be traced to a key: {chars}"),
            format!(
                "No key of the {layout} layout types that, with or without Shift, so these \
                 presses are in no count and no check."
            ),
            match self.layout_advice() {
                Some(advice) => format!(
                    "The keyboard types another layout, so only the keys that are the same on \
                     both were checked: {advice}."
                ),
                None if self
                    .terminal_keys
                    .unplaced()
                    .0
                    .iter()
                    .any(|c| is_other_script(*c)) =>
                {
                    "They were typed while another layout was switched on, and are missing from \
                     the checks: press those keys again."
                        .to_string()
                }
                None => format!(
                    "Characters typed with AltGr, or right after an accent key (^ ´ `), cannot \
                     be traced: press that key again by itself. If that does not help, {}.",
                    match self.terminal_keys.trust() {
                        trust if trust.no_table.is_empty() => {
                            "choose your layout in Settings (Key Labels)"
                        }
                        trust => switch_to_us(trust),
                    }
                ),
            },
        ))
    }

    /// The characters that could not be traced to a key, for display, and how
    /// many key presses typed them.
    fn untraced(&self) -> Option<(String, u32)> {
        const LISTED: usize = 12;
        if self.input_source == InputSource::Evdev {
            return None;
        }
        let (chars, presses) = self.terminal_keys.unplaced();
        if chars.is_empty() {
            return None;
        }
        let mut list: Vec<String> = chars.iter().take(LISTED).map(char::to_string).collect();
        if chars.len() > LISTED {
            list.push("...".to_string());
        }
        Some((list.join(" "), presses))
    }

    /// How to tell the program the layout, once something typed shows that it
    /// has the wrong one.
    pub fn layout_advice(&self) -> Option<String> {
        let c = self.terminal_keys.stray_char()?;
        let types = |l: &&'static Legend| l.key_for_char(c, None).is_some();
        let trust = self.terminal_keys.trust();
        // Settings has the layouts that keyboards are sold with. (A layout
        // that is known to fit none would be wrong again)
        Some(if let Some(id) = trust.no_table.first() {
            format!(
                "{} (this program does not know the layout {id})",
                switch_to_us(trust)
            )
        } else if Legend::printed().any(|l| types(&l)) {
            "choose your layout in Settings (Key Labels)".to_string()
        } else if let Some(legend) = Legend::known().find(types) {
            format!(
                "restart with --legends and your layout ({} for {})",
                legend.id(),
                legend.name
            )
        } else {
            switch_to_us(trust).to_string()
        })
    }

    /// The row on characters that could not be traced to a key, for the
    /// Dashboard and the sweep.
    pub fn untraced_row(&self) -> Option<TestResult> {
        let (chars, presses) = self.untraced()?;
        let layout = self.terminal_keys.legend().name;
        let mut value = format!("{chars} - on no {layout} key ({presses} pressed)");
        if let Some(advice) = self.layout_advice() {
            value.push_str(&format!(": {advice}"));
        }
        Some(TestResult::new("Not traced", value, ResultStatus::Warning))
    }

    /// The sweep's progress: a row per section, and when it ends.
    fn sweep_rows(&self, now: Instant) -> Vec<TestResult> {
        let mut rows = Vec::new();
        if self.size == FormFactor::Pad {
            rows.push(TestResult::info(
                "Checked",
                match self.checked_keys() {
                    0 => "no key yet".to_string(),
                    n => format!(
                        "{n} key(s): {}",
                        pad_keys(&self.other_keys(), &self.sweep_chords)
                    ),
                },
            ));
        }
        for section in self.coverage() {
            if section.section == KeySection::Numpad && self.numpad_looks_like_main_block() {
                rows.push(TestResult::info(
                    section.section.name(),
                    "not checkable here: this terminal reports its keys as the main block's",
                ));
                continue;
            }
            if section.checkable == 0 {
                continue;
            }
            let label = section.section.name();
            let count = format!("{} / {}", section.verified, section.checkable);
            if section.verified == 0 && !section.expected {
                rows.push(TestResult::info(
                    label,
                    "press any of its keys if you have it",
                ));
                continue;
            }
            let missing = section.required.len() + section.may_lack.len();
            let value = if missing == 0 {
                count
            } else if !section.listed() {
                format!("{count}  ({missing} to go)")
            } else if section.required.is_empty() && missing > LISTED {
                format!("{count}  ({missing} to go, if you have them)")
            } else if section.required.is_empty() {
                format!(
                    "{count}  if you have them: {}",
                    key_list(section.may_lack.iter().copied())
                )
            } else if missing > LISTED {
                format!(
                    "{count}  missing: {}, and {} that many keyboards do not have",
                    key_list(section.required.iter().copied()),
                    section.may_lack.len()
                )
            } else {
                let keys = section.required.iter().chain(&section.may_lack);
                format!("{count}  missing: {}", key_list(keys.copied()))
            };
            rows.push(TestResult::new(
                label,
                value,
                if section.required.is_empty() {
                    ResultStatus::Ok
                } else {
                    ResultStatus::Info
                },
            ));
        }
        // (Terminals report nothing while another window has the focus)
        let windows_key = [keymap::KEY_LSUPER, keymap::KEY_RSUPER];
        if self.input_source != InputSource::Evdev
            && !cfg!(target_os = "macos")
            && self.can_report(keymap::KEY_LSUPER)
            && !windows_key.iter().any(|k| self.seen_keys.contains(k))
        {
            rows.push(TestResult::info(
                "Windows key",
                "press it last: the menu it opens takes the keyboard away from this window",
            ));
        }
        let heard = self
            .step_started
            .max(self.sweep_last_press.map(|(_, at)| at))
            .max(self.sweep_progress_at);
        let quiet = heard.map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
        if quiet >= QUIET_HINT
            && (self.checked_keys() == 0 || !few_missing(&self.coverage(), &HashSet::new()))
        {
            rows.push(TestResult::warning(
                "No input",
                format!(
                    "for {}s - if you are pressing keys, check the keyboard's cable or battery{}",
                    quiet.as_secs(),
                    if self.checked_keys() == 0 {
                        ""
                    } else {
                        "; if it has no more keys, press Ctrl+N"
                    }
                ),
            ));
        }
        let together = self.keys_only_in_chords(&InputPath::default());
        if !together.is_empty() {
            rows.push(TestResult::info(
                "Arrived together",
                format!("{}: press each by itself", key_list(together.into_iter())),
            ));
        }
        if let Some((key, taps)) = self.slow_releases().first() {
            rows.push(TestResult::info(
                "Came up slowly",
                format!(
                    "{} ({:.1} s): tap it again to check",
                    key_name(*key),
                    taps.shortest.as_secs_f64()
                ),
            ));
        }
        rows.push(TestResult::info(
            "Ends",
            match self.sweep_settles_at() {
                Some(at) => format!(
                    "in {}s, unless you press another key not checked yet",
                    at.saturating_duration_since(now).as_secs()
                ),
                None if self.size == FormFactor::Pad => {
                    format!("{} s after the last key", SWEEP_SETTLE.as_secs())
                }
                None => "when every key is checked, or press Ctrl+N if some do nothing".to_string(),
            },
        ));
        rows.extend(self.untraced_row());
        let unreportable = self.unreportable_keys().len();
        if unreportable > 0 {
            rows.push(TestResult::info(
                "Not checkable",
                format!("{unreportable} keys via {}", self.input_source.name()),
            ));
        }
        rows
    }

    /// The steps of a finished run the user skipped: "complete" would claim
    /// too much then.
    pub fn skipped_steps(&self) -> Vec<StepKind> {
        self.outcomes
            .iter()
            .filter(|(_, outcome)| *outcome == StepOutcome::Skipped)
            .map(|(step, _)| *step)
            .collect()
    }

    /// How a run with these `findings` is shown: that there are none is good
    /// news only once every step ran and keys were checked.
    pub fn verdict_status(&self, findings: &[Finding]) -> ResultStatus {
        let tested =
            self.is_complete() && self.checked_keys() > 0 && self.skipped_steps().is_empty();
        match issues_status(findings) {
            ResultStatus::Ok if !tested => ResultStatus::Info,
            status => status,
        }
    }

    /// The verdict on a complete run without issues: what it covers.
    pub fn clean_run_summary(&self) -> String {
        let verified = self.checked_keys();
        let skipped = self.skipped_steps();
        if !skipped.is_empty() {
            let steps: Vec<&str> = skipped.iter().map(StepKind::title).collect();
            let checked = match verified {
                0 => "No issues detected, but no key was checked in the sweep, and".to_string(),
                n => format!("No issues detected in the {n} keys checked, but"),
            };
            return format!(
                "{checked} the test is not complete: skipped {}",
                steps.join(", ")
            );
        }
        if verified == 0 {
            // None that could be checked: the run says nothing about the keys
            return "Auto test complete: no issues detected, but no key was checked in the sweep"
                .to_string();
        }
        format!("Auto test complete: no issues detected in the {verified} keys checked")
    }

    /// Render the auto-test view: status, current instruction and findings.
    pub fn results(&self, findings: &[Finding]) -> Vec<TestResult> {
        let mut rows = Vec::new();
        rows.push(TestResult::info("--- Auto Test ---", ""));

        match self.state {
            AutoTestState::Idle => {
                rows.push(TestResult::info(
                    "Status",
                    "Not started - press A to run the automatic diagnostic",
                ));
                rows.push(TestResult::info(
                    "What it does",
                    "Idle check, key sweep, hold, rollover, rapid tap, then a report",
                ));
                rows.push(TestResult::info("Input source", self.input_source.name()));
            }
            AutoTestState::Running => {
                let step = self.current_step().unwrap_or(StepKind::Idle);
                rows.push(TestResult::new(
                    "Status",
                    format!(
                        "Running step {}/{}: {}",
                        self.current + 1,
                        self.steps.len(),
                        step.title()
                    ),
                    ResultStatus::Ok,
                ));
                rows.push(TestResult::new(
                    "Do this",
                    self.instruction(step),
                    ResultStatus::Warning,
                ));
                let remaining = self
                    .step_deadline(step)
                    .map(|d| d.saturating_duration_since(Instant::now()))
                    .unwrap_or_default()
                    // (There is something left until the step ends)
                    .as_millis()
                    .div_ceil(1000);
                rows.push(TestResult::info(
                    "Progress",
                    format!(
                        "{} {:>3.0}%  ({}s left in step)",
                        progress_bar(self.step_fraction(step), 20),
                        self.step_fraction(step) * 100.0,
                        remaining
                    ),
                ));
                match step {
                    StepKind::Idle => rows.push(TestResult::info(
                        "Phantom events",
                        format!("{}", self.phantom_events.len()),
                    )),
                    StepKind::Sweep => rows.extend(self.sweep_rows(Instant::now())),
                    StepKind::Hold => rows.push(TestResult::info(
                        "Longest hold",
                        match self.longest_hold {
                            Some((k, d)) => {
                                format!("{} {:.2}s", key_name(k), d.as_secs_f64())
                            }
                            None => format!("none yet (need {} ms)", MIN_HOLD.as_millis()),
                        },
                    )),
                    StepKind::Rollover => {
                        let most = self.rollover.max_keys();
                        rows.push(TestResult::info(
                            "Keys held",
                            format!(
                                "{} now, most {most} ({})",
                                self.rollover.held_keys().len(),
                                if most < self.rollover_target() {
                                    format!("hold {} or more", self.rollover_target())
                                } else {
                                    format!(
                                        "try again with more, or let go for {} s",
                                        ROLLOVER_GRACE.as_secs()
                                    )
                                }
                            ),
                        ));
                        if most > 0 {
                            rows.push(TestResult::info(
                                "Registered",
                                key_list(self.rollover.peak_keys().iter().copied()),
                            ));
                        }
                        if self.rollover.peak_modifiers() > 0 {
                            rows.push(TestResult::info(
                                "Not counted",
                                format!("{} modifier(s)", self.rollover.peak_modifiers()),
                            ));
                        }
                    }
                    StepKind::RapidTap => rows.push(TestResult::info(
                        "Presses",
                        match self.rapid_taps() {
                            None => "waiting for first tap".to_string(),
                            Some(t) if self.input_source.has_release_events() => {
                                format!("{} of {}", t.count, key_name(t.key))
                            }
                            // Taps told from autorepeat by timing alone
                            Some(t) => format!("{} (approximate: no key releases)", t.count),
                        },
                    )),
                }
                rows.push(TestResult::info(
                    "Controls",
                    "Ctrl+N skip step  |  Ctrl+C abort",
                ));
            }
            AutoTestState::Complete | AutoTestState::Aborted => {
                let issues = findings.iter().filter(|f| f.is_issue()).count();
                let label = match self.skipped_steps().len() {
                    _ if self.state == AutoTestState::Aborted => "Aborted".to_string(),
                    0 => "Complete".to_string(),
                    n => format!("Over, {n} step(s) skipped,"),
                };
                let status = self.verdict_status(findings);
                let duration = match (self.started_at, self.finished_at) {
                    (Some(s), Some(f)) => f.saturating_duration_since(s).as_secs(),
                    _ => 0,
                };
                rows.push(TestResult::new(
                    "Status",
                    format!(
                        "{} in {}s - {} issue(s) found. Press A to run again, e to export.",
                        label, duration, issues
                    ),
                    status,
                ));
                let steps = self
                    .outcomes
                    .iter()
                    .map(|(s, o)| {
                        format!(
                            "{} {}",
                            s.title(),
                            match o {
                                // It ran its course, which is no pass
                                StepOutcome::Passed
                                    if *s == StepKind::Idle && !self.phantom_events.is_empty() =>
                                {
                                    "! (keys arrived)"
                                }
                                StepOutcome::Passed => "✓",
                                StepOutcome::TimedOut => "timed out",
                                StepOutcome::Skipped => "skipped",
                                StepOutcome::Unsupported => "n/a",
                                StepOutcome::Aborted => "aborted",
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                rows.push(TestResult::info("Steps", steps));
            }
        }

        rows.push(TestResult::info("", ""));
        rows.push(TestResult::info("--- Findings ---", ""));
        if findings.is_empty() {
            rows.push(TestResult::info("Findings", "none yet"));
        }
        for finding in findings {
            rows.extend(finding.to_results());
        }
        rows
    }
}

/// How much of a section the sweep has verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionCoverage {
    pub section: KeySection,
    /// The keyboard is known to have the section, even without a key of it
    /// having registered
    pub expected: bool,
    /// It looks as if the keyboard did not send such keys after all: the main
    /// block of a numpad, a function row that sends media keys
    pub doubtful: bool,
    /// Keys of it the input source can report
    pub checkable: usize,
    /// Keys of it that registered
    pub verified: usize,
    /// Missing keys that every keyboard with the section has
    pub required: Vec<KeyCode>,
    /// Missing keys that a healthy keyboard may lack
    pub may_lack: Vec<KeyCode>,
}

impl SectionCoverage {
    /// Whether enough of the section registered to take the user as having
    /// gone through it, so that what is missing says something.
    fn swept(&self) -> bool {
        self.verified > 0 && self.verified * 3 >= self.checkable
    }

    /// Whether the sweep view lists the missing keys by name.
    fn listed(&self) -> bool {
        self.required.len() <= LISTED
    }

    /// Whether the user, leaving the sweep, has given up on the `missing`
    /// keys: there are but one or two, or most of the section registered and
    /// the view listed the rest (`by_choice` is whether the user left it with
    /// the key the view names for that). With more to go they had just not
    /// come to them, as with a whole row after the last key `seen`.
    fn given_up(&self, missing: &[KeyCode], by_choice: bool, seen: &HashSet<KeyCode>) -> bool {
        // Keys in a row: fewer where most of the section may be missing (40%)
        let row = if self.may_lack.len() * 3 > self.checkable {
            7
        } else {
            12
        };
        let last = missing.iter().map(|k| reading_order(*k)).max();
        let went_past = || {
            let in_section = seen.iter().filter(|k| section_of(**k) == self.section);
            in_section.map(|k| reading_order(*k)).max() > last
        };
        self.swept()
            && (missing.len() <= self.a_few()
                || (by_choice
                    && self.listed()
                    && self.verified > self.required.len()
                    && (missing.len() < row || went_past())))
    }

    /// How many missing keys are few for a section of this size.
    fn a_few(&self) -> usize {
        (self.checkable / 10).max(2)
    }

    /// How many keys registered, in the sweep or later, if `missing` are
    /// those that never did.
    fn registered(&self, missing: &[KeyCode]) -> usize {
        let late = self.required.iter().filter(|k| !missing.contains(k));
        self.verified + late.count()
    }

    /// "Arrow keys: only 1 of 4 keys registered".
    fn title(&self, missing: &[KeyCode]) -> String {
        format!(
            "{}: {} of {} keys registered",
            self.section.name(),
            match self.registered(missing) {
                0 => "none".to_string(),
                n => format!("only {n}"),
            },
            self.checkable
        )
    }

    /// "61 of 62" for the coverage line.
    fn count(&self) -> String {
        format!(
            "{} {} of {}",
            self.section.name().to_lowercase(),
            self.verified,
            self.checkable
        )
    }
}

/// Keys the sweep expects for a layout: every key of every section.
pub fn expected_keys_for_layout(layout: KeyboardLayout) -> Vec<KeyCode> {
    key_plan(layout, true, FormFactor::Full)
        .into_iter()
        .flat_map(|s| s.keys)
        .collect()
}

/// Whether a healthy keyboard may well not have `key`, whatever its layout:
/// its absence from a sweep is mentioned, but is no issue. Caps Lock and the
/// left Windows key are on nearly every keyboard (a 40% one has no room for
/// Caps Lock), and so is Insert where there is a whole navigation block, and
/// Scroll Lock where there is Pause, and NumLock on a numpad of its own: a
/// missing one of those is an issue (worded as a condition). `missing` are all
/// that are.
fn absence_is_normal(key: KeyCode, size: FormFactor, missing: &[KeyCode]) -> bool {
    let whole_block = matches!(size, FormFactor::Full | FormFactor::Tkl);
    match key {
        CAPS_LOCK => size == FormFactor::Compact40,
        keymap::KEY_LSUPER | keymap::KEY_NUMLOCK => false,
        INSERT => !whole_block,
        SCROLL_LOCK => !whole_block || missing.contains(&PAUSE),
        PAUSE => !whole_block || missing.contains(&SCROLL_LOCK),
        _ => true,
    }
}

/// The key sweep as it ended, for [`sweep_findings`].
struct Sweep<'a> {
    source: InputSource,
    outcome: StepOutcome,
    /// The size of the keyboard, if it was chosen
    size: FormFactor,
    coverage: &'a [SectionCoverage],
    /// The keys that registered but are in no section of the plan
    others: &'a [KeyCode],
    /// The shortcuts that single keys sent
    chords: &'a [Chord],
    /// Whether keys registered that the sweep does not check
    others_seen: bool,
    /// The keys pressed in the sweep
    seen: &'a HashSet<KeyCode>,
    /// Keys that did register, though not as a press in the sweep: they were
    /// down throughout, or came later
    registered: &'a HashSet<KeyCode>,
    /// Those of them that the sweep asked for, by section
    late: &'a [KeyCode],
    /// Whether a terminal's characters tell for certain which digit and
    /// punctuation keys they came from
    /// Which keys the terminal's characters stand for, as far as known
    keys: &'a TerminalKeys,
    input: &'a InputPath,
    /// The keyboard under test, if known
    main: Option<&'a KeyboardUse>,
    /// How the sweep ended, if many keys were missing
    silence: Option<Silence>,
    /// The sweep was stopped because a keyboard went away
    keyboard_gone: bool,
}

/// NumLock and `/ * - +`: a macro pad that sends digits has none of them.
const NUMPAD_OPERATORS: [KeyCode; 5] = [
    KeyCode(69),
    KeyCode(98),
    KeyCode(55),
    KeyCode(74),
    KeyCode(78),
];

/// Findings on the sweep: keys that never registered, and what was checked.
///
/// Only evdev sees every key the keyboard sends, so only there is a missing
/// key evidence of a dead switch. Even then some keys are not on every
/// keyboard, and a step that was cut short says little about the keys it had
/// not come to. A section is judged once a third of it registered
/// ([`SectionCoverage::swept`]); of the others that were touched, or that the
/// keyboard has, the missing keys are named, so that none passes unmentioned.
fn sweep_findings(sweep: &Sweep) -> Vec<Finding> {
    let &Sweep {
        source,
        outcome,
        size,
        coverage,
        others,
        chords,
        others_seen,
        seen,
        registered,
        late,
        keys,
        input,
        main,
        silence,
        keyboard_gone,
    } = sweep;
    let mut findings = Vec::new();
    let cut_short = matches!(outcome, StepOutcome::Skipped | StepOutcome::Aborted);
    let alive = |keys: &[KeyCode]| -> Vec<KeyCode> {
        keys.iter()
            .copied()
            .filter(|k| !registered.contains(k))
            .collect()
    };
    let pad = size == FormFactor::Pad;
    if pad && others_seen {
        findings.push(pad_finding(source, others, chords));
        return findings;
    }
    let size_unknown = size == FormFactor::Auto;
    let verified: usize = coverage.iter().map(|c| c.verified).sum();
    if verified == 0 && (pad || coverage.iter().any(|c| c.checkable > 0)) {
        // Keys that other sizes have
        let standard = |k: &KeyCode| reading_order(*k).0 != usize::MAX;
        findings.push(if !size_unknown && others.iter().any(standard) {
            Finding::new(
                if cut_short {
                    Severity::Info
                } else {
                    Severity::Warning
                },
                "Not registered",
                "None of the keys to check registered, only others did",
                format!(
                    "The chosen size ({}) has none of the keys that registered.",
                    size.name()
                ),
                "Choose the size of your keyboard under Settings and run the auto test again. If \
                 the size is right and you pressed the keys, they do not work, or another \
                 keyboard is being read (see Input on the Dashboard).",
            )
        } else if others_seen {
            // Expected of a macro pad. If the size was set, the keyboard has
            // the keys that are missing.
            Finding::new(
                if cut_short || size_unknown {
                    Severity::Info
                } else {
                    Severity::Warning
                },
                "Not registered",
                "None of the standard keys registered, only others did",
                "No letter, digit, arrow or numpad key was seen.",
                "That is right for a macro pad. If your keyboard has such keys and you pressed \
                 them, they do not work, or another keyboard is being read (see Input on the \
                 Dashboard).",
            )
        } else if cut_short {
            Finding::new(
                Severity::Info,
                "Not tested",
                "The sweep was stopped before any key was pressed",
                "No key of the keyboard was checked.",
                "Run the auto test again and press every key once.",
            )
        } else {
            Finding::new(
                Severity::Warning,
                "Not registered",
                "No key registered in the sweep",
                if input.attached.is_empty() {
                    "Not one key press arrived while the sweep waited.".to_string()
                } else {
                    let names: Vec<String> =
                        input.attached.iter().map(|k| k.name.clone()).collect();
                    format!(
                        "Not one key press arrived while the sweep waited for: {}.",
                        names.join(", ")
                    )
                },
                format!(
                    "If you did press keys, they did not reach this program: check that the \
                     keyboard is connected and switched on, and that it is the one being read \
                     (see Input on the Dashboard). {}",
                    input.silent_keyboards().unwrap_or_default()
                )
                .trim_end(),
            )
        });
        return findings;
    }
    let silence =
        silence.filter(|_| source == InputSource::Evdev && outcome == StepOutcome::TimedOut);
    let link = main.map_or(Link::Unknown, |k| k.id.link);
    if let Some(silence) = silence.filter(|s| !s.broken) {
        let missing: Vec<KeyCode> = coverage
            .iter()
            .filter(|c| (c.expected || c.verified > 0) && !c.doubtful)
            .flat_map(|c| alive(&c.required))
            .collect();
        if !missing.is_empty() {
            findings.push(went_silent_finding(&silence, &missing, main, size));
        }
        findings.push(coverage_finding(coverage, verified, &[], late));
        return findings;
    }

    // F1-F12 may send media keys instead: on nearly every laptop, and
    // wherever such keys did arrive (one alone is a knob's or a button's)
    let laptop = size == FormFactor::Laptop || (size_unknown && link == Link::Internal);
    let media_keys = others.iter().filter(|k| replaces_function_key(**k)).count() > 1;
    // Neither a numpad nor a macro pad has the whole navigation block or a
    // laptop's media keys: the keyboard has a main block
    let more_than_a_pad = (laptop && media_keys)
        || (seen.contains(&INSERT) && (seen.contains(&SCROLL_LOCK) || seen.contains(&PAUSE)));
    let by_choice = outcome == StepOutcome::Skipped;
    // Keys of the main block that work, but typed another layout
    let untraced = match source {
        InputSource::Evdev => 0,
        _ => keys.unplaced().0.len(),
    };
    let swept = |c: &SectionCoverage| {
        c.swept() || (c.section == KeySection::Main && (c.verified + untraced) * 3 >= c.checkable)
    };
    let main_swept = coverage
        .iter()
        .any(|c| c.section == KeySection::Main && swept(c));
    // The keys that a pad with digits does without, but no numpad
    let numpad = |c: &&SectionCoverage| c.section == KeySection::Numpad && c.swept();
    let numpad = coverage.iter().find(numpad);
    let digits_only = numpad.is_some_and(|c| {
        let missing = |k| c.required.contains(k) || c.may_lack.contains(k);
        NUMPAD_OPERATORS.iter().all(missing)
    });
    // What it is if it has no main block
    let smallest = match numpad {
        Some(_) if !digits_only => FormFactor::Numpad,
        _ => FormFactor::Pad,
    };
    let mut dead = Vec::new();
    // Those and the ones that registered only after the sweep
    let mut missed: Vec<KeyCode> = Vec::new();
    let mut unusual = Vec::new();
    let mut not_reached = Vec::new();
    // Sections with a finding of their own
    let mut judged = Vec::new();
    for section in coverage {
        if section.verified == 0 && !section.expected {
            // The one key of the block that nearly every laptop has
            if section.section == KeySection::Navigation && laptop && !cut_short {
                unusual.extend(alive(&[DELETE]));
            }
            continue;
        }
        let required = alive(&section.required);
        let may_lack = alive(&section.may_lack);
        let media_row = section.section == KeySection::FunctionRow && (laptop || media_keys);
        // Left with nothing else to go: the keys of the section were given up
        // on, even if (nearly) all of them are missing. (The arrow keys on any
        // keyboard, another section on one that is known to have it)
        let only_this_left = by_choice
            && main_swept
            && (section.section == KeySection::Arrows
                || (section.expected && section.section != KeySection::Main))
            && coverage
                .iter()
                .filter(|c| c.section != section.section && (c.expected || c.verified > 0))
                .filter(|c| c.section != KeySection::FunctionRow || !media_keys)
                .all(|c| alive(&c.required).is_empty());
        let mut judge = |severity, missing: &[KeyCode]| {
            judged.push(section.section);
            findings.push(section_finding(severity, section, missing, size, smallest));
        };
        // (When the keyboard went away the user had not left anything)
        let given_up = !keyboard_gone && section.given_up(&required, by_choice, seen);
        if swept(section) && (!cut_short || given_up) {
            unusual.extend(may_lack);
            missed.extend(&section.required);
            if media_row && required.len() > section.a_few() {
                judge(Severity::Warning, &required);
            } else {
                dead.extend(required);
            }
        } else if cut_short && !only_this_left {
            not_reached.push((section, [required, may_lack].concat()));
        } else if !required.is_empty() {
            // (Of a main block that did nothing, Caps Lock is not worth a
            // finding of its own)
            if section.section != KeySection::Main {
                unusual.extend(may_lack);
            }
            let severity = if media_row {
                Severity::Info
            } else if section.expected {
                // On a keyboard of unknown size a main block nobody touched
                // means a numpad or a macro pad
                if (section.verified == 0 && size_unknown && !more_than_a_pad) || section.doubtful {
                    Severity::Info
                } else {
                    Severity::Warning
                }
            } else if section.section == KeySection::Arrows && main_swept {
                // No keyboard has just one of them
                Severity::Warning
            } else {
                // NumLock on a laptop, a few F keys on a layer
                Severity::Info
            };
            judge(severity, &required);
        } else {
            unusual.extend(may_lack);
        }
    }

    if source == InputSource::Evdev {
        if !dead.is_empty() {
            let doubt = if link == Link::Virtual {
                Some(Doubt::Remapped)
            } else if silence.is_some() && link.is_wireless() {
                Some(Doubt::LinkLost)
            } else {
                None
            };
            // Keys that a keyboard smaller than it was taken for does not
            // have. One with a function row or a numpad has digits
            let large = coverage.iter().any(|c| {
                matches!(c.section, KeySection::FunctionRow | KeySection::Numpad) && c.swept()
            });
            // (A digit that arrives after the sweep may be on a layer, or
            // from another keyboard: it makes no larger one of this)
            let only_numpad = coverage
                .iter()
                .all(|c| c.verified == 0 || c.doubtful || c.section == KeySection::Numpad);
            let smaller = smaller_size(&missed)
                .or_else(|| (only_numpad && digits_only).then(|| (FormFactor::Pad, missed.clone())))
                .filter(|(smaller, _)| {
                    let chosen_too_large = match size {
                        FormFactor::Auto | FormFactor::Compact60 => {
                            *smaller == FormFactor::Pad || !large
                        }
                        // Half of a split one
                        FormFactor::Compact40 => *smaller == FormFactor::Pad,
                        _ => false,
                    };
                    chosen_too_large && !cut_short
                })
                .map(|(smaller, mut lacked)| {
                    lacked.retain(|k| dead.contains(k));
                    (smaller, lacked)
                })
                .filter(|(_, lacked)| !lacked.is_empty());
            if let Some((smaller, mut lacked)) = smaller {
                dead.retain(|k| !lacked.contains(k));
                // (Caps Lock and the Windows key)
                let missing = unusual.clone();
                lacked.extend(unusual.extract_if(.., |k| !absence_is_normal(*k, size, &missing)));
                findings.push(small_keyboard_finding(smaller, lacked, doubt));
            }
            if !dead.is_empty() {
                findings.push(dead_key_finding(outcome, dead, doubt));
            }
        }
        let (common, rare): (Vec<KeyCode>, Vec<KeyCode>) = unusual
            .iter()
            .partition(|k| !absence_is_normal(**k, size, &unusual));
        if !common.is_empty() {
            findings.push(
                Finding::new(
                    if outcome == StepOutcome::Aborted {
                        Severity::Info
                    } else {
                        Severity::Warning
                    },
                    "Not registered",
                    format!(
                        "{} key(s) never registered that most keyboards have",
                        common.len()
                    ),
                    format!("Keys: {}", key_list(common.iter().copied())),
                    common_keys_advice(&common),
                )
                .about(common),
            );
        }
        if !rare.is_empty() {
            findings.push(
                Finding::new(
                    Severity::Info,
                    "Not registered",
                    format!(
                        "{} key(s) never registered that many keyboards do not have",
                        rare.len()
                    ),
                    format!("Keys: {}", key_list(rare.iter().copied())),
                    "No fault if your keyboard does not have them, or has them on an Fn \
                     layer. If it does and you pressed them, the switch is faulty.",
                )
                .about(rare),
            );
        }
    } else {
        findings.extend(terminal_missing_findings(dead, unusual, keys, input));
    }

    not_reached.retain(|(_, keys)| !keys.is_empty());
    if keyboard_gone && !not_reached.is_empty() {
        let keys: Vec<KeyCode> = not_reached.drain(..).flat_map(|(_, keys)| keys).collect();
        // (Whether the user had come to them nobody knows)
        findings.push(
            Finding::new(
                Severity::Info,
                "Not tested",
                format!(
                    "{} key(s) had not registered when the keyboard went away",
                    keys.len()
                ),
                format!("Keys: {}", key_list(keys.iter().copied())),
                "Run the auto test again and press every key once. One that is missing then \
                 too, though your keyboard has it and you pressed it, is dead.",
            )
            .about(keys),
        );
    }
    // Sections of which nothing registered by themselves, the rest together
    let (started, untouched): (Vec<_>, Vec<_>) = not_reached
        .into_iter()
        .partition(|(section, _)| section.verified > 0);
    for (section, keys) in untouched {
        judged.push(section.section);
        findings.push(not_reached_finding(section.title(&keys), keys, source));
    }
    let keys: Vec<KeyCode> = started.into_iter().flat_map(|(_, keys)| keys).collect();
    if !keys.is_empty() {
        let title = format!(
            "{} key(s) did not register before the sweep was stopped",
            keys.len()
        );
        findings.push(not_reached_finding(title, keys, source));
    }
    findings.push(coverage_finding(coverage, verified, &judged, late));
    findings
}

/// Keys that had not registered when the user stopped the sweep, most likely
/// before coming to them.
fn not_reached_finding(title: String, keys: Vec<KeyCode>, source: InputSource) -> Finding {
    let if_pressed = if source == InputSource::Evdev {
        "they are dead."
    } else {
        "they may be dead: check them in a text editor. (The desktop or the terminal may keep \
         function and modifier keys to itself.)"
    };
    let mut advice = format!(
        "If you had not come to them yet, run the auto test again and press every key once. If \
         you pressed them, {if_pressed} If your keyboard does not have them, choose its size \
         under Settings."
    );
    if keys
        .iter()
        .any(|k| section_of(*k) == KeySection::FunctionRow)
    {
        advice.push_str(&format!(" {FN_LOCK_ADVICE}."));
    }
    Finding::new(
        Severity::Info,
        "Not tested",
        title,
        format!("Keys: {}", key_list(keys.iter().copied())),
        advice,
    )
    .about(keys)
}

/// The keys that registered on a keyboard that may have any (see
/// [`FormFactor::Pad`]), those that send a shortcut by the shortcut.
fn pad_keys(keys: &[KeyCode], chords: &[Chord]) -> String {
    let mut names = Vec::new();
    if !keys.is_empty() {
        names.push(key_list(keys.iter().copied()));
    }
    names.extend(chords.iter().map(Chord::name));
    names.join(", ")
}

/// What the sweep checked on such a keyboard.
fn pad_finding(source: InputSource, keys: &[KeyCode], chords: &[Chord]) -> Finding {
    Finding::new(
        Severity::Info,
        "Key coverage",
        format!("{} key(s) checked in the sweep", keys.len() + chords.len()),
        format!("Registered: {}.", pad_keys(keys, chords)),
        if source == InputSource::Evdev {
            "Compare the list with your keyboard: a key that is not in the list was not pressed, \
             is dead, or is an Fn or layer key, which sends nothing by itself."
        } else {
            "Compare the list with your keyboard: a key that is not in the list was not pressed, \
             is dead, or is one that the terminal does not report."
        },
    )
}

/// A section of which nothing registered, or so little that the user may not
/// have gone through it: `missing` are the keys that did not. `smallest` is
/// the size to choose if there is no main block.
fn section_finding(
    severity: Severity,
    section: &SectionCoverage,
    missing: &[KeyCode],
    size: FormFactor,
    smallest: FormFactor,
) -> Finding {
    let mut advice = String::new();
    if section.section == KeySection::FunctionRow {
        advice.push_str(FN_LOCK_ADVICE);
        advice.push_str(
            ", and run the auto test again. If they still do not register, they are dead: look \
             for spill damage or a loose ribbon cable.",
        );
    } else if section.registered(missing) == 0 {
        advice.push_str(
            "If you pressed them, a whole part of the keyboard does not work: look for spill \
             damage or a loose ribbon cable.",
        );
    } else {
        advice.push_str(
            "If you pressed these keys too, they are dead: clean or replace the switches, and \
             look for spill damage or a loose ribbon cable.",
        );
    }
    advice.push_str(&match size {
        FormFactor::Auto if section.section == KeySection::Main => format!(
            " If your keyboard does not have them, choose its size under Settings: {}.",
            size_to_choose(smallest)
        ),
        FormFactor::Auto => {
            " If your keyboard does not have them, choose its size under Settings.".to_string()
        }
        size => format!(
            " If your keyboard does not have them, choose another size than {} under Settings.",
            size.name()
        ),
    });
    Finding::new(
        severity,
        "Not registered",
        section.title(missing),
        format!("Keys: {}", key_list(missing.iter().copied())),
        advice,
    )
    .about(missing.iter().copied())
}

/// Where the F keys are if they send media keys.
const FN_LOCK_ADVICE: &str = "Where the function row controls volume or brightness, hold Fn or \
                              turn Fn Lock on so that it sends F1-F12";

/// A keyboard size as it is chosen in Settings and on the command line.
fn size_to_choose(size: FormFactor) -> String {
    format!("\"{}\" (--size {})", size.name(), size.id())
}

/// Keys that a keyboard of the size `smaller` does not have, missing from one
/// that was taken for a larger one (see [`smaller_size`]).
fn small_keyboard_finding(
    smaller: FormFactor,
    keys: Vec<KeyCode>,
    doubt: Option<Doubt>,
) -> Finding {
    let mut advice = format!(
        "{} If yours is one, choose {} under Settings and run the auto test again. If your \
         keyboard has these keys and you pressed them, they are dead: look for spill damage or a \
         loose cable inside.",
        if smaller == FormFactor::Pad {
            "A macro pad, a one-handed keypad, half of a split keyboard or a very small one does \
             not have these keys."
        } else {
            "Keyboards of about 40% do not have these keys, or have them on a layer."
        },
        size_to_choose(smaller)
    );
    if doubt == Some(Doubt::LinkLost) {
        advice.push_str(
            " No key arrived for a while at the end of the sweep: if the keyboard was asleep or \
             out of range, run the auto test again.",
        );
    }
    Finding::new(
        Severity::Warning,
        "Not registered",
        format!(
            "{} key(s) never registered that smaller keyboards do not have",
            keys.len()
        ),
        format!("Keys: {}", key_list(keys.iter().copied())),
        advice,
    )
    .about(keys)
}

/// What to make of missing keys that nearly every keyboard has.
fn common_keys_advice(keys: &[KeyCode]) -> String {
    let mut advice = String::new();
    for (key, why) in [
        (
            keymap::KEY_LSUPER,
            "Gaming keyboards switch the Windows key off in game mode. ",
        ),
        (CAPS_LOCK, "Some keyboards have no Caps Lock. "),
        (INSERT, "Some keyboards have an Fn key in place of Insert. "),
        (SCROLL_LOCK, "Some keyboards have no Scroll Lock. "),
        (PAUSE, "Some keyboards have no Pause key. "),
        (
            keymap::KEY_NUMLOCK,
            "Some numpads of their own have no NumLock key. ",
        ),
    ] {
        if keys.contains(&key) {
            advice.push_str(why);
        }
    }
    advice + "If your keyboard has them and you pressed them, the switch is faulty."
}

/// How a sweep ended that heard no key for its last [`SWEEP_SILENCE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Silence {
    /// The last key that arrived
    after: KeyCode,
    /// Keys arrived again right after the sweep: the user was there, and so
    /// was the keyboard. Later the user may have come back to it, or it to
    /// the user.
    broken: bool,
    /// Keys arrived from another keyboard after that one
    others_heard: bool,
}

/// Whether so few keys are missing that the switches are the likely reason.
fn few_missing(coverage: &[SectionCoverage], held_down: &HashSet<KeyCode>) -> bool {
    let known = coverage
        .iter()
        .filter(|c| (c.expected || c.verified > 0) && !c.doubtful);
    let (missing, checkable) = known.fold((0, 0), |(missing, checkable), c| {
        let required = c.required.iter().filter(|k| !held_down.contains(k)).count();
        (missing + required, checkable + c.checkable)
    });
    missing <= (checkable / 10).max(5)
}

/// The keyboard fell silent in the middle of the sweep: an empty battery, a
/// lost radio link (a receiver stays connected without its keyboard) or a
/// cable, as far as anyone can tell from here. Many keys are `missing`.
fn went_silent_finding(
    silence: &Silence,
    missing: &[KeyCode],
    main: Option<&KeyboardUse>,
    size: FormFactor,
) -> Finding {
    // The user may also have been through all keys of a small one
    let smaller = if size == FormFactor::Auto {
        " If it does not have these keys, choose its size under Settings first."
    } else {
        ""
    };
    let from = match main.filter(|_| silence.others_heard) {
        Some(main) => format!(" from {}", main.id.name),
        None => String::new(),
    };
    let advice = match main.map_or(Link::Unknown, |k| k.id.link) {
        Link::Bluetooth | Link::Receiver => {
            "charge the keyboard or change its batteries, bring it closer, or connect its \
             cable"
        }
        Link::Internal => "restart the computer; if it happens again, have it looked at",
        Link::Virtual => "check the keyboard and the program that remaps its keys",
        Link::Usb | Link::Unknown => {
            "check its battery if it has one, and try another cable and another USB port"
        }
    };
    Finding::new(
        Severity::Warning,
        "Connection",
        format!(
            "No key arrived{from} after {} in the sweep, with {} still to check",
            key_name(silence.after),
            missing.len()
        ),
        format!("Not checked: {}", key_list(missing.iter().copied())),
        format!(
            "If you went on pressing keys, the keyboard lost its connection or power: \
             {advice}. Then run the auto test again.{smaller}"
        ),
    )
}

/// Why keys that never registered may not be dead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Doubt {
    /// A program passes the keys on, and may change them
    Remapped,
    /// The radio link went silent for a while
    LinkLost,
}

/// Keys the keyboard should have that never registered, seen through evdev.
fn dead_key_finding(outcome: StepOutcome, keys: Vec<KeyCode>, doubt: Option<Doubt>) -> Finding {
    let detail = format!("Keys: {}", key_list(keys.iter().copied()));
    let title = format!("{} key(s) never registered", keys.len());
    let finding = if matches!(outcome, StepOutcome::Skipped | StepOutcome::Aborted) {
        // The user moved on: either the keys do nothing or the keyboard has
        // none of them
        Finding::new(
            Severity::Warning,
            "Not registered",
            format!(
                "{} key(s) did not register before the sweep was stopped",
                keys.len()
            ),
            detail,
            "If your keyboard has them and you pressed them, they are dead: clean or \
             replace the switch. Several keys of one row or column point at the circuit \
             board instead. If you had not come to them yet, run the auto test again. If \
             your keyboard does not have them, choose its size and layout under Settings.",
        )
    } else if let Some(doubt) = doubt {
        Finding::new(
            Severity::Warning,
            "Not registered",
            title,
            detail,
            match doubt {
                Doubt::Remapped => {
                    "A program that remaps keys delivers them here: a key it turns into \
                     another one looks like this too. Stop it and run the auto test again; \
                     keys that are still missing are dead."
                }
                Doubt::LinkLost => {
                    "No key arrived for a while at the end of the sweep: if the keyboard was \
                     asleep, out of range or low on battery, run the auto test again. Keys \
                     that are still missing are dead: clean or replace the switch."
                }
            },
        )
    } else {
        Finding::new(
            Severity::Critical,
            "Dead keys",
            title,
            detail,
            "If your keyboard has them and you pressed them, the switch or its matrix trace \
             is faulty. Clean or replace the switch; on laptops check the ribbon cable. \
             Several keys of one row or column point at the circuit board instead. If it \
             does not have them, choose its size and layout under Settings.",
        )
    };
    finding.about(keys)
}

/// The keys that send a shortcut instead of a code of their own, and the
/// shortcuts that may have come from such a key (unless the finding on the
/// `borrowed` keys names them).
fn shortcut_key_findings(chords: &[Chord], borrowed: &[KeyCode]) -> Vec<Finding> {
    let (keys, unclear): (Vec<&Chord>, Vec<&Chord>) = chords.iter().partition(|c| c.is_one_key());
    let mut findings = Vec::new();
    if !keys.is_empty() {
        let names: Vec<String> = keys.iter().map(|c| c.name()).collect();
        findings.push(Finding::new(
            Severity::Info,
            "Special keys",
            format!("{} key(s) that send a shortcut registered", keys.len()),
            names.join(", "),
            if chords.iter().any(Chord::is_copilot) {
                "The Copilot key usually takes the place of the right Ctrl or the Menu key, so \
                 it is no fault if that one is missing."
            } else {
                ""
            },
        ));
    }
    let unclear: Vec<String> = unclear
        .into_iter()
        .filter(|c| !c.keys().iter().any(|k| borrowed.contains(k)))
        .map(Chord::shortcut)
        .collect();
    if !unclear.is_empty() {
        findings.push(Finding::new(
            Severity::Info,
            "Pressed together",
            format!("{} arrived at once", unclear.join(", ")),
            "",
            "No fault: some keys send a shortcut (display, settings or Copilot keys), and two \
             fingers pressing at the same moment look like that too.",
        ));
    }
    findings
}

/// Keys that arrived only because another key sent a shortcut with them.
///
/// `judged` is whether the user went through the keys, so that these not
/// having been pressed on their own says something.
fn borrowed_keys_finding(keys: Vec<KeyCode>, chords: &[Chord], judged: bool) -> Option<Finding> {
    if keys.is_empty() {
        return None;
    }
    let (senders, unclear): (Vec<&Chord>, Vec<&Chord>) = chords
        .iter()
        .filter(|c| c.keys().iter().any(|k| keys.contains(k)))
        .partition(|c| c.is_one_key());
    let mut advice = "Press each of them by itself: a key that works leaves this list, and one \
                      that stays has a faulty switch."
        .to_string();
    if !senders.is_empty() {
        let senders: Vec<String> = senders.iter().map(|c| c.name()).collect();
        advice.push_str(&format!(
            " The presses came from {}, which does not show that the keys work themselves.",
            senders.join(" and ")
        ));
    }
    for chord in &unclear {
        advice.push_str(&format!(
            " {} arrived at once: from two fingers at the same moment, or from {}, which does not \
             show that the keys work themselves.",
            chord.shortcut(),
            chord.name()
        ));
    }
    let finding = Finding::new(
        if judged {
            Severity::Warning
        } else {
            Severity::Info
        },
        "Not registered",
        format!(
            "{} key(s) registered only {}",
            keys.len(),
            if unclear.is_empty() {
                "as part of a shortcut"
            } else {
                "together with others"
            }
        ),
        format!("Keys: {}", key_list(keys.iter().copied())),
        advice,
    );
    Some(finding.about(keys))
}

/// What to do about a layout there is no table for. What the system is set to
/// is asked at the start, and does not say which of several layouts is on:
/// after a Latin one, whose letters are no other than those of a US layout,
/// the user has to say that it is US now.
fn switch_to_us(trust: &LayoutTrust) -> &'static str {
    match trust.unknown_latin() {
        Some(_) => {
            "switch the system to a US layout, start this program again and choose US in Settings \
             (Key Labels)"
        }
        None => "switch the system to a US layout for the test",
    }
}

/// Keys that never registered through a terminal, which may just not pass
/// them on.
///
/// `unusual` are those of them that the keyboard may not have.
fn terminal_missing_findings(
    missing: Vec<KeyCode>,
    unusual: Vec<KeyCode>,
    keys: &TerminalKeys,
    input: &InputPath,
) -> Vec<Finding> {
    // Letters and the named keys reach the terminal on any Latin layout,
    // digits and punctuation on one we know. The desktop may keep modifier
    // and function keys to itself.
    let is_letter = |k: KeyCode| matches!(k.0, 16..=25 | 30..=38 | 44..=50);
    let (layout_known, letters_known) = (keys.layout_known(), keys.letters_known());
    let other_fits = keys.other_fits();
    // The dotless i of a Turkish layout is on no other. Where something typed
    // shows that the layout in use is another one, that key types the i.
    let foreign = !keys.unplaced().0.is_empty();
    let typed_as_us = |k: KeyCode| {
        let (legend, us) = (keys.legend(), Legend::us().chars(k));
        let own = legend.chars(k).is_some_and(|(c, _)| !c.is_ascii());
        let there = us.and_then(|(c, _)| legend.key_for_char(c, None));
        foreign && own && there.is_some_and(|key| keys.typed_keys().contains(&key))
    };
    let (definite, mut uncertain): (Vec<KeyCode>, Vec<KeyCode>) =
        missing.into_iter().partition(|k| {
            let reported = if is_letter(*k) {
                letters_known && !typed_as_us(*k)
            } else {
                reported_on_any_layout(*k) || (layout_known && reported_on_a_known_layout(*k))
            };
            let missing_on_all = other_fits
                .iter()
                .all(|legend| keys.missing_on(legend, *k).is_some());
            reported && missing_on_all && !keys.hidden_by_caps_lock(*k)
        });
    uncertain.extend(unusual);
    let doubts = layout_doubts(&uncertain, keys, input);
    // The same characters, but on other keys
    let or_else: String = other_fits
        .iter()
        .filter_map(|legend| {
            let (there, here): (Vec<KeyCode>, Vec<KeyCode>) = definite
                .iter()
                .filter_map(|k| Some((keys.missing_on(legend, *k)?, *k)))
                .filter(|(there, here)| there != here)
                .unzip();
            (!here.is_empty()).then(|| {
                format!(
                    " If you typed on the {} layout, which fits as well, {} did not register, \
                     not {}.",
                    legend.name,
                    key_list(there.into_iter()),
                    key_list(here.into_iter())
                )
            })
        })
        .collect();
    let better = if cfg!(target_os = "linux") {
        format!(" {}", input.raw_input_advice())
    } else {
        String::new()
    };
    let finding = |severity, keys: Vec<KeyCode>, advice: String| {
        Finding::new(
            severity,
            "Not registered",
            format!(
                "{} key(s) never registered through the terminal",
                keys.len()
            ),
            format!("Keys: {}", key_list(keys.iter().copied())),
            format!("{advice}{better}"),
        )
        .about(keys)
    };
    let mut findings = Vec::new();
    if !definite.is_empty() {
        findings.push(finding(
            Severity::Warning,
            definite,
            format!(
                "If your keyboard has them and you pressed them, the keys may be dead; check \
                 them in a text editor.{or_else}{} If it does not have them, choose its size \
                 under Settings.",
                if keys.has_accent_keys() {
                    " (Pressed right after an accent key, a key can get lost: press it again by \
                     itself.)"
                } else {
                    ""
                }
            ),
        ));
    }
    if !uncertain.is_empty() {
        findings.push(finding(
            Severity::Info,
            uncertain,
            format!(
                "Not evidence of a fault: the desktop or the terminal may keep function and \
                 modifier keys to itself, accent keys type nothing by themselves, not every \
                 keyboard has all of these, or they were not pressed.{doubts}"
            ),
        ));
    }
    findings
}

/// Why keys that never registered may have been pressed all the same, as far
/// as that is due to the layout, and what to do about it.
fn layout_doubts(missing: &[KeyCode], keys: &TerminalKeys, input: &InputPath) -> String {
    let mut doubts = String::new();
    let sharing: Vec<KeyCode> = missing
        .iter()
        .copied()
        .filter(|k| keys.hidden_by_caps_lock(*k))
        .collect();
    if !sharing.is_empty() {
        doubts.push_str(&format!(
            " With Caps Lock on, {} types the same capital as another key, or nothing: press it \
             again with Caps Lock off.",
            key_list(sharing.iter().copied())
        ));
    }
    let mut typing = missing.iter().filter(|k| Legend::us().chars(**k).is_some());
    let judged = |k: &&KeyCode| reported_on_any_layout(**k) || reported_on_a_known_layout(**k);
    if !typing.clone().any(|k| judged(&k)) {
        return doubts;
    }
    let trust = keys.trust();
    if let Some(id) = trust.unknown_latin() {
        doubts.push_str(&format!(
            " The system is set to the layout {id}, which this program does not know, so \
             these may be other keys than their names say: {}.",
            switch_to_us(trust)
        ));
    } else if trust.guessed {
        doubts.push_str(if input.remote {
            " The layout is that of the computer you are connected to, and your keyboard may \
             have another one: choose yours in Settings (Key Labels) or with --legends to \
             have digits and punctuation judged as well."
        } else {
            " The system does not say which layout you type on: choose it in Settings (Key \
             Labels) or with --legends to have digits and punctuation judged as well."
        });
    } else if typing.any(|k| {
        let fits = keys.other_fits();
        fits.iter().any(|l| keys.missing_on(l, *k).is_none())
    }) {
        doubts.push_str(
            " All that was typed fits another layout this system is set to as well: choose \
             yours in Settings (Key Labels) or with --legends to have these keys judged.",
        );
    }
    doubts
}

/// What the sweep checked and what it did not. Sections in `judged` have a
/// finding of their own, which says more than "not tested".
fn coverage_finding(
    coverage: &[SectionCoverage],
    verified: usize,
    judged: &[KeySection],
    late: &[KeyCode],
) -> Finding {
    let (tested, untested): (Vec<_>, Vec<_>) = coverage
        .iter()
        .filter(|c| c.checkable > 0)
        .partition(|c| c.verified > 0 || judged.contains(&c.section));
    let counts: Vec<String> = tested.iter().map(|c| c.count()).collect();
    let names: Vec<String> = untested
        .iter()
        .map(|c| c.section.name().to_lowercase())
        .collect();
    let mut detail = if tested.is_empty() {
        String::new()
    } else {
        format!("Registered: {}.", counts.join(", "))
    };
    if !late.is_empty() {
        detail.push_str(&format!(
            " Registered as well, but not in the sweep: {}.",
            key_list(late.iter().copied())
        ));
    }
    let mut advice = String::new();
    if !names.is_empty() {
        let names = names.join(", ");
        if !detail.is_empty() {
            detail.push(' ');
        }
        detail.push_str(&format!("Not tested: {names}."));
        advice = format!(
            "If your keyboard has the parts that were not tested ({names}), run the auto \
             test again and press them too."
        );
        if untested
            .iter()
            .any(|c| c.section == KeySection::FunctionRow)
        {
            advice.push_str(&format!(" {FN_LOCK_ADVICE}."));
        }
    }
    Finding::new(
        Severity::Info,
        "Key coverage",
        format!("{verified} keys checked in the sweep"),
        detail,
        advice,
    )
}

/// Keys a terminal reports the same way on any Latin layout: the letters
/// (permuted on QWERTZ/AZERTY, but all present) and the named keys.
fn reported_on_any_layout(key: KeyCode) -> bool {
    matches!(
        key.0,
        1 | 14 | 15 | 28 | 57 | 16..=25 | 30..=38 | 44..=50 | 103 | 105 | 106 | 108
    )
}

/// Digits and punctuation: what they type depends on the layout. The two that
/// are accent keys on US-International, and the keys only some keyboards have,
/// are not among them.
fn reported_on_a_known_layout(key: KeyCode) -> bool {
    matches!(key.0, 2..=13 | 26 | 27 | 39 | 43 | 51..=53)
}

/// What to do about keys the input source cannot report.
fn unreportable_advice(source: InputSource, input: &InputPath) -> &'static str {
    if cfg!(target_os = "linux") {
        input.raw_input_advice()
    } else if source == InputSource::TerminalPressOnly {
        input.release_advice()
    } else {
        "This console does not report them; check them in another application."
    }
}

/// The finding for a keyboard that dropped off `disconnects` times.
///
/// A keyboard that disappears mid-session (flaky cable or port, weak
/// wireless link) is a fault in its own right, and it explains keys that
/// "never registered" meanwhile. An unplug made on purpose, or a wireless
/// keyboard going to sleep, looks exactly the same, so it is a conditionally
/// worded Warning rather than a verdict.
fn disconnect_finding(disconnects: u32, devices: &[String]) -> Option<Finding> {
    (disconnects > 0).then(|| {
        let names = if devices.is_empty() {
            String::new()
        } else {
            format!("{}. ", devices.join(", "))
        };
        Finding::new(
            Severity::Warning,
            "Connection",
            format!("Keyboard disconnected {} time(s)", disconnects),
            format!(
                "{}Keys pressed while it was gone were not seen by any test. A wireless \
                 keyboard that went to sleep while idle shows up here too.",
                names
            ),
            "If you did not unplug it or switch it off, check the cable and USB port \
             (try another port), or the wireless link and batteries.",
        )
    })
}

/// What stands between the keyboard and this program, if anything does: a
/// program that remaps its keys, or a terminal on another computer.
fn input_path_finding(
    source: InputSource,
    main: Option<&KeyboardUse>,
    input: &InputPath,
) -> Option<Finding> {
    if let Some(main) = main.filter(|k| k.id.link == Link::Virtual) {
        let taken = match &input.grabbed[..] {
            [] => String::new(),
            names => format!(" It has taken {} for itself.", names.join(", ")),
        };
        return Some(Finding::new(
            Severity::Info,
            "Input path",
            "Keys come from a program, not straight from the keyboard",
            format!("{} delivers them.{}", main.id.name, taken),
            "Key remappers (keyd, kanata, input-remapper, this program's mapper service) do \
             this. The results are about the keys it sends: stop it to test the keyboard \
             itself.",
        ));
    }
    if input.no_raw_input != Some(NoRawInput::OnlyTerminal) {
        return None;
    }
    let attached: Vec<&str> = input.attached.iter().map(|k| k.name.as_str()).collect();
    Some(Finding::new(
        // Until the terminal takes over, the tests hear nothing
        if source == InputSource::Evdev {
            Severity::Warning
        } else {
            Severity::Info
        },
        "Input path",
        "What you type reaches the terminal, but no keyboard that is read here sent it",
        format!(
            "Read here: {}. Typing over SSH, a remote desktop, a KVM program or an \
             on-screen keyboard looks like this.",
            attached.join(", ")
        ),
        match input.silent_keyboards() {
            Some(notes) => notes,
            None => input.raw_input_advice().to_string(),
        },
    ))
}

/// So many presses on a second keyboard are more than a command typed on it.
const SECOND_KEYBOARD_PRESSES: u64 = 10;

/// A run that mixes two keyboards: a key that is dead on one passes when it
/// is pressed on the other. `elsewhere` are the keys that registered only on
/// another keyboard than `main`, the one under test.
///
/// A second keyboard used after the run changes no verdict of the sweep, but
/// the tests that go on hear it, so it is mentioned. So it is when missing
/// keys were pressed there, `foreign`: it may be the same keyboard connected
/// another way, or a part of it that was left out.
fn two_keyboards_finding(
    main: &KeyboardUse,
    ctx: &AnalysisContext,
    elsewhere: &[KeyCode],
    foreign: &[KeyCode],
) -> Option<Finding> {
    let after_run = |id: &KeyboardId| {
        let used = ctx.input.after_run.iter().find(|k| k.id == *id);
        used.map_or(0, |k| k.presses)
    };
    let in_run = |k: &KeyboardUse| KeyboardUse {
        presses: k.presses.saturating_sub(after_run(&k.id)),
        ..k.clone()
    };
    if in_run(main).presses == 0 {
        // Nothing but commands arrived in the run: there is no result to mix
        return None;
    }
    let mut others: Vec<KeyboardUse> = ctx.keyboards.iter().map(in_run).collect();
    others.retain(|k| k.id != main.id && k.presses > 0 && !ctx.input.commanding.contains(&k.id));
    others.sort_by_key(|k| std::cmp::Reverse(k.presses));
    let most = others.first().map_or(0, |k| k.presses);
    if most < SECOND_KEYBOARD_PRESSES && elsewhere.is_empty() {
        let mut later = ctx.input.after_run.clone();
        later.retain(|k| k.id != main.id);
        let title = if later.is_empty() {
            later = others;
            "Another keyboard was used as well"
        } else {
            "Another keyboard was used after the auto test"
        };
        let missing = !foreign.is_empty();
        later.retain(|k| missing || k.presses >= SECOND_KEYBOARD_PRESSES);
        if later.is_empty() {
            return None;
        }
        let presses: Vec<String> = later
            .iter()
            .map(|k| format!("{} ({})", k.id.name, k.count()))
            .collect();
        let mut detail = format!("{}.", presses.join(", "));
        let mut advice = format!(
            "The auto test is about {}. The bounce, stuck key and timing checks go on after it: \
             what they say about a key typed on the other keyboard is about that one.",
            main.id.name
        );
        if missing {
            detail.push_str(&format!(
                " Keys pressed only there: {}.",
                key_list(foreign.iter().copied())
            ));
            advice.push_str(
                " If the two are one keyboard (its numpad or other half, or connected another \
                 way), run the auto test again and press those keys in the sweep.",
            );
        }
        return Some(Finding::new(
            Severity::Info,
            "Two keyboards",
            title,
            detail,
            advice,
        ));
    }
    let names: Vec<&str> = others.iter().map(|k| k.id.name.as_str()).collect();
    let presses: Vec<String> = std::iter::once(&in_run(main))
        .chain(&others)
        .map(|k| format!("{} ({})", k.id.name, k.count()))
        .collect();
    let mut detail = format!("{}.", presses.join(", "));
    if !elsewhere.is_empty() {
        detail.push_str(&format!(
            " Not pressed on {}: {}.",
            main.id.name,
            key_list(elsewhere.iter().copied())
        ));
    }
    Some(Finding::new(
        Severity::Warning,
        "Two keyboards",
        format!("Keys also came from {}", names.join(", ")),
        detail,
        "If these are not the halves of one keyboard or its separate numpad, the results \
         mix them. Run the auto test again and use one only, or start with --device to \
         read just that one (--list-devices shows them).",
    ))
}

/// Keys whose last event in `events` is a press: still down at the end.
fn keys_left_down(events: &[(KeyCode, KeyEventType)]) -> HashSet<KeyCode> {
    let mut down = HashSet::new();
    for (key, kind) in events {
        match kind {
            KeyEventType::Press => down.insert(*key),
            KeyEventType::Release => down.remove(key),
        };
    }
    down
}

/// The finding for input during a completed idle step, if there was any.
///
/// Whole keystrokes, each key pressed and released at most twice, are what
/// a person does (pressing the start key again, a finger brushing a key),
/// so they are a Warning worded as a condition. A key left down or firing
/// over and over is Critical, still worded for the user who did touch it.
fn phantom_finding(events: &[(KeyCode, KeyEventType)]) -> Option<Finding> {
    if events.is_empty() {
        return None;
    }
    let keys: HashSet<KeyCode> = events.iter().map(|(k, _)| *k).collect();
    let presses = |key: KeyCode| {
        events
            .iter()
            .filter(|(k, kind)| *k == key && *kind == KeyEventType::Press)
            .count()
    };
    let keystrokes = keys_left_down(events).is_empty() && keys.iter().all(|k| presses(*k) <= 2);
    let detail = format!("Keys: {}", key_list(keys.iter().copied()));
    let finding = if keystrokes {
        Finding::new(
            Severity::Warning,
            "Phantom input",
            format!("{} event(s) arrived during the idle check", events.len()),
            detail,
            "If you did not touch the keyboard, a key fired on its own (debris, liquid, a \
             matrix fault) or software injected it. If you pressed a key, this is not a \
             fault: run the test again with hands off.",
        )
    } else {
        Finding::new(
            Severity::Critical,
            "Phantom input",
            format!(
                "{} event(s) arrived while nothing was pressed",
                events.len()
            ),
            detail,
            "If you did not touch the keyboard, a key is stuck down, chattering, or something \
             else is injecting input: check for debris under the listed keys and for \
             macro/remap software.",
        )
    };
    Some(finding.about(keys))
}

/// The finding for keys that bounced (see [`HoldReleaseTest::bounces`]) on a
/// keyboard connected over `link`.
///
/// Only re-presses with a contact no finger makes are counted, so a radio
/// report delivered late (a fast double letter arriving with no gap) is not
/// a bounce. A key that bounces again is a fault, a single bounce a Warning
/// worded as a condition (see [`super::bounce::bounces_are_fault`]). Over a
/// wireless link a stall that delivers a whole keystroke at once has the
/// shape of a bounce, and rapid trigger lets a held key go by design, so
/// those stay a Warning that says so.
fn bounce_finding(bouncy: &[KeyBounces], link: Link) -> Option<Finding> {
    if bouncy.is_empty() {
        return None;
    }
    let mut bouncy = bouncy.to_vec();
    bouncy.sort_by_key(|b| (std::cmp::Reverse(b.total), b.key.0));
    let total: u32 = bouncy.iter().map(|b| b.total).sum();
    let detail = bouncy
        .iter()
        .map(|b| {
            let share = match b.explained() {
                none if none.is_empty() => none,
                share => format!(", {share}"),
            };
            format!("{} ({}{share})", key_name(b.key), b.count())
        })
        .collect::<Vec<_>>()
        .join(", ");
    // How to tell the radio from the switch. The keyboard was only
    // recognized as wireless (see `EvdevListener::take_wireless_keys`), so a
    // user already on the cable is not sent there.
    const RADIO_RETEST: &str = "reset (R) and retest on the cable or next to the receiver; \
         if the key still bounces there, or the keyboard already was on its cable, it is \
         the switch.";
    let wireless = bouncy.iter().any(|b| b.wireless > 0);
    let wireless_note = if wireless {
        format!(
            " Keys marked wireless came from a keyboard recognized as wireless: over a \
             wireless link a radio stall that delivers a whole keystroke at once looks \
             the same, so {}",
            RADIO_RETEST
        )
    } else {
        String::new()
    };
    let held = bouncy.iter().any(|b| b.while_held > 0);
    let all_held = bouncy.iter().all(|b| b.while_held == b.total);
    let held_note = if held {
        " Keys marked while held let go for a moment under the finger: if the keyboard has \
         rapid trigger (magnetic switches), its release distance is set too small; if not, \
         the contact drops out."
    } else {
        ""
    };
    let advice = |text: &str| format!("{text}{held_note}{wireless_note}");
    let finding = if bouncy.iter().any(KeyBounces::is_fault) {
        // Nobody builds rapid trigger into a laptop
        let rapid_trigger = if held || link == Link::Internal {
            ""
        } else {
            " If the keyboard has rapid trigger (magnetic switches), first set that less \
             sensitive."
        };
        Finding::new(
            Severity::Critical,
            "Switch bounce",
            format!("{} bounce(s) on {} key(s)", total, bouncy.len()),
            detail,
            advice(&format!(
                "Contact bounce causes doubled characters. Clean the switch or increase \
                 firmware debounce; replace the switch if it continues.{rapid_trigger}"
            )),
        )
    } else if all_held {
        Finding::new(
            Severity::Warning,
            "Switch bounce",
            format!(
                "{} key(s) let go for a moment while held down",
                bouncy.len()
            ),
            detail,
            "If the keyboard has rapid trigger (magnetic switches), its release distance is \
             set too small: raise it, or calibrate the keyboard in its software. On any \
             other keyboard its contact closed or opened for a moment, usually a worn or \
             dirty switch: hold the key again, and clean or replace the switch if it repeats.",
        )
    } else if bouncy.iter().all(|b| b.total == 1) {
        // Nothing came over a cable: the radio is as likely as the switch,
        // and a second stall would be no verdict either
        let advice = if bouncy.iter().all(|b| b.wireless == b.total) {
            format!(
                "A keystroke arrived doubled from a keyboard recognized as wireless: over a \
                 wireless link a radio stall that delivers a whole keystroke at once looks \
                 the same as a switch whose contact closed or opened for a moment, so {}",
                RADIO_RETEST
            )
        } else {
            advice(
                "The key registered twice faster than a finger can press it again: its \
                 contact closed or opened for a moment, usually a worn or dirty switch. Press \
                 the key several times: if it bounces again, clean or replace the switch.",
            )
        };
        Finding::new(
            Severity::Warning,
            "Switch bounce",
            format!("{} key(s) registered one press twice", bouncy.len()),
            detail,
            advice,
        )
    } else {
        // Repeated, but on no key twice without another explanation
        Finding::new(
            Severity::Warning,
            "Switch bounce",
            format!("{} bounce(s) on {} key(s)", total, bouncy.len()),
            detail,
            advice(if wireless {
                "Contact bounce causes doubled characters, but on the keys marked \
                 wireless it cannot be told from the radio link."
            } else {
                "Contact bounce causes doubled characters. Press the keys several times: if \
                 they bounce again, clean or replace the switches."
            }),
        )
    };
    Some(finding.about(bouncy.iter().map(|b| b.key)))
}

/// The note on keys that only sent very short taps, one right after the other
/// (see [`HoldReleaseTest::short_taps`]): what knobs, macros and security keys
/// do, so no fault, but nothing to pass over either.
fn short_tap_finding(keys: &[(KeyCode, u32)]) -> Option<Finding> {
    // One or two may be anything
    let keys: Vec<(KeyCode, u32)> = keys.iter().copied().filter(|(_, n)| *n >= 3).collect();
    let names: Vec<String> = keys
        .iter()
        .map(|(k, n)| format!("{} ({n} times)", key_name(*k)))
        .collect();
    (!keys.is_empty()).then(|| {
        Finding::new(
            Severity::Info,
            "Key chatter",
            format!(
                "{} key(s) only sent very short taps close together (not judged)",
                keys.len()
            ),
            names.join(", "),
            "Normal for a volume knob, a macro key or a security key. If you pressed the \
             key yourself with a finger, its contact chatters: clean or replace the switch.",
        )
        .about(keys.iter().map(|(k, _)| *k))
    })
}

/// The finding for keys that stayed down much longer than the others when
/// tapped in the sweep. Once may be a finger that rested on the key.
fn slow_release_finding(slow: &[(KeyCode, SweepTaps)]) -> Option<Finding> {
    if slow.is_empty() {
        return None;
    }
    let repeated = slow.iter().any(|(_, t)| t.count >= 2);
    let detail: Vec<String> = slow
        .iter()
        .map(|(k, t)| {
            let times = match t.count {
                1 => String::new(),
                n => format!(", all {n} times"),
            };
            format!(
                "{} ({:.1} s{times})",
                key_name(*k),
                t.shortest.as_secs_f64()
            )
        })
        .collect();
    Some(
        Finding::new(
            if repeated {
                Severity::Warning
            } else {
                Severity::Info
            },
            "Slow release",
            format!(
                "{} key(s) stayed down much longer than the others",
                slow.len()
            ),
            detail.join(", "),
            "Normal if your finger stayed on it. If you tapped it like the others, it comes \
             up slowly: clean under the keycap, and check the switch or its spring.",
        )
        .about(slow.iter().map(|(k, _)| *k)),
    )
}

/// The finding for keys that let go in the hold step and were down again
/// before a finger could be.
fn dropout_finding(mut dropouts: Vec<(KeyCode, Dropouts)>, link: Link) -> Option<Finding> {
    dropouts.sort_by_key(|(k, d)| (std::cmp::Reverse(d.count), k.0));
    let keys: Vec<KeyCode> = dropouts.iter().map(|(k, _)| *k).collect();
    if keys.is_empty() {
        return None;
    }
    let detail: Vec<String> = dropouts
        .iter()
        .map(|(k, d)| {
            let times = if d.count == 1 {
                "once".to_string()
            } else {
                format!("{} times", d.count)
            };
            format!(
                "{} ({times}, for up to {} ms)",
                key_name(*k),
                d.gap.as_millis()
            )
        })
        .collect();
    let other_cause = match link {
        Link::Internal => "",
        Link::Bluetooth | Link::Receiver => {
            " Over a wireless link, check again on the cable or closer to the receiver first."
        }
        _ => {
            " If the keyboard has rapid trigger (magnetic switches), first set its release \
             distance larger."
        }
    };
    Some(
        Finding::new(
            Severity::Warning,
            "Hold/release",
            format!(
                "{} let go and came back while held down",
                key_sentence(&keys)
            ),
            detail.join(", "),
            format!(
                "If you kept the key down the whole time, its contact drops out: clean or \
                 replace the switch.{other_cause} If you let go and pressed again, this is \
                 not a fault."
            ),
        )
        .about(keys),
    )
}

/// The finding for a hold step that timed out.
///
/// With no key pressed in it the step was simply not done, and with key
/// releases arriving elsewhere in the run release reporting evidently works:
/// both are information. Only presses without a single release anywhere
/// point at releases not reaching the app.
fn hold_timeout_finding(source: InputSource, pressed: bool, releases_seen: bool) -> Finding {
    let expected = format!(
        "Expected a single key held for at least {} ms followed by its release.",
        MIN_HOLD.as_millis()
    );
    let console = if source.can_report(keymap::KEY_LSHIFT) {
        ""
    } else {
        " This console does not report Shift, Ctrl, Alt or the Windows key: hold a letter \
         or Space."
    };
    if !pressed {
        Finding::new(
            Severity::Info,
            "Hold/release",
            "Hold step produced no key presses",
            expected,
            format!(
                "Run the auto test again to check hold and release.{}",
                console
            ),
        )
    } else if releases_seen {
        Finding::new(
            Severity::Info,
            "Hold/release",
            "Hold step not completed",
            format!(
                "{} Key releases did arrive during the run, so they are reported.",
                expected
            ),
            format!(
                "Run the auto test again and hold one key for about a second.{}",
                console
            ),
        )
    } else {
        Finding::new(
            Severity::Warning,
            "Hold/release",
            "No key release was observed",
            expected,
            if source == InputSource::Evdev {
                "If you held and released a key, its release did not reach the app: check \
                 for software that grabs the keyboard (remappers, macro tools)."
                    .to_string()
            } else {
                format!(
                    "If you held and released a key, its release did not reach the app: \
                     check for remapping software{}.{}",
                    if cfg!(target_os = "linux") {
                        ", or try the evdev input path"
                    } else {
                        ""
                    },
                    console
                )
            },
        )
    }
}

/// How to colour a summary of `findings`: OK without issues, otherwise the
/// colour of the most severe issue (a red verdict only for a Critical one).
pub fn issues_status(findings: &[Finding]) -> ResultStatus {
    findings
        .iter()
        .filter(|f| f.is_issue())
        .map(|f| f.severity)
        .max()
        .map_or(ResultStatus::Ok, Severity::to_status)
}

/// What was tried in the rollover step.
struct RolloverAttempts<'a> {
    /// The keys that were held at once
    step: &'a RolloverTest,
    /// The keys the step asked for (none on a pad without such a group)
    asked: Vec<KeyCode>,
    /// The most that registered in an attempt with those keys only
    asked_got: &'a [KeyCode],
    /// How many keys the step waited for
    target: usize,
    /// The keyboard has no letters
    pad: bool,
}

/// Judge the rollover step from how it ended and which keys registered.
///
/// The step passes once enough keys registered at once. Fewer at the timeout
/// may be the keyboard's limit or just fewer keys pressed, which the app
/// cannot tell apart, so it is worded as a condition, never as a verdict. And
/// enough keys only show that nothing is blocked if they are keys that can
/// block each other (see [`RolloverTest::is_proven_good`]).
fn rollover_finding(outcome: Option<StepOutcome>, tried: &RolloverAttempts) -> Option<Finding> {
    let max = tried.step.max_keys();
    let finding = |severity, title: String, detail: String, advice: String| {
        Some(Finding::new(severity, "Rollover", title, detail, advice))
    };
    match outcome? {
        StepOutcome::Unsupported => return None,
        StepOutcome::Skipped | StepOutcome::Aborted if max == 0 => return None,
        StepOutcome::Skipped | StepOutcome::Aborted if max < tried.target => {
            return finding(
                Severity::Info,
                format!("Peak of {max} key(s) at once (step not finished)"),
                "Rollover is only judged when the step runs to the end.".to_string(),
                String::new(),
            );
        }
        _ if max == 0 => {
            return finding(
                Severity::Info,
                "Rollover step produced no key presses".to_string(),
                String::new(),
                "Run the auto test again to measure rollover.".to_string(),
            );
        }
        _ => {}
    }
    let modifiers = match tried.step.peak_modifiers() {
        0 => String::new(),
        n => format!(", plus {n} modifier key(s), which do not count"),
    };
    let mut detail = format!(
        "Registered together: {}{modifiers}.",
        key_list(tried.step.peak_keys().iter().copied())
    );
    // Said to an instruction the user may not have followed
    let missing: Vec<KeyCode> = tried
        .asked
        .iter()
        .copied()
        .filter(|k| !tried.asked_got.contains(k))
        .collect();
    let some_missing = tried.asked_got.len() >= 3 && !missing.is_empty();

    if max < tried.target {
        if modifiers.is_empty() {
            detail.push_str(" Shift, Ctrl, Alt and the Windows key do not count.");
        }
        finding(
            if tried.pad {
                Severity::Info
            } else {
                Severity::Warning
            },
            format!("No more than {max} key(s) registered at once"),
            detail,
            format!(
                "If you held more keys than that, the keyboard limits rollover, which \
                 blocks key combinations in games and shortcuts. That is how most office and \
                 laptop keyboards are built, not a defect (some keyboards only reach full \
                 rollover over USB). If you held fewer, this is not a fault: run again and \
                 hold {} or more keys.",
                tried.target
            ),
        )
    } else if max < GOOD_ROLLOVER {
        finding(
            Severity::Info,
            format!("Rollover OK: all {max} key(s) register at once"),
            detail,
            String::new(),
        )
    } else if tried.step.is_proven_good() {
        let limit = if max == GOOD_ROLLOVER {
            "If you held more than 6, this is the 6-key limit of ordinary USB keyboards: \
             plenty for typing and nearly all games. Some keyboards have an NKRO mode that \
             lifts it; see the manual."
        } else {
            ""
        };
        finding(
            Severity::Info,
            format!("Rollover OK: {max} keys at once"),
            detail,
            limit.to_string(),
        )
    } else if some_missing {
        finding(
            Severity::Warning,
            format!(
                "{} did not register together with {}",
                key_list(missing.iter().copied()),
                key_list(tried.asked_got.iter().copied())
            ),
            format!("{max} keys registered at once in another attempt, but those rarely block each other."),
            format!(
                "If you held {} all together, the keyboard blocks some key combinations, \
                 which matters in games. That is how most office and laptop keyboards are \
                 built, not a defect. If you held only some of them, this is not a fault: \
                 run again and hold all of them.",
                key_sentence(&tried.asked)
            ),
        )
    } else {
        let advice = if tried.asked.is_empty() {
            "Whether it does so with every combination was not shown: try keys next to and \
             above one another."
                .to_string()
        } else {
            format!(
                "Keys side by side in one row register together on nearly every keyboard. To \
                 see whether yours blocks other combinations, run again and hold {} together.",
                key_sentence(&tried.asked)
            )
        };
        finding(
            Severity::Info,
            format!("{max} keys at once, but none that usually block each other"),
            detail,
            advice,
        )
    }
}

/// "Q, W and E", in the order given.
fn key_sentence(keys: &[KeyCode]) -> String {
    let names: Vec<_> = keys.iter().map(|k| key_name(*k)).collect();
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.join(""),
    }
}

/// Key names for a finding, in the order they are on the keyboard. The list
/// is never cut: the keys it leaves out are the ones the user looks for.
fn key_list(keys: impl Iterator<Item = KeyCode>) -> String {
    let mut keys: Vec<KeyCode> = keys.collect();
    keys.sort_by_key(|k| reading_order(*k));
    keys.dedup();
    let names: Vec<_> = keys.into_iter().map(key_name).collect();
    names.join(", ")
}

/// A simple text progress bar.
fn progress_bar(fraction: f64, width: usize) -> String {
    let filled = ((fraction.clamp(0.0, 1.0) * width as f64).round()) as usize;
    format!("[{}{}]", "#".repeat(filled), "-".repeat(width - filled))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::test_helpers::{make_event, press, release};
    use crate::tests::KeyboardTest;

    fn ctx_parts() -> (
        PollingRateTest,
        HoldReleaseTest,
        StickinessTest,
        RolloverTest,
        EventTimingTest,
        ShortcutTest,
        VirtualKeyboardTest,
        OemKeyTest,
        KeyboardState,
    ) {
        (
            PollingRateTest::new(10, 100),
            HoldReleaseTest::new(5),
            StickinessTest::new(2000),
            RolloverTest::new(),
            EventTimingTest::new(),
            ShortcutTest::new(),
            VirtualKeyboardTest::new(),
            OemKeyTest::new(),
            KeyboardState::new(),
        )
    }

    macro_rules! ctx {
        ($p:expr) => {
            ctx!($p, 0, &[])
        };
        ($p:expr, $disconnects:expr, $devices:expr) => {
            AnalysisContext {
                polling: &$p.0,
                hold_release: &$p.1,
                stickiness: &$p.2,
                rollover: &$p.3,
                event_timing: &$p.4,
                shortcuts: &$p.5,
                virtual_detect: &$p.6,
                oem_keys: &$p.7,
                keyboard_state: &$p.8,
                keyboards: &[],
                input: &InputPath::default(),
                keyboard_disconnects: $disconnects,
                disconnected_devices: $devices,
            }
        };
    }

    fn evt(key: u16, kind: KeyEventType, at: Instant, delta_us: u64) -> KeyEvent {
        make_event(KeyCode(key), kind, at, delta_us)
    }

    #[test]
    fn new_test_is_idle() {
        let t = AutoTest::new(InputSource::Evdev);
        assert_eq!(t.state(), AutoTestState::Idle);
        assert!(!t.is_running());
        assert_eq!(t.progress(), 0.0);
        assert!(t.current_step().is_none());
        assert!(!t.expected_keys().is_empty());
    }

    #[test]
    fn start_builds_full_sequence_with_releases() {
        let mut t = AutoTest::new(InputSource::Evdev);
        t.start();
        assert!(t.is_running());
        assert_eq!(
            t.steps(),
            &[
                StepKind::Idle,
                StepKind::Sweep,
                StepKind::Hold,
                StepKind::Rollover,
                StepKind::RapidTap
            ]
        );
        assert_eq!(t.current_step(), Some(StepKind::Idle));
    }

    #[test]
    fn start_skips_release_dependent_steps_without_releases() {
        let mut t = AutoTest::new(InputSource::TerminalPressOnly);
        t.start();
        assert_eq!(
            t.steps(),
            &[StepKind::Idle, StepKind::Sweep, StepKind::RapidTap]
        );
        assert!(t
            .outcomes()
            .contains(&(StepKind::Hold, StepOutcome::Unsupported)));
    }

    #[test]
    fn idle_step_completes_after_duration_and_records_phantoms() {
        let mut t = AutoTest::new(InputSource::Evdev);
        let t0 = Instant::now();
        t.start_at(t0);
        assert!(!t.tick_at(t0 + Duration::from_secs(1)));
        assert_eq!(t.current_step(), Some(StepKind::Idle));
        t.process_event(&press(KeyCode(30)));
        assert!(!t.tick_at(t0 + IDLE_DURATION));
        assert_eq!(t.current_step(), Some(StepKind::Sweep));
        assert_eq!(t.outcomes()[0], (StepKind::Idle, StepOutcome::Passed));

        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        let phantom = findings
            .iter()
            .find(|f| f.category == "Phantom input")
            .expect("phantom finding");
        assert_eq!(phantom.severity, Severity::Critical);
        assert!(phantom.detail.contains('A'));
    }

    #[test]
    fn idle_step_ignores_release_of_the_starting_keystroke() {
        let mut t = AutoTest::new(InputSource::Evdev);
        let t0 = Instant::now();
        t.start_at(t0);
        // Shift and A were pressed *before* the test started; their releases
        // arrive during the idle step and must not count as phantom input.
        t.process_event(&release(KeyCode(42)));
        t.process_event(&release(KeyCode(30)));
        t.tick_at(t0 + IDLE_DURATION);
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        assert!(!findings.iter().any(|f| f.category == "Phantom input"));

        // But a press followed by its release during idle is phantom input
        let mut t = AutoTest::new(InputSource::Evdev);
        t.start_at(t0);
        t.process_event(&press(KeyCode(30)));
        t.process_event(&release(KeyCode(30)));
        t.tick_at(t0 + IDLE_DURATION);
        let findings = t.analyze(&ctx!(parts));
        let f = findings
            .iter()
            .find(|f| f.category == "Phantom input")
            .expect("phantom");
        assert!(f.title.starts_with("2 event(s)"));
    }

    #[test]
    fn a_key_pressed_as_the_idle_check_ends_is_not_stuck() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        for source in [InputSource::Evdev, InputSource::TerminalPressOnly] {
            let severity = |key: u16, down: u64, up: Option<u64>| {
                let mut t = AutoTest::new(source);
                t.start_at(t0);
                let key = KeyCode(key);
                t.process_event(&KeyEvent::new(key, KeyEventType::Press, at(down), 0));
                t.tick_at(t0 + IDLE_DURATION);
                assert_eq!(t.current_step(), Some(StepKind::Sweep));
                if let Some(up) = up {
                    t.process_event(&KeyEvent::new(key, KeyEventType::Release, at(up), 0));
                }
                let parts = ctx_parts();
                let findings = t.analyze(&ctx!(parts));
                let mut findings = findings.iter();
                findings
                    .find(|f| f.category == "Phantom input")
                    .map(|f| f.severity)
            };
            // Up after the usual 90 ms, or when a terminal without releases
            // has waited for more, or read late
            for (down, up) in [(2950, 3040), (2700, 3450), (2900, 2990)] {
                assert_eq!(severity(1, down, Some(up)), Some(Severity::Warning));
            }
            // Jammed, for good or until the user got to it
            assert_eq!(severity(1, 1000, None), Some(Severity::Critical));
            assert_eq!(severity(1, 1000, Some(9000)), Some(Severity::Critical));
        }
    }

    /// Findings of a run whose idle step saw `events`, then ran its course.
    fn idle_findings(events: &[(u16, KeyEventType)]) -> Vec<Finding> {
        let mut t = AutoTest::new(InputSource::Evdev);
        let t0 = Instant::now();
        t.start_at(t0);
        for (i, (key, kind)) in events.iter().enumerate() {
            let at = t0 + Duration::from_millis(500 + 60 * i as u64);
            t.process_event(&evt(*key, *kind, at, 0));
        }
        t.tick_at(t0 + IDLE_DURATION);
        let parts = ctx_parts();
        t.analyze(&ctx!(parts))
    }

    #[test]
    fn whole_keystrokes_during_idle_are_a_conditional_warning() {
        use KeyEventType::{Press as P, Release as R};
        // Shift+A pressed again right after starting: a person, most likely
        for events in [
            vec![(42, P), (30, P), (30, R), (42, R)],
            vec![(30, P), (30, R), (30, P), (30, R)],
        ] {
            let findings = idle_findings(&events);
            let f = findings
                .iter()
                .find(|f| f.category == "Phantom input")
                .unwrap();
            assert_eq!(f.severity, Severity::Warning, "{:?}", events);
            assert!(f.advice.starts_with("If you did not touch the keyboard"));
            assert!(f
                .advice
                .contains("If you pressed a key, this is not a fault"));
        }
        // A key left down, or one firing again and again, is a fault
        for events in [
            vec![(30, P)],
            vec![(30, P), (30, R), (30, P), (30, R), (30, P), (30, R)],
        ] {
            let findings = idle_findings(&events);
            let f = findings
                .iter()
                .find(|f| f.category == "Phantom input")
                .unwrap();
            assert_eq!(f.severity, Severity::Critical, "{:?}", events);
            assert!(f.advice.starts_with("If you did not touch the keyboard"));
        }
        assert!(idle_findings(&[])
            .iter()
            .all(|f| f.category != "Phantom input"));
    }

    #[test]
    fn stopping_the_idle_check_with_ctrl_c_is_not_phantom_input() {
        // Ctrl goes down (read from evdev, or reported by the kitty
        // protocol) before the terminal delivers Ctrl+C, which aborts
        let mut t = AutoTest::new(InputSource::Evdev);
        let t0 = Instant::now();
        t.start_at(t0);
        let ms = Duration::from_millis;
        t.process_event(&evt(29, KeyEventType::Press, t0 + ms(1200), 0));
        t.process_event(&evt(46, KeyEventType::Press, t0 + ms(1350), 0));
        t.abort();
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        assert!(
            !findings.iter().any(|f| f.category == "Phantom input"),
            "{:?}",
            findings
        );
        assert!(!findings.iter().any(Finding::is_issue), "{:?}", findings);

        // A key that came and went before the abort is noted, not judged
        let mut t = AutoTest::new(InputSource::Evdev);
        t.start_at(t0);
        t.process_event(&evt(30, KeyEventType::Press, t0 + ms(400), 0));
        t.process_event(&evt(30, KeyEventType::Release, t0 + ms(470), 0));
        t.process_event(&evt(29, KeyEventType::Press, t0 + ms(1200), 0));
        t.abort();
        let findings = t.analyze(&ctx!(parts));
        let f = findings
            .iter()
            .find(|f| f.category == "Phantom input")
            .unwrap();
        assert_eq!(f.severity, Severity::Info);
        assert_eq!(f.detail, "Keys: A");
    }

    #[test]
    fn the_steps_row_says_how_each_step_ended() {
        let steps = |phantom: bool| {
            let mut t = AutoTest::new(InputSource::Evdev);
            let t0 = Instant::now();
            t.start_at(t0);
            if phantom {
                t.process_event(&evt(30, KeyEventType::Press, t0, 0));
            }
            t.tick_at(t0 + IDLE_DURATION);
            t.tick_at(t0 + Duration::from_secs(600));
            assert_eq!(t.current_step(), Some(StepKind::Hold));
            t.abort();
            let rows = t.results(&[]);
            rows.into_iter().find(|r| r.label == "Steps").unwrap().value
        };
        let clean = steps(false);
        assert!(clean.starts_with("Idle check \u{2713}, "), "{clean}");
        assert!(clean.contains("Key sweep timed out"), "{clean}");
        // Input nobody made is no pass
        let phantom = steps(true);
        assert!(phantom.starts_with("Idle check ! (keys"), "{phantom}");
    }

    #[test]
    fn sweep_completes_when_all_expected_keys_seen() {
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_expected_keys(vec![KeyCode(30), KeyCode(31)]);
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION); // -> Sweep
        assert_eq!(t.current_step(), Some(StepKind::Sweep));
        let s = t0 + IDLE_DURATION + Duration::from_millis(200);
        t.process_event(&evt(30, KeyEventType::Press, s, 0));
        t.process_event(&evt(30, KeyEventType::Release, s, 0));
        assert!(!t.tick_at(t0 + Duration::from_secs(4)));
        assert_eq!(t.sweep_seen_count(), 1);
        assert_eq!(t.sweep_missing(), vec![KeyCode(31)]);
        let s = t0 + Duration::from_secs(4);
        t.process_event(&evt(31, KeyEventType::Press, s, 0));
        t.process_event(&evt(31, KeyEventType::Release, s, 0));
        assert!(!t.tick_at(t0 + Duration::from_secs(5)));
        assert_eq!(t.current_step(), Some(StepKind::Hold));
    }

    #[test]
    fn sweep_timeout_reports_dead_keys() {
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_expected_keys(vec![KeyCode(30), KeyCode(31), KeyCode(32)]);
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION);
        let s = t0 + Duration::from_secs(4);
        t.process_event(&evt(30, KeyEventType::Press, s, 0));
        t.process_event(&evt(30, KeyEventType::Release, s, 0));
        // Time out the sweep
        t.tick_at(t0 + IDLE_DURATION + StepKind::Sweep.timeout());
        assert_eq!(t.current_step(), Some(StepKind::Hold));

        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        let dead = findings
            .iter()
            .find(|f| f.category == "Dead keys")
            .expect("dead keys finding");
        assert_eq!(dead.severity, Severity::Critical);
        assert!(dead.title.starts_with("2 key(s)"));
        assert!(dead.detail.contains('S') && dead.detail.contains('D'));
    }

    #[test]
    fn key_held_down_through_the_sweep_is_stuck_not_dead() {
        // Backspace jammed since before the run never sends a press in the
        // sweep. It is reported as stuck (and later as a long hold if it
        // frees up), not as a dead key with "replace the switch" advice.
        let mut parts = ctx_parts();
        let jammed = Instant::now() - Duration::from_secs(5);
        parts
            .2
            .process_event(&evt(14, KeyEventType::Press, jammed, 0));
        parts.2.check_stuck_keys();
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_expected_keys(vec![KeyCode(14), KeyCode(30), KeyCode(31)]);
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION);
        t.process_event(&evt(
            30,
            KeyEventType::Press,
            t0 + Duration::from_secs(4),
            0,
        ));
        t.tick_at(t0 + IDLE_DURATION + StepKind::Sweep.timeout());
        // (Held keys are not judged during the hold step that follows)
        t.abort();
        let findings = t.analyze(&ctx!(parts));
        let dead = findings.iter().find(|f| f.category == "Dead keys").unwrap();
        assert_eq!(dead.detail, "Keys: S");
        assert!(findings
            .iter()
            .any(|f| f.category == "Stuck key" && f.detail.starts_with("Backspace")));

        parts
            .2
            .process_event(&evt(14, KeyEventType::Release, Instant::now(), 0));
        let findings = t.analyze(&ctx!(parts));
        let dead = findings.iter().find(|f| f.category == "Dead keys").unwrap();
        assert_eq!(dead.detail, "Keys: S");
        assert!(findings.iter().any(|f| f.category == "Long hold"));
    }

    #[test]
    fn slow_but_steady_sweep_is_not_cut_off() {
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_expected_keys(vec![KeyCode(30), KeyCode(31), KeyCode(32)]);
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION); // -> Sweep
        let ss = t0 + IDLE_DURATION;
        let secs = Duration::from_secs;
        t.process_event(&evt(30, KeyEventType::Press, ss + secs(60), 0));
        t.process_event(&evt(31, KeyEventType::Press, ss + secs(110), 0));
        // Past the 120 s timeout, but the user is still finding keys
        assert!(!t.tick_at(ss + secs(130)));
        assert_eq!(t.current_step(), Some(StepKind::Sweep));
        t.process_event(&evt(32, KeyEventType::Press, ss + secs(138), 0));
        t.tick_at(ss + secs(139));
        assert_eq!(t.outcome_of(StepKind::Sweep), Some(StepOutcome::Passed));
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        assert!(!findings.iter().any(|f| f.category == "Dead keys"));

        // A sweep that stops making progress still times out: pressing a key
        // that was already verified does not extend it
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_expected_keys(vec![KeyCode(30), KeyCode(31), KeyCode(32)]);
        t.start_at(t0);
        t.tick_at(ss);
        t.process_event(&evt(30, KeyEventType::Press, ss + secs(110), 0));
        t.process_event(&evt(30, KeyEventType::Press, ss + secs(125), 0));
        assert!(!t.tick_at(ss + secs(139)));
        t.tick_at(ss + secs(140));
        assert_eq!(t.outcome_of(StepKind::Sweep), Some(StepOutcome::TimedOut));
        let findings = t.analyze(&ctx!(parts));
        let dead = findings.iter().find(|f| f.category == "Dead keys").unwrap();
        assert!(dead.title.starts_with("2 key(s)"), "{}", dead.title);
    }

    #[test]
    fn a_sweep_left_with_every_key_checked_was_not_skipped() {
        let run = |pressed: &[u16]| {
            let mut t = AutoTest::new(InputSource::Evdev);
            t.set_expected_keys(vec![KeyCode(30), KeyCode(31)]);
            let t0 = Instant::now();
            t.start_at(t0);
            t.tick_at(t0 + IDLE_DURATION);
            let at = t0 + Duration::from_secs(4);
            for key in pressed {
                t.process_event(&KeyEvent::new(KeyCode(*key), KeyEventType::Press, at, 0));
                t.process_event(&KeyEvent::new(KeyCode(*key), KeyEventType::Release, at, 0));
            }
            t.skip_step_at(at + Duration::from_secs(1));
            t.skipped_steps()
        };
        assert_eq!(run(&[30, 31]), []);
        assert_eq!(run(&[30]), [StepKind::Sweep]);
        assert_eq!(run(&[]), [StepKind::Sweep]);
    }

    #[test]
    fn sweep_skip_reports_untested_keys_as_info() {
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_expected_keys(vec![KeyCode(30), KeyCode(31)]);
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION);
        t.skip_step_at(t0 + Duration::from_secs(4));
        assert_eq!(t.current_step(), Some(StepKind::Hold));
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        let f = findings
            .iter()
            .find(|f| f.category == "Not tested")
            .expect("not tested finding");
        assert_eq!(f.severity, Severity::Info);
    }

    #[test]
    fn hold_step_requires_minimum_hold() {
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_expected_keys(vec![]);
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION); // -> Sweep (empty -> passes immediately)
        t.tick_at(t0 + IDLE_DURATION); // -> Hold
        assert_eq!(t.current_step(), Some(StepKind::Hold));

        let s = t0 + Duration::from_secs(4);
        t.process_event(&evt(30, KeyEventType::Press, s, 0));
        t.process_event(&evt(
            30,
            KeyEventType::Release,
            s + Duration::from_millis(200),
            0,
        ));
        assert!(!t.tick_at(s + Duration::from_millis(300)));
        assert_eq!(t.current_step(), Some(StepKind::Hold));

        t.process_event(&evt(30, KeyEventType::Press, s + Duration::from_secs(1), 0));
        t.process_event(&evt(
            30,
            KeyEventType::Release,
            s + Duration::from_secs(1) + MIN_HOLD,
            0,
        ));
        assert!(!t.tick_at(s + Duration::from_secs(2)));
        assert_eq!(t.current_step(), Some(StepKind::Rollover));
    }

    /// The Hold/release finding of a run whose hold step saw `events` (ms
    /// after the step started, key, kind) and then timed out.
    fn hold_timeout(source: InputSource, events: &[(u64, u16, KeyEventType)]) -> Finding {
        let (mut t, t0) = run_at_step(source, StepKind::Hold);
        for (ms, key, kind) in events {
            t.process_event(&evt(*key, *kind, t0 + Duration::from_millis(*ms), 0));
        }
        t.tick_at(t0 + StepKind::Hold.timeout());
        assert_eq!(t.outcome_of(StepKind::Hold), Some(StepOutcome::TimedOut));
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        findings
            .into_iter()
            .find(|f| f.category == "Hold/release")
            .unwrap()
    }

    #[test]
    fn hold_step_timeout_blames_releases_only_when_none_arrived() {
        use KeyEventType::{Press as P, Release as R};
        // Releases did arrive (here: holds of 0.6 s, too short): the step was
        // just not completed, which is not a keyboard issue
        let f = hold_timeout(InputSource::Evdev, &[(1000, 30, P), (1600, 30, R)]);
        assert_eq!(f.severity, Severity::Info, "{:?}", f);
        assert!(!f.advice.contains("evdev"), "{}", f.advice);
        // Nothing pressed at all: the step was not done
        let f = hold_timeout(InputSource::Evdev, &[]);
        assert_eq!(f.severity, Severity::Info);
        assert!(f.title.contains("no key presses"), "{}", f.title);
        // Presses without a single release anywhere: releases do not arrive
        let f = hold_timeout(InputSource::Evdev, &[(1000, 30, P), (5000, 31, P)]);
        assert_eq!(f.severity, Severity::Warning);
        assert!(f.advice.starts_with("If you held and released a key"));
        // On evdev it does not suggest the input path already in use
        assert!(!f.advice.contains("evdev"), "{}", f.advice);
        let f = hold_timeout(InputSource::TerminalWithRelease, &[(1000, 30, P)]);
        assert_eq!(f.severity, Severity::Warning);
        assert_eq!(
            f.advice.contains("evdev"),
            cfg!(target_os = "linux"),
            "{}",
            f.advice
        );
    }

    #[test]
    fn key_held_from_the_sweep_into_the_next_step_is_not_unreleased() {
        // The sweep ends on the last key's press; the user holds that key
        // (Space) on into the hold step. Down, not stuck, not a fault.
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_expected_keys(vec![KeyCode(57)]);
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION);
        let mut parts = ctx_parts();
        let space = evt(57, KeyEventType::Press, t0 + Duration::from_secs(4), 0);
        t.process_event(&space);
        parts.2.process_event(&space);
        parts.8.process_event(&space);
        t.tick_at(t0 + Duration::from_secs(4));
        assert_eq!(t.current_step(), Some(StepKind::Hold));
        let findings = t.analyze(&ctx!(parts));
        assert!(!findings.iter().any(Finding::is_issue), "{:?}", findings);

        // A key jammed in the sweep is one Stuck key finding, not two
        let jammed = Instant::now() - Duration::from_secs(5);
        let mut parts = ctx_parts();
        let backspace = evt(14, KeyEventType::Press, jammed, 0);
        parts.2.process_event(&backspace);
        parts.8.process_event(&backspace);
        t.process_event(&evt(
            14,
            KeyEventType::Press,
            t0 + Duration::from_secs(5),
            0,
        ));
        t.abort();
        let findings = t.analyze(&ctx!(parts));
        let issues: Vec<&str> = findings
            .iter()
            .filter(|f| f.is_issue())
            .map(|f| f.category)
            .collect();
        assert_eq!(issues, vec!["Stuck key"]);
    }

    #[test]
    fn summary_is_red_only_for_a_critical_finding() {
        let warning = Finding::new(Severity::Warning, "Connection", "t", "", "");
        let critical = Finding::new(Severity::Critical, "Dead keys", "t", "", "");
        let info = Finding::new(Severity::Info, "Polling rate", "t", "", "");
        assert_eq!(issues_status(std::slice::from_ref(&info)), ResultStatus::Ok);
        assert_eq!(
            issues_status(&[info.clone(), warning.clone()]),
            ResultStatus::Warning
        );
        assert_eq!(
            issues_status(&[warning.clone(), critical, info]),
            ResultStatus::Error
        );
        // The finished run's status row follows the same rule
        let mut t = AutoTest::new(InputSource::Evdev);
        t.start();
        t.abort();
        let status =
            |rows: Vec<TestResult>| rows.into_iter().find(|r| r.label == "Status").unwrap();
        let row = status(t.results(&[warning]));
        assert_eq!(row.status, ResultStatus::Warning);
        assert!(row.value.contains("1 issue(s)"), "{}", row.value);
        // Nothing found is no good news in a run that was cut short
        assert_eq!(status(t.results(&[])).status, ResultStatus::Info);
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::RapidTap);
        t.skip_step_at(t0);
        let row = status(t.results(&[]));
        assert_eq!(row.status, ResultStatus::Info);
        assert!(row.value.starts_with("Over, 5 step(s) skipped"), "{row:?}");
        assert!(t.clean_run_summary().contains("not complete"));
    }

    /// Start a run and skip ahead to `step`, with no keys expected in the sweep.
    fn run_at_step(source: InputSource, step: StepKind) -> (AutoTest, Instant) {
        let mut t = AutoTest::new(source);
        t.set_expected_keys(vec![]);
        let t0 = Instant::now();
        t.start_at(t0);
        while t.current_step() != Some(step) {
            t.skip_step_at(t0);
        }
        (t, t0)
    }

    /// Press `keys` together at `at`, then release them all 500 ms later.
    fn chord(t: &mut AutoTest, keys: &[u16], at: Instant) {
        for (i, k) in keys.iter().enumerate() {
            let when = at + Duration::from_millis(i as u64 * 10);
            t.process_event(&evt(*k, KeyEventType::Press, when, 0));
        }
        for (i, k) in keys.iter().enumerate() {
            let when = at + Duration::from_millis(500 + i as u64 * 10);
            t.process_event(&evt(*k, KeyEventType::Release, when, 0));
        }
    }

    #[test]
    fn rollover_step_records_peak_and_completes_after_release() {
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::Rollover);
        let s = t0 + Duration::from_secs(4);
        chord(&mut t, &[30, 31, 32, 33, 34, 35, 36], s);
        // Not yet: the user may be about to try with more keys
        assert!(!t.tick_at(s + Duration::from_millis(2600)));
        assert_eq!(t.current_step(), Some(StepKind::Rollover));
        assert!(!t.tick_at(s + ROLLOVER_GRACE + Duration::from_secs(1)));
        assert_eq!(t.current_step(), Some(StepKind::RapidTap));

        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        let r = findings
            .iter()
            .find(|f| f.category == "Rollover")
            .expect("rollover finding");
        assert_eq!(r.severity, Severity::Info);
        assert!(r.title.contains("7 keys"), "{}", r.title);
    }

    #[test]
    fn rollover_low_first_attempt_keeps_the_step_open() {
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::Rollover);
        let s = t0 + Duration::from_secs(4);
        // A tentative first try with two keys, then a pause
        chord(&mut t, &[30, 31], s);
        assert!(!t.tick_at(s + Duration::from_secs(3)));
        assert_eq!(t.current_step(), Some(StepKind::Rollover));
        // The real attempt
        let s = s + Duration::from_secs(4);
        chord(&mut t, &[30, 31, 32, 33, 34, 35], s);
        assert!(!t.tick_at(s + ROLLOVER_GRACE + Duration::from_secs(1)));
        assert_eq!(t.current_step(), Some(StepKind::RapidTap));
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        assert!(!findings.iter().any(Finding::is_issue), "{:?}", findings);
    }

    #[test]
    fn rollover_timeout_with_low_peak_is_a_conditional_warning() {
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::Rollover);
        chord(&mut t, &[30, 31, 32, 33], t0 + Duration::from_secs(1));
        t.tick_at(t0 + StepKind::Rollover.timeout());
        assert_eq!(
            t.outcomes().last(),
            Some(&(StepKind::Rollover, StepOutcome::TimedOut))
        );
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        let r = findings.iter().find(|f| f.category == "Rollover").unwrap();
        // Could be the keyboard or the user: worth a look, never "Critical",
        // and worded so pressing few keys is not called a keyboard limit.
        assert_eq!(r.severity, Severity::Warning);
        assert!(r.title.contains("4 key(s)"), "{}", r.title);
        assert!(r.advice.contains("If you held fewer, this is not a fault"));
    }

    #[test]
    fn rollover_low_peak_says_that_modifiers_were_not_counted() {
        // A user who held Shift, Ctrl and three letters sees a lower count
        // than they pressed, whether or not (Windows console) the input
        // source reports modifiers at all
        for keys in [&[30u16, 31, 32][..], &[42, 29, 30, 31, 32]] {
            let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::Rollover);
            chord(&mut t, keys, t0 + Duration::from_secs(4));
            t.tick_at(t0 + StepKind::Rollover.timeout());
            let parts = ctx_parts();
            let findings = t.analyze(&ctx!(parts));
            let r = findings.iter().find(|f| f.category == "Rollover").unwrap();
            assert_eq!(r.severity, Severity::Warning);
            assert!(r.title.contains("3 key(s)"), "{}", r.title);
            assert!(r.detail.contains("do not count"), "{}", r.detail);
            assert_eq!(r.detail.contains("plus 2 modifier"), keys.len() == 5);
        }
    }

    #[test]
    fn the_rollover_step_does_not_ask_for_a_key_the_sweep_missed() {
        let mut t = AutoTest::new(InputSource::Evdev);
        assert_eq!(key_sentence(&t.rollover_keys()), "Q, W, E, A, S and D");
        // S is dead: held with the others it would look blocked
        t.seen_keys = (16..=25).chain(32..=38).chain([30]).map(KeyCode).collect();
        assert_eq!(key_sentence(&t.rollover_keys()), "U, I, O, J, K and L");
        // Neither group works in full, but there are letters
        t.seen_keys.remove(&KeyCode(36));
        assert_eq!(key_sentence(&t.rollover_keys()), "Q, W, E, A, S and D");
        assert_eq!(t.rollover_target(), GOOD_ROLLOVER);
        assert!(StepKind::Rollover
            .instruction()
            .contains("Q, W, E, A, S and D"));
        assert_eq!(key_sentence(&[KeyCode(57)]), "Space");
        assert_eq!(key_sentence(&[]), "");
    }

    #[test]
    fn a_pad_is_only_asked_for_the_keys_it_showed() {
        let mut t = AutoTest::new(InputSource::Evdev);
        t.seen_keys = [183, 184, 185, 186].map(KeyCode).into();
        // The sweep may still be going on, or have been cut short
        assert_eq!(t.rollover_target(), GOOD_ROLLOVER);
        t.outcomes.push((StepKind::Sweep, StepOutcome::Skipped));
        assert_eq!(t.rollover_target(), GOOD_ROLLOVER);
        t.outcomes = vec![(StepKind::Sweep, StepOutcome::Passed)];
        assert_eq!(t.rollover_target(), 4);
        assert!(t.instruction(StepKind::Rollover).contains("all 4 keys"));
        // A single letter means a keyboard
        t.seen_keys.insert(KeyCode(30));
        assert_eq!(t.rollover_target(), GOOD_ROLLOVER);
    }

    #[test]
    fn rapid_taps_are_counted_for_the_key_that_was_tapped() {
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::RapidTap);
        let ms = |ms| t0 + Duration::from_millis(ms);
        // Enter brushed, J tapped a few times, a pause, then 30 taps
        let taps = [(28u16, 1000u64)]
            .into_iter()
            .chain((0..4).map(|i| (36, 2000 + i * 150)))
            .chain((0..30).map(|i| (36, 4000 + i * 150)));
        for (key, at) in taps {
            t.process_event(&evt(key, KeyEventType::Press, ms(at), 0));
            t.process_event(&evt(key, KeyEventType::Release, ms(at + 60), 0));
        }
        // Five seconds from the first of the 30, not from the Enter
        t.tick_at(ms(8900));
        assert_eq!(t.current_step(), Some(StepKind::RapidTap));
        t.tick_at(ms(9000));
        assert!(t.is_complete());
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        let f = findings.iter().find(|f| f.category == "Rapid tap").unwrap();
        // 29 gaps in 4.35 s
        assert!(
            f.title.contains("30 presses in 4.3s (6.7 per second)"),
            "{f:?}"
        );
        assert!(f.detail.contains("Key tapped: J"), "{f:?}");
    }

    #[test]
    fn terminal_timestamps_do_not_show_a_dropout() {
        // Let go and pressed again, both read in one go after a busy moment
        for (source, dropouts) in [
            (InputSource::TerminalWithRelease, 0),
            (InputSource::Evdev, 1),
        ] {
            let (mut t, t0) = run_at_step(source, StepKind::Hold);
            let s = t0 + Duration::from_secs(1);
            for (at, kind) in [
                (0, KeyEventType::Press),
                (1000, KeyEventType::Release),
                (1030, KeyEventType::Press),
                (1500, KeyEventType::Release),
            ] {
                t.process_event(&evt(30, kind, s + Duration::from_millis(at), 0));
            }
            assert_eq!(t.hold_dropouts.len(), dropouts, "{source:?}");
        }
    }

    #[test]
    fn rollover_skipped_step_is_not_judged() {
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::Rollover);
        chord(&mut t, &[30, 31], t0 + Duration::from_secs(1));
        t.skip_step_at(t0 + Duration::from_secs(3));
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        let r = findings.iter().find(|f| f.category == "Rollover").unwrap();
        assert_eq!(r.severity, Severity::Info);
        assert!(r.title.contains("not finished"));
    }

    #[test]
    fn rapid_tap_in_press_only_terminal_completes_without_judging_chatter() {
        let mut t = AutoTest::new(InputSource::TerminalPressOnly);
        t.set_expected_keys(vec![]);
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION); // -> Sweep (empty)
        t.tick_at(t0 + IDLE_DURATION); // -> RapidTap
        assert_eq!(t.current_step(), Some(StepKind::RapidTap));

        let s = t0 + Duration::from_secs(4);
        // Normal taps 80ms apart, with one 2ms double-fire
        let mut at = s;
        for i in 0..10 {
            t.process_event(&evt(30, KeyEventType::Press, at, 80_000));
            if i == 5 {
                at += Duration::from_millis(2);
                t.process_event(&evt(30, KeyEventType::Press, at, 2_000));
            }
            at += Duration::from_millis(80);
        }
        assert!(!t.tick_at(s + Duration::from_secs(1)));
        assert!(t.tick_at(s + RAPID_TAP_DURATION));
        assert_eq!(t.state(), AutoTestState::Complete);
        assert_eq!(t.progress(), 1.0);

        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        // Read-time timestamps cannot show chatter: say so, do not guess
        let chatter = findings
            .iter()
            .find(|f| f.category == "Key chatter")
            .expect("chatter finding");
        assert_eq!(chatter.severity, Severity::Info);
        assert!(chatter.title.contains("cannot be measured"));
        // Press-only terminals get the capture limitation, as information
        let limited = findings
            .iter()
            .find(|f| f.category == "Limited capture")
            .expect("limited capture finding");
        assert_eq!(limited.severity, Severity::Info);
        assert!(!findings.iter().any(Finding::is_issue), "{:?}", findings);
        // The listener counts every tap; only the timing is approximate
        let rapid = findings.iter().find(|f| f.category == "Rapid tap").unwrap();
        assert!(rapid.title.starts_with("11 presses"), "{}", rapid.title);
        assert!(rapid.detail.contains("approximate"), "{}", rapid.detail);
        assert!(!rapid.detail.contains("undercounted"), "{}", rapid.detail);
        // Sorted most severe first
        assert!(findings.windows(2).all(|w| w[0].severity >= w[1].severity));
    }

    /// Feed `events` to the run and to the bounce test, as App does.
    fn feed_both(t: &mut AutoTest, bounce: &mut HoldReleaseTest, events: &[KeyEvent]) {
        for e in events {
            t.process_event(e);
            bounce.process_event(e);
        }
    }

    /// Taps of `key` every 100 ms (40 ms down) from `at`; the taps listed in
    /// `chatter` re-close the switch 6 ms after it opened.
    fn taps(key: u16, at: Instant, count: u64, chatter: &[u64]) -> Vec<KeyEvent> {
        let ms = Duration::from_millis;
        let mut events = Vec::new();
        for i in 0..count {
            let down = at + ms(i * 100);
            events.push(evt(key, KeyEventType::Press, down, 0));
            events.push(evt(key, KeyEventType::Release, down + ms(40), 0));
            if chatter.contains(&i) {
                events.push(evt(key, KeyEventType::Press, down + ms(46), 0));
                events.push(evt(key, KeyEventType::Release, down + ms(54), 0));
            }
        }
        events
    }

    #[test]
    fn rapid_tap_chatter_detected_with_evdev() {
        // The switch registers two of ten taps twice: a fault
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::RapidTap);
        let mut parts = ctx_parts();
        let s = t0 + Duration::from_secs(1);
        feed_both(&mut t, &mut parts.1, &taps(30, s, 10, &[4, 7]));
        let findings = t.analyze(&ctx!(parts));
        let bounce = findings
            .iter()
            .find(|f| f.category == "Switch bounce")
            .expect("bounce finding");
        assert_eq!(bounce.severity, Severity::Critical);
        assert_eq!(bounce.detail, "A (2 bounces)");
        // One fault, one finding
        assert_eq!(findings.iter().filter(|f| f.is_issue()).count(), 1);
    }

    #[test]
    fn a_single_bounce_is_a_conditional_warning() {
        // One doubled keystroke is worth a look, not yet a pattern
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::RapidTap);
        let mut parts = ctx_parts();
        let s = t0 + Duration::from_secs(1);
        feed_both(&mut t, &mut parts.1, &taps(30, s, 10, &[4]));
        let findings = t.analyze(&ctx!(parts));
        let bounce = findings
            .iter()
            .find(|f| f.category == "Switch bounce")
            .expect("bounce finding");
        assert_eq!(bounce.severity, Severity::Warning);
        assert_eq!(bounce.detail, "A (1 bounce)");
        assert!(bounce.advice.contains("if it bounces again"));
        // A wired keyboard has no radio to blame
        assert!(!bounce.advice.contains("wireless"), "{}", bounce.advice);
    }

    /// Taps of `key` every 90 ms (35 ms down) from `at` on a wireless
    /// keyboard whose radio holds every release back until the next press
    /// (0.1 ms before it): normal fast tapping with no gaps at all.
    fn radio_bunched_taps(key: u16, at: Instant, count: u64) -> Vec<KeyEvent> {
        let ms = Duration::from_millis;
        let mut events = Vec::new();
        for i in 0..count {
            let down = at + ms(i * 90);
            events.push(evt(key, KeyEventType::Press, down, 0));
            let up = if i + 1 == count {
                down + ms(35)
            } else {
                down + ms(90) - Duration::from_micros(100)
            };
            events.push(evt(key, KeyEventType::Release, up, 0));
        }
        events
    }

    #[test]
    fn radio_bunched_tapping_is_not_chatter() {
        // A healthy Bluetooth keyboard during the rapid-tap step: every
        // release arrives late, together with the next press
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::RapidTap);
        let mut parts = ctx_parts();
        let s = t0 + Duration::from_secs(1);
        let events = radio_bunched_taps(30, s, 50);
        parts.1.note_wireless_keys(&[KeyCode(30)]);
        feed_both(&mut t, &mut parts.1, &events);
        let findings = t.analyze(&ctx!(parts));
        assert!(!findings.iter().any(Finding::is_issue), "{:?}", findings);

        // Not flagged on a keyboard taken for wired either (a receiver
        // whose name gives nothing away)
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::RapidTap);
        let mut parts = ctx_parts();
        let s = t0 + Duration::from_secs(1);
        feed_both(&mut t, &mut parts.1, &radio_bunched_taps(30, s, 50));
        let findings = t.analyze(&ctx!(parts));
        assert!(!findings.iter().any(Finding::is_issue), "{:?}", findings);
    }

    #[test]
    fn bounces_over_a_wireless_link_stay_a_warning_that_says_so() {
        // Three stalls of a 2.4 GHz link that each delivered a whole tap
        // (release, press, release) at once: the shape of a release bounce,
        // but a radio can do it again and again, so it is not a verdict
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::RapidTap);
        let mut parts = ctx_parts();
        parts.1.note_wireless_keys(&[KeyCode(30)]);
        let s = t0 + Duration::from_secs(1);
        let us = Duration::from_micros;
        let mut events = Vec::new();
        for i in 0..3u64 {
            let down = s + Duration::from_millis(i * 400);
            let burst = down + Duration::from_millis(150);
            events.push(evt(30, KeyEventType::Press, down, 0));
            events.push(evt(30, KeyEventType::Release, burst, 0));
            events.push(evt(30, KeyEventType::Press, burst + us(80), 0));
            events.push(evt(30, KeyEventType::Release, burst + us(160), 0));
        }
        feed_both(&mut t, &mut parts.1, &events);
        let findings = t.analyze(&ctx!(parts));
        let bounce = findings
            .iter()
            .find(|f| f.category == "Switch bounce")
            .expect("bounce finding");
        assert_eq!(bounce.severity, Severity::Warning);
        assert_eq!(bounce.detail, "A (3 bounces, wireless)");
        assert!(bounce.advice.contains("wireless link"), "{}", bounce.advice);
        assert!(bounce.advice.contains("cable"), "{}", bounce.advice);
        assert!(
            bounce.advice.contains("already was on its cable"),
            "{}",
            bounce.advice
        );

        // A wired key that chatters twice next to it is still a fault, and
        // the wireless key keeps its caveat
        feed_both(
            &mut t,
            &mut parts.1,
            &taps(31, s + Duration::from_secs(3), 5, &[1, 3]),
        );
        let findings = t.analyze(&ctx!(parts));
        let bounce = findings
            .iter()
            .find(|f| f.category == "Switch bounce")
            .unwrap();
        assert_eq!(bounce.severity, Severity::Critical);
        assert_eq!(bounce.detail, "A (3 bounces, wireless), S (2 bounces)");
        assert!(bounce.advice.contains("wireless link"), "{}", bounce.advice);
    }

    #[test]
    fn a_contact_dropping_out_during_the_hold_step_is_reported() {
        // Space held for 2 s on a wired keyboard, its contact open for 3 ms
        // at 1.2 s: the hold step passes on the first 1.2 s, and the dropout
        // is a bounce, not something hidden behind "reported correctly"
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::Hold);
        let mut parts = ctx_parts();
        let s = t0 + Duration::from_secs(1);
        let ms = Duration::from_millis;
        feed_both(
            &mut t,
            &mut parts.1,
            &[
                evt(57, KeyEventType::Press, s, 0),
                evt(57, KeyEventType::Release, s + ms(1200), 0),
                evt(57, KeyEventType::Press, s + ms(1203), 0),
                evt(57, KeyEventType::Release, s + ms(2000), 0),
            ],
        );
        t.tick_at(s + ms(2100));
        let findings = t.analyze(&ctx!(parts));
        let bounce = findings
            .iter()
            .find(|f| f.category == "Switch bounce")
            .expect("bounce finding");
        assert_eq!(bounce.severity, Severity::Warning);
        assert_eq!(bounce.detail, "Space (1 bounce, while held)");
        // The contact opened under the finger: the advice does not say it
        // closed for less time than a finger holds a key
        assert!(
            bounce.advice.contains("closed or opened for a moment"),
            "{}",
            bounce.advice
        );
        assert!(
            !bounce.advice.contains("less time than a finger holds"),
            "{}",
            bounce.advice
        );
    }

    #[test]
    fn a_single_bounce_over_a_wireless_link_is_worded_for_the_radio_first() {
        // A healthy Bluetooth keyboard: one stall during the rapid-tap step
        // delivers a whole tap of A at once
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::RapidTap);
        let mut parts = ctx_parts();
        parts.1.note_wireless_keys(&[KeyCode(30)]);
        let s = t0 + Duration::from_secs(1);
        let burst = s + Duration::from_millis(150);
        let us = Duration::from_micros;
        feed_both(
            &mut t,
            &mut parts.1,
            &[
                evt(30, KeyEventType::Press, s, 0),
                evt(30, KeyEventType::Release, burst, 0),
                evt(30, KeyEventType::Press, burst + us(80), 0),
                evt(30, KeyEventType::Release, burst + us(160), 0),
            ],
        );
        let findings = t.analyze(&ctx!(parts));
        let bounce = findings
            .iter()
            .find(|f| f.category == "Switch bounce")
            .expect("bounce finding");
        assert_eq!(bounce.severity, Severity::Warning);
        assert_eq!(bounce.detail, "A (1 bounce, wireless)");
        // A second stall is no verdict either, so the advice must not say a
        // second bounce means replacing the switch
        assert!(
            bounce.advice.starts_with("A keystroke arrived doubled"),
            "{}",
            bounce.advice
        );
        // A keyboard taken for wireless on its cable is not sent to the cable
        assert!(
            bounce.advice.contains("already was on its cable"),
            "{}",
            bounce.advice
        );
        assert!(
            !bounce.advice.contains("worn or dirty"),
            "{}",
            bounce.advice
        );
        assert!(
            !bounce.advice.contains("if it bounces again"),
            "{}",
            bounce.advice
        );
        assert!(bounce.advice.contains("cable"), "{}", bounce.advice);

        // Next to a wired key that bounced once, the switch advice is back
        // for that key, and the wireless caveat stays
        feed_both(
            &mut t,
            &mut parts.1,
            &taps(31, s + Duration::from_secs(2), 5, &[1]),
        );
        let findings = t.analyze(&ctx!(parts));
        let bounce = findings
            .iter()
            .find(|f| f.category == "Switch bounce")
            .unwrap();
        assert_eq!(bounce.severity, Severity::Warning);
        assert_eq!(bounce.detail, "A (1 bounce, wireless), S (1 bounce)");
        assert!(
            bounce.advice.contains("if it bounces again"),
            "{}",
            bounce.advice
        );
        assert!(bounce.advice.contains("wireless link"), "{}", bounce.advice);
    }

    #[test]
    fn a_key_typed_on_a_wireless_and_a_wired_keyboard_is_judged_by_its_wired_bounces() {
        // A laptop with a Bluetooth keyboard: a radio stall on A over the
        // Bluetooth keyboard, then A chatters twice on the laptop's own
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::RapidTap);
        let mut parts = ctx_parts();
        let s = t0 + Duration::from_secs(1);
        let burst = s + Duration::from_millis(150);
        let us = Duration::from_micros;
        parts.1.note_wireless_keys(&[KeyCode(30)]);
        feed_both(
            &mut t,
            &mut parts.1,
            &[
                evt(30, KeyEventType::Press, s, 0),
                evt(30, KeyEventType::Release, burst, 0),
                evt(30, KeyEventType::Press, burst + us(80), 0),
                evt(30, KeyEventType::Release, burst + us(160), 0),
            ],
        );
        parts.1.note_wireless_keys(&[]);
        feed_both(
            &mut t,
            &mut parts.1,
            &taps(30, s + Duration::from_secs(1), 5, &[1]),
        );
        let findings = t.analyze(&ctx!(parts));
        let bounce = findings
            .iter()
            .find(|f| f.category == "Switch bounce")
            .expect("bounce finding");
        // One on each link: not a pattern yet
        assert_eq!(bounce.severity, Severity::Warning);
        assert_eq!(bounce.detail, "A (2 bounces, 1 wireless)");

        feed_both(
            &mut t,
            &mut parts.1,
            &taps(30, s + Duration::from_secs(2), 5, &[3]),
        );
        let findings = t.analyze(&ctx!(parts));
        let bounce = findings
            .iter()
            .find(|f| f.category == "Switch bounce")
            .unwrap();
        assert_eq!(bounce.severity, Severity::Critical);
        assert_eq!(bounce.detail, "A (3 bounces, 1 wireless)");
    }

    #[test]
    fn held_laptop_hotkey_is_not_chatter() {
        // A volume key with an atkbd force-release quirk held for a second:
        // typematic presses every 33 ms, each released by the driver a few
        // µs later. The key never reports its own release: not a fault.
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::Sweep);
        let mut parts = ctx_parts();
        let mut events = Vec::new();
        let mut at = t0 + Duration::from_secs(1);
        for i in 0..25u64 {
            events.push(evt(115, KeyEventType::Press, at, 0));
            events.push(evt(
                115,
                KeyEventType::Release,
                at + Duration::from_micros(5),
                0,
            ));
            at += if i == 0 {
                Duration::from_millis(250)
            } else {
                Duration::from_micros(33_333)
            };
        }
        feed_both(&mut t, &mut parts.1, &events);
        let findings = t.analyze(&ctx!(parts));
        assert!(!findings.iter().any(Finding::is_issue), "{:?}", findings);
    }

    #[test]
    fn fast_human_tapping_is_not_chatter() {
        // 12 taps/s, about as fast as one finger goes, quantized to a 125 Hz
        // grid (88 ms period, 40 ms down, 48 ms up), plus a quick double-tap
        // on another key (key up 32 ms, presses 72 ms apart)
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::RapidTap);
        let mut parts = ctx_parts();
        let s = t0 + Duration::from_secs(1);
        let ms = Duration::from_millis;
        let mut events = Vec::new();
        for i in 0..40u64 {
            let at = s + ms(i * 88);
            events.push(evt(30, KeyEventType::Press, at, 0));
            events.push(evt(30, KeyEventType::Release, at + ms(40), 0));
        }
        let d = s + Duration::from_secs(5);
        events.push(evt(31, KeyEventType::Press, d, 0));
        events.push(evt(31, KeyEventType::Release, d + ms(40), 0));
        events.push(evt(31, KeyEventType::Press, d + ms(72), 0));
        feed_both(&mut t, &mut parts.1, &events);
        let findings = t.analyze(&ctx!(parts));
        assert!(
            !findings.iter().any(|f| f.category == "Switch bounce"),
            "{:?}",
            findings
        );
    }

    #[test]
    fn chatter_not_judged_from_terminal_timestamps() {
        // A burst read in one go gets near-identical read-time timestamps
        let (mut t, t0) = run_at_step(InputSource::TerminalWithRelease, StepKind::RapidTap);
        let s = t0 + Duration::from_secs(1);
        for i in 0..4u64 {
            let at = s + Duration::from_micros(i * 300);
            t.process_event(&evt(30, KeyEventType::Press, at, 0));
            t.process_event(&evt(
                30,
                KeyEventType::Release,
                at + Duration::from_micros(100),
                0,
            ));
        }
        t.abort();
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        let chatter = findings
            .iter()
            .find(|f| f.category == "Key chatter")
            .unwrap();
        assert_eq!(chatter.severity, Severity::Info);
    }

    #[test]
    fn tap_rate_uses_the_measured_span() {
        assert_eq!(tap_rate(11, Duration::from_secs(1)), Some(10.0));
        assert_eq!(tap_rate(1, Duration::from_secs(1)), None);
        assert_eq!(tap_rate(5, Duration::ZERO), None);
    }

    #[test]
    fn rapid_tap_rate_reflects_an_aborted_step() {
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::RapidTap);
        let s = t0 + Duration::from_secs(1);
        // 11 presses 100 ms apart (10/s for one second), then abort
        for i in 0..11u64 {
            let at = s + Duration::from_millis(i * 100);
            t.process_event(&evt(30, KeyEventType::Press, at, 0));
            t.process_event(&evt(
                30,
                KeyEventType::Release,
                at + Duration::from_millis(40),
                0,
            ));
        }
        t.abort();
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        let f = findings.iter().find(|f| f.category == "Rapid tap").unwrap();
        assert!(
            f.title.contains("11 presses in 1.0s (10.0 per second)"),
            "{}",
            f.title
        );
    }

    #[test]
    fn clean_run_reports_no_issues() {
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_expected_keys(vec![KeyCode(30)]);
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION); // -> Sweep
        let s = t0 + Duration::from_secs(4);
        t.process_event(&evt(30, KeyEventType::Press, s, 0));
        t.process_event(&evt(
            30,
            KeyEventType::Release,
            s + Duration::from_millis(60),
            0,
        ));
        t.tick_at(s + Duration::from_millis(100)); // -> Hold
        t.process_event(&evt(30, KeyEventType::Press, s + Duration::from_secs(1), 0));
        t.process_event(&evt(
            30,
            KeyEventType::Release,
            s + Duration::from_secs(2),
            0,
        ));
        t.tick_at(s + Duration::from_secs(2) + HOLD_SETTLE); // -> Rollover
        let r = s + Duration::from_secs(3);
        for (i, k) in (30u16..37).enumerate() {
            t.process_event(&evt(
                k,
                KeyEventType::Press,
                r + Duration::from_millis(i as u64 * 20),
                0,
            ));
        }
        for (i, k) in (30u16..37).enumerate() {
            t.process_event(&evt(
                k,
                KeyEventType::Release,
                r + Duration::from_millis(400 + i as u64 * 20),
                0,
            ));
        }
        t.tick_at(r + ROLLOVER_GRACE + Duration::from_secs(1)); // -> RapidTap
        let q = r + Duration::from_secs(5);
        for i in 0..20u64 {
            t.process_event(&evt(
                30,
                KeyEventType::Press,
                q + Duration::from_millis(i * 70),
                70_000,
            ));
            t.process_event(&evt(
                30,
                KeyEventType::Release,
                q + Duration::from_millis(i * 70 + 30),
                30_000,
            ));
        }
        assert!(t.tick_at(q + RAPID_TAP_DURATION));
        assert_eq!(t.state(), AutoTestState::Complete);
        assert!(t.outcomes().iter().all(|(_, o)| *o == StepOutcome::Passed));

        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        assert!(!findings.iter().any(Finding::is_issue), "{:?}", findings);
        assert_eq!(findings[0].category, "Summary");
        assert!(findings[0].title.contains("no issues"));
        assert!(findings
            .iter()
            .any(|f| f.category == "Rollover" && f.title.contains("7 keys")));
        // 20 presses 70 ms apart: 19 intervals over 1.33 s
        assert!(findings
            .iter()
            .any(|f| f.category == "Rapid tap" && f.title.contains("14.3 per second")));
    }

    #[test]
    fn analyze_surfaces_continuous_test_findings() {
        // Bounce + stuck keys from the other tests are reported even without a run
        let mut parts = ctx_parts();
        let t0 = Instant::now();
        parts.1.process_event(&evt(30, KeyEventType::Press, t0, 0));
        parts.1.process_event(&evt(
            30,
            KeyEventType::Release,
            t0 + Duration::from_millis(1),
            0,
        ));
        parts.1.process_event(&evt(
            30,
            KeyEventType::Press,
            t0 + Duration::from_millis(2),
            0,
        ));
        // (Nothing is said about it before the finger's own contact ends: a
        // macro starts the same way)
        parts.1.process_event(&evt(
            30,
            KeyEventType::Release,
            t0 + Duration::from_millis(82),
            0,
        ));
        let t = AutoTest::new(InputSource::Evdev);
        let findings = t.analyze(&ctx!(parts));
        assert!(findings.iter().any(|f| f.category == "Switch bounce"));

        // The same burst from a terminal is read-time stamps, not a bounce
        let t = AutoTest::new(InputSource::TerminalWithRelease);
        let findings = t.analyze(&ctx!(parts));
        assert!(!findings.iter().any(|f| f.category == "Switch bounce"));
        assert!(!findings.iter().any(Finding::is_issue), "{:?}", findings);
    }

    #[test]
    fn analyze_reports_polling_rate_from_quantized_timestamps() {
        let mut parts = ctx_parts();
        let t0 = Instant::now();
        // 30 presses rolling over four keys, exactly 8ms*k apart -> 125 Hz grid
        let mut at = t0;
        for i in 0..30u64 {
            let gap = Duration::from_millis(8 * (3 + i % 4)); // 24..56ms
            at += gap;
            let key = 30 + (i % 4) as u16;
            parts
                .0
                .process_event(&evt(key, KeyEventType::Press, at, gap.as_micros() as u64));
        }
        let t = AutoTest::new(InputSource::Evdev);
        let findings = t.analyze(&ctx!(parts));
        let p = findings
            .iter()
            .find(|f| f.category == "Polling rate")
            .expect("polling finding");
        assert!(p.title.contains("8 ms"), "{}", p.title);
        assert!(p.title.contains("125 Hz"), "{}", p.title);
    }

    #[test]
    fn abort_keeps_observations() {
        let mut t = AutoTest::new(InputSource::Evdev);
        let t0 = Instant::now();
        t.start_at(t0);
        t.process_event(&press(KeyCode(30)));
        t.tick_at(t0 + IDLE_DURATION);
        t.abort();
        assert_eq!(t.state(), AutoTestState::Aborted);
        assert!(!t.is_running());
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        assert!(findings.iter().any(|f| f.category == "Phantom input"));
        let rows = t.results(&findings);
        assert!(rows.iter().any(|r| r.value.contains("Aborted")));
    }

    #[test]
    fn reset_returns_to_idle() {
        let mut t = AutoTest::new(InputSource::Evdev);
        t.start();
        t.process_event(&press(KeyCode(30)));
        t.reset();
        assert_eq!(t.state(), AutoTestState::Idle);
        assert!(t.steps().is_empty());
        assert!(t.verified_keys().is_empty());
    }

    #[test]
    fn results_render_each_state() {
        let mut t = AutoTest::new(InputSource::Evdev);
        let idle = t.results(&[]);
        assert!(idle.iter().any(|r| r.value.contains("Not started")));
        t.start();
        let running = t.results(&[]);
        assert!(running.iter().any(|r| r.label == "Do this"));
        assert!(running.iter().any(|r| r.value.contains("Ctrl+N")));
    }

    #[test]
    fn expected_keys_cover_layout_and_arrows() {
        let keys = expected_keys_for_layout(KeyboardLayout::Ansi);
        assert!(keys.contains(&KeyCode(30))); // A
        assert!(keys.contains(&KeyCode(57))); // Space
        assert!(keys.contains(&KeyCode(103))); // Up
        assert!(!keys.contains(&KeyCode(86))); // ISO key absent on ANSI
        let iso = expected_keys_for_layout(KeyboardLayout::Iso);
        assert!(iso.contains(&KeyCode(86)));
        // No duplicates
        let set: HashSet<_> = keys.iter().collect();
        assert_eq!(set.len(), keys.len());
    }

    #[test]
    fn finding_rows_carry_severity_status() {
        let f = Finding::new(Severity::Critical, "Test", "title", "detail", "advice");
        let rows = f.to_results();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].status, ResultStatus::Error);
        assert_eq!(rows[0].label, "Test");
        assert!(rows[2].value.contains("advice"));
        assert!(f.is_issue());
        assert!(!Finding::new(Severity::Info, "x", "", "", "").is_issue());
    }

    #[test]
    fn start_keystroke_read_after_start_is_not_phantom() {
        // With evdev the 'A' that started the test is read on the next loop
        // iteration, but its kernel timestamp predates the start.
        let mut t = AutoTest::new(InputSource::Evdev);
        let pressed = Instant::now();
        let t0 = pressed + Duration::from_millis(5);
        t.start_at(t0);
        t.process_event(&evt(42, KeyEventType::Press, pressed, 0));
        t.process_event(&evt(30, KeyEventType::Press, pressed, 0));
        t.process_event(&evt(
            30,
            KeyEventType::Release,
            t0 + Duration::from_millis(80),
            0,
        ));
        t.process_event(&evt(
            42,
            KeyEventType::Release,
            t0 + Duration::from_millis(90),
            0,
        ));
        t.tick_at(t0 + IDLE_DURATION);
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        assert!(
            !findings.iter().any(|f| f.category == "Phantom input"),
            "{:?}",
            findings
        );

        // A press that really happens during the idle step is still caught
        let mut t = AutoTest::new(InputSource::Evdev);
        t.start_at(t0);
        t.process_event(&evt(
            31,
            KeyEventType::Press,
            t0 + Duration::from_secs(1),
            0,
        ));
        t.tick_at(t0 + IDLE_DURATION);
        let findings = t.analyze(&ctx!(parts));
        assert!(findings.iter().any(|f| f.category == "Phantom input"));
    }

    #[test]
    fn skip_keystroke_read_after_the_skip_stays_out_of_the_next_step() {
        // With evdev the Ctrl+N that skipped the rollover step is read on the
        // next loop iteration. Its presses predate the rapid-tap step: they
        // must not start its timer or count as taps.
        let (mut t, t0) = run_at_step(InputSource::Evdev, StepKind::Rollover);
        let skip = t0 + Duration::from_secs(10);
        t.skip_step_at(skip);
        assert_eq!(t.current_step(), Some(StepKind::RapidTap));
        let ms = Duration::from_millis;
        t.process_event(&evt(29, KeyEventType::Press, skip - ms(60), 0));
        t.process_event(&evt(49, KeyEventType::Press, skip - ms(20), 0));
        t.process_event(&evt(49, KeyEventType::Release, skip + ms(50), 0));
        t.process_event(&evt(29, KeyEventType::Release, skip + ms(80), 0));
        // The user reads the instruction, then taps 11 times in one second
        let s = skip + Duration::from_secs(3);
        assert!(!t.tick_at(s));
        for i in 0..11u64 {
            t.process_event(&evt(30, KeyEventType::Press, s + ms(i * 100), 0));
            t.process_event(&evt(30, KeyEventType::Release, s + ms(i * 100 + 40), 0));
        }
        // The 5 s window runs from the first tap
        assert!(!t.tick_at(s + Duration::from_secs(2)));
        assert!(t.tick_at(s + RAPID_TAP_DURATION));
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        let f = findings.iter().find(|f| f.category == "Rapid tap").unwrap();
        assert!(
            f.title.contains("11 presses in 1.0s (10.0 per second)"),
            "{}",
            f.title
        );
    }

    #[test]
    fn expected_keys_follow_what_the_input_source_reports() {
        let ansi = expected_keys_for_layout(KeyboardLayout::Ansi);
        let modifiers_and_caps: Vec<KeyCode> = ansi
            .iter()
            .copied()
            .filter(|k| keymap::is_modifier(*k) || *k == KeyCode(58))
            .collect();
        assert_eq!(modifiers_and_caps.len(), 9);

        // Evdev sees everything
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_expected_keys(ansi.clone());
        assert_eq!(t.expected_keys(), ansi.as_slice());
        assert!(t.unreportable_keys().is_empty());

        // A legacy terminal (and the Windows console) never reports keys
        // that type nothing; App sets the keys before the source
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_expected_keys(ansi.clone());
        t.set_input_source(InputSource::TerminalPressOnly);
        for k in &modifiers_and_caps {
            assert!(!t.expected_keys().contains(k), "{:?}", k);
            assert!(t.unreportable_keys().contains(k), "{:?}", k);
        }
        assert_eq!(
            t.expected_keys().len() + t.unreportable_keys().len(),
            ansi.len()
        );
        for k in [30u16, 57, 28, 14, 15, 41, 43, 59, 88, 102, 111, 103, 108] {
            assert!(t.expected_keys().contains(&KeyCode(k)), "{}", k);
        }

        // The kitty protocol reports modifiers and CapsLock too
        let can_report = |k, kind| TerminalKeys::new(kind, &[Legend::us()]).can_report(k);
        for k in &modifiers_and_caps {
            assert!(can_report(*k, TerminalKind::Kitty), "{:?}", k);
            assert!(!can_report(*k, TerminalKind::PressOnly), "{:?}", k);
        }

        // No terminal can identify the JIS extra keys, which type nothing
        for k in [92, 93, 94] {
            assert!(!can_report(KeyCode(k), TerminalKind::Kitty), "{}", k);
            assert!(InputSource::Evdev.can_report(KeyCode(k)));
        }
    }

    #[test]
    fn the_key_only_iso_keyboards_have_is_checked_where_it_types_a_character_of_its_own() {
        // '<' on a German keyboard, a backslash on a British one; on a US
        // layout '<' is Shift+Comma unless the terminal names the key
        let iso = |source: InputSource, legend: &str| {
            let mut t = AutoTest::new(source);
            t.set_expected_keys(expected_keys_for_layout(KeyboardLayout::Iso));
            let legend = Legend::for_xkb(legend).unwrap();
            let kind = source.terminal_keys().kind();
            t.set_terminal_keys(&TerminalKeys::new(kind, &[legend]));
            let expected = t.expected_keys().contains(&KeyCode(86));
            assert_eq!(t.unreportable_keys().contains(&KeyCode(86)), !expected);
            expected
        };
        for source in [
            InputSource::TerminalPressOnly,
            InputSource::TerminalWithRelease,
        ] {
            assert!(iso(source, "de"));
            assert!(iso(source, "gb"));
        }
        assert!(!iso(InputSource::TerminalPressOnly, "us"));
    }

    /// A sweep fed through what a terminal of the source's kind reports, one
    /// plain press per character of `typed`.
    fn terminal_sweep(source: InputSource, legends: &[&str], typed: &str) -> AutoTest {
        use crossterm::event::{KeyCode as Ct, KeyEvent as CtEvent, KeyModifiers};
        let (tx, rx) = std::sync::mpsc::channel();
        let mut listener = crate::keyboard::KeyboardListener::new(tx);
        listener.set_release_reporting(source.has_release_events());
        let legends: Vec<_> = legends
            .iter()
            .map(|id| Legend::for_xkb(id).unwrap())
            .collect();
        listener.set_legends(&legends);
        let mut t = AutoTest::new(source);
        t.set_expected_keys(expected_keys_for_layout(KeyboardLayout::Iso));
        t.set_terminal_keys(listener.terminal_keys());
        t.start();
        t.tick_at(Instant::now() + IDLE_DURATION);
        t.step_started = Some(Instant::now());
        for c in typed.chars() {
            let modifiers = if c.is_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            listener.send_event(&CtEvent::new(Ct::Char(c), modifiers));
            while let Ok(event) = rx.try_recv() {
                t.process_event(&event);
            }
            t.set_terminal_keys(listener.terminal_keys());
        }
        t
    }

    const DE_KEYS: &str = "1234567890ßqwertzuiopü+asdfghjklöä#<yxcvbnm,.- ";

    #[test]
    fn a_dead_key_of_a_german_keyboard_is_found_through_a_terminal() {
        // Both the ISO key and the '-' key are tested by what they type
        let parts = ctx_parts();
        for source in [
            InputSource::TerminalPressOnly,
            InputSource::TerminalWithRelease,
        ] {
            for (legends, dead) in [(&["de"][..], 53), (&["us", "de"], 53), (&["de"], 8)] {
                let typed: String = DE_KEYS
                    .chars()
                    .filter(|c| *c != if dead == 53 { '-' } else { '7' })
                    .collect();
                let mut t = terminal_sweep(source, legends, &typed);
                t.finish_step(StepKind::Sweep, StepOutcome::TimedOut, Instant::now());
                assert_eq!(t.terminal_keys().legend().name, "German");
                let findings = t.analyze(&ctx!(parts));
                let warned: Vec<u16> = findings
                    .iter()
                    .filter(|f| f.category == "Not registered" && f.is_issue())
                    .flat_map(|f| f.keys.iter().map(|k| k.0))
                    // Enter, the arrows and so on were not pressed either
                    .filter(|k| Legend::typing_keys().any(|t| t.0 == *k))
                    .collect();
                assert_eq!(warned, [dead], "{source:?} {legends:?}");
            }
        }
    }

    #[test]
    fn a_layout_nobody_set_blames_no_key() {
        // A French keyboard where the system says US: only the letters say
        // which key was pressed
        let typed = "²&é\"'(-è_çà)=azertyuiop$qsdfghjklmù*<wxcvbn,;:! ";
        let t = terminal_sweep(InputSource::TerminalPressOnly, &["us"], typed);
        for key in [2, 7, 12, 39, 51] {
            assert!(!t.expected_keys().contains(&KeyCode(key)), "{key}");
        }
        let missing = t.sweep_missing();
        assert!(
            !missing
                .iter()
                .any(|k| Legend::typing_keys().any(|t| t == *k)),
            "{missing:?}"
        );
        let rows = t.results(&[]);
        let row = rows.iter().find(|r| r.label == "Not traced").unwrap();
        assert!(row.value.contains("é"), "{}", row.value);
        assert!(row.value.contains("choose your layout"), "{}", row.value);

        // Settings has no Cyrillic layouts
        let t = terminal_sweep(InputSource::TerminalWithRelease, &["us"], "ф");
        let advice = t.layout_advice().unwrap();
        assert!(advice.contains("(ru for Russian)"), "{advice}");
        // Switched back to the layout that is set: the key is still to press
        let t = terminal_sweep(InputSource::TerminalWithRelease, &["us"], "фq");
        assert_eq!(t.layout_advice(), None);
        assert!(!t.verified_keys().contains(&KeyCode(30)));
        let advice = t.untraced_finding().unwrap().advice;
        assert!(advice.contains("press those keys again"), "{advice}");
        // Not the user's layout, but no key of it either
        let t = terminal_sweep(InputSource::TerminalPressOnly, &["de"], "@");
        assert_eq!(t.layout_advice(), None);
        assert!(t.untraced_row().is_some());
    }

    #[test]
    fn choosing_the_layout_after_the_sweep_places_what_was_typed() {
        let mut t = terminal_sweep(InputSource::TerminalPressOnly, &["us"], DE_KEYS);
        assert!(!t.verified_keys().contains(&KeyCode(53)));
        let mut keys = t.terminal_keys().clone();
        keys.set_legends(&[Legend::for_xkb("de").unwrap()]);
        t.set_terminal_keys(&keys);
        for key in [12, 21, 26, 53, 86] {
            assert!(t.verified_keys().contains(&KeyCode(key)), "{key}");
        }
        assert!(t.untraced_row().is_none());
    }

    #[test]
    fn terminal_sweep_completes_without_unreportable_keys() {
        let mut t = AutoTest::new(InputSource::TerminalPressOnly);
        t.set_expected_keys(expected_keys_for_layout(KeyboardLayout::Ansi));
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION);
        for k in t.expected_keys().to_vec() {
            t.process_event(&evt(
                k.0,
                KeyEventType::Press,
                t0 + Duration::from_secs(4),
                0,
            ));
        }
        t.tick_at(t0 + Duration::from_secs(5));
        assert_eq!(t.current_step(), Some(StepKind::RapidTap));
        t.skip_step_at(t0 + Duration::from_secs(6));
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        assert!(!findings.iter().any(Finding::is_issue), "{:?}", findings);
        // The keys that could not be checked are listed, not passed silently
        let f = findings
            .iter()
            .find(|f| f.category == "Not checked")
            .unwrap();
        assert_eq!(f.severity, Severity::Info);
        assert!(f.detail.contains("LeftShift") && f.detail.contains("CapsLock"));
    }

    #[test]
    fn terminal_sweep_timeout_is_never_called_dead() {
        let mut t = AutoTest::new(InputSource::TerminalPressOnly);
        // A letter, a punctuation key (another character on non-US layouts)
        t.set_expected_keys(vec![KeyCode(30), KeyCode(39), KeyCode(31)]);
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION);
        t.process_event(&evt(
            31,
            KeyEventType::Press,
            t0 + Duration::from_secs(4),
            0,
        ));
        t.tick_at(t0 + IDLE_DURATION + StepKind::Sweep.timeout());
        assert_eq!(t.outcome_of(StepKind::Sweep), Some(StepOutcome::TimedOut));
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        assert!(
            !findings.iter().any(|f| f.severity == Severity::Critical),
            "{:?}",
            findings
        );
        let letters = findings
            .iter()
            .find(|f| f.category == "Not registered" && f.severity == Severity::Warning)
            .expect("letter warning");
        assert_eq!(letters.detail, "Keys: A");
        let punct = findings
            .iter()
            .find(|f| f.category == "Not registered" && f.severity == Severity::Info)
            .expect("punctuation info");
        assert_eq!(punct.detail, "Keys: Semicolon");
    }

    #[test]
    fn evdev_sweep_timeout_separates_keys_not_every_keyboard_has() {
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_expected_keys([30, 31, 32, 97, 86, 125].map(KeyCode).to_vec());
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION);
        for k in [31, 32] {
            let at = t0 + Duration::from_secs(4);
            t.process_event(&evt(k, KeyEventType::Press, at, 0));
        }
        t.tick_at(t0 + IDLE_DURATION + StepKind::Sweep.timeout());
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        let find = |category, severity| {
            findings
                .iter()
                .find(|f| f.category == category && f.severity == severity)
                .map(|f| f.detail.as_str())
        };
        assert_eq!(find("Dead keys", Severity::Critical), Some("Keys: A"));
        // Nearly every keyboard has a Windows key, but game mode locks it
        assert_eq!(
            find("Not registered", Severity::Warning),
            Some("Keys: LeftMeta")
        );
        // Not worth more than a mention
        assert_eq!(
            find("Not registered", Severity::Info),
            Some("Keys: IsoBackslash, RightCtrl")
        );

        // A healthy laptop without Right Ctrl, or a gaming keyboard with its
        // Windows key locked: no critical finding
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_expected_keys(vec![KeyCode(30), KeyCode(97), KeyCode(125)]);
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION);
        t.process_event(&evt(
            30,
            KeyEventType::Press,
            t0 + Duration::from_secs(4),
            0,
        ));
        t.tick_at(t0 + IDLE_DURATION + StepKind::Sweep.timeout());
        let findings = t.analyze(&ctx!(parts));
        assert!(
            !findings.iter().any(|f| f.severity == Severity::Critical),
            "{:?}",
            findings
        );
    }

    /// Run the sweep of a keyboard of `size` and `layout`: `pressed` are the
    /// keys that register, half a second apart, then nothing until the step
    /// ends by itself. Returns the test, the findings and how long the sweep
    /// waited after the last key.
    fn sweep(
        (layout, size): (KeyboardLayout, FormFactor),
        pressed: &[u16],
    ) -> (AutoTest, Vec<Finding>, Duration) {
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_size(size);
        t.set_key_plan(key_plan(layout, size != FormFactor::Auto, size));
        let t0 = Instant::now();
        t.start_at(t0);
        let mut at = t0 + IDLE_DURATION;
        t.tick_at(at);
        for k in pressed {
            assert_eq!(t.current_step(), Some(StepKind::Sweep));
            at += Duration::from_millis(500);
            t.process_event(&evt(*k, KeyEventType::Press, at, 0));
            t.tick_at(at);
        }
        let last = at;
        while t.current_step() == Some(StepKind::Sweep) {
            at += Duration::from_secs(1);
            t.tick_at(at);
        }
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        (t, findings, at - last)
    }

    /// Codes of the keys a keyboard of `size` and `layout` has.
    fn keys_of(layout: KeyboardLayout, size: FormFactor) -> Vec<u16> {
        key_plan(layout, true, size)
            .into_iter()
            .flat_map(|s| s.keys)
            .map(|k| k.0)
            .collect()
    }

    fn without(keys: &[u16], dead: &[u16]) -> Vec<u16> {
        keys.iter().copied().filter(|k| !dead.contains(k)).collect()
    }

    const EVERY_SIZE: [FormFactor; 8] = [
        FormFactor::Full,
        FormFactor::Compact96,
        FormFactor::Tkl,
        FormFactor::Compact75,
        FormFactor::Compact65,
        FormFactor::Compact60,
        FormFactor::Laptop,
        FormFactor::Numpad,
    ];

    #[test]
    fn healthy_keyboards_of_every_size_and_layout_pass() {
        for layout in KeyboardLayout::ALL {
            for size in EVERY_SIZE {
                let keys = keys_of(layout, size);
                // Whether the size was set or left to be found out
                for setting in [size, FormFactor::Auto] {
                    let (t, findings, waited) = sweep((layout, setting), &keys);
                    let case = format!("{layout:?} {size:?} set to {setting:?}");
                    let issues: Vec<_> = findings.iter().filter(|f| f.is_issue()).collect();
                    assert!(issues.is_empty(), "{case}: {issues:?}");
                    assert_eq!(
                        t.outcome_of(StepKind::Sweep),
                        Some(StepOutcome::Passed),
                        "{case}"
                    );
                    // No waiting for the timeout over keys it does not have
                    assert!(waited <= SWEEP_GRACE, "{case}: {waited:?}");
                    let coverage = findings
                        .iter()
                        .find(|f| f.category == "Key coverage")
                        .unwrap();
                    let count = format!("{} keys", keys.len());
                    assert!(coverage.title.starts_with(&count), "{case}: {coverage:?}");
                }
            }
        }
    }

    #[test]
    fn a_dead_key_in_any_section_is_found_whatever_the_setting() {
        // A letter, Esc, F5, Page Up, an arrow, numpad 5, right Shift
        for dead in [38u16, 1, 63, 104, 106, 76, 54] {
            let keys = without(&keys_of(KeyboardLayout::Ansi, FormFactor::Full), &[dead]);
            for setting in [FormFactor::Full, FormFactor::Auto] {
                let (_, findings, _) = sweep((KeyboardLayout::Ansi, setting), &keys);
                let named: Vec<_> = findings
                    .iter()
                    .filter(|f| f.keys.contains(&KeyCode(dead)))
                    .collect();
                assert_eq!(named.len(), 1, "{dead} {setting:?}: {findings:?}");
                assert_eq!(named[0].severity, Severity::Critical, "{dead} {setting:?}");
            }
        }
    }

    #[test]
    fn dead_regional_keys_are_found() {
        for (layout, dead, set) in [
            (KeyboardLayout::Iso, 86, Severity::Critical),
            (KeyboardLayout::Jis, 124, Severity::Critical),
            (KeyboardLayout::Jis, 89, Severity::Critical),
            (KeyboardLayout::Abnt2, 89, Severity::Critical),
            (KeyboardLayout::Ks, 122, Severity::Info),
        ] {
            let keys = without(&keys_of(layout, FormFactor::Full), &[dead]);
            for (setting, severity) in [(FormFactor::Full, set), (FormFactor::Auto, Severity::Info)]
            {
                let (_, findings, _) = sweep((layout, setting), &keys);
                let named = findings
                    .iter()
                    .find(|f| f.keys.contains(&KeyCode(dead)))
                    .unwrap_or_else(|| panic!("{layout:?} {dead}: {findings:?}"));
                assert_eq!(named.severity, severity, "{layout:?} {dead} {setting:?}");
            }
        }
    }

    /// `(ms after the last event, key, press or release)`
    type Script<'a> = &'a [(u64, u16, KeyEventType)];

    const COPILOT: Script = &[
        (500, 125, KeyEventType::Press),
        (2, 42, KeyEventType::Press),
        (2, 193, KeyEventType::Press),
        (80, 193, KeyEventType::Release),
        (2, 42, KeyEventType::Release),
        (2, 125, KeyEventType::Release),
    ];

    /// Sweep a laptop on which the keys `not_pressed` never register by
    /// themselves, then play the script, ticking after each event.
    fn sweep_with_script(
        source: InputSource,
        not_pressed: &[u16],
        script: Script,
    ) -> (AutoTest, Instant) {
        let mut t = AutoTest::new(source);
        t.set_key_plan(key_plan(KeyboardLayout::Ansi, true, FormFactor::Laptop));
        let mut at = Instant::now();
        t.start_at(at);
        at += IDLE_DURATION;
        t.tick_at(at);
        let keys: Vec<u16> = t.expected_keys().iter().map(|k| k.0).collect();
        for key in without(&keys, not_pressed) {
            at += Duration::from_millis(400);
            t.process_event(&evt(key, KeyEventType::Press, at, 0));
            t.process_event(&evt(
                key,
                KeyEventType::Release,
                at + Duration::from_millis(70),
                0,
            ));
        }
        for (ms, key, kind) in script {
            at += Duration::from_millis(*ms);
            t.process_event(&evt(*key, *kind, at, 0));
            t.tick_at(at);
        }
        (t, at)
    }

    /// Let the sweep run out and list the findings.
    fn finish_sweep((mut t, at): (AutoTest, Instant)) -> Vec<Finding> {
        t.tick_at(at + Duration::from_secs(600));
        assert_ne!(t.current_step(), Some(StepKind::Sweep));
        let parts = ctx_parts();
        t.analyze(&ctx!(parts))
    }

    #[test]
    fn the_copilot_key_does_not_vouch_for_left_shift_and_win() {
        // Left Shift and Win are dead, and Copilot sits where right Ctrl was
        let (t, at) = sweep_with_script(InputSource::Evdev, &[42, 125, 97], COPILOT);
        for key in [42, 125] {
            assert!(t.sweep_missing().contains(&KeyCode(key)));
            assert!(!t.verified_keys().contains(&KeyCode(key)));
        }
        let findings = finish_sweep((t, at));
        let issues: Vec<_> = findings.iter().filter(|f| f.is_issue()).collect();
        let [issue] = issues[..] else {
            panic!("{issues:?}")
        };
        assert_eq!(issue.severity, Severity::Warning);
        assert_eq!(issue.detail, "Keys: LeftShift, LeftMeta");
        assert!(issue.advice.contains("Copilot key"), "{issue:?}");
        assert!(AutoTest::failed_keys(&findings).contains(&KeyCode(42)));
        let named = findings
            .iter()
            .find(|f| f.category == "Special keys")
            .unwrap();
        assert!(named.detail.contains("Copilot key"), "{named:?}");
        assert!(!findings.iter().any(|f| f.category == "Dead keys"));

        // A kernel that does not know F23 delivers the other two only
        let old_kernel: Vec<_> = COPILOT.iter().copied().filter(|e| e.1 != 193).collect();
        let findings = finish_sweep(sweep_with_script(
            InputSource::Evdev,
            &[42, 125, 97],
            &old_kernel,
        ));
        assert!(findings
            .iter()
            .any(|f| f.is_issue() && f.detail == "Keys: LeftShift, LeftMeta"));
    }

    #[test]
    fn a_key_that_sends_win_p_does_not_vouch_for_p() {
        let display = [
            (500, 125, KeyEventType::Press),
            (1, 25, KeyEventType::Press),
            (60, 25, KeyEventType::Release),
            (1, 125, KeyEventType::Release),
        ];
        let findings = finish_sweep(sweep_with_script(InputSource::Evdev, &[25], &display));
        let issue = findings.iter().find(|f| f.is_issue()).unwrap();
        // Win was pressed on its own before
        assert_eq!(issue.detail, "Keys: P");
        assert!(issue.advice.contains("Win+P"), "{issue:?}");
    }

    #[test]
    fn modifiers_pressed_by_hand_keep_their_credit() {
        use KeyEventType::{Press, Release};
        // Pressed on their own before the Copilot key, or after it
        let mut after = COPILOT.to_vec();
        after.extend([
            (400, 42, Press),
            (80, 42, Release),
            (400, 125, Press),
            (80, 125, Release),
        ]);
        // Rolled over Shift and Win, and a shortcut typed with two hands
        let rolled: Script = &[
            (400, 42, Press),
            (25, 125, Press),
            (60, 42, Release),
            (20, 125, Release),
        ];
        let shortcut: Script = &[
            (400, 125, Press),
            (45, 42, Press),
            (60, 31, Press),
            (70, 31, Release),
            (10, 42, Release),
            (5, 125, Release),
        ];
        for (not_pressed, script) in [
            (&[][..], COPILOT),
            (&[42, 125], &after),
            (&[42, 125], rolled),
            (&[42, 125], shortcut),
        ] {
            let run = sweep_with_script(InputSource::Evdev, not_pressed, script);
            assert_eq!(run.0.outcome_of(StepKind::Sweep), None);
            assert_eq!(run.0.sweep_missing(), [], "{script:?}");
            let findings = finish_sweep(run);
            assert!(!findings.iter().any(Finding::is_issue), "{findings:?}");
        }
    }

    #[test]
    fn terminal_timestamps_take_no_credit_away() {
        // Taps read in one go have the same time
        let burst = [
            (400, 125, KeyEventType::Press),
            (0, 25, KeyEventType::Press),
            (0, 125, KeyEventType::Release),
            (0, 25, KeyEventType::Release),
        ];
        let source = InputSource::TerminalWithRelease;
        let (t, _) = sweep_with_script(source, &[125, 25], &burst);
        assert!(!t.sweep_missing().contains(&KeyCode(25)));
        assert!(!t.sweep_missing().contains(&KeyCode(125)));
    }

    #[test]
    fn a_macro_pad_is_not_told_that_nothing_arrived() {
        let pad = [183, 184, 185, 186, 656];
        let (_, findings, waited) = sweep((KeyboardLayout::Ansi, FormFactor::Auto), &pad);
        assert!(!findings.iter().any(Finding::is_issue), "{findings:?}");
        // It does not have to wait for the sweep to time out
        assert!(waited <= SWEEP_GRACE, "{waited:?}");
        let other = findings
            .iter()
            .find(|f| f.category == "Other keys")
            .unwrap();
        assert_eq!(other.detail, "Keys: F13, F14, F15, F16, Macro1");
        assert!(findings.iter().any(|f| f.advice.contains("macro pad")));
        assert!(!findings.iter().any(|f| f.detail.contains("Not one key")));

        // On a keyboard whose size is set the letters are missing
        let (_, findings, _) = sweep((KeyboardLayout::Ansi, FormFactor::Full), &pad);
        assert!(findings
            .iter()
            .any(|f| f.is_issue() && f.title.contains("None of the standard keys")));
    }

    #[test]
    fn media_keys_pressed_in_the_sweep_are_listed() {
        let mut keys = keys_of(KeyboardLayout::Ansi, FormFactor::Full);
        // Not at the end, where the sweep is over
        keys.splice(..0, [113, 115]);
        let (_, findings, _) = sweep((KeyboardLayout::Ansi, FormFactor::Full), &keys);
        assert!(!findings.iter().any(Finding::is_issue), "{findings:?}");
        let other = findings
            .iter()
            .find(|f| f.category == "Other keys")
            .unwrap();
        assert_eq!(other.detail, "Keys: Mute, VolumeUp");
    }

    #[test]
    fn unknown_keys_are_said_to_work() {
        let mut parts = ctx_parts();
        for key in [599, 600, 599, 89] {
            parts.7.process_event(&press(KeyCode(key)));
        }
        let findings = AutoTest::new(InputSource::Evdev).analyze(&ctx!(parts));
        let finding = findings
            .iter()
            .find(|f| f.category == "Unnamed keys")
            .unwrap();
        assert!(!finding.is_issue());
        assert_eq!(finding.detail, "Key 0x257 (2x), Key 0x258 (1x)");
        assert!(finding.advice.contains("The keys work"));
    }

    #[test]
    fn japanese_apple_keyboards_lack_henkan_without_a_fault() {
        let mut keys = keys_of(KeyboardLayout::Jis, FormFactor::Full);
        keys.retain(|k| !(92..=94).contains(k));
        keys.extend([122, 123]);
        let (_, findings, _) = sweep((KeyboardLayout::Jis, FormFactor::Full), &keys);
        assert!(!findings.iter().any(Finding::is_issue), "{findings:?}");

        // Nor have they a key left of the 1, and a MacBook has no right Option
        let macbook = without(
            &keys_of(KeyboardLayout::Jis, FormFactor::Laptop),
            &[41, 92, 93, 94, 97, 100],
        );
        let macbook = [&macbook[..], &[122, 123]].concat();
        for keys in [&without(&keys, &[41]), &macbook] {
            let (_, findings, _) = sweep((KeyboardLayout::Jis, FormFactor::Auto), keys);
            assert!(!findings.iter().any(Finding::is_issue), "{findings:?}");
        }
        // With a right Control there is one, and Korean keyboards have both
        for (layout, dead) in [(KeyboardLayout::Jis, 100), (KeyboardLayout::Ks, 41)] {
            let keys = without(&keys_of(layout, FormFactor::Full), &[dead]);
            let keys = [&keys[..], &[122, 123]].concat();
            let (_, findings, _) = sweep((layout, FormFactor::Auto), &keys);
            let critical = findings.iter().find(|f| f.severity == Severity::Critical);
            assert_eq!(critical.unwrap().keys, [KeyCode(dead)]);
        }
    }

    #[test]
    fn a_guessed_layout_names_the_key_it_may_have_missed() {
        // A dead key 86 on an ISO keyboard taken for ANSI
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_key_plan(key_plan(KeyboardLayout::Ansi, false, FormFactor::Auto));
        t.set_guessed_layout(Some(KeyboardLayout::Ansi));
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION);
        let mut at = t0 + Duration::from_secs(4);
        for k in keys_of(KeyboardLayout::Ansi, FormFactor::Full) {
            at += Duration::from_millis(200);
            t.process_event(&evt(k, KeyEventType::Press, at, 0));
        }
        t.tick_at(at + Duration::from_secs(1));
        let parts = ctx_parts();
        let noted = |t: &AutoTest| {
            t.analyze(&ctx!(parts))
                .iter()
                .any(|f| f.title.contains("between left Shift and Z") && !f.is_issue())
        };
        assert!(noted(&t));
        t.set_guessed_layout(None);
        assert!(!noted(&t));
        t.set_guessed_layout(Some(KeyboardLayout::Iso));
        assert!(!noted(&t));
    }

    #[test]
    fn sections_nobody_pressed_are_listed_as_not_tested() {
        let keys = keys_of(KeyboardLayout::Ansi, FormFactor::Compact60);
        let (t, findings, _) = sweep((KeyboardLayout::Ansi, FormFactor::Auto), &keys);
        let coverage = findings
            .iter()
            .find(|f| f.category == "Key coverage")
            .unwrap();
        for section in ["function row", "navigation", "arrow keys", "numpad"] {
            assert!(coverage.detail.contains(section), "{}", coverage.detail);
        }
        assert!(t.clean_run_summary().contains(&keys.len().to_string()));

        // With the size set, a whole section that does nothing is an issue
        let keys = without(
            &keys_of(KeyboardLayout::Ansi, FormFactor::Tkl),
            &[103, 105, 106, 108],
        );
        let (_, findings, _) = sweep((KeyboardLayout::Ansi, FormFactor::Tkl), &keys);
        assert!(
            findings
                .iter()
                .any(|f| f.is_issue() && f.title == "Arrow keys: none of 4 keys registered"),
            "{findings:?}"
        );
    }

    #[test]
    fn keyboards_without_a_main_block_are_not_called_dead() {
        // A macro pad sending F13-F16, and one sending three letters
        for keys in [&[183u16, 184, 185, 186][..], &[30, 31, 32]] {
            let (_, findings, _) = sweep((KeyboardLayout::Ansi, FormFactor::Auto), keys);
            assert!(
                !findings.iter().any(|f| f.severity == Severity::Critical),
                "{keys:?}: {findings:?}"
            );
        }
    }

    #[test]
    fn a_key_skipped_over_is_a_warning_not_a_pass() {
        // The user presses everything, sees that J does nothing, and presses
        // Ctrl+N as told
        let mut t = AutoTest::new(InputSource::Evdev);
        t.set_key_plan(key_plan(KeyboardLayout::Ansi, false, FormFactor::Auto));
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION);
        let at = t0 + Duration::from_secs(4);
        for k in without(&keys_of(KeyboardLayout::Ansi, FormFactor::Tkl), &[36]) {
            t.process_event(&evt(k, KeyEventType::Press, at, 0));
        }
        t.skip_step_at(at + Duration::from_secs(5));
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        let f = findings.iter().find(|f| f.is_issue()).expect("an issue");
        assert_eq!(
            (f.severity, f.detail.as_str()),
            (Severity::Warning, "Keys: J")
        );
        assert!(AutoTest::failed_keys(&findings).contains(&KeyCode(36)));
    }

    #[test]
    fn released_long_hold_is_info_not_stuck() {
        // Holding W for 3 s (e.g. in a game), then letting go, is normal
        let mut parts = ctx_parts();
        let past = Instant::now() - Duration::from_secs(3);
        parts
            .2
            .process_event(&evt(17, KeyEventType::Press, past, 0));
        assert_eq!(parts.2.check_stuck_keys(), vec![KeyCode(17)]);
        parts
            .2
            .process_event(&evt(17, KeyEventType::Release, Instant::now(), 0));
        let t = AutoTest::new(InputSource::Evdev);
        let findings = t.analyze(&ctx!(parts));
        assert!(!findings.iter().any(Finding::is_issue), "{:?}", findings);
        let f = findings.iter().find(|f| f.category == "Long hold").unwrap();
        assert_eq!(f.severity, Severity::Info);
        assert!(f.detail.contains('W'));
    }

    #[test]
    fn key_still_held_past_threshold_is_stuck() {
        let mut parts = ctx_parts();
        let past = Instant::now() - Duration::from_secs(5);
        parts
            .2
            .process_event(&evt(17, KeyEventType::Press, past, 0));
        parts.2.check_stuck_keys();
        let t = AutoTest::new(InputSource::Evdev);
        let findings = t.analyze(&ctx!(parts));
        let f = findings.iter().find(|f| f.category == "Stuck key").unwrap();
        assert_eq!(f.severity, Severity::Critical);
        assert!(f.detail.starts_with("W (5."), "{}", f.detail);
        // Not reported twice as a long hold
        assert!(!findings.iter().any(|f| f.category == "Long hold"));

        // A key held briefly is fine
        let mut parts = ctx_parts();
        parts
            .2
            .process_event(&evt(17, KeyEventType::Press, Instant::now(), 0));
        let findings = t.analyze(&ctx!(parts));
        assert!(!findings.iter().any(|f| f.category == "Stuck key"));
    }

    #[test]
    fn key_still_down_is_never_called_released() {
        // W was flagged at the 2 s threshold, then the hold step relaxed the
        // threshold to 15 s while W is still down: it is not a released long
        // hold (and, the user being asked to hold keys, not stuck either)
        let mut parts = ctx_parts();
        let past = Instant::now() - Duration::from_secs(3);
        parts
            .2
            .process_event(&evt(17, KeyEventType::Press, past, 0));
        assert_eq!(parts.2.check_stuck_keys(), vec![KeyCode(17)]);
        parts.2.set_threshold(15_000);
        let (t, _) = run_at_step(InputSource::Evdev, StepKind::Hold);
        let findings = t.analyze(&ctx!(parts));
        assert!(
            !findings
                .iter()
                .any(|f| f.category == "Long hold" || f.category == "Stuck key"),
            "{:?}",
            findings
        );

        // Once it is let go it is listed as a long hold, with its duration
        parts
            .2
            .process_event(&evt(17, KeyEventType::Release, Instant::now(), 0));
        let findings = t.analyze(&ctx!(parts));
        let f = findings.iter().find(|f| f.category == "Long hold").unwrap();
        assert!(f.detail.starts_with("W (1x, longest 3."), "{}", f.detail);
    }

    #[test]
    fn keys_held_on_purpose_are_not_stuck() {
        for step in [StepKind::Hold, StepKind::Rollover] {
            let mut parts = ctx_parts();
            let past = Instant::now() - Duration::from_secs(3);
            for k in [30u16, 31, 32] {
                parts.2.process_event(&evt(k, KeyEventType::Press, past, 0));
            }
            let (mut t, t0) = run_at_step(InputSource::Evdev, step);
            let findings = t.analyze(&ctx!(parts));
            assert!(
                !findings.iter().any(|f| f.category == "Stuck key"),
                "{:?}",
                findings
            );
            // Once those steps are over, keys that are still down are stuck
            while matches!(t.current_step(), Some(StepKind::Hold | StepKind::Rollover)) {
                t.skip_step_at(t0);
            }
            let findings = t.analyze(&ctx!(parts));
            assert!(findings.iter().any(|f| f.category == "Stuck key"));
        }
    }

    #[test]
    fn keyboard_disconnect_is_an_issue_and_names_the_device() {
        let parts = ctx_parts();
        let t = AutoTest::new(InputSource::Evdev);
        // Nothing dropped: no connection finding, a clean summary
        let findings = t.analyze(&ctx!(parts));
        assert!(!findings.iter().any(|f| f.category == "Connection"));
        assert!(!findings.iter().any(Finding::is_issue));

        let devices = vec!["Logitech USB Receiver".to_string()];
        let findings = t.analyze(&ctx!(parts, 2, &devices));
        let f = findings
            .iter()
            .find(|f| f.category == "Connection")
            .expect("connection finding");
        assert_eq!(f.severity, Severity::Warning);
        assert!(f.title.contains("2 time(s)"), "{}", f.title);
        assert!(
            f.detail.starts_with("Logitech USB Receiver. "),
            "{}",
            f.detail
        );
        // Worded as a condition: an unplug on purpose looks the same
        assert!(f.advice.starts_with("If you did not unplug it"));
        // The summary no longer says nothing was found
        assert!(!findings.iter().any(|f| f.category == "Summary"));
    }

    #[test]
    fn progress_bar_shape() {
        assert_eq!(progress_bar(0.0, 4), "[----]");
        assert_eq!(progress_bar(0.5, 4), "[##--]");
        assert_eq!(progress_bar(1.0, 4), "[####]");
        assert_eq!(progress_bar(7.0, 4), "[####]");
    }

    fn keyboard(name: &str, link: Link, presses: u64) -> KeyboardUse {
        KeyboardUse {
            id: KeyboardId {
                name: name.to_string(),
                link,
                ..KeyboardId::default()
            },
            presses,
        }
    }

    /// Analyse `t` with input from `keyboards` over `input`.
    fn analyze_with(t: &AutoTest, keyboards: &[KeyboardUse], input: &InputPath) -> Vec<Finding> {
        let parts = ctx_parts();
        t.analyze(&AnalysisContext {
            keyboards,
            input,
            ..ctx!(parts)
        })
    }

    #[test]
    fn input_that_stops_mid_sweep_is_not_dozens_of_dead_keys() {
        // The battery runs out after 30 keys. The receiver's device stays, so
        // nothing says that the keyboard is gone
        let keys = keys_of(KeyboardLayout::Ansi, FormFactor::Compact60);
        for size in [FormFactor::Auto, FormFactor::Compact60, FormFactor::Tkl] {
            let (mut t, findings, _) = sweep((KeyboardLayout::Ansi, size), &keys[..30]);
            let issues: Vec<&Finding> = findings.iter().filter(|f| f.is_issue()).collect();
            assert_eq!(issues.len(), 1, "{issues:#?}");
            assert_eq!(issues[0].category, "Connection");
            assert_eq!(issues[0].severity, Severity::Warning);
            let last = key_name(KeyCode(keys[29]));
            assert!(issues[0].title.contains(&*last), "{}", issues[0].title);
            assert!(AutoTest::failed_keys(&findings).is_empty());
            // What to check depends on the connection
            let advice = |link| {
                let used = [keyboard("K", link, 30)];
                let findings = analyze_with(&t, &used, &InputPath::default());
                findings[0].advice.clone()
            };
            assert!(advice(Link::Receiver).contains("batteries"));
            assert!(advice(Link::Usb).contains("another cable"));

            // Keys arrive again after the sweep: the user had gone through
            // them all, and half the keyboard is dead. Over a radio link it
            // may as well have been gone for a while
            let after = t.sweep_ended.unwrap() + Duration::from_secs(3);
            let used = |link| [keyboard("K", link, 30)];
            // (what is typed on another keyboard does not show that)
            let last_press = InputPath {
                last_press: t.sweep_last_press.map(|(_, at)| at),
                ..InputPath::default()
            };
            t.process_event(&evt(30, KeyEventType::Press, after, 0));
            let other = analyze_with(&t, &used(Link::Usb), &last_press);
            assert_eq!(other[0].category, "Connection");
            let wired = analyze_with(&t, &used(Link::Usb), &InputPath::default());
            assert_eq!(wired[0].category, "Dead keys");
            assert_eq!(wired[0].severity, Severity::Critical);
            let radio = analyze_with(&t, &used(Link::Bluetooth), &InputPath::default());
            let missing = radio.iter().find(|f| f.keys.len() > 20).unwrap();
            assert_eq!(missing.severity, Severity::Warning);
            assert!(missing.advice.contains("out of range"));
        }
        // A few missing keys are switches, however long the user looked for
        // them before giving up
        let (t, _, waited) = sweep(
            (KeyboardLayout::Ansi, FormFactor::Compact60),
            &without(&keys, &[30, 31, 32]),
        );
        assert!(waited >= SWEEP_SILENCE);
        let findings = analyze_with(
            &t,
            &[keyboard("K", Link::Bluetooth, 58)],
            &InputPath::default(),
        );
        assert_eq!(findings[0].category, "Dead keys");
        assert_eq!(findings[0].severity, Severity::Critical);
    }

    #[test]
    fn the_sweep_view_says_when_nothing_arrives() {
        let mut t = AutoTest::new(InputSource::Evdev);
        let t0 = Instant::now();
        t.start_at(t0);
        let s = t0 + IDLE_DURATION;
        t.tick_at(s);
        let secs = Duration::from_secs;
        let quiet = |t: &AutoTest, at| {
            let rows = t.sweep_rows(at);
            rows.iter().any(|r| r.label == "No input")
        };
        assert!(!quiet(&t, s + secs(5)));
        assert!(quiet(&t, s + secs(12)));
        t.process_event(&evt(30, KeyEventType::Press, s + secs(12), 0));
        assert!(!quiet(&t, s + secs(13)));
        assert!(quiet(&t, s + secs(23)));
    }

    #[test]
    fn keys_from_a_remapper_are_not_judged_as_switches() {
        // CapsLock sends Esc and Backspace nothing at all, by software
        let keys = without(
            &keys_of(KeyboardLayout::Ansi, FormFactor::Compact60),
            &[14, 58],
        );
        let (t, direct, _) = sweep((KeyboardLayout::Ansi, FormFactor::Compact60), &keys);
        assert_eq!(direct[0].category, "Dead keys");
        let input = InputPath {
            grabbed: vec!["Keychron V3".to_string()],
            ..InputPath::default()
        };
        let findings = analyze_with(
            &t,
            &[keyboard("keyd virtual keyboard", Link::Virtual, 60)],
            &input,
        );
        assert!(
            !findings.iter().any(|f| f.severity == Severity::Critical),
            "{findings:#?}"
        );
        let missing = findings.iter().find(|f| f.keys == [KeyCode(14)]).unwrap();
        assert!(missing.advice.contains("remaps"), "{}", missing.advice);
        let path = findings
            .iter()
            .find(|f| f.category == "Input path")
            .unwrap();
        assert_eq!(path.severity, Severity::Info);
        assert!(path.detail.contains("keyd") && path.detail.contains("Keychron V3"));
    }

    #[test]
    fn a_sweep_without_any_key_says_which_keyboards_are_not_heard() {
        let (t, _, _) = sweep((KeyboardLayout::Ansi, FormFactor::Compact60), &[]);
        let input = InputPath {
            attached: vec![keyboard("USB Keyboard", Link::Usb, 0).id],
            grabbed: vec!["K2".to_string()],
            unreadable: vec!["Keychron V3".to_string()],
            ..InputPath::default()
        };
        let findings = analyze_with(&t, &[], &input);
        let none = &findings[0];
        assert_eq!(none.severity, Severity::Warning);
        assert!(none.detail.contains("USB Keyboard"), "{}", none.detail);
        assert!(none.advice.contains("K2: in use by another program"));
        assert!(none.advice.contains("Keychron V3: may not be read"));
    }

    #[test]
    fn a_run_on_two_keyboards_says_so() {
        // N is dead on the keyboard under test, and Ctrl+N typed on the
        // laptop to skip the sweep makes it look checked
        let keys = without(&keys_of(KeyboardLayout::Ansi, FormFactor::Compact60), &[49]);
        let (mut t, _, _) = sweep((KeyboardLayout::Ansi, FormFactor::Compact60), &keys);
        t.seen_keys.insert(KeyCode(49));
        let used = [
            keyboard("Keychron V3", Link::Usb, 61),
            keyboard("Laptop", Link::Internal, 2),
        ];
        let mixed = |t: &AutoTest, used: &[KeyboardUse], elsewhere: &[u16]| {
            let input = InputPath {
                elsewhere: elsewhere.iter().map(|k| KeyCode(*k)).collect(),
                ..InputPath::default()
            };
            analyze_with(t, used, &input)
                .into_iter()
                .find(|f| f.category == "Two keyboards")
        };
        let finding = mixed(&t, &used, &[49]).expect("a finding");
        assert_eq!(finding.severity, Severity::Warning);
        assert!(
            finding.detail.contains("Not pressed on Keychron V3: N."),
            "{}",
            finding.detail
        );
        // Commands typed on it with keys the first one sent too, or keys
        // outside the sweep, spoil nothing
        assert_eq!(mixed(&t, &used, &[]), None);
        assert_eq!(mixed(&t, &used, &[200]), None);
        assert_eq!(mixed(&t, &used[..1], &[]), None);
        // Much typing on both does: rollover and timing are mixed
        let both = [used[0].clone(), keyboard("Laptop", Link::Internal, 30)];
        assert!(mixed(&t, &both, &[]).is_some());
        // Without a run there is no verdict to spoil
        t.reset();
        assert_eq!(mixed(&t, &both, &[49]), None);
    }

    #[test]
    fn a_stuck_key_is_found_on_the_right_keyboard() {
        let mut parts = ctx_parts();
        let jammed = Instant::now() - Duration::from_secs(5);
        parts
            .2
            .process_event(&evt(14, KeyEventType::Press, jammed, 0));
        let mut input = InputPath {
            attached: vec![
                keyboard("Laptop", Link::Internal, 0).id,
                keyboard("USB Keyboard", Link::Usb, 0).id,
            ],
            ..InputPath::default()
        };
        input
            .held_on
            .insert(KeyCode(14), "USB Keyboard".to_string());
        let t = AutoTest::new(InputSource::Evdev);
        let detail = |input: &InputPath| {
            let findings = t.analyze(&AnalysisContext {
                input,
                ..ctx!(parts)
            });
            findings[0].detail.clone()
        };
        assert!(detail(&input).starts_with("Backspace on USB Keyboard ("));
        // With one keyboard there is nothing to tell apart
        input.attached.pop();
        assert!(detail(&input).starts_with("Backspace ("));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sudo_is_only_suggested_where_it_helps() {
        // A run through a terminal without releases, with keys missing
        let mut t = AutoTest::new(InputSource::TerminalPressOnly);
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION);
        let mut at = t0 + IDLE_DURATION;
        for k in 16..=40 {
            at += Duration::from_millis(100);
            t.process_event(&evt(k, KeyEventType::Press, at, 0));
        }
        t.tick_at(at + StepKind::Sweep.timeout());
        t.process_event(&evt(
            30,
            KeyEventType::Press,
            at + Duration::from_secs(200),
            0,
        ));
        let sudo = |input: InputPath| {
            let findings = analyze_with(&t, &[], &input);
            findings
                .iter()
                .filter(|f| f.advice.contains("sudo"))
                .count()
        };
        let because = |reason| InputPath {
            no_raw_input: Some(reason),
            ..InputPath::default()
        };
        assert!(sudo(because(NoRawInput::PermissionDenied { root: false })) >= 3);
        for reason in [
            NoRawInput::PermissionDenied { root: true },
            NoRawInput::NoInputDevices,
            NoRawInput::NoKeyboard,
            NoRawInput::OnlyTerminal,
        ] {
            assert_eq!(sudo(because(reason)), 0, "{reason:?}");
        }
        let remote = InputPath {
            remote: true,
            ..because(NoRawInput::PermissionDenied { root: false })
        };
        assert_eq!(sudo(remote), 0);
    }

    // ------ Which presses count, and when ------

    /// The findings as the app has them: every event went to the keyboard
    /// state and the stuck-key test as well.
    fn analyze_events(t: &AutoTest, events: &[KeyEvent]) -> Vec<Finding> {
        let mut parts = ctx_parts();
        for event in events {
            parts.2.process_event(event);
            parts.8.process_event(event);
        }
        t.analyze(&ctx!(parts))
    }

    /// A laptop swept but for `not_pressed`, with `script` played in the
    /// sweep and `later` after the run. Returns the findings.
    fn swept_then(not_pressed: &[u16], script: Script, later: Script) -> Vec<Finding> {
        let (mut t, at) = sweep_with_script(InputSource::Evdev, not_pressed, script);
        let mut at = at + Duration::from_secs(600);
        t.tick_at(at);
        // (The user is there for the next step)
        t.process_event(&evt(
            30,
            KeyEventType::Press,
            at + Duration::from_secs(1),
            0,
        ));
        while t.is_running() {
            t.skip_step_at(at + Duration::from_secs(2));
        }
        at += Duration::from_secs(60);
        let mut events = Vec::new();
        for (ms, key, kind) in later {
            at += Duration::from_millis(*ms);
            events.push(evt(*key, *kind, at, 0));
        }
        for event in &events {
            t.process_event(event);
        }
        analyze_events(&t, &events)
    }

    fn of<'a>(findings: &'a [Finding], category: &str) -> Vec<&'a Finding> {
        let found = findings.iter().filter(|f| f.category == category);
        found.collect()
    }

    const SHIFT_TAP: Script = &[
        (400, 42, KeyEventType::Press),
        (80, 42, KeyEventType::Release),
    ];

    /// Win and Z under two fingers, on a keyboard that reports every 8 ms
    const WIN_AND_Z: Script = &[
        (500, 44, KeyEventType::Press),
        (0, 125, KeyEventType::Press),
        (72, 125, KeyEventType::Release),
        (8, 44, KeyEventType::Release),
    ];

    #[test]
    fn a_shortcut_key_pressed_after_the_run_vouches_for_nothing() {
        // Left Shift is dead. The Copilot key sends it.
        for later in [&[][..], COPILOT] {
            let findings = swept_then(&[42], &[], later);
            let dead = of(&findings, "Dead keys");
            assert_eq!(dead.len(), 1, "{findings:?}");
            assert_eq!(dead[0].keys, [KeyCode(42)]);
        }
        // Pressed by itself it was only passed over
        let findings = swept_then(&[42], &[], SHIFT_TAP);
        assert!(!findings.iter().any(Finding::is_issue), "{findings:?}");
    }

    #[test]
    fn a_key_pressed_by_itself_after_the_run_is_no_longer_in_doubt() {
        let borrowed = |later| {
            let findings = swept_then(&[42], COPILOT, later);
            let issues = findings.iter().filter(|f| f.is_issue());
            issues.map(|f| f.detail.to_string()).collect::<Vec<_>>()
        };
        assert_eq!(borrowed(&[]), ["Keys: LeftShift"]);
        assert_eq!(borrowed(COPILOT), ["Keys: LeftShift"]);
        assert_eq!(borrowed(SHIFT_TAP), [""; 0]);
    }

    #[test]
    fn two_fingers_are_not_taken_for_a_key_that_sends_a_shortcut() {
        // Both keys work and were pressed once, together
        let (t, at) = sweep_with_script(InputSource::Evdev, &[44, 125], WIN_AND_Z);
        let rows = t.sweep_rows(at);
        let row = rows.iter().find(|r| r.label == "Arrived together").unwrap();
        assert!(row.value.starts_with("Z, LeftMeta"), "{}", row.value);
        assert!(row.value.contains("press each by itself"), "{}", row.value);
        let findings = swept_then(&[44, 125], WIN_AND_Z, &[]);
        assert!(of(&findings, "Special keys").is_empty(), "{findings:?}");
        assert!(of(&findings, "Dead keys").is_empty(), "{findings:?}");
        let missing = of(&findings, "Not registered");
        assert_eq!(missing[0].detail, "Keys: Z, LeftMeta");
        assert!(missing[0].advice.contains("two fingers"), "{missing:?}");
        assert!(missing[0].advice.contains("by itself"), "{missing:?}");
        assert!(!missing[0].advice.contains("The presses came from"));

        // Pressed alone too, in the sweep or after the run, they are fine
        let tap_both: Script = &[
            (400, 44, KeyEventType::Press),
            (80, 44, KeyEventType::Release),
            (400, 125, KeyEventType::Press),
            (80, 125, KeyEventType::Release),
        ];
        for findings in [
            swept_then(&[], WIN_AND_Z, &[]),
            swept_then(&[44, 125], WIN_AND_Z, tap_both),
        ] {
            assert!(!findings.iter().any(Finding::is_issue), "{findings:?}");
            assert!(of(&findings, "Special keys").is_empty(), "{findings:?}");
            let together = of(&findings, "Pressed together");
            assert_eq!(together[0].title, "Win+Z arrived at once");
        }

        // The Office key holds down four modifiers, which nobody does by
        // chance, and F23 is on no keyboard
        let office: Script = &[
            (500, 29, KeyEventType::Press),
            (0, 42, KeyEventType::Press),
            (0, 56, KeyEventType::Press),
            (0, 125, KeyEventType::Press),
            (80, 29, KeyEventType::Release),
            (0, 42, KeyEventType::Release),
            (0, 56, KeyEventType::Release),
            (0, 125, KeyEventType::Release),
        ];
        for (script, name) in [(office, "Win+Ctrl+Alt+Shift"), (COPILOT, "Copilot key")] {
            let findings = swept_then(&[], script, &[]);
            let special = of(&findings, "Special keys");
            assert!(special[0].detail.contains(name), "{special:?}");
            assert!(of(&findings, "Pressed together").is_empty());
        }
    }

    #[test]
    fn the_slower_a_key_comes_up_the_worse_the_verdict() {
        // P down for so many ms each time it is tapped in the sweep
        let run = |key: u16, holds: &[u64]| {
            let mut script = Vec::new();
            for ms in holds {
                script.push((400, key, KeyEventType::Press));
                script.push((*ms, key, KeyEventType::Release));
            }
            let (mut t, at) = sweep_with_script(InputSource::Evdev, &[key], &script);
            t.tick_at(at + Duration::from_secs(600));
            // The stuck-key test reads the clock itself
            let mut parts = ctx_parts();
            let down = Instant::now() - Duration::from_secs(10);
            for ms in holds {
                parts
                    .2
                    .process_event(&evt(key, KeyEventType::Press, down, 0));
                if *ms > 2000 {
                    parts.2.check_stuck_keys();
                }
                let up = down + Duration::from_millis(*ms);
                parts
                    .2
                    .process_event(&evt(key, KeyEventType::Release, up, 0));
            }
            let findings = t.analyze(&ctx!(parts));
            let mut about: Vec<(Severity, String)> = findings
                .iter()
                .filter(|f| ["Slow release", "Long hold"].contains(&f.category))
                .map(|f| (f.severity, f.category.to_string()))
                .collect();
            assert!(about.len() <= 1, "listed twice: {about:?}");
            about.pop()
        };
        let slow = |severity| Some((severity, "Slow release".to_string()));
        for holds in [
            [900, 900],
            [1900, 1900],
            [2300, 900],
            [2300, 2300],
            [4000, 4000],
        ] {
            assert_eq!(run(25, &holds), slow(Severity::Warning), "{holds:?}");
        }
        // Once is no evidence, however long
        assert_eq!(run(25, &[900]), slow(Severity::Info));
        assert_eq!(run(25, &[4000]), slow(Severity::Info));
        // One tap like the others shows that the spring is fine
        let held = Some((Severity::Info, "Long hold".to_string()));
        assert_eq!(run(25, &[2300, 70]), held);
        assert_eq!(run(25, &[900, 70]), None);
        // Modifiers are held
        assert_eq!(run(42, &[3000, 3000]), held);
    }

    #[test]
    fn a_hotkey_does_not_show_that_the_keyboard_still_works() {
        let keys = keys_of(KeyboardLayout::Ansi, FormFactor::Compact60);
        let run = |hotkey_too: bool| {
            let mut t = AutoTest::new(InputSource::Evdev);
            let mut at = Instant::now();
            t.start_at(at);
            at += IDLE_DURATION;
            t.tick_at(at);
            for k in &keys[..30] {
                at += Duration::from_millis(200);
                t.process_event(&evt(*k, KeyEventType::Press, at, 0));
            }
            let mut seen = 0;
            while t.current_step() == Some(StepKind::Sweep) {
                at += Duration::from_secs(5);
                if hotkey_too {
                    // Louder, softer, and so on
                    seen += 1;
                    t.process_hotkey(&evt(114 + seen % 2, KeyEventType::Press, at, 0));
                }
                t.tick_at(at);
            }
            analyze_with(&t, &[], &InputPath::default())
        };
        for hotkey_too in [false, true] {
            let findings = run(hotkey_too);
            assert!(of(&findings, "Dead keys").is_empty(), "{findings:?}");
            assert_eq!(of(&findings, "Connection").len(), 1, "{findings:?}");
            assert_eq!(of(&findings, "Other keys").len(), usize::from(hotkey_too));
        }
    }

    #[test]
    fn a_pad_of_hotkeys_is_no_silent_keyboard() {
        let mut t = AutoTest::new(InputSource::Evdev);
        let mut at = Instant::now();
        t.start_at(at);
        at += IDLE_DURATION;
        t.tick_at(at);
        for key in 183..=186 {
            at += Duration::from_millis(400);
            t.process_hotkey(&evt(key, KeyEventType::Press, at, 0));
        }
        // They are progress: the screen does not say that nothing arrives
        let rows = t.sweep_rows(at + Duration::from_secs(1));
        assert!(rows.iter().all(|r| r.label != "No input"));
        t.tick_at(at + Duration::from_secs(600));
        let findings = analyze_with(&t, &[], &InputPath::default());
        assert!(!findings.iter().any(Finding::is_issue), "{findings:?}");
        assert!(findings.iter().any(|f| f.advice.contains("macro pad")));
        let other: Vec<u16> = of(&findings, "Other keys")[0]
            .keys
            .iter()
            .map(|k| k.0)
            .collect();
        assert_eq!(other, [183, 184, 185, 186]);
    }

    #[test]
    fn many_keys_missing_after_a_silence_are_not_few_once_most_were_pressed() {
        // Pressing all but two of the keys that were missing, later, does not
        // make those two dead.
        let keys = keys_of(KeyboardLayout::Ansi, FormFactor::Compact60);
        let (mut t, _, _) = sweep((KeyboardLayout::Ansi, FormFactor::Auto), &keys[..30]);
        while t.is_running() {
            t.skip_step();
        }
        let mut at = Instant::now() + Duration::from_secs(3600);
        let mut events = Vec::new();
        for key in without(&keys[30..], &[36, 37]) {
            at += Duration::from_millis(300);
            events.push(evt(key, KeyEventType::Press, at, 0));
        }
        let findings = analyze_events(&t, &events);
        let issues: Vec<_> = findings.iter().filter(|f| f.is_issue()).collect();
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].category, "Connection");
        assert_eq!(issues[0].detail, "Not checked: J, K");
    }

    /// Which keys a keyboard is expected to have, and what a missing one
    /// means.
    mod missing_keys {
        use super::*;
        use crate::keyboard::coverage::on_every_size;
        use FormFactor as F;

        const ANSI: KeyboardLayout = KeyboardLayout::Ansi;
        const FUNCTION_ROW: [u16; 12] = [59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 87, 88];
        const ARROWS: [u16; 4] = [103, 105, 108, 106];
        /// Insert, Home, Page Up, Delete, End, Page Down
        const EDIT_KEYS: [u16; 6] = [110, 102, 104, 111, 107, 109];
        /// Print Screen, Scroll Lock, Pause
        const SYSTEM_KEYS: [u16; 3] = [99, 70, 119];
        /// Brightness, overview, launcher, keyboard backlight, tracks, volume
        const MEDIA_ROW: [u16; 12] = [224, 225, 120, 204, 229, 230, 165, 164, 163, 113, 114, 115];
        const NUMBER_ROW: [u16; 14] = [41, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14];
        const HOME_ROW: [u16; 12] = [30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 28];

        fn main_block() -> Vec<u16> {
            keys_of(ANSI, F::Compact60)
        }

        /// A 40% keyboard in rows of twelve, with arrow keys.
        fn forty() -> Vec<u16> {
            let main = [1, 14, 15, 28, 29, 42, 56, 57, 125];
            let rows = (16..=25).chain(30..=40).chain(44..=53);
            rows.chain(main).chain(ARROWS).collect()
        }

        /// The left half of a split keyboard.
        fn left_half() -> Vec<u16> {
            let rows = (1..=6).chain(15..=20).chain([58]).chain(30..=34);
            rows.chain([42])
                .chain(44..=48)
                .chain([29, 125, 56, 57])
                .collect()
        }

        /// A keypad for the left hand, with 1-5, Q-R, A-F, Z-V and arrows.
        fn game_keypad() -> Vec<u16> {
            let rows = (2..=6).chain(15..=19).chain([58]).chain(30..=33);
            rows.chain([42])
                .chain(44..=47)
                .chain([57, 56])
                .chain(ARROWS)
                .collect()
        }

        /// The sweep as [`sweep`] runs it, but the user goes on with the next
        /// step, so that the keyboard has not just fallen silent.
        fn sweep_and_go_on(size: F, pressed: &[u16]) -> Vec<Finding> {
            let (mut t, ..) = sweep((ANSI, size), pressed);
            go_on(&mut t, pressed[0])
        }

        fn go_on(t: &mut AutoTest, key: u16) -> Vec<Finding> {
            let at = t.sweep_ended.unwrap() + Duration::from_secs(2);
            t.process_event(&evt(key, KeyEventType::Press, at, 0));
            let parts = ctx_parts();
            t.analyze(&ctx!(parts))
        }

        /// The sweep over `pressed`, left with Ctrl+N (or Ctrl+C) after that.
        fn left_with(
            stop: fn(&mut AutoTest),
            size: F,
            pressed: &[u16],
        ) -> (AutoTest, Vec<Finding>) {
            let mut t = AutoTest::new(InputSource::Evdev);
            t.set_size(size);
            t.set_key_plan(key_plan(ANSI, size != F::Auto, size));
            let mut at = Instant::now() - Duration::from_secs(60);
            t.start_at(at);
            at += IDLE_DURATION;
            t.tick_at(at);
            for k in pressed {
                at += Duration::from_millis(200);
                t.process_event(&evt(*k, KeyEventType::Press, at, 0));
                t.tick_at(at);
            }
            assert_eq!(t.current_step(), Some(StepKind::Sweep));
            stop(&mut t);
            let parts = ctx_parts();
            let findings = t.analyze(&ctx!(parts));
            (t, findings)
        }

        fn ctrl_n(size: F, pressed: &[u16]) -> Vec<Finding> {
            left_with(AutoTest::skip_step, size, pressed).1
        }

        fn issues(findings: &[Finding]) -> Vec<&Finding> {
            findings.iter().filter(|f| f.is_issue()).collect()
        }

        fn critical(findings: &[Finding]) -> Vec<u16> {
            let critical = findings.iter().filter(|f| f.severity == Severity::Critical);
            critical.flat_map(|f| f.keys.iter().map(|k| k.0)).collect()
        }

        /// The one finding that names `key`.
        fn naming(findings: &[Finding], key: u16) -> &Finding {
            let named: Vec<&Finding> = findings
                .iter()
                .filter(|f| f.keys.contains(&KeyCode(key)))
                .collect();
            assert_eq!(named.len(), 1, "{key}: {findings:#?}");
            named[0]
        }

        fn sorted(keys: impl IntoIterator<Item = u16>) -> Vec<u16> {
            let mut keys: Vec<u16> = keys.into_iter().collect();
            keys.sort_unstable();
            keys
        }

        fn codes(finding: &Finding) -> Vec<u16> {
            sorted(finding.keys.iter().map(|k| k.0))
        }

        #[test]
        fn a_numpad_of_its_own_is_judged_without_the_main_block() {
            let numpad = keys_of(ANSI, F::Numpad);
            // Many have Esc, Tab and Backspace too, a few no NumLock
            let more = [&[1, 15, 14][..], &numpad].concat();
            for size in [F::Auto, F::Numpad] {
                let findings = sweep_and_go_on(size, &without(&more, &[69]));
                let found = issues(&findings);
                assert_eq!(found.len(), 1, "{findings:#?}");
                assert_eq!(found[0].severity, Severity::Warning);
                assert_eq!(codes(found[0]), [69]);
                assert!(found[0].advice.contains("no NumLock"), "{found:?}");
            }
            for keys in [&numpad, &more] {
                let (mut t, findings, waited) = sweep((ANSI, F::Auto), keys);
                assert!(issues(&findings).is_empty(), "{findings:#?}");
                assert!(waited <= SWEEP_GRACE, "{waited:?}");
                assert!(naming(&findings, 30).advice.contains("--size numpad"));
                assert!(issues(&go_on(&mut t, 71)).is_empty());
                // A dead key is one, whether or not the user goes on at once
                let (mut t, findings, _) = sweep((ANSI, F::Auto), &without(keys, &[77]));
                for findings in [findings, go_on(&mut t, 71)] {
                    assert_eq!(critical(&findings), [77], "{findings:#?}");
                    assert_eq!(issues(&findings).len(), 1, "{findings:#?}");
                }
            }
            // Silent from the middle on
            let (_, findings, _) = sweep((ANSI, F::Auto), &more[..12]);
            assert_eq!(issues(&findings)[0].category, "Connection");
            assert!(issues(&findings)[0].title.contains("with 8 still"));
            assert!(issues(&findings)[0].advice.contains("choose its size"));
            // A pad that sends digits, with Esc and Backspace or without
            let digits = without(&numpad, &NUMPAD_OPERATORS.map(|k| k.0));
            for keys in [&digits, &[&[1, 14][..], &digits].concat()] {
                let findings = sweep_and_go_on(F::Auto, keys);
                let found = issues(&findings);
                assert_eq!(found.len(), 1, "{findings:#?}");
                assert_eq!(found[0].severity, Severity::Warning);
                assert_eq!(codes(found[0]), [55, 69, 74, 78, 98]);
                assert!(found[0].advice.contains("--size pad"), "{found:?}");
            }
            // Some numpads have navigation and arrow keys. One with F keys or
            // the whole navigation block has a main block
            let more = [&more[..], &EDIT_KEYS, &ARROWS].concat();
            let findings = sweep_and_go_on(F::Auto, &more);
            assert!(issues(&findings).is_empty(), "{findings:#?}");
            for block in [&FUNCTION_ROW[..], &SYSTEM_KEYS] {
                let findings = sweep_and_go_on(F::Auto, &[&more[..], block].concat());
                assert_eq!(naming(&findings, 30).severity, Severity::Warning);
            }
            // ... even if it does nothing at all
            let rest = without(&keys_of(ANSI, F::Full), &main_block());
            let findings = sweep_and_go_on(F::Auto, &without(&rest, &FUNCTION_ROW));
            assert_eq!(naming(&findings, 30).severity, Severity::Warning);
        }

        #[test]
        fn a_gap_in_a_whole_navigation_block_is_a_dead_key_on_any_setting() {
            let block = [&EDIT_KEYS[..], &SYSTEM_KEYS].concat();
            for size in [F::Auto, F::Compact96, F::Compact75] {
                let rest = without(&keys_of(ANSI, size), &block);
                let with = |keys: &[u16]| [&rest[..], keys].concat();
                for dead in [111u16, 102, 107, 104, 109, 99] {
                    let keys = with(&without(&block, &[dead]));
                    let (t, ..) = sweep((ANSI, size), &keys);
                    assert_eq!(t.outcome_of(StepKind::Sweep), Some(StepOutcome::TimedOut));
                    assert_eq!(critical(&sweep_and_go_on(size, &keys)), [dead]);
                    assert_eq!(codes(issues(&ctrl_n(size, &keys))[0]), [dead]);
                }
                for healthy in [
                    &block[..],
                    &EDIT_KEYS,
                    &[&EDIT_KEYS[..], &[99]].concat(),
                    &without(&block, &[110]),
                    // Laptops with the others on Fn and the arrows
                    &[99, 119, 110, 111],
                    &[99, 119, 110, 111, 102, 107],
                    // 75% and 96%
                    &[99, 119, 111, 102, 107, 104, 109],
                    &[110, 111, 104, 109],
                ] {
                    let (_, findings, waited) = sweep((ANSI, size), &with(healthy));
                    assert!(issues(&findings).is_empty(), "{healthy:?}: {findings:#?}");
                    assert!(waited <= SWEEP_SETTLE, "{waited:?}");
                }
            }
        }

        #[test]
        fn a_few_f_keys_on_a_layer_do_not_give_a_small_keyboard_a_grave_key() {
            for f_keys in [&FUNCTION_ROW[..1], &FUNCTION_ROW[..3], &[]] {
                let keys = without(&keys_of(ANSI, F::Compact65), &[41]);
                let findings = sweep_and_go_on(F::Auto, &[&keys[..], f_keys].concat());
                assert!(issues(&findings).is_empty(), "{f_keys:?}: {findings:#?}");
            }
            // One with a function row has it
            let findings = sweep_and_go_on(F::Auto, &without(&keys_of(ANSI, F::Tkl), &[41]));
            assert_eq!(critical(&findings), [41]);
        }

        #[test]
        fn a_dead_row_of_a_forty_is_told_from_a_row_not_come_to() {
            // Row by row, without arrows and most punctuation
            let rows = (15..=25).chain([14, 1]).chain(30..=38).chain([28, 42]);
            let keys: Vec<u16> = rows.chain(44..=50).chain([29, 125, 56, 57]).collect();
            for row in [16..=25, 30..=38] {
                let row: Vec<u16> = row.collect();
                let findings = ctrl_n(F::Compact40, &without(&keys, &row));
                let found = issues(&findings);
                assert_eq!(found.len(), 1, "{findings:#?}");
                assert_eq!(found[0].severity, Severity::Warning);
                assert_eq!(codes(found[0]), row);
            }
            for pressed in 13..=24 {
                let findings = ctrl_n(F::Compact40, &keys[..pressed]);
                assert!(issues(&findings).is_empty(), "{pressed}: {findings:#?}");
            }
        }

        #[test]
        fn a_laptop_without_any_navigation_key_is_told_of_delete() {
            let keys = keys_of(ANSI, F::Laptop);
            let findings = sweep_and_go_on(F::Laptop, &keys);
            assert!(
                !findings.iter().any(|f| f.keys.contains(&KeyCode(111))),
                "{keys:?}"
            );
            let block = [&EDIT_KEYS[..], &SYSTEM_KEYS].concat();
            let findings = sweep_and_go_on(F::Laptop, &without(&keys, &block));
            assert!(issues(&findings).is_empty(), "{findings:#?}");
            assert_eq!(codes(naming(&findings, 111)), [111]);
        }

        #[test]
        fn a_second_dead_key_makes_no_less_of_caps_lock() {
            let keys = keys_of(ANSI, F::Tkl);
            for common in [58, 125, 110] {
                // P or an arrow key is dead too
                for other in [25, 103] {
                    let findings = ctrl_n(F::Tkl, &without(&keys, &[common, other]));
                    for key in [common, other] {
                        assert_eq!(naming(&findings, key).severity, Severity::Warning);
                    }
                }
            }
        }

        // --- Left with Ctrl+N ----------------------------------------------

        #[test]
        fn dead_keys_the_screen_listed_are_a_warning_after_ctrl_n() {
            let full = keys_of(ANSI, F::Full);
            for dead in [
                &[71u16, 75, 79][..],          // numpad 7, 4, 1
                &HOME_ROW,                     // with Enter
                &NUMBER_ROW,                   // with ` and Backspace
                &[59, 60, 61, 62],             // F1-F4
                &[17, 31, 45, 23, 37, 51, 10], // here and there
                &[82, 83, 96, 78, 74, 55, 98], // the edge of the numpad
            ] {
                for size in [F::Auto, F::Full] {
                    let findings = ctrl_n(size, &without(&full, dead));
                    let found = issues(&findings);
                    assert_eq!(found.len(), 1, "{dead:?} {size:?}: {findings:#?}");
                    assert_eq!(found[0].severity, Severity::Warning);
                    assert_eq!(codes(found[0]), sorted(dead.iter().copied()));
                    // They may have been pressed: that they were not is no fact
                    let text = format!("{} {}", found[0].title, found[0].advice);
                    assert!(!text.contains("not pressed"), "{text}");
                    assert!(found[0].advice.contains("you pressed them"), "{text}");
                    // Only what was on the screen can have been given up on
                    let (t, _) = left_with(AutoTest::skip_step, size, &without(&full, dead));
                    let coverage = t.coverage();
                    assert!(coverage.iter().all(SectionCoverage::listed));
                }
            }
        }

        #[test]
        fn a_dead_row_is_told_from_a_row_not_come_to() {
            // A laptop without the three keys right of AltGr
            let laptop = without(&main_block(), &[126, 127, 97]);
            let bottom_row: Vec<u16> = (44..=54).chain([42]).collect();
            for row in [&NUMBER_ROW[..], &HOME_ROW, &bottom_row] {
                let findings = ctrl_n(F::Auto, &without(&laptop, row));
                let found = issues(&findings);
                assert_eq!(found.len(), 1, "{row:?}: {findings:#?}");
                // (Without a function row, Esc may have the place of `)
                assert_eq!(codes(found[0]), sorted(without(row, &[41])));
            }
            // Going row by row, left with a row to go
            for pressed in 40..=46 {
                let findings = ctrl_n(F::Auto, &main_block()[..pressed]);
                assert!(issues(&findings).is_empty(), "{pressed}: {findings:#?}");
            }
            // The view named the keys it warns about
            let (mut t, _) = left_with(|_| {}, F::Auto, &without(&laptop, &NUMBER_ROW));
            let main = t.sweep_rows(Instant::now()).remove(0).value;
            for text in ["missing: 1, 2, 3", ", Backspace, and 4 that many"] {
                assert!(main.contains(text), "{main}");
            }
            t.skip_step();
        }

        #[test]
        fn a_media_row_is_not_called_dead_after_ctrl_n_either() {
            // The sweep of a laptop whose F keys send media keys ends by the
            // timeout or with Ctrl+N
            let keys = without(&keys_of(ANSI, F::Laptop), &FUNCTION_ROW);
            for sent in [&MEDIA_ROW[..], &[]] {
                let findings = ctrl_n(F::Laptop, &[sent, &keys].concat());
                assert!(issues(&findings).is_empty(), "{findings:#?}");
                assert!(naming(&findings, 63).advice.contains("Fn Lock"));
            }
            // Having come to the F keys, the user did come to the arrows
            let keys = [&MEDIA_ROW[..], &without(&keys, &ARROWS)].concat();
            let findings = ctrl_n(F::Laptop, &keys);
            let found = issues(&findings);
            assert_eq!(found.len(), 1, "{findings:#?}");
            assert_eq!(codes(found[0]), sorted(ARROWS));
        }

        #[test]
        fn leaving_the_sweep_early_accuses_no_key() {
            let main = main_block();
            for (size, pressed) in [
                (F::Auto, &main[..45]),
                (F::Compact60, &main[..45]),
                (F::Tkl, &main[..45]),
                // Tried a few keys of another section
                (F::Auto, &[&main[..], &FUNCTION_ROW[..4]].concat()),
                (F::Tkl, &[&main[..], &FUNCTION_ROW[..2]].concat()),
                (F::Auto, &[&main[..], &[69, 71]].concat()),
                // Nothing but the main block, though the size has more
                (F::Tkl, &main),
                (F::Laptop, &main),
                // A 40% keyboard
                (F::Auto, &forty()),
                (F::Compact60, &forty()),
                (F::Auto, &left_half()),
            ] {
                let (t, findings) = left_with(AutoTest::skip_step, size, pressed);
                assert!(issues(&findings).is_empty(), "{size:?}: {findings:#?}");
                // Every missing key of a section that was started is named
                for section in t.coverage().iter().filter(|c| c.verified > 0) {
                    for key in section.required.iter().chain(&section.may_lack) {
                        let named = naming(&findings, key.0);
                        assert!(!named.title.contains("not pressed"), "{named:?}");
                    }
                }
            }
            // Ctrl+C is no sign of having looked for the last keys
            let (_, findings) = left_with(AutoTest::abort, F::Auto, &main[..48]);
            assert!(issues(&findings).is_empty(), "{findings:#?}");
        }

        #[test]
        fn a_dead_block_that_is_all_that_is_left_is_not_passed_over_with_ctrl_n() {
            let numpad = keys_of(ANSI, F::Numpad);
            let block = [&EDIT_KEYS[..], &SYSTEM_KEYS].concat();
            for (size, dead, alive) in [
                (F::Full, &numpad[..], 0),
                (F::Full, &numpad, 4),
                (F::Compact96, &numpad, 0),
                (F::Tkl, &FUNCTION_ROW, 0),
                (F::Tkl, &FUNCTION_ROW, 2),
                (F::Tkl, &block, 0),
            ] {
                let keys = without(&keys_of(ANSI, size), &dead[alive..]);
                let findings = ctrl_n(size, &keys);
                let found = issues(&findings);
                assert_eq!(found.len(), 1, "{size:?}: {findings:#?}");
                assert_eq!(found[0].severity, Severity::Warning);
                assert!(found[0].advice.contains("If "), "{:?}", found[0]);
                for key in &dead[alive..] {
                    naming(&findings, *key);
                }
                // With another block to go as well, nobody can tell
                let findings = ctrl_n(size, &without(&keys, &ARROWS));
                assert!(issues(&findings).is_empty(), "{size:?}: {findings:#?}");
            }
            // A laptop's function row may send media keys
            let keys = without(&keys_of(ANSI, F::Laptop), &FUNCTION_ROW);
            let findings = ctrl_n(F::Laptop, &keys);
            assert!(issues(&findings).is_empty(), "{findings:#?}");
            // Nobody said that there is a numpad
            let findings = ctrl_n(
                F::Auto,
                &[&keys_of(ANSI, F::Tkl)[..], &numpad[..3]].concat(),
            );
            assert!(issues(&findings).is_empty(), "{findings:#?}");
        }

        #[test]
        fn dead_arrow_keys_are_not_passed_over_with_ctrl_n() {
            // Nothing else is missing, so that is what the user gave up on
            for (size, alive) in [
                (F::Tkl, &[][..]),
                (F::Laptop, &[]),
                (F::Compact65, &[]),
                (F::Auto, &ARROWS[..1]),
            ] {
                let keys = without(&keys_of(ANSI, size), &ARROWS);
                let findings = ctrl_n(size, &[&keys[..], alive].concat());
                let found = issues(&findings);
                assert_eq!(found.len(), 1, "{size:?}: {findings:#?}");
                assert_eq!(found[0].severity, Severity::Warning);
                assert_eq!(codes(found[0]), sorted(without(&ARROWS, alive)));
            }
        }

        #[test]
        fn keys_many_keyboards_lack_are_not_tested_either_after_an_early_exit() {
            let (t, findings) = left_with(AutoTest::skip_step, F::Auto, &main_block()[..45]);
            let not_tested = naming(&findings, 29); // left Ctrl
            assert_eq!(not_tested.category, "Not tested");
            for key in [125, 126, 127, 97] {
                assert_eq!(naming(&findings, key), not_tested);
            }
            assert_eq!(t.skipped_steps(), [StepKind::Sweep]);
            assert!(!findings.iter().any(|f| f.category == "Not registered"));
        }

        // --- Keyboards smaller than 60% ------------------------------------

        #[test]
        fn a_forty_percent_keyboard_passes_as_one() {
            let no_arrows = without(&forty(), &ARROWS);
            for keys in [forty(), no_arrows, main_block()] {
                for layout in KeyboardLayout::ALL {
                    let (t, findings, waited) = sweep((layout, F::Compact40), &keys);
                    assert!(issues(&findings).is_empty(), "{layout:?}: {findings:#?}");
                    assert_eq!(t.outcome_of(StepKind::Sweep), Some(StepOutcome::Passed));
                    assert!(waited <= SWEEP_SETTLE, "{waited:?}");
                }
            }
            // What every keyboard has must work
            for dead in [30, 50, 57, 28, 14, 15, 1, 42, 29, 56] {
                let (t, findings, _) = sweep((ANSI, F::Compact40), &without(&forty(), &[dead]));
                assert_eq!(critical(&findings), [dead]);
                assert_eq!(t.outcome_of(StepKind::Sweep), Some(StepOutcome::TimedOut));
            }
            let findings = sweep_and_go_on(F::Compact40, &without(&forty(), &[106]));
            assert_eq!(critical(&findings), [106]);
        }

        #[test]
        fn a_forty_percent_keyboard_taken_for_a_larger_one_is_told_its_size() {
            for size in [F::Auto, F::Compact60] {
                let findings = sweep_and_go_on(size, &forty());
                let found = issues(&findings);
                assert_eq!(found.len(), 1, "{size:?}: {findings:#?}");
                assert_eq!(found[0].severity, Severity::Warning);
                assert!(found[0].advice.contains("--size 40"), "{:?}", found[0]);
                assert!((2..=11).all(|digit| codes(found[0]).contains(&digit)));
                // Caps Lock and right Shift belong in the same sentence
                for key in [58, 54, 26] {
                    assert_eq!(naming(&findings, key), found[0]);
                }

                // A key it does have is dead, whatever its size
                let findings = sweep_and_go_on(size, &without(&forty(), &[37, 28]));
                assert_eq!(sorted(critical(&findings)), [28, 37], "{size:?}");
                assert_eq!(naming(&findings, 2).severity, Severity::Warning);
            }
        }

        #[test]
        fn half_a_keyboard_taken_for_a_whole_one_is_told_its_size() {
            let main = main_block();
            let right_half = without(&main, &[&left_half()[..], &[41]].concat());
            let right_half = [&right_half[..], &[57, 48]].concat();
            // Letters and Space, everything else on layers
            let thirty: Vec<u16> = forty()
                .into_iter()
                .filter(|k| matches!(k, 16..=25 | 30..=38 | 44..=50 | 57))
                .collect();
            for keys in [left_half(), right_half, game_keypad(), thirty] {
                for size in [F::Auto, F::Compact60] {
                    let findings = sweep_and_go_on(size, &keys);
                    let found = issues(&findings);
                    assert_eq!(found.len(), 1, "{size:?} {keys:?}: {findings:#?}");
                    assert_eq!(found[0].severity, Severity::Warning);
                    assert!(found[0].advice.contains("--size pad"), "{:?}", found[0]);
                }
            }
            // A keypad with nine letters is not enough of a main block
            let nine = [16, 17, 18, 30, 31, 32, 44, 45, 46];
            let findings = sweep_and_go_on(F::Auto, &nine);
            let found = issues(&findings);
            assert_eq!(found.len(), 1, "{findings:#?}");
            assert_eq!(found[0].severity, Severity::Warning);
            assert!(found[0].advice.contains("--size pad"), "{:?}", found[0]);
        }

        #[test]
        fn a_dead_key_or_row_of_a_larger_keyboard_stays_an_issue() {
            // A digit is no sign of a smaller keyboard, nor are a few
            for dead in [
                &[4u16][..],
                &[2, 3, 4],
                &[3, 17, 31, 45],
                &[12, 13, 26, 27, 43],
            ] {
                for size in [F::Compact60, F::Auto] {
                    let findings = sweep_and_go_on(size, &without(&main_block(), dead));
                    assert_eq!(sorted(critical(&findings)), dead, "{size:?}");
                }
            }
            let top_row: Vec<u16> = (15..=27).chain([43]).collect();
            let bottom_row: Vec<u16> = (44..=54).chain([42]).collect();
            for size in [F::Auto, F::Compact60, F::Compact65, F::Tkl, F::Full] {
                for row in [&NUMBER_ROW[..], &top_row, &HOME_ROW, &bottom_row] {
                    let keys = match size {
                        F::Auto => main_block(),
                        size => keys_of(ANSI, size),
                    };
                    let findings = sweep_and_go_on(size, &without(&keys, row));
                    let found = issues(&findings);
                    assert!(!found.is_empty(), "{size:?} {row:?}: {findings:#?}");
                    // (Esc has the place of the grave key on small boards)
                    let named: Vec<u16> = found.iter().flat_map(|f| codes(f)).collect();
                    let missed = row.iter().filter(|k| !named.contains(k) && **k != 41);
                    assert_eq!(missed.count(), 0, "{size:?} {row:?}: {findings:#?}");
                    // Letters are on every keyboard
                    let letters = row.iter().filter(|k| on_every_size(KeyCode(**k)));
                    for key in letters.filter(|k| **k != 14) {
                        assert_eq!(naming(&findings, *key).severity, Severity::Critical);
                    }
                }
            }
            // A keyboard with a function row or a size of its own has digits
            for (size, keys) in [
                (F::Auto, keys_of(ANSI, F::Compact75)),
                (F::Compact65, keys_of(ANSI, F::Compact65)),
            ] {
                let findings = sweep_and_go_on(size, &without(&keys, &NUMBER_ROW));
                assert_eq!(
                    critical(&findings).len(),
                    if size == F::Auto { 14 } else { 13 }
                );
            }
        }

        #[test]
        fn a_pad_is_checked_for_the_keys_that_were_pressed() {
            let macro_pad = vec![183, 184, 185, 186, 113, 115];
            let two_letters = vec![30, 48];
            for keys in [left_half(), game_keypad(), macro_pad, two_letters, forty()] {
                let (mut t, findings, waited) = sweep((ANSI, F::Pad), &keys);
                assert!(issues(&findings).is_empty(), "{keys:?}: {findings:#?}");
                assert_eq!(t.outcome_of(StepKind::Sweep), Some(StepOutcome::Passed));
                assert_eq!(waited, SWEEP_SETTLE);
                // The user compares the list with the keyboard
                let list = findings
                    .iter()
                    .find(|f| f.category == "Key coverage")
                    .unwrap();
                assert!(list.title.starts_with(&format!("{} key", keys.len())));
                for key in &keys {
                    let name = key_name(KeyCode(*key));
                    assert!(list.detail.contains(&*name), "{name}: {list:?}");
                }
                assert!(list.advice.contains("not in the list"), "{list:?}");
                let unwanted = ["Other keys", "Not tested", "Not registered", "Not checked"];
                assert!(!findings.iter().any(|f| unwanted.contains(&f.category)));
                assert_eq!(t.checked_keys(), keys.len());
                assert!(t
                    .clean_run_summary()
                    .contains(&format!("{} keys", keys.len())));

                // It is only asked for keys it has
                let asked = t.rollover_keys();
                assert!(asked.iter().all(|k| keys.contains(&k.0)), "{asked:?}");
                assert_eq!(t.rollover_target(), keys.len().min(GOOD_ROLLOVER));
                assert!(!t.instruction(StepKind::Hold).contains("letter"));
                let findings = go_on(&mut t, keys[0]);
                assert!(issues(&findings).is_empty(), "{keys:?}: {findings:#?}");
            }

            // Ctrl+N after the last key is not skipping anything
            let (t, _) = left_with(AutoTest::skip_step, F::Pad, &left_half());
            assert_eq!(t.skipped_steps(), []);
            let (t, findings) = left_with(AutoTest::skip_step, F::Pad, &[]);
            assert_eq!(t.skipped_steps(), [StepKind::Sweep]);
            assert!(issues(&findings).is_empty(), "{findings:#?}");
            assert!(t.clean_run_summary().contains("no key was checked"));
        }

        #[test]
        fn a_pad_whose_keys_send_shortcuts_is_listed_by_them() {
            use KeyEventType::{Press, Release};
            let mut t = AutoTest::new(InputSource::Evdev);
            t.set_size(F::Pad);
            t.set_key_plan(key_plan(ANSI, true, F::Pad));
            let mut at = Instant::now();
            t.start_at(at);
            at += IDLE_DURATION;
            t.tick_at(at);
            // One key sends Win+P
            for (ms, key, kind) in [
                (500, 125, Press),
                (1, 25, Press),
                (60, 25, Release),
                (1, 125, Release),
            ] {
                at += Duration::from_millis(ms);
                t.process_event(&evt(key, kind, at, 0));
            }
            assert_eq!(t.checked_keys(), 1);
            let findings = finish_sweep((t, at));
            assert!(issues(&findings).is_empty(), "{findings:#?}");
            let list = findings
                .iter()
                .find(|f| f.category == "Key coverage")
                .unwrap();
            assert!(list.detail.contains("Win+P"), "{list:?}");
        }

        #[test]
        fn a_pad_that_sends_nothing_is_an_issue() {
            let (t, findings, waited) = sweep((ANSI, F::Pad), &[]);
            assert!(waited >= StepKind::Sweep.timeout(), "{waited:?}");
            assert_eq!(issues(&findings).len(), 1, "{findings:#?}");
            assert_eq!(findings[0].title, "No key registered in the sweep");
            assert!(!t.instruction(StepKind::Rollover).contains('Q'));
            // The view says so while the sweep waits, and lists what arrives
            let mut t = AutoTest::new(InputSource::Evdev);
            t.set_size(F::Pad);
            t.set_key_plan(key_plan(ANSI, true, F::Pad));
            let t0 = Instant::now();
            t.start_at(t0);
            let s = t0 + IDLE_DURATION;
            t.tick_at(s);
            t.tick_at(s + Duration::from_secs(1));
            assert_eq!(t.current_step(), Some(StepKind::Sweep));
            assert_eq!(t.step_fraction(StepKind::Sweep), 0.0);
            let row = |t: &AutoTest, label: &str, at| {
                let rows = t.sweep_rows(at).into_iter();
                rows.filter(|r| r.label == label).map(|r| r.value).next()
            };
            assert!(row(&t, "No input", s + Duration::from_secs(12)).is_some());
            t.process_event(&evt(
                30,
                KeyEventType::Press,
                s + Duration::from_secs(12),
                0,
            ));
            let now = s + Duration::from_secs(13);
            assert_eq!(row(&t, "No input", now), None);
            assert_eq!(row(&t, "Checked", now).unwrap(), "1 key(s): A");
            assert!(row(&t, "Ends", now).unwrap().starts_with("in 9s"));
        }

        // --- Sections that do nothing --------------------------------------

        #[test]
        fn a_dead_block_is_an_issue_once_the_size_is_chosen() {
            for size in [F::Laptop, F::Compact75, F::Tkl, F::Compact65] {
                let keys = keys_of(ANSI, size);
                for dead in [&ARROWS[..], &main_block()] {
                    let (t, findings, _) = sweep((ANSI, size), &without(&keys, dead));
                    let found = issues(&findings);
                    assert_eq!(found.len(), 1, "{size:?}: {findings:#?}");
                    assert_eq!(found[0].severity, Severity::Warning);
                    // It was chosen already
                    assert!(!found[0].advice.contains("choose its size"));
                    // One finding on them, not two that disagree
                    let coverage = findings.iter().find(|f| f.category == "Key coverage");
                    let coverage = coverage.unwrap();
                    let name = t.coverage();
                    let name = name.iter().find(|c| c.verified == 0 && c.expected).unwrap();
                    let name = name.section.name().to_lowercase();
                    assert!(
                        coverage.detail.contains(&format!("{name} 0 of")),
                        "{coverage:?}"
                    );
                    let rest = coverage.detail.split("Not tested").nth(1).unwrap_or("");
                    assert!(!rest.contains(&name), "{coverage:?}");
                    assert!(!coverage.advice.contains(&name), "{coverage:?}");
                }
            }
            // On a keyboard of unknown size nobody may have tried them
            let keys = without(&keys_of(ANSI, F::Tkl), &ARROWS);
            let findings = sweep_and_go_on(F::Auto, &keys);
            assert!(issues(&findings).is_empty(), "{findings:#?}");
        }

        #[test]
        fn a_function_row_that_sends_media_keys_is_not_dead() {
            let media = |size, sent: &[u16]| {
                let keys = without(&keys_of(ANSI, size), &FUNCTION_ROW);
                sweep_and_go_on(size, &[sent, &keys].concat())
            };
            for (size, sent) in [
                (F::Laptop, &MEDIA_ROW[..]),
                // Handled by the firmware, or an input that does not pass them
                (F::Laptop, &[]),
                (F::Compact75, &MEDIA_ROW),
                (F::Full, &MEDIA_ROW[..2]),
                (F::Tkl, &[148, 149]),
            ] {
                let findings = media(size, sent);
                assert!(issues(&findings).is_empty(), "{size:?}: {findings:#?}");
                let row = naming(&findings, 63);
                assert_eq!(row.severity, Severity::Info);
                assert!(row.advice.contains("Fn Lock"), "{row:?}");
            }
            // Nothing arrived in its place: a volume knob is no function row
            for sent in [&[][..], &[113, 114, 115]] {
                let findings = media(F::Compact75, sent);
                let found = issues(&findings);
                assert_eq!(found.len(), 1, "{findings:#?}");
                assert_eq!(codes(found[0]), sorted(FUNCTION_ROW));
                assert_eq!(found[0].severity, Severity::Warning);
                assert!(found[0].advice.contains("Fn Lock"), "{:?}", found[0]);
            }
        }

        #[test]
        fn a_function_row_that_is_half_media_keys_is_not_called_dead() {
            // F1-F8 have a second function, F9-F12 have none
            let keys = without(&keys_of(ANSI, F::Laptop), &FUNCTION_ROW[..8]);
            let keys = [&MEDIA_ROW[..8], &keys].concat();
            for size in [F::Laptop, F::Auto] {
                let findings = sweep_and_go_on(size, &keys);
                assert_eq!(critical(&findings), [0u16; 0], "{size:?}");
                let row = naming(&findings, 59);
                assert_eq!(row.severity, Severity::Warning);
                assert!(row.advice.contains("Fn Lock"), "{row:?}");
            }
            // One or two dead ones are, though the keyboard has media keys too
            let keys = without(&keys_of(ANSI, F::Full), &[63, 64]);
            let findings = sweep_and_go_on(F::Full, &[&MEDIA_ROW[..], &keys].concat());
            assert_eq!(sorted(critical(&findings)), [63, 64]);
            // So is half a row where nothing arrived instead
            let keys = without(&keys_of(ANSI, F::Full), &FUNCTION_ROW[..6]);
            let findings = sweep_and_go_on(F::Full, &keys);
            assert_eq!(critical(&findings).len(), 6);
        }

        #[test]
        fn the_missing_keys_of_a_section_hardly_touched_are_named() {
            let keys = keys_of(ANSI, F::Compact60);
            let with = |more: &[u16]| sweep_and_go_on(F::Auto, &[&keys[..], more].concat());

            // No keyboard has a single arrow key
            for alive in ARROWS {
                let findings = with(&[alive]);
                let found = issues(&findings);
                assert_eq!(found.len(), 1, "{findings:#?}");
                assert_eq!(found[0].severity, Severity::Warning);
                assert_eq!(codes(found[0]), sorted(without(&ARROWS, &[alive])));
                assert!(
                    found[0].advice.starts_with("If you pressed"),
                    "{:?}",
                    found[0]
                );
            }

            // NumLock on a laptop, a few F keys on a layer
            for (more, missing) in [
                (&[69u16][..], 16),
                (&[69, 71, 72, 73, 75], 12),
                (&[59, 60, 61], 9),
            ] {
                let findings = with(more);
                assert!(issues(&findings).is_empty(), "{findings:#?}");
                let key = if more[0] == 69 { 76 } else { 65 };
                let named = naming(&findings, key);
                assert_eq!(named.keys.len(), missing, "{named:?}");
                assert_eq!(named.severity, Severity::Info);
            }
            let findings = with(&[111]);
            assert!(issues(&findings).is_empty(), "{findings:#?}");
            assert_eq!(naming(&findings, 104).severity, Severity::Info);

            // A macro pad may well have one arrow
            let findings = sweep_and_go_on(F::Auto, &[183, 184, 103]);
            assert!(issues(&findings).is_empty(), "{findings:#?}");
            assert_eq!(naming(&findings, 105).severity, Severity::Info);
        }

        // --- Print Screen, Scroll Lock, Pause and Insert --------------------

        #[test]
        fn a_large_keyboard_may_lack_the_system_keys_but_not_one_of_them() {
            for size in [F::Full, F::Tkl] {
                let keys = keys_of(ANSI, size);
                for lacking in [&SYSTEM_KEYS[..], &[70, 119]] {
                    let (t, findings, waited) = sweep((ANSI, size), &without(&keys, lacking));
                    assert!(issues(&findings).is_empty(), "{size:?}: {findings:#?}");
                    assert_eq!(t.outcome_of(StepKind::Sweep), Some(StepOutcome::Passed));
                    assert!(waited <= SWEEP_SETTLE, "{waited:?}");
                    assert_eq!(
                        codes(naming(&findings, 119)),
                        sorted(lacking.iter().copied())
                    );
                }
                for dead in [&[99u16][..], &[70, 99], &[99, 119], &[111], &[107]] {
                    let findings = sweep_and_go_on(size, &without(&keys, dead));
                    assert_eq!(sorted(critical(&findings)), dead, "{size:?}");
                }

                // Some have Fn in place of Insert, or lack one of the others
                for (lacking, key, name) in [
                    (&[110u16][..], 110, "Insert"),
                    (&[110, 99, 70, 119], 110, "Insert"),
                    (&[70], 70, "Scroll Lock"),
                    (&[119], 119, "Pause"),
                ] {
                    let (t, findings, waited) = sweep((ANSI, size), &without(&keys, lacking));
                    let found = issues(&findings);
                    assert_eq!(found.len(), 1, "{size:?}: {findings:#?}");
                    assert_eq!(found[0].severity, Severity::Warning);
                    assert_eq!(codes(found[0]), [key]);
                    assert!(found[0].advice.contains(name), "{:?}", found[0]);
                    assert!(!found[0].advice.contains("Caps Lock"), "{:?}", found[0]);
                    assert_eq!(t.outcome_of(StepKind::Sweep), Some(StepOutcome::Passed));
                    assert!(waited <= SWEEP_SETTLE, "{waited:?}");
                }
                // ... but not in place of a whole row
                let findings = sweep_and_go_on(size, &without(&keys, &EDIT_KEYS[..3]));
                assert_eq!(sorted(critical(&findings)), sorted(EDIT_KEYS[..3].to_vec()));

                let block = [&EDIT_KEYS[..], &SYSTEM_KEYS].concat();
                let findings = sweep_and_go_on(size, &without(&keys, &block));
                assert_eq!(issues(&findings).len(), 1, "{findings:#?}");
                for key in block {
                    naming(&findings, key);
                }
            }
            // Smaller ones have some of these keys or others
            for size in [F::Compact75, F::Compact96, F::Laptop, F::Auto] {
                let keys = without(&keys_of(ANSI, size), &[110, 99, 107]);
                let (_, findings, waited) = sweep((ANSI, size), &keys);
                assert!(issues(&findings).is_empty(), "{size:?}: {findings:#?}");
                assert!(waited <= SWEEP_SETTLE, "{waited:?}");
            }
        }

        // --- Terminals -----------------------------------------------------

        #[test]
        fn small_keyboards_pass_through_a_terminal_too() {
            let mut t = AutoTest::new(InputSource::TerminalWithRelease);
            let legend = Legend::for_xkb("us").unwrap();
            t.set_terminal_keys(&TerminalKeys::new(TerminalKind::Kitty, &[legend]));
            t.set_size(F::Compact40);
            t.set_key_plan(key_plan(ANSI, true, F::Compact40));
            let mut at = Instant::now();
            t.start_at(at);
            at += IDLE_DURATION;
            t.tick_at(at);
            for k in without(&forty(), &[44]) {
                at += Duration::from_millis(300);
                t.process_event(&evt(k, KeyEventType::Press, at, 0));
            }
            t.tick_at(at + Duration::from_secs(600));
            let parts = ctx_parts();
            let findings = t.analyze(&ctx!(parts));
            let found = issues(&findings);
            assert_eq!(found.len(), 1, "{findings:#?}");
            assert_eq!(found[0].detail, "Keys: Z");

            // The terminal may be why a key is not in the list of a pad
            t.set_size(F::Pad);
            t.set_key_plan(Vec::new());
            let findings = t.analyze(&ctx!(parts));
            let list = findings
                .iter()
                .find(|f| f.category == "Key coverage")
                .unwrap();
            assert!(list.advice.contains("terminal does not report"), "{list:?}");
            assert!(found[0].advice.contains("its size"));
        }

        #[test]
        fn keys_not_reached_are_not_called_dead_where_the_desktop_may_keep_them() {
            // The Windows key was pressed and opened a menu. Then the user left
            // the sweep, before two of the rows
            let rows = [&NUMBER_ROW[..], &HOME_ROW].concat();
            let mut keys = without(&keys_of(ANSI, F::Tkl), &rows);
            keys.retain(|k| ![125, 126, 127, 97].contains(k));
            for source in [InputSource::Evdev, InputSource::TerminalWithRelease] {
                let mut t = AutoTest::new(source);
                let legend = Legend::for_xkb("us").unwrap();
                t.set_terminal_keys(&TerminalKeys::new(TerminalKind::Kitty, &[legend]));
                t.set_key_plan(key_plan(ANSI, true, F::Auto));
                let mut at = Instant::now() - Duration::from_secs(60);
                t.start_at(at);
                at += IDLE_DURATION;
                t.tick_at(at);
                for k in &keys {
                    at += Duration::from_millis(200);
                    t.process_event(&evt(*k, KeyEventType::Press, at, 0));
                }
                t.skip_step();
                let parts = ctx_parts();
                let findings = t.analyze(&ctx!(parts));
                let found = naming(&findings, 125);
                assert_eq!(found.category, "Not tested", "{findings:#?}");
                let terminal = source != InputSource::Evdev;
                let advice = &found.advice;
                assert_eq!(advice.contains("they are dead"), !terminal, "{advice}");
                assert_eq!(advice.contains("terminal may keep"), terminal, "{advice}");
            }
        }

        // --- Keys pressed after the sweep ----------------------------------

        /// The sweep over `pressed`, after which the user goes on and tries
        /// `late` too.
        fn sweep_and_try(size: F, pressed: &[u16], late: &[u16]) -> Vec<Finding> {
            let (mut t, ..) = sweep((ANSI, size), pressed);
            let mut parts = ctx_parts();
            let mut at = t.sweep_ended.unwrap() + Duration::from_secs(2);
            t.process_event(&evt(pressed[0], KeyEventType::Press, at, 0));
            for k in late {
                at += Duration::from_millis(300);
                parts.8.process_event(&evt(*k, KeyEventType::Press, at, 0));
            }
            t.analyze(&ctx!(parts))
        }

        #[test]
        fn digits_on_a_layer_tried_after_the_sweep_leave_a_small_keyboard_small() {
            for late in [&[2u16][..], &[2, 3, 4], &NUMBER_ROW[1..11]] {
                let findings = sweep_and_try(F::Auto, &forty(), late);
                assert!(critical(&findings).is_empty(), "{late:?}: {findings:#?}");
                let found = issues(&findings);
                assert_eq!(found.len(), 1, "{late:?}: {findings:#?}");
                assert_eq!(found[0].severity, Severity::Warning);
                assert!(found[0].advice.contains("--size 40"), "{:?}", found[0]);
                assert!(late.iter().all(|k| !found[0].keys.contains(&KeyCode(*k))));
            }
            // A larger one does not become a small one by it
            let keys = without(&main_block(), &[3, 4, 5]);
            let findings = sweep_and_try(F::Auto, &keys, &[4, 5]);
            assert_eq!(critical(&findings), [3], "{findings:#?}");
            // With all of them registered nothing is missing
            let digits = &NUMBER_ROW[1..11];
            let findings = sweep_and_try(F::Auto, &without(&main_block(), digits), digits);
            assert!(issues(&findings).is_empty(), "{findings:#?}");
        }

        #[test]
        fn keys_tried_after_the_sweep_say_which_others_there_are() {
            for size in [F::Tkl, F::Full] {
                let keys = keys_of(ANSI, size);
                // With one of the system keys there are the others
                for (late, dead, severity) in [
                    ([70, 119], 99, Severity::Critical),
                    // (Some keyboards have no Pause, though)
                    ([70, 99], 119, Severity::Warning),
                ] {
                    let findings = sweep_and_try(size, &without(&keys, &SYSTEM_KEYS), &late);
                    let found = issues(&findings);
                    assert_eq!(found.len(), 1, "{size:?}: {findings:#?}");
                    assert_eq!(codes(found[0]), [dead]);
                    assert_eq!(found[0].severity, severity);
                }
                let findings = sweep_and_try(size, &without(&keys, &SYSTEM_KEYS), &[99]);
                assert!(issues(&findings).is_empty(), "{size:?}: {findings:#?}");
                // Insert is the only one missing, though Home was forgotten
                let findings = sweep_and_try(size, &without(&keys, &[110, 102]), &[102]);
                let found = issues(&findings);
                assert_eq!(found.len(), 1, "{size:?}: {findings:#?}");
                assert_eq!(found[0].severity, Severity::Warning);
                assert_eq!(codes(found[0]), [110]);
            }
        }

        #[test]
        fn a_section_tried_after_the_sweep_is_counted_with_it() {
            let keys = keys_of(ANSI, F::Tkl);
            let findings = sweep_and_try(F::Tkl, &without(&keys, &FUNCTION_ROW), &[59, 60, 61]);
            let found = naming(&findings, 88);
            assert_eq!(found.title, "Function row: only 3 of 12 keys registered");
            assert_eq!(found.keys.len(), 9);
            let findings = sweep_and_try(F::Tkl, &without(&keys, &ARROWS), &[103]);
            let found = naming(&findings, 106);
            assert_eq!(found.title, "Arrow keys: only 1 of 4 keys registered");
            assert!(!found.advice.contains("a whole part"), "{found:?}");
        }

        // --- Pads and halves with the command from another keyboard ---------

        #[test]
        fn ctrl_n_from_another_keyboard_is_no_key_of_a_pad() {
            let command = |pressed: &[u16], ctrl: u16| [pressed, &[ctrl, 49]].concat();
            for ctrl in [29, 97] {
                let (t, findings) =
                    left_with(AutoTest::skip_step, F::Pad, &command(&[183, 184], ctrl));
                assert_eq!(t.outcome_of(StepKind::Sweep), Some(StepOutcome::Passed));
                let list = findings.iter().find(|f| f.category == "Key coverage");
                assert_eq!(list.unwrap().detail, "Registered: F13, F14.");
                assert_eq!(t.checked_keys(), 2);
                assert_eq!(t.rollover_target(), 2);
            }
            // Nothing was checked, so nothing passed
            for stop in [AutoTest::skip_step as fn(&mut AutoTest), AutoTest::abort] {
                let (t, _) = left_with(stop, F::Pad, &command(&[], 29));
                assert_ne!(t.outcome_of(StepKind::Sweep), Some(StepOutcome::Passed));
                assert_eq!(t.checked_keys(), 0);
            }
            // The half of a keyboard may have both, and a key may still be
            // down
            let mut t = AutoTest::new(InputSource::Evdev);
            t.set_size(F::Pad);
            let mut at = Instant::now() - Duration::from_secs(60);
            t.start_at(at);
            at += IDLE_DURATION;
            t.tick_at(at);
            for (key, kind) in [
                (29, KeyEventType::Press),
                (29, KeyEventType::Release),
                (49, KeyEventType::Press),
                (49, KeyEventType::Release),
                (57, KeyEventType::Press),
                (29, KeyEventType::Press),
                (49, KeyEventType::Press),
            ] {
                at += Duration::from_millis(200);
                t.process_event(&evt(key, kind, at, 0));
            }
            t.skip_step();
            let keys = t.verified_keys().iter().map(|k| k.0);
            assert_eq!(sorted(keys), [29, 49, 57]);
        }

        #[test]
        fn half_a_keyboard_swept_as_a_forty_is_told_of_the_pad_size() {
            let findings = sweep_and_go_on(F::Compact40, &left_half());
            assert!(critical(&findings).is_empty(), "{findings:#?}");
            let found = issues(&findings);
            assert_eq!(found.len(), 1, "{findings:#?}");
            assert!(found[0].advice.contains("--size pad"), "{:?}", found[0]);
            // A dead key or row of one stays dead
            for dead in [&[34u16][..], &[16, 17, 18, 19]] {
                let findings = sweep_and_go_on(F::Compact40, &without(&forty(), dead));
                assert_eq!(sorted(critical(&findings)), dead, "{findings:#?}");
            }
        }

        // --- Other ---------------------------------------------------------

        #[test]
        fn keys_the_view_only_counted_are_not_given_up_on() {
            // Right Ctrl is the last key of the main block, so that the user
            // went past all the others, of which the view gave the number
            for size in [F::Auto, F::Compact60] {
                let findings = ctrl_n(size, &[&forty()[..], &[97]].concat());
                assert!(issues(&findings).is_empty(), "{size:?}: {findings:#?}");
                assert_eq!(naming(&findings, 6).severity, Severity::Info);
            }
        }

        #[test]
        fn a_wrong_size_is_not_blamed_on_keys_that_did_register() {
            for (size, pressed) in [
                (F::Compact60, &[71u16, 72, 73, 103][..]),
                (F::Numpad, &[49, 50, 51]),
                (F::Compact40, &[69, 71]),
            ] {
                let findings = sweep_and_go_on(size, pressed);
                let found = issues(&findings);
                assert_eq!(found.len(), 1, "{size:?}: {findings:#?}");
                assert!(!found[0].detail.contains("No letter"), "{:?}", found[0]);
                assert!(found[0].detail.contains(size.name()), "{:?}", found[0]);
                assert!(found[0].advice.starts_with("Choose the size"));
            }
            // Those of a macro pad say nothing about the size
            let findings = sweep_and_go_on(F::Compact60, &[183, 184]);
            assert!(issues(&findings)[0].detail.contains("No letter"));
        }

        #[test]
        fn one_media_key_does_not_stand_for_the_function_row() {
            let keys = without(&keys_of(ANSI, F::Full), &FUNCTION_ROW);
            // A knob: volume, and a press for play or mute
            for knob in [&[114u16, 115, 164][..], &[114, 115, 113], &[]] {
                let findings = sweep_and_go_on(F::Full, &[&keys[..], knob].concat());
                let found = naming(&findings, 59);
                assert_eq!(found.severity, Severity::Warning, "{knob:?}");
                assert!(found.advice.contains("Fn Lock"), "{found:?}");
            }
            let findings = sweep_and_go_on(F::Full, &[&keys[..], &MEDIA_ROW].concat());
            assert!(issues(&findings).is_empty(), "{findings:#?}");
        }

        #[test]
        fn a_key_that_the_desktop_keeps_does_not_hold_the_sweep_up() {
            for size in [F::Tkl, F::Full] {
                let mut t = AutoTest::new(InputSource::TerminalWithRelease);
                let legend = Legend::for_xkb("us").unwrap();
                t.set_terminal_keys(&TerminalKeys::new(TerminalKind::Kitty, &[legend]));
                t.set_size(size);
                t.set_key_plan(key_plan(ANSI, true, size));
                let mut at = Instant::now();
                t.start_at(at);
                at += IDLE_DURATION;
                t.tick_at(at);
                for k in without(&keys_of(ANSI, size), &[99]) {
                    at += Duration::from_millis(300);
                    t.process_event(&evt(k, KeyEventType::Press, at, 0));
                }
                assert_eq!(t.current_step(), Some(StepKind::Sweep), "{size:?}");
                t.tick_at(at + SWEEP_SETTLE);
                let outcome = t.outcome_of(StepKind::Sweep);
                assert_eq!(outcome, Some(StepOutcome::Passed), "{size:?}");
                let parts = ctx_parts();
                let findings = t.analyze(&ctx!(parts));
                assert!(issues(&findings).is_empty(), "{findings:#?}");
            }
        }
    }

    /// What the keys of a keyboard type without and with Shift, in the order
    /// of [`Legend::typing_keys`]; a space for a key that types nothing.
    type Board = Vec<(KeyCode, char, char)>;

    fn board(plain: &str, shifted: &str) -> Board {
        assert_eq!((plain.chars().count(), shifted.chars().count()), (50, 50));
        Legend::typing_keys()
            .zip(plain.chars().zip(shifted.chars()))
            .map(|(key, (plain, shifted))| (key, plain, shifted))
            .collect()
    }

    /// The keyboard a legend is for, its accent keys typing nothing.
    fn board_of(id: &str) -> Board {
        let legend = Legend::for_xkb(id).unwrap();
        let mut board = Board::new();
        for key in Legend::typing_keys() {
            let (plain, shifted) = legend.chars(key).unwrap();
            let accent = matches!(plain, '´' | '¨' | '^') && id != "jp";
            // (Japanese keyboards have no key next to the left Shift)
            let live = !accent && plain != '半' && !(id == "jp" && key.0 == 86);
            // Both of these type the same there
            let plain = if id == "jp" && plain == '¥' {
                '\\'
            } else {
                plain
            };
            board.push((key, if live { plain } else { ' ' }, shifted));
        }
        board
    }

    /// [`board_of`] on a terminal of `kind`. The US layouts of Windows have
    /// another backslash where those of other systems have a `<`.
    fn board_on(kind: TerminalKind, id: &str) -> Board {
        let mut board = board_of(id);
        for (key, plain, shifted) in &mut board {
            if kind == TerminalKind::Console && id.starts_with("us") && key.0 == 86 {
                (*plain, *shifted) = ('\\', '|');
            }
        }
        board
    }

    /// The presses of one sweep: what every key types, but for those in
    /// `dead`. With `caps`, Caps Lock is among them, where it is.
    fn press_all(board: &Board, dead: &[u16], caps: bool) -> String {
        let mut typed = String::new();
        let mut caps_lock = false;
        for (key, plain, shifted) in board {
            caps_lock |= caps && key.0 == 30;
            if *plain == ' ' || dead.contains(&key.0) {
                continue;
            }
            let letter = plain.is_alphabetic() && shifted.is_uppercase();
            typed.push(if caps_lock && letter {
                *shifted
            } else {
                *plain
            });
        }
        typed
    }

    /// The layouts the system is set to, and what else is known about them.
    fn layouts(ids: &[&str], no_table: &[&str]) -> (Vec<&'static Legend>, LayoutTrust) {
        let legends = ids.iter().map(|id| Legend::for_xkb(id).unwrap()).collect();
        let trust = LayoutTrust {
            no_table: no_table.iter().map(|id| id.to_string()).collect(),
            ..LayoutTrust::default()
        };
        (legends, trust)
    }

    struct Swept {
        test: AutoTest,
        findings: Vec<Finding>,
        report: crate::report::KeyCoverage,
    }

    impl Swept {
        /// The typing keys that are said not to have registered, as a fault or
        /// not.
        fn missing(&self, fault: bool) -> Vec<u16> {
            let mut keys: Vec<u16> = self
                .findings
                .iter()
                .filter(|f| f.category == "Not registered" && f.is_issue() == fault)
                .flat_map(|f| f.keys.iter().copied())
                .filter(|k| Legend::typing_keys().any(|t| t == *k))
                .map(|k| k.0)
                .collect();
            keys.sort_unstable();
            keys
        }

        /// What to do about the keys that are no fault.
        fn advice(&self) -> &str {
            let mut findings = self.findings.iter();
            findings
                .find(|f| f.category == "Not registered" && !f.is_issue())
                .map_or("", |f| f.advice.as_str())
        }

        /// Typing keys the report has as registered.
        fn registered(&self) -> usize {
            let keys = self.report.sections.iter().flat_map(|s| &s.registered);
            keys.filter(|k| Legend::typing_keys().any(|t| t.0 == k.code))
                .count()
        }
    }

    /// Run the sweep through a terminal of `kind` as the program does it,
    /// whichever this system has.
    fn sweep_through_terminal(
        kind: TerminalKind,
        (legends, trust): (Vec<&'static Legend>, LayoutTrust),
        input: &InputPath,
        typed: &str,
    ) -> Swept {
        use crossterm::event::{KeyCode as Ct, KeyEvent as CtEvent, KeyModifiers};
        let (tx, rx) = std::sync::mpsc::channel();
        let mut listener = crate::keyboard::KeyboardListener::new(tx);
        listener.set_terminal_kind(kind);
        listener.set_layouts(&legends, trust);
        let source = match kind {
            TerminalKind::PressOnly => InputSource::TerminalPressOnly,
            TerminalKind::Kitty | TerminalKind::Console => InputSource::TerminalWithRelease,
        };
        let mut t = AutoTest::new(source);
        let layout = if legends.iter().any(|l| l.id() == "jp") {
            KeyboardLayout::Jis
        } else {
            KeyboardLayout::Iso
        };
        t.set_key_plan(key_plan(layout, true, FormFactor::Full));
        t.set_terminal_keys(listener.terminal_keys());
        t.start();
        t.tick_at(Instant::now() + IDLE_DURATION);
        t.step_started = Some(Instant::now());
        let mut parts = ctx_parts();
        for c in typed.chars() {
            let shift = c.is_uppercase() && kind == TerminalKind::PressOnly;
            let modifiers = if shift {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            listener.send_event(&CtEvent::new(Ct::Char(c), modifiers));
            while let Ok(event) = rx.try_recv() {
                t.process_event(&event);
                parts.8.process_event(&event);
            }
            t.set_terminal_keys(listener.terminal_keys());
        }
        // Enter, the arrows and so on work
        let expected = t.expected_keys().to_vec();
        let named = |k: &KeyCode| Legend::typing_keys().all(|typing| typing != *k);
        t.seen_keys.extend(expected.into_iter().filter(named));
        t.finish_step(StepKind::Sweep, StepOutcome::TimedOut, Instant::now());
        let findings = t.analyze(&AnalysisContext {
            input,
            ..ctx!(parts)
        });
        Swept {
            report: crate::report::KeyCoverage::new(
                &t,
                &parts.8,
                &InputPath::default(),
                &findings,
                None,
            ),
            test: t,
            findings,
        }
    }

    const TERMINALS: [TerminalKind; 3] = [
        TerminalKind::PressOnly,
        TerminalKind::Kitty,
        TerminalKind::Console,
    ];

    #[test]
    fn a_layout_variant_without_a_table_accuses_no_key() {
        let ergol = board(
            "`1234567890/=qcopwjmd y[]asenflrtiu'\\zx-vb.hg,k<  ",
            "~€«»$%^&*#@_+QCOPWJMD!Y{}ASENFLRTIU\"|ZX?VB:HG;K>  ",
        );
        let polytonic = board(
            "`1234567890-=;ςερτυθιοπ  ασδφγηξκλ  \\ζχψωβνμ,./«  ",
            "~!@#$%^&*()_+:ΣΕΡΤΥΘΙΟΠ  ΑΣΔΦΓΗΞΚΛ  |ΖΧΨΩΒΝΜ<>?»  ",
        );
        for (system, board) in [
            (layouts(&["fr"], &["fr:ergol"]), &ergol),
            (layouts(&["us", "fr"], &["fr:ergol"]), &ergol),
            (layouts(&["us"], &["gr:polytonic"]), &polytonic),
        ] {
            for kind in TERMINALS {
                for caps in [false, true] {
                    let typed = press_all(board, &[], caps && kind != TerminalKind::Kitty);
                    let run =
                        sweep_through_terminal(kind, system.clone(), &InputPath::default(), &typed);
                    assert_eq!(run.missing(true), [0_u16; 0], "{:?} {kind:?}", system.1);
                    // Choosing the layout it is a variant of would be wrong
                    // again
                    let advice = run.test.layout_advice().unwrap_or_default();
                    let all = format!("{}{advice}", run.advice());
                    assert!(!all.contains("--legends"), "{all}");
                    assert!(!all.contains("choose your layout"), "{all}");
                    assert!(all.contains("switch the system to a US layout"), "{all}");
                }
            }
        }
        // It is said which layout it is
        let system = layouts(&["fr"], &["fr:ergol"]);
        let typed = press_all(&ergol, &[], false);
        let run =
            sweep_through_terminal(TerminalKind::Kitty, system, &InputPath::default(), &typed);
        let advice = run.test.layout_advice().unwrap();
        assert!(advice.contains("fr:ergol"), "{advice}");
        // A letter that did not arrive is on another key than on the base
        // layout, so no key can be named as the dead one
        for dead in [17, 30, 33, 50] {
            let system = layouts(&["fr"], &["fr:ergol"]);
            let typed = press_all(&ergol, &[dead], false);
            let run =
                sweep_through_terminal(TerminalKind::Kitty, system, &InputPath::default(), &typed);
            assert_eq!(run.missing(true), [0_u16; 0], "{dead}");
            assert!(!run.missing(false).is_empty(), "{dead}");
            let advice = run.advice();
            assert!(
                advice.contains("may be other keys than their names say"),
                "{advice}"
            );
        }
    }

    #[test]
    fn an_accent_key_among_the_letters_is_not_missed() {
        // Where Dvorak has the apostrophe, its international variant has an
        // accent, which types nothing by itself
        for kind in TERMINALS {
            let board = board(
                "`1234567890[] ,.pyfgcrl/=aoeuidhtns-\\;qjkxbmwvz\\  ",
                "~!@#$%^&*(){} <>PYFGCRL?+AOEUIDHTNS_|:QJKXBMWVZ|  ",
            );
            let typed = press_all(&board, &[], false);
            let system = layouts(&["us:dvorak-intl"], &[]);
            let run = sweep_through_terminal(kind, system, &InputPath::default(), &typed);
            assert_eq!(run.missing(true), [0_u16; 0], "{kind:?}");
        }
    }

    #[test]
    fn a_dead_key_is_named_on_layout_variants_with_a_table() {
        for (system, typed_on, dead) in [
            (["us", "bg:phonetic"], "bg:phonetic", 16),
            (["us", "bg:bas_phonetic"], "bg:bas_phonetic", 43),
            (["us", "ru:phonetic"], "ru:phonetic", 27),
            (["us", "ru:phonetic"], "us", 13),
            (["us:dvp", "us:dvp"], "us:dvp", 16),
            (["us", "de:neo"], "de:neo", 39),
            (["de", "us:intl"], "us", 27),
        ] {
            for kind in TERMINALS {
                let sweep = |dead: &[u16]| {
                    let typed = press_all(&board_on(kind, typed_on), dead, false);
                    let system = layouts(&system, &[]);
                    sweep_through_terminal(kind, system, &InputPath::default(), &typed)
                };
                let what = format!("{system:?} {kind:?}");
                assert_eq!(sweep(&[]).missing(true), [0_u16; 0], "{what}");
                assert_eq!(sweep(&[dead]).missing(true), [dead], "{what}");
            }
        }
    }

    #[test]
    fn the_two_greek_keys_with_a_capital_sigma_are_told_apart() {
        let system = || layouts(&["us", "gr"], &[]);
        let greek = board_of("gr");
        let kind = TerminalKind::PressOnly;
        let sweep =
            |typed: &str| sweep_through_terminal(kind, system(), &InputPath::default(), typed);
        // Caps Lock comes before the home row
        let run = sweep(&press_all(&greek, &[], true));
        assert!(run.missing(true).is_empty(), "{:?}", run.missing(true));
        assert!(!run.missing(false).contains(&31) && !run.missing(false).contains(&17));
        assert_eq!(sweep(&press_all(&greek, &[31], true)).missing(true), [31]);
        // With W dead S types a capital sigma, which may have been W's
        let run = sweep(&press_all(&greek, &[17], true));
        assert!(run.missing(true).is_empty() && run.missing(false).contains(&17));
        assert!(run.advice().contains("Caps Lock off"), "{}", run.advice());
        assert_eq!(sweep(&press_all(&greek, &[17], false)).missing(true), [17]);
        // Caps Lock on from the start: both type the capital
        let all: String = greek.iter().map(|(_, plain, _)| *plain).collect();
        let run = sweep(&all.replace(' ', "").to_uppercase());
        assert!(run.missing(true).is_empty(), "{:?}", run.missing(true));
        assert!(run.missing(false).contains(&17));
    }

    #[test]
    fn switching_the_layout_in_the_sweep_takes_no_key_back() {
        for (other, legends) in [("ru", ["us", "ru"]), ("bg", ["us", "bg"])] {
            for kind in TERMINALS {
                // The top rows in English, the others in the second layout
                let sweep = |dead: &[u16]| {
                    let english = press_all(&board_on(kind, "us"), dead, false);
                    let english: String = english.chars().take(25).collect();
                    let rest: Board = board_on(kind, other).split_off(25);
                    let typed = english + &press_all(&rest, dead, false);
                    let system = layouts(&legends, &[]);
                    sweep_through_terminal(kind, system, &InputPath::default(), &typed)
                };
                let run = sweep(&[]);
                assert!(run.missing(true).is_empty(), "{:?}", run.missing(true));
                let main = &run.test.coverage()[0];
                let typing = |k: &&KeyCode| Legend::typing_keys().any(|t| t == **k);
                let missing: Vec<&KeyCode> = main.required.iter().filter(typing).collect();
                assert!(missing.is_empty(), "{other} {kind:?} {missing:?}");
                // The view and the report agree
                let verified = Legend::typing_keys()
                    .filter(|k| run.test.verified_keys().contains(k))
                    .count();
                assert_eq!(run.registered(), verified);
                // A key that is dead in the first part is not forgotten
                let run = sweep(&[17, 38]);
                assert_eq!(run.missing(true), [17, 38], "{other} {kind:?}");
            }
        }
    }

    #[test]
    fn a_wrong_guess_vouches_for_no_key() {
        // The two keys of a Norwegian keyboard that type `|` and `\` stand for
        // the US backslash key until an å shows which layout it is
        for kind in TERMINALS {
            let sweep = |dead: &[u16]| {
                let typed = press_all(&board_on(kind, "no"), dead, false);
                let system = layouts(&["us", "no"], &[]);
                sweep_through_terminal(kind, system, &InputPath::default(), &typed)
            };
            assert!(sweep(&[]).missing(true).is_empty());
            let run = sweep(&[43]);
            assert_eq!(run.missing(true), [43], "{kind:?}");
            let missing: Vec<u16> = run.report.sections[0]
                .missing
                .iter()
                .map(|k| k.code)
                .collect();
            assert!(missing.contains(&43), "{missing:?}");
        }
    }

    #[test]
    fn keys_traced_on_a_layout_that_does_not_fit_are_not_registered() {
        let remote = InputPath {
            remote: true,
            ..InputPath::default()
        };
        for kind in TERMINALS {
            for typed_on in ["de", "fr"] {
                let (legends, mut trust) = layouts(&["us"], &[]);
                trust.guessed = true;
                let typed = press_all(&board_on(kind, typed_on), &[], false);
                let run = sweep_through_terminal(kind, (legends, trust), &remote, &typed);
                // What a finding calls not checkable is not registered
                let not_checked = run
                    .findings
                    .iter()
                    .filter(|f| f.category == "Not checked")
                    .flat_map(|f| &f.keys);
                let not_checked: Vec<u16> = not_checked.map(|k| k.0).collect();
                assert!(not_checked.contains(&12), "{not_checked:?}");
                let registered = run.report.sections.iter().flat_map(|s| &s.registered);
                let both: Vec<&str> = registered
                    .filter(|k| not_checked.contains(&k.code))
                    .map(|k| k.name.as_str())
                    .collect();
                assert!(both.is_empty(), "{typed_on}, {kind:?}: {both:?}");
            }
        }
    }

    #[test]
    fn over_ssh_the_layout_of_the_server_proves_no_key_dead() {
        let remote = InputPath {
            remote: true,
            ..InputPath::default()
        };
        for kind in TERMINALS {
            let sweep = |system: &str, chosen: bool, typed_on: &str, dead: &[u16]| {
                let (legends, mut trust) = layouts(&[system], &[]);
                trust.guessed = !chosen;
                trust.chosen = chosen;
                let typed = press_all(&board_on(kind, typed_on), dead, false);
                sweep_through_terminal(kind, (legends, trust), &remote, &typed)
            };
            // A Japanese keyboard types nothing that a US one could not
            let run = sweep("us", false, "jp", &[]);
            assert!(run.missing(true).is_empty(), "{:?}", run.missing(true));
            assert_eq!(sweep("us", false, "jp", &[18]).missing(true), [18]);
            // A matching layout: the letters are certain, and it is said how
            // to have the rest judged
            let run = sweep("de", false, "de", &[18, 53]);
            assert_eq!(run.missing(true), [18]);
            assert!(run.missing(false).contains(&53));
            assert!(run.advice().contains("connected to"), "{}", run.advice());
            assert!(run.advice().contains("--legends"), "{}", run.advice());
            assert_eq!(sweep("de", true, "de", &[18, 53]).missing(true), [18, 53]);
        }
    }

    #[test]
    fn what_fits_two_of_the_layouts_set_is_judged_on_neither() {
        let kind = TerminalKind::PressOnly;
        let sweep = |system: &[&str], typed_on: &str, dead: &[u16]| {
            let typed = press_all(&board_of(typed_on), dead, false);
            let system = layouts(system, &[]);
            sweep_through_terminal(kind, system, &InputPath::default(), &typed)
        };
        // The key right of the minus types `^` on a Japanese keyboard
        let run = sweep(&["us", "jp"], "jp", &[]);
        assert!(run.missing(true).is_empty(), "{:?}", run.missing(true));
        assert!(run.missing(false).contains(&13));
        assert!(
            run.advice().contains("fits another layout"),
            "{}",
            run.advice()
        );
        // On a US one these are dead whatever else is set up
        for dead in [13, 26, 27, 43, 53, 18] {
            assert_eq!(sweep(&["us", "jp"], "us", &[dead]).missing(true), [dead]);
        }
        assert_eq!(sweep(&["us", "jp"], "jp", &[13]).missing(true), [13]);
        // The terminals that name the key tell the two apart
        let typed = press_all(&board_of("jp"), &[13], false);
        let run = sweep_through_terminal(
            TerminalKind::Kitty,
            layouts(&["us", "jp"], &[]),
            &InputPath::default(),
            &typed,
        );
        assert_eq!(run.test.terminal_keys().legend().id(), "jp");
        assert_eq!(run.missing(true), [13]);
    }

    #[test]
    fn a_key_missing_on_two_layouts_with_the_same_characters_is_named_on_both() {
        // A dead S: O on Dvorak. Nothing typed says which of the two it is
        for kind in TERMINALS {
            let typed = press_all(&board_on(kind, "us:dvorak"), &[31], false);
            let sweep = |system: &[&str], chosen: bool| {
                let (legends, mut trust) = layouts(system, &[]);
                trust.chosen = chosen;
                let input = InputPath::default();
                sweep_through_terminal(kind, (legends, trust), &input, &typed)
            };
            let advice = |run: &Swept| {
                let mut issues = run.findings.iter().filter(|f| f.is_issue());
                issues.next().unwrap().advice.clone()
            };
            let run = sweep(&["us", "us:dvorak"], false);
            assert_eq!(run.missing(true), [24]);
            let told = advice(&run);
            assert!(
                told.contains("on the Dvorak layout")
                    && told.contains("S did not register, not O."),
                "{told}"
            );
            // Unless the user said so
            let run = sweep(&["us:dvorak", "us"], true);
            assert_eq!(run.missing(true), [31]);
            assert!(!advice(&run).contains("layout, which fits"));
        }
        // Nor does the key next to the left Shift: the Colemak of the
        // Philippines has another character there. With releases, `<` without
        // Shift is known to be from that key
        let kind = TerminalKind::Kitty;
        let colemak = board(
            "`1234567890-=qwfpgjluy;[]arstdhneio'\\zxcvbkm,./<  ",
            "~!@#$%^&*()_+QWFPGJLUY:{}ARSTDHNEIO\"|ZXCVBKM<>?>  ",
        );
        let typed = press_all(&colemak, &[18], false);
        let system = layouts(&["us", "us:colemak"], &[]);
        let run = sweep_through_terminal(kind, system, &InputPath::default(), &typed);
        assert_eq!(run.missing(true), [33]);
        let mut issues = run.findings.iter().filter(|f| f.is_issue());
        let told = &issues.next().unwrap().advice;
        assert!(told.contains("E did not register, not F."), "{told}");
    }

    #[test]
    fn a_turkish_keyboard_on_a_us_system_has_no_dead_letter() {
        let kind = TerminalKind::PressOnly;
        let sweep = |typed_on: &str, dead: &[u16]| {
            let typed = press_all(&board_of(typed_on), dead, true);
            sweep_through_terminal(kind, layouts(&["us"], &[]), &InputPath::default(), &typed)
        };
        let run = sweep("tr", &[]);
        assert!(run.missing(true).is_empty(), "{:?}", run.missing(true));
        assert_eq!(sweep("tr", &[23]).missing(true), [23]);
        // Other keyboards with letters of their own have the same letters
        assert!(sweep("de", &[]).missing(true).is_empty());
        assert_eq!(sweep("de", &[18]).missing(true), [18]);
    }

    #[test]
    fn the_two_backslash_keys_of_a_japanese_keyboard_are_not_checked() {
        for kind in TERMINALS {
            for dead in [&[][..], &[89], &[124], &[89, 124]] {
                let typed = press_all(&board_on(kind, "jp"), dead, false);
                let system = layouts(&["jp"], &[]);
                let run = sweep_through_terminal(kind, system, &InputPath::default(), &typed);
                assert!(run.missing(true).is_empty() && !run.missing(false).contains(&89));
                let find = |category| run.findings.iter().find(|f| f.category == category);
                let not_checked = &find("Not checked").unwrap().keys;
                assert!(not_checked.contains(&KeyCode(89)) && not_checked.contains(&KeyCode(124)));
                let registered = run.report.sections.iter().flat_map(|s| &s.registered);
                assert!(!registered.clone().any(|k| matches!(k.code, 89 | 124)));
                assert!(find("Other keys").is_none());
                // They are traced, though
                assert!(run.test.untraced_row().is_none());
            }
        }
        // The backslash of other keyboards is one key
        let run = sweep_through_terminal(
            TerminalKind::PressOnly,
            layouts(&["br"], &[]),
            &InputPath::default(),
            &press_all(&board_of("br"), &[], false),
        );
        let backslash = Legend::for_xkb("br")
            .unwrap()
            .key_for_char('\\', None)
            .unwrap();
        assert!(run.test.verified_keys().contains(&backslash));
    }

    #[test]
    fn a_character_changed_by_an_accent_key_is_to_be_typed_again() {
        // `^`, then `1`
        let typed = DE_KEYS.replacen('1', "¹", 1);
        let run = sweep_through_terminal(
            TerminalKind::PressOnly,
            layouts(&["de"], &[]),
            &InputPath::default(),
            &typed,
        );
        let advice = run.test.untraced_finding().unwrap().advice;
        let again = advice.find("right after an accent key").unwrap();
        assert!(
            advice[again..].contains("press that key again by itself"),
            "{advice}"
        );
        assert!(
            again < advice.find("If that does not help").unwrap(),
            "{advice}"
        );
        // A key that got lost that way is no dead one
        let run = sweep_through_terminal(
            TerminalKind::PressOnly,
            layouts(&["de"], &[]),
            &InputPath::default(),
            &DE_KEYS.replacen('q', "", 1),
        );
        let dead = run.findings.iter().find(|f| f.is_issue()).unwrap();
        assert!(
            dead.advice.contains("right after an accent key"),
            "{}",
            dead.advice
        );
        // US keyboards have none
        let us = press_all(&board_of("us"), &[16], false);
        let system = layouts(&["us"], &[]);
        let run =
            sweep_through_terminal(TerminalKind::PressOnly, system, &InputPath::default(), &us);
        let dead = run.findings.iter().find(|f| f.is_issue()).unwrap();
        assert!(!dead.advice.contains("accent"), "{}", dead.advice);
    }

    #[test]
    fn a_sweep_with_nothing_to_check_was_not_possible() {
        let mut t = AutoTest::new(InputSource::TerminalPressOnly);
        let numpad = |t: &mut AutoTest| {
            t.set_key_plan(key_plan(KeyboardLayout::Ansi, false, FormFactor::Numpad));
        };
        numpad(&mut t);
        let t0 = Instant::now();
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION);
        assert_eq!(t.current_step(), Some(StepKind::Sweep));
        t.tick_at(t0 + IDLE_DURATION);
        assert_eq!(
            t.outcome_of(StepKind::Sweep),
            Some(StepOutcome::Unsupported)
        );
        assert_eq!(t.current_step(), Some(StepKind::RapidTap));
        t.skip_step_at(t0 + Duration::from_secs(6));
        let parts = ctx_parts();
        let findings = t.analyze(&ctx!(parts));
        assert!(!findings.iter().any(Finding::is_issue), "{findings:?}");
        let has = |text: &str| {
            findings
                .iter()
                .any(|f| f.title.contains(text) || f.detail.contains(text))
        };
        assert!(has("no key was checked in the sweep"), "{findings:?}");
        assert!(has("cannot be checked via"), "{findings:?}");
        assert!(!has("Registered: ."), "{findings:?}");
        // The numpad has keys of its own here
        let mut t = AutoTest::new(InputSource::TerminalWithRelease);
        t.set_terminal_keys(&TerminalKeys::new(TerminalKind::Kitty, &[Legend::us()]));
        numpad(&mut t);
        t.start_at(t0);
        t.tick_at(t0 + IDLE_DURATION);
        t.tick_at(t0 + IDLE_DURATION);
        assert_eq!(t.current_step(), Some(StepKind::Sweep));
    }

    #[test]
    fn an_iso_key_that_registered_is_not_called_unchecked() {
        let told = |keys: &[u16]| {
            let mut t = AutoTest::new(InputSource::Evdev);
            t.set_key_plan(key_plan(KeyboardLayout::Ansi, false, FormFactor::Auto));
            t.set_guessed_layout(Some(KeyboardLayout::Ansi));
            let t0 = Instant::now();
            t.start_at(t0);
            t.tick_at(t0 + IDLE_DURATION);
            let mut at = t0 + IDLE_DURATION;
            for key in keys {
                at += Duration::from_millis(100);
                t.process_event(&evt(*key, KeyEventType::Press, at, 0));
            }
            t.tick_at(at + StepKind::Sweep.timeout());
            let parts = ctx_parts();
            let findings = t.analyze(&ctx!(parts));
            findings
                .iter()
                .any(|f| f.title.starts_with("The key between left Shift"))
        };
        assert!(told(&[30, 31, 32]));
        assert!(!told(&[30, 31, 32, 86]));
    }
    #[test]
    fn what_to_do_about_an_unknown_layout_works() {
        // The list of layouts is read at the start, and the one that is not
        // known stays on it: the user has to say that it is US now
        for kind in TERMINALS {
            let typed = press_all(&board_on(kind, "us"), &[18], false);
            let system = layouts(&["us", "fr"], &["fr:ergol"]);
            let run = sweep_through_terminal(kind, system, &InputPath::default(), &typed);
            assert_eq!(run.missing(true), [0_u16; 0]);
            assert!(run.missing(false).contains(&18));
            let advice = run.advice();
            let switch = advice.find("switch the system to a US layout").unwrap();
            let start = advice.find("start this program again").unwrap();
            let choose = advice.find("choose US in Settings (Key Labels)").unwrap();
            assert!(switch < start && start < choose, "{advice}");
            let (legends, _) = layouts(&["us", "us", "fr"], &[]);
            let chosen = LayoutTrust {
                chosen: true,
                ..LayoutTrust::default()
            };
            let run =
                sweep_through_terminal(kind, (legends, chosen), &InputPath::default(), &typed);
            assert_eq!(run.missing(true), [18]);
        }
        // Of another script the letters show when it was switched
        let typed = press_all(&board_of("us"), &[18], false);
        let system = layouts(&["us"], &["gr:polytonic"]);
        let run = sweep_through_terminal(
            TerminalKind::PressOnly,
            system,
            &InputPath::default(),
            &format!("{typed}ἀ"),
        );
        let advice = run.test.layout_advice().unwrap();
        assert!(!advice.contains("again"), "{advice}");
    }

    #[test]
    fn a_layout_that_was_moved_to_a_table_of_its_own_names_a_dead_key() {
        for (id, dead) in [
            ("nl", 18),
            ("hr", 3),
            ("ro:std", 39),
            ("hu:qwerty", 21),
            ("fr:latin9", 30),
            ("br:nodeadkeys", 53),
            ("de:qwerty", 44),
            ("us:dvorak-l", 19),
        ] {
            for kind in TERMINALS {
                let sweep = |dead: &[u16]| {
                    let mut board = board_on(kind, id);
                    // Accent keys, and one that not every keyboard has
                    for (key, plain, _) in &mut board {
                        let accent = matches!(*plain, '~' | '°') || (key.0 != 41 && *plain == '`');
                        if accent || key.0 == 86 {
                            *plain = ' ';
                        }
                    }
                    let typed = press_all(&board, dead, false);
                    let system = layouts(&[id], &[]);
                    sweep_through_terminal(kind, system, &InputPath::default(), &typed)
                };
                assert_eq!(sweep(&[]).missing(true), [0_u16; 0], "{id} {kind:?}");
                assert_eq!(sweep(&[dead]).missing(true), [dead], "{id} {kind:?}");
            }
        }
    }

    #[test]
    fn a_british_keyboard_without_the_iso_key_has_no_dead_backslash() {
        // All it types is on a US keyboard too, but for the backslash, which
        // the key next to the left Shift types
        let kind = TerminalKind::PressOnly;
        let sweep = |legends: &[&str], typed_on: &str, dead: &[u16]| {
            let mut dead = dead.to_vec();
            dead.push(86);
            let typed = press_all(&board_of(typed_on), &dead, false);
            let system = layouts(legends, &[]);
            sweep_through_terminal(kind, system, &InputPath::default(), &typed)
        };
        for legends in [["us", "gb"], ["gb", "us"]] {
            let run = sweep(&legends, "gb", &[]);
            assert_eq!(run.missing(true), [0_u16; 0], "{legends:?}");
            let run = sweep(&legends, "gb", &[39]);
            assert_eq!(run.missing(true), [39], "{legends:?}");
        }
        // On a US keyboard alone it is dead
        assert_eq!(sweep(&["us"], "us", &[43]).missing(true), [43]);
        // All that a Swiss one types is on a German one, and what does not
        // come is an accent key there
        for legends in [["us", "de", "ch"], ["de", "us", "ch"]] {
            let run = sweep(&legends, "ch", &[]);
            assert_eq!(run.missing(true), [0_u16; 0], "{legends:?}");
        }
    }

    #[test]
    fn a_croatian_keyboard_is_not_taken_for_a_us_one() {
        // The key left of the 1 comes last, and types what it does on a US one
        let typed = press_all(&board_of("hr"), &[86], false);
        let typed: String = typed.chars().skip(1).chain(['`']).collect();
        for kind in TERMINALS {
            for legends in [&["us", "hr"][..], &["hr", "us"], &["hr"]] {
                let system = layouts(legends, &[]);
                let run = sweep_through_terminal(kind, system, &InputPath::default(), &typed);
                assert_eq!(run.missing(true), [0_u16; 0], "{legends:?} {kind:?}");
                assert!(run.test.untraced_row().is_none(), "{legends:?} {kind:?}");
            }
        }
    }

    #[test]
    fn a_main_block_that_types_another_layout_is_not_spilt_on() {
        // Few of these letters can be traced, but all of the keys work
        let typed = "ქწერტყუიოპასდფგჰჯკლზხცვბნმ1a";
        for kind in TERMINALS {
            let sweep = |typed: &str| {
                let system = layouts(&["us"], &["in:tamilnet_TAB"]);
                sweep_through_terminal(kind, system, &InputPath::default(), typed)
            };
            let run = sweep(typed);
            assert_eq!(run.missing(true), [0_u16; 0], "{kind:?}");
            let spill = |run: &Swept| run.findings.iter().any(|f| f.advice.contains("spill"));
            assert!(!spill(&run), "{kind:?}");
            // The same few and nothing else
            assert!(spill(&sweep("1a")), "{kind:?}");
        }
    }

    #[test]
    fn caps_lock_may_silence_the_micro_sign() {
        let kind = TerminalKind::PressOnly;
        let sweep = |dead: &[u16], caps: bool| {
            let typed = press_all(&board_of("be"), dead, caps);
            let system = layouts(&["be"], &[]);
            sweep_through_terminal(kind, system, &InputPath::default(), &typed)
        };
        let run = sweep(&[43], true);
        assert_eq!(run.missing(true), [0_u16; 0]);
        assert!(run.missing(false).contains(&43));
        assert!(run.advice().contains("Caps Lock off"), "{}", run.advice());
        assert_eq!(sweep(&[43], false).missing(true), [43]);
        assert_eq!(sweep(&[32], true).missing(true), [32]);
        // Where it types the capital, that is on the layout
        let typed = press_all(&board_of("be"), &[32], true).replace('µ', "\u{39c}");
        let system = layouts(&["be"], &[]);
        let run = sweep_through_terminal(kind, system, &InputPath::default(), &typed);
        assert!(run.test.untraced_row().is_none());
        assert_eq!(run.missing(true), [32]);
    }

    #[test]
    fn the_i_of_a_turkish_server_accuses_no_other_keyboard() {
        let kind = TerminalKind::PressOnly;
        let remote = InputPath {
            remote: true,
            ..InputPath::default()
        };
        let sweep = |typed_on: &str, dead: &[u16]| {
            let (legends, mut trust) = layouts(&["tr"], &[]);
            trust.guessed = true;
            let typed = press_all(&board_of(typed_on), dead, false);
            sweep_through_terminal(kind, (legends, trust), &remote, &typed)
        };
        for typed_on in ["us", "gb", "tr"] {
            assert_eq!(sweep(typed_on, &[]).missing(true), [0_u16; 0], "{typed_on}");
            assert_eq!(sweep(typed_on, &[23]).missing(true), [23], "{typed_on}");
        }
    }

    #[test]
    fn the_report_counts_no_key_the_findings_call_uncheckable() {
        for kind in TERMINALS {
            for typed_on in ["de", "fr"] {
                let (legends, mut trust) = layouts(&["us"], &[]);
                trust.guessed = true;
                let typed = press_all(&board_on(kind, typed_on), &[], false);
                let input = InputPath::default();
                let run = sweep_through_terminal(kind, (legends, trust), &input, &typed);
                let sections = run.report.sections.iter();
                let registered: usize = sections.map(|s| s.registered.len()).sum();
                assert_eq!(registered, run.test.checked_keys(), "{typed_on} {kind:?}");
            }
        }
    }

    #[test]
    fn a_layout_switched_back_to_us_in_the_sweep_is_noticed() {
        // Caps Lock switches it, after the top rows of a US keyboard. What is
        // still missing is pressed once more.
        for other in ["de", "fr", "it", "es", "se"] {
            let press = |on: &str, keys: &[u16]| -> String {
                let on = board_of(on).into_iter();
                let on = on.filter(|(key, _, _)| keys.contains(&key.0));
                on.map(|(_, plain, _)| plain)
                    .filter(|c| !"´^¨`~ ".contains(*c))
                    .collect()
            };
            let top: Vec<u16> = (2..=13).chain(16..=27).chain([43]).collect();
            let rest: Vec<u16> = (30..=40).chain(44..=53).collect();
            let typed = press(other, &top) + &press("us", &rest);
            let sweep = |typed: &str| {
                let system = layouts(&["us", other], &[]);
                let input = InputPath::default();
                sweep_through_terminal(TerminalKind::PressOnly, system, &input, typed)
            };
            let run = sweep(&typed);
            let again: Vec<u16> = (run.missing(true).into_iter())
                .chain(run.missing(false))
                .collect();
            let run = sweep(&(typed + &press("us", &again)));
            assert_eq!(run.missing(true), [0_u16; 0], "{other}");
        }
    }

    /// Healthy keyboards on which nobody switches the layout, though two are
    /// set.
    fn assert_layout_stays(on: &str, other: &str, typed: &str) {
        for ids in [[on, other], [other, on]] {
            let system = layouts(&ids, &[]);
            let kind = TerminalKind::PressOnly;
            let run = sweep_through_terminal(kind, system, &InputPath::default(), typed);
            assert_eq!(run.missing(true), [0_u16; 0], "{ids:?} {typed}");
            assert_eq!(run.test.terminal_keys().legend().id(), on, "{typed}");
        }
    }

    #[test]
    fn a_numpad_does_not_switch_the_layout() {
        // It types digits without Shift where the main block does not, and `+`
        // or `*`; on an ISO keyboard a US layout has a `<` without Shift
        for (on, other) in [
            ("fr", "us"),
            ("be", "us"),
            ("fr", "de"),
            ("us", "de"),
            ("us", "fr"),
            ("us", "es"),
        ] {
            let row = |keys: std::ops::RangeInclusive<u16>| {
                let mut row = board_of(on);
                row.retain(|(key, _, _)| keys.contains(&key.0));
                press_all(&row, &[], false)
            };
            let extra = press_all(&board_of(on), &[], false);
            let iso: String = extra.chars().filter(|c| *c == '<').collect();
            let rows = [row(2..=13), row(16..=27), row(30..=43), iso + &row(44..=53)];
            let pad = ["/*-", "789+", "456", "1230."];
            let across: Vec<String> = rows.iter().zip(pad).map(|(r, p)| r.clone() + p).collect();
            assert_layout_stays(on, other, &across.concat());
            assert_layout_stays(on, other, &(rows.concat() + &pad.concat()));
            assert_layout_stays(on, other, &(pad.concat() + &rows.concat()));
        }
    }

    #[test]
    fn trying_every_key_with_shift_does_not_switch_the_layout() {
        for on in ["de", "be", "cz", "fr", "ch"] {
            let keys = board_of(on).into_iter();
            let typed: String = keys
                .flat_map(|(_, plain, shifted)| [plain, shifted])
                .filter(|c| !" ´^¨`~°ˇ".contains(*c))
                .collect();
            assert_layout_stays(on, "us", &typed);
        }
    }
}
