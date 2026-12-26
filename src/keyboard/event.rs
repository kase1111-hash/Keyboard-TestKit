//! Keyboard event types and crossterm-based listener

use super::legends::Legend;
use super::terminal::{LayoutTrust, TerminalKeys, TerminalKind};
use super::KeyCode;
use crossterm::event::{
    KeyCode as CtKeyCode, KeyEvent as CtKeyEvent, KeyEventKind, KeyEventState, KeyModifiers,
};
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Type of keyboard event
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyEventType {
    /// Key was pressed down
    Press,
    /// Key was released
    Release,
}

/// A keyboard event with timing information
#[derive(Debug, Clone)]
pub struct KeyEvent {
    /// The key code
    pub key: KeyCode,
    /// Type of event (press/release)
    pub event_type: KeyEventType,
    /// When the event occurred
    pub timestamp: Instant,
    /// Time since last event (for polling rate calculation)
    pub delta_us: u64,
}

impl KeyEvent {
    pub fn new(key: KeyCode, event_type: KeyEventType, timestamp: Instant, delta_us: u64) -> Self {
        Self {
            key,
            event_type,
            timestamp,
            delta_us,
        }
    }
}

/// How long a key stays "pressed" after its last autorepeat report when the
/// terminal cannot report key releases. It is also the longest gap between
/// two reports that still counts as autorepeat. OS autorepeat intervals are
/// typically 30-50 ms (X11 40 ms, Windows ~33 ms, GNOME 30 ms, macOS 30-90 ms),
/// so a held key keeps refreshing this timer.
pub const AUTO_RELEASE_TIMEOUT: Duration = Duration::from_millis(120);

/// Autorepeat practically never starts sooner than this after a key goes
/// down: the shortest delay the Windows and macOS settings offer is 250 ms and
/// 225 ms, and desktop defaults are 500-660 ms. A second report of the same
/// key inside this window is therefore a genuine new press, or chatter.
const MIN_AUTOREPEAT_DELAY: Duration = Duration::from_millis(200);

/// How long a tapped key that never started repeating stays "pressed". It
/// must outlast the autorepeat delay so a held key is not released before its
/// first repeat arrives: 750 ms covers the common defaults (Windows/GNOME
/// 500 ms, KDE 600 ms, X11 660 ms) plus read latency.
const INITIAL_HOLD_TIMEOUT: Duration = Duration::from_millis(750);

/// Longest autorepeat delay common settings offer (Windows 1 s, macOS 1.8 s).
/// A report this soon after a press that has not repeated yet may
/// be that press' first autorepeat even after [`INITIAL_HOLD_TIMEOUT`] released
/// it, so it is only counted once no repeat cadence follows.
const MAX_AUTOREPEAT_DELAY: Duration = Duration::from_secs(2);

/// Two reports of the same key closer together than this did not come from a
/// finger: even drumming on one key with two fingers stays above ~60 ms
/// (16 Hz). They are autorepeat (20 Hz or faster: X11 and KDE 25 Hz, GNOME
/// and Windows ~30 Hz by default) or reports that a stalled read delivered
/// at once. The one exception is the first report after an idle key's press,
/// which autorepeat cannot produce: that is switch chatter.
const MIN_REPRESS_GAP: Duration = Duration::from_millis(50);

/// How long an ordinary keystroke holds the key down: assumed where the
/// terminal does not say when a key came up although it reports releases.
const TYPICAL_TAP: Duration = Duration::from_millis(100);

const CAPS_LOCK: KeyCode = KeyCode(58);

/// macOS reports Caps Lock when its state changes (see
/// [`KeyboardListener::caps_lock_changed_at`]), but a terminal may still send
/// the release of a tap: one this soon after the press is no new keystroke.
const CAPS_LOCK_TAP_MAX: Duration = Duration::from_millis(300);

/// Per-key bookkeeping of the listener.
#[derive(Debug, Clone, Copy)]
struct KeyTrack {
    /// Whether the tests currently see this key as down
    down: bool,
    /// Timestamp of the last press emitted for this key
    pressed_at: Instant,
    /// Last time the terminal reported this key (press or repeat)
    last_report: Instant,
    /// Autorepeat was seen for the current press (with release reporting:
    /// repeated presses, which only the Windows console sends)
    repeated: bool,
    /// Press-only mode: a report late enough to be the press' first
    /// autorepeat, but possibly a new tap. The next report (repeat cadence or
    /// not) or [`AUTO_RELEASE_TIMEOUT`] of silence decides.
    pending: Option<Instant>,
    /// The key was idle before this press, so no autorepeat can be running:
    /// a report right after it is chatter (see [`MIN_REPRESS_GAP`]).
    idle_before: bool,
    /// The press was a UI command, not test input (see
    /// [`KeyboardListener::swallow_press`]): it, its autorepeat and its
    /// release are not emitted.
    silent: bool,
    /// The press typed a character other than a letter, so the key it maps
    /// to depends on the layout and on Shift/AltGr (see
    /// [`KeyboardListener::send_release_with`])
    symbol: bool,
    /// The press typed a letter, which only AltGr turns into another character
    letter: bool,
    /// The press was typed with Shift or AltGr held
    shifted: bool,
    /// The latest report of the key (press or autorepeat) was typed with
    /// Shift or AltGr held
    latest_shifted: bool,
    /// Another key code this key's autorepeat now arrives as, because Shift
    /// or AltGr was let go while it repeated (see [`KeyboardListener`])
    alias: Option<KeyCode>,
    /// Gap between the key's last two autorepeat reports (release reporting:
    /// repeated presses), which sets its repeat window (see
    /// [`KeyTrack::repeat_window`])
    repeat_interval: Option<Duration>,
    /// The key was a held-back press settled as a key of its own (see
    /// [`HeldBack`]): the key down whose autorepeat it may still have been.
    /// The two come up together, unless that key comes up first without
    /// Shift/AltGr (see [`KeyboardListener::send_release_with`]).
    repeat_of: Option<KeyCode>,
    /// When to call the key released, if its release is not reported (see
    /// [`KeyboardListener::caps_lock_changed_at`])
    release_at: Option<Instant>,
}

impl KeyTrack {
    fn pressed(now: Instant) -> Self {
        Self {
            down: true,
            pressed_at: now,
            last_report: now,
            repeated: false,
            pending: None,
            idle_before: false,
            silent: false,
            symbol: false,
            letter: false,
            shifted: false,
            latest_shifted: false,
            alias: None,
            repeat_interval: None,
            repeat_of: None,
            release_at: None,
        }
    }

    /// How long after its last report the key may still be repeating:
    /// [`AUTO_RELEASE_TIMEOUT`], or one and a half of its repeat interval when
    /// it repeats slower (the slow end of the Windows repeat-rate setting is
    /// ~400 ms between repeats, Filter Keys up to 2 s).
    fn repeat_window(&self) -> Duration {
        self.repeat_interval
            .map_or(AUTO_RELEASE_TIMEOUT, |interval| {
                AUTO_RELEASE_TIMEOUT.max(interval * 3 / 2)
            })
    }

    /// The key of `event` going down.
    fn typed(event: &CtKeyEvent, now: Instant) -> Self {
        let shifted = level_shifted(event.modifiers);
        Self {
            symbol: typed_char(event).is_some_and(|c| !c.is_alphabetic()),
            letter: typed_char(event).is_some_and(char::is_alphabetic),
            shifted,
            latest_shifted: shifted,
            ..Self::pressed(now)
        }
    }
}

/// Release-reporting mode: the press of a new key code that may instead be
/// the autorepeat of a key already down, typed under another Shift/AltGr
/// level (see [`KeyboardListener`]). It is held back until the next report
/// decides.
#[derive(Debug, Clone, Copy)]
struct HeldBack {
    /// The key code reported
    key: KeyCode,
    /// The key down whose autorepeat it may be
    of: KeyCode,
    /// When it was reported
    at: Instant,
    /// How long the next report may take to show it was `of`'s autorepeat
    /// (see [`KeyTrack::repeat_window`])
    window: Duration,
    /// What it typed, should it be a key of its own
    track: KeyTrack,
}

/// Whether `modifiers` select another character on the same key: Shift, or
/// AltGr (reported as Ctrl+Alt on Windows).
fn level_shifted(modifiers: KeyModifiers) -> bool {
    modifiers.contains(KeyModifiers::SHIFT) || altgr(modifiers)
}

fn altgr(modifiers: KeyModifiers) -> bool {
    modifiers.contains(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

/// The character of a key that is known by what it types: which key that is
/// depends on the layout, and which character on Shift and AltGr.
fn typed_char(event: &CtKeyEvent) -> Option<char> {
    match event.code {
        CtKeyCode::Char(c) if !event.state.contains(KeyEventState::KEYPAD) => Some(c),
        _ => None,
    }
}

/// A key event the listener has decided to emit.
type Emit = (Instant, KeyCode, KeyEventType);

/// Midpoint of two instants (`b` not before `a`).
fn midpoint(a: Instant, b: Instant) -> Instant {
    a + b.saturating_duration_since(a) / 2
}

/// Keyboard listener that converts crossterm key events to KeyEvents.
///
/// This listener is fed crossterm events from the main loop and translates
/// them into the internal [`KeyEvent`] format for test processing.
///
/// Most terminals only report key *presses*, and a held key arrives as a
/// stream of identical presses (OS autorepeat). When release reporting is not
/// available (see [`KeyboardListener::set_release_reporting`]) the listener
/// tells the two apart from their timing:
///
/// - a report within 200 ms of the key's press is a new press (autorepeat
///   cannot have started yet), so fast taps and chatter are counted, unless
///   it comes faster than a finger can press again ([`MIN_REPRESS_GAP`]):
///   that is autorepeat, so a held key never turns into a burst of presses;
/// - a later report is held back until the next one shows whether it starts
///   a repeat cadence (gap below [`AUTO_RELEASE_TIMEOUT`]) or was another tap;
/// - releases are synthesized 750 ms after a press that never repeated (longer
///   than common autorepeat delays, so a held key is not cut short), or
///   [`AUTO_RELEASE_TIMEOUT`] after the last autorepeat.
///
/// Synthesized releases are estimates, so hold times and rollover are not
/// measurable in this mode.
///
/// The Windows console reports releases, but it names a key by the
/// character it types under the modifiers held at that moment, and reports
/// autorepeat as more presses. Holding German Shift+2 (`"`) until it repeats
/// and letting go of Shift first makes the repeats type `2`, another key
/// code. A press of a new key code that drops Shift/AltGr while the key
/// pressed last typed a non-letter with them and is still repeating (its
/// last report less than its repeat window ago: [`AUTO_RELEASE_TIMEOUT`], or
/// one and a half repeat intervals at slow repeat rates), or is due to start
/// repeating (down for an autorepeat delay), is therefore held back: if,
/// within that window, the new code is reported again or comes up, or the
/// held key is reported at its own code again (Shift/AltGr back down), the
/// new code was that key's autorepeat (a key that has just gone down cannot
/// repeat before the autorepeat delay, and a key going down ends the
/// autorepeat of the one before), and the key stays one keystroke until it
/// comes up. Otherwise it is a key of its own, reported with the time it
/// went down, but it and the held key come up together: whichever character
/// the physical key comes up as, neither is left down. Only when the held
/// key comes up first typing a character without Shift/AltGr does the new
/// key stay down: that character is what the held key's autorepeat would
/// have typed, so the new code was not it. The cost: a
/// different key tapped shorter than that window while such a symbol key is
/// still down (Shift already up), repeating or down for an autorepeat delay,
/// is taken for the symbol key's last repeat, and one held longer comes up
/// together with it, which is better than leaving a key down for good (a
/// stuck key on a healthy keyboard). Terminals using the kitty protocol name
/// the key itself whatever Shift/AltGr types, so presses are never held back
/// there.
pub struct KeyboardListener {
    /// Timestamp of the last event that was emitted (for `delta_us`)
    last_event: Option<Instant>,
    event_tx: mpsc::Sender<KeyEvent>,
    /// Whether the event channel is still connected
    channel_alive: bool,
    /// Whether the terminal reports real key releases (kitty protocol / Windows)
    release_reporting: bool,
    /// Keys seen recently, down or recently released
    keys: HashMap<KeyCode, KeyTrack>,
    /// A press that may be a held key's autorepeat (release reporting only)
    held_back: Option<HeldBack>,
    /// Which key an event stands for, and what the characters typed say
    /// about the layout
    terminal: TerminalKeys,
    /// The character pressed last, and when it was last reported
    last_char: Option<(char, Instant)>,
    /// Caps Lock is reported when its state changes, not when the key goes
    /// down and up: macOS (see [`KeyboardListener::caps_lock_changed_at`])
    caps_lock_toggles: bool,
    /// The key that went down last: the only one that can autorepeat
    last_pressed: Option<KeyCode>,
}

impl KeyboardListener {
    /// Create a new keyboard listener
    pub fn new(event_tx: mpsc::Sender<KeyEvent>) -> Self {
        Self {
            last_event: None,
            event_tx,
            channel_alive: true,
            release_reporting: false,
            keys: HashMap::new(),
            held_back: None,
            terminal: TerminalKeys::new(TerminalKind::PressOnly, &[Legend::us()]),
            last_char: None,
            caps_lock_toggles: cfg!(target_os = "macos"),
            last_pressed: None,
        }
    }

    /// Tell the listener whether the terminal reports key releases.
    ///
    /// When `false` (the default), releases are synthesized by
    /// [`KeyboardListener::poll`].
    pub fn set_release_reporting(&mut self, supported: bool) {
        self.release_reporting = supported;
        self.terminal.set_kind(match supported {
            true if cfg!(windows) => TerminalKind::Console,
            true => TerminalKind::Kitty,
            false => TerminalKind::PressOnly,
        });
    }

    /// Read events as a terminal of `kind` sends them, on any system.
    #[cfg(test)]
    pub(crate) fn set_terminal_kind(&mut self, kind: TerminalKind) {
        self.release_reporting = kind != TerminalKind::PressOnly;
        self.terminal.set_kind(kind);
    }

    /// Tell the listener which layouts the user may be typing on, the
    /// likeliest first.
    pub fn set_legends(&mut self, legends: &[&'static Legend]) {
        self.terminal.set_legends(legends);
    }

    /// [`KeyboardListener::set_legends`], and how far they can be trusted.
    pub fn set_layouts(&mut self, legends: &[&'static Legend], trust: LayoutTrust) {
        self.terminal.set_layouts(legends, trust);
    }

    /// Which keys the terminal's events stand for, with what the characters
    /// typed so far say about the layout and about Caps Lock.
    pub fn terminal_keys(&self) -> &TerminalKeys {
        &self.terminal
    }

    /// Forget the characters typed so far, for a run that starts over.
    pub fn start_over(&mut self) {
        self.terminal.start_over();
        self.last_char = None;
    }

    /// Whether the terminal reports real key releases.
    pub fn release_reporting(&self) -> bool {
        self.release_reporting
    }

    /// Keys currently considered pressed.
    pub fn pressed_keys(&self) -> Vec<KeyCode> {
        self.keys
            .iter()
            .filter(|(_, t)| t.down)
            .map(|(k, _)| *k)
            .collect()
    }

    /// Feed a terminal key event as test input: a press, a repeat or a
    /// release (see [`KeyboardListener::send_press`],
    /// [`KeyboardListener::send_repeat`] and
    /// [`KeyboardListener::send_release_with`]). Returns true if a KeyEvent
    /// was sent.
    pub fn send_event(&mut self, event: &CtKeyEvent) -> bool {
        self.event_at(event, Instant::now())
    }

    fn event_at(&mut self, event: &CtKeyEvent, now: Instant) -> bool {
        if self.caps_lock_toggles && self.release_reporting && event.code == CtKeyCode::CapsLock {
            return self.caps_lock_changed_at(event.kind, now);
        }
        match event.kind {
            KeyEventKind::Press => self.press_event_at(event, now),
            KeyEventKind::Repeat => self.repeat_event_at(event, now),
            KeyEventKind::Release => self.release_event_at(event, now),
        }
    }

    /// Note what a key press says about Caps Lock (see
    /// [`TerminalKeys::caps_lock`]), whether or not it is test input too.
    pub fn note_caps_lock(&mut self, event: &CtKeyEvent) {
        self.terminal.note_caps_lock(event);
    }

    /// macOS tells programs that Caps Lock went on or off, not that its key
    /// went down or up, and terminals pass that on as a press (on) and a
    /// release (off). So a press never gets its release: taken literally,
    /// Caps Lock is held from one keystroke to the next, a stuck key on a
    /// healthy keyboard. Each report is one whole keystroke instead.
    fn caps_lock_changed_at(&mut self, kind: KeyEventKind, now: Instant) -> bool {
        let last_press = self.keys.get(&CAPS_LOCK).map(|t| t.pressed_at);
        match kind {
            KeyEventKind::Repeat => return false,
            // A terminal that reports the key coming up after all
            KeyEventKind::Release
                if last_press
                    .is_some_and(|at| now.saturating_duration_since(at) < CAPS_LOCK_TAP_MAX) =>
            {
                return self.release_unreported(CAPS_LOCK, now)
            }
            _ => {}
        }
        self.settle_held_back();
        self.release_unreported(CAPS_LOCK, now);
        self.keys.insert(
            CAPS_LOCK,
            KeyTrack {
                release_at: Some(now + TYPICAL_TAP),
                ..KeyTrack::pressed(now)
            },
        );
        self.last_pressed = Some(CAPS_LOCK);
        self.emit(CAPS_LOCK, KeyEventType::Press, now)
    }

    /// Release a key that waits for [`KeyTrack::release_at`], if it is still
    /// down. The key stays known, for when it was last pressed.
    fn release_unreported(&mut self, key: KeyCode, now: Instant) -> bool {
        let Some(track) = self.keys.get_mut(&key).filter(|t| t.down) else {
            return false;
        };
        track.down = false;
        let at = track.release_at.map_or(now, |due| due.min(now));
        self.emit(key, KeyEventType::Release, at)
    }

    /// The window lost the keyboard focus: keys that come up from now on do
    /// so unseen (Alt+Tab, the Windows key opening a menu), so release them
    /// here. Otherwise Alt would stay down for good, a stuck key on a healthy
    /// keyboard.
    ///
    /// How long they were held is not known, so they are released a typical
    /// keystroke after the terminal last reported them: too short to pass for
    /// a hold that nobody saw end.
    pub fn focus_lost(&mut self) {
        self.focus_lost_at(Instant::now());
    }

    fn focus_lost_at(&mut self, now: Instant) {
        self.settle_held_back();
        let releases = self
            .keys
            .drain()
            .filter(|(_, t)| t.down && !t.silent)
            .map(|(key, t)| {
                let at = (t.last_report + TYPICAL_TAP).min(now);
                (at, key, KeyEventType::Release)
            })
            .collect();
        self.last_pressed = None;
        self.emit_all(releases);
    }

    /// Feed a crossterm key press event to generate a KeyEvent.
    ///
    /// With release reporting, a press for a key that is already down is a
    /// key repeat and generates nothing. Without it, see the type docs.
    /// Returns true if a press event was sent.
    pub fn send_press(&mut self, ct_key: CtKeyCode) -> bool {
        self.send_press_with(ct_key, KeyModifiers::NONE)
    }

    /// [`KeyboardListener::send_press`] with the modifiers the terminal
    /// reported, which [`KeyboardListener::send_release_with`] needs to
    /// match the release to the press.
    pub fn send_press_with(&mut self, ct_key: CtKeyCode, modifiers: KeyModifiers) -> bool {
        self.press_event_at(&CtKeyEvent::new(ct_key, modifiers), Instant::now())
    }

    /// Note a key press that was a UI command rather than test input, such as
    /// the `A` that starts the auto test.
    ///
    /// Nothing is emitted for it, but the key is known to be down, so its
    /// autorepeat and its release (real or synthesized) are not mistaken for
    /// a new keystroke either: a user holding `A` a little too long would
    /// otherwise be told the idle step saw phantom input. The next genuine
    /// press of the key is reported as usual.
    pub fn swallow_press(&mut self, event: &CtKeyEvent) {
        self.swallow_press_at(event, Instant::now());
    }

    fn swallow_press_at(&mut self, event: &CtKeyEvent, now: Instant) {
        let Some(key) = self.terminal.key_for(event) else {
            return;
        };
        self.settle_held_back();
        // An earlier keystroke of the same key (typed just before) ends
        // here: emit what is still owed for it, a held-back tap and its
        // release, so the tests do not keep it down for good.
        let mut out = Vec::new();
        if let Some(t) = self.keys.get_mut(&key) {
            Self::settle_pending_as_tap(key, t, &mut out);
            if t.down && !t.silent {
                out.push((midpoint(t.pressed_at, now), key, KeyEventType::Release));
            }
        }
        self.keys.insert(
            key,
            KeyTrack {
                silent: true,
                ..KeyTrack::pressed(now)
            },
        );
        self.last_pressed = Some(key);
        self.emit_all(out);
    }

    /// Feed a crossterm key repeat event. Keeps the key alive for auto-release
    /// purposes but never generates an event for a key that is down.
    pub fn send_repeat(&mut self, ct_key: CtKeyCode) {
        let event = CtKeyEvent::new(ct_key, KeyModifiers::NONE);
        self.repeat_event_at(&event, Instant::now());
    }

    fn repeat_event_at(&mut self, event: &CtKeyEvent, now: Instant) -> bool {
        let Some(key) = self.terminal.key_for(event) else {
            return false;
        };
        if !self.release_reporting {
            return self.report_press_only(key, now);
        }
        self.settle_held_back();
        match self.keys.get_mut(&key) {
            Some(track) if track.down => {
                track.last_report = now;
                false
            }
            // A repeat for a key we never saw pressed: treat it as a press.
            _ => self.press_event_at(event, now),
        }
    }

    /// Feed a crossterm key release event to generate a KeyEvent.
    ///
    /// Releases for keys that are not currently pressed are ignored.
    /// Returns true if an event was sent.
    pub fn send_release(&mut self, ct_key: CtKeyCode) -> bool {
        self.send_release_with(ct_key, KeyModifiers::NONE)
    }

    /// [`KeyboardListener::send_release`] with the modifiers the terminal
    /// reported.
    ///
    /// A key is identified by the character it types, and the Windows
    /// console reports the character of a release for the modifiers held at
    /// that moment. Releasing Shift before the key (ordinary typing) turns
    /// the release of a German Shift+2 (`"`, the quote key on US layouts)
    /// into a `2`, and AltGr+Q (`@`) released after AltGr into a `q`: the
    /// release matches no key down and the pressed key would stay down for
    /// good (a stuck key on a healthy keyboard). So a character release that
    /// matches no key down releases the most recent key down that typed a
    /// non-letter with Shift/AltGr, or one this release types with them:
    /// the physical key cannot be recovered from the characters. Released
    /// with AltGr, it may also be a letter (Q comes up as `@`). A key whose
    /// autorepeat went on as another character comes up as that character
    /// (see [`KeyboardListener`]).
    pub fn send_release_with(&mut self, ct_key: CtKeyCode, modifiers: KeyModifiers) -> bool {
        self.release_event_at(&CtKeyEvent::new(ct_key, modifiers), Instant::now())
    }

    fn release_event_at(&mut self, event: &CtKeyEvent, now: Instant) -> bool {
        self.last_char = None;
        // The layout may have turned out to be another one since the press
        let is_down = |k: &KeyCode| self.keys.get(k).is_some_and(|t| t.down);
        let key = self
            .terminal
            .candidates(event)
            .find(is_down)
            .or_else(|| self.terminal.key_for(event))
            .unwrap_or(KeyCode(0));
        let release_shifted = level_shifted(event.modifiers);
        match self.held_back {
            // The held-back key code comes up before the next autorepeat
            // would have shown which it is: the held key's last repeat
            // (the key let go right after Shift), or the held key comes up
            // at its own code with Shift/AltGr back down, after its last
            // repeat. Coming up at its own code without them (a US layout,
            // where '!' and '1' are one key code), it would have repeated
            // at that code too: the held-back press is a key of its own.
            Some(h)
                if key.0 != 0
                    && (h.key == key || (h.of == key && release_shifted))
                    && now.saturating_duration_since(h.at) < h.window =>
            {
                self.held_back = None;
                if let Some(t) = self.keys.get_mut(&h.of) {
                    t.alias = Some(h.key);
                }
            }
            _ => {
                self.settle_held_back();
            }
        }
        let tracked = if key.0 == 0 {
            None
        } else {
            self.keys
                .remove(&key)
                .map(|t| (key, t))
                .or_else(|| self.take_aliased(key))
        };
        let Some((key, track)) =
            tracked.or_else(|| self.take_unmatched_press(event, release_shifted))
        else {
            return false;
        };
        // A held-back press settled as a key of its own and the key whose
        // autorepeat it may have been are one physical key at most (see
        // [`KeyTrack::repeat_of`]): when the settled key comes up, the other
        // does too. When the other comes up without Shift/AltGr, it typed
        // what its autorepeat would have typed without them, and that was
        // not the settled key's code (that key would have matched the
        // release itself): the settled key is a key of its own and stays
        // down, no longer linked.
        let linked: Vec<KeyCode> = self
            .keys
            .iter()
            .filter(|(k, t)| {
                t.down
                    && ((t.repeat_of == Some(key) && release_shifted)
                        || track.repeat_of == Some(**k))
            })
            .map(|(k, _)| *k)
            .collect();
        for t in self.keys.values_mut() {
            if t.repeat_of == Some(key) {
                t.repeat_of = None;
            }
        }
        let mut out = Vec::new();
        for (k, t) in std::iter::once((key, track)).chain(
            linked
                .into_iter()
                .filter_map(|k| self.keys.remove(&k).map(|t| (k, t))),
        ) {
            if t.down && !t.silent {
                out.push((now, k, KeyEventType::Release));
            }
        }
        self.emit_all(out) > 0
    }

    /// The key down whose autorepeat arrives as `key` (see
    /// [`KeyTrack::alias`]); forgets it.
    fn take_aliased(&mut self, key: KeyCode) -> Option<(KeyCode, KeyTrack)> {
        let of = self
            .keys
            .iter()
            .find(|(_, t)| t.down && t.alias == Some(key))
            .map(|(k, _)| *k)?;
        self.keys.remove(&of).map(|t| (of, t))
    }

    /// The key down that a character release matching no key down belongs
    /// to (see [`KeyboardListener::send_release_with`]); forgets it.
    fn take_unmatched_press(
        &mut self,
        event: &CtKeyEvent,
        release_shifted: bool,
    ) -> Option<(KeyCode, KeyTrack)> {
        if !self.release_reporting || typed_char(event).is_none() {
            return None;
        }
        let altgr = altgr(event.modifiers);
        let key = self
            .keys
            .iter()
            .filter(|(_, t)| t.down)
            .filter(|(_, t)| (t.symbol && (t.shifted || release_shifted)) || (t.letter && altgr))
            .max_by_key(|(_, t)| t.pressed_at)
            .map(|(k, _)| *k)?;
        self.keys.remove(&key).map(|t| (key, t))
    }

    fn press_event_at(&mut self, event: &CtKeyEvent, now: Instant) -> bool {
        self.note_char(event, now);
        let Some(key) = self.terminal.key_for(event) else {
            return false; // Not to be placed, but noted
        };
        if !self.release_reporting {
            return self.report_press_only(key, now);
        }
        let shifted = level_shifted(event.modifiers);
        if let Some(h) = self.held_back {
            if (h.key == key || (h.of == key && shifted))
                && now.saturating_duration_since(h.at) < h.window
            {
                // Reported again this soon: autorepeat, which a key that
                // has just gone down cannot produce yet. It is the held
                // key, typing another character since Shift/AltGr came up.
                // Or the held key repeats at its own code again (Shift/AltGr
                // back down), which a key going down would have ended: the
                // held-back report was its repeat.
                self.held_back = None;
                if let Some(t) = self.keys.get_mut(&h.of) {
                    t.alias = Some(h.key);
                    t.repeat_interval = Some(now.saturating_duration_since(h.at));
                    t.repeated = true;
                    t.last_report = now;
                    t.latest_shifted = shifted;
                }
                return false;
            }
        }
        self.settle_held_back();
        let repeat = self
            .keys
            .iter_mut()
            .find(|(k, t)| t.down && (**k == key || t.alias == Some(key)));
        if let Some((_, track)) = repeat {
            // Already down: this is a terminal key repeat, not a new press.
            if track.repeated {
                track.repeat_interval = Some(now.saturating_duration_since(track.last_report));
            }
            track.last_report = now;
            track.repeated = true;
            track.latest_shifted = shifted;
            return false;
        }
        let track = KeyTrack::typed(event, now);
        if let Some((of, window)) = self.repeating_shifted_symbol(now, shifted) {
            self.held_back = Some(HeldBack {
                key,
                of,
                at: now,
                window,
                track,
            });
            return false;
        }
        self.keys.insert(key, track);
        self.last_pressed = Some(key);
        self.emit(key, KeyEventType::Press, now)
    }

    /// Note the character of a press (see [`TerminalKeys::unplaced`]). The
    /// same one again soon after may be the autorepeat of a held key, unless
    /// the terminal tells repeats from presses.
    fn note_char(&mut self, event: &CtKeyEvent, now: Instant) {
        let c = typed_char(event);
        let again = self.terminal.kind() != TerminalKind::Kitty
            && self.last_char.is_some_and(|(last, at)| {
                Some(last) == c && now.saturating_duration_since(at) < INITIAL_HOLD_TIMEOUT
            });
        self.last_char = c.map(|c| (c, now));
        self.terminal.note_press(event, again);
    }

    /// The key whose autorepeat a press typed with or without Shift/AltGr
    /// (`shifted`) may be, on another key code (see [`KeyboardListener`]),
    /// when this press dropped them: the key pressed last, still down (only
    /// that one autorepeats: a key pressed after it, even one already let
    /// go, ended its autorepeat), if it typed a non-letter with Shift/AltGr
    /// and was last reported at that level, and either is still repeating
    /// (as presses, as only the Windows console reports them) or has been
    /// down for as long as an autorepeat delay (Shift let go before the
    /// first repeat). Also returns how long the next report may take to
    /// show it (see [`KeyTrack::repeat_window`]).
    fn repeating_shifted_symbol(&self, now: Instant, shifted: bool) -> Option<(KeyCode, Duration)> {
        if shifted || self.terminal.kind() != TerminalKind::Console {
            return None;
        }
        let key = self.last_pressed?;
        let t = self.keys.get(&key).filter(|t| t.down)?;
        if !(t.symbol && t.latest_shifted) {
            return None;
        }
        let window = t.repeat_window();
        let repeating = if t.repeated {
            now.saturating_duration_since(t.last_report) < window
        } else {
            (MIN_AUTOREPEAT_DELAY..MAX_AUTOREPEAT_DELAY)
                .contains(&now.saturating_duration_since(t.pressed_at))
        };
        repeating.then_some((key, window))
    }

    /// A held-back press (see [`KeyboardListener`]) turned out to be a key
    /// of its own: report it with the time it went down. Returns true if
    /// an event was sent.
    fn settle_held_back(&mut self) -> bool {
        let Some(h) = self.held_back.take() else {
            return false;
        };
        let track = KeyTrack {
            repeat_of: Some(h.of),
            ..h.track
        };
        self.keys.insert(h.key, track);
        self.last_pressed = Some(h.key);
        self.emit(h.key, KeyEventType::Press, h.at)
    }

    /// Handle a press or repeat report from a terminal that cannot report
    /// releases. Returns true if a press event for `key` was sent.
    fn report_press_only(&mut self, key: KeyCode, now: Instant) -> bool {
        let mut out = Vec::new();
        self.expire_into(now, &mut out);
        // Autorepeat only ever repeats the most recently pressed key, so a
        // report of another key means a pending report was a separate tap.
        for (other, track) in self.keys.iter_mut() {
            if *other != key {
                Self::settle_pending_as_tap(*other, track, &mut out);
            }
        }

        let pressed = match self.keys.get(&key).copied() {
            None => {
                let track = KeyTrack {
                    idle_before: true,
                    ..KeyTrack::pressed(now)
                };
                self.keys.insert(key, track);
                out.push((now, key, KeyEventType::Press));
                true
            }
            Some(mut track) => {
                let pressed = Self::classify_report(key, &mut track, now, &mut out);
                self.keys.insert(key, track);
                pressed
            }
        };
        self.emit_all(out);
        pressed
    }

    /// Decide what a report of a key we already track means. Pushes the
    /// resulting events to `out` and returns true if it is a new press.
    fn classify_report(key: KeyCode, t: &mut KeyTrack, now: Instant, out: &mut Vec<Emit>) -> bool {
        if t.pending.take().is_some() {
            // Two late reports in quick succession: a repeat cadence, so the
            // held-back report was the first autorepeat of a held key.
            t.repeated = true;
            t.last_report = now;
            return false;
        }
        let since_report = now.saturating_duration_since(t.last_report);
        let since_press = now.saturating_duration_since(t.pressed_at);
        if t.silent && !t.repeated && since_press < MIN_AUTOREPEAT_DELAY {
            // A command keystroke is not test input: a report too soon to
            // tell a short-delay autorepeat from a re-press is its repeat.
            t.repeated = true;
            t.last_report = now;
            return false;
        }
        if t.repeated && since_report < AUTO_RELEASE_TIMEOUT {
            // Autorepeat continues (also for a key released early by
            // INITIAL_HOLD_TIMEOUT whose repeat started late).
            t.last_report = now;
            return false;
        }
        if !t.idle_before && since_report < MIN_REPRESS_GAP {
            // Too fast for a finger: autorepeat that started within
            // MIN_AUTOREPEAT_DELAY (a short repeat delay setting), or repeats
            // a stalled read delivered together. Counting it would turn the
            // rest of the hold into a burst of presses at the repeat rate.
            t.repeated = true;
            t.last_report = now;
            return false;
        }
        let may_be_first_repeat = !t.repeated && since_press < MAX_AUTOREPEAT_DELAY;
        if may_be_first_repeat && since_press >= MIN_AUTOREPEAT_DELAY {
            // First autorepeat of a held key, or a new tap: the next report
            // tells (see `settle_pending_as_tap` for the tap case).
            t.pending = Some(now);
            t.last_report = now;
            return false;
        }
        // Too soon for autorepeat, or long after the previous press or its
        // autorepeat ended: a genuine new press. The release in between was
        // not reported; place it halfway so neither the hold nor the gap is
        // invented as zero.
        if t.down && !t.silent {
            out.push((midpoint(t.pressed_at, now), key, KeyEventType::Release));
        }
        *t = KeyTrack::pressed(now);
        out.push((now, key, KeyEventType::Press));
        true
    }

    /// A held-back report turned out not to start a repeat cadence: it was a
    /// separate tap. Emit it with its original timestamp.
    fn settle_pending_as_tap(key: KeyCode, t: &mut KeyTrack, out: &mut Vec<Emit>) {
        let Some(at) = t.pending.take() else {
            return;
        };
        if t.down && !t.silent {
            out.push((midpoint(t.pressed_at, at), key, KeyEventType::Release));
        }
        *t = KeyTrack::pressed(at);
        out.push((at, key, KeyEventType::Press));
    }

    /// Collect the releases (and held-back taps) that are due at `now`.
    fn expire_into(&mut self, now: Instant, out: &mut Vec<Emit>) {
        for (key, t) in self.keys.iter_mut() {
            if t.pending
                .is_some_and(|at| now.saturating_duration_since(at) >= AUTO_RELEASE_TIMEOUT)
            {
                Self::settle_pending_as_tap(*key, t, out);
            }
            if !t.down || t.pending.is_some() {
                continue;
            }
            let deadline = if t.repeated {
                t.last_report + AUTO_RELEASE_TIMEOUT
            } else {
                t.pressed_at + INITIAL_HOLD_TIMEOUT
            };
            if now >= deadline {
                // Stamped at the deadline so the hold time does not depend on
                // how often the main loop polls.
                if !t.silent {
                    out.push((deadline, *key, KeyEventType::Release));
                }
                t.down = false;
            }
        }
        // Forget keys that can no longer affect how the next report is read.
        self.keys.retain(|_, t| {
            t.down
                || t.pending.is_some()
                || now.saturating_duration_since(t.last_report) < MAX_AUTOREPEAT_DELAY
        });
    }

    /// Emit events in timestamp order. Returns how many were sent.
    fn emit_all(&mut self, mut events: Vec<Emit>) -> usize {
        events.sort_by_key(|(ts, _, _)| *ts);
        let mut sent = 0;
        for (timestamp, key, kind) in events {
            if self.emit(key, kind, timestamp) {
                sent += 1;
            }
        }
        sent
    }

    fn emit(&mut self, key: KeyCode, event_type: KeyEventType, timestamp: Instant) -> bool {
        if !self.channel_alive {
            return false;
        }
        let delta_us = self
            .last_event
            .map(|last| timestamp.saturating_duration_since(last).as_micros() as u64)
            .unwrap_or(0);
        self.last_event = Some(
            self.last_event
                .map_or(timestamp, |last| last.max(timestamp)),
        );

        let event = KeyEvent::new(key, event_type, timestamp, delta_us);
        if self.event_tx.send(event).is_err() {
            self.channel_alive = false;
            return false;
        }
        true
    }

    /// Get time since the last emitted event in microseconds
    pub fn get_poll_interval_us(&self) -> u64 {
        self.last_event
            .map(|t| t.elapsed().as_micros() as u64)
            .unwrap_or(0)
    }

    /// Synthesize releases for keys the terminal never reported as released,
    /// and emit held-back taps once it is clear no autorepeat followed them.
    ///
    /// When the terminal reports releases itself, only emits a held-back
    /// press once it is clear it was no autorepeat (see
    /// [`KeyboardListener`]). Returns the number of events generated.
    pub fn poll(&mut self) -> usize {
        self.poll_at(Instant::now())
    }

    fn poll_at(&mut self, now: Instant) -> usize {
        if self.release_reporting {
            let due = self
                .held_back
                .is_some_and(|h| now.saturating_duration_since(h.at) >= h.window);
            let settled = due && self.settle_held_back();
            let caps_lock_up = self
                .keys
                .get(&CAPS_LOCK)
                .and_then(|t| t.release_at)
                .is_some_and(|at| now >= at);
            let released = caps_lock_up && self.release_unreported(CAPS_LOCK, now);
            return usize::from(settled) + usize::from(released);
        }
        let mut out = Vec::new();
        self.expire_into(now, &mut out);
        self.emit_all(out)
    }

    /// Forget all pressed keys without emitting events (e.g. after a reset).
    pub fn reset(&mut self) {
        self.keys.clear();
        self.held_back = None;
        self.last_pressed = None;
        self.last_event = None;
        self.last_char = None;
    }
}

#[cfg(test)]
mod tests {
    use super::super::crossterm_to_keycode;
    use super::*;

    /// Reports of a key by code alone, at a given time.
    impl KeyboardListener {
        fn press_at(&mut self, ct_key: CtKeyCode, now: Instant) -> bool {
            self.press_with_at(ct_key, KeyModifiers::NONE, now)
        }

        fn press_with_at(
            &mut self,
            ct_key: CtKeyCode,
            modifiers: KeyModifiers,
            now: Instant,
        ) -> bool {
            self.press_event_at(&CtKeyEvent::new(ct_key, modifiers), now)
        }

        fn release_with_at(
            &mut self,
            ct_key: CtKeyCode,
            modifiers: KeyModifiers,
            now: Instant,
        ) -> bool {
            self.release_event_at(&CtKeyEvent::new(ct_key, modifiers), now)
        }
    }

    fn typed(c: char) -> CtKeyEvent {
        CtKeyEvent::new(CtKeyCode::Char(c), KeyModifiers::NONE)
    }

    fn listener() -> (KeyboardListener, mpsc::Receiver<KeyEvent>) {
        let (tx, rx) = mpsc::channel();
        (KeyboardListener::new(tx), rx)
    }

    #[test]
    fn press_then_release_emits_two_events() {
        let (mut l, rx) = listener();
        l.set_release_reporting(true);
        assert!(l.send_press(CtKeyCode::Char('a')));
        assert!(l.send_release(CtKeyCode::Char('a')));
        let events: Vec<KeyEvent> = rx.try_iter().collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].key, KeyCode(30));
        assert_eq!(events[0].event_type, KeyEventType::Press);
        assert_eq!(events[1].event_type, KeyEventType::Release);
        assert!(l.pressed_keys().is_empty());
    }

    #[test]
    fn repeated_press_is_deduplicated() {
        let (mut l, rx) = listener();
        l.set_release_reporting(true);
        assert!(l.send_press(CtKeyCode::Char('a')));
        assert!(!l.send_press(CtKeyCode::Char('a')));
        assert!(!l.send_press(CtKeyCode::Char('a')));
        assert_eq!(rx.try_iter().count(), 1);
    }

    #[test]
    fn release_without_press_is_ignored() {
        let (mut l, rx) = listener();
        l.set_release_reporting(true);
        assert!(!l.send_release(CtKeyCode::Char('a')));
        assert_eq!(rx.try_iter().count(), 0);
    }

    #[test]
    fn auto_release_synthesized_when_terminal_cannot_report_releases() {
        let (mut l, rx) = listener();
        let t0 = Instant::now();
        assert!(l.press_at(CtKeyCode::Char('a'), t0));
        // A tap stays down until autorepeat could have started
        assert_eq!(l.poll_at(t0 + Duration::from_millis(500)), 0);
        assert_eq!(l.pressed_keys(), vec![KeyCode(30)]);
        // Expired
        assert_eq!(l.poll_at(t0 + INITIAL_HOLD_TIMEOUT), 1);
        assert!(l.pressed_keys().is_empty());
        let events: Vec<KeyEvent> = rx.try_iter().collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].event_type, KeyEventType::Release);
        assert_eq!(events[1].timestamp, t0 + INITIAL_HOLD_TIMEOUT);
    }

    #[test]
    fn repeat_keeps_key_alive() {
        let (mut l, _rx) = listener();
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        assert!(l.press_at(CtKeyCode::Char('a'), t0));
        // First autorepeat after a 500 ms delay, then every 33 ms
        assert!(!l.press_at(CtKeyCode::Char('a'), ms(500)));
        assert!(!l.press_at(CtKeyCode::Char('a'), ms(533)));
        assert!(!l.press_at(CtKeyCode::Char('a'), ms(566)));
        assert_eq!(l.poll_at(ms(600)), 0);
        assert_eq!(l.pressed_keys(), vec![KeyCode(30)]);
        assert_eq!(l.poll_at(ms(566) + AUTO_RELEASE_TIMEOUT), 1);
        assert!(l.pressed_keys().is_empty());
    }

    /// Drive a press-only listener like the main loop does: poll every
    /// 16 ms frame, deliver each report (ms after start) at its time.
    fn run_press_only(reports: &[(u64, char)], end_ms: u64) -> Vec<KeyEvent> {
        run_with_stalls(reports, end_ms, &[])
    }

    /// Like [`run_press_only`], but the main loop is stuck (slow redraw,
    /// loaded machine, laggy SSH link) during each `(from_ms, to_ms)` stall:
    /// nothing is polled, and the reports made meanwhile are all read when it
    /// ends, with the same read time.
    fn run_with_stalls(
        reports: &[(u64, char)],
        end_ms: u64,
        stalls: &[(u64, u64)],
    ) -> Vec<KeyEvent> {
        let (mut l, rx) = listener();
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let stall_end = |ms: u64| {
            stalls
                .iter()
                .find(|(from, to)| (*from..*to).contains(&ms))
                .map(|(_, to)| *to)
        };
        let mut next = 0;
        let mut frame = 0;
        while frame <= end_ms {
            if stall_end(frame).is_none() {
                l.poll_at(at(frame));
            }
            while next < reports.len() && reports[next].0 < frame + 16 {
                let (ms, c) = reports[next];
                l.press_at(CtKeyCode::Char(c), at(stall_end(ms).unwrap_or(ms)));
                next += 1;
            }
            frame += 16;
        }
        rx.try_iter().collect()
    }

    /// Shortest gap between two consecutive presses.
    fn min_press_gap(events: &[KeyEvent]) -> Option<Duration> {
        let presses: Vec<Instant> = events
            .iter()
            .filter(|e| e.event_type == KeyEventType::Press)
            .map(|e| e.timestamp)
            .collect();
        presses
            .windows(2)
            .map(|w| w[1].saturating_duration_since(w[0]))
            .min()
    }

    fn presses(events: &[KeyEvent]) -> usize {
        events
            .iter()
            .filter(|e| e.event_type == KeyEventType::Press)
            .count()
    }

    /// A key held down: initial press, autorepeat after `delay_ms`, then a
    /// report every `interval_ms` until `until_ms`.
    fn hold(c: char, delay_ms: u64, interval_ms: u64, until_ms: u64) -> Vec<(u64, char)> {
        let mut reports = vec![(0, c)];
        let mut t = delay_ms;
        while t <= until_ms {
            reports.push((t, c));
            t += interval_ms;
        }
        reports
    }

    #[test]
    fn fast_repress_in_press_only_mode_is_a_new_press() {
        // Tapping at ~11 Hz: each tap is a new press, not an autorepeat
        let taps: Vec<(u64, char)> = (0..20).map(|i| (i * 90, 'a')).collect();
        let events = run_press_only(&taps, 3000);
        assert_eq!(presses(&events), 20);
        // Every press except the last is followed by a synthesized release
        // placed halfway to the next tap, so no bounce is invented.
        let first_release = events
            .iter()
            .find(|e| e.event_type == KeyEventType::Release)
            .unwrap();
        assert_eq!(
            first_release
                .timestamp
                .duration_since(events[0].timestamp)
                .as_millis(),
            45
        );
    }

    #[test]
    fn chatter_double_press_is_reported() {
        // A worn switch registering one press twice, 12 ms apart
        let events = run_press_only(&[(0, 'a'), (12, 'a')], 1500);
        assert_eq!(presses(&events), 2);
    }

    #[test]
    fn held_key_is_one_press_and_stays_down_until_repeat() {
        for (delay, interval) in [(250, 30), (500, 33), (660, 40), (375, 90)] {
            let (mut l, rx) = listener();
            let t0 = Instant::now();
            assert!(l.press_at(CtKeyCode::Char('a'), t0));
            // Not cut short before the first autorepeat arrives
            assert_eq!(l.poll_at(t0 + Duration::from_millis(delay - 10)), 0);
            assert_eq!(l.pressed_keys(), vec![KeyCode(30)]);
            drop(rx);

            let events = run_press_only(&hold('a', delay, interval, 2000), 2500);
            assert_eq!(
                presses(&events),
                1,
                "delay {delay} ms, interval {interval} ms"
            );
            let releases: Vec<&KeyEvent> = events
                .iter()
                .filter(|e| e.event_type == KeyEventType::Release)
                .collect();
            assert_eq!(releases.len(), 1);
            // Released shortly after the last autorepeat
            let held = releases[0].timestamp.duration_since(events[0].timestamp);
            assert!(held >= Duration::from_millis(2000 - interval), "{held:?}");
            assert!(held <= Duration::from_millis(2000) + AUTO_RELEASE_TIMEOUT);
        }
    }

    #[test]
    fn long_autorepeat_delay_does_not_turn_repeats_into_presses() {
        // 1 s delay (Windows "long" setting): the key is released early, but
        // the repeat stream must not be read as a burst of new presses.
        let events = run_press_only(&hold('a', 1000, 33, 2500), 3000);
        assert_eq!(presses(&events), 1);
    }

    #[test]
    fn slow_taps_are_all_counted() {
        for interval in [210, 300, 450, 700, 1000, 2500] {
            let taps: Vec<(u64, char)> = (0..8).map(|i| (i * interval, 'a')).collect();
            let events = run_press_only(&taps, 8 * interval + 1000);
            assert_eq!(presses(&events), 8, "tapping every {interval} ms");
            // Delivered in time order
            assert!(events.windows(2).all(|w| w[0].timestamp <= w[1].timestamp));
        }
    }

    #[test]
    fn typing_other_keys_settles_a_held_back_report() {
        // "a", "a" 300 ms later (held back: could be autorepeat), then "s":
        // autorepeat would have switched to "s", so the second "a" was a tap
        // and is emitted before the "s" press.
        let (mut l, rx) = listener();
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        assert!(l.press_at(CtKeyCode::Char('a'), t0));
        assert!(!l.press_at(CtKeyCode::Char('a'), ms(300)));
        assert!(l.press_at(CtKeyCode::Char('s'), ms(340)));
        let events: Vec<KeyEvent> = rx.try_iter().collect();
        let summary: Vec<(u16, KeyEventType)> =
            events.iter().map(|e| (e.key.0, e.event_type)).collect();
        assert_eq!(
            summary,
            vec![
                (30, KeyEventType::Press),
                (30, KeyEventType::Release),
                (30, KeyEventType::Press),
                (31, KeyEventType::Press),
            ]
        );
        assert_eq!(events[2].timestamp, ms(300));
    }

    #[test]
    fn repress_after_autorepeat_ends_is_a_new_press() {
        let mut reports = hold('a', 500, 33, 900);
        reports.push((1200, 'a'));
        let events = run_press_only(&reports, 2500);
        assert_eq!(presses(&events), 2);
    }

    #[test]
    fn short_autorepeat_delay_does_not_turn_a_hold_into_a_burst() {
        // Repeat delays below 200 ms (xset r rate 150-200, macOS
        // InitialKeyRepeat 10-13, or 200 ms read slightly early): the first
        // autorepeat looks like a fast re-press, but the repeats after it
        // come faster than a finger and must not each count as a press.
        for (delay, interval) in [(150, 15), (150, 30), (180, 20), (195, 33), (199, 40)] {
            let events = run_press_only(&hold('a', delay, interval, 1500), 2000);
            assert_eq!(
                presses(&events),
                2,
                "delay {delay} ms, interval {interval} ms"
            );
            assert!(min_press_gap(&events).unwrap() >= Duration::from_millis(delay));
        }
    }

    #[test]
    fn stalled_reads_during_a_hold_are_not_chatter() {
        // Autorepeat queued while the main loop was stuck is read in one go.
        // Same-key presses microseconds apart would be reported as chatter.
        for stall in [(700, 900), (510, 650), (1200, 1500)] {
            let events = run_with_stalls(&hold('a', 500, 33, 2000), 2500, &[stall]);
            assert!(presses(&events) <= 3, "stall {stall:?}: {events:?}");
            assert!(
                min_press_gap(&events).unwrap() >= MIN_REPRESS_GAP,
                "stall {stall:?}"
            );
        }
    }

    #[test]
    fn chatter_on_an_idle_key_is_still_reported_when_read_together() {
        // The doubled report of a chattering switch, read in the same batch
        let events = run_with_stalls(&[(0, 'a'), (6, 'a')], 1500, &[(0, 10)]);
        assert_eq!(presses(&events), 2);
    }

    /// Like [`run_press_only`], but the first report is a command keystroke
    /// handed to [`KeyboardListener::swallow_press`].
    fn run_swallowing_first(reports: &[(u64, char)], end_ms: u64) -> Vec<KeyEvent> {
        let (mut l, rx) = listener();
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut next = 0;
        let mut frame = 0;
        while frame <= end_ms {
            l.poll_at(at(frame));
            while next < reports.len() && reports[next].0 < frame + 16 {
                let (ms, c) = reports[next];
                if next == 0 {
                    l.swallow_press_at(&typed(c), at(ms));
                } else {
                    l.press_at(CtKeyCode::Char(c), at(ms));
                }
                next += 1;
            }
            frame += 16;
        }
        rx.try_iter().collect()
    }

    #[test]
    fn held_command_key_emits_nothing_in_press_only_mode() {
        // The 'A' that starts the auto test, held past the autorepeat delay:
        // neither its repeats nor its synthesized release are test input
        for (delay, interval) in [(150, 15), (199, 40), (250, 30), (500, 33), (1000, 33)] {
            let events = run_swallowing_first(&hold('A', delay, interval, 1800), 2500);
            assert!(events.is_empty(), "delay {delay} ms: {events:?}");
        }
        // A short tap emits nothing either
        assert!(run_swallowing_first(&[(0, 'A')], 2000).is_empty());
    }

    #[test]
    fn later_presses_of_a_swallowed_key_are_reported() {
        // Pressing A again later (the sweep asks for every key) is real input,
        // after a held command key and after a tapped one
        let mut reports = hold('A', 500, 33, 1200);
        reports.push((4000, 'a'));
        let events = run_swallowing_first(&reports, 5000);
        assert_eq!(presses(&events), 1, "{events:?}");
        assert_eq!(events[0].key, KeyCode(30));

        // A second tap 300 ms after the command is a new keystroke too
        let events = run_swallowing_first(&[(0, 'A'), (300, 'a')], 2000);
        assert_eq!(presses(&events), 1, "{events:?}");
        assert!(!events
            .iter()
            .any(|e| e.event_type == KeyEventType::Release && e.timestamp < events[0].timestamp));
    }

    #[test]
    fn keystroke_typed_just_before_the_command_key_is_completed() {
        // "a" typed, then Shift+A 300 ms later starts the auto test: the
        // first "a" still gets its release instead of staying down for good
        let (mut l, rx) = listener();
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        assert!(l.press_at(CtKeyCode::Char('a'), t0));
        l.swallow_press_at(&typed('A'), ms(300));
        l.poll_at(ms(3000));
        let summary: Vec<(KeyEventType, Instant)> =
            rx.try_iter().map(|e| (e.event_type, e.timestamp)).collect();
        assert_eq!(
            summary,
            vec![(KeyEventType::Press, t0), (KeyEventType::Release, ms(150))]
        );
    }

    #[test]
    fn held_command_key_emits_nothing_when_releases_are_reported() {
        let (mut l, rx) = listener();
        l.set_release_reporting(true);
        l.swallow_press(&typed('a'));
        // Kitty repeat events, Windows console repeats (as presses), release
        for _ in 0..5 {
            l.send_repeat(CtKeyCode::Char('a'));
            assert!(!l.send_press(CtKeyCode::Char('A')));
        }
        assert!(!l.send_release(CtKeyCode::Char('a')));
        assert_eq!(rx.try_iter().count(), 0);
        // The next keystroke of the key is reported normally
        assert!(l.send_press(CtKeyCode::Char('a')));
        assert!(l.send_release(CtKeyCode::Char('a')));
        assert_eq!(rx.try_iter().count(), 2);
    }

    #[test]
    fn no_auto_release_when_terminal_reports_releases() {
        let (mut l, _rx) = listener();
        l.set_release_reporting(true);
        let t0 = Instant::now();
        assert!(l.press_at(CtKeyCode::Char('a'), t0));
        assert_eq!(l.poll_at(t0 + Duration::from_secs(10)), 0);
        assert_eq!(l.pressed_keys(), vec![KeyCode(30)]);
    }

    #[test]
    fn delta_us_measures_time_between_events() {
        let (mut l, rx) = listener();
        l.set_release_reporting(true);
        let t0 = Instant::now();
        l.press_at(CtKeyCode::Char('a'), t0);
        l.press_at(CtKeyCode::Char('s'), t0 + Duration::from_millis(8));
        let events: Vec<KeyEvent> = rx.try_iter().collect();
        assert_eq!(events[0].delta_us, 0);
        assert_eq!(events[1].delta_us, 8000);
    }

    #[test]
    fn shifted_symbols_map_to_physical_key() {
        assert_eq!(crossterm_to_keycode(CtKeyCode::Char('!')), KeyCode(2));
        assert_eq!(crossterm_to_keycode(CtKeyCode::Char(')')), KeyCode(11));
        assert_eq!(crossterm_to_keycode(CtKeyCode::Char('?')), KeyCode(53));
        assert_eq!(crossterm_to_keycode(CtKeyCode::Char('~')), KeyCode(41));
        assert_eq!(crossterm_to_keycode(CtKeyCode::Char('"')), KeyCode(40));
        assert_eq!(crossterm_to_keycode(CtKeyCode::Char('A')), KeyCode(30));
    }

    #[test]
    fn modifier_keys_map_to_scancodes() {
        use crossterm::event::ModifierKeyCode as Mk;
        assert_eq!(
            crossterm_to_keycode(CtKeyCode::Modifier(Mk::LeftShift)),
            KeyCode(42)
        );
        assert_eq!(
            crossterm_to_keycode(CtKeyCode::Modifier(Mk::RightControl)),
            KeyCode(97)
        );
        assert_eq!(
            crossterm_to_keycode(CtKeyCode::Modifier(Mk::LeftSuper)),
            KeyCode(125)
        );
    }

    /// A release-reporting listener fed `(press?, char, modifiers)` reports.
    fn console(
        reports: &[(bool, char, KeyModifiers)],
    ) -> (KeyboardListener, mpsc::Receiver<KeyEvent>) {
        let (mut l, rx) = listener();
        l.set_release_reporting(true);
        for &(is_press, c, modifiers) in reports {
            if is_press {
                l.send_press_with(CtKeyCode::Char(c), modifiers);
            } else {
                l.send_release_with(CtKeyCode::Char(c), modifiers);
            }
        }
        (l, rx)
    }

    #[test]
    fn release_typed_with_other_modifiers_still_releases_the_key() {
        let shift = KeyModifiers::SHIFT;
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        let none = KeyModifiers::NONE;
        for (case, reports) in [
            // German layout, Shift let go before the 2: '"' then '2'
            ("Shift+2", vec![(true, '"', shift), (false, '2', none)]),
            // The other way round: 2 down, Shift down, 2 up as '"'
            ("2 then Shift", vec![(true, '2', none), (false, '"', shift)]),
            // AltGr+Q types '@'; AltGr let go first, the release is 'q'
            ("AltGr+Q", vec![(true, '@', altgr), (false, 'q', none)]),
            // Shift+ß types '?'; the release 'ß' maps to no key at all
            ("Shift+ß", vec![(true, '?', shift), (false, 'ß', none)]),
            // AZERTY: Shift+& types '1', released as '&'
            ("AZERTY 1", vec![(true, '1', shift), (false, '&', none)]),
        ] {
            let (l, rx) = console(&reports);
            let events: Vec<KeyEvent> = rx.try_iter().collect();
            assert!(l.pressed_keys().is_empty(), "{case}: still down");
            let kinds: Vec<KeyEventType> = events.iter().map(|e| e.event_type).collect();
            assert_eq!(
                kinds,
                vec![KeyEventType::Press, KeyEventType::Release],
                "{case}"
            );
            assert_eq!(events[0].key, events[1].key, "{case}");
        }
    }

    #[test]
    fn unrelated_releases_do_not_release_held_keys() {
        let none = KeyModifiers::NONE;
        let shift = KeyModifiers::SHIFT;
        // A letter held with Shift maps to its key whatever the modifiers;
        // a digit held without Shift is not released by another digit's
        // release; and the Enter that launched the app is ignored
        let (mut l, _rx) = console(&[(true, 'A', shift), (true, '2', none), (false, '5', none)]);
        assert!(!l.send_release_with(CtKeyCode::Enter, none));
        let mut down: Vec<u16> = l.pressed_keys().iter().map(|k| k.0).collect();
        down.sort_unstable();
        assert_eq!(down, vec![3, 30]);
        // Normal releases still match exactly
        assert!(l.send_release_with(CtKeyCode::Char('2'), none));
        assert!(l.send_release_with(CtKeyCode::Char('a'), none));
        assert!(l.pressed_keys().is_empty());
    }

    /// Windows console reports `(ms, press?, char, modifiers)` fed to a
    /// release-reporting listener at their times; autorepeat comes as more
    /// presses. Returns the events and the keys still down at the end.
    fn console_at(reports: &[(u64, bool, char, KeyModifiers)]) -> (Vec<KeyEvent>, Vec<u16>) {
        console_with(&[Legend::us()], reports)
    }

    /// Like [`console_at`], with the layouts the user may be typing on.
    fn console_with(
        legends: &[&'static Legend],
        reports: &[(u64, bool, char, KeyModifiers)],
    ) -> (Vec<KeyEvent>, Vec<u16>) {
        let (mut l, rx) = listener();
        l.set_release_reporting(true);
        l.terminal.set_kind(TerminalKind::Console);
        l.set_legends(legends);
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut last = 0;
        for &(ms, is_press, c, modifiers) in reports {
            // The main loop polls every frame in between
            for frame in (last..ms).step_by(16) {
                l.poll_at(at(frame));
            }
            last = ms;
            if is_press {
                l.press_with_at(CtKeyCode::Char(c), modifiers, at(ms));
            } else {
                l.release_with_at(CtKeyCode::Char(c), modifiers, at(ms));
            }
        }
        l.poll_at(at(last + 1000));
        let mut down: Vec<u16> = l.pressed_keys().iter().map(|k| k.0).collect();
        down.sort_unstable();
        (rx.try_iter().collect(), down)
    }

    /// `c` typed with `modifiers` and held: the press, then autorepeat
    /// (as presses) after a 500 ms delay every 33 ms, from `from` to `until`.
    fn console_hold(
        c: char,
        modifiers: KeyModifiers,
        from: u64,
        until: u64,
    ) -> Vec<(u64, bool, char, KeyModifiers)> {
        let mut reports = vec![(from, true, c, modifiers)];
        reports.extend(
            (from + 500..=until)
                .step_by(33)
                .map(|ms| (ms, true, c, modifiers)),
        );
        reports
    }

    fn summary(events: &[KeyEvent]) -> Vec<(u16, KeyEventType)> {
        events.iter().map(|e| (e.key.0, e.event_type)).collect()
    }

    #[test]
    fn symbol_key_autorepeating_after_shift_is_released_stays_one_key() {
        let shift = KeyModifiers::SHIFT;
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        let none = KeyModifiers::NONE;
        // German Shift+2 ('"') held until it repeats, Shift let go first:
        // the repeats type '2' (another key code), then the key comes up
        // as '2'. AltGr+Q ('@') the same way repeats and comes up as 'q'.
        for (case, held, modifiers, after) in
            [("Shift+2", '"', shift, '2'), ("AltGr+Q", '@', altgr, 'q')]
        {
            let mut reports = console_hold(held, modifiers, 0, 800);
            let next = reports.last().unwrap().0 + 33;
            reports.extend((0..6).map(|i| (next + i * 33, true, after, none)));
            reports.push((next + 6 * 33 - 10, false, after, none));
            let (events, down) = console_at(&reports);
            assert!(down.is_empty(), "{case}: {down:?} still down");
            let key = crossterm_to_keycode(CtKeyCode::Char(held)).0;
            assert_eq!(
                summary(&events),
                vec![(key, KeyEventType::Press), (key, KeyEventType::Release)],
                "{case}"
            );
            // The hold lasts until the key came up
            let held_for = events[1].timestamp - events[0].timestamp;
            assert_eq!(
                held_for,
                Duration::from_millis(next + 6 * 33 - 10),
                "{case}"
            );
        }

        // Let go of the key right after the first repeat typed as '2'
        let mut reports = console_hold('"', shift, 0, 800);
        reports.push((830, true, '2', none));
        reports.push((850, false, '2', none));
        let (events, down) = console_at(&reports);
        assert!(down.is_empty(), "{down:?} still down");
        assert_eq!(
            summary(&events),
            vec![(40, KeyEventType::Press), (40, KeyEventType::Release)]
        );

        // Shift pressed again before letting go: the release types '"'
        let mut reports = console_hold('"', shift, 0, 800);
        reports.extend([
            (830, true, '2', none),
            (863, true, '2', none),
            (896, true, '"', shift),
            (920, false, '"', shift),
        ]);
        let (events, down) = console_at(&reports);
        assert!(down.is_empty(), "{down:?} still down");
        assert_eq!(events.len(), 2, "{events:?}");

        // Shift let go before the first repeat: every repeat types '2'
        for delay in [250, 500, 1000] {
            let mut reports = vec![(0, true, '"', shift)];
            reports.extend(
                (delay..delay + 300)
                    .step_by(33)
                    .map(|ms| (ms, true, '2', none)),
            );
            reports.push((delay + 310, false, '2', none));
            let (events, down) = console_at(&reports);
            assert!(down.is_empty(), "delay {delay} ms: {down:?} still down");
            assert_eq!(
                summary(&events),
                vec![(40, KeyEventType::Press), (40, KeyEventType::Release)],
                "delay {delay} ms"
            );
        }
    }

    #[test]
    fn a_single_repeat_typed_without_shift_leaves_no_key_down() {
        let shift = KeyModifiers::SHIFT;
        let none = KeyModifiers::NONE;
        let one_keystroke = vec![(40, KeyEventType::Press), (40, KeyEventType::Release)];
        // German Shift+2 ('"') repeating; Shift lifts for one repeat (a hand
        // moving, a worn Shift chattering open), so one repeat types '2'
        // (key 3), then Shift is down again and the repeats type '"'
        let mut reports = console_hold('"', shift, 0, 800);
        reports.extend([
            (830, true, '2', none),
            (863, true, '"', shift),
            (896, true, '"', shift),
            (920, false, '"', shift),
        ]);
        let (events, down) = console_at(&reports);
        assert!(down.is_empty(), "{down:?} still down");
        assert_eq!(summary(&events), one_keystroke);

        // Shift lifts for one repeat and goes down again, and the key is let
        // go a moment later, with Shift still down: '"' comes up
        let mut reports = console_hold('"', shift, 0, 800);
        reports.extend([(830, true, '2', none), (880, false, '"', shift)]);
        let (events, down) = console_at(&reports);
        assert!(down.is_empty(), "{down:?} still down");
        assert_eq!(summary(&events), one_keystroke);

        // Shift going down again ends the key's autorepeat (the last key
        // pressed repeats), so nothing follows the '2' until the key comes
        // up, as '"' with Shift down or as '2' with Shift let go first
        for (release, modifiers) in [('"', shift), ('2', none)] {
            let mut reports = console_hold('"', shift, 0, 800);
            reports.extend([(830, true, '2', none), (1300, false, release, modifiers)]);
            let (events, down) = console_at(&reports);
            assert!(
                down.is_empty(),
                "released as {release}: {down:?} still down"
            );
            let last = events.last().unwrap();
            assert_eq!(
                last.timestamp - events[0].timestamp,
                Duration::from_millis(1300),
                "released as {release}: {events:?}"
            );
        }

        // Another key pressed while the symbol key is still held after its
        // one '2' repeat: it registers, and the symbol key still comes up
        let mut reports = console_hold('"', shift, 0, 800);
        reports.extend([
            (830, true, '2', none),
            (850, true, 'x', none),
            (920, false, 'x', none),
            (1100, false, '2', none),
        ]);
        let (events, down) = console_at(&reports);
        assert!(down.is_empty(), "{down:?} still down");
        let x: Vec<_> = summary(&events)
            .into_iter()
            .filter(|(key, _)| *key == 45)
            .collect();
        assert_eq!(
            x,
            vec![(45, KeyEventType::Press), (45, KeyEventType::Release)]
        );
    }

    #[test]
    fn the_next_key_rolled_onto_after_a_long_shifted_symbol_registers() {
        let shift = KeyModifiers::SHIFT;
        let none = KeyModifiers::NONE;
        let at = |events: &[KeyEvent], key: u16, kind: KeyEventType| {
            events
                .iter()
                .find(|e| e.key.0 == key && e.event_type == kind)
                .map(|e| e.timestamp - events[0].timestamp)
        };
        // US layout: '!' (Shift+1) held a while, Shift let go, X pressed
        // while the 1 key is still down, the 1 key coming up as '1' (the
        // same key code) just after: X is a keystroke of its own, from its
        // press to its release, whether the 1 key comes up inside the
        // held-back window or after it
        for one_up in [300, 450] {
            let (events, down) = console_at(&[
                (0, true, '!', shift),
                (280, true, 'x', none),
                (one_up, false, '1', none),
                (600, false, 'x', none),
            ]);
            assert!(down.is_empty(), "1 up at {one_up}: {down:?} still down");
            assert_eq!(
                at(&events, 45, KeyEventType::Press),
                Some(Duration::from_millis(280)),
                "1 up at {one_up}: {events:?}"
            );
            assert_eq!(
                at(&events, 45, KeyEventType::Release),
                Some(Duration::from_millis(600)),
                "1 up at {one_up}: {events:?}"
            );
            assert_eq!(
                at(&events, 2, KeyEventType::Release),
                Some(Duration::from_millis(one_up)),
                "1 up at {one_up}: {events:?}"
            );
        }

        // German layout: '"' (Shift+2) held a while, Shift let go, H pressed,
        // the 2 key coming up as '2' after the held-back window: H stays
        // down until it comes up itself
        let (events, down) = console_at(&[
            (0, true, '"', shift),
            (280, true, 'h', none),
            (450, false, '2', none),
            (600, false, 'h', none),
        ]);
        assert!(down.is_empty(), "{down:?} still down");
        assert_eq!(
            summary(&events),
            vec![
                (40, KeyEventType::Press),
                (35, KeyEventType::Press),
                (40, KeyEventType::Release),
                (35, KeyEventType::Release),
            ]
        );
        assert_eq!(
            at(&events, 35, KeyEventType::Release),
            Some(Duration::from_millis(600))
        );

        // Once the symbol key is up the link is gone: pressed again while X
        // is still down, it is not let go with X
        let (events, down) = console_at(&[
            (0, true, '!', shift),
            (280, true, 'x', none),
            (300, false, '1', none),
            (500, true, '1', none),
            (600, false, 'x', none),
            (700, false, '1', none),
        ]);
        assert!(down.is_empty(), "{down:?} still down");
        let ones: Vec<_> = events
            .iter()
            .filter(|e| e.key.0 == 2)
            .map(|e| (e.event_type, e.timestamp - events[0].timestamp))
            .collect();
        assert_eq!(
            ones,
            vec![
                (KeyEventType::Press, Duration::ZERO),
                (KeyEventType::Release, Duration::from_millis(300)),
                (KeyEventType::Press, Duration::from_millis(500)),
                (KeyEventType::Release, Duration::from_millis(700)),
            ]
        );
    }

    #[test]
    fn a_slow_repeat_rate_still_keeps_the_symbol_key_one_keystroke() {
        let shift = KeyModifiers::SHIFT;
        let none = KeyModifiers::NONE;
        // Windows repeat rate at the slow end (400 ms between repeats, 1 s
        // delay): Shift+2 ('"') repeats, Shift is let go, the next repeats
        // type '2' 400 ms apart, and the key comes up as '2'
        let (events, down) = console_at(&[
            (0, true, '"', shift),
            (1000, true, '"', shift),
            (1400, true, '"', shift),
            (1800, true, '2', none),
            (2200, true, '2', none),
            (2300, false, '2', none),
        ]);
        assert!(down.is_empty(), "{down:?} still down");
        assert_eq!(
            summary(&events),
            vec![(40, KeyEventType::Press), (40, KeyEventType::Release)]
        );
        assert_eq!(
            events[1].timestamp - events[0].timestamp,
            Duration::from_millis(2300)
        );

        // Shift let go before the first repeat: no interval known yet, but
        // the symbol key is not left down either
        let (_, down) = console_at(&[
            (0, true, '"', shift),
            (1000, true, '2', none),
            (1400, true, '2', none),
            (1800, true, '2', none),
            (1900, false, '2', none),
        ]);
        assert!(down.is_empty(), "{down:?} still down");
    }

    #[test]
    fn another_key_pressed_while_a_symbol_key_repeats_still_registers() {
        let shift = KeyModifiers::SHIFT;
        let none = KeyModifiers::NONE;
        // US layout: Shift+' ('"') held until it repeats, Shift let go (the
        // repeats type '\'', the same key), then '2' pressed and released,
        // then the quote key let go.
        let mut reports = console_hold('"', shift, 0, 800);
        reports.extend([
            (830, true, '\'', none),
            (863, true, '\'', none),
            (880, true, '2', none),
            (960, false, '2', none),
            (1100, false, '\'', none),
        ]);
        let (events, down) = console_at(&reports);
        assert!(down.is_empty(), "{down:?}");
        assert_eq!(
            summary(&events),
            vec![
                (40, KeyEventType::Press),
                (3, KeyEventType::Press),
                (3, KeyEventType::Release),
                (40, KeyEventType::Release),
            ]
        );

        // Shift let go and another key pressed in the same instant, while
        // the symbol key still repeats: a held key is no autorepeat (its own
        // repeats start only after the repeat delay), so it is a new key,
        // reported with the time it went down
        for hold_ms in [150, 600] {
            let mut reports = console_hold('"', shift, 0, 800);
            reports.push((820, true, '5', none));
            if hold_ms > 500 {
                reports.extend(
                    (1320..820 + hold_ms)
                        .step_by(33)
                        .map(|ms| (ms, true, '5', none)),
                );
            }
            reports.push((820 + hold_ms, false, '5', none));
            reports.push((820 + hold_ms + 100, false, '\'', none));
            let (events, down) = console_at(&reports);
            assert!(down.is_empty(), "held {hold_ms} ms: {down:?}");
            assert_eq!(
                summary(&events),
                vec![
                    (40, KeyEventType::Press),
                    (6, KeyEventType::Press),
                    (6, KeyEventType::Release),
                    (40, KeyEventType::Release),
                ],
                "held {hold_ms} ms"
            );
            let t0 = events[0].timestamp;
            assert_eq!(events[1].timestamp - t0, Duration::from_millis(820));
        }

        // A slow typist holding the quote key (Shift already up) presses '5'
        // and keeps it down a moment: no repeat follows, so it is a key
        let (events, down) = console_at(&[
            (0, true, '"', shift),
            (300, true, '5', none),
            (440, false, '5', none),
            (480, false, '\'', none),
        ]);
        assert!(down.is_empty(), "{down:?}");
        assert_eq!(
            summary(&events),
            vec![
                (40, KeyEventType::Press),
                (6, KeyEventType::Press),
                (6, KeyEventType::Release),
                (40, KeyEventType::Release),
            ]
        );

        // Another key went down after the symbol key (Shift+X), so the
        // symbol key no longer autorepeats: a key pressed next without Shift
        // is a key of its own at once
        let (mut l, rx) = listener();
        l.set_release_reporting(true);
        l.terminal.set_kind(TerminalKind::Console);
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        l.press_with_at(CtKeyCode::Char('"'), shift, at(0));
        for ms in (500..800).step_by(33) {
            l.press_with_at(CtKeyCode::Char('"'), shift, at(ms));
        }
        assert!(l.press_with_at(CtKeyCode::Char('X'), shift, at(800)));
        assert!(l.press_with_at(CtKeyCode::Char('5'), none, at(820)));
        assert_eq!(rx.try_iter().count(), 3);

        // The same once that key is let go again: the symbol key still
        // does not autorepeat, so a quick tap is a key of its own
        let mut reports = console_hold('"', shift, 0, 800);
        reports.extend([
            (820, true, 'X', shift),
            (880, false, 'X', shift),
            (900, true, '5', none),
            (960, false, '5', none),
            (1100, false, '2', none),
        ]);
        let (events, down) = console_at(&reports);
        assert!(down.is_empty(), "{down:?}");
        assert_eq!(
            summary(&events),
            vec![
                (40, KeyEventType::Press),
                (45, KeyEventType::Press),
                (45, KeyEventType::Release),
                (6, KeyEventType::Press),
                (6, KeyEventType::Release),
                (40, KeyEventType::Release),
            ]
        );

        // Typed quickly without autorepeat, every keystroke is its own
        let (events, down) = console_at(&[
            (0, true, '"', shift),
            (60, true, '2', none),
            (90, false, '"', shift),
            (130, false, '2', none),
        ]);
        assert!(down.is_empty(), "{down:?}");
        assert_eq!(
            summary(&events),
            vec![
                (40, KeyEventType::Press),
                (3, KeyEventType::Press),
                (40, KeyEventType::Release),
                (3, KeyEventType::Release),
            ]
        );
    }

    #[test]
    fn kitty_protocol_presses_are_never_held_back() {
        use crossterm::event::ModifierKeyCode as Mk;
        // The kitty protocol names the key itself (Shift+2 is '2' with
        // Shift), so a key tapped while Shift+2 is held past the autorepeat
        // delay, Shift already up, is reported at once and the digit stays
        // down until it comes up
        let (mut l, rx) = listener();
        l.set_release_reporting(true);
        l.terminal.set_kind(TerminalKind::Kitty);
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let shift = KeyModifiers::SHIFT;
        let none = KeyModifiers::NONE;
        let left_shift = CtKeyCode::Modifier(Mk::LeftShift);
        assert!(l.press_with_at(left_shift, shift, at(0)));
        assert!(l.press_with_at(CtKeyCode::Char('2'), shift, at(10)));
        assert!(l.release_with_at(left_shift, none, at(250)));
        assert!(l.press_with_at(CtKeyCode::Char('a'), none, at(300)));
        assert!(l.release_with_at(CtKeyCode::Char('a'), none, at(370)));
        assert!(l.release_with_at(CtKeyCode::Char('2'), none, at(600)));
        assert!(l.pressed_keys().is_empty());
        let events: Vec<(u16, KeyEventType, Duration)> = rx
            .try_iter()
            .map(|e| (e.key.0, e.event_type, e.timestamp - t0))
            .collect();
        let ms = Duration::from_millis;
        assert_eq!(
            events,
            vec![
                (42, KeyEventType::Press, ms(0)),
                (3, KeyEventType::Press, ms(10)),
                (42, KeyEventType::Release, ms(250)),
                (30, KeyEventType::Press, ms(300)),
                (30, KeyEventType::Release, ms(370)),
                (3, KeyEventType::Release, ms(600)),
            ]
        );
    }

    /// Like [`console_at`], with the layout of the reports set.
    fn console_on(
        layout: &str,
        reports: &[(u64, bool, char, KeyModifiers)],
    ) -> (Vec<KeyEvent>, Vec<u16>) {
        console_with(&[Legend::for_xkb(layout).unwrap()], reports)
    }

    #[test]
    fn symbol_keys_of_a_known_layout_are_one_key_whatever_shift_does() {
        use KeyEventType::{Press, Release};
        let shift = KeyModifiers::SHIFT;
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        let none = KeyModifiers::NONE;
        // (layout, typed, released as, the key)
        for (layout, typed, modifiers, after, key) in [
            ("de", '"', shift, '2', 3),
            ("de", '?', shift, 'ß', 12),
            ("de", '\'', shift, '#', 43),
            ("de", '>', shift, '<', 86),
            ("fr", '1', shift, '&', 2),
            ("fr", '2', shift, 'é', 3),
            ("fr", '%', shift, 'ù', 40),
            // Caps Lock types the digits as well
            ("fr", '1', none, '1', 2),
        ] {
            // Tapped, with Shift let go first or pressed only for the release
            for reports in [
                [(0, true, typed, modifiers), (80, false, after, none)],
                [(0, true, after, none), (80, false, typed, modifiers)],
            ] {
                let (events, down) = console_on(layout, &reports);
                assert!(down.is_empty(), "{layout} {typed}: {down:?} still down");
                assert_eq!(
                    summary(&events),
                    [(key, Press), (key, Release)],
                    "{layout} {typed}"
                );
            }

            // Held until it repeats, and Shift let go first
            let mut reports = console_hold(typed, modifiers, 0, 800);
            let next = reports.last().unwrap().0 + 33;
            reports.extend((0..6).map(|i| (next + i * 33, true, after, none)));
            reports.push((next + 200, false, after, none));
            let (events, down) = console_on(layout, &reports);
            assert!(down.is_empty(), "{layout} {typed}: {down:?} still down");
            assert_eq!(
                summary(&events),
                [(key, Press), (key, Release)],
                "{layout} {typed}"
            );
            assert_eq!(
                events[1].timestamp - events[0].timestamp,
                Duration::from_millis(next + 200)
            );
        }

        // What AltGr types is on no key of the tables: better no key than a
        // wrong one, and nothing may stay down
        let tap = [(0, true, '@', altgr), (80, false, 'q', none)];
        let (events, down) = console_on("de", &tap);
        assert!(events.is_empty() && down.is_empty(), "{events:?} {down:?}");
        // Held, with AltGr let go first, the rest of the hold is a Q
        let mut reports = console_hold('@', altgr, 0, 800);
        reports.extend([(830, true, 'q', none), (863, true, 'q', none)]);
        reports.push((880, false, 'q', none));
        let (events, down) = console_on("de", &reports);
        assert!(down.is_empty(), "{down:?}");
        assert_eq!(summary(&events), [(16, Press), (16, Release)]);
    }

    #[test]
    fn a_letter_let_go_with_altgr_down_comes_up() {
        // Q, then AltGr for the next character before Q is up: it comes up
        // as '@'
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        let reports = [(0, true, 'q', KeyModifiers::NONE), (80, false, '@', altgr)];
        for layout in ["de", "us"] {
            let (events, down) = console_on(layout, &reports);
            assert!(down.is_empty(), "{layout}: {down:?} still down");
            assert_eq!(
                summary(&events),
                [(16, KeyEventType::Press), (16, KeyEventType::Release)]
            );
        }
    }

    #[test]
    fn a_key_held_while_the_layout_turns_out_to_be_another_comes_up() {
        // 'y' is another key on a German keyboard, which only the next
        // letter shows it to be
        let none = KeyModifiers::NONE;
        let legends = ["us", "de"].map(|id| Legend::for_xkb(id).unwrap());
        let (events, down) = console_with(
            &legends,
            &[
                (0, true, 'y', none),
                (40, true, 'ö', none),
                (80, false, 'y', none),
                (120, false, 'ö', none),
                (400, true, 'y', none),
                (480, false, 'y', none),
            ],
        );
        assert!(down.is_empty(), "{down:?} still down");
        let presses: Vec<u16> = events
            .iter()
            .filter(|e| e.event_type == KeyEventType::Press)
            .map(|e| e.key.0)
            .collect();
        assert_eq!(presses, [21, 39, 44]);
    }

    #[test]
    fn a_held_character_no_key_types_counts_once() {
        let (mut l, rx) = listener();
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        for (ms, c) in hold('ф', 500, 33, 2000) {
            assert!(!l.press_at(CtKeyCode::Char(c), at(ms)));
        }
        l.press_at(CtKeyCode::Char('ф'), at(4000));
        assert_eq!(l.terminal_keys().unplaced(), (vec!['ф'], 2));
        assert_eq!(rx.try_iter().count(), 0);
    }

    #[test]
    fn caps_lock_on_macos_is_one_keystroke_per_report() {
        use KeyEventType::{Press, Release};
        let (mut l, rx) = listener();
        l.set_release_reporting(true);
        l.caps_lock_toggles = true;
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let report =
            |kind| CtKeyEvent::new_with_kind(CtKeyCode::CapsLock, KeyModifiers::NONE, kind);
        // On at 0 s, off at 9 s: two taps, not one hold of 9 s
        l.event_at(&report(KeyEventKind::Press), at(0));
        assert_eq!(l.pressed_keys(), [CAPS_LOCK]);
        l.poll_at(at(50));
        l.poll_at(at(120));
        assert!(l.pressed_keys().is_empty());
        l.event_at(&report(KeyEventKind::Release), at(9000));
        l.poll_at(at(9200));
        // A terminal that does report the key coming up
        l.event_at(&report(KeyEventKind::Press), at(12_000));
        l.event_at(&report(KeyEventKind::Release), at(12_060));
        l.event_at(&report(KeyEventKind::Press), at(15_000));
        l.poll_at(at(15_150));
        l.event_at(&report(KeyEventKind::Release), at(15_200));
        l.poll_at(at(16_000));
        let events: Vec<_> = rx
            .try_iter()
            .map(|e| ((e.timestamp - t0).as_millis(), e.event_type))
            .collect();
        assert_eq!(
            events,
            [
                (0, Press),
                (100, Release),
                (9000, Press),
                (9100, Release),
                (12_000, Press),
                (12_060, Release),
                (15_000, Press),
                (15_100, Release),
            ]
        );
    }

    #[test]
    fn keys_down_when_the_window_loses_the_focus_come_up() {
        use crossterm::event::ModifierKeyCode as Mk;
        let (mut l, rx) = listener();
        l.set_release_reporting(true);
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let none = KeyModifiers::NONE;
        // Alt+Tab: Alt comes up in the other window. J was held for a second
        let alt = CtKeyCode::Modifier(Mk::LeftAlt);
        l.press_with_at(CtKeyCode::Char('j'), none, at(0));
        l.event_at(
            &CtKeyEvent::new_with_kind(CtKeyCode::Char('j'), none, KeyEventKind::Repeat),
            at(1000),
        );
        l.press_with_at(alt, KeyModifiers::ALT, at(1050));
        l.focus_lost_at(at(6000));
        assert!(l.pressed_keys().is_empty());
        // Back again: nothing is left of it, and the next press counts
        assert!(!l.release_with_at(alt, none, at(9000)));
        assert!(l.press_with_at(alt, KeyModifiers::ALT, at(9500)));
        l.focus_lost_at(at(9540));
        l.focus_lost_at(at(9900));
        let events: Vec<_> = rx
            .try_iter()
            .map(|e| ((e.timestamp - t0).as_millis(), e.key.0, e.event_type))
            .collect();
        use KeyEventType::{Press, Release};
        assert_eq!(
            events,
            [
                (0, 36, Press),
                (1050, 56, Press),
                // No hold is made up that nobody saw end
                (1100, 36, Release),
                (1150, 56, Release),
                (9500, 56, Press),
                (9540, 56, Release),
            ]
        );
    }

    #[test]
    fn unknown_keys_are_dropped() {
        let (mut l, rx) = listener();
        assert!(!l.send_press(CtKeyCode::Null));
        assert!(!l.send_press(CtKeyCode::Char('é')));
        assert_eq!(rx.try_iter().count(), 0);
    }
}
