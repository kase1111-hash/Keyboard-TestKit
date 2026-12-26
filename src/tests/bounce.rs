//! Hold down and release test with bounce detection

use super::{InputSource, KeyboardTest, TestResult};
use crate::keyboard::{key_name, KeyCode, KeyEvent, KeyEventType};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// Default re-press (release -> press) bounce window in milliseconds.
///
/// To press a key again the finger has to lift it and come back down; even
/// fast same-key drumming leaves 30 ms or more between the release and the
/// next press. A worn or dirty switch that chatters re-registers within a
/// report or two of the release (8-16 ms on a 125 Hz keyboard, 5-15 ms past
/// typical ~5 ms firmware debounce on a 1000 Hz one).
pub const DEFAULT_BOUNCE_WINDOW_MS: u64 = 20;

/// Smallest accepted re-press window. A shorter window misses chatter that a
/// 125 Hz keyboard can only report 8 or 16 ms after the release, and no finger
/// re-presses that fast anyway, so shorter settings (including the 5 ms
/// default of older config files) are raised to this.
pub const MIN_BOUNCE_WINDOW_MS: u64 = 20;

/// Largest accepted re-press window. Fast same-key drumming brings the
/// release -> press gap down to ~30-40 ms, so a wider window would flag a
/// healthy key under a quick typist.
pub const MAX_BOUNCE_WINDOW_MS: u64 = 40;

/// Two presses of the same key closer than this are suspect whatever the
/// release in between looked like: 40 ms is a 25 Hz tap rate, while the
/// fastest same-key tapping is ~10-15 Hz (65 ms or more per tap).
pub const CHATTER_PRESS_GAP_MS: u64 = 40;

/// A key down for less than this was not held by a finger. Deliberate
/// keystrokes stay down for tens of ms: typists' shortest holds are ~30-40
/// ms, and even two-finger drumming on one key at ~15 Hz keeps it down
/// 25 ms or more. Chatter that gets past firmware debounce closes the
/// contact for one or two reports: 1-15 ms at 1000 Hz (past a ~5 ms
/// debounce), 8 or 16 ms at 125 Hz.
///
/// A suspect re-press is only chatter when the keystroke before it or the
/// re-press itself is this short (or see [`is_contact_dropout`]). A radio
/// link (Bluetooth, a 2.4 GHz receiver) can hold a release back and deliver
/// it together with the next press, so a fast double letter arrives with no
/// gap at all; its two holds are still a finger's.
pub const MIN_FINGER_HOLD_MS: u64 = 20;

/// A contact at least this long was made by a finger. Knobs, macro keys and
/// security keys send presses of their own that last one report to some 25
/// ms, one right after the other. Chatter comes from a switch somebody is
/// pressing, so next to its short contacts there is a long one; a run of
/// short contacts alone is what firmware sends and is not judged.
pub const FINGER_CONTACT_MS: u64 = 30;

/// How long after a release a very short contact ([`LATE_CONTACT_MS`]) still
/// belongs to the keystroke before it. A worn switch closes again for a
/// moment as late as 20-50 ms after the finger let go, when the spring
/// settles. A finger can come back that soon too, but not leave again within
/// a few ms.
pub const LATE_CHATTER_MS: u64 = 60;

/// How short a contact has to be to count that late: less than any tap, with
/// one 8 ms report of a 125 Hz keyboard still below it.
pub const LATE_CONTACT_MS: u64 = 10;

/// A contact shorter than this with the re-press only after the bounce window
/// is a tap the firmware sent: a key with one function when tapped and
/// another when held (layer-tap) sends its tap when the finger lets go, and
/// the finger can be back within the 40 ms of [`CHATTER_PRESS_GAP_MS`]. A
/// contact that closes for a moment on the way down does so a few ms before
/// it closes for good.
pub const FIRMWARE_TAP_MS: u64 = 5;

/// Whether a suspect re-press (see [`is_chatter_press`]) shows a switch
/// artefact: a contact no finger makes, either the keystroke that ended just
/// before it (`previous_hold`, a press bounce) or its own (`repress_hold`, a
/// release bounce). `None` is a hold not known (yet): the re-press is still
/// down, and one already held [`MIN_FINGER_HOLD_MS`] is a finger's.
pub fn is_switch_chatter(previous_hold: Option<Duration>, repress_hold: Option<Duration>) -> bool {
    let short = |hold: Duration| hold < Duration::from_millis(MIN_FINGER_HOLD_MS);
    previous_hold.is_some_and(short) || repress_hold.is_some_and(short)
}

/// A key down this long was held, not typed: typists keep a key down
/// 50-200 ms and type a double letter 100-300 ms apart, and common
/// autorepeat delays start at 500 ms. A re-press inside the window after such
/// a hold is the contact dropping out under the finger, whatever the link: a
/// radio that held the release back would need the finger to come down
/// again within a stall right after letting go of a held key, and over a
/// wireless link it stays something to check (see [`bounces_are_fault`]).
pub const HELD_KEY_MS: u64 = 500;

/// Whether a suspect re-press after a finger-length keystroke (see
/// [`is_switch_chatter`]) is still the contact opening for a moment rather
/// than a release a radio delivered late: on a keyboard whose bus carries no
/// radio (`radio_free`: a laptop's own keyboard on i8042, I2C or SPI, a PS/2
/// one), or after a key held [`HELD_KEY_MS`] or more (`held_for`: since the
/// finger pressed it, through any dropout already counted, as no finger let
/// go in between).
pub fn is_contact_dropout(held_for: Option<Duration>, radio_free: bool) -> bool {
    radio_free || held_for.is_some_and(|hold| hold >= Duration::from_millis(HELD_KEY_MS))
}

/// Whether `bounces` on one key, `explained` of them possibly by something
/// else than the switch, are a switch fault rather than something to check
/// again. Once is worth a look but not yet a pattern.
///
/// Over a wireless link nothing is conclusive: a radio stall that ends by
/// delivering a whole keystroke (release, press, release) at once has the
/// shape of a release bounce, and a flaky link stalls again and again. Nor is
/// a held key that lets go for a moment on a USB keyboard: one with magnetic
/// switches and rapid trigger does that by design when the finger eases off.
pub fn bounces_are_fault(bounces: u32, explained: u32) -> bool {
    bounces.saturating_sub(explained) >= 2
}

/// The bounces of one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyBounces {
    pub key: KeyCode,
    /// All of them
    pub total: u32,
    /// Those in events that came from a wireless keyboard
    pub wireless: u32,
    /// Those where a held key let go for a moment, on a keyboard that may
    /// have rapid trigger
    pub while_held: u32,
}

impl KeyBounces {
    /// Whether they are a switch fault (see [`bounces_are_fault`]).
    pub fn is_fault(&self) -> bool {
        bounces_are_fault(self.total, self.wireless + self.while_held)
    }

    /// "3 bounces"
    pub fn count(&self) -> String {
        let plural = if self.total == 1 { "" } else { "s" };
        format!("{} bounce{plural}", self.total)
    }

    /// Which of them something else than the switch may explain: "wireless"
    /// if all were, "1 wireless" if one was. Empty if none.
    pub fn explained(&self) -> String {
        let share = |n: u32, what: &str| match n {
            0 => None,
            n if n == self.total => Some(what.to_string()),
            n => Some(format!("{n} {what}")),
        };
        let shares: Vec<String> = share(self.wireless, "wireless")
            .into_iter()
            .chain(share(self.while_held, "while held"))
            .collect();
        shares.join(", ")
    }
}

/// A key whose keystrokes are all shorter than this is released by the
/// kernel driver, not by the key: laptop keys with an atkbd "force release"
/// quirk and WMI hotkeys get a release microseconds after every press, and
/// repeat as press/release pairs ~33 ms apart while held. A real release
/// needs another report (a PS/2 break code takes over 1 ms, a 1000 Hz USB
/// poll 1 ms), so any normal keystroke of a key clears this.
const MIN_REPORTED_HOLD: Duration = Duration::from_micros(500);

/// Whether a press re-registers the same key too soon to be a new keystroke
/// arriving on time: a suspect, which [`is_switch_chatter`] then judges from
/// the holds around it.
///
/// `last_press` and `last_release` are the previous press and release of the
/// same key. Only meaningful with device (kernel) timestamps: terminal input
/// is stamped when it is read, so a busy frame can squeeze two real presses
/// together.
pub fn is_chatter_press(
    at: Instant,
    last_press: Option<Instant>,
    last_release: Option<Instant>,
    release_window: Duration,
) -> bool {
    let within = |prev: Option<Instant>, window: Duration| {
        prev.is_some_and(|p| at.saturating_duration_since(p) < window)
    };
    within(last_release, release_window)
        || within(last_press, Duration::from_millis(CHATTER_PRESS_GAP_MS))
}

/// Statistics for a single key's hold/release behavior
#[derive(Debug, Clone, Default)]
struct KeyHoldStats {
    /// Number of detected bounces
    bounce_count: u32,
    /// Those counted from events that came from a wireless keyboard
    wireless_bounces: u32,
    /// Those that may be rapid trigger (see [`KeyBounces::while_held`])
    held_bounces: u32,
    /// Bounces of the current run of contacts (each a suspect re-press after
    /// the one before), and how many of them were wireless: counted once one
    /// of the contacts is a finger's (see [`FINGER_CONTACT_MS`])
    pending: (u32, u32),
    /// Whether the current run has a finger's contact in it
    run_has_finger: bool,
    /// Re-presses of earlier runs without a finger's contact: firmware taps
    short_taps: u32,
    /// Fast re-presses between two finger-length contacts, which a radio, a
    /// rapid-trigger keyboard and a worn contact all produce
    fast_represses: u32,
    /// Total press count
    press_count: u32,
    /// Minimum hold duration
    min_hold_ms: Option<f64>,
    /// Maximum hold duration
    max_hold_ms: Option<f64>,
    /// Sum of hold durations for averaging
    total_hold_ms: f64,
    /// Currently pressed
    is_pressed: bool,
    /// Current press start time
    press_start: Option<Instant>,
    /// Previous press of this key (for chatter detection)
    last_press: Option<Instant>,
    /// Previous release of this key (for chatter detection)
    last_release: Option<Instant>,
    /// How long the previous keystroke of this key was held
    last_hold: Option<Duration>,
    /// When the finger pressed the key for the current hold: a re-press
    /// counted as a bounce at once continues the hold before it
    hold_started: Option<Instant>,
    /// How long the key had been held, from `hold_started`, when it last
    /// came up (see [`is_contact_dropout`])
    last_held_for: Option<Duration>,
    /// Whether the key reports its own releases (a keystroke lasted at least
    /// [`MIN_REPORTED_HOLD`]); keys the driver auto-releases are not judged
    reports_releases: bool,
    /// The current press is a suspect re-press after a finger-length
    /// keystroke: chatter only if its own hold turns out shorter than this
    suspect: Option<Duration>,
    /// The latest contact was counted as late chatter (see
    /// [`LATE_CHATTER_MS`])
    late_bounce: bool,
}

impl KeyHoldStats {
    /// Whether the key bounced, but only in events that came from a wireless
    /// keyboard, which a radio stall can explain.
    fn bounced_only_over_wireless(&self) -> bool {
        self.bounce_count > 0 && self.wireless_bounces == self.bounce_count
    }

    fn key_bounces(&self, key: KeyCode) -> KeyBounces {
        KeyBounces {
            key,
            total: self.bounce_count,
            wireless: self.wireless_bounces,
            while_held: self.held_bounces.min(self.bounce_count),
        }
    }

    /// Whether the key's bounces are a switch fault (see [`bounces_are_fault`]).
    fn bounce_is_fault(&self) -> bool {
        self.key_bounces(KeyCode(0)).is_fault()
    }

    /// The key's bounces as the view lists them, with the share that
    /// something else may explain, as the bounce finding words it.
    fn bounce_summary(&self) -> String {
        let bounces = self.key_bounces(KeyCode(0));
        match bounces.explained() {
            none if none.is_empty() => bounces.count(),
            share => format!("{} ({share})", bounces.count()),
        }
    }

    /// A new keystroke: what is still pending was firmware tapping.
    fn start_run(&mut self) {
        self.short_taps += std::mem::take(&mut self.pending).0;
        self.run_has_finger = false;
    }

    /// Note a bounce of the current run.
    fn note_bounce(&mut self, wireless: bool) {
        self.pending.0 += 1;
        self.pending.1 += u32::from(wireless);
        self.count_pending();
    }

    /// Count the pending bounces if a finger was at work.
    fn count_pending(&mut self) {
        if self.run_has_finger {
            let (bounces, wireless) = std::mem::take(&mut self.pending);
            self.bounce_count += bounces;
            self.wireless_bounces += wireless;
        }
    }

    /// Whether the contact before a press at `at` was a tap the firmware sent
    /// (see [`FIRMWARE_TAP_MS`]).
    fn follows_firmware_tap(&self, at: Instant, bounce_window: Duration) -> bool {
        self.last_hold
            .is_some_and(|hold| hold < Duration::from_millis(FIRMWARE_TAP_MS))
            && self
                .last_release
                .is_some_and(|up| at.saturating_duration_since(up) >= bounce_window)
    }

    /// Whether a press at `at` comes so soon after a finger's keystroke that
    /// a very short contact would still belong to it.
    fn is_late_repress(&self, at: Instant) -> bool {
        self.last_hold
            .is_some_and(|hold| hold >= Duration::from_millis(FINGER_CONTACT_MS))
            && self.last_release.is_some_and(|up| {
                at.saturating_duration_since(up) < Duration::from_millis(LATE_CHATTER_MS)
            })
    }
}

/// Test for hold down, release, and bounce detection
pub struct HoldReleaseTest {
    /// Per-key statistics
    key_stats: HashMap<KeyCode, KeyHoldStats>,
    /// Re-press bounce window: a press this soon after the key's release is a bounce
    bounce_window: Duration,
    /// Whether event timestamps come from the device (needed for bounce checks)
    precise_timestamps: bool,
    /// Whether releases are real (hold times are meaningless when synthesized)
    real_releases: bool,
    /// Total key presses
    total_presses: u32,
    /// Keystrokes that have ended, whose holds make up the average
    completed_holds: u32,
    /// Currently held keys for display
    held_keys: Vec<(KeyCode, Instant)>,
    /// Test start time
    start_time: Option<Instant>,
    /// Last press of any key (for the press rate)
    last_event_time: Option<Instant>,
    /// Gaps under 500 ms between presses of any keys. This is how fast keys
    /// are pressed, not autorepeat: evdev and the terminal listener drop
    /// autorepeat, so holding a key adds nothing here.
    press_intervals: VecDeque<u64>,
    /// Keys whose events, until the next
    /// [`HoldReleaseTest::note_wireless_keys`], come from a wireless keyboard
    wireless_keys: Vec<KeyCode>,
    /// Keys whose events, until the next
    /// [`HoldReleaseTest::note_radio_free_keys`], come from a keyboard whose
    /// bus carries no radio
    radio_free_keys: Vec<KeyCode>,
}

impl HoldReleaseTest {
    /// Create the test with a re-press bounce window in milliseconds (clamped
    /// to [`MIN_BOUNCE_WINDOW_MS`]..=[`MAX_BOUNCE_WINDOW_MS`]).
    ///
    /// Timestamps are assumed to be precise and releases real until
    /// [`HoldReleaseTest::set_input_source`] says otherwise.
    pub fn new(bounce_window_ms: u64) -> Self {
        Self {
            key_stats: HashMap::new(),
            bounce_window: Self::clamp_window(bounce_window_ms),
            precise_timestamps: true,
            real_releases: true,
            total_presses: 0,
            completed_holds: 0,
            held_keys: Vec::new(),
            start_time: None,
            last_event_time: None,
            press_intervals: VecDeque::new(),
            wireless_keys: Vec::new(),
            radio_free_keys: Vec::new(),
        }
    }

    fn clamp_window(ms: u64) -> Duration {
        Duration::from_millis(ms.clamp(MIN_BOUNCE_WINDOW_MS, MAX_BOUNCE_WINDOW_MS))
    }

    /// Tell the test where events come from. Bounce detection needs device
    /// timestamps; hold times need real releases.
    pub fn set_input_source(&mut self, source: InputSource) {
        self.precise_timestamps = source.has_precise_timestamps();
        self.real_releases = source.has_release_events();
    }

    /// Change the re-press bounce window (clamped like [`HoldReleaseTest::new`]).
    pub fn set_bounce_window_ms(&mut self, bounce_window_ms: u64) {
        self.bounce_window = Self::clamp_window(bounce_window_ms);
    }

    /// The re-press bounce window in effect, in milliseconds.
    pub fn bounce_window_ms(&self) -> u64 {
        self.bounce_window.as_millis() as u64
    }

    /// Whether bounces can be measured with the current input source.
    pub fn bounce_measurable(&self) -> bool {
        self.precise_timestamps
    }

    /// Calculate average hold duration in ms, over the keys that came back up
    pub fn avg_hold_ms(&self) -> Option<f64> {
        if self.completed_holds == 0 {
            return None;
        }
        let total: f64 = self.key_stats.values().map(|s| s.total_hold_ms).sum();
        Some(total / f64::from(self.completed_holds))
    }

    /// Presses per second (of any keys) while keys are pressed in quick
    /// succession: typing pace, not the keyboard's autorepeat rate.
    pub fn press_rate_hz(&self) -> Option<f64> {
        if self.press_intervals.len() < 2 {
            return None;
        }
        let avg_interval_us =
            self.press_intervals.iter().sum::<u64>() as f64 / self.press_intervals.len() as f64;
        if avg_interval_us > 0.0 {
            Some(1_000_000.0 / avg_interval_us)
        } else {
            None
        }
    }

    /// Total bounces detected across all keys
    pub fn total_bounces(&self) -> u32 {
        self.key_stats.values().map(|s| s.bounce_count).sum()
    }

    /// Total key presses seen
    pub fn total_presses(&self) -> u32 {
        self.total_presses
    }

    /// Shortest completed hold duration per key, in milliseconds.
    pub fn min_hold_by_key(&self) -> Vec<(KeyCode, f64)> {
        self.key_stats
            .iter()
            .filter_map(|(k, s)| s.min_hold_ms.map(|m| (*k, m)))
            .collect()
    }

    /// Get keys with bounces
    pub fn bouncy_keys(&self) -> Vec<(KeyCode, u32)> {
        self.key_stats
            .iter()
            .filter(|(_, stats)| stats.bounce_count > 0)
            .map(|(key, stats)| (*key, stats.bounce_count))
            .collect()
    }

    /// The keys that bounced: faults first, then those that bounced most.
    pub fn bounces(&self) -> Vec<KeyBounces> {
        let mut bouncy: Vec<KeyBounces> = self
            .key_stats
            .iter()
            .filter(|(_, stats)| stats.bounce_count > 0)
            .map(|(key, stats)| stats.key_bounces(*key))
            .collect();
        bouncy.sort_by_key(|b| (!b.is_fault(), std::cmp::Reverse(b.total), b.key.0));
        bouncy
    }

    /// Keys that sent runs of very short presses with none a finger makes
    /// among them, and how many: firmware taps, or a switch so worn that a
    /// whole keystroke falls to pieces. Most first.
    pub fn short_taps(&self) -> Vec<(KeyCode, u32)> {
        let mut keys: Vec<(KeyCode, u32)> = self
            .key_stats
            .iter()
            .map(|(key, stats)| {
                // The run going on may still turn out a finger's
                let open = if stats.is_pressed { 0 } else { stats.pending.0 };
                (*key, stats.short_taps + open)
            })
            .filter(|(_, n)| *n > 0)
            .collect();
        keys.sort_by_key(|(key, n)| (std::cmp::Reverse(*n), key.0));
        keys
    }

    /// Say which keys' events, from now until the next call, come from a
    /// wireless keyboard (Bluetooth or a 2.4 GHz receiver), whose radio can
    /// deliver reports late and together. Called before each batch of
    /// events, so a bounce is put down to the link it came over: the same
    /// key typed on a cable or a laptop's own keyboard is still judged.
    pub fn note_wireless_keys(&mut self, keys: &[KeyCode]) {
        self.wireless_keys.clear();
        self.wireless_keys.extend_from_slice(keys);
    }

    /// Say which keys' events, from now until the next call, come from a
    /// keyboard whose bus carries no radio (a laptop's own keyboard on i8042,
    /// I2C or SPI, a PS/2 one): no late release can close the gap there, so
    /// any re-press inside the window is the contact (see
    /// [`is_contact_dropout`]). Called before each batch of events, like
    /// [`HoldReleaseTest::note_wireless_keys`].
    pub fn note_radio_free_keys(&mut self, keys: &[KeyCode]) {
        self.radio_free_keys.clear();
        self.radio_free_keys.extend_from_slice(keys);
    }

    /// How many of `key`'s bounces were counted from events that came from a
    /// wireless keyboard (see [`HoldReleaseTest::note_wireless_keys`]).
    pub fn wireless_bounces(&self, key: KeyCode) -> u32 {
        self.key_stats.get(&key).map_or(0, |s| s.wireless_bounces)
    }

    /// Say what was seen but not judged, so that "None" is not taken to cover
    /// it.
    fn push_not_judged(&self, results: &mut Vec<TestResult>) {
        let short = self.short_taps();
        if !short.is_empty() {
            let keys: Vec<String> = short
                .iter()
                .take(3)
                .map(|(key, n)| format!("{} ({n})", key_name(*key)))
                .collect();
            results.push(TestResult::info(
                "Not judged",
                format!("{}: only very short taps (knob, macro?)", keys.join(", ")),
            ));
        }
        let fast: u32 = self.key_stats.values().map(|s| s.fast_represses).sum();
        if fast > 0 {
            results.push(TestResult::info(
                "Fast re-presses",
                format!("{fast}, not judged (radio, rapid trigger or contact)"),
            ));
        }
    }

    /// Get currently held keys with durations
    pub fn held_keys(&self) -> Vec<(KeyCode, Duration)> {
        let now = Instant::now();
        self.held_keys
            .iter()
            .map(|(key, start)| (*key, now.duration_since(*start)))
            .collect()
    }
}

impl Default for HoldReleaseTest {
    fn default() -> Self {
        Self::new(DEFAULT_BOUNCE_WINDOW_MS)
    }
}

impl HoldReleaseTest {
    /// List the keys that bounced, judged like the bounce finding: faults
    /// first.
    fn push_bouncy_keys(&self, results: &mut Vec<TestResult>) {
        let mut bouncy: Vec<(&KeyCode, &KeyHoldStats)> = self
            .key_stats
            .iter()
            .filter(|(_, stats)| stats.bounce_count > 0)
            .collect();
        bouncy.sort_by_key(|(key, stats)| {
            (
                !stats.bounce_is_fault(),
                std::cmp::Reverse(stats.bounce_count),
                key.0,
            )
        });
        if bouncy.is_empty() {
            return;
        }
        results.push(TestResult::warning("--- Bouncy Keys ---", ""));
        for (key, stats) in bouncy {
            let label = format!("  {}", key_name(*key));
            results.push(if stats.bounce_is_fault() {
                TestResult::error(label, stats.bounce_summary())
            } else {
                TestResult::warning(label, stats.bounce_summary())
            });
        }
        if self.key_stats.values().any(|stats| stats.held_bounces > 0) {
            results.push(TestResult::hint(
                "  (while held)",
                "the contact, or rapid trigger set too fine",
            ));
        }
        results.push(TestResult::info("", ""));
    }
}

impl KeyboardTest for HoldReleaseTest {
    fn name(&self) -> &'static str {
        "Hold & Release Test"
    }

    fn description(&self) -> &'static str {
        "Tests key hold duration, release behavior, and detects key bounce"
    }

    fn process_event(&mut self, event: &KeyEvent) {
        if self.start_time.is_none() {
            self.start_time = Some(Instant::now());
        }

        let bounce_window = self.bounce_window;
        let check_bounce = self.precise_timestamps;
        let over_wireless = self.wireless_keys.contains(&event.key);
        let radio_free = !over_wireless && self.radio_free_keys.contains(&event.key);
        let stats = self.key_stats.entry(event.key).or_default();

        match event.event_type {
            KeyEventType::Press => {
                // A bounce is the switch registering the same key again too
                // soon after its release/press. Terminal timestamps are read
                // times, so this is only judged with device timestamps, and
                // only for keys whose releases come from the key itself.
                stats.suspect = None;
                let after_late_bounce = std::mem::take(&mut stats.late_bounce);
                let mut continues_hold = false;
                let judged = check_bounce && stats.reports_releases;
                if judged
                    && is_chatter_press(
                        event.timestamp,
                        stats.last_press,
                        stats.last_release,
                        bounce_window,
                    )
                    && !stats.follows_firmware_tap(event.timestamp, bounce_window)
                {
                    if is_switch_chatter(stats.last_hold, None) {
                        // (After a late bounce this is the next keystroke,
                        // whose press bounce that was: counted already)
                        if !after_late_bounce {
                            stats.note_bounce(over_wireless);
                        }
                        continues_hold = true;
                    } else if is_contact_dropout(stats.last_held_for, radio_free) {
                        // (The hold before it was a finger's)
                        stats.note_bounce(over_wireless);
                        stats.held_bounces += u32::from(!over_wireless && !radio_free);
                        continues_hold = true;
                    } else {
                        // After a finger's keystroke this may be a release
                        // the radio delivered late: its own hold decides
                        stats.suspect = Some(Duration::from_millis(MIN_FINGER_HOLD_MS));
                    }
                } else if judged && stats.is_late_repress(event.timestamp) {
                    // Chatter only if it is over in a few ms
                    stats.suspect = Some(Duration::from_millis(LATE_CONTACT_MS));
                } else {
                    stats.start_run();
                }
                if !continues_hold || stats.hold_started.is_none() {
                    stats.hold_started = Some(event.timestamp);
                }
                stats.last_press = Some(event.timestamp);
                stats.is_pressed = true;
                stats.press_start = Some(event.timestamp);
                stats.press_count += 1;
                self.total_presses += 1;

                // Track held keys
                if !self.held_keys.iter().any(|(k, _)| *k == event.key) {
                    self.held_keys.push((event.key, event.timestamp));
                }

                // Track press intervals (pauses of 500 ms or more are not
                // part of a burst of presses)
                if let Some(last) = self.last_event_time {
                    let interval = event.timestamp.duration_since(last).as_micros() as u64;
                    if interval < 500_000 {
                        self.press_intervals.push_back(interval);
                        if self.press_intervals.len() > 100 {
                            self.press_intervals.pop_front();
                        }
                    }
                }
                self.last_event_time = Some(event.timestamp);
            }
            KeyEventType::Release => {
                stats.is_pressed = false;
                stats.last_release = Some(event.timestamp);

                // Calculate hold duration
                if let Some(start) = stats.press_start.take() {
                    let hold = event.timestamp.saturating_duration_since(start);
                    if hold >= MIN_REPORTED_HOLD {
                        stats.reports_releases = true;
                    }
                    if hold >= Duration::from_millis(FINGER_CONTACT_MS) {
                        stats.run_has_finger = true;
                        stats.count_pending();
                    }
                    if let Some(limit) = stats.suspect.take() {
                        let late = limit < Duration::from_millis(MIN_FINGER_HOLD_MS);
                        if hold < limit {
                            stats.note_bounce(over_wireless);
                            stats.late_bounce = late;
                        } else if !late {
                            stats.fast_represses += 1;
                        }
                    }
                    stats.last_hold = Some(hold);
                    stats.last_held_for = stats
                        .hold_started
                        .map(|from| event.timestamp.saturating_duration_since(from));
                    let hold_ms = hold.as_secs_f64() * 1000.0;
                    stats.total_hold_ms += hold_ms;
                    self.completed_holds += 1;

                    stats.min_hold_ms =
                        Some(stats.min_hold_ms.map(|m| m.min(hold_ms)).unwrap_or(hold_ms));
                    stats.max_hold_ms =
                        Some(stats.max_hold_ms.map(|m| m.max(hold_ms)).unwrap_or(hold_ms));
                }

                // Remove from held keys
                self.held_keys.retain(|(k, _)| *k != event.key);
            }
        }
    }

    fn is_complete(&self) -> bool {
        false // Continuous test
    }

    fn get_results(&self) -> Vec<TestResult> {
        // Without releases the terminal listener tells taps from autorepeat
        // by their timing alone, so fast taps after a pause can go uncounted
        let approximate = if self.real_releases {
            ""
        } else {
            " (approximate: no key releases)"
        };
        let mut results = vec![
            // Tooltip: Explain what this test measures
            TestResult::hint("--- What This Measures ---", ""),
            TestResult::info("Tests key hold/release and", "detects switch bounce"),
            TestResult::info("Bounce = one keystroke that", "registers twice (chatter)"),
            TestResult::info("Look for: 0 bounces, stable", "hold times, clean releases"),
            TestResult::info("", ""),
        ];

        // Bounce detection results: the answer first, then which keys
        let total = TestResult::info(
            "Total Presses",
            format!("{}{}", self.total_presses, approximate),
        );
        if !self.precise_timestamps {
            results.push(TestResult::info("Bounces Detected", "n/a (terminal input)"));
            results.push(TestResult::hint(
                "Terminal timestamps",
                "are read times, too coarse;",
            ));
            results.push(TestResult::hint(
                "bounce checks need",
                "evdev (Linux, sudo/input group)",
            ));
            results.push(total);
        } else {
            let bounces = self.total_bounces();
            if self.total_presses == 0 {
                results.push(TestResult::info("Bounces Detected", "not tested yet"));
            } else if bounces == 0 {
                results.push(TestResult::ok("Bounces Detected", "None"));
            } else if self.key_stats.values().any(KeyHoldStats::bounce_is_fault) {
                results.push(TestResult::error("Bounces Detected", format!("{bounces}")));
            } else if self
                .key_stats
                .values()
                .all(|s| s.bounce_count == 0 || s.bounced_only_over_wireless())
            {
                // A radio stall can look the same: not a verdict on the switch
                results.push(TestResult::warning(
                    "Bounces Detected",
                    format!("{bounces} (wireless link)"),
                ));
            } else {
                // Once on a key is worth a look, not yet a pattern
                results.push(TestResult::warning(
                    "Bounces Detected",
                    format!("{bounces}"),
                ));
            }
            self.push_bouncy_keys(&mut results);
            self.push_not_judged(&mut results);
            results.push(total);
            results.push(TestResult::info(
                "Bounce Window",
                format!(
                    "re-press <{} ms after release or <{} ms after press",
                    self.bounce_window.as_millis(),
                    CHATTER_PRESS_GAP_MS
                ),
            ));
            // A late radio report can close the gap, not shorten a finger's hold
            results.push(TestResult::hint(
                "Counted only if",
                format!(
                    "the hold before or after it is <{} ms (no finger),",
                    MIN_FINGER_HOLD_MS
                ),
            ));
            results.push(TestResult::hint(
                "or if",
                format!(
                    "held >={} ms before it, or on a PS/2 or laptop bus",
                    HELD_KEY_MS
                ),
            ));
            results.push(TestResult::hint(
                "Counted too",
                format!("a contact <{LATE_CONTACT_MS} ms up to {LATE_CHATTER_MS} ms after release"),
            ));
        }

        // Hold duration stats
        if !self.real_releases {
            results.push(TestResult::info(
                "Avg Hold Time",
                "n/a (releases synthesized)",
            ));
        } else if let Some(avg) = self.avg_hold_ms() {
            results.push(TestResult::info("Avg Hold Time", format!("{:.1} ms", avg)));
        }

        // How fast keys were pressed (typing pace: autorepeat is not
        // reported by any input path, so this is not a repeat rate)
        if let Some(rate) = self.press_rate_hz() {
            results.push(TestResult::info(
                "Press Rate (any keys)",
                format!("{:.1} presses/sec{}", rate, approximate),
            ));
        }

        // Currently held keys
        let held = self.held_keys();
        if !held.is_empty() {
            results.push(TestResult::info("--- Held Keys ---", ""));
            for (key, duration) in held {
                let key_name = key_name(key);
                results.push(TestResult::info(
                    format!("  {}", key_name),
                    format!("{:.2}s", duration.as_secs_f64()),
                ));
            }
        }

        results
    }

    fn reset(&mut self) {
        self.key_stats.clear();
        self.total_presses = 0;
        self.completed_holds = 0;
        self.held_keys.clear();
        self.start_time = None;
        self.last_event_time = None;
        self.press_intervals.clear();
        self.wireless_keys.clear();
        self.radio_free_keys.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::test_helpers::{press_at, release_at};
    use crate::tests::ResultStatus;

    const KEY: KeyCode = KeyCode(18); // E

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Feed (offset_ms, is_press) events for one key.
    fn feed(test: &mut HoldReleaseTest, key: KeyCode, t0: Instant, events: &[(u64, bool)]) {
        for &(at, is_press) in events {
            if is_press {
                test.process_event(&press_at(key, t0 + ms(at), 0));
            } else {
                test.process_event(&release_at(key, t0 + ms(at)));
            }
        }
    }

    fn row<'a>(results: &'a [TestResult], label: &str) -> &'a TestResult {
        results
            .iter()
            .find(|r| r.label == label)
            .unwrap_or_else(|| panic!("no '{}' row in {:?}", label, results))
    }

    #[test]
    fn chatter_shortly_after_release_is_detected() {
        // Worn switch on a 125 Hz keyboard: as the key comes up the contact
        // re-closes two reports (16 ms) after the release, for one report
        // (8 ms). The old 5 ms window could never see it.
        let mut test = HoldReleaseTest::default();
        let t0 = Instant::now();
        feed(
            &mut test,
            KEY,
            t0,
            &[(0, true), (72, false), (88, true), (96, false)],
        );
        assert_eq!(test.total_bounces(), 1);
        assert_eq!(test.bouncy_keys(), vec![(KEY, 1)]);
        // Once is worth a look, as the finding says, not yet a fault
        let results = test.get_results();
        assert_eq!(
            row(&results, "Bounces Detected").status,
            ResultStatus::Warning
        );
        let key_row = row(&results, &format!("  {}", key_name(KEY)));
        assert_eq!(key_row.status, ResultStatus::Warning);
        assert_eq!(key_row.value, "1 bounce");
        assert!(!results.iter().any(|r| r.status == ResultStatus::Error));

        // The key bounces again: a fault
        feed(
            &mut test,
            KEY,
            t0 + ms(500),
            &[(0, true), (72, false), (88, true), (96, false)],
        );
        let results = test.get_results();
        assert_eq!(
            row(&results, "Bounces Detected").status,
            ResultStatus::Error
        );
        let key_row = row(&results, &format!("  {}", key_name(KEY)));
        assert_eq!(key_row.status, ResultStatus::Error);
        assert_eq!(key_row.value, "2 bounces");
    }

    #[test]
    fn chatter_by_short_press_to_press_gap_is_detected() {
        // 15 ms blip, released, and registered again 23 ms later: the release
        // gap alone is over the window but 38 ms press-to-press is no finger.
        let mut test = HoldReleaseTest::default();
        let t0 = Instant::now();
        feed(
            &mut test,
            KEY,
            t0,
            &[(0, true), (15, false), (38, true), (100, false)],
        );
        assert_eq!(test.total_bounces(), 1);
    }

    #[test]
    fn release_and_press_bounce_are_detected_at_1000_and_125_hz() {
        // (events, what happened): every timeline is one keystroke whose
        // switch closed again for a moment, on a 1 ms or an 8 ms report grid
        let cases: [(&[(u64, bool)], &str); 6] = [
            (
                &[(0, true), (85, false), (88, true), (91, false)],
                "1000 Hz release bounce: re-closed 3 ms after the release, for 3 ms",
            ),
            (
                &[(0, true), (3, false), (7, true), (90, false)],
                "1000 Hz press bounce: opened 3 ms after the press, for 4 ms",
            ),
            (
                &[(0, true), (12, false), (18, true), (95, false)],
                "1000 Hz bottom-out chatter 12 ms into the press",
            ),
            (
                &[(0, true), (72, false), (80, true), (88, false)],
                "125 Hz release bounce, one report each",
            ),
            (
                &[(0, true), (72, false), (88, true), (104, false)],
                "125 Hz release bounce, two reports each",
            ),
            (
                &[(0, true), (8, false), (16, true), (96, false)],
                "125 Hz press bounce",
            ),
        ];
        for (events, what) in cases {
            let mut test = HoldReleaseTest::default();
            feed(&mut test, KEY, Instant::now(), events);
            assert_eq!(test.bouncy_keys(), vec![(KEY, 1)], "{}", what);
        }
    }

    #[test]
    fn a_fast_re_press_is_judged_when_it_ends() {
        // A re-press 2 ms after a 80 ms keystroke: a release bounce if it
        // ends at once, a late radio report if a finger holds it
        let mut test = HoldReleaseTest::default();
        let t0 = Instant::now();
        feed(&mut test, KEY, t0, &[(0, true), (80, false), (82, true)]);
        assert_eq!(test.total_bounces(), 0, "not judged while down");
        feed(&mut test, KEY, t0, &[(85, false)]);
        assert_eq!(test.total_bounces(), 1);

        let mut test = HoldReleaseTest::default();
        feed(
            &mut test,
            KEY,
            t0,
            &[(0, true), (80, false), (82, true), (140, false)],
        );
        assert_eq!(test.total_bounces(), 0);
        // A chain of blips counts every extra registration
        let mut test = HoldReleaseTest::default();
        feed(
            &mut test,
            KEY,
            t0,
            &[
                (0, true),
                (60, false),
                (62, true),
                (64, false),
                (66, true),
                (68, false),
                (70, true),
                (130, false),
            ],
        );
        assert_eq!(test.total_bounces(), 3);
    }

    #[test]
    fn each_chatter_counts_once() {
        // press, 2 ms blip release, re-press: one doubled keystroke, one bounce
        let mut test = HoldReleaseTest::default();
        let t0 = Instant::now();
        feed(
            &mut test,
            KEY,
            t0,
            &[(0, true), (1, false), (2, true), (90, false)],
        );
        assert_eq!(test.total_bounces(), 1);
    }

    #[test]
    fn fast_human_typing_is_not_bounce() {
        // Double letters and fast same-key drumming by a real person: holds
        // of 35-80 ms, release -> press gaps of 30+ ms, press -> press 70+ ms.
        let mut test = HoldReleaseTest::default();
        let t0 = Instant::now();
        feed(
            &mut test,
            KEY,
            t0,
            &[
                (0, true),
                (62, false),
                (110, true), // "ee" in normal typing
                (175, false),
                (400, true), // drumming at ~13 Hz with uneven timing
                (437, false),
                (470, true),
                (512, false),
                (548, true),
                (583, false),
                (621, true),
                (660, false),
            ],
        );
        // Rolled typing of different keys overlapping by a few ms
        let t1 = t0 + ms(1000);
        for (i, key) in [30u16, 31, 32, 33].iter().enumerate() {
            let at = t1 + ms(i as u64 * 4);
            test.process_event(&press_at(KeyCode(*key), at, 0));
            test.process_event(&release_at(KeyCode(*key), at + ms(60)));
        }
        // A light graze: very short press, never re-registered
        feed(
            &mut test,
            KeyCode(34),
            t0 + ms(2000),
            &[(0, true), (8, false)],
        );

        assert_eq!(test.total_bounces(), 0, "{:?}", test.bouncy_keys());
        assert_eq!(
            row(&test.get_results(), "Bounces Detected").status,
            ResultStatus::Ok
        );
    }

    #[test]
    fn radio_bunched_double_tap_is_not_bounce() {
        // "ee" typed on a Bluetooth keyboard: the first release was held
        // back by the radio and arrived 0.2 ms before the next press. Both
        // keystrokes are a finger's (60+ ms down), so nothing chattered.
        let mut test = HoldReleaseTest::default();
        test.note_wireless_keys(&[KEY]);
        let t0 = Instant::now();
        let us = Duration::from_micros;
        test.process_event(&press_at(KEY, t0, 0));
        test.process_event(&release_at(KEY, t0 + us(109_800)));
        test.process_event(&press_at(KEY, t0 + us(110_000), 0));
        test.process_event(&release_at(KEY, t0 + ms(175)));
        assert_eq!(test.total_bounces(), 0, "{:?}", test.bouncy_keys());

        // The same over a 125 Hz 2.4 GHz receiver, which hands over one
        // queued report per poll: release and press 8 ms apart
        let receiver_tap = [(0, true), (112, false), (120, true), (184, false)];
        feed(&mut test, KEY, t0 + ms(1000), &receiver_tap);
        assert_eq!(test.total_bounces(), 0, "{:?}", test.bouncy_keys());
        // Whatever the link: on a receiver taken for a cable it is not
        // judged either
        test.note_wireless_keys(&[]);
        feed(&mut test, KEY, t0 + ms(2000), &receiver_tap);
        assert_eq!(
            row(&test.get_results(), "Bounces Detected").status,
            ResultStatus::Ok
        );
    }

    #[test]
    fn a_contact_dropping_out_under_a_held_key_is_a_bounce() {
        // A worn switch on a wired keyboard: Space held for 2 s opens for
        // 3 ms at 1.2 s. No finger lets go of a held key and presses it
        // again that fast.
        let mut test = HoldReleaseTest::default();
        let t0 = Instant::now();
        let dropout = [(0, true), (1200, false), (1203, true), (2000, false)];
        feed(&mut test, KEY, t0, &dropout);
        assert_eq!(test.bouncy_keys(), vec![(KEY, 1)]);
        // Over a radio it is counted too, as something to check on the cable
        test.note_wireless_keys(&[KEY]);
        feed(&mut test, KEY, t0 + ms(3000), &dropout);
        assert_eq!(test.bouncy_keys(), vec![(KEY, 2)]);
        assert_eq!(test.wireless_bounces(KEY), 1);

        // A contact that keeps dropping out under the held key: each time
        // counts, the hold going on from the finger's press
        let mut test = HoldReleaseTest::default();
        feed(
            &mut test,
            KEY,
            t0,
            &[
                (0, true),
                (1200, false),
                (1203, true),
                (1250, false),
                (1254, true),
                (1300, false),
                (1302, true),
                (2000, false),
            ],
        );
        assert_eq!(test.bouncy_keys(), vec![(KEY, 3)]);
        // and the next keystroke, a typed one, starts a hold of its own
        feed(
            &mut test,
            KEY,
            t0 + ms(3000),
            &[(0, true), (80, false), (95, true), (170, false)],
        );
        assert_eq!(test.bouncy_keys(), vec![(KEY, 3)]);

        // Released after a long hold and pressed again by a finger 40 ms
        // later: no bounce
        let mut test = HoldReleaseTest::default();
        feed(
            &mut test,
            KEY,
            t0,
            &[(0, true), (1200, false), (1240, true), (2000, false)],
        );
        assert_eq!(test.total_bounces(), 0);
    }

    #[test]
    fn on_a_keyboard_with_no_radio_any_fast_re_press_is_a_bounce() {
        // A laptop's own keyboard (i8042): no radio can deliver a release
        // late, so a contact dropping out for 5 ms in the middle of an
        // ordinary keystroke is the switch
        let mut test = HoldReleaseTest::default();
        test.note_radio_free_keys(&[KEY]);
        let t0 = Instant::now();
        let dropout = [(0, true), (70, false), (75, true), (150, false)];
        feed(&mut test, KEY, t0, &dropout);
        assert_eq!(test.bouncy_keys(), vec![(KEY, 1)]);
        assert_eq!(test.wireless_bounces(KEY), 0);
        // On a USB keyboard, which may be a receiver taken for a cable, the
        // same timeline is also a double tap a radio bunched: not judged
        test.note_radio_free_keys(&[]);
        feed(&mut test, KEY, t0 + ms(1000), &dropout);
        assert_eq!(test.bouncy_keys(), vec![(KEY, 1)]);

        // Fast typing and drumming on the laptop's keyboard is still clean
        let mut test = HoldReleaseTest::default();
        test.note_radio_free_keys(&[KEY]);
        feed(
            &mut test,
            KEY,
            t0,
            &[
                (0, true),
                (62, false),
                (110, true),
                (175, false),
                (400, true),
                (437, false),
                (470, true),
                (512, false),
            ],
        );
        assert_eq!(test.total_bounces(), 0);
        // Reset forgets which keyboard the key came from
        test.reset();
        feed(&mut test, KEY, t0 + ms(2000), &dropout);
        assert_eq!(test.total_bounces(), 0);
    }

    #[test]
    fn radio_bunched_fast_drumming_is_not_bounce() {
        // Two fingers drumming one key at 15 Hz (67 ms per tap, 27 ms down),
        // about the fastest anyone repeats a key, over a radio that delivers
        // every release late, with the next press (0.1 ms before it). Each
        // tap shows up as a 67 ms hold with no gap.
        let mut test = HoldReleaseTest::default();
        let t0 = Instant::now();
        let us = Duration::from_micros;
        for i in 0..30u64 {
            let down = t0 + ms(i * 67);
            test.process_event(&press_at(KEY, down, 0));
            let up = if i % 3 == 2 {
                down + ms(27) // this one came through on time
            } else {
                down + ms(67) - us(100)
            };
            test.process_event(&release_at(KEY, up));
        }
        assert_eq!(test.total_bounces(), 0, "{:?}", test.bouncy_keys());
    }

    #[test]
    fn a_radio_stall_that_delivers_a_whole_keystroke_is_not_a_verdict() {
        // A 2.4 GHz link stalls for ~110 ms during fast tapping and then
        // delivers release, press and release together. That has the shape
        // of a release bounce, so it is counted, but over a wireless link it
        // is only something to check, never a fault however often it happens.
        let mut test = HoldReleaseTest::default();
        test.note_wireless_keys(&[KEY]);
        let t0 = Instant::now();
        let us = Duration::from_micros;
        for stall in 0..3u64 {
            let s = t0 + ms(stall * 1000);
            test.process_event(&press_at(KEY, s, 0));
            test.process_event(&release_at(KEY, s + ms(150)));
            test.process_event(&press_at(KEY, s + ms(150) + us(80), 0));
            test.process_event(&release_at(KEY, s + ms(150) + us(160)));
        }
        assert_eq!(test.bouncy_keys(), vec![(KEY, 3)]);
        assert_eq!(test.wireless_bounces(KEY), 3);
        assert!(!bounces_are_fault(3, 3));
        let results = test.get_results();
        let bounces = row(&results, "Bounces Detected");
        assert_eq!(bounces.status, ResultStatus::Warning);
        assert!(bounces.value.contains("wireless"), "{:?}", bounces);
        assert!(!results.iter().any(|r| r.status == ResultStatus::Error));

        // A key typed on a wired keyboard next to it is still judged
        feed(
            &mut test,
            KeyCode(30),
            t0 + ms(5000),
            &[(0, true), (80, false), (82, true), (84, false)],
        );
        feed(
            &mut test,
            KeyCode(30),
            t0 + ms(5300),
            &[(0, true), (2, false), (5, true), (84, false)],
        );
        assert_eq!(test.wireless_bounces(KeyCode(30)), 0);
        assert_eq!(
            row(&test.get_results(), "Bounces Detected").status,
            ResultStatus::Error
        );

        // Reset (a retest on the cable) forgets the link
        test.reset();
        feed(
            &mut test,
            KEY,
            t0 + ms(6000),
            &[(0, true), (80, false), (82, true), (84, false)],
        );
        assert_eq!(test.wireless_bounces(KEY), 0);
        let bounces = row(&test.get_results(), "Bounces Detected").clone();
        assert_eq!(bounces.status, ResultStatus::Warning);
        assert!(!bounces.value.contains("wireless"), "{:?}", bounces);
        // and judges the cable's bounces alone
        feed(
            &mut test,
            KEY,
            t0 + ms(6300),
            &[(0, true), (80, false), (82, true), (84, false)],
        );
        assert_eq!(
            row(&test.get_results(), "Bounces Detected").status,
            ResultStatus::Error
        );
    }

    #[test]
    fn bounces_are_put_down_to_the_link_they_came_over() {
        // A laptop with a Bluetooth keyboard: E typed on the Bluetooth one
        // through a radio stall, then on the laptop's own keyboard, whose
        // switch chatters twice. The radio does not excuse the laptop's key.
        let mut test = HoldReleaseTest::default();
        let t0 = Instant::now();
        let us = Duration::from_micros;
        test.note_wireless_keys(&[KEY]);
        test.process_event(&press_at(KEY, t0, 0));
        test.process_event(&release_at(KEY, t0 + ms(150)));
        test.process_event(&press_at(KEY, t0 + ms(150) + us(80), 0));
        test.process_event(&release_at(KEY, t0 + ms(150) + us(160)));
        assert_eq!(test.wireless_bounces(KEY), 1);
        let results = test.get_results();
        assert_eq!(
            row(&results, "Bounces Detected").status,
            ResultStatus::Warning
        );

        // Later polls bring events of the laptop keyboard only
        test.note_wireless_keys(&[]);
        let chatter = [(0, true), (80, false), (82, true), (85, false)];
        let key_label = format!("  {}", key_name(KEY));
        feed(&mut test, KEY, t0 + ms(1000), &chatter);
        assert!(!bounces_are_fault(2, test.wireless_bounces(KEY)));
        // One on each link: the view says what the finding says
        let results = test.get_results();
        let bounces = row(&results, "Bounces Detected");
        assert_eq!(bounces.status, ResultStatus::Warning);
        assert!(!bounces.value.contains("wireless"), "{:?}", bounces);
        let key_row = row(&results, &key_label);
        assert_eq!(key_row.status, ResultStatus::Warning);
        assert_eq!(key_row.value, "2 bounces (1 wireless)");

        feed(&mut test, KEY, t0 + ms(2000), &chatter);
        assert_eq!(test.bouncy_keys(), vec![(KEY, 3)]);
        assert_eq!(test.wireless_bounces(KEY), 1);
        assert!(bounces_are_fault(3, 1));
        let results = test.get_results();
        assert_eq!(
            row(&results, "Bounces Detected").status,
            ResultStatus::Error
        );
        let key_row = row(&results, &key_label);
        assert_eq!(key_row.status, ResultStatus::Error);
        assert_eq!(key_row.value, "3 bounces (1 wireless)");
    }

    #[test]
    fn bounces_that_something_else_explains_are_no_fault() {
        let key = |total, wireless, while_held| KeyBounces {
            key: KeyCode(17),
            total,
            wireless,
            while_held,
        };
        for (bounces, fault, explained) in [
            (key(1, 0, 0), false, ""),
            (key(2, 0, 0), true, ""),
            (key(3, 0, 3), false, "while held"),
            (key(4, 1, 2), false, "1 wireless, 2 while held"),
            (key(4, 0, 2), true, "2 while held"),
        ] {
            assert_eq!(bounces.is_fault(), fault, "{bounces:?}");
            assert_eq!(bounces.explained(), explained);
        }
        assert_eq!(key(1, 0, 0).count(), "1 bounce");
        assert_eq!(key(2, 0, 0).count(), "2 bounces");
    }

    #[test]
    fn the_faulty_keys_are_listed_first() {
        // Six keys bounced once and one twice: the one that is a fault comes
        // first whatever the map order, and none of the others is left out
        let mut test = HoldReleaseTest::default();
        let t0 = Instant::now();
        let chatter = [(0, true), (80, false), (82, true), (85, false)];
        for (i, key) in [16u16, 17, 18, 19, 20, 21, 22].iter().enumerate() {
            let at = t0 + ms(i as u64 * 1000);
            feed(&mut test, KeyCode(*key), at, &chatter);
            if *key == 22 {
                feed(&mut test, KeyCode(*key), at + ms(500), &chatter);
            }
        }
        let results = test.get_results();
        assert_eq!(
            row(&results, "Bounces Detected").status,
            ResultStatus::Error
        );
        let listed: Vec<&TestResult> = results
            .iter()
            .skip_while(|r| r.label != "--- Bouncy Keys ---")
            .skip(1)
            .take_while(|r| r.label.starts_with("  "))
            .collect();
        assert_eq!(listed.len(), 7, "{:?}", listed);
        assert_eq!(listed[0].label, format!("  {}", key_name(KeyCode(22))));
        assert_eq!(listed[0].status, ResultStatus::Error);
        assert!(listed[1..]
            .iter()
            .all(|r| r.status == ResultStatus::Warning));
    }

    #[test]
    fn switch_chatter_rules() {
        let short = Some(ms(MIN_FINGER_HOLD_MS - 1));
        let finger = Some(ms(MIN_FINGER_HOLD_MS));
        // press bounce: the keystroke before the re-press was a blip
        assert!(is_switch_chatter(short, None));
        // release bounce: the re-press itself is a blip
        assert!(is_switch_chatter(finger, short));
        // two holds a finger makes, however close together they arrived
        assert!(!is_switch_chatter(finger, finger));
        // still down, after a finger's keystroke: nothing to say yet
        assert!(!is_switch_chatter(finger, None));
        assert!(!is_switch_chatter(None, None));

        // after a finger's keystroke: a held key, or a keyboard with no radio
        assert!(!is_contact_dropout(finger, false));
        assert!(!is_contact_dropout(Some(ms(HELD_KEY_MS - 1)), false));
        assert!(is_contact_dropout(Some(ms(HELD_KEY_MS)), false));
        assert!(is_contact_dropout(finger, true));

        assert!(!bounces_are_fault(1, 0));
        assert!(bounces_are_fault(2, 0));
        // only the bounces that came over a cable count towards a fault
        assert!(!bounces_are_fault(2, 1));
        assert!(!bounces_are_fault(5, 5));
        assert!(bounces_are_fault(5, 3));
    }

    #[test]
    fn driver_auto_released_keys_are_not_bounce() {
        // A laptop volume key with an atkbd force-release quirk, held for a
        // second: typematic make codes every 33 ms, each released by the
        // driver a few µs later. The key never reports its own release.
        let mut test = HoldReleaseTest::default();
        let vol = KeyCode(115);
        let t0 = Instant::now();
        let mut at = t0;
        for i in 0..25u64 {
            test.process_event(&press_at(vol, at, 0));
            test.process_event(&release_at(vol, at + Duration::from_micros(5)));
            at += if i == 0 {
                ms(250)
            } else {
                Duration::from_micros(33_333)
            };
        }
        assert_eq!(test.total_bounces(), 0, "{:?}", test.bouncy_keys());

        // A normal key chattering on its very first keystroke is still caught
        feed(
            &mut test,
            KEY,
            t0 + ms(2000),
            &[(0, true), (1, false), (3, true), (80, false)],
        );
        assert_eq!(test.bouncy_keys(), vec![(KEY, 1)]);
    }

    #[test]
    fn old_five_ms_setting_is_raised_to_a_useful_window() {
        let mut test = HoldReleaseTest::new(5);
        assert_eq!(test.bounce_window_ms(), MIN_BOUNCE_WINDOW_MS);
        let t0 = Instant::now();
        feed(
            &mut test,
            KEY,
            t0,
            &[(0, true), (70, false), (82, true), (90, false)],
        );
        assert_eq!(test.total_bounces(), 1);
    }

    #[test]
    fn bounce_window_setter_applies_and_clamps() {
        let mut test = HoldReleaseTest::default();
        assert_eq!(test.bounce_window_ms(), DEFAULT_BOUNCE_WINDOW_MS);

        test.set_bounce_window_ms(30);
        assert_eq!(test.bounce_window_ms(), 30);
        let t0 = Instant::now();
        // 25 ms release -> re-press: inside a 30 ms window, outside the default
        feed(
            &mut test,
            KEY,
            t0,
            &[(0, true), (60, false), (85, true), (93, false)],
        );
        assert_eq!(test.total_bounces(), 1);

        test.set_bounce_window_ms(500);
        assert_eq!(test.bounce_window_ms(), MAX_BOUNCE_WINDOW_MS);
        test.set_bounce_window_ms(0);
        assert_eq!(test.bounce_window_ms(), MIN_BOUNCE_WINDOW_MS);
    }

    #[test]
    fn terminal_timestamps_do_not_judge_bounce() {
        // Two real presses read in the same frame look 1 ms apart on a
        // terminal; that must not become a "bounce".
        let mut test = HoldReleaseTest::default();
        test.set_input_source(InputSource::TerminalWithRelease);
        let t0 = Instant::now();
        feed(
            &mut test,
            KEY,
            t0,
            &[(0, true), (1, false), (2, true), (60, false)],
        );
        assert_eq!(test.total_bounces(), 0);
        assert!(!test.bounce_measurable());

        let results = test.get_results();
        let bounce = row(&results, "Bounces Detected");
        assert_eq!(bounce.status, ResultStatus::Info);
        assert!(bounce.value.contains("n/a"));
        assert!(!results.iter().any(|r| r.status == ResultStatus::Ok));
    }

    #[test]
    fn press_only_input_does_not_invent_bounce_or_hold_times() {
        // Synthesized release at the top of the loop and a re-press handled
        // right after the draw used to land inside the window.
        let mut test = HoldReleaseTest::default();
        test.set_input_source(InputSource::TerminalPressOnly);
        let t0 = Instant::now();
        feed(&mut test, KEY, t0, &[(0, true), (120, false), (123, true)]);
        assert_eq!(test.total_bounces(), 0);
        let results = test.get_results();
        assert!(row(&results, "Bounces Detected").value.contains("n/a"));
        assert!(row(&results, "Avg Hold Time").value.contains("n/a"));
    }

    #[test]
    fn nothing_pressed_is_not_reported_as_clean() {
        let test = HoldReleaseTest::default();
        let bounce = row(&test.get_results(), "Bounces Detected").clone();
        assert_eq!(bounce.status, ResultStatus::Info);
    }

    #[test]
    fn hold_time_is_measured_with_real_releases() {
        let mut test = HoldReleaseTest::default();
        let t0 = Instant::now();
        feed(&mut test, KEY, t0, &[(0, true), (80, false)]);
        assert!((test.avg_hold_ms().unwrap() - 80.0).abs() < 0.5);
        assert_eq!(
            test.min_hold_by_key(),
            vec![(KEY, test.avg_hold_ms().unwrap())]
        );
    }

    #[test]
    fn reset_keeps_settings() {
        let mut test = HoldReleaseTest::new(30);
        test.set_input_source(InputSource::TerminalWithRelease);
        let t0 = Instant::now();
        feed(&mut test, KEY, t0, &[(0, true), (50, false)]);
        test.reset();
        assert_eq!(test.total_presses(), 0);
        assert_eq!(test.bounce_window_ms(), 30);
        assert!(!test.bounce_measurable());
    }

    #[test]
    fn press_rate_is_typing_pace_not_autorepeat() {
        // Typing three different keys 100 ms apart: 10 presses per second,
        // labelled as what it is
        let mut test = HoldReleaseTest::default();
        let t0 = Instant::now();
        for (i, key) in [30u16, 31, 32].iter().enumerate() {
            feed(
                &mut test,
                KeyCode(*key),
                t0 + ms(i as u64 * 100),
                &[(0, true), (50, false)],
            );
        }
        assert!((test.press_rate_hz().unwrap() - 10.0).abs() < 0.01);
        let results = test.get_results();
        assert_eq!(
            row(&results, "Press Rate (any keys)").value,
            "10.0 presses/sec"
        );
        assert!(!results.iter().any(|r| r.label.contains("Repeat")));
        // Holding a key adds nothing: its autorepeat never arrives
        let mut test = HoldReleaseTest::default();
        feed(&mut test, KEY, t0, &[(0, true), (1500, false)]);
        assert!(test.press_rate_hz().is_none());
    }

    #[test]
    fn is_chatter_press_rules() {
        let t0 = Instant::now();
        let w = ms(DEFAULT_BOUNCE_WINDOW_MS);
        // first press of a key
        assert!(!is_chatter_press(t0, None, None, w));
        // 19 ms after release: chatter; 21 ms (with a long press before): not
        assert!(is_chatter_press(
            t0 + ms(119),
            Some(t0),
            Some(t0 + ms(100)),
            w
        ));
        assert!(!is_chatter_press(
            t0 + ms(121),
            Some(t0),
            Some(t0 + ms(100)),
            w
        ));
        // 39 ms press-to-press: chatter; 41 ms: not
        assert!(is_chatter_press(
            t0 + ms(39),
            Some(t0),
            Some(t0 + ms(10)),
            w
        ));
        assert!(!is_chatter_press(
            t0 + ms(41),
            Some(t0),
            Some(t0 + ms(10)),
            w
        ));
    }
}
