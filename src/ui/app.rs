//! Main application state and logic

use crate::config::{
    config_path, Config, ConfigLoad, Theme, BOUNCE_WINDOW_MS_MAX, BOUNCE_WINDOW_MS_MIN,
    POLLING_DURATION_SECS_MAX, POLLING_DURATION_SECS_MIN, REFRESH_RATE_HZ_MAX, REFRESH_RATE_HZ_MIN,
    STUCK_THRESHOLD_MS_MAX, STUCK_THRESHOLD_MS_MIN, WARNING_DURATION_SECS_MAX,
    WARNING_DURATION_SECS_MIN,
};
use crate::keyboard::layout::KeyboardLayout;
use crate::keyboard::{
    key_name, key_plan, usual_layout, FormFactor, InputPath, KeyCode, KeyEvent, KeyEventType,
    KeySource, KeyboardId, KeyboardState, KeyboardUse, LayoutTrust, Legend, Link, NoRawInput,
    PressKind, SystemKeyboard, TerminalKeys,
};
use crate::report::{
    AutoTestInfo, DeviceEntry, FindingEntry, KeyCoverage, KeyboardInfo, ReportInput, SessionReport,
};
use crate::tests::{
    AnalysisContext, AutoTest, AutoTestState, EventTimingTest, Finding, HoldReleaseTest,
    InputSource, KeyboardTest, OemKeyTest, PollingRateTest, RolloverTest, ShortcutTest, StepKind,
    StickinessTest, TestResult, VirtualKeyboardTest,
};
use crate::ui::theme::ThemeColors;
use crate::ui::widgets::{Scroll, SettingsItem};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How often the live diagnostic findings are recomputed.
const FINDINGS_REFRESH_INTERVAL: Duration = Duration::from_millis(500);

/// Stuck-key threshold applied while the auto test asks the user to hold keys
/// (Hold and Rollover steps). Getting 6-10 keys down for the rollover step
/// takes a few seconds; 15 s leaves room for a slow attempt without flagging
/// it, while a key that really stays down is still caught once the step ends.
const HOLD_STEP_STUCK_THRESHOLD_MS: u64 = 15_000;

/// After the auto test ends (completed, or stopped), plain keys stay test
/// input until the user dismisses the result with Enter, and Enter only does
/// that once the keyboard has been quiet this long. The rapid-tap step ends
/// on a timer while the user is still tapping, and a run stopped by a
/// disconnect ends mid-sweep, maybe while the user pauses and then goes on
/// (a sweep includes Enter): keys would otherwise run the Auto view's
/// single-key commands (`r` resets the run, `q` quits, Space pauses).
pub const AFTER_RUN_GRACE: Duration = Duration::from_secs(2);

/// How to get the single-key commands back after a run, for the status line
/// and the Auto view.
const AFTER_RUN_HINT: &str = "keys stay test input; pause, then Enter for commands";

/// Keys that dismiss a finished auto test's result (Enter and keypad
/// Enter). Their presses are not typing that delays the dismissal: the
/// evdev copy of the Enter itself is read before the terminal delivers it,
/// and a user pressing Enter again must not have to wait longer.
const DISMISS_KEYS: [KeyCode; 2] = [KeyCode(28), KeyCode(96)];

/// Keyboard device nodes lost this close together are one unplug: one
/// keyboard usually has several event nodes (keys, media keys, an NKRO
/// interface) that all vanish when it is unplugged.
const DISCONNECT_MERGE_WINDOW: Duration = Duration::from_secs(2);

/// Keyboard disconnects seen since the tests were last reset.
#[derive(Debug, Default)]
struct DisconnectLog {
    /// Separate disconnects so far
    count: u32,
    /// When the last node disappeared (cleared when a keyboard comes back)
    last: Option<Instant>,
    /// Names of the devices that went away, without repeats
    devices: Vec<String>,
}

impl DisconnectLog {
    /// Record that the node of `device` disappeared at `now`.
    fn node_lost(&mut self, device: &str, now: Instant) {
        if self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) >= DISCONNECT_MERGE_WINDOW)
        {
            self.count += 1;
        }
        self.last = Some(now);
        if !self.devices.iter().any(|d| d == device) {
            self.devices.push(device.to_string());
        }
    }

    /// A keyboard came back: the next node lost is a new disconnect.
    fn node_found(&mut self) {
        self.last = None;
    }
}

/// Which keys were typed on which keyboard since the tests were last reset.
#[derive(Debug, Default)]
struct TypedKeys {
    /// When that was: earlier presses, read late, are not part of it
    since: Option<Instant>,
    keyboards: Vec<TypedOn>,
    /// The keyboard each key went down on last, which a reset does not
    /// forget: the key may still be down
    down_on: HashMap<KeyCode, KeyboardId>,
}

/// So many keys pressed on a second keyboard in the sweep make it a part of
/// the one under test (its other half, a numpad). Fewer may be the user
/// finding out whether anything still arrives.
const PART_OF_KEYBOARD: usize = 10;

/// The keys of the commands in a run: Ctrl with N, C, D or U.
const COMMAND_KEYS: [KeyCode; 6] = [
    KeyCode(29),
    KeyCode(97),
    KeyCode(49),
    KeyCode(46),
    KeyCode(32),
    KeyCode(22),
];

/// What was typed on one keyboard.
#[derive(Debug)]
struct TypedOn {
    id: KeyboardId,
    keys: HashSet<KeyCode>,
    /// The keys that were down from the start, which registered as well
    down: HashSet<KeyCode>,
    presses: u64,
    /// The keys pressed while the auto test ran
    run_keys: HashSet<KeyCode>,
    /// The keys pressed in the auto test's sweep, how many presses that were,
    /// and the latest
    sweep_keys: HashSet<KeyCode>,
    sweep_presses: u64,
    sweep_last: Option<(KeyCode, Instant)>,
    /// Presses of each key outside the sweep
    other_presses: HashMap<KeyCode, u32>,
    /// Presses since the auto test ended
    after_run: u64,
    /// When a key was last pressed, or first after the sweep
    last: Instant,
}

impl TypedOn {
    fn new(id: &KeyboardId, at: Instant) -> Self {
        Self {
            id: id.clone(),
            keys: HashSet::new(),
            down: HashSet::new(),
            presses: 0,
            run_keys: HashSet::new(),
            sweep_keys: HashSet::new(),
            sweep_presses: 0,
            sweep_last: None,
            other_presses: HashMap::new(),
            after_run: 0,
            last: at,
        }
    }

    /// Whether `key` registered on the keyboard.
    fn has(&self, key: &KeyCode) -> bool {
        self.keys.contains(key) || self.down.contains(key)
    }

    /// Whether the keyboard had a part in the run.
    fn in_run(&self) -> bool {
        Self::tested_with(&self.run_keys)
    }

    /// Whether `keys` are more than commands given on the keyboard (Ctrl+N
    /// where the N or the Ctrl of the one under test is dead): Ctrl and up to
    /// four letters, for skip, abort and scrolling.
    fn tested_with(keys: &HashSet<KeyCode>) -> bool {
        let ctrl = [KeyCode(29), KeyCode(97)];
        let commands = ctrl.iter().any(|k| keys.contains(k)) && keys.len() <= 5;
        !keys.is_empty() && !commands
    }
}

impl TypedKeys {
    /// What was typed on `keyboard`, from `at` on if that is the first.
    fn on(&mut self, keyboard: &KeyboardId, at: Instant) -> &mut TypedOn {
        let known = self.keyboards.iter().position(|k| k.id == *keyboard);
        let index = known.unwrap_or_else(|| {
            self.keyboards.push(TypedOn::new(keyboard, at));
            self.keyboards.len() - 1
        });
        &mut self.keyboards[index]
    }

    /// A key was pressed on a keyboard, while `run` was where it is now.
    fn add(&mut self, source: &KeySource, run: &AutoTest) {
        let (key, at) = (source.key, source.at);
        let typed = self.on(&source.keyboard, at);
        typed.keys.insert(key);
        typed.presses += 1;
        if run.is_running() {
            typed.run_keys.insert(key);
        }
        if run.sweeping_at(at) {
            typed.sweep_keys.insert(key);
            typed.sweep_presses += 1;
            typed.sweep_last = Some((key, at));
        } else if source.kind == PressKind::Pressed {
            *typed.other_presses.entry(key).or_insert(0) += 1;
        }
        if run.finished_at().is_some() {
            typed.after_run += 1;
        }
        if run.sweep_ended().is_none_or(|ended| typed.last <= ended) {
            typed.last = at.max(typed.last);
        }
    }

    /// Forget what was typed at `now`, but for the keys that are still
    /// `down`: a jammed key registered on its keyboard.
    fn restart(&mut self, down: &[KeyCode], now: Instant) {
        self.keyboards.clear();
        self.since = Some(now);
        for key in down {
            if let Some(keyboard) = self.down_on.get(key).cloned() {
                self.on(&keyboard, now).down.insert(*key);
            }
        }
    }

    /// The auto test's run was cleared, not what was typed.
    fn forget_run(&mut self) {
        for typed in &mut self.keyboards {
            typed.run_keys.clear();
            typed.sweep_keys.clear();
            typed.sweep_presses = 0;
            typed.sweep_last = None;
            typed.other_presses.clear();
            typed.after_run = 0;
        }
    }

    /// The keyboards that had a part in the sweep, the one most presses came
    /// from first.
    fn swept(&self) -> Vec<&TypedOn> {
        let having = |test: fn(&HashSet<KeyCode>) -> bool| -> Vec<&TypedOn> {
            let keyboards = self.keyboards.iter();
            keyboards.filter(|k| test(&k.sweep_keys)).collect()
        };
        let mut swept = having(TypedOn::tested_with);
        if swept.is_empty() {
            // A small pad may have Ctrl and a few letters, too
            swept = having(|keys| keys.iter().any(|k| !COMMAND_KEYS.contains(k)));
        }
        swept.sort_by_key(|k| std::cmp::Reverse(k.sweep_presses));
        // A few keys that the first one has as well are no part of the sweep:
        // they were brushed, or pressed to see whether anything arrives
        if let Some(main) = swept.first().copied() {
            swept.retain(|k| {
                k.id == main.id
                    || k.sweep_keys.len() >= PART_OF_KEYBOARD
                    || k.sweep_keys.iter().any(|key| !main.has(key))
            });
        }
        swept
    }

    /// Keys of the sweep that only arrived in commands, given on a keyboard
    /// with no part in it.
    fn command_keys(&self) -> HashSet<KeyCode> {
        // (With the sweep skipped, the ones the other steps were done on)
        let mut under_test = self.swept();
        if under_test.is_empty() {
            under_test = self.keyboards.iter().filter(|k| k.in_run()).collect();
        }
        if under_test.is_empty() {
            return HashSet::new();
        }
        self.keyboards
            .iter()
            .flat_map(|k| &k.sweep_keys)
            .filter(|key| !under_test.iter().any(|k| k.has(key)))
            .copied()
            .collect()
    }

    /// Whether most presses of the sweep came from a built-in keyboard.
    fn swept_built_in(&self) -> bool {
        let main = self.keyboards.iter().rev().max_by_key(|k| k.sweep_presses);
        main.is_some_and(|k| k.sweep_presses > 0 && k.id.link == Link::Internal)
    }

    /// Work out which keyboard is under test and what the others say.
    ///
    /// The halves of a keyboard and a separate numpad may be keyboards of
    /// their own, so every one that had a part in the sweep answers for its
    /// keys. What is typed later on any other (a laptop's, to give a command
    /// with a key that is dead on the one under test) changes no verdict.
    fn describe(&self, run: &AutoTest, path: &mut InputPath) {
        let swept = self.swept();
        let has_swept = |k: &TypedOn| swept.iter().any(|s| s.id == k.id);
        // (The first of several with as many. Without a sweep it is the one
        // the other steps were done on, if any were.)
        let all = || self.keyboards.iter().rev();
        let main = swept.first().copied();
        let main = main
            .or_else(|| {
                all()
                    .filter(|k| k.in_run())
                    .max_by_key(|k| k.presses - k.after_run)
            })
            .or_else(|| all().max_by_key(|k| k.presses));
        path.tested = main.map(|k| k.id.clone());
        let in_run = !swept.is_empty() || main.is_some_and(|k| k.in_run());
        let commanding =
            |k: &&TypedOn| in_run && !k.run_keys.is_empty() && !k.in_run() && !has_swept(k);
        path.commanding = self
            .keyboards
            .iter()
            .filter(commanding)
            .map(|k| k.id.clone())
            .collect();

        path.foreign.clear();
        path.foreign_presses.clear();
        path.elsewhere.clear();
        for typed in &self.keyboards {
            let commands = path.commanding.contains(&typed.id);
            if commands || (!swept.is_empty() && !has_swept(typed)) {
                let answered = |k: &KeyCode| {
                    swept.iter().any(|t| t.has(k))
                        || (swept.is_empty() && main.is_some_and(|main| main.has(k)))
                };
                let keys = typed.keys.union(&typed.down);
                path.foreign.extend(keys.filter(|k| !answered(k)));
                for (key, presses) in &typed.other_presses {
                    *path.foreign_presses.entry(*key).or_insert(0) += presses;
                }
            }
            let on_main = |k: &KeyCode| main.is_some_and(|main| main.has(k));
            if has_swept(typed) || run.state() == AutoTestState::Idle {
                path.elsewhere
                    .extend(typed.keys.iter().filter(|k| !on_main(k)));
                if has_swept(typed) {
                    path.elsewhere
                        .extend(typed.down.iter().filter(|k| !on_main(k)));
                }
            } else if swept.is_empty() && !path.commanding.contains(&typed.id) {
                path.elsewhere
                    .extend(typed.sweep_keys.iter().filter(|k| !on_main(k)));
            }
        }
        path.elsewhere.sort_unstable_by_key(|k| k.0);
        path.elsewhere.dedup();

        // Whether the keyboard under test is still there, with all its parts
        let parts: Vec<&TypedOn> = self
            .keyboards
            .iter()
            .filter(|k| {
                main.is_some_and(|main| main.id == k.id)
                    || (has_swept(k) && k.sweep_keys.len() >= PART_OF_KEYBOARD)
            })
            .collect();
        path.sweep_last_press = parts
            .iter()
            .filter_map(|k| k.sweep_last)
            .max_by_key(|(_, at)| *at);
        let heard = || parts.iter().map(|k| k.last);
        let after_sweep = heard().filter(|at| run.sweep_ended().is_some_and(|end| *at > end));
        path.last_press = after_sweep.min().or_else(|| heard().max());
        path.after_run = self
            .keyboards
            .iter()
            .filter(|k| k.after_run > 0)
            .map(|k| KeyboardUse {
                id: k.id.clone(),
                presses: k.after_run,
            })
            .collect();
    }
}

/// The command keystroke that asked for the latest reset (Ctrl+R, r, R):
/// its keys are not test input for the tests it cleared. Its press is read
/// before the command (Ctrl) or right after it (the evdev or terminal copy of
/// R), and its releases come later, so without this the NKRO view would read
/// "1 keys + 1 modifier(s)" and the Sticky view count two keys right after a
/// reset.
#[derive(Debug, Default)]
struct ResetChord {
    /// The keystroke's keys (see `App::reset_current_on_chord`)
    keys: Vec<KeyCode>,
    /// When the reset was made. A press of one of `keys` stamped before it
    /// is the keystroke's own (events carry the time the key went down).
    at: Option<Instant>,
    /// Keys of the keystroke the cleared tests have not seen go down: their
    /// releases are kept from them too
    hidden: Vec<KeyCode>,
    /// The tests that were cleared (indices into `App::all_tests_mut`)
    tests: Vec<usize>,
}

impl ResetChord {
    /// Whether `event` belongs to the keystroke, and must not reach the
    /// cleared tests. Notes a press it hides, so its release is hidden too.
    fn hides(&mut self, event: &KeyEvent) -> bool {
        match event.event_type {
            KeyEventType::Press => {
                let own = self.keys.contains(&event.key)
                    && self.at.is_some_and(|at| event.timestamp <= at);
                if own {
                    if !self.hidden.contains(&event.key) {
                        self.hidden.push(event.key);
                    }
                } else {
                    // A later keystroke of the key (the release of the
                    // command's was lost): the tests see it, release and all
                    self.hidden.retain(|k| *k != event.key);
                }
                own
            }
            KeyEventType::Release => match self.hidden.iter().position(|k| *k == event.key) {
                Some(i) => {
                    self.hidden.swap_remove(i);
                    true
                }
                None => false,
            },
        }
    }
}

/// Whether `key`, down since `pressed_at`, is held for the command
/// keystroke `chord` made at `now`, rather than a key that was down before:
/// one of the keystroke's keys, not down past the stuck-key threshold
/// `stuck_after`. A key held that long may be the jammed key the user resets
/// to re-check (a jammed Ctrl turns R into Ctrl+R), so it is kept.
fn held_for_chord(
    key: KeyCode,
    pressed_at: Instant,
    chord: &[KeyCode],
    now: Instant,
    stuck_after: Duration,
) -> bool {
    chord.contains(&key) && now.saturating_duration_since(pressed_at) <= stuck_after
}

/// Stuck-key threshold (ms) to use during `step` of the auto test, given the
/// configured threshold. Steps that ask the user to hold keys get a relaxed
/// threshold; every other step (and no run at all) uses the configured one.
fn stuck_threshold_for_step(step: Option<StepKind>, configured_ms: u64) -> u64 {
    match step {
        Some(StepKind::Hold | StepKind::Rollover) => {
            configured_ms.max(HOLD_STEP_STUCK_THRESHOLD_MS)
        }
        _ => configured_ms,
    }
}

/// How long a status message stays up: 3 seconds, longer if reading it takes
/// longer (at 17 characters a second).
fn reading_time(message: &str) -> Duration {
    Duration::from_millis((60 * message.chars().count() as u64).max(3000))
}

/// The rows of a test view with what it measured first. The tests put the
/// explanation of what they measure, up to the first blank row, in front.
fn explanation_last(mut rows: Vec<TestResult>) -> Vec<TestResult> {
    let is_blank = |r: &TestResult| r.label.is_empty() && r.value.is_empty();
    let explained = rows
        .first()
        .is_some_and(|r| r.label == "--- What This Measures ---");
    if let Some(end) = rows.iter().position(is_blank).filter(|_| explained) {
        // Explanation, blank row, results: turned round the blank row
        rows.rotate_left(end + 1);
        let blank = rows.pop().expect("the blank row");
        rows.insert(rows.len() - end, blank);
    }
    rows
}

/// Current view/tab in the application
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppView {
    Dashboard,
    PollingRate,
    HoldRelease,
    Stickiness,
    Rollover,
    Latency,
    Shortcuts,
    Virtual,
    OemKeys,
    AutoTest,
    Help,
    Settings,
}

impl AppView {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Dashboard => "Dashboard",
            Self::PollingRate => "Polling",
            Self::HoldRelease => "Bounce",
            Self::Stickiness => "Sticky",
            Self::Rollover => "NKRO",
            Self::Latency => "Timing",
            Self::Shortcuts => "Shortcuts",
            Self::Virtual => "Virtual",
            Self::OemKeys => "OEM/FN",
            Self::AutoTest => "Auto",
            Self::Help => "Help",
            Self::Settings => "Settings",
        }
    }

    /// The name where the tab bar has no room for the full one
    pub fn short_name(&self) -> &'static str {
        match self {
            Self::Dashboard => "Dash",
            Self::PollingRate => "Poll",
            Self::Latency => "Time",
            Self::Shortcuts => "Short",
            Self::Virtual => "Virt",
            Self::OemKeys => "OEM",
            _ => self.name(),
        }
    }

    /// The key that opens the view (Settings has no tab)
    pub fn tab_key(&self) -> char {
        match self.index() {
            index @ 0..=8 => char::from(b'1' + index as u8),
            9 => '0',
            10 => '?',
            _ => 'S',
        }
    }

    /// Views shown in the tab bar (excludes Settings which is accessed via 's')
    pub fn tab_views() -> &'static [AppView] {
        &[
            Self::Dashboard,
            Self::PollingRate,
            Self::HoldRelease,
            Self::Stickiness,
            Self::Rollover,
            Self::Latency,
            Self::Shortcuts,
            Self::Virtual,
            Self::OemKeys,
            Self::AutoTest,
            Self::Help,
        ]
    }

    pub fn all() -> &'static [AppView] {
        Self::tab_views()
    }

    pub fn index(&self) -> usize {
        match self {
            Self::Dashboard => 0,
            Self::PollingRate => 1,
            Self::HoldRelease => 2,
            Self::Stickiness => 3,
            Self::Rollover => 4,
            Self::Latency => 5,
            Self::Shortcuts => 6,
            Self::Virtual => 7,
            Self::OemKeys => 8,
            Self::AutoTest => 9,
            Self::Help => 10,
            Self::Settings => 11,
        }
    }

    pub fn from_index(index: usize) -> Self {
        match index {
            0 => Self::Dashboard,
            1 => Self::PollingRate,
            2 => Self::HoldRelease,
            3 => Self::Stickiness,
            4 => Self::Rollover,
            5 => Self::Latency,
            6 => Self::Shortcuts,
            7 => Self::Virtual,
            8 => Self::OemKeys,
            9 => Self::AutoTest,
            _ => Self::Help,
        }
    }
}

/// Application running state
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppState {
    Running,
    Paused,
    Quitting,
}

/// Main application
pub struct App {
    /// Current view
    pub view: AppView,
    /// Application state
    pub state: AppState,
    /// Configuration
    pub config: Config,
    /// Keyboard state tracker
    pub keyboard_state: KeyboardState,
    /// Polling rate test
    pub polling_test: PollingRateTest,
    /// Hold and release test
    pub hold_release_test: HoldReleaseTest,
    /// Stickiness test
    pub stickiness_test: StickinessTest,
    /// Rollover test
    pub rollover_test: RolloverTest,
    /// Latency test
    pub event_timing_test: EventTimingTest,
    /// Shortcut detection test
    pub shortcut_test: ShortcutTest,
    /// Virtual keyboard detection test
    pub virtual_test: VirtualKeyboardTest,
    /// OEM key capture and FN restoration test
    pub oem_test: OemKeyTest,
    /// Application start time
    pub start_time: Instant,
    /// Total events processed
    pub total_events: u64,
    /// Last status message
    pub status_message: Option<String>,
    /// Status message timestamp
    pub status_time: Option<Instant>,
    /// Whether number key shortcuts are enabled
    pub shortcuts_enabled: bool,
    /// Current theme colors
    pub theme_colors: ThemeColors,
    /// Selected setting index in Settings view
    pub settings_selected: usize,
    /// How far the current view's panel is scrolled down
    pub scroll: Scroll,
    /// What the panel showed when it was last drawn (see
    /// [`App::panel_scroll`])
    scrolled_page: (AppView, Option<StepKind>),
    /// Last detected shortcut for overlay display
    pub last_shortcut_combo: Option<String>,
    /// Last shortcut description for overlay
    pub last_shortcut_desc: Option<String>,
    /// When the last shortcut was detected (for overlay timeout)
    pub last_shortcut_time: Option<Instant>,
    /// Physical layout of the keyboard: the one set, or the best guess
    pub keyboard_layout: KeyboardLayout,
    /// What the system is configured for
    system_keyboard: SystemKeyboard,
    /// The keyboards the input came from since the tests were last reset
    /// (evdev only)
    pub keyboards: Vec<KeyboardUse>,
    /// The way keys take to this program
    pub input_path: InputPath,
    /// Whether the terminal's listener has said which layout is typed on
    layout_shared: bool,
    /// What was typed on each of `keyboards`
    typed_on: TypedKeys,
    /// The source to change to at the next run or reset (see
    /// [`App::offer_input_source`])
    next_input_source: Option<InputSource>,
    /// Guided automatic diagnostic
    pub auto_test: AutoTest,
    /// Where key events come from (affects what the diagnostics can judge)
    pub input_source: InputSource,
    /// Latest diagnostic findings, most severe first
    pub findings: Vec<Finding>,
    /// When the findings were last recomputed
    findings_updated: Option<Instant>,
    /// Auto-test step observed on the previous tick (for step transitions)
    last_auto_step: Option<StepKind>,
    /// Keyboard disconnects since the tests were last reset
    disconnects: DisconnectLog,
    /// The keystroke that asked for the latest reset
    reset_chord: ResetChord,
    /// Latest press of a key other than Enter the tests saw (see
    /// [`App::auto_test_just_ended`])
    last_key_press: Option<Instant>,
    /// The user dismissed the finished auto test's result: single keys are
    /// commands again until the next run (see [`App::auto_result_pending`])
    auto_result_dismissed: bool,
    /// The config file Settings > Save writes (the default location if None)
    config_path: Option<PathBuf>,
    /// The config file exists but could not be used: saving keeps a backup
    config_unreadable: bool,
    /// What the user should know about the config file (see [`ConfigLoad::notes`])
    config_notes: Vec<String>,
    /// The reports written so far, as text (each has its JSON next to it)
    saved_reports: Vec<PathBuf>,
}

impl App {
    /// An app that knows nothing about the system's keyboard layout, and so
    /// does the same on every machine. The program itself starts with
    /// [`App::on_system`].
    pub fn new(config: Config) -> Self {
        Self::on_system(config, SystemKeyboard::default())
    }

    /// An app for the keyboard layouts the system is set to.
    pub fn on_system(config: Config, system_keyboard: SystemKeyboard) -> Self {
        // Set up OEM test with config settings
        let mut oem_test = OemKeyTest::new();
        oem_test.set_fn_mode(config.oem_keys.fn_mode);
        oem_test.remapper_mut().set_enabled(config.oem_keys.enabled);

        // Load custom FN scancodes
        for scancode in &config.oem_keys.fn_scancodes {
            oem_test.add_fn_scancode(*scancode);
        }

        // Load custom key mappings
        for (from, to) in &config.oem_keys.key_mappings {
            oem_test.add_mapping(*from, *to);
        }

        // Load custom FN combos
        for (key, result) in &config.oem_keys.fn_combos {
            oem_test.remapper_mut().add_fn_combo(*key, *result);
        }

        let theme_colors = ThemeColors::from_theme(config.ui.theme);

        // Assume the least capable source until `set_input_source` says
        // otherwise; every test is told the same thing (below)
        let input_source = InputSource::TerminalPressOnly;
        let auto_test = AutoTest::new(input_source);

        let mut app = Self {
            view: AppView::Dashboard,
            state: AppState::Running,
            config: config.clone(),
            keyboard_state: KeyboardState::new(),
            polling_test: PollingRateTest::new(
                config.polling.test_duration_secs,
                config.polling.sample_window_ms,
            ),
            hold_release_test: HoldReleaseTest::new(config.hold_release.bounce_window_ms),
            stickiness_test: StickinessTest::new(config.stickiness.stuck_threshold_ms),
            rollover_test: RolloverTest::new(),
            event_timing_test: EventTimingTest::new(),
            shortcut_test: ShortcutTest::new(),
            virtual_test: VirtualKeyboardTest::new(),
            oem_test,
            start_time: Instant::now(),
            total_events: 0,
            status_message: None,
            status_time: None,
            shortcuts_enabled: true,
            theme_colors,
            settings_selected: 0,
            scroll: Scroll::default(),
            scrolled_page: (AppView::Dashboard, None),
            last_shortcut_combo: None,
            last_shortcut_desc: None,
            last_shortcut_time: None,
            keyboard_layout: KeyboardLayout::default(),
            system_keyboard,
            keyboards: Vec::new(),
            input_path: InputPath::default(),
            layout_shared: false,
            typed_on: TypedKeys::default(),
            next_input_source: None,
            auto_test,
            input_source,
            findings: Vec::new(),
            findings_updated: None,
            last_auto_step: None,
            disconnects: DisconnectLog::default(),
            reset_chord: ResetChord::default(),
            last_key_press: None,
            auto_result_dismissed: false,
            config_path: None,
            config_unreadable: false,
            config_notes: Vec::new(),
            saved_reports: Vec::new(),
        };
        app.set_input_source(input_source);
        app.apply_keyboard_config();
        app
    }

    /// Take over the `keyboard` settings: which keys the auto test expects
    /// and the drawing shows, and what key names follow.
    fn apply_keyboard_config(&mut self) {
        self.keyboard_layout = self
            .config
            .keyboard
            .layout
            .layout()
            .unwrap_or(self.guessed_layout());
        self.legend().activate();
        self.update_key_plan();
        // What the keys pressed since the last reset showed still holds
        let mut pressed: Vec<KeyCode> = self
            .keyboard_state
            .all_keys()
            .filter(|(_, state)| state.press_count > 0)
            .map(|(key, _)| *key)
            .collect();
        pressed.sort_by_key(|k| k.0);
        for key in pressed {
            self.learn_layout(key);
        }
    }

    /// The layout the keyboard has going by its legend, or else by the system.
    fn guessed_layout(&self) -> KeyboardLayout {
        usual_layout(self.legend().id()).unwrap_or(self.system_keyboard.layout)
    }

    /// The legend key names follow: the one set, or that of the layout typed
    /// on, as far as a terminal shows it, or the system's.
    pub fn legend(&self) -> &'static Legend {
        if let Some(chosen) = Legend::for_xkb(&self.config.keyboard.legends) {
            chosen
        } else if self.input_source != InputSource::Evdev && self.layout_shared {
            self.auto_test.terminal_keys().legend()
        } else {
            self.system_keyboard.legends[0]
        }
    }

    /// The layouts the user may be typing on: the one set, then the system's.
    /// None if nothing says which.
    pub fn typed_legends(&self) -> Vec<&'static Legend> {
        let mut legends = Vec::new();
        legends.extend(Legend::for_xkb(&self.config.keyboard.legends));
        if self.system_keyboard.configured {
            legends.extend(self.system_keyboard.legends.iter().copied());
        }
        legends
    }

    /// How far [`App::typed_legends`] can be trusted: over SSH this system does
    /// not know the keyboard, and a layout it is set to may have no table.
    pub fn layout_trust(&self) -> LayoutTrust {
        let chosen = Legend::for_xkb(&self.config.keyboard.legends);
        let remote = self.input_path.remote;
        let system = &self.system_keyboard;
        let variant_of = |id: &str, l: &Legend| {
            !Legend::other_script(id) && Legend::of_base_layout(id) == Some(l)
        };
        // Choosing German says no more about a German variant than the system,
        // unless that is set to German itself as well
        let open = |id: &&String| {
            chosen.is_none_or(|l| {
                let variants = system.no_table.iter().filter(|id| variant_of(id, l));
                let set = system.legends.iter().filter(|set| **set == l);
                Legend::other_script(id) || (variant_of(id, l) && set.count() <= variants.count())
            })
        };
        LayoutTrust {
            chosen: chosen.is_some(),
            guessed: chosen.is_none() && remote,
            // (Those of another computer say nothing about this keyboard)
            no_table: system
                .no_table
                .iter()
                .filter(|id| !remote && open(id))
                .cloned()
                .collect(),
        }
    }

    /// Take over what the terminal listener knows about the layout (see
    /// [`AutoTest::set_terminal_keys`]). Key names follow the layout typed on
    /// unless one was chosen, and one that is not among those set is
    /// mentioned once.
    pub fn set_terminal_keys(&mut self, keys: &TerminalKeys) {
        let fitted = self.auto_test.terminal_keys().stray_char().is_none();
        let before = self.legend();
        self.auto_test.set_terminal_keys(keys);
        self.layout_shared = true;
        if self.input_source == InputSource::Evdev {
            return;
        }
        if self.legend() != before {
            self.apply_keyboard_config();
        }
        if let (true, Some(c), Some(advice)) =
            (fitted, keys.stray_char(), self.auto_test.layout_advice())
        {
            self.set_status(format!(
                "'{c}' is not on the {} layout: {advice}",
                keys.legend().name
            ));
        }
    }

    fn update_key_plan(&mut self) {
        let keyboard = &self.config.keyboard;
        self.auto_test.set_size(keyboard.size);
        self.auto_test.set_key_plan(key_plan(
            self.keyboard_layout,
            keyboard.layout.layout().is_some(),
            keyboard.size,
        ));
        let guessed = keyboard.layout.layout().is_none()
            && !matches!(keyboard.size, FormFactor::Numpad | FormFactor::Pad);
        self.auto_test
            .set_guessed_layout(guessed.then_some(self.keyboard_layout));
    }

    /// Correct the guessed layout when a key is pressed that a keyboard with
    /// it does not have.
    fn learn_layout(&mut self, key: KeyCode) {
        if self.config.keyboard.layout.layout().is_some() {
            return;
        }
        if let Some(layout) = self.keyboard_layout.shown_by(key) {
            self.keyboard_layout = layout;
            self.update_key_plan();
        }
    }

    /// The layout for display: where it is from, unless it was set.
    pub fn layout_summary(&self) -> String {
        let name = self.keyboard_layout.name();
        if self.config.keyboard.layout.layout().is_some() {
            name.to_string()
        } else if self.keyboard_layout != self.guessed_layout() {
            format!("{name}, from the keys pressed")
        } else if self.keyboard_layout != self.system_keyboard.layout {
            format!("{name}, guessed from the key labels (change it in Settings)")
        } else if self.system_keyboard.configured {
            let system = match self.input_path.remote {
                true => "the language of the computer you are connected to",
                false => "the system language",
            };
            format!("{name}, guessed from {system} (change it in Settings)")
        } else {
            format!("{name} assumed (change it in Settings)")
        }
    }

    /// How the layout is known, for the report.
    fn layout_source(&self) -> &'static str {
        if self.config.keyboard.layout.layout().is_some() {
            "chosen by the user"
        } else if self.keyboard_layout != self.guessed_layout() {
            "worked out from the keys pressed"
        } else if self.keyboard_layout != self.system_keyboard.layout {
            "guessed from the key labels"
        } else if self.system_keyboard.configured {
            match self.input_path.remote {
                true => "guessed from the language of the computer connected to",
                false => "guessed from the system language",
            }
        } else {
            "assumed"
        }
    }

    /// Tell the app how loading its config went (`App::new` got the
    /// resulting settings): where to save, and what to tell the user. A
    /// file that could not be used is announced in the status line, on the
    /// Dashboard and on exit, and saving over it keeps it as a backup.
    pub fn set_config_load(&mut self, load: &ConfigLoad) {
        self.config_path = load.path.clone();
        self.config_unreadable = load.unreadable();
        self.config_notes = load.notes();
        let file = load.path.as_deref().and_then(std::path::Path::file_name);
        let file = file.map_or("Config file".into(), |name| name.to_string_lossy());
        if load.error.is_some() {
            self.set_status(format!(
                "{file} not used: defaults in effect - see Dashboard"
            ));
        } else if !load.adjusted.is_empty() {
            self.set_status(format!(
                "{file}: {} value(s) not usable, others in effect - see Dashboard",
                load.adjusted.len()
            ));
        }
    }

    /// What the user should know about the config file, one line each.
    pub fn config_notes(&self) -> &[String] {
        &self.config_notes
    }

    /// Record that an input device of the keyboard went away (unplugged,
    /// wireless link lost). It is reported as a finding until the tests are
    /// reset or the auto test is started.
    pub fn keyboard_disconnected(&mut self, device: &str) {
        self.keyboard_disconnected_at(device, Instant::now());
    }

    fn keyboard_disconnected_at(&mut self, device: &str, now: Instant) {
        self.disconnects.node_lost(device, now);
        self.refresh_findings();
    }

    /// Record that a keyboard (re)appeared.
    pub fn keyboard_connected(&mut self) {
        self.disconnects.node_found();
    }

    /// Separate keyboard disconnects since the tests were last reset.
    pub fn keyboard_disconnects(&self) -> u32 {
        self.disconnects.count
    }

    /// Tell the tests which keys' events in the batch about to be processed
    /// came from a wireless keyboard (see `EvdevListener::take_wireless_keys`;
    /// call before every batch): a radio stall can look like switch chatter,
    /// which the bounce findings then say.
    pub fn note_wireless_keys(&mut self, keys: &[crate::keyboard::KeyCode]) {
        self.hold_release_test.note_wireless_keys(keys);
    }

    /// Tell the tests which keys' events in the batch about to be processed
    /// came from a keyboard whose bus carries no radio (see
    /// `EvdevListener::take_radio_free_keys`; call before every batch): a
    /// fast re-press there is the switch whatever the holds around it.
    pub fn note_radio_free_keys(&mut self, keys: &[crate::keyboard::KeyCode]) {
        self.hold_release_test.note_radio_free_keys(keys);
    }

    /// Tell the app where key events come from. Call once at startup.
    pub fn set_input_source(&mut self, source: InputSource) {
        let before = self.legend();
        self.input_source = source;
        // Until the terminal's listener says more
        self.layout_shared = false;
        if self.legend() != before {
            self.apply_keyboard_config();
        }
        self.auto_test.set_input_source(source);
        // The manual views must not show results the source cannot measure
        self.polling_test.set_input_source(source);
        self.hold_release_test.set_input_source(source);
        self.stickiness_test.set_input_source(source);
        self.rollover_test.set_input_source(source);
        self.shortcut_test.set_input_source(source);
        self.virtual_test.set_input_source(source);
        self.oem_test.set_input_source(source);
    }

    /// Change to another source of key events while the app runs.
    ///
    /// Data of two sources must not be judged together, so the tests start
    /// over. A run in progress is left alone, and so is the result of one:
    /// the change then waits until the next run or reset. Returns whether it
    /// was made at once.
    pub fn offer_input_source(&mut self, source: InputSource) -> bool {
        self.next_input_source = (source != self.input_source).then_some(source);
        if self.next_input_source.is_none() {
            return true;
        }
        if self.auto_test.is_running() || self.auto_test.finished_at().is_some() {
            return false;
        }
        self.change_input_source();
        self.refresh_findings();
        true
    }

    /// Make the change [`App::offer_input_source`] put off, if there is one.
    fn change_input_source(&mut self) {
        if let Some(source) = self.next_input_source.take() {
            // Keys that are down for one source are not for the other
            self.keyboard_state.reset();
            self.set_input_source(source);
            for test in self.all_tests_mut() {
                test.reset();
            }
            self.clear_recorded_input();
            if source == InputSource::Evdev {
                self.input_path.no_raw_input = None;
                // No key read directly was noted yet: the one that asked for
                // the change is the first
                self.typed_on.since = None;
            }
        }
    }

    /// What the user types reaches the terminal, but none of the devices that
    /// are read sent it (see [`crate::keyboard::SourceWatch`]): take the keys
    /// from there, as `terminal`. A run in progress has heard nothing and
    /// would call every key dead, so it stops.
    pub fn typing_only_in_terminal(&mut self, terminal: InputSource) {
        let stopped = self.auto_test.is_running();
        self.abort_auto_test();
        self.input_path.no_raw_input = Some(NoRawInput::OnlyTerminal);
        let status = if self.offer_input_source(terminal) {
            "Your keys only reach the terminal: they are read from there now"
        } else if stopped {
            "Your keys only reach the terminal: auto test stopped, press Enter, then A"
        } else {
            "Your keys only reach the terminal: the next auto test reads them from there"
        };
        self.refresh_findings();
        self.set_status(status.to_string());
    }

    /// The user types on a keyboard that is read directly: take the keys from
    /// there.
    pub fn typing_on_devices(&mut self) {
        if self.input_source == InputSource::Evdev {
            // Nothing to change after all
            self.next_input_source = None;
            self.input_path.no_raw_input = None;
        } else if self.offer_input_source(InputSource::Evdev) {
            self.set_status("The keyboard you type on is read directly now".to_string());
        } else {
            self.set_status(if self.auto_test.is_running() {
                "This run reads the terminal: Ctrl+C, Enter, then A tests this keyboard directly"
                    .to_string()
            } else {
                "The next auto test reads this keyboard directly".to_string()
            });
        }
    }

    /// Forget what was counted for the tests, along with them.
    fn clear_recorded_input(&mut self) {
        self.total_events = 0;
        self.keyboards.clear();
        let down = self.keyboard_state.pressed_keys();
        self.typed_on.restart(down, Instant::now());
    }

    /// Note which keyboard the keys about to be processed are on (see
    /// `EvdevListener::take_key_sources`).
    pub fn note_key_sources(&mut self, sources: &[KeySource]) {
        for source in sources {
            if source.kind != PressKind::AlsoHeldElsewhere {
                self.input_path
                    .held_on
                    .insert(source.key, source.keyboard.name.clone());
                let keyboard = source.keyboard.clone();
                self.typed_on.down_on.insert(source.key, keyboard);
            }
            // The key that asked for the run or the reset, read after it: its
            // press is not counted, but it was down on this keyboard
            let late = source.kind == PressKind::Pressed
                && self.typed_on.since.is_some_and(|since| source.at < since);
            if source.kind == PressKind::FoundDown || late {
                let typed = self.typed_on.on(&source.keyboard, source.at);
                typed.down.insert(source.key);
            }
            let counts = source.kind != PressKind::FoundDown
                && self.state == AppState::Running
                && self.typed_on.since.is_none_or(|since| source.at >= since);
            if !counts {
                continue;
            }
            self.typed_on.add(source, &self.auto_test);
            match self.keyboards.iter_mut().find(|k| k.id == source.keyboard) {
                Some(keyboard) => keyboard.presses += 1,
                None => self.keyboards.push(KeyboardUse {
                    id: source.keyboard.clone(),
                    presses: 1,
                }),
            }
        }
    }

    /// Process an event of a device that sends hotkeys only (see
    /// `EvdevListener::take_hotkeys`). Such a key counts as registered, but
    /// its driver made up the release, and nobody typed it on the keyboard
    /// under test: it says nothing about switches, rollover or timing.
    pub fn process_hotkey(&mut self, event: &KeyEvent) {
        if self.state != AppState::Running {
            return;
        }
        self.total_events += 1;
        self.oem_test.process_event(event);
        if self.auto_test.current_step() == Some(StepKind::Sweep) {
            self.auto_test.process_hotkey(event);
        }
    }

    /// The keyboards for display: the one typed on, or those that could be.
    fn keyboard_rows(&self) -> Vec<TestResult> {
        if self.input_source != InputSource::Evdev {
            return Vec::new();
        }
        let attached = &self.input_path.attached;
        let mut rows = Vec::new();
        match self.input_path.main_keyboard(&self.keyboards) {
            Some(main) => {
                rows.push(TestResult::info(
                    "Keyboard",
                    format!("{}, {}", main.id, main.count()),
                ));
                for other in self.keyboards.iter().filter(|k| k.id != main.id) {
                    rows.push(TestResult::info(
                        "Also typed on",
                        format!("{}, {}", other.id, other.count()),
                    ));
                }
            }
            None => {
                // Remote desktops and remappers have one ready, unused
                let mut choice: Vec<&KeyboardId> = attached
                    .iter()
                    .filter(|k| k.link != Link::Virtual)
                    .collect();
                if choice.is_empty() {
                    choice.extend(attached);
                }
                let real: Vec<String> = choice.iter().map(|k| k.to_string()).collect();
                let hint = match real.len() {
                    0 => "none connected".to_string(),
                    1 => real[0].clone(),
                    n => format!("{n} connected: {} - use one at a time", real.join(", ")),
                };
                rows.push(TestResult::info("Keyboard", hint));
            }
        }
        if let Some(notes) = self.input_path.silent_keyboards() {
            rows.push(TestResult::info("Not read", notes));
        }
        rows
    }

    /// The input source for display, and why it is not the keyboard itself.
    fn input_summary(&self) -> String {
        let name = self.input_source.name();
        match self.input_path.reason() {
            Some(reason) if self.input_source != InputSource::Evdev => {
                format!("{name} - {reason}")
            }
            _ => name.to_string(),
        }
    }

    /// Returns mutable references to all 8 test modules for batch operations.
    fn all_tests_mut(&mut self) -> [&mut dyn KeyboardTest; 8] {
        [
            &mut self.polling_test,
            &mut self.hold_release_test,
            &mut self.stickiness_test,
            &mut self.rollover_test,
            &mut self.event_timing_test,
            &mut self.shortcut_test,
            &mut self.virtual_test,
            &mut self.oem_test,
        ]
    }

    /// Returns immutable references to all 8 test modules.
    fn all_tests(&self) -> [&dyn KeyboardTest; 8] {
        [
            &self.polling_test,
            &self.hold_release_test,
            &self.stickiness_test,
            &self.rollover_test,
            &self.event_timing_test,
            &self.shortcut_test,
            &self.virtual_test,
            &self.oem_test,
        ]
    }

    /// Map an AppView (for test views 1-8) to the corresponding test index.
    fn test_index_for_view(view: AppView) -> Option<usize> {
        match view {
            AppView::PollingRate => Some(0),
            AppView::HoldRelease => Some(1),
            AppView::Stickiness => Some(2),
            AppView::Rollover => Some(3),
            AppView::Latency => Some(4),
            AppView::Shortcuts => Some(5),
            AppView::Virtual => Some(6),
            AppView::OemKeys => Some(7),
            _ => None,
        }
    }

    /// Process a keyboard event through all active tests
    pub fn process_event(&mut self, event: &KeyEvent) {
        match self.state {
            AppState::Running => {}
            // Paused: record nothing new, but let keys that went down before
            // the pause come back up. Otherwise a key released while paused
            // (often the very key that was held when Space was pressed) would
            // look held, and later stuck, after resuming.
            AppState::Paused if self.completes_recorded_keystroke(event) => {}
            _ => return,
        }

        self.total_events += 1;
        if event.event_type == KeyEventType::Press && !DISMISS_KEYS.contains(&event.key) {
            self.last_key_press = Some(
                self.last_key_press
                    .map_or(event.timestamp, |t| t.max(event.timestamp)),
            );
        }
        if event.event_type == KeyEventType::Press {
            self.learn_layout(event.key);
        }
        self.keyboard_state.process_event(event);

        self.shortcut_test
            .set_key_sweep(self.auto_test.current_step() == Some(StepKind::Sweep));

        // Dispatch to all tests, but not the keystroke that reset them
        let hidden_from = if self.reset_chord.hides(event) {
            self.reset_chord.tests.clone()
        } else {
            Vec::new()
        };
        for (index, test) in self.all_tests_mut().into_iter().enumerate() {
            if !hidden_from.contains(&index) {
                test.process_event(event);
            }
        }
        self.auto_test.process_event(event);
        if self.auto_test.is_running() {
            let commands = self.typed_on.command_keys();
            self.auto_test.set_command_keys(commands);
            self.auto_test.set_built_in(self.typed_on.swept_built_in());
        }

        // Update shortcut overlay if a new shortcut was just detected
        if let Some(last) = self.shortcut_test.recent_shortcuts(1).first() {
            if last.timestamp.elapsed().as_millis() < 100 {
                self.last_shortcut_combo = Some(last.combo.clone());
                self.last_shortcut_desc = last.description.clone();
                self.last_shortcut_time = Some(Instant::now());
            }
        }

        if self.state == AppState::Running {
            self.check_stuck_keys();
        }
    }

    /// Whether `event` is the release of a key the tests saw go down.
    fn completes_recorded_keystroke(&self, event: &KeyEvent) -> bool {
        event.event_type == KeyEventType::Release
            && self.keyboard_state.pressed_keys().contains(&event.key)
    }

    /// Flag keys held past the stickiness threshold in the status bar.
    fn check_stuck_keys(&mut self) {
        // Synthesized releases make "stuck" meaningless in press-only mode.
        if !self.input_source.has_release_events() {
            return;
        }
        let stuck = self.stickiness_test.check_stuck_keys();
        if !stuck.is_empty() {
            self.set_status(format!("Warning: {} potentially stuck key(s)", stuck.len()));
        }
    }

    /// Per-frame housekeeping: advance the auto test, re-check stuck keys and
    /// refresh the live findings. Call once per main-loop iteration.
    pub fn tick(&mut self) {
        if self.state == AppState::Running {
            self.check_stuck_keys();
        }
        // Settle a physical-vs-virtual check once its wait is over
        self.virtual_test.tick();

        let finished = self.auto_test.tick();
        self.apply_auto_step_transition();

        let stale = self
            .findings_updated
            .is_none_or(|t| t.elapsed() >= FINDINGS_REFRESH_INTERVAL);
        if finished || stale {
            self.refresh_findings();
        }
        if finished {
            self.view = AppView::AutoTest;
            self.set_completion_status();
        }
    }

    /// Say in the status line how the finished auto test went.
    fn set_completion_status(&mut self) {
        let issues = self.issue_count();
        let run = match self.auto_test.skipped_steps().len() {
            0 => "Auto test complete".to_string(),
            n => format!("Auto test over, {n} step(s) skipped"),
        };
        self.set_status(if issues == 0 && self.auto_test.checked_keys() == 0 {
            format!("{run}: no issues detected, but no key was checked - {AFTER_RUN_HINT}")
        } else if issues == 0 {
            format!("{run}: no issues detected - {AFTER_RUN_HINT}")
        } else {
            format!("{run}: {issues} issue(s) found - {AFTER_RUN_HINT}")
        });
    }

    /// Relax the stuck-key threshold while the user is asked to hold keys,
    /// and restore it afterwards.
    fn apply_auto_step_transition(&mut self) {
        let step = self.auto_test.current_step();
        if step == self.last_auto_step {
            return;
        }
        self.stickiness_test.set_threshold(stuck_threshold_for_step(
            step,
            self.config.stickiness.stuck_threshold_ms,
        ));
        self.last_auto_step = step;
    }

    /// Recompute the diagnostic findings now.
    pub fn refresh_findings(&mut self) {
        self.typed_on
            .describe(&self.auto_test, &mut self.input_path);
        // What a report interval means depends on the connection
        let main = self.input_path.main_keyboard(&self.keyboards);
        self.polling_test
            .set_link(main.map(|k| k.id.link).unwrap_or_default());
        self.findings = self.auto_test.analyze(&self.analysis_context());
        self.findings_updated = Some(Instant::now());
    }

    fn analysis_context(&self) -> AnalysisContext<'_> {
        AnalysisContext {
            polling: &self.polling_test,
            hold_release: &self.hold_release_test,
            stickiness: &self.stickiness_test,
            rollover: &self.rollover_test,
            event_timing: &self.event_timing_test,
            shortcuts: &self.shortcut_test,
            virtual_detect: &self.virtual_test,
            oem_keys: &self.oem_test,
            keyboard_state: &self.keyboard_state,
            keyboards: &self.keyboards,
            input: &self.input_path,
            keyboard_disconnects: self.disconnects.count,
            disconnected_devices: &self.disconnects.devices,
        }
    }

    /// Number of findings that count as issues (warning or critical).
    pub fn issue_count(&self) -> usize {
        self.findings.iter().filter(|f| f.is_issue()).count()
    }

    /// Presses of the keys that are down right now, with their original
    /// times. A key that is down sends no new press (evdev and the terminal
    /// listener drop autorepeat), so a reset that forgot it would hide a
    /// jammed key for good: the Sticky view would say "None detected" and a
    /// later sweep would call the key dead. Resets carry these presses over
    /// to the trackers of held keys.
    fn held_key_presses(&self) -> Vec<KeyEvent> {
        self.keyboard_state
            .pressed_keys()
            .iter()
            .filter_map(|&key| {
                let pressed_at = self.keyboard_state.get_key_state(key)?.last_press?;
                Some(KeyEvent::new(key, KeyEventType::Press, pressed_at, 0))
            })
            .collect()
    }

    /// The presses of the keys down right now (see
    /// [`App::held_key_presses`]) that tests cleared by the command keystroke
    /// `chord` at `now` keep, and the keys held for that keystroke (see
    /// [`held_for_chord`]), which they do not.
    fn held_keys_around_chord(
        &self,
        chord: &[KeyCode],
        now: Instant,
    ) -> (Vec<KeyEvent>, Vec<KeyCode>) {
        let stuck_after = self.stickiness_test.threshold();
        let (for_chord, kept): (Vec<KeyEvent>, Vec<KeyEvent>) = self
            .held_key_presses()
            .into_iter()
            .partition(|press| held_for_chord(press.key, press.timestamp, chord, now, stuck_after));
        (kept, for_chord.iter().map(|press| press.key).collect())
    }

    /// Clear the keyboard state and every test, keeping the keys that are
    /// still down (see [`App::held_key_presses`]) but those held for the
    /// command keystroke `chord` that asked for it at `now`.
    fn reset_tests_keeping_held_keys(&mut self, chord: &[KeyCode], now: Instant) {
        let held = self.held_key_presses();
        let (kept, chord_held) = self.held_keys_around_chord(chord, now);
        self.keyboard_state.reset();
        for test in self.all_tests_mut() {
            test.reset();
        }
        // The keyboard state shows what is down, the keystroke included
        for press in &held {
            self.keyboard_state.process_event(press);
        }
        for press in &kept {
            self.stickiness_test.process_event(press);
            self.rollover_test.process_event(press);
        }
        self.reset_chord = ResetChord {
            keys: chord.to_vec(),
            at: Some(now),
            hidden: chord_held,
            tests: (0..self.all_tests().len()).collect(),
        };
    }

    /// Start the automatic diagnostic and switch to its view.
    pub fn start_auto_test(&mut self) {
        // Give the run a clean slate so old data does not pollute the findings
        // (a keyboard replugged before the run is not a fault of the run).
        // Keys down right now (a jammed key, the Shift used to type 'A') are
        // kept: the idle step is there to catch a key stuck before the run.
        self.change_input_source();
        self.reset_tests_keeping_held_keys(&[], Instant::now());
        self.disconnects = DisconnectLog::default();
        self.clear_recorded_input();
        self.stickiness_test
            .set_threshold(self.config.stickiness.stuck_threshold_ms);
        self.last_auto_step = None;
        self.auto_result_dismissed = false;
        self.auto_test.start();
        self.state = AppState::Running;
        self.view = AppView::AutoTest;
        self.refresh_findings();
        self.set_status("Auto test started - follow the instructions".to_string());
    }

    /// Stop a running automatic diagnostic, keeping what it observed.
    pub fn abort_auto_test(&mut self) {
        if self.auto_test.is_running() {
            // A keyboard going away stops the run at once, so if one did it
            // was not the user who gave up on the keys that are left
            if self.disconnects.count > 0 {
                self.auto_test.abort_without_keyboard();
            } else {
                self.auto_test.abort();
            }
            self.apply_auto_step_transition();
            self.refresh_findings();
            self.set_status(format!("Auto test aborted - {AFTER_RUN_HINT}"));
        }
    }

    /// Skip the current auto-test step.
    pub fn skip_auto_step(&mut self) {
        if let Some(step) = self.auto_test.current_step() {
            self.auto_test.skip_step();
            self.set_status(format!("Skipped: {}", step.title()));
            // Skipping the last step completes the run
            if self.auto_test.is_complete() {
                self.apply_auto_step_transition();
                self.refresh_findings();
                self.set_completion_status();
            }
        }
    }

    /// Whether the guided auto test is currently running.
    pub fn auto_test_running(&self) -> bool {
        self.auto_test.is_running()
    }

    /// Whether a finished auto test's result is still up, not dismissed:
    /// plain keys stay test input (a run can end under the user's fingers,
    /// or be stopped by a disconnect while they pause and then go on with
    /// the sweep) until the user presses Enter after a pause (see
    /// [`App::dismiss_auto_result`]), resets the run or starts another.
    pub fn auto_result_pending(&self) -> bool {
        self.auto_test.finished_at().is_some() && !self.auto_result_dismissed
    }

    /// Whether keys are still being typed since the auto test ended, so
    /// that Enter is test input too: its result is up (see
    /// [`App::auto_result_pending`]) and less than [`AFTER_RUN_GRACE`] has
    /// passed since the run ended and since the latest press of a key other
    /// than Enter.
    pub fn auto_test_just_ended(&self) -> bool {
        self.auto_test_just_ended_at(Instant::now())
    }

    /// [`App::auto_test_just_ended`] at `now`.
    pub fn auto_test_just_ended_at(&self, now: Instant) -> bool {
        let Some(ended) = self.auto_test.finished_at() else {
            return false;
        };
        if self.auto_result_dismissed {
            return false;
        }
        let last = self.last_key_press.map_or(ended, |t| t.max(ended));
        now.saturating_duration_since(last) < AFTER_RUN_GRACE
    }

    /// The user is done with the finished auto test's result: single keys
    /// are commands again until the next run.
    pub fn dismiss_auto_result(&mut self) {
        if self.auto_result_pending() {
            self.auto_result_dismissed = true;
            self.set_status("Commands are back: A runs again, e exports, q quits".to_string());
        }
    }

    /// The scroll position to draw the current view's panel at. It is back
    /// at the top when the panel shows something else than before: another
    /// view, or the instructions of the auto test's next step.
    pub(super) fn panel_scroll(&mut self) -> &mut Scroll {
        let page = (self.view, self.auto_test.current_step());
        if page != self.scrolled_page {
            self.scrolled_page = page;
            self.scroll = Scroll::default();
        }
        &mut self.scroll
    }

    /// Switch to the next view
    pub fn next_view(&mut self) {
        let views = AppView::tab_views();
        let current = self.view.index();
        let next = (current + 1) % views.len();
        self.view = AppView::from_index(next);
    }

    /// Switch to the previous view
    pub fn prev_view(&mut self) {
        let views = AppView::tab_views();
        let current = self.view.index();
        let prev = if current == 0 {
            views.len() - 1
        } else {
            current - 1
        };
        self.view = AppView::from_index(prev);
    }

    /// Toggle menu shortcuts (number keys)
    pub fn toggle_shortcuts(&mut self) {
        self.shortcuts_enabled = !self.shortcuts_enabled;
        if self.shortcuts_enabled {
            self.set_status("Menu shortcuts ON (1-9, 0)".to_string());
        } else {
            self.set_status("Menu shortcuts OFF - number keys free".to_string());
        }
    }

    /// Toggle pause state
    pub fn toggle_pause(&mut self) {
        self.state = match self.state {
            AppState::Running => {
                self.set_status("Paused".to_string());
                AppState::Paused
            }
            AppState::Paused => {
                self.set_status("Resumed".to_string());
                AppState::Running
            }
            AppState::Quitting => AppState::Quitting,
        };
    }

    /// Request quit
    pub fn quit(&mut self) {
        self.state = AppState::Quitting;
    }

    /// Reset all tests. Keys that are still down stay down.
    pub fn reset_all(&mut self) {
        self.reset_all_on_chord(&[]);
    }

    /// [`App::reset_all`] asked for by a command keystroke made of `chord`
    /// (see [`App::reset_current_on_chord`]).
    pub fn reset_all_on_chord(&mut self, chord: &[KeyCode]) {
        self.change_input_source();
        self.reset_tests_keeping_held_keys(chord, Instant::now());
        self.auto_test.reset();
        self.stickiness_test
            .set_threshold(self.config.stickiness.stuck_threshold_ms);
        self.last_auto_step = None;
        self.disconnects = DisconnectLog::default();
        self.clear_recorded_input();
        self.refresh_findings();
        self.set_status("All tests reset".to_string());
    }

    /// Reset current test
    pub fn reset_current(&mut self) {
        self.reset_current_on_chord(&[]);
    }

    /// [`App::reset_current`] asked for by a command keystroke made of
    /// `chord`: the command key and both keys of each modifier it was typed
    /// with (Ctrl and R for Ctrl+R). The keystroke is not test input for the
    /// cleared test: its keys are not carried over as held keys, and their
    /// presses and releases read after the reset do not reach it. A key held
    /// before it (a jammed key) is still carried over.
    pub fn reset_current_on_chord(&mut self, chord: &[KeyCode]) {
        self.reset_current_on_chord_at(chord, Instant::now());
    }

    fn reset_current_on_chord_at(&mut self, chord: &[KeyCode], now: Instant) {
        if self.view == AppView::AutoTest {
            self.auto_test.reset();
            self.typed_on.forget_run();
            self.change_input_source();
            // Restores the stuck-key threshold if a step had relaxed it
            self.apply_auto_step_transition();
            self.refresh_findings();
            self.set_status("Auto test reset".to_string());
            return;
        }
        if let Some(idx) = Self::test_index_for_view(self.view) {
            let name = self.all_tests()[idx].name().to_string();
            let (kept, chord_held) = self.held_keys_around_chord(chord, now);
            self.all_tests_mut()[idx].reset();
            // The Sticky and NKRO views track keys that are down: a jammed
            // key reset away would read "None detected" while still down
            for press in &kept {
                match self.view {
                    AppView::Stickiness => self.stickiness_test.process_event(press),
                    AppView::Rollover => self.rollover_test.process_event(press),
                    _ => {}
                }
            }
            self.reset_chord = ResetChord {
                keys: chord.to_vec(),
                at: Some(now),
                hidden: chord_held,
                tests: vec![idx],
            };
            self.set_status(format!("{} reset", name));
        }
    }

    /// Set a status message
    pub fn set_status(&mut self, message: String) {
        self.status_message = Some(message);
        self.status_time = Some(Instant::now());
    }

    /// Get the status message while it is still valid
    pub fn get_status(&self) -> Option<&str> {
        match (&self.status_message, self.status_time) {
            (Some(msg), Some(time)) if time.elapsed() < reading_time(msg) => Some(msg),
            _ => None,
        }
    }

    /// Get results for current view
    pub fn current_results(&self) -> Vec<TestResult> {
        match self.view {
            AppView::Dashboard => self.dashboard_results(),
            AppView::AutoTest => {
                let mut rows = self.auto_test.results(&self.findings);
                if self.auto_result_pending() {
                    // Right under the status, which offers single-key commands
                    let at = rows
                        .iter()
                        .position(|r| r.label == "Status")
                        .map_or(0, |i| i + 1);
                    rows.insert(at, TestResult::warning("Keys", AFTER_RUN_HINT));
                }
                // The findings are what the test was run for: how its steps
                // went comes after them, and its name is the panel's title
                if let Some(at) = rows.iter().position(|r| r.label == "Steps") {
                    let steps = rows.remove(at);
                    rows.extend([TestResult::info("", ""), steps]);
                }
                rows.retain(|r| r.label != "--- Auto Test ---");
                let at = rows
                    .iter()
                    .position(|r| r.label.is_empty())
                    .unwrap_or(rows.len());
                rows.splice(at..at, self.keyboard_rows());
                rows
            }
            AppView::Help | AppView::Settings => Vec::new(),
            other => {
                if let Some(idx) = Self::test_index_for_view(other) {
                    let mut rows = explanation_last(self.all_tests()[idx].get_results());
                    self.say_how_to_measure(other, &mut rows);
                    rows
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// Under what the input cannot measure in `view`: how to have it measured
    /// on this system. The tests know what they need, not how it is got here.
    fn say_how_to_measure(&self, view: AppView, rows: &mut Vec<TestResult>) {
        let missing = |r: &TestResult| r.value == "n/a (terminal input)";
        let Some(missing) = rows.iter().rposition(missing) else {
            return;
        };
        let evdev_only = matches!(
            view,
            AppView::PollingRate | AppView::HoldRelease | AppView::OemKeys
        );
        let advice = if cfg!(target_os = "linux") {
            self.input_path.raw_input_advice()
        } else if evdev_only {
            // No terminal passes it on, and nothing else is read here
            return;
        } else {
            self.input_path.release_advice()
        };
        let reasons = rows[missing + 1..].iter().take_while(|r| r.hint).count();
        rows.insert(
            missing + 1 + reasons,
            TestResult::hint("What to do", advice),
        );
    }

    /// Get dashboard summary results
    fn dashboard_results(&self) -> Vec<TestResult> {
        let mut results = self.issue_rows();
        if !self.config_notes.is_empty() {
            results.push(TestResult::info("", ""));
            results.push(TestResult::info("--- Config File ---", ""));
            if self.config_unreadable {
                results.push(TestResult::warning(
                    "Config",
                    "not used: defaults in effect; Save keeps it as .bak",
                ));
            }
            for note in &self.config_notes {
                results.push(TestResult::info("", format!("  {note}")));
            }
        }
        results.push(TestResult::info("", ""));
        results.push(TestResult::info("--- Session ---", ""));
        // Without releases the terminal listener tells taps from autorepeat
        // by their timing alone (and estimates the releases), as the Bounce
        // and Polling views say of their counts too
        let approximate = if self.input_source.has_release_events() {
            ""
        } else {
            " (approximate: no key releases)"
        };

        results.push(TestResult::info(
            "Session Time",
            format!("{:.0}s", self.start_time.elapsed().as_secs_f64()),
        ));

        results.push(TestResult::info(
            "Total Events",
            format!("{}{}", self.total_events, approximate),
        ));

        // Press-only terminal input guesses releases, so how many keys are or
        // were down at once is not known (see RolloverTest)
        results.push(TestResult::info(
            "Keys Down Now",
            if self.input_source.has_release_events() {
                format!("{}", self.keyboard_state.current_rollover())
            } else {
                "n/a (terminal input)".to_string()
            },
        ));
        results.push(TestResult::info(
            "Max Rollover",
            if self.rollover_test.rollover_measurable() {
                self.rollover_test.peak_summary()
            } else {
                "n/a (terminal input)".to_string()
            },
        ));

        if let Some(rate) = self.keyboard_state.global_polling_rate_hz() {
            results.push(TestResult::info(
                "Event Rate",
                format!("{:.1} events/s{}", rate, approximate),
            ));
        }
        if let Some(hz) = self.polling_test.estimated_poll_rate_hz() {
            results.push(TestResult::info(
                "Est. Poll Rate",
                crate::tests::polling::rate_label(hz),
            ));
        }

        results.push(TestResult::info("Layout", self.layout_summary()));

        results.push(TestResult::info("Input", self.input_summary()));
        results.extend(self.keyboard_rows());
        results.extend(self.auto_test.untraced_row());
        if !self.input_path.hotkey_devices.is_empty() {
            results.push(TestResult::info(
                "Hotkeys from",
                self.input_path.hotkey_devices.join(", "),
            ));
        }

        results
    }

    /// The Dashboard's answer: how many issues there are, and the first ones
    fn issue_rows(&self) -> Vec<TestResult> {
        let issues = self.issue_count();
        let complete = self.auto_test.is_complete();
        let checked = self.auto_test.checked_keys();
        let skipped = self.auto_test.skipped_steps().len();
        let run = match skipped {
            0 => "auto test complete".to_string(),
            n => format!("{n} auto-test step(s) skipped"),
        };
        // Warnings are worded as conditions (a sleeping wireless keyboard, a
        // key the laptop does not have): only a Critical finding is red. And
        // no issue is good news only once the keys were checked.
        let issue_status = self.auto_test.verdict_status(&self.findings);
        let mut results = vec![TestResult::new(
            "Issues Found",
            if self.auto_test.is_running() {
                format!("{issues} so far (auto test running)")
            } else if complete && issues == 0 {
                match checked {
                    0 => format!("none, but no key was checked ({run})"),
                    n => format!("none in the {n} keys checked ({run})"),
                }
            } else if complete {
                format!("{issues} ({run})")
            } else if issues == 0 {
                "none yet: press A for the full auto test".to_string()
            } else {
                format!("{issues} (press A for the full auto test)")
            },
            issue_status,
        )];
        const LISTED: usize = 4;
        for finding in self.findings.iter().filter(|f| f.is_issue()).take(LISTED) {
            results.push(TestResult::new(
                format!("  {}", finding.category),
                finding.title.clone(),
                finding.severity.to_status(),
            ));
        }
        if issues > 0 {
            results.push(TestResult::info(
                "",
                match issues.saturating_sub(LISTED) {
                    0 => "  What to do about them: see the Auto view".to_string(),
                    n => format!("  {n} more, and what to do about them: see the Auto view"),
                },
            ));
        }
        results
    }

    /// Get elapsed time formatted
    pub fn elapsed_formatted(&self) -> String {
        let secs = self.start_time.elapsed().as_secs();
        let mins = secs / 60;
        let secs = secs % 60;
        format!("{:02}:{:02}", mins, secs)
    }

    /// The keyboard and what is assumed about it, for the report.
    fn keyboard_info(&self) -> KeyboardInfo {
        let main = self.input_path.main_keyboard(&self.keyboards);
        let mut used: Vec<&KeyboardUse> = self.keyboards.iter().collect();
        used.sort_by_key(|k| {
            let is_main = main.is_some_and(|main| main.id == k.id);
            (!is_main, std::cmp::Reverse(k.presses))
        });
        let devices = used.into_iter().map(DeviceEntry::from).collect();
        KeyboardInfo {
            input_source: self.input_source.name().to_string(),
            devices,
            layout: self.keyboard_layout.name().to_string(),
            layout_source: self.layout_source().to_string(),
            size: self.config.keyboard.size.id().to_string(),
            key_names: self.legend().name.to_string(),
        }
    }

    /// Generate a session report from the tests and the latest findings (see
    /// [`App::refresh_findings`])
    pub fn generate_report(&self) -> SessionReport {
        // Every device a finding may name: not only those typed on
        let path = &self.input_path;
        let ids = self.keyboards.iter().map(|k| &k.id).chain(&path.attached);
        let device_names: Vec<&str> = ids
            .map(|id| &id.name)
            .chain(&self.disconnects.devices)
            .chain(&path.hotkey_devices)
            .chain(&path.unreadable)
            .chain(&path.grabbed)
            .chain(path.held_on.values())
            .map(String::as_str)
            .collect();
        let bounces = self
            .hold_release_test
            .bounce_measurable()
            .then(|| self.hold_release_test.bouncy_keys());
        SessionReport::new(ReportInput {
            start_time: self.start_time,
            total_events: self.total_events,
            max_rollover: self
                .rollover_test
                .rollover_measurable()
                .then(|| self.rollover_test.max_keys()),
            polling_rate_hz: self.polling_test.estimated_poll_rate_hz(),
            keyboard: self.keyboard_info(),
            auto_test: AutoTestInfo::new(&self.auto_test),
            keys: KeyCoverage::new(
                &self.auto_test,
                &self.keyboard_state,
                &self.input_path,
                &self.findings,
                bounces.as_deref(),
            ),
            findings: self
                .findings
                .iter()
                .map(|f| FindingEntry::new(f, &device_names))
                .collect(),
            polling: self.polling_test.get_results(),
            hold_release: self.hold_release_test.get_results(),
            stickiness: self.stickiness_test.get_results(),
            rollover: self.rollover_test.get_results(),
            event_timing: self.event_timing_test.get_results(),
            shortcuts: self.shortcut_test.get_results(),
            virtual_detect: self.virtual_test.get_results(),
            oem_keys: self.oem_test.get_results(),
        })
    }

    /// Write the session report as JSON to `filename` (which must not exist)
    /// and as text next to it, and say so in the status line.
    pub fn export_report(&mut self, filename: &str) -> Result<String, std::io::Error> {
        // The live findings are only refreshed every 500 ms; the file must
        // match what was typed up to the moment of the export
        self.refresh_findings();
        let json_path = std::path::absolute(filename)?;
        let text_path = self.generate_report().save(&json_path)?;
        // The name first: the status line is cut at the end
        let name = |path: Option<&std::ffi::OsStr>| path.unwrap_or_default().display().to_string();
        let msg = format!(
            "Report saved: {} (and .json) in {}",
            name(text_path.file_name()),
            name(text_path.parent().map(|dir| dir.as_os_str())),
        );
        self.saved_reports.push(text_path);
        self.set_status(msg.clone());
        Ok(msg)
    }

    /// Paths of the reports written so far (the text versions).
    pub fn saved_reports(&self) -> &[PathBuf] {
        &self.saved_reports
    }

    /// Count the last key without a name as an FN key, for keyboards whose
    /// FN key sends a code of its own.
    pub fn add_oem_mapping_for_last_unknown(&mut self) {
        let message = match self.oem_test.add_last_unknown_as_fn() {
            Some(key) => {
                // Settings > Save writes the config: keep the key in it
                self.config.oem_keys.add_fn_scancode(key.as_u16());
                format!("{} is FN now. Save it in Settings", key_name(key))
            }
            None if self.input_source != InputSource::Evdev => {
                "n/a: terminals pass on no FN/vendor keys".to_string()
            }
            None => "No unnamed key yet: press your FN key".to_string(),
        };
        self.set_status(message);
    }

    /// Cycle through FN key modes
    pub fn cycle_fn_mode(&mut self) {
        let next_mode = self.oem_test.fn_mode().next();
        self.oem_test.set_fn_mode(next_mode);
        // Settings > Save writes the config: keep the mode in it
        self.config.oem_keys.fn_mode = next_mode;
        self.set_status(format!("FN mode: {}", next_mode.name()));
    }

    /// Clear all OEM key mappings, and the FN keys added in the OEM/FN view
    pub fn clear_oem_mappings(&mut self) {
        self.oem_test.remapper_mut().clear_mappings();
        let added = self.oem_test.forget_added_fn_keys();
        let fn_keys = &mut self.config.oem_keys.fn_scancodes;
        fn_keys.retain(|code| !added.contains(&KeyCode(*code)));
        self.set_status("Key mappings and added FN keys cleared".to_string());
    }

    /// Toggle between dark and light theme
    pub fn toggle_theme(&mut self) {
        self.config.ui.theme = match self.config.ui.theme {
            Theme::Dark => Theme::Light,
            Theme::Light => Theme::Dark,
        };
        self.theme_colors = ThemeColors::from_theme(self.config.ui.theme);
        let name = match self.config.ui.theme {
            Theme::Dark => "Dark",
            Theme::Light => "Light",
        };
        self.set_status(format!("Theme: {}", name));
    }

    /// Build settings items for display in Settings view
    pub fn settings_items(&self) -> Vec<SettingsItem> {
        vec![
            SettingsItem {
                label: "Polling Test Duration (sec)".to_string(),
                value: format!("{}", self.config.polling.test_duration_secs),
                editable: true,
            },
            SettingsItem {
                label: "Stuck Key Threshold (ms)".to_string(),
                value: format!("{}", self.config.stickiness.stuck_threshold_ms),
                editable: true,
            },
            SettingsItem {
                // Shows the window in effect (old configs held 5 ms, raised to 20)
                label: "Bounce: release->press (ms)".to_string(),
                value: format!("{}", self.hold_release_test.bounce_window_ms()),
                editable: true,
            },
            SettingsItem {
                label: "UI Refresh Rate (Hz)".to_string(),
                value: format!("{}", self.config.ui.refresh_rate_hz),
                editable: true,
            },
            SettingsItem {
                label: "Theme".to_string(),
                value: match self.config.ui.theme {
                    Theme::Dark => "Dark".to_string(),
                    Theme::Light => "Light".to_string(),
                },
                editable: true,
            },
            SettingsItem {
                label: "FN Key Mode".to_string(),
                value: self.oem_test.fn_mode().name().to_string(),
                editable: true,
            },
            SettingsItem {
                label: "Warning Duration (sec)".to_string(),
                value: format!("{}", self.config.ui.warning_duration_secs),
                editable: true,
            },
            SettingsItem {
                label: "Keyboard Size".to_string(),
                value: match self.config.keyboard.size {
                    // Short enough for a narrow window
                    FormFactor::Auto => "Auto (from your keys)".to_string(),
                    FormFactor::Pad => "Pad or split half".to_string(),
                    size => size.name().to_string(),
                },
                editable: true,
            },
            SettingsItem {
                label: "Keyboard Layout".to_string(),
                value: match self.config.keyboard.layout.layout() {
                    Some(layout) => layout.name().to_string(),
                    None => format!("Auto: {}", self.keyboard_layout.name()),
                },
                editable: true,
            },
            SettingsItem {
                label: "Key Labels".to_string(),
                value: if self.config.keyboard.legends.is_empty() {
                    format!("Auto: {}", self.legend().name)
                } else {
                    self.legend().name.to_string()
                },
                editable: true,
            },
        ]
    }

    /// Adjust the currently selected setting up or down
    pub fn adjust_setting(&mut self, increase: bool) {
        match self.settings_selected {
            0 => {
                // Polling duration
                if increase {
                    self.config.polling.test_duration_secs = self
                        .config
                        .polling
                        .test_duration_secs
                        .saturating_add(5)
                        .min(POLLING_DURATION_SECS_MAX);
                } else {
                    self.config.polling.test_duration_secs = self
                        .config
                        .polling
                        .test_duration_secs
                        .saturating_sub(5)
                        .max(POLLING_DURATION_SECS_MIN);
                }
                self.polling_test
                    .set_duration_secs(self.config.polling.test_duration_secs);
            }
            1 => {
                // Stuck threshold
                if increase {
                    self.config.stickiness.stuck_threshold_ms = self
                        .config
                        .stickiness
                        .stuck_threshold_ms
                        .saturating_add(250)
                        .min(STUCK_THRESHOLD_MS_MAX);
                } else {
                    self.config.stickiness.stuck_threshold_ms = self
                        .config
                        .stickiness
                        .stuck_threshold_ms
                        .saturating_sub(250)
                        .max(STUCK_THRESHOLD_MS_MIN);
                }
                self.stickiness_test
                    .set_threshold(self.config.stickiness.stuck_threshold_ms);
            }
            2 => {
                // Bounce window, stepped from the value in effect (an old
                // config's 5 ms runs, and is shown, as 20)
                let current = self.hold_release_test.bounce_window_ms();
                let next = if increase {
                    current.saturating_add(1)
                } else {
                    current.saturating_sub(1)
                };
                self.config.hold_release.bounce_window_ms =
                    next.clamp(BOUNCE_WINDOW_MS_MIN, BOUNCE_WINDOW_MS_MAX);
                self.hold_release_test
                    .set_bounce_window_ms(self.config.hold_release.bounce_window_ms);
            }
            3 => {
                // Refresh rate
                if increase {
                    self.config.ui.refresh_rate_hz = self
                        .config
                        .ui
                        .refresh_rate_hz
                        .saturating_add(10)
                        .min(REFRESH_RATE_HZ_MAX);
                } else {
                    self.config.ui.refresh_rate_hz = self
                        .config
                        .ui
                        .refresh_rate_hz
                        .saturating_sub(10)
                        .max(REFRESH_RATE_HZ_MIN);
                }
            }
            4 => {
                // Theme toggle
                self.toggle_theme();
            }
            5 => {
                // FN mode cycle
                self.cycle_fn_mode();
            }
            6 => {
                // Warning duration
                if increase {
                    self.config.ui.warning_duration_secs = self
                        .config
                        .ui
                        .warning_duration_secs
                        .saturating_add(1)
                        .min(WARNING_DURATION_SECS_MAX);
                } else {
                    self.config.ui.warning_duration_secs = self
                        .config
                        .ui
                        .warning_duration_secs
                        .saturating_sub(1)
                        .max(WARNING_DURATION_SECS_MIN);
                }
            }
            7 => {
                self.config.keyboard.size = self.config.keyboard.size.step(increase);
                self.apply_keyboard_config();
            }
            8 => {
                self.config.keyboard.layout = self.config.keyboard.layout.step(increase);
                self.apply_keyboard_config();
            }
            9 => {
                // Auto (no id), then every legend keyboards are sold with
                let ids: Vec<&str> = std::iter::once("")
                    .chain(Legend::printed().map(|l| l.id()))
                    .collect();
                let current = self.config.keyboard.legends.as_str();
                let i = ids.iter().position(|id| *id == current).unwrap_or(0);
                let next = (i + if increase { 1 } else { ids.len() - 1 }) % ids.len();
                self.config.keyboard.legends = ids[next].to_string();
                self.apply_keyboard_config();
            }
            _ => {}
        }
    }

    /// Save current config to disk. A file that could not be loaded is kept
    /// as `config.toml.bak` first: it holds the user's settings and key
    /// mappings, which the defaults in effect would otherwise replace. Once
    /// saved, the file holds the settings in effect, and what was wrong with
    /// it before is no longer said.
    pub fn save_config(&mut self) {
        let path = match self.config_path.clone().map_or_else(config_path, Ok) {
            Ok(path) => path,
            Err(e) => {
                self.set_status(format!("Save failed: {}", e));
                return;
            }
        };
        if self.config_unreadable {
            match self.config.save_to_backing_up(&path) {
                Ok(backup) => {
                    self.config_unreadable = false;
                    self.config_notes.clear();
                    self.set_status(format!(
                        "Config saved; the file that could not be read is kept as {}",
                        backup.display()
                    ));
                }
                Err(e) => {
                    self.set_status(format!("Not saved (could not keep the old file): {}", e))
                }
            }
            return;
        }
        match self.config.save_to(&path) {
            Ok(()) => {
                self.config_notes.clear();
                self.set_status("Config saved".to_string());
            }
            Err(e) => self.set_status(format!("Save failed: {}", e)),
        }
    }

    /// Get shortcut overlay info if one should be displayed
    pub fn shortcut_overlay(&self) -> Option<(&str, Option<&str>)> {
        if let (Some(combo), Some(time)) = (&self.last_shortcut_combo, self.last_shortcut_time) {
            let duration = self.config.ui.warning_duration_secs as u64;
            if time.elapsed().as_secs() < duration {
                return Some((combo.as_str(), self.last_shortcut_desc.as_deref()));
            }
        }
        None
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new(Config::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyboard::{main_keyboard, KeyCode, KeyEvent, KeyEventType};
    use crate::tests::ResultStatus;
    use crate::tests::{KeyboardTest, Severity};
    use std::time::Instant;

    fn press(key: u16, delta_us: u64) -> KeyEvent {
        KeyEvent::new(KeyCode(key), KeyEventType::Press, Instant::now(), delta_us)
    }

    fn release(key: u16, delta_us: u64) -> KeyEvent {
        KeyEvent::new(
            KeyCode(key),
            KeyEventType::Release,
            Instant::now(),
            delta_us,
        )
    }

    #[test]
    fn app_new_default_state() {
        let app = App::default();
        assert_eq!(app.view, AppView::Dashboard);
        assert_eq!(app.state, AppState::Running);
        assert_eq!(app.total_events, 0);
        assert!(app.shortcuts_enabled);
    }

    #[test]
    fn app_process_event_distributes_to_all_tests() {
        let mut app = App::default();

        // Send a key press through the whole pipeline
        app.process_event(&press(30, 1000)); // Key 'A'
        assert_eq!(app.total_events, 1);

        // Verify it reached the keyboard state tracker
        assert_eq!(app.keyboard_state.current_rollover(), 1);

        // Verify it reached the rollover test
        assert_eq!(app.rollover_test.current_count(), 1);

        // Send release
        app.process_event(&release(30, 1000));
        assert_eq!(app.total_events, 2);
        assert_eq!(app.keyboard_state.current_rollover(), 0);
    }

    #[test]
    fn app_paused_ignores_events() {
        let mut app = App::default();
        app.toggle_pause();
        assert_eq!(app.state, AppState::Paused);

        app.process_event(&press(30, 1000));
        assert_eq!(app.total_events, 0); // Event ignored
    }

    #[test]
    fn app_resume_accepts_events() {
        let mut app = App::default();
        app.toggle_pause();
        app.toggle_pause(); // Resume
        assert_eq!(app.state, AppState::Running);

        app.process_event(&press(30, 1000));
        assert_eq!(app.total_events, 1);
    }

    #[test]
    fn app_reset_all_clears_state() {
        let mut app = App::default();
        app.process_event(&press(30, 1000));
        app.process_event(&press(31, 1000));
        app.process_event(&release(30, 1000));
        app.process_event(&release(31, 1000));
        assert_eq!(app.total_events, 4);

        app.reset_all();
        assert_eq!(app.total_events, 0);
        assert_eq!(app.keyboard_state.current_rollover(), 0);
        assert_eq!(app.keyboard_state.max_rollover(), 0);
    }

    #[test]
    fn app_view_navigation() {
        let mut app = App::default();
        assert_eq!(app.view, AppView::Dashboard);

        app.next_view();
        assert_eq!(app.view, AppView::PollingRate);

        app.next_view();
        assert_eq!(app.view, AppView::HoldRelease);

        app.prev_view();
        assert_eq!(app.view, AppView::PollingRate);
    }

    #[test]
    fn app_view_navigation_wraps() {
        let mut app = App::default();
        app.prev_view(); // Wrap from Dashboard to Help
        assert_eq!(app.view, AppView::Help);

        app.next_view(); // Wrap from Help to Dashboard
        assert_eq!(app.view, AppView::Dashboard);
    }

    #[test]
    fn app_quit() {
        let mut app = App::default();
        app.quit();
        assert_eq!(app.state, AppState::Quitting);
    }

    #[test]
    fn app_multi_key_rollover_tracking() {
        let mut app = App::default();

        // Press 4 keys simultaneously
        app.process_event(&press(30, 1000)); // A
        app.process_event(&press(31, 1000)); // S
        app.process_event(&press(32, 1000)); // D
        app.process_event(&press(33, 1000)); // F

        assert_eq!(app.keyboard_state.max_rollover(), 4);
        assert_eq!(app.rollover_test.max_rollover(), 4);

        // Release all
        app.process_event(&release(30, 1000));
        app.process_event(&release(31, 1000));
        app.process_event(&release(32, 1000));
        app.process_event(&release(33, 1000));

        assert_eq!(app.keyboard_state.current_rollover(), 0);
        assert_eq!(app.keyboard_state.max_rollover(), 4); // Max preserved
    }

    #[test]
    fn app_event_timing_receives_events() {
        let mut app = App::default();

        app.process_event(&press(30, 5000)); // 5ms interval
        app.process_event(&press(31, 3000)); // 3ms interval

        let results = app.event_timing_test.get_results();
        // Should have results (at least headers + samples)
        assert!(!results.is_empty());
    }

    #[test]
    fn app_generate_report_includes_all_tests() {
        let mut app = App::default();
        app.process_event(&press(30, 1000));
        app.process_event(&release(30, 1000));

        let report = app.generate_report();
        assert_eq!(report.summary.total_events, 2);

        // Report should have entries for all 8 tests
        // (they may be empty if no relevant events occurred for that test type)
        let json = report.to_json().expect("Failed to serialize");
        assert!(json.contains("\"polling\""));
        assert!(json.contains("\"hold_release\""));
        assert!(json.contains("\"stickiness\""));
        assert!(json.contains("\"rollover\""));
        assert!(json.contains("\"event_timing\""));
        assert!(json.contains("\"shortcuts\""));
        assert!(json.contains("\"virtual_detect\""));
        assert!(json.contains("\"oem_keys\""));
    }

    #[test]
    fn app_reset_current_only_resets_active_view() {
        let mut app = App::default();

        // Process events
        app.process_event(&press(30, 1000));
        app.process_event(&release(30, 1000));
        assert_eq!(app.total_events, 2);

        // Switch to Rollover view and reset just that test
        app.view = AppView::Rollover;
        app.reset_current();

        // Rollover test should be reset
        assert_eq!(app.rollover_test.max_rollover(), 0);

        // But other tests should retain their state
        assert_eq!(app.total_events, 2); // Total events unchanged
    }

    #[test]
    fn app_toggle_shortcuts() {
        let mut app = App::default();
        assert!(app.shortcuts_enabled);

        app.toggle_shortcuts();
        assert!(!app.shortcuts_enabled);

        app.toggle_shortcuts();
        assert!(app.shortcuts_enabled);
    }

    #[test]
    fn app_status_message() {
        let mut app = App::default();
        assert!(app.status_message.is_none());

        app.set_status("Test message".to_string());
        assert_eq!(app.status_message.as_deref(), Some("Test message"));
        assert!(app.status_time.is_some());
    }

    #[test]
    fn app_shortcut_detection_via_pipeline() {
        let mut app = App::default();
        // A bare Ctrl press only arrives through evdev (or the kitty protocol)
        app.set_input_source(InputSource::Evdev);

        // Press Ctrl (scancode 29 = Left Ctrl)
        app.process_event(&press(29, 1000));
        // Press C (scancode 46 = C)
        app.process_event(&press(46, 1000));

        // Shortcut test should have detected Ctrl+C
        let results = app.shortcut_test.get_results();
        let labels: Vec<&str> = results.iter().map(|r| r.label.as_str()).collect();
        assert!(labels.contains(&"Total Shortcuts"));
    }

    #[test]
    fn app_toggle_theme() {
        let mut app = App::default();
        assert_eq!(app.config.ui.theme, Theme::Dark);

        app.toggle_theme();
        assert_eq!(app.config.ui.theme, Theme::Light);

        app.toggle_theme();
        assert_eq!(app.config.ui.theme, Theme::Dark);
    }

    #[test]
    fn keyboard_settings_apply_at_once_and_wrap_around() {
        let mut app = App::new(Config::default());
        // A plain terminal cannot report every key
        app.set_input_source(InputSource::Evdev);
        let value = |app: &App, i: usize| app.settings_items()[i].value.clone();
        let main_keys = |app: &App| app.auto_test.expected_keys().len();
        assert_eq!(app.settings_items()[7].label, "Keyboard Size");

        app.settings_selected = 7;
        while app.config.keyboard.size != FormFactor::Numpad {
            app.adjust_setting(true);
        }
        assert_eq!(main_keys(&app), 17);
        app.adjust_setting(true);
        assert_eq!(app.config.keyboard.size, FormFactor::Auto);

        app.settings_selected = 8;
        app.adjust_setting(true);
        assert_eq!(value(&app, 8), KeyboardLayout::Ansi.name());
        let ansi = main_keys(&app);
        app.adjust_setting(true);
        assert_eq!(app.keyboard_layout, KeyboardLayout::Iso);
        assert_eq!(main_keys(&app), ansi + 1);

        app.settings_selected = 9;
        app.adjust_setting(true);
        assert_eq!(value(&app, 9), "US");
        app.adjust_setting(false);
        app.adjust_setting(false);
        assert_eq!(value(&app, 9), Legend::printed().last().unwrap().name);
    }

    #[test]
    fn a_layout_the_system_does_not_say_is_learned_or_asked_for() {
        use crate::keyboard::{key_name, TerminalKind::PressOnly};
        let legend = |id| Legend::for_xkb(id).unwrap();
        let mut app = App::new(Config::default());
        app.system_keyboard.configured = false;
        assert!(app.typed_legends().is_empty());
        app.system_keyboard.configured = true;
        app.system_keyboard.legends = vec![legend("us"), legend("de")];
        app.config.keyboard.legends = "fr".to_string();
        let ids: Vec<&str> = app.typed_legends().iter().map(|l| l.id()).collect();
        assert_eq!(ids, ["fr", "us", "de"]);

        // Key names follow the one typed on, unless one was chosen
        app.set_input_source(InputSource::TerminalPressOnly);
        app.set_terminal_keys(&TerminalKeys::new(PressOnly, &[legend("de")]));
        assert_eq!(key_name(KeyCode(44)), "Z");
        app.config.keyboard.legends.clear();
        app.set_terminal_keys(&TerminalKeys::new(PressOnly, &[legend("us")]));
        app.set_terminal_keys(&TerminalKeys::new(PressOnly, &[legend("de")]));
        assert_eq!(key_name(KeyCode(44)), "Y");
        Legend::us().activate();

        // A letter of none of them is mentioned
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut listener = crate::keyboard::KeyboardListener::new(tx);
        listener.send_press(crossterm::event::KeyCode::Char('ф'));
        app.set_terminal_keys(listener.terminal_keys());
        let status = app.get_status().unwrap();
        assert!(
            status.contains("'ф'") && status.contains("--legends"),
            "{status}"
        );
        let rows = app.dashboard_results();
        assert!(rows.iter().any(|r| r.label == "Not traced"));
        // Evdev reads the keys themselves
        app.set_input_source(InputSource::Evdev);
        app.set_terminal_keys(listener.terminal_keys());
        let rows = app.dashboard_results();
        assert!(!rows.iter().any(|r| r.label == "Not traced"));
    }

    #[test]
    fn app_settings_items() {
        let app = App::default();
        let items = app.settings_items();
        assert!(items.len() >= 6);
        assert_eq!(items[0].label, "Polling Test Duration (sec)");
        assert_eq!(items[4].label, "Theme");
    }

    #[test]
    fn app_adjust_setting() {
        let mut app = App::default();
        let original = app.config.polling.test_duration_secs;

        app.settings_selected = 0;
        app.adjust_setting(true);
        assert_eq!(app.config.polling.test_duration_secs, original + 5);

        app.adjust_setting(false);
        assert_eq!(app.config.polling.test_duration_secs, original);
    }

    #[test]
    fn app_settings_view() {
        let app = App {
            view: AppView::Settings,
            ..App::default()
        };
        let results = app.current_results();
        assert!(results.is_empty()); // Settings returns empty results (uses settings_items instead)
    }

    fn row(app: &App, label: &str) -> TestResult {
        app.current_results()
            .into_iter()
            .find(|r| r.label == label)
            .unwrap_or_else(|| panic!("no {label:?} row"))
    }

    #[test]
    fn no_issue_is_green_only_once_the_keys_were_checked() {
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        let issues = |app: &mut App| {
            app.view = AppView::Dashboard;
            app.refresh_findings();
            let row = row(app, "Issues Found");
            (row.status, row.value)
        };
        let (status, value) = issues(&mut app);
        assert_eq!(status, ResultStatus::Info, "{value}");
        assert!(value.contains("press A"), "{value}");

        app.start_auto_test();
        let (status, value) = issues(&mut app);
        assert_eq!(status, ResultStatus::Info, "{value}");
        while app.auto_test_running() {
            app.skip_auto_step();
        }
        let (status, value) = issues(&mut app);
        assert_eq!(status, ResultStatus::Info, "{value}");
        assert!(value.contains("no key was checked"), "{value}");

        // A run in which keys did register
        app.start_auto_test();
        app.skip_auto_step();
        app.process_event(&press(30, 0));
        app.process_event(&release(30, 0));
        while app.auto_test_running() {
            app.skip_auto_step();
        }
        let (status, value) = issues(&mut app);
        assert_eq!(status, ResultStatus::Info, "{value}");
        assert_eq!(
            value,
            "none in the 1 keys checked (5 auto-test step(s) skipped)"
        );
    }

    #[test]
    fn the_dashboard_starts_with_the_issues_and_says_how_many_it_leaves_out() {
        let mut app = App::default();
        let finding = |n: usize| Finding {
            severity: crate::tests::Severity::Warning,
            category: "Switch bounce",
            title: format!("title {n}"),
            detail: String::new(),
            advice: String::new(),
            keys: Vec::new(),
        };
        app.findings = (0..6).map(finding).collect();
        let rows = app.current_results();
        assert_eq!(rows[0].label, "Issues Found");
        assert_eq!(rows[4].value, "title 3");
        assert!(rows[5].value.contains("2 more"), "{:?}", rows[5]);
        assert!(rows[5].value.contains("Auto view"), "{:?}", rows[5]);
        app.findings = vec![finding(0)];
        let rows = app.current_results();
        assert!(!rows[2].value.contains("more"), "{:?}", rows[2]);
        assert!(rows[2].value.contains("Auto view"), "{:?}", rows[2]);
    }

    #[test]
    fn test_views_show_the_answer_before_the_explanation() {
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        let first = |app: &mut App, view| {
            app.view = view;
            let rows = app.current_results();
            let explained = rows
                .iter()
                .position(|r| r.label == "--- What This Measures ---")
                .expect("explained");
            assert!(explained >= rows.len() - 6, "{view:?}: {rows:?}");
            assert_eq!(rows[explained - 1].label, "", "{view:?}: {rows:?}");
            assert_ne!(rows.last().unwrap().label, "", "{view:?}: {rows:?}");
            rows[0].label.clone()
        };
        for view in AppView::all().iter().copied() {
            if App::test_index_for_view(view).is_some() {
                first(&mut app, view);
            }
        }
        for source in [InputSource::Evdev, InputSource::TerminalPressOnly] {
            app.set_input_source(source);
            assert_eq!(first(&mut app, AppView::HoldRelease), "Bounces Detected");
            assert_eq!(first(&mut app, AppView::Stickiness), "Stuck Keys");
        }
    }

    #[test]
    fn a_long_status_message_stays_up_longer() {
        assert_eq!(reading_time("Paused"), Duration::from_secs(3));
        assert!(reading_time(&"x".repeat(100)) >= Duration::from_secs(5));
    }

    #[test]
    fn app_shortcut_overlay_timeout() {
        let app = App::default();
        // No shortcut detected yet
        assert!(app.shortcut_overlay().is_none());
    }

    /// An instant `ago` in the past (falls back to now on a freshly booted clock).
    fn ago(ago: Duration) -> Instant {
        Instant::now().checked_sub(ago).unwrap_or_else(Instant::now)
    }

    fn event_at(key: u16, kind: KeyEventType, at: Instant) -> KeyEvent {
        KeyEvent::new(KeyCode(key), kind, at, 1000)
    }

    /// Run the auto test (with real releases) up to `step`.
    fn app_at_auto_step(step: StepKind) -> App {
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        app.start_auto_test();
        app.tick();
        while app.auto_test.current_step() != Some(step) {
            app.skip_auto_step();
            app.tick();
        }
        app
    }

    #[test]
    fn stuck_threshold_relaxed_for_hold_and_rollover_steps() {
        let configured = Duration::from_millis(Config::default().stickiness.stuck_threshold_ms);
        let relaxed = Duration::from_millis(HOLD_STEP_STUCK_THRESHOLD_MS);

        let mut app = app_at_auto_step(StepKind::Sweep);
        assert_eq!(app.stickiness_test.threshold(), configured);

        app.skip_auto_step();
        app.tick();
        assert_eq!(app.auto_test.current_step(), Some(StepKind::Hold));
        assert_eq!(app.stickiness_test.threshold(), relaxed);

        // Hold -> Rollover must keep the relaxed threshold: the user is asked
        // to hold as many keys as possible, which takes a few seconds.
        app.skip_auto_step();
        app.tick();
        assert_eq!(app.auto_test.current_step(), Some(StepKind::Rollover));
        assert_eq!(app.stickiness_test.threshold(), relaxed);

        app.skip_auto_step();
        app.tick();
        assert_eq!(app.auto_test.current_step(), Some(StepKind::RapidTap));
        assert_eq!(app.stickiness_test.threshold(), configured);
    }

    #[test]
    fn stuck_threshold_restored_when_aborted_during_rollover() {
        let mut app = app_at_auto_step(StepKind::Rollover);
        app.abort_auto_test();
        assert_eq!(
            app.stickiness_test.threshold(),
            Duration::from_millis(app.config.stickiness.stuck_threshold_ms)
        );
    }

    #[test]
    fn stuck_threshold_for_step_policy() {
        assert_eq!(stuck_threshold_for_step(None, 2000), 2000);
        assert_eq!(stuck_threshold_for_step(Some(StepKind::Sweep), 2000), 2000);
        assert_eq!(
            stuck_threshold_for_step(Some(StepKind::Hold), 2000),
            HOLD_STEP_STUCK_THRESHOLD_MS
        );
        assert_eq!(
            stuck_threshold_for_step(Some(StepKind::Rollover), 2000),
            HOLD_STEP_STUCK_THRESHOLD_MS
        );
        // A user threshold above the relaxed one is never lowered
        assert_eq!(
            stuck_threshold_for_step(Some(StepKind::Rollover), 30_000),
            30_000
        );
    }

    #[test]
    fn rollover_step_long_hold_is_not_flagged() {
        // The user takes 3 s to get 6 keys down, then lets go.
        let mut app = app_at_auto_step(StepKind::Rollover);
        let t0 = ago(Duration::from_secs(3));
        for key in 30..36 {
            app.process_event(&event_at(key, KeyEventType::Press, t0));
        }
        app.tick();
        assert!(app.stickiness_test.flagged_keys().is_empty());
        assert!(app.stickiness_test.stuck_keys().is_empty());
        for key in 30..36 {
            app.process_event(&event_at(key, KeyEventType::Release, Instant::now()));
        }
        app.tick();
        assert!(app.stickiness_test.stuck_keys().is_empty());
    }

    #[test]
    fn key_still_down_after_rollover_step_is_stuck() {
        // A key that never comes back up is still caught once the step is over.
        let mut app = app_at_auto_step(StepKind::Rollover);
        app.process_event(&event_at(
            30,
            KeyEventType::Press,
            ago(Duration::from_secs(3)),
        ));
        app.skip_auto_step();
        app.tick();
        assert_eq!(app.auto_test.current_step(), Some(StepKind::RapidTap));
        let stuck: Vec<KeyCode> = app
            .stickiness_test
            .stuck_keys()
            .iter()
            .map(|(k, _)| *k)
            .collect();
        assert_eq!(stuck, vec![KeyCode(30)]);
    }

    #[test]
    fn release_during_pause_is_not_lost() {
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        // Down for 1 s (below the 2 s threshold) when Space pauses the app
        app.process_event(&event_at(
            30,
            KeyEventType::Press,
            ago(Duration::from_secs(1)),
        ));
        app.toggle_pause();
        // Key released while paused (e.g. the user lets go after pausing)
        app.process_event(&event_at(30, KeyEventType::Release, Instant::now()));
        app.toggle_pause();
        // Time passing after the resume, simulated with a shorter threshold:
        // a key the tests still thought was down would now be flagged.
        app.stickiness_test.set_threshold(250);
        app.tick();

        assert_eq!(app.keyboard_state.current_rollover(), 0);
        assert_eq!(app.rollover_test.current_count(), 0);
        assert!(app.stickiness_test.held_keys().is_empty());
        assert!(app.stickiness_test.flagged_keys().is_empty());
        assert!(app.stickiness_test.stuck_keys().is_empty());
    }

    #[test]
    fn pause_still_ignores_new_keystrokes() {
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        app.toggle_pause();
        app.process_event(&press(30, 1000));
        app.process_event(&release(30, 1000));
        // A release for a key the tests never saw go down is not recorded
        app.process_event(&release(31, 1000));
        assert_eq!(app.total_events, 0);
        assert_eq!(app.keyboard_state.total_events(), 0);
    }

    #[test]
    fn key_held_through_pause_is_still_detected_as_stuck() {
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        app.process_event(&event_at(
            30,
            KeyEventType::Press,
            ago(Duration::from_secs(3)),
        ));
        app.toggle_pause();
        app.toggle_pause();
        app.tick();
        assert_eq!(app.stickiness_test.stuck_keys().len(), 1);
    }

    #[test]
    fn stuck_threshold_setting_is_bounded() {
        // Settings view uses the same bounds a loaded config is clamped to
        let mut app = App {
            settings_selected: 1,
            ..App::default()
        };
        app.config.stickiness.stuck_threshold_ms = STUCK_THRESHOLD_MS_MAX;
        app.adjust_setting(true);
        assert_eq!(
            app.config.stickiness.stuck_threshold_ms,
            STUCK_THRESHOLD_MS_MAX
        );
        assert_eq!(
            app.stickiness_test.threshold(),
            Duration::from_millis(STUCK_THRESHOLD_MS_MAX)
        );

        app.config.stickiness.stuck_threshold_ms = STUCK_THRESHOLD_MS_MIN;
        app.adjust_setting(false);
        assert_eq!(
            app.config.stickiness.stuck_threshold_ms,
            STUCK_THRESHOLD_MS_MIN
        );
    }

    #[test]
    fn one_unplug_of_a_multi_node_keyboard_is_one_disconnect() {
        let mut app = App::default();
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        // Keyboard, consumer-control and NKRO nodes vanish together
        app.keyboard_disconnected_at("Gaming Keyboard", ms(0));
        app.keyboard_disconnected_at("Gaming Keyboard Consumer Control", ms(3));
        app.keyboard_disconnected_at("Gaming Keyboard", ms(20));
        assert_eq!(app.keyboard_disconnects(), 1);
        // It comes back and drops out again: a second disconnect
        app.keyboard_connected();
        app.keyboard_disconnected_at("Gaming Keyboard", ms(900));
        assert_eq!(app.keyboard_disconnects(), 2);
        // A later, separate drop without a reconnect seen in between
        app.keyboard_disconnected_at("Gaming Keyboard", ms(10_000));
        assert_eq!(app.keyboard_disconnects(), 3);
        // Each device is named once
        let connection = app
            .findings
            .iter()
            .find(|f| f.category == "Connection")
            .unwrap();
        assert!(connection.title.contains("3 time(s)"));
        assert!(connection
            .detail
            .starts_with("Gaming Keyboard, Gaming Keyboard Consumer Control. "));
    }

    #[test]
    fn keys_typed_as_the_auto_test_ends_stay_test_input() {
        let mut app = app_at_auto_step(StepKind::RapidTap);
        assert!(!app.auto_test_just_ended());
        assert!(!app.auto_result_pending());
        app.abort_auto_test();
        let ended = app.auto_test.finished_at().unwrap();
        let ms = |n: u64| ended + Duration::from_millis(n);
        assert!(app.auto_result_pending());
        assert!(app.auto_test_just_ended_at(ms(100)));
        // The user keeps tapping for a while after the step ends
        for t in [80, 240, 400, 560] {
            app.process_event(&event_at(30, KeyEventType::Press, ms(t)));
            app.process_event(&event_at(30, KeyEventType::Release, ms(t + 40)));
        }
        assert!(app.auto_test_just_ended_at(ms(560) + AFTER_RUN_GRACE - Duration::from_millis(1)));
        // Once the keyboard has been quiet for the grace period Enter may
        // dismiss the result; until then every plain key is test input
        assert!(!app.auto_test_just_ended_at(ms(560) + AFTER_RUN_GRACE));
        assert!(app.auto_result_pending());

        // A run that ends while nobody is typing lets Enter dismiss it after
        // the grace period, and a fresh app has no run to protect
        let mut app = app_at_auto_step(StepKind::Sweep);
        app.abort_auto_test();
        let ended = app.auto_test.finished_at().unwrap();
        assert!(!app.auto_test_just_ended_at(ended + AFTER_RUN_GRACE));
        assert!(!App::default().auto_test_just_ended());
        assert!(!App::default().auto_result_pending());
    }

    #[test]
    fn the_result_of_a_run_keeps_keys_as_test_input_until_dismissed() {
        // A disconnect stops the sweep; the user waits for the keyboard to
        // come back and goes on with the sweep: pausing must not turn plain
        // keys into commands (q quits, r wipes the run)
        let mut app = app_at_auto_step(StepKind::Sweep);
        app.keyboard_disconnected("USB Keyboard");
        app.abort_auto_test();
        let ended = app.auto_test.finished_at().unwrap();
        let ms = |n: u64| ended + Duration::from_millis(n);
        app.tick();
        assert!(app.auto_result_pending());
        // Going on after 10 s: Enter right after another key is typing too
        for t in [10_000, 10_400, 10_900] {
            app.process_event(&event_at(31, KeyEventType::Press, ms(t)));
            app.process_event(&event_at(31, KeyEventType::Release, ms(t + 60)));
        }
        assert!(app.auto_result_pending());
        assert!(app.auto_test_just_ended_at(ms(11_500)));
        // Enter itself is not typing: pressing it again does not delay it
        app.process_event(&event_at(28, KeyEventType::Press, ms(13_000)));
        assert!(!app.auto_test_just_ended_at(ms(13_010)));
        // The Auto view says how to get the commands back
        app.view = AppView::AutoTest;
        assert!(app
            .current_results()
            .iter()
            .any(|r| r.label == "Keys" && r.value == AFTER_RUN_HINT));

        app.dismiss_auto_result();
        assert!(!app.auto_result_pending());
        assert!(!app
            .current_results()
            .iter()
            .any(|r| r.value == AFTER_RUN_HINT));
        // Single keys are commands for the rest of the session: typing later
        // (in a test view, then Tab; t, t on the Dashboard) does not make the
        // next key test input again
        for t in [20_000, 20_150, 20_300] {
            app.process_event(&event_at(20, KeyEventType::Press, ms(t)));
        }
        assert!(!app.auto_test_just_ended_at(ms(20_400)));
        assert!(!app.auto_result_pending());

        // A new run brings it back for its own end; resetting the run ends it
        app.start_auto_test();
        app.abort_auto_test();
        assert!(app.auto_result_pending());
        assert!(app.auto_test_just_ended());
        app.view = AppView::AutoTest;
        app.reset_current();
        assert!(!app.auto_result_pending());
    }

    #[test]
    fn resets_keep_a_jammed_key_down() {
        // Backspace jammed 5 s ago; "potentially stuck" makes the user reset
        // to re-check. The key sends no new press, so it must not vanish.
        let jammed = || {
            let mut app = App::default();
            app.set_input_source(InputSource::Evdev);
            app.process_event(&event_at(
                14,
                KeyEventType::Press,
                ago(Duration::from_secs(5)),
            ));
            app.process_event(&press(30, 1000));
            app.process_event(&release(30, 1000));
            app.tick();
            app
        };
        let stuck = |app: &App| -> Vec<KeyCode> {
            app.stickiness_test
                .stuck_keys()
                .iter()
                .map(|(k, _)| *k)
                .collect()
        };

        let mut app = jammed();
        app.reset_all();
        assert_eq!(stuck(&app), vec![KeyCode(14)]);
        assert_eq!(app.keyboard_state.pressed_keys(), &[KeyCode(14)]);
        assert_eq!(app.rollover_test.current_count(), 1);
        app.refresh_findings();
        assert!(app.findings.iter().any(|f| f.category == "Stuck key"));
        // ...and an auto test started after it still knows the key is down
        app.start_auto_test();
        assert_eq!(stuck(&app), vec![KeyCode(14)]);

        // Ctrl+R in the Sticky view
        let mut app = jammed();
        app.view = AppView::Stickiness;
        app.reset_current();
        assert_eq!(stuck(&app), vec![KeyCode(14)]);
        // Released keys are forgotten as before
        assert_eq!(app.stickiness_test.held_keys().len(), 1);

        // Ctrl+R in the NKRO view keeps the current count right
        let mut app = jammed();
        app.view = AppView::Rollover;
        app.reset_current();
        assert_eq!(app.rollover_test.current_count(), 1);
        assert_eq!(app.rollover_test.max_rollover(), 1);
    }

    #[test]
    fn the_reset_keystroke_is_kept_from_the_cleared_test_only() {
        use KeyEventType::{Press, Release};
        let ctrl_r = [KeyCode(19), KeyCode(29), KeyCode(97)];
        let now = Instant::now();
        let ms = |n: i64| {
            if n < 0 {
                now - Duration::from_millis(n.unsigned_abs())
            } else {
                now + Duration::from_millis(n as u64)
            }
        };
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        app.view = AppView::Rollover;
        app.process_event(&event_at(29, Press, ms(-300)));
        app.reset_current_on_chord_at(&ctrl_r, now);
        // The R press, read after the command
        app.process_event(&event_at(19, Press, ms(-20)));
        assert_eq!(app.rollover_test.current_count(), 0);
        // Tests that were not cleared see the keystroke as before
        assert_eq!(app.stickiness_test.held_keys().len(), 2);
        app.process_event(&event_at(19, Release, ms(60)));
        app.process_event(&event_at(29, Release, ms(80)));
        assert_eq!(app.rollover_test.max_rollover(), 0);
        // The same keys pressed again later are test input
        app.process_event(&event_at(29, Press, ms(400)));
        app.process_event(&event_at(19, Press, ms(450)));
        assert_eq!(app.rollover_test.peak_summary(), "1 + 1 modifier(s)");

        // The release of the keystroke's Ctrl never arrives (the terminal
        // lost focus): the next Ctrl keystroke is test input, release and all
        let mut app = App::default();
        app.set_input_source(InputSource::TerminalWithRelease);
        app.view = AppView::Stickiness;
        app.process_event(&event_at(29, Press, ms(-300)));
        app.reset_current_on_chord_at(&ctrl_r, now);
        app.process_event(&event_at(19, Press, ms(-20)));
        app.process_event(&event_at(19, Release, ms(60)));
        app.process_event(&event_at(29, Press, ms(5_000)));
        assert_eq!(app.stickiness_test.held_keys().len(), 1);
        app.process_event(&event_at(29, Release, ms(5_100)));
        assert!(app.stickiness_test.held_keys().is_empty());

        // Press-only input: the R press and its synthesized release
        let mut app = App::default();
        app.set_input_source(InputSource::TerminalPressOnly);
        app.view = AppView::Stickiness;
        app.reset_current_on_chord_at(&ctrl_r, now);
        app.process_event(&event_at(19, Press, ms(-1)));
        app.process_event(&event_at(19, Release, ms(749)));
        assert!(app.stickiness_test.held_keys().is_empty());
        assert_eq!(
            app.current_results()
                .iter()
                .find(|r| r.label == "Keys Tested")
                .map(|r| r.value.clone()),
            Some("0".to_string())
        );
    }

    #[test]
    fn only_a_chord_key_pressed_for_the_command_is_part_of_it() {
        let chord = [KeyCode(19), KeyCode(29), KeyCode(97)];
        let now = Instant::now();
        let stuck_after = Duration::from_millis(2000);
        let down_for = |ms: u64| now - Duration::from_millis(ms);
        // Ctrl pressed for the command, even slowly
        assert!(held_for_chord(
            KeyCode(29),
            down_for(300),
            &chord,
            now,
            stuck_after
        ));
        assert!(held_for_chord(
            KeyCode(97),
            down_for(1900),
            &chord,
            now,
            stuck_after
        ));
        // A key that is no part of it, or a Ctrl jammed past the threshold
        assert!(!held_for_chord(
            KeyCode(30),
            down_for(300),
            &chord,
            now,
            stuck_after
        ));
        assert!(!held_for_chord(
            KeyCode(29),
            down_for(5000),
            &chord,
            now,
            stuck_after
        ));
        // No keystroke (Reset from code, the auto test starting)
        assert!(!held_for_chord(
            KeyCode(29),
            down_for(300),
            &[],
            now,
            stuck_after
        ));
    }

    #[test]
    fn fn_mode_changes_reach_the_saved_config() {
        let mut app = App::default();
        let before = app.config.oem_keys.fn_mode;
        app.settings_selected = 5;
        app.adjust_setting(true);
        assert_ne!(app.oem_test.fn_mode(), before);
        assert_eq!(app.config.oem_keys.fn_mode, app.oem_test.fn_mode());
        // 'f' in the OEM/FN view cycles the same way
        app.cycle_fn_mode();
        assert_eq!(app.config.oem_keys.fn_mode, app.oem_test.fn_mode());
    }

    #[test]
    fn unreadable_config_is_announced_and_kept_on_save() {
        // A hand-edited file with a lowercase theme does not parse: the app
        // runs on defaults. Saving after fixing the theme in Settings must
        // not silently replace the user's key mappings.
        let dir = std::env::temp_dir().join(format!("kt-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let original = "[ui]\ntheme = \"light\"\n[oem_keys]\nkey_mappings = [[148, 125]]\n";
        std::fs::write(&path, original).unwrap();
        let load = Config::load_reporting_from(&path);
        let mut app = App::new(load.config.clone());
        app.set_config_load(&load);
        assert!(app.get_status().unwrap().contains("not used"));
        assert_eq!(app.config_notes().len(), 1);
        let dash = app.current_results();
        let row = dash
            .iter()
            .find(|r| r.label == "Config")
            .expect("config row");
        assert_eq!(row.status, crate::tests::ResultStatus::Warning);

        app.toggle_theme();
        app.save_config();
        assert!(
            app.get_status().unwrap().contains(".bak"),
            "{:?}",
            app.get_status()
        );
        let backup = dir.join("config.toml.bak");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
        assert_eq!(Config::load_from(&path).unwrap().ui.theme, Theme::Light);
        assert!(app.config_notes().is_empty());
        // The next save is an ordinary one (the backup is not overwritten)
        app.save_config();
        assert_eq!(app.get_status(), Some("Config saved"));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
        let _ = std::fs::remove_dir_all(&dir);

        // A healthy file: no notes, no Config rows
        let app = App::default();
        assert!(app.config_notes().is_empty());
        assert!(!app.current_results().iter().any(|r| r.label == "Config"));
    }

    #[test]
    fn a_config_file_that_was_saved_is_no_longer_called_missing_or_unusable() {
        let dir = std::env::temp_dir().join(format!("kt-config-saved-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("keyboard.toml");
        for contents in [None, Some("[ui]\nrefresh_rate_hz = 0\n")] {
            let _ = std::fs::remove_file(&path);
            if let Some(contents) = contents {
                std::fs::write(&path, contents).unwrap();
            }
            let load = Config::load_reporting_from(&path);
            let mut app = App::new(load.config.clone());
            app.set_config_load(&load);
            let status = app.get_status().unwrap();
            assert!(status.starts_with("keyboard.toml"), "{status}");
            assert_eq!(app.config_notes().len(), 1);

            // Nothing is written: the note stays
            app.config_path = Some(dir.join("no such folder").join("keyboard.toml"));
            app.save_config();
            assert!(app.get_status().unwrap().contains("Save failed"));
            assert_eq!(app.config_notes().len(), 1);

            app.config_path = Some(path.clone());
            app.save_config();
            assert!(app.config_notes().is_empty(), "{:?}", app.config_notes());
            let rows = app.current_results();
            assert!(!rows.iter().any(|r| r.label.contains("Config File")));
            assert!(Config::load_reporting_from(&path).notes().is_empty());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn polling_duration_and_bounce_window_settings_are_bounded() {
        // Holding an arrow key in the Settings view must not walk a value
        // out of the range a loaded config is clamped to
        let mut app = App {
            settings_selected: 0,
            ..App::default()
        };
        app.config.polling.test_duration_secs = POLLING_DURATION_SECS_MAX;
        app.adjust_setting(true);
        assert_eq!(
            app.config.polling.test_duration_secs,
            POLLING_DURATION_SECS_MAX
        );
        assert_eq!(app.polling_test.duration_secs(), POLLING_DURATION_SECS_MAX);
        app.config.polling.test_duration_secs = POLLING_DURATION_SECS_MIN;
        app.adjust_setting(false);
        assert_eq!(
            app.config.polling.test_duration_secs,
            POLLING_DURATION_SECS_MIN
        );

        app.settings_selected = 2;
        for _ in 0..100 {
            app.adjust_setting(true);
        }
        assert_eq!(
            app.config.hold_release.bounce_window_ms,
            BOUNCE_WINDOW_MS_MAX
        );
        assert_eq!(
            app.hold_release_test.bounce_window_ms(),
            BOUNCE_WINDOW_MS_MAX
        );
        for _ in 0..100 {
            app.adjust_setting(false);
        }
        assert_eq!(
            app.config.hold_release.bounce_window_ms,
            BOUNCE_WINDOW_MS_MIN
        );
        assert_eq!(
            app.hold_release_test.bounce_window_ms(),
            BOUNCE_WINDOW_MS_MIN
        );
        assert_eq!(
            app.settings_items()[2].value,
            BOUNCE_WINDOW_MS_MIN.to_string()
        );
    }

    fn keyboard(name: &str, link: Link) -> KeyboardId {
        KeyboardId {
            name: name.to_string(),
            link,
            ..KeyboardId::default()
        }
    }

    fn source_of(id: &KeyboardId, key: u16, at: Instant, kind: PressKind) -> KeySource {
        KeySource {
            keyboard: id.clone(),
            key: KeyCode(key),
            at,
            kind,
        }
    }

    fn evdev_app() -> App {
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        app
    }

    #[test]
    fn the_keyboard_typed_on_is_named() {
        let laptop = keyboard("Laptop", Link::Internal);
        let k2 = keyboard("K2", Link::Bluetooth);
        let mut app = evdev_app();
        app.input_path.attached = vec![laptop.clone(), k2.clone()];
        let row = |app: &App, label: &str| {
            let rows = app.dashboard_results();
            rows.into_iter().find(|r| r.label == label).map(|r| r.value)
        };
        assert!(row(&app, "Keyboard").unwrap().starts_with("2 connected"));

        let now = Instant::now();
        let pressed = |id, key| source_of(id, key, now, PressKind::Pressed);
        app.note_key_sources(&[pressed(&laptop, 30), pressed(&k2, 30), pressed(&k2, 31)]);
        // A key found down was not typed; one held elsewhere too was
        app.note_key_sources(&[
            source_of(&laptop, 14, now, PressKind::FoundDown),
            source_of(&laptop, 42, now, PressKind::AlsoHeldElsewhere),
        ]);
        app.note_key_sources(&[pressed(&k2, 32), pressed(&k2, 33)]);
        assert_eq!(main_keyboard(&app.keyboards).unwrap().id, k2);
        assert_eq!(app.keyboards.len(), 2);
        assert_eq!(app.input_path.held_on[&KeyCode(14)], "Laptop");
        app.refresh_findings();
        assert_eq!(app.input_path.elsewhere, vec![KeyCode(42)]);
        assert_eq!(app.input_path.last_press, Some(now));
        assert_eq!(row(&app, "Keyboard").unwrap(), "K2 (Bluetooth), 4 presses");
        assert!(row(&app, "Also typed on").unwrap().contains("2 presses"));

        // A run counts anew, without the A that started it, read late
        app.start_auto_test();
        assert!(app.keyboards.is_empty());
        app.note_key_sources(&[pressed(&laptop, 30)]);
        assert!(app.keyboards.is_empty());
        let later = Instant::now();
        app.note_key_sources(&[source_of(&k2, 30, later, PressKind::Pressed)]);
        assert_eq!(app.keyboards.len(), 1);
        app.reset_all();
        assert!(app.keyboards.is_empty());
    }

    #[test]
    fn hotkeys_of_a_driver_are_captured_but_not_judged() {
        // Brightness and the ROG key, released by the driver at once
        let tap = |app: &mut App, key| {
            let now = Instant::now();
            app.process_hotkey(&event_at(key, KeyEventType::Press, now));
            app.process_hotkey(&event_at(key, KeyEventType::Release, now));
        };
        let mut app = evdev_app();
        app.start_auto_test();
        // The idle check hears a lid or power button driver, too
        tap(&mut app, 224);
        while app.auto_test.current_step() != Some(StepKind::Sweep) {
            app.skip_auto_step();
        }
        tap(&mut app, 148);
        tap(&mut app, 148);
        app.refresh_findings();
        assert_eq!(app.issue_count(), 0, "{:?}", app.findings);
        let rows = app.oem_test.get_results();
        for (key, presses) in [("148 (0x094)", "2x "), ("224 (0x0E0)", "1x ")] {
            let row = rows.iter().find(|r| r.label.trim() == key).expect(key);
            assert!(row.value.starts_with(presses), "{}", row.value);
        }
        assert_eq!(app.total_events, 6);
        assert!(app.auto_test.verified_keys().contains(&KeyCode(148)));
        assert!(app.hold_release_test.bouncy_keys().is_empty());
        assert_eq!(app.keyboard_state.total_events(), 0);
        assert_eq!(app.rollover_test.max_keys(), 0);
    }

    #[test]
    fn a_view_says_how_to_measure_what_the_terminal_cannot_show() {
        let mut app = App::new(Config::default());
        app.set_input_source(InputSource::TerminalPressOnly);
        let advice = |app: &mut App, view| {
            app.view = view;
            let rows = app.current_results();
            let at = rows.iter().rposition(|r| r.value == "n/a (terminal input)");
            let at = at.unwrap_or_else(|| panic!("{view:?} shows a result"));
            let next = rows[at + 1..].iter().find(|r| r.label == "What to do");
            next.map(|r| {
                assert!(r.hint, "advice is no result");
                r.value.clone()
            })
        };
        let raw_only = [AppView::PollingRate, AppView::HoldRelease, AppView::OemKeys];
        let releases = [AppView::Stickiness, AppView::Rollover, AppView::Shortcuts];
        let linux = cfg!(target_os = "linux");
        for view in raw_only.into_iter().chain(releases) {
            app.input_path = InputPath {
                no_raw_input: Some(NoRawInput::PermissionDenied { root: false }),
                ..InputPath::default()
            };
            let said = advice(&mut app, view);
            assert_eq!(
                said.is_some(),
                linux || releases.contains(&view),
                "{view:?}"
            );
            assert_eq!(said.is_some_and(|s| s.contains("sudo")), linux, "{view:?}");
            // Over SSH root rights would not help
            app.input_path.remote = true;
            let said = advice(&mut app, view).unwrap_or_default();
            assert!(!said.contains("sudo"), "{view:?}: {said}");
        }
    }

    #[test]
    fn keys_that_only_reach_the_terminal_stop_the_run_and_start_over_there() {
        // Over SSH: the sweep would time out and call every key dead
        let mut app = app_at_auto_step(StepKind::Sweep);
        app.typing_only_in_terminal(InputSource::TerminalPressOnly);
        assert!(!app.auto_test_running());
        // Keys typed on stay test input until the user presses Enter
        assert!(app.auto_result_pending());
        let path = app
            .findings
            .iter()
            .find(|f| f.category == "Input path")
            .expect("an explanation");
        assert!(path.is_issue());
        assert!(!app
            .findings
            .iter()
            .any(|f| f.severity == crate::tests::Severity::Critical));
        // The result is that of the run; the next one reads the terminal
        assert_eq!(app.input_source, InputSource::Evdev);
        app.start_auto_test();
        assert_eq!(app.input_source, InputSource::TerminalPressOnly);
        assert_eq!(app.auto_test.input_source(), InputSource::TerminalPressOnly);
        assert!(app.auto_test_running());
        assert!(app.input_summary().contains("terminal (press only) - "));
    }

    #[test]
    fn the_input_source_follows_the_user() {
        let terminal = InputSource::TerminalPressOnly;
        let mut app = App::default();
        app.set_input_source(terminal);
        app.input_path.no_raw_input = Some(NoRawInput::NoKeyboard);
        app.process_event(&press(30, 0));
        // A keyboard is plugged in and typed on: read it, from scratch
        app.typing_on_devices();
        assert_eq!(app.input_source, InputSource::Evdev);
        assert_eq!(app.input_path.no_raw_input, None);
        assert_eq!(app.total_events, 0);
        assert!(app.keyboard_state.pressed_keys().is_empty());
        // The press that showed it is counted
        let usb = keyboard("USB", Link::Usb);
        let before = Instant::now() - Duration::from_millis(5);
        app.note_key_sources(&[source_of(&usb, 30, before, PressKind::Pressed)]);
        assert_eq!(app.keyboards[0].presses, 1);

        // Not in the middle of a run, nor under its result
        let mut app = App::default();
        app.set_input_source(terminal);
        app.start_auto_test();
        app.typing_on_devices();
        assert!(app.auto_test_running());
        assert_eq!(app.input_source, terminal);
        app.abort_auto_test();
        app.typing_on_devices();
        assert_eq!(app.input_source, terminal);
        app.reset_all();
        assert_eq!(app.input_source, InputSource::Evdev);

        // Back at the keyboard before the change to the terminal was made
        let mut app = evdev_app();
        app.start_auto_test();
        app.typing_only_in_terminal(terminal);
        app.typing_on_devices();
        app.start_auto_test();
        assert_eq!(app.input_source, InputSource::Evdev);
        assert_eq!(app.input_path.no_raw_input, None);
    }

    // ------ Which keyboard's presses count ------

    /// Everything on a 60 % keyboard.
    const SIXTY: [u16; 61] = [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
        26, 27, 43, 58, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 28, 42, 44, 45, 46, 47, 48, 49,
        50, 51, 52, 53, 54, 29, 125, 56, 57, 100, 126, 127, 97,
    ];

    /// An app at the start of the sweep, on an ANSI keyboard, and when.
    fn sweeping_app() -> (App, Instant) {
        let mut config = Config::default();
        config.keyboard.layout = crate::keyboard::LayoutChoice::Ansi;
        config.keyboard.legends = "us".into();
        let mut app = App::new(config);
        app.set_input_source(InputSource::Evdev);
        app.start_auto_test();
        let at = Instant::now() + crate::tests::IDLE_DURATION;
        app.auto_test.tick_at(at);
        assert_eq!(app.auto_test.current_step(), Some(StepKind::Sweep));
        (app, at)
    }

    /// Hold `key` on `keyboard` for a while.
    fn hold_on(app: &mut App, keyboard: &KeyboardId, key: u16, at: Instant, ms: u64) {
        app.note_key_sources(&[source_of(keyboard, key, at, PressKind::Pressed)]);
        app.process_event(&event_at(key, KeyEventType::Press, at));
        let up = at + Duration::from_millis(ms);
        app.process_event(&event_at(key, KeyEventType::Release, up));
    }

    /// Tap the keys, five a second. Returns when the next one would come.
    fn type_on(app: &mut App, keyboard: &KeyboardId, keys: &[u16], mut at: Instant) -> Instant {
        for key in keys {
            at += Duration::from_millis(200);
            hold_on(app, keyboard, *key, at, 60);
        }
        at
    }

    /// Let the sweep run out, tap a few keys for the hold step, and skip the
    /// rest. Returns a time after the run.
    fn end_run(app: &mut App, keyboard: &KeyboardId, at: Instant) -> Instant {
        let ended = at + Duration::from_secs(300);
        app.auto_test.tick_at(ended);
        assert_eq!(app.auto_test.current_step(), Some(StepKind::Hold));
        type_on(app, keyboard, &[30, 48], ended);
        while app.auto_test_running() {
            app.skip_auto_step();
        }
        app.refresh_findings();
        ended + Duration::from_secs(60)
    }

    fn all_but(dead: &[u16]) -> Vec<u16> {
        SIXTY.into_iter().filter(|k| !dead.contains(k)).collect()
    }

    /// The findings of `category`, freshly worked out.
    fn found(app: &mut App, category: &str) -> Vec<Finding> {
        app.refresh_findings();
        let findings = app.findings.iter().filter(|f| f.category == category);
        findings.cloned().collect()
    }

    fn dead_keys(app: &mut App) -> Vec<KeyCode> {
        let dead = found(app, "Dead keys");
        dead.iter().flat_map(|f| f.keys.clone()).collect()
    }

    fn codes(keys: &[u16]) -> Vec<KeyCode> {
        keys.iter().map(|k| KeyCode(*k)).collect()
    }

    #[test]
    fn a_laptop_has_the_grave_key_though_its_f_row_sends_media_keys() {
        let laptop = keyboard("Laptop", Link::Internal);
        let usb = keyboard("Anne Pro 2", Link::Usb);
        // Any keyboard in a virtual machine looks built in
        let guest = keyboard("AT Translated Set 2 keyboard", Link::Internal);
        for (swept, media_keys, dead) in [
            (&laptop, &[224, 225, 190][..], &[41][..]),
            (&usb, &[224, 225, 190], &[]),
            (&guest, &[], &[]),
        ] {
            let (mut app, at) = sweeping_app();
            for key in media_keys {
                app.process_hotkey(&event_at(*key, KeyEventType::Press, at));
            }
            let at = type_on(&mut app, swept, &SIXTY, at);
            end_run(&mut app, swept, at);
            assert_eq!(dead_keys(&mut app), codes(dead));
            assert_eq!(app.issue_count(), dead.len());
        }
    }

    #[test]
    fn f_keys_that_send_media_keys_are_no_sign_of_a_lost_connection() {
        let laptop = keyboard("Laptop", Link::Internal);
        let (mut app, _) = sweeping_app();
        app.config.keyboard.size = FormFactor::Laptop;
        app.apply_keyboard_config();
        app.start_auto_test();
        let at = Instant::now() + crate::tests::IDLE_DURATION;
        app.auto_test.tick_at(at);
        for key in [224, 225, 190] {
            app.process_hotkey(&event_at(key, KeyEventType::Press, at));
        }
        // All but the 0. Then nobody comes back before the sweep ends
        let mut keys = all_but(&[11]);
        keys.extend([41, 111, 103, 105, 106, 108]);
        let at = type_on(&mut app, &laptop, &keys, at);
        app.auto_test.tick_at(at + Duration::from_secs(300));
        assert_eq!(dead_keys(&mut app), codes(&[11]), "{:?}", app.findings);
        assert_eq!(app.issue_count(), 1, "{:?}", app.findings);
    }

    #[test]
    fn a_laptop_with_a_dead_main_block_is_not_taken_for_a_numpad() {
        let laptop = keyboard("Laptop", Link::Internal);
        let (mut app, at) = sweeping_app();
        for key in [224, 225, 190] {
            app.process_hotkey(&event_at(key, KeyEventType::Press, at));
        }
        // Esc, Tab, Backspace, Delete, the arrow keys and the numpad work
        let keys = [
            1, 15, 14, 111, 103, 105, 108, 106, 69, 98, 55, 74, 71, 72, 73, 78, 75, 76, 77, 79, 80,
            81, 96, 82, 83,
        ];
        let at = type_on(&mut app, &laptop, &keys, at);
        let ended = at + Duration::from_secs(300);
        app.auto_test.tick_at(ended);
        type_on(&mut app, &laptop, &[71], ended);
        let missing = found(&mut app, "Not registered");
        let main_block = missing.iter().find(|f| f.keys.contains(&KeyCode(30)));
        assert_eq!(main_block.unwrap().severity, Severity::Warning);
    }

    #[test]
    fn a_dead_key_stays_dead_when_it_is_pressed_on_another_keyboard() {
        let usb = keyboard("Keychron V3", Link::Usb);
        let laptop = keyboard("AT Translated Set 2 keyboard", Link::Internal);
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &usb, &all_but(&[28, 18, 37]), at);
        let after = end_run(&mut app, &usb, at);
        assert_eq!(dead_keys(&mut app), codes(&[18, 37, 28]));
        let issues = app.issue_count();
        let before = app.generate_report();

        // The program asks for Enter and E, which this keyboard cannot send
        let after = type_on(&mut app, &laptop, &[28, 18], after);
        assert_eq!(dead_keys(&mut app), codes(&[18, 37, 28]));
        // Held longer than a key that sticks, too
        hold_on(&mut app, &laptop, 37, after, 5000);
        let after = after + Duration::from_secs(10);
        assert_eq!(dead_keys(&mut app), codes(&[18, 37, 28]));
        assert_eq!(app.issue_count(), issues, "{:?}", app.findings);

        // Nor does the laptop take over by being used more
        let many: Vec<u16> = SIXTY
            .into_iter()
            .chain([71, 72])
            .cycle()
            .take(200)
            .collect();
        let after = type_on(&mut app, &laptop, &many, after);
        assert_eq!(dead_keys(&mut app), codes(&[18, 37, 28]));
        assert_eq!(app.issue_count(), issues, "{:?}", app.findings);
        let rows = app.dashboard_results();
        let row = |label: &str| rows.iter().find(|r| r.label == label).unwrap();
        assert!(row("Keyboard").value.starts_with("Keychron V3"));
        assert!(row("Also typed on").value.contains("AT Translated"));
        let report = app.generate_report();
        assert_eq!(report.keyboard.devices[0].name, "Keychron V3");
        let keys = |report: &crate::report::SessionReport| {
            let mut keys = serde_json::to_value(&report.keys).unwrap();
            // Bounces, holds and presses count for every keyboard
            for key in keys["per_key"].as_array_mut().unwrap() {
                *key = key["code"].take();
            }
            keys
        };
        assert_eq!(keys(&report), keys(&before));
        assert!(!report.summary.result.contains("no issue"));

        // Pressed again on the keyboard itself, a key was only passed over
        type_on(&mut app, &usb, &[37], after);
        assert_eq!(dead_keys(&mut app), codes(&[18, 28]));
    }

    #[test]
    fn every_keyboard_that_was_swept_answers_for_its_keys() {
        // Halves with a receiver each, and a separate numpad
        let left = keyboard("Left", Link::Usb);
        let right = keyboard("Right", Link::Usb);
        let numpad = keyboard("Numpad", Link::Usb);
        let on_right = |k: &u16| {
            let columns = [7..=14, 21..=28, 35..=40, 49..=54, 100..=127];
            columns.iter().any(|c| c.contains(k)) || *k == 43
        };
        let (right_keys, left_keys): (Vec<u16>, Vec<u16>) =
            all_but(&[37, 31]).iter().partition(|k| on_right(k));
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &left, &left_keys, at);
        let at = type_on(&mut app, &right, &right_keys, at);
        let pad = [
            69, 98, 55, 74, 71, 72, 73, 78, 75, 76, 77, 79, 80, 81, 96, 82,
        ];
        let at = type_on(&mut app, &numpad, &pad, at);
        let after = end_run(&mut app, &left, at);
        assert_eq!(dead_keys(&mut app), codes(&[31, 37, 83]));

        // K, S and the numpad's point were only passed over
        let after = type_on(&mut app, &right, &[37], after);
        assert_eq!(dead_keys(&mut app), codes(&[31, 83]));
        let after = type_on(&mut app, &numpad, &[83], after);
        assert_eq!(dead_keys(&mut app), codes(&[31]));
        type_on(&mut app, &left, &[31], after);
        assert_eq!(dead_keys(&mut app), []);
        // The user is told which keyboard those came from, as before
        let two = found(&mut app, "Two keyboards");
        assert_eq!(two[0].severity, Severity::Warning);
        assert!(two[0].detail.contains(" S, "), "{two:?}");
        assert!(two[0].detail.contains("NumpadDot"), "{two:?}");
    }

    #[test]
    fn a_key_registers_where_the_input_does_not_name_the_keyboard() {
        let (mut app, mut at) = sweeping_app();
        for key in all_but(&[37]) {
            at += Duration::from_millis(200);
            app.process_event(&event_at(key, KeyEventType::Press, at));
            let up = at + Duration::from_millis(60);
            app.process_event(&event_at(key, KeyEventType::Release, up));
        }
        let ended = at + Duration::from_secs(300);
        app.auto_test.tick_at(ended);
        let press = |app: &mut App, key, s| {
            let at = ended + Duration::from_secs(s);
            app.process_event(&event_at(key, KeyEventType::Press, at));
            let up = at + Duration::from_millis(60);
            app.process_event(&event_at(key, KeyEventType::Release, up));
        };
        press(&mut app, 30, 1);
        assert_eq!(dead_keys(&mut app), codes(&[37]));
        press(&mut app, 37, 2);
        assert_eq!(dead_keys(&mut app), []);
    }

    #[test]
    fn a_command_given_on_another_keyboard_does_not_make_it_the_one_under_test() {
        // N is dead, so the sweep is skipped with Ctrl+N on the laptop. With
        // K gone as well, neither may be cleared by typing there.
        let usb = keyboard("Keychron V3", Link::Usb);
        let laptop = keyboard("Laptop", Link::Internal);
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &usb, &all_but(&[37, 49]), at);
        type_on(&mut app, &laptop, &[29, 49], at);
        app.skip_auto_step();
        while app.auto_test_running() {
            app.skip_auto_step();
        }
        let missing = |app: &mut App| {
            let found = found(app, "Not registered");
            let found = found.iter().chain(&app.findings).filter(|f| f.is_issue());
            let mut keys: Vec<KeyCode> = found
                .filter(|f| ["Not registered", "Dead keys"].contains(&f.category))
                .flat_map(|f| f.keys.clone())
                .collect();
            keys.dedup();
            keys
        };
        assert!(
            missing(&mut app).contains(&KeyCode(37)),
            "{:?}",
            app.findings
        );
        type_on(&mut app, &laptop, &[37], at + Duration::from_secs(30));
        assert!(
            missing(&mut app).contains(&KeyCode(37)),
            "{:?}",
            app.findings
        );
        // The N of the laptop does not count for the other one, so there is
        // nothing to say about two keyboards
        assert!(missing(&mut app).contains(&KeyCode(49)));
        let two = found(&mut app, "Two keyboards");
        assert!(!two.iter().any(|f| f.is_issue()), "{two:?}");
        let report = app.generate_report();
        let main = &report.keys.sections[0];
        let names = |keys: &[crate::report::KeyEntry]| -> Vec<u16> {
            keys.iter().map(|k| k.code).collect()
        };
        assert_eq!(names(&main.missing), [37, 49], "{main:?}");
        assert!(!names(&main.registered).contains(&49), "{main:?}");
    }

    #[test]
    fn a_sweep_skipped_from_another_keyboard_does_not_mix_two() {
        let usb = keyboard("Keychron V3", Link::Usb);
        let laptop = keyboard("Laptop", Link::Internal);
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &laptop, &[29, 49], at);
        app.skip_auto_step();
        type_on(&mut app, &usb, &[16, 17, 18, 30, 31, 32], at);
        while app.auto_test_running() {
            app.skip_auto_step();
        }
        let two = found(&mut app, "Two keyboards");
        assert!(two.is_empty(), "{two:?}");
        // Its keys count for no keyboard
        assert!(app.auto_test.verified_keys().is_empty());
        let report = app.generate_report();
        let registered = &report.keys.sections[0].registered;
        assert!(!registered.iter().any(|k| [29, 49].contains(&k.code)));
    }

    #[test]
    fn the_keys_that_start_the_run_on_another_keyboard_do_not_pass_dead_ones() {
        // A or Shift is dead, so the run is started with those of the laptop.
        // The terminal may deliver the A before the device is read
        let usb = keyboard("Keychron V3", Link::Usb);
        let laptop = keyboard("Laptop", Link::Internal);
        let sweep_after_start_on = |starter: &KeyboardId, late: bool| {
            let mut config = Config::default();
            config.keyboard.layout = crate::keyboard::LayoutChoice::Ansi;
            config.keyboard.legends = "us".into();
            let mut app = App::new(config);
            app.set_input_source(InputSource::Evdev);
            let down = |app: &mut App, key, at| {
                app.note_key_sources(&[source_of(starter, key, at, PressKind::Pressed)]);
                app.process_event(&event_at(key, KeyEventType::Press, at));
            };
            down(&mut app, 42, Instant::now());
            let a_down = Instant::now();
            if late {
                app.start_auto_test();
                down(&mut app, 30, a_down);
            } else {
                down(&mut app, 30, a_down);
                app.start_auto_test();
            }
            for key in [30, 42] {
                app.process_event(&event_at(key, KeyEventType::Release, Instant::now()));
            }
            let at = Instant::now() + crate::tests::IDLE_DURATION;
            app.auto_test.tick_at(at);
            assert_eq!(app.auto_test.current_step(), Some(StepKind::Sweep));
            (app, at)
        };
        for late in [false, true] {
            for (dead, name) in [(30, "A"), (42, "LeftShift")] {
                let (mut app, at) = sweep_after_start_on(&laptop, late);
                let at = type_on(&mut app, &usb, &all_but(&[dead]), at);
                app.auto_test.tick_at(at + Duration::from_secs(300));
                assert_eq!(dead_keys(&mut app), codes(&[dead]), "read late: {late}");
                let main = &app.generate_report().keys.sections[0];
                assert!(main.missing.iter().any(|k| k.code == dead), "{main:?}");

                // Nor is an Enter there in the sweep a part in it
                let (mut app, at) = sweep_after_start_on(&laptop, late);
                let at = type_on(&mut app, &usb, &all_but(&[dead]), at);
                let at = type_on(&mut app, &laptop, &[28], at);
                app.auto_test.tick_at(at + Duration::from_secs(300));
                assert_eq!(dead_keys(&mut app), codes(&[dead]), "read late: {late}");

                // With one, the laptop answers for its keys
                let (mut app, at) = sweep_after_start_on(&laptop, late);
                let at = type_on(&mut app, &usb, &all_but(&[dead]), at);
                let at = type_on(&mut app, &laptop, &SIXTY[1..13], at);
                app.auto_test.tick_at(at + Duration::from_secs(300));
                let two = found(&mut app, "Two keyboards");
                assert!(two[0].is_issue(), "{two:?}");
                let missing = format!("Not pressed on Keychron V3: {name}.");
                assert!(two[0].detail.contains(&missing), "{two:?}");
            }
            // No word on a keyboard that works, nor on the A that started it
            for (starter, passed_over) in [(&laptop, vec![]), (&usb, vec![30])] {
                let (mut app, at) = sweep_after_start_on(starter, late);
                let at = type_on(&mut app, &usb, &all_but(&passed_over), at);
                app.auto_test.tick_at(at + Duration::from_secs(300));
                app.refresh_findings();
                assert_eq!(app.issue_count(), 0, "{:?}", app.findings);
            }
        }
    }

    #[test]
    fn scrolling_from_another_keyboard_checks_no_keys() {
        let usb = keyboard("Keychron V3", Link::Usb);
        let laptop = keyboard("Laptop", Link::Internal);
        let (mut app, mut at) = sweeping_app();
        at = type_on(&mut app, &usb, &[30, 31, 33], at);
        // Ctrl+D and Ctrl+U before the user came to those keys
        for key in [32, 22, 32, 32, 22, 32, 32] {
            at = type_on(&mut app, &laptop, &[29, key], at);
        }
        let checked = |app: &App| {
            let mut keys: Vec<u16> = app.auto_test.verified_keys().iter().map(|k| k.0).collect();
            keys.sort_unstable();
            keys
        };
        assert_eq!(checked(&app), [30, 31, 33]);
        // They count once they arrive from the keyboard itself
        at = type_on(&mut app, &usb, &[32], at);
        assert_eq!(checked(&app), [30, 31, 32, 33]);
        // Ctrl is dead
        at = type_on(&mut app, &usb, &all_but(&[29]), at);
        type_on(&mut app, &laptop, &[29, 49], at);
        app.skip_auto_step();
        while app.auto_test_running() {
            app.skip_auto_step();
        }
        app.refresh_findings();
        let issues: Vec<&Finding> = app.findings.iter().filter(|f| f.is_issue()).collect();
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].keys, codes(&[29]));

        // A second half of the keyboard that starts with Ctrl is no command
        let right = keyboard("Right half", Link::Usb);
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &usb, &SIXTY[..30], at);
        type_on(&mut app, &right, &[97, 36, 37, 38, 49, 50, 51], at);
        assert_eq!(checked(&app).len(), 30 + 7);
    }

    #[test]
    fn a_jammed_key_is_not_dead_because_another_keyboard_has_it_too() {
        // K is held down by a crumb before the program starts: seen only as
        // held on the USB keyboard, then pressed on the laptop
        let usb = keyboard("Keychron V3", Link::Usb);
        let laptop = keyboard("Laptop", Link::Internal);
        let (mut app, at) = sweeping_app();
        app.note_key_sources(&[source_of(&usb, 37, at, PressKind::FoundDown)]);
        app.process_event(&event_at(37, KeyEventType::Press, at));
        let at = type_on(&mut app, &usb, &all_but(&[37]), at);
        let after = end_run(&mut app, &usb, at);
        assert_eq!(dead_keys(&mut app), []);
        let pressed = source_of(&laptop, 37, after, PressKind::AlsoHeldElsewhere);
        app.note_key_sources(&[pressed]);
        assert_eq!(dead_keys(&mut app), []);
    }

    #[test]
    fn using_another_keyboard_after_a_clean_run_is_no_issue() {
        let usb = keyboard("Keychron V3", Link::Usb);
        let laptop = keyboard("Laptop", Link::Internal);
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &usb, &SIXTY, at);
        let after = end_run(&mut app, &usb, at);
        assert_eq!(app.issue_count(), 0, "{:?}", app.findings);
        // A few commands need no word
        let after = type_on(&mut app, &laptop, &[15; 9], after);
        assert!(found(&mut app, "Two keyboards").is_empty());
        // The checks that go on hear the laptop too, so it is named
        type_on(&mut app, &laptop, &[15; 100], after);
        let two = found(&mut app, "Two keyboards");
        assert_eq!(app.issue_count(), 0, "{:?}", app.findings);
        assert_eq!(two[0].severity, Severity::Info);
        assert!(two[0].detail.contains("Laptop (109 presses)"), "{two:?}");
        assert!(two[0].advice.contains("about Keychron V3"), "{two:?}");

        // Used that much during the run, it is one: what each of the two has
        // got to do with the result is unknown
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &usb, &SIXTY, at);
        let at = type_on(&mut app, &laptop, &[15; 12], at);
        let after = end_run(&mut app, &usb, at);
        type_on(&mut app, &laptop, &[15; 30], after);
        let two = found(&mut app, "Two keyboards");
        assert_eq!(two[0].severity, Severity::Warning);
        assert!(two[0].detail.contains("Laptop (12 presses)"), "{two:?}");
    }

    #[test]
    fn a_keyboard_that_comes_back_does_not_turn_its_silence_into_dead_keys() {
        // It falls silent after 30 keys, and nothing arrives in the steps
        // that follow. The user is back much later, or the battery changed.
        let usb = keyboard("Keychron V3", Link::Usb);
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &usb, &SIXTY[..30], at);
        let ended = at + Duration::from_secs(300);
        app.auto_test.tick_at(ended);
        let mut now = ended;
        while app.auto_test_running() {
            now += Duration::from_secs(30);
            app.auto_test.tick_at(now);
        }
        let silent = |app: &mut App| {
            let connection = found(app, "Connection");
            assert!(connection.iter().all(|f| f.severity == Severity::Warning));
            assert_eq!(app.issue_count(), connection.len());
            assert!(found(app, "Dead keys").is_empty());
            assert!(connection.iter().all(|f| f.title.contains("in the sweep")));
            let detail = connection.first().map_or("", |f| f.detail.as_str());
            detail.split_terminator(", ").count()
        };
        let missing = silent(&mut app);
        assert!(missing > 25, "{missing}");
        // Enter, and then the keys that are left, one after the other
        let mut now = type_on(&mut app, &usb, &[28], now + Duration::from_secs(120));
        assert_eq!(silent(&mut app), missing - 1);
        for key in &SIXTY[30..] {
            now = type_on(&mut app, &usb, &[*key], now);
            assert!(silent(&mut app) < missing);
        }
        assert_eq!(app.issue_count(), 0, "{:?}", app.findings);

        // Half of the board is dead: the user goes on with the hold step
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &usb, &SIXTY[..30], at);
        let after = end_run(&mut app, &usb, at);
        assert!(dead_keys(&mut app).len() > 20, "{:?}", app.findings);
        // and with the commands
        type_on(&mut app, &usb, &[2, 15], after);
        assert!(dead_keys(&mut app).len() > 20, "{:?}", app.findings);
        assert!(found(&mut app, "Connection").is_empty());

        // The laptop's own keyboard does not show that this one was there
        let laptop = keyboard("Laptop", Link::Internal);
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &usb, &SIXTY[..30], at);
        end_run(&mut app, &laptop, at);
        assert_eq!(dead_keys(&mut app), []);
        assert_eq!(found(&mut app, "Connection").len(), 1);
    }

    #[test]
    fn keys_not_reached_when_the_keyboard_went_away_are_not_dead() {
        let k2 = keyboard("K2", Link::Bluetooth);
        let stopped = |disconnected: bool| {
            let (mut app, at) = sweeping_app();
            type_on(&mut app, &k2, &SIXTY[..56], at);
            if disconnected {
                app.keyboard_disconnected("K2");
            }
            app.abort_auto_test();
            app
        };
        let not_tested = |app: &mut App| {
            let keys: Vec<Finding> = found(app, "Not tested");
            keys.iter().any(|f| f.detail.contains("Space"))
        };
        let mut app = stopped(true);
        let missing = found(&mut app, "Not registered");
        assert!(!missing.iter().any(Finding::is_issue), "{missing:?}");
        assert!(not_tested(&mut app), "{:?}", app.findings);
        assert_eq!(app.issue_count(), 1);
        assert!(found(&mut app, "Connection")[0].is_issue());

        // Given up by the user, they do nothing; unplugged later or not
        let mut app = stopped(false);
        for _ in 0..2 {
            assert!(!not_tested(&mut app), "{:?}", app.findings);
            let missing = found(&mut app, "Not registered");
            assert!(missing[0].is_issue() && missing[0].detail.contains("Space"));
            app.keyboard_disconnected("K2");
        }
    }

    #[test]
    fn a_keyboard_unplugged_after_the_sweep_does_not_take_its_verdict_back() {
        // The sweep was skipped with two keys to go, the run stopped later
        let usb = keyboard("Keychron V3", Link::Usb);
        let (mut app, at) = sweeping_app();
        type_on(&mut app, &usb, &all_but(&[37]), at);
        app.skip_auto_step();
        assert_eq!(app.auto_test.current_step(), Some(StepKind::Hold));
        let before = found(&mut app, "Not registered");
        assert!(before
            .iter()
            .any(|f| f.is_issue() && f.detail.contains('K')));
        app.keyboard_disconnected("Keychron V3");
        app.abort_auto_test();
        assert_eq!(found(&mut app, "Not registered"), before);
    }

    #[test]
    fn hotkeys_do_not_break_the_silence_of_the_keyboard_and_are_reported() {
        let usb = keyboard("Keychron V3", Link::Usb);
        let hotkey = |app: &mut App, key, at| {
            app.process_hotkey(&event_at(key, KeyEventType::Press, at));
            app.process_hotkey(&event_at(key, KeyEventType::Release, at));
        };
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &usb, &SIXTY[..10], at);
        hotkey(&mut app, 224, at);
        let at = type_on(&mut app, &usb, &SIXTY[10..30], at);
        // Brightness is turned up as the sweep is about to end
        let sweep = StepKind::Sweep.timeout();
        hotkey(&mut app, 224, at + sweep - Duration::from_secs(5));
        app.view = AppView::AutoTest;
        app.auto_test.tick_at(at + sweep * 3);
        assert_ne!(app.auto_test.current_step(), Some(StepKind::Sweep));
        while app.auto_test_running() {
            app.skip_auto_step();
        }
        assert_eq!(dead_keys(&mut app), []);
        let silent = found(&mut app, "Connection");
        assert!(silent[0].title.contains("after A in"), "{silent:?}");

        // They registered, so the report has them, but no numbers for them
        assert_eq!(found(&mut app, "Other keys")[0].keys, codes(&[224]));
        let report = app.generate_report();
        let other: Vec<u16> = report.keys.other.iter().map(|k| k.code).collect();
        assert_eq!(other, [224]);
        assert_eq!(app.keyboard_state.total_events(), 60);
        assert!(report.to_text().contains("BrightnessDown"));
    }

    /// The Copilot key, pressed on `keyboard`.
    fn copilot_on(app: &mut App, keyboard: &KeyboardId, at: Instant) {
        let ms = |ms| at + Duration::from_millis(ms);
        for (key, after) in [(125, 0), (42, 2), (193, 4)] {
            app.note_key_sources(&[source_of(keyboard, key, ms(after), PressKind::Pressed)]);
            app.process_event(&event_at(key, KeyEventType::Press, ms(after)));
        }
        for (key, after) in [(193, 90), (42, 92), (125, 94)] {
            app.process_event(&event_at(key, KeyEventType::Release, ms(after)));
        }
    }

    #[test]
    fn a_shift_known_from_the_copilot_key_is_not_cleared_on_another_keyboard() {
        let laptop = keyboard("Laptop", Link::Internal);
        let usb = keyboard("Keychron V3", Link::Usb);
        let in_doubt = |app: &mut App| {
            app.refresh_findings();
            let mut issues = app.findings.iter().filter(|f| f.is_issue());
            issues.any(|f| f.keys.contains(&KeyCode(42)))
        };
        // Left Shift is dead. The Copilot key is pressed in the sweep, or
        // only after it.
        for in_sweep in [true, false] {
            let (mut app, mut at) = sweeping_app();
            if in_sweep {
                copilot_on(&mut app, &laptop, at + Duration::from_millis(100));
                at += Duration::from_secs(1);
            }
            // (A laptop has the grave key)
            let at = type_on(&mut app, &laptop, &[41], at);
            let at = type_on(&mut app, &laptop, &all_but(&[42]), at);
            let after = end_run(&mut app, &laptop, at);
            assert!(in_doubt(&mut app), "{:?}", app.findings);
            copilot_on(&mut app, &laptop, after);
            let after = after + Duration::from_secs(1);
            assert!(in_doubt(&mut app), "{:?}", app.findings);
            let after = type_on(&mut app, &usb, &[42, 42], after);
            assert!(in_doubt(&mut app), "{:?}", app.findings);
            // Pressed by itself on the laptop, it works
            type_on(&mut app, &laptop, &[42], after);
            assert!(!in_doubt(&mut app), "{:?}", app.findings);
            assert_eq!(app.issue_count(), 0, "{:?}", app.findings);
        }
    }

    #[test]
    fn a_run_that_heard_only_commands_is_about_no_keyboard() {
        let laptop = keyboard("Laptop", Link::Internal);
        let k2 = keyboard("K2", Link::Bluetooth);
        // Stopped with Ctrl+C in the idle check, and with Ctrl+N at each step
        for skipped in [false, true] {
            let mut app = evdev_app();
            app.start_auto_test();
            let mut at = Instant::now();
            if skipped {
                while app.auto_test_running() {
                    at = type_on(&mut app, &laptop, &[29, 49], at);
                    app.skip_auto_step();
                }
            } else {
                at = type_on(&mut app, &laptop, &[29, 46], at);
                app.abort_auto_test();
            }
            // Then the other keyboard is tried by hand
            type_on(&mut app, &k2, &SIXTY, at);
            assert!(found(&mut app, "Two keyboards").is_empty());
            assert_eq!(app.issue_count(), 0, "{:?}", app.findings);
            let report = app.generate_report();
            assert_eq!(report.keyboard.devices[0].name, "K2");
        }
        // With the steps after the sweep done on it, it is the one under test
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &k2, &[29, 49], at);
        app.skip_auto_step();
        let at = type_on(&mut app, &k2, &[30, 48, 16, 17, 18, 57], at);
        while app.auto_test_running() {
            app.skip_auto_step();
        }
        type_on(&mut app, &laptop, &all_but(&[29, 49]), at);
        let two = found(&mut app, "Two keyboards");
        assert_eq!(app.issue_count(), 0, "{:?}", app.findings);
        assert!(two[0].advice.contains("is about K2"), "{two:?}");
    }

    #[test]
    fn a_few_keys_tried_on_another_keyboard_do_not_break_the_silence() {
        // The keyboard loses its power after 30 keys. The user tries a few
        // on the laptop, and does the other steps there.
        let usb = keyboard("Keychron V3", Link::Usb);
        let laptop = keyboard("Laptop", Link::Internal);
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &usb, &SIXTY[..30], at);
        let at = at + Duration::from_secs(60);
        let at = type_on(&mut app, &laptop, &[57, 28, 30], at);
        end_run(&mut app, &laptop, at);
        assert_eq!(dead_keys(&mut app), []);
        let silent = found(&mut app, "Connection");
        assert!(
            silent[0].title.contains("from Keychron V3 after A in"),
            "{silent:?}"
        );
        assert_eq!(found(&mut app, "Two keyboards").len(), 1);

        // The other half of a keyboard is no such trial: seven keys that are
        // missing on it did not fall silent
        let right = [
            9, 10, 11, 12, 13, 14, 23, 24, 25, 26, 27, 37, 38, 39, 40, 43, 28, 51, 52, 53, 54, 100,
            126, 127, 97,
        ];
        let dead = [8, 21, 22, 35, 36, 49, 50];
        let left = all_but(&[&right[..], &dead].concat());
        let half = keyboard("Right half", Link::Usb);
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &usb, &left, at);
        let at = type_on(&mut app, &half, &right, at);
        let ended = at + Duration::from_secs(300);
        app.auto_test.tick_at(ended);
        type_on(&mut app, &half, &[38], ended);
        assert_eq!(dead_keys(&mut app).len(), dead.len(), "{:?}", app.findings);
    }

    #[test]
    fn a_key_that_came_loose_is_not_dead_because_another_keyboard_has_it_too() {
        // K is down when the run starts, comes up in it and is not pressed
        // again: held long, not dead
        let usb = keyboard("Keychron V3", Link::Usb);
        let laptop = keyboard("Laptop", Link::Internal);
        for jammed_on in [&usb, &laptop] {
            let mut app = evdev_app();
            let down = Instant::now();
            app.note_key_sources(&[source_of(jammed_on, 37, down, PressKind::FoundDown)]);
            app.process_event(&event_at(37, KeyEventType::Press, down));
            app.start_auto_test();
            let at = Instant::now() + crate::tests::IDLE_DURATION;
            app.auto_test.tick_at(at);
            let at = type_on(&mut app, &usb, &all_but(&[37]), at);
            app.process_event(&event_at(37, KeyEventType::Release, at));
            let after = end_run(&mut app, &usb, at);
            // Held down on the laptop, it says nothing about the other one
            let dead = if jammed_on == &usb {
                vec![]
            } else {
                codes(&[37])
            };
            assert_eq!(dead_keys(&mut app), dead, "{:?}", app.findings);
            type_on(&mut app, &laptop, &[37], after);
            assert_eq!(dead_keys(&mut app), dead, "{:?}", app.findings);
        }
    }

    #[test]
    fn keys_that_came_after_the_sweep_are_named() {
        let usb = keyboard("Keychron V3", Link::Usb);
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &usb, &all_but(&[18, 37]), at);
        let after = end_run(&mut app, &usb, at);
        let detail = |app: &mut App| found(app, "Key coverage")[0].detail.clone();
        assert!(!detail(&mut app).contains("not in the sweep"));
        type_on(&mut app, &usb, &[18], after);
        let detail = detail(&mut app);
        assert!(detail.contains("not in the sweep: E."), "{detail}");
    }

    #[test]
    fn a_missing_key_pressed_on_another_keyboard_is_explained() {
        // K was passed over. The same keyboard has another name on its cable.
        let radio = keyboard("K3", Link::Bluetooth);
        let cable = keyboard("Keychron K3", Link::Usb);
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &radio, &all_but(&[37]), at);
        let after = end_run(&mut app, &radio, at);
        let after = type_on(&mut app, &cable, &[30], after);
        assert!(found(&mut app, "Two keyboards").is_empty());
        type_on(&mut app, &cable, &[37], after);
        assert_eq!(dead_keys(&mut app), codes(&[37]));
        let two = found(&mut app, "Two keyboards");
        assert_eq!(two[0].severity, Severity::Info);
        assert!(two[0].detail.ends_with("only there: K."), "{two:?}");
        assert!(two[0].advice.contains("connected another way"), "{two:?}");
    }

    #[test]
    fn a_disconnect_does_not_say_that_the_missing_keys_were_not_pressed() {
        let k2 = keyboard("K2", Link::Bluetooth);
        let (mut app, at) = sweeping_app();
        type_on(&mut app, &k2, &all_but(&[37]), at);
        app.keyboard_disconnected("K2");
        app.abort_auto_test();
        let missing = found(&mut app, "Not tested");
        let missing = missing
            .iter()
            .find(|f| f.keys.contains(&KeyCode(37)))
            .unwrap();
        assert!(!missing.title.contains("not pressed"), "{missing:?}");
        assert!(missing.advice.contains("and you pressed it, is dead"));
    }

    #[test]
    fn print_screen_pressed_for_the_sweep_is_no_shortcut_conflict() {
        const PRINT_SCREEN: u16 = 99;
        let tap = |app: &mut App, key| {
            app.process_event(&press(key, 0));
            app.process_event(&release(key, 0));
        };
        let mut app = app_at_auto_step(StepKind::Sweep);
        tap(&mut app, PRINT_SCREEN);
        assert!(app
            .auto_test
            .verified_keys()
            .contains(&KeyCode(PRINT_SCREEN)));
        app.refresh_findings();
        assert!(!app.findings.iter().any(|f| f.category == "Shortcuts"));
        let rows = app.shortcut_test.get_results();
        assert!(!rows.iter().any(|r| r.status == ResultStatus::Warning));

        // A combination is one, and so is the key at any other time
        app.process_event(&press(29, 0));
        tap(&mut app, 17); // Ctrl+W
        app.process_event(&release(29, 0));
        assert_eq!(app.shortcut_test.conflict_count(), 1);
        let mut app = evdev_app();
        tap(&mut app, PRINT_SCREEN);
        assert_eq!(app.shortcut_test.conflict_count(), 1);
    }

    #[test]
    fn a_keyboard_without_a_main_block_is_told_its_size() {
        const PAD_KEYS: [u16; 17] = [
            71, 72, 73, 75, 76, 77, 79, 80, 81, 82, 83, 96, 98, 55, 74, 78, 69,
        ];
        let usb = keyboard("Numpad", Link::Usb);
        for (keys, dead, size) in [
            (&PAD_KEYS[..], None, "--size numpad"),
            // A pad that sends digits, with and without 0 . Enter
            (&PAD_KEYS[..9], None, "--size pad"),
            (&PAD_KEYS[..12], None, "--size pad"),
            // On a numpad this is dead
            (&PAD_KEYS[1..], Some(71), "--size numpad"),
        ] {
            let (mut app, at) = sweeping_app();
            let at = type_on(&mut app, &usb, keys, at);
            let ended = at + Duration::from_secs(300);
            app.auto_test.tick_at(ended);
            assert_eq!(app.auto_test.current_step(), Some(StepKind::Hold));
            type_on(&mut app, &usb, &keys[..1], ended);
            assert_eq!(
                dead_keys(&mut app),
                codes(&dead.into_iter().collect::<Vec<_>>())
            );
            let advice: Vec<&Finding> = app
                .findings
                .iter()
                .filter(|f| f.advice.contains("--size "))
                .collect();
            assert!(!advice.is_empty());
            assert!(advice.iter().all(|f| f.advice.contains(size)), "{advice:?}");
        }
    }

    #[test]
    fn choosing_a_size_changes_what_the_sweep_expects() {
        let mut config = Config::default();
        config.keyboard.size = FormFactor::Compact40;
        let app = App::new(config.clone());
        assert_eq!(app.auto_test.key_sections().len(), 2);
        config.keyboard.size = FormFactor::Pad;
        let mut app = App::new(config);
        assert_eq!(app.auto_test.coverage(), []);
        // Any of its keys may light up in the drawing
        assert_eq!(app.auto_test.key_sections().len(), 5);
        app.config.keyboard.size = FormFactor::Tkl;
        app.update_key_plan();
        assert_eq!(app.auto_test.coverage().len(), 4);
    }

    #[test]
    fn key_names_stay_those_of_the_layout_typed_on() {
        use crate::keyboard::{key_name, TerminalKind::PressOnly};
        let legend = |id| Legend::for_xkb(id).unwrap();
        let mut app = App::new(Config::default());
        app.system_keyboard.legends = vec![legend("us"), legend("de")];
        app.system_keyboard.configured = true;
        app.set_input_source(InputSource::TerminalPressOnly);
        let mut keys = TerminalKeys::new(PressOnly, &app.typed_legends());
        app.set_terminal_keys(&keys);
        assert_eq!(app.legend().name, "US");

        // An umlaut showed that German is in use
        keys.set_legends(&[legend("de"), legend("us")]);
        app.set_terminal_keys(&keys);
        let labels = |app: &App| app.settings_items()[9].value.clone();
        let check = |app: &App| {
            assert_eq!(key_name(KeyCode(44)), "Y");
            assert_eq!(labels(app), "Auto: German");
            assert_eq!(app.keyboard_info().key_names, "German");
        };
        check(&app);
        // Settings that have nothing to do with it
        for setting in [7, 8] {
            app.settings_selected = setting;
            app.adjust_setting(true);
            check(&app);
        }
        // One chosen counts, whatever is typed
        app.config.keyboard.legends = "fr".to_string();
        app.apply_keyboard_config();
        assert_eq!(key_name(KeyCode(44)), "W");
        app.set_terminal_keys(&keys);
        assert_eq!(app.keyboard_info().key_names, "French");
        app.config.keyboard.legends.clear();
        app.apply_keyboard_config();
        check(&app);

        // The keyboard itself does not say: back to the system's first
        app.set_input_source(InputSource::Evdev);
        app.set_terminal_keys(&keys);
        assert_eq!(key_name(KeyCode(44)), "Z");
        assert_eq!(app.keyboard_info().key_names, "US");

        // Nor does a terminal before anything was typed
        app.system_keyboard.legends = vec![legend("de")];
        app.set_input_source(InputSource::TerminalPressOnly);
        assert_eq!(app.legend().name, "German");
        Legend::us().activate();
    }

    #[test]
    fn settings_do_not_forget_the_layout_the_keys_showed() {
        let mut app = evdev_app();
        app.system_keyboard.layout = KeyboardLayout::Ansi;
        app.apply_keyboard_config();
        app.process_event(&press(86, 0));
        app.process_event(&release(86, 0));
        assert_eq!(app.keyboard_layout, KeyboardLayout::Iso);
        for setting in [7, 9] {
            app.settings_selected = setting;
            app.adjust_setting(true);
            app.adjust_setting(false);
            assert_eq!(app.keyboard_layout, KeyboardLayout::Iso);
            assert!(app.layout_summary().contains("from the keys pressed"));
        }
        // One that was chosen counts, and Auto finds it again
        app.settings_selected = 8;
        app.adjust_setting(true);
        assert_eq!(app.keyboard_layout, KeyboardLayout::Ansi);
        app.adjust_setting(false);
        assert_eq!(app.keyboard_layout, KeyboardLayout::Iso);
        // Another keyboard: start over
        app.reset_all();
        app.settings_selected = 7;
        app.adjust_setting(true);
        assert_eq!(app.keyboard_layout, KeyboardLayout::Ansi);
        Legend::us().activate();
    }

    #[test]
    fn over_ssh_the_layout_is_that_of_another_computer() {
        let mut app = App::new(Config::default());
        app.system_keyboard.legends = vec![Legend::for_xkb("de").unwrap()];
        app.system_keyboard.layout = KeyboardLayout::Iso;
        app.system_keyboard.configured = true;
        app.apply_keyboard_config();
        assert!(!app.layout_trust().guessed);
        assert!(app.layout_summary().contains("the system language"));
        app.input_path.remote = true;
        // Still the likeliest one
        assert_eq!(app.typed_legends()[0].id(), "de");
        assert!(app.layout_trust().guessed);
        let summary = app.layout_summary();
        assert!(
            summary.contains("computer you are connected to"),
            "{summary}"
        );
        assert!(app.layout_source().contains("connected to"));
        // The user knows better
        app.config.keyboard.legends = "de".to_string();
        let trust = app.layout_trust();
        assert!(trust.chosen && !trust.guessed);
    }

    #[test]
    fn choosing_the_labels_does_not_settle_which_variant_is_typed_on() {
        let mut app = App::new(Config::default());
        app.system_keyboard.legends = vec![Legend::for_xkb("fr").unwrap()];
        app.system_keyboard.no_table = vec!["fr:ergol".to_string()];
        assert_eq!(app.layout_trust().unknown_latin(), Some("fr:ergol"));
        app.config.keyboard.legends = "fr".to_string();
        assert_eq!(app.layout_trust().unknown_latin(), Some("fr:ergol"));
        app.config.keyboard.legends = "us".to_string();
        assert_eq!(app.layout_trust().unknown_latin(), None);
    }

    #[test]
    fn a_run_that_checked_no_key_is_not_called_clean() {
        let mut config = Config::default();
        config.keyboard.size = FormFactor::Numpad;
        let mut app = App::new(config);
        app.set_input_source(InputSource::TerminalPressOnly);
        app.start_auto_test();
        let mut now = Instant::now();
        while !app.auto_test.is_complete() {
            now += Duration::from_secs(10);
            app.auto_test.tick_at(now);
        }
        app.refresh_findings();
        app.set_completion_status();
        let status = app.get_status().unwrap().to_string();
        assert!(status.contains("but no key was checked"), "{status}");
        let result = app.generate_report().summary.result;
        assert!(result.starts_with("No issues found, but"), "{result}");
        assert!(
            result.contains("Key sweep not possible with this input"),
            "{result}"
        );
    }
    #[test]
    fn a_layout_that_is_set_next_to_its_variant_can_be_chosen() {
        let mut app = App::new(Config::default());
        let us = Legend::us();
        app.config.keyboard.legends = "us".to_string();
        // Set to the variant only, choosing US does not make it US
        for (legends, no_table, unknown) in [
            (vec![us], vec!["us:norman"], true),
            (vec![us, us], vec!["us:norman"], false),
            (vec![us, us], vec!["us:norman", "us:hbs2"], true),
        ] {
            app.system_keyboard.legends = legends;
            app.system_keyboard.no_table = no_table.iter().map(|id| id.to_string()).collect();
            let trust = app.layout_trust();
            assert_eq!(trust.unknown_latin().is_some(), unknown, "{no_table:?}");
        }
    }

    #[test]
    fn over_ssh_an_unknown_layout_of_the_server_does_not_count() {
        let mut app = App::new(Config::default());
        app.system_keyboard.legends = vec![Legend::for_xkb("fr").unwrap()];
        app.system_keyboard.no_table = vec!["fr:ergol".to_string()];
        app.input_path.remote = true;
        for chosen in ["", "fr"] {
            app.config.keyboard.legends = chosen.to_string();
            let trust = app.layout_trust();
            assert!(trust.no_table.is_empty(), "{chosen}");
            assert_eq!(trust.guessed, chosen.is_empty());
        }
    }

    #[test]
    fn a_key_brushed_on_another_keyboard_does_not_let_it_vouch_for_a_dead_one() {
        let usb = keyboard("Keychron V3", Link::Usb);
        let laptop = keyboard("Laptop", Link::Internal);
        for brushed in [&[][..], &[30], &[57, 57, 57]] {
            let (mut app, at) = sweeping_app();
            let at = type_on(&mut app, &usb, &all_but(&[49]), at);
            let at = type_on(&mut app, &laptop, brushed, at);
            let after = end_run(&mut app, &usb, at);
            type_on(&mut app, &laptop, &[29, 49], after);
            assert_eq!(dead_keys(&mut app), codes(&[49]), "{:?}", app.findings);
            // The other steps skipped from there, too
            let (mut app, at) = sweeping_app();
            let at = type_on(&mut app, &usb, &all_but(&[49]), at);
            let mut at = type_on(&mut app, &laptop, brushed, at) + Duration::from_secs(300);
            app.auto_test.tick_at(at);
            while app.auto_test_running() {
                at = type_on(&mut app, &laptop, &[29, 49], at);
                app.skip_auto_step();
            }
            assert_eq!(dead_keys(&mut app), codes(&[49]), "{:?}", app.findings);
            assert_eq!(app.issue_count(), 1, "{:?}", app.findings);
        }
        // The dead key itself tried there counts, and it is said where
        let (mut app, at) = sweeping_app();
        let at = type_on(&mut app, &usb, &all_but(&[49]), at);
        let mut at = type_on(&mut app, &laptop, &[49], at) + Duration::from_secs(300);
        app.auto_test.tick_at(at);
        while app.auto_test_running() {
            at = type_on(&mut app, &laptop, &[29, 49], at);
            app.skip_auto_step();
        }
        let two = found(&mut app, "Two keyboards");
        assert!(two[0].title.ends_with("from Laptop"), "{two:?}");
    }

    #[test]
    fn a_pad_with_ctrl_is_the_keyboard_under_test() {
        let pad = keyboard("Copy pad", Link::Usb);
        let laptop = keyboard("Laptop", Link::Internal);
        for keys in [
            &[29, 46, 47][..],
            &[29, 46, 29, 47, 29, 45],
            &[29, 42, 56, 44, 48],
        ] {
            for timed_out in [false, true] {
                let mut config = Config::default();
                config.keyboard.size = FormFactor::Pad;
                let mut app = App::new(config);
                app.set_input_source(InputSource::Evdev);
                app.start_auto_test();
                let at = Instant::now() + crate::tests::IDLE_DURATION;
                app.auto_test.tick_at(at);
                let mut at = type_on(&mut app, &pad, keys, at);
                if timed_out {
                    at += Duration::from_secs(300);
                    app.auto_test.tick_at(at);
                }
                while app.auto_test_running() {
                    at = type_on(&mut app, &laptop, &[29, 49], at);
                    app.skip_auto_step();
                }
                app.refresh_findings();
                assert_eq!(app.issue_count(), 0, "{:?}", app.findings);
                let report = app.generate_report();
                assert_eq!(report.keyboard.devices[0].name, "Copy pad");
                assert!(!report.keys.other.iter().any(|k| k.code == 49));
            }
        }
    }

    #[test]
    fn the_layout_typed_on_says_which_keys_to_expect() {
        for (labels, layout) in [
            ("de", KeyboardLayout::Iso),
            ("br", KeyboardLayout::Abnt2),
            ("jp", KeyboardLayout::Jis),
            ("us", KeyboardLayout::Ansi),
        ] {
            let mut app = App::new(Config::default());
            app.system_keyboard.legends = vec![Legend::us(), Legend::for_xkb(labels).unwrap()];
            app.system_keyboard.layout = KeyboardLayout::Ansi;
            app.system_keyboard.configured = true;
            app.set_input_source(InputSource::TerminalPressOnly);
            // Chosen
            app.config.keyboard.legends = labels.to_string();
            app.apply_keyboard_config();
            assert_eq!(app.keyboard_layout, layout, "{labels}");
            // Shown by what was typed
            app.config.keyboard.legends.clear();
            app.apply_keyboard_config();
            assert_eq!(app.keyboard_layout, KeyboardLayout::Ansi);
            let typed = Legend::for_xkb(labels).unwrap();
            let kind = crate::keyboard::TerminalKind::PressOnly;
            app.set_terminal_keys(&TerminalKeys::new(kind, &[typed, Legend::us()]));
            assert_eq!(app.keyboard_layout, layout, "{labels}");
        }
        Legend::us().activate();
    }
}
