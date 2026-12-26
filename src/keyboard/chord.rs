//! Keys that send a whole shortcut
//!
//! Some keys have no code of their own: the keyboard types a shortcut for
//! them. The Copilot key sends Win+Shift+F23, display and settings keys of
//! laptops send Win+P or Win+I. To the computer that is several keys being
//! pressed, so a Copilot key would vouch for a left Shift that is dead.
//!
//! The timing gives them away. The keys of such a chord go down one keyboard
//! report apart and come up the same way. Two fingers that press Win and the
//! key next to it at once manage that now and then, so only some chords are
//! certain to come from one key (see [`Chord::is_one_key`]).

use super::keymap::{is_modifier, key_name, KEY_F23, KEY_LSHIFT, KEY_LSUPER};
use super::KeyCode;
use std::time::{Duration, Instant};

/// Longest time from one key of a chord to the next, going down or coming
/// up: a little over the 8 ms between two reports of a slow USB keyboard.
const MAX_GAP: Duration = Duration::from_millis(10);
/// The same for F23 after Win and Shift. No finger presses that, so it may
/// take the time a wireless keyboard needs.
const MAX_GAP_F23: Duration = Duration::from_millis(50);
/// How long a key that sends a shortcut is expected to be held at most.
const MAX_HOLD: Duration = Duration::from_secs(1);

/// A shortcut that one key sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chord {
    keys: Vec<KeyCode>,
}

impl Chord {
    /// The keys the computer saw going down.
    pub fn keys(&self) -> &[KeyCode] {
        &self.keys
    }

    /// Whether it is sure to be the Copilot key's.
    pub fn is_copilot(&self) -> bool {
        self.keys.contains(&KEY_F23)
    }

    /// Whether one key must have sent it. Any other chord may as well be two
    /// fingers on two keys.
    pub fn is_one_key(&self) -> bool {
        self.is_copilot() || self.keys.iter().filter(|k| is_modifier(**k)).count() >= 4
    }

    /// The shortcut as people write it: "Win+Shift+F23".
    pub fn shortcut(&self) -> String {
        // Codes of the left and the right key
        let mut parts: Vec<String> = [
            ("Win", [125, 126]),
            ("Ctrl", [29, 97]),
            ("Alt", [56, 100]),
            ("Shift", [42, 54]),
        ]
        .into_iter()
        .filter(|(_, codes)| self.keys.iter().any(|k| codes.contains(&k.0)))
        .map(|(name, _)| name.to_string())
        .collect();
        let others = self.keys.iter().filter(|k| !is_modifier(**k));
        parts.extend(others.map(|k| key_name(*k).into_owned()));
        parts.join("+")
    }

    /// The key that sent it, for display.
    pub fn name(&self) -> String {
        let shortcut = self.shortcut();
        if self.is_copilot() {
            format!("Copilot key (sends {shortcut})")
        } else if self.keys.len() == 2 && self.keys.contains(&KEY_LSHIFT) {
            // An older Linux kernel does not know the F23 of a laptop's
            // keyboard and passes on the rest
            format!("a key that sends {shortcut} (most likely the Copilot key)")
        } else {
            format!("a key that sends {shortcut}")
        }
    }
}

/// Whether some key may send this combination: Win with one other key, or
/// the ones made of modifiers only, the Copilot key's Win+Shift and the
/// Win+Ctrl+Alt+Shift of Microsoft's Office key.
fn is_shortcut(keys: &[KeyCode]) -> bool {
    let others = keys.iter().filter(|k| !is_modifier(**k)).count();
    keys.contains(&KEY_LSUPER)
        && match others {
            0 => keys.contains(&KEY_LSHIFT) && matches!(keys.len(), 2 | 4),
            1 => true,
            _ => false,
        }
}

/// Finds the [`Chord`]s among the key events.
///
/// Give it every event. Releases tell a chord from two fingers only where
/// the times are those of the keyboard: leave them out for a terminal, whose
/// events are stamped when they are read, and only the Copilot key's F23 is
/// recognised.
#[derive(Debug, Default)]
pub struct ChordDetector {
    /// Keys that went down together, and whether they are up again
    keys: Vec<(KeyCode, bool)>,
    last_down: Option<Instant>,
    last_up: Option<Instant>,
}

impl ChordDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget the keys that are down.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn has(&self, key: KeyCode) -> bool {
        self.keys.iter().any(|(k, _)| *k == key)
    }

    /// A key went down. Returns the Copilot key's chord once it is complete.
    pub fn press(&mut self, key: KeyCode, at: Instant) -> Option<Chord> {
        let gap = if key == KEY_F23 { MAX_GAP_F23 } else { MAX_GAP };
        let together = self
            .last_down
            .is_some_and(|last| at.saturating_duration_since(last) <= gap)
            && self.keys.iter().all(|(_, up)| !up);
        if !together {
            self.reset();
        }
        self.keys.push((key, false));
        self.last_down = Some(at);
        if key == KEY_F23 && self.has(KEY_LSUPER) && self.has(KEY_LSHIFT) {
            self.reset();
            return Some(Chord {
                keys: vec![KEY_LSUPER, KEY_LSHIFT, KEY_F23],
            });
        }
        None
    }

    /// A key came up. Returns the chord it was the last key of.
    pub fn release(&mut self, key: KeyCode, at: Instant) -> Option<Chord> {
        let (_, up) = self.keys.iter_mut().find(|(k, _)| *k == key)?;
        *up = true;
        let together = self
            .last_up
            .is_none_or(|last| at.saturating_duration_since(last) <= MAX_GAP);
        self.last_up = Some(at);
        if !together {
            self.reset();
            return None;
        }
        if self.keys.iter().any(|(_, up)| !up) {
            return None;
        }
        let keys: Vec<KeyCode> = self.keys.drain(..).map(|(k, _)| k).collect();
        self.reset();
        is_shortcut(&keys).then_some(Chord { keys })
    }

    /// Whether the keys that are down may still turn out to be a chord.
    pub fn undecided(&self, now: Instant) -> bool {
        let Some(last) = self.last_down else {
            return false;
        };
        let since = now.saturating_duration_since(last);
        let keys: Vec<KeyCode> = self.keys.iter().map(|(k, _)| *k).collect();
        let may_grow = self.has(KEY_LSUPER) || self.has(KEY_LSHIFT);
        (may_grow && since <= MAX_GAP_F23) || (is_shortcut(&keys) && since <= MAX_HOLD)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOWN: bool = true;
    const UP: bool = false;

    /// Feed `(ms, code, down)` events and collect the chords.
    fn chords(events: &[(u64, u16, bool)]) -> Vec<String> {
        let t0 = Instant::now();
        let mut detector = ChordDetector::new();
        events
            .iter()
            .filter_map(|&(ms, code, down)| {
                let at = t0 + Duration::from_millis(ms);
                if down {
                    detector.press(KeyCode(code), at)
                } else {
                    detector.release(KeyCode(code), at)
                }
            })
            .map(|c| c.name())
            .collect()
    }

    #[test]
    fn the_copilot_key_is_recognised() {
        let name = "Copilot key (sends Win+Shift+F23)";
        // As a laptop sends it, key after key
        let laptop = [
            (0, 125, DOWN),
            (2, 42, DOWN),
            (4, 193, DOWN),
            (90, 193, UP),
            (92, 42, UP),
            (94, 125, UP),
        ];
        assert_eq!(chords(&laptop), [name]);
        // In one USB report, Shift first
        assert_eq!(
            chords(&[(0, 42, DOWN), (0, 125, DOWN), (0, 193, DOWN)]),
            [name]
        );
        // Over a wireless link that delays the F23
        assert_eq!(
            chords(&[(0, 125, DOWN), (8, 42, DOWN), (45, 193, DOWN)]),
            [name]
        );
        // On a kernel that does not know the F23
        let old_kernel = [(0, 125, DOWN), (2, 42, DOWN), (90, 42, UP), (92, 125, UP)];
        assert_eq!(
            chords(&old_kernel),
            ["a key that sends Win+Shift (most likely the Copilot key)"]
        );
    }

    #[test]
    fn other_keys_that_send_shortcuts_are_recognised() {
        let display = [(0, 125, DOWN), (1, 25, DOWN), (80, 25, UP), (81, 125, UP)];
        assert_eq!(chords(&display), ["a key that sends Win+P"]);
        let snip = [
            (0, 125, DOWN),
            (0, 42, DOWN),
            (1, 31, DOWN),
            (2, 31, UP),
            (3, 42, UP),
            (3, 125, UP),
        ];
        assert_eq!(chords(&snip), ["a key that sends Win+Shift+S"]);
        let office = [29, 42, 56, 125];
        let mut events = office.map(|k| (0, k, DOWN)).to_vec();
        events.extend(office.map(|k| (70, k, UP)));
        assert_eq!(chords(&events), ["a key that sends Win+Ctrl+Alt+Shift"]);
    }

    #[test]
    fn keys_pressed_by_hand_are_no_chord() {
        // Win+P with two fingers
        let by_hand = [
            (0, 125, DOWN),
            (60, 25, DOWN),
            (140, 25, UP),
            (170, 125, UP),
        ];
        assert!(chords(&by_hand).is_empty());
        // Down at once by chance, but not up at once
        let chance = [(0, 125, DOWN), (5, 42, DOWN), (80, 42, UP), (105, 125, UP)];
        assert!(chords(&chance).is_empty());
        // Rolled over the bottom left corner
        let rolled = [
            (0, 42, DOWN),
            (30, 29, DOWN),
            (55, 125, DOWN),
            (90, 42, UP),
            (120, 29, UP),
            (150, 125, UP),
        ];
        assert!(chords(&rolled).is_empty());
        // A flat hand brings down letters too
        let hand = [29, 42, 125, 44, 45, 30];
        let mut events = hand.map(|k| (0, k, DOWN)).to_vec();
        events.extend(hand.map(|k| (70, k, UP)));
        assert!(chords(&events).is_empty());
        // Letters typed together, a single key, F23 on a macro pad
        assert!(chords(&[(0, 30, DOWN), (0, 31, DOWN), (70, 30, UP), (70, 31, UP)]).is_empty());
        assert!(chords(&[(0, 125, DOWN), (70, 125, UP)]).is_empty());
        assert!(chords(&[(0, 193, DOWN), (70, 193, UP)]).is_empty());
        // Shift and Win held by the user before something sends F23
        assert!(chords(&[(0, 125, DOWN), (90, 42, DOWN), (400, 193, DOWN)]).is_empty());
    }

    #[test]
    fn a_chord_stays_undecided_until_its_keys_are_up() {
        let t0 = Instant::now();
        let ms = |ms| t0 + Duration::from_millis(ms);
        let mut detector = ChordDetector::new();
        assert!(!detector.undecided(t0));
        detector.press(KeyCode(30), t0);
        assert!(!detector.undecided(t0));
        // A lone Shift: F23 would have come by 50 ms
        detector.press(KEY_LSHIFT, ms(100));
        assert!(detector.undecided(ms(110)));
        assert!(!detector.undecided(ms(200)));
        detector.press(KEY_LSUPER, ms(102));
        assert!(detector.undecided(ms(600)));
        detector.release(KEY_LSUPER, ms(610));
        assert!(detector.release(KEY_LSHIFT, ms(611)).is_some());
        assert!(!detector.undecided(ms(612)));
    }
}
