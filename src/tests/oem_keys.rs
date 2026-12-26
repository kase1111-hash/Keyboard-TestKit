//! The OEM/FN view: keys beyond the standard ones
//!
//! Shows which media, brightness, macro and vendor keys arrive, with their
//! names and codes, which key is Fn, and what FN combinations and key
//! mappings would stand for. It changes no key: that is what the mapper
//! (`--mapper`) is for.

use super::{InputSource, KeyboardTest, TestResult};
use crate::keyboard::chord::{Chord, ChordDetector};
use crate::keyboard::keymap::{is_oem_key, KEYMAP, KEY_UNIDENTIFIED, KEY_WAKEUP};
use crate::keyboard::remap::{FnKeyMode, KeyRemapper, RemapResult};
use crate::keyboard::{key_name, KeyCode, KeyEvent, KeyEventType};

/// Something the view lists: a key, or one that sends a shortcut.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    Key(KeyCode),
    Shortcut(Chord),
}

/// Test for OEM keys, the FN key and its combinations
pub struct OemKeyTest {
    /// Key remapper for handling OEM keys
    remapper: KeyRemapper,
    /// Where key events come from
    input_source: InputSource,
    /// Keys beyond the standard ones and how often they were pressed, the
    /// latest first
    seen: Vec<(Seen, u32)>,
    /// The latest key that may be the user's FN key and is not known as one
    fn_candidate: Option<KeyCode>,
    /// FN keys the user added in the view
    added_fn_keys: Vec<KeyCode>,
    /// Finds the keys that send a shortcut
    chords: ChordDetector,
    /// FN key press count
    fn_press_count: u32,
    /// FN combo activations
    fn_combo_count: u32,
    /// Keys remapped count
    remapped_count: u32,
    /// Last FN combo result
    last_fn_combo: Option<(KeyCode, KeyCode)>,
}

impl OemKeyTest {
    pub fn new() -> Self {
        Self {
            remapper: KeyRemapper::new(),
            input_source: InputSource::Evdev,
            seen: Vec::new(),
            fn_candidate: None,
            added_fn_keys: Vec::new(),
            chords: ChordDetector::new(),
            fn_press_count: 0,
            fn_combo_count: 0,
            remapped_count: 0,
            last_fn_combo: None,
        }
    }

    /// Create with a specific FN mode
    pub fn with_fn_mode(mode: FnKeyMode) -> Self {
        let mut test = Self::new();
        test.remapper.set_fn_mode(mode);
        test
    }

    /// Tell the test where events come from: a terminal reports neither the
    /// FN key nor most of the others, so their absence says nothing.
    pub fn set_input_source(&mut self, source: InputSource) {
        self.input_source = source;
    }

    /// Get reference to the remapper
    pub fn remapper(&self) -> &KeyRemapper {
        &self.remapper
    }

    /// Get mutable reference to the remapper
    pub fn remapper_mut(&mut self) -> &mut KeyRemapper {
        &mut self.remapper
    }

    /// Set the FN key mode
    pub fn set_fn_mode(&mut self, mode: FnKeyMode) {
        self.remapper.set_fn_mode(mode);
    }

    /// Get the current FN mode
    pub fn fn_mode(&self) -> FnKeyMode {
        self.remapper.fn_mode()
    }

    /// Add a custom key mapping
    pub fn add_mapping(&mut self, from: u16, to: u16) {
        self.remapper.add_mapping(from, to);
    }

    /// Add an FN key scancode to recognize
    pub fn add_fn_scancode(&mut self, scancode: u16) {
        self.remapper.add_fn_scancode(scancode);
    }

    /// Take the latest key that may be the user's FN key as one: a key
    /// without a name, or the wake-up key, which many ThinkPads send for Fn.
    /// Returns the key, or `None` if none has been pressed.
    pub fn add_last_unknown_as_fn(&mut self) -> Option<KeyCode> {
        let key = self.fn_candidate.take()?;
        self.remapper.add_fn_scancode(key.as_u16());
        self.added_fn_keys.push(key);
        Some(key)
    }

    /// Undo [`OemKeyTest::add_last_unknown_as_fn`] for every key added.
    /// Returns those keys.
    pub fn forget_added_fn_keys(&mut self) -> Vec<KeyCode> {
        for key in &self.added_fn_keys {
            self.remapper.remove_fn_scancode(key.as_u16());
        }
        std::mem::take(&mut self.added_fn_keys)
    }

    /// Add an FN+key combination mapping
    pub fn add_fn_combo(&mut self, key_scancode: u16, result_scancode: u16) {
        self.remapper.add_fn_combo(key_scancode, result_scancode);
    }

    /// Check if FN is currently held
    pub fn is_fn_held(&self) -> bool {
        self.remapper.is_fn_held()
    }

    /// Keys this program has no name for, except FN keys, with how often
    /// each was pressed, by code
    pub fn detected_unknown(&self) -> Vec<(KeyCode, u32)> {
        let mut unknown: Vec<_> = self
            .seen
            .iter()
            .filter_map(|(seen, presses)| match seen {
                Seen::Key(key) if self.is_unknown(*key) => Some((*key, *presses)),
                _ => None,
            })
            .collect();
        unknown.sort_by_key(|(key, _)| key.0);
        unknown
    }

    fn is_unknown(&self, key: KeyCode) -> bool {
        !KEYMAP.contains_key(&key) && !self.remapper.is_fn_key(key.as_u16())
    }

    /// Count a press and move the key to the front of the list
    fn record(&mut self, seen: Seen) {
        let presses = match self.seen.iter().position(|(s, _)| *s == seen) {
            Some(i) => self.seen.remove(i).1,
            None => 0,
        };
        self.seen.insert(0, (seen, presses + 1));
    }

    /// Name of a listed key, and what else there is to say about it
    fn describe(&self, seen: &Seen) -> String {
        let key = match seen {
            Seen::Key(key) => *key,
            Seen::Shortcut(chord) => return chord.name(),
        };
        let note = if self.remapper.is_fn_key(key.as_u16()) {
            " (counts as FN)"
        } else if self.fn_candidate == Some(key) {
            " (your FN key? Then press a)"
        } else if key == KEY_UNIDENTIFIED {
            " (the system has no code for it)"
        } else if self.is_unknown(key) {
            " (no name known)"
        } else {
            ""
        };
        format!("{}{}", key_name(key), note)
    }

    /// What arrived so far, or why nothing can
    fn summary_rows(&self) -> Vec<TestResult> {
        let raw = self.input_source == InputSource::Evdev;
        let unnamed = self.detected_unknown().len();
        let count = match (self.seen.len(), unnamed) {
            (0, _) => "none yet: press FN, media and macro keys".to_string(),
            (n, 0) => format!("{n} different"),
            (n, unnamed) => format!("{n} different, {unnamed} without a name"),
        };
        let mut rows = Vec::new();
        if let Some((last, _)) = self.seen.first() {
            let code = match last {
                Seen::Key(key) => format!("code {}: ", key.0),
                Seen::Shortcut(_) => String::new(),
            };
            let value = format!("{code}{}", self.describe(last));
            rows.push(TestResult::ok("Last OEM Key", value));
        }
        if raw {
            rows.push(TestResult::info("OEM Keys", count));
            rows.push(if self.is_fn_held() {
                TestResult::ok("FN Key Held", "Yes")
            } else {
                TestResult::info(
                    "FN Key Held",
                    match self.fn_press_count {
                        // Most keyboards act on it themselves
                        0 => "No (not seen: most keyboards send nothing for it)".to_string(),
                        n => format!("No (pressed {n}x so far)"),
                    },
                )
            });
            return rows;
        }
        rows.push(TestResult::info(
            "OEM Keys",
            if self.seen.is_empty() {
                "n/a (terminal input)".to_string()
            } else {
                format!("{} (others n/a: terminal input)", self.seen.len())
            },
        ));
        rows.push(TestResult::info("FN Key Held", "n/a (terminal input)"));
        rows.push(TestResult::hint(
            "Why n/a",
            "terminals do not pass on FN, brightness or vendor keys",
        ));
        rows.push(if cfg!(target_os = "linux") {
            TestResult::hint(
                "To see them",
                "run with sudo or join the 'input' group (evdev)",
            )
        } else {
            TestResult::hint(
                "To check them",
                "see whether they work: volume, brightness, ...",
            )
        });
        rows
    }
}

impl Default for OemKeyTest {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyboardTest for OemKeyTest {
    fn name(&self) -> &'static str {
        "OEM Key Capture"
    }

    fn description(&self) -> &'static str {
        "Shows media, macro and vendor keys, the FN key and its combinations"
    }

    fn process_event(&mut self, event: &KeyEvent) {
        let key = event.key;
        let pressed = event.event_type == KeyEventType::Press;
        let chord = if pressed {
            self.chords.press(key, event.timestamp)
        } else if self.input_source.has_precise_timestamps() {
            self.chords.release(key, event.timestamp)
        } else {
            None
        };
        let result = self.remapper.process_key(key, pressed);

        let fn_key = self.remapper.is_fn_key(key.as_u16());
        if let Some(chord) = chord {
            self.record(Seen::Shortcut(chord));
        } else if pressed && (fn_key || is_oem_key(key) || self.is_unknown(key)) {
            self.record(Seen::Key(key));
        }
        if !pressed {
            return;
        }
        if !fn_key && (self.is_unknown(key) || key == KEY_WAKEUP) {
            self.fn_candidate = Some(key);
        }
        match result {
            RemapResult::Remapped { .. } => self.remapped_count += 1,
            RemapResult::FnCombo { original, result } => {
                self.fn_combo_count += 1;
                self.last_fn_combo = Some((original, result));
            }
            RemapResult::FnModifier { .. } => self.fn_press_count += 1,
            RemapResult::Unchanged(_) | RemapResult::Blocked(_) => {}
        }
    }

    fn is_complete(&self) -> bool {
        false // Continuous test
    }

    fn get_results(&self) -> Vec<TestResult> {
        // What was measured comes first: a small terminal shows a dozen rows
        let mut results = self.summary_rows();
        let mode = self.fn_mode();
        results.push(TestResult::info(
            "FN Mode",
            format!("{}: {}", mode.name(), mode.effect()),
        ));
        if let Some((from, to)) = self.last_fn_combo {
            results.push(TestResult::ok(
                "Last FN Combo",
                format!(
                    "FN+{} stands for {} ({} so far)",
                    key_name(from),
                    key_name(to),
                    self.fn_combo_count
                ),
            ));
        }

        const LISTED: usize = 12;
        if !self.seen.is_empty() {
            results.push(TestResult::info("--- Keys Seen (latest first) ---", ""));
            for (seen, presses) in self.seen.iter().take(LISTED) {
                results.push(TestResult::info(
                    match seen {
                        Seen::Key(key) => format!("  {} (0x{:03X})", key.0, key.0),
                        Seen::Shortcut(_) => "  shortcut".to_string(),
                    },
                    format!("{presses}x {}", self.describe(seen)),
                ));
            }
            if self.seen.len() > LISTED {
                let more = self.seen.len() - LISTED;
                results.push(TestResult::info("", format!("... and {more} more")));
            }
        }

        // Key mappings of the config
        let mut mappings: Vec<(u16, u16)> = self.remapper.export_mappings();
        if self.remapper.is_enabled() && !mappings.is_empty() {
            mappings.sort_unstable();
            results.push(TestResult::info("", ""));
            results.push(TestResult::info("--- Key Mappings ---", ""));
            results.push(TestResult::info(
                "Mapped presses",
                format!("{} (shown here only)", self.remapped_count),
            ));
            for (from, to) in mappings.iter().take(5) {
                results.push(TestResult::info(
                    format!("  {from} (0x{from:03X})"),
                    format!(
                        "{} stands for {}",
                        key_name(KeyCode(*from)),
                        key_name(KeyCode(*to))
                    ),
                ));
            }
            if mappings.len() > 5 {
                let more = mappings.len() - 5;
                results.push(TestResult::info("", format!("... and {more} more")));
            }
        }

        results.push(TestResult::info("", ""));
        results.push(TestResult::hint("--- Controls ---", ""));
        for (key, what) in [
            ("[a] Add FN key", "count the last key without a name as FN"),
            ("[f] FN mode", "choose which FN combos are shown"),
            ("[c] Clear", "forget key mappings and added FN keys"),
        ] {
            results.push(TestResult::info(key, what));
        }
        results.push(TestResult::info("", ""));
        results.push(TestResult::hint("--- What This Measures ---", ""));
        results.push(TestResult::info(
            "What it shows",
            "keys beyond the standard ones, with their codes",
        ));
        results.push(TestResult::info(
            "No key changes",
            "combos and mappings are shown, not sent",
        ));
        if cfg!(target_os = "linux") {
            results.push(TestResult::info(
                "To change keys",
                "set key_mappings in config.toml, run --mapper",
            ));
        }
        results
    }

    fn reset(&mut self) {
        self.seen.clear();
        self.fn_candidate = None;
        self.chords.reset();
        self.fn_press_count = 0;
        self.fn_combo_count = 0;
        self.remapped_count = 0;
        self.last_fn_combo = None;
        self.remapper.reset_state();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn make_event(key: u16, pressed: bool) -> KeyEvent {
        KeyEvent::new(
            KeyCode::new(key),
            if pressed {
                KeyEventType::Press
            } else {
                KeyEventType::Release
            },
            Instant::now(),
            1000,
        )
    }

    #[test]
    fn test_new_oem_test() {
        let test = OemKeyTest::new();
        assert!(!test.is_fn_held());
        assert_eq!(test.fn_press_count, 0);
    }

    #[test]
    fn test_fn_key_detection() {
        let mut test = OemKeyTest::new();

        // Press FN key (scancode 464)
        let event = make_event(464, true);
        test.process_event(&event);

        assert!(test.is_fn_held());
        assert_eq!(test.fn_press_count, 1);

        // Release FN key
        let event = make_event(464, false);
        test.process_event(&event);

        assert!(!test.is_fn_held());
    }

    #[test]
    fn test_fn_combo() {
        let mut test = OemKeyTest::with_fn_mode(FnKeyMode::MapToFKeys);

        // Press FN
        test.process_event(&make_event(464, true));

        // Press 1 (should map to F1)
        test.process_event(&make_event(2, true));

        assert_eq!(test.fn_combo_count, 1);
        assert!(test.last_fn_combo.is_some());

        let (from, to) = test.last_fn_combo.unwrap();
        assert_eq!(from.as_u16(), 2); // Key 1
        assert_eq!(to.as_u16(), 59); // F1
    }

    /// Press and release keys one after another.
    fn tap(test: &mut OemKeyTest, keys: &[u16]) {
        for key in keys {
            test.process_event(&make_event(*key, true));
            test.process_event(&make_event(*key, false));
        }
    }

    fn value(test: &OemKeyTest, label: &str) -> String {
        let rows = test.get_results();
        match rows.iter().find(|r| r.label.trim() == label) {
            Some(row) => row.value.clone(),
            None => panic!("no {label} in {rows:?}"),
        }
    }

    #[test]
    fn keys_are_listed_with_name_code_and_count() {
        let mut test = OemKeyTest::new();
        assert!(value(&test, "OEM Keys").starts_with("none yet"));
        // Mute, a macro key, a key without a name; A is a standard key
        tap(&mut test, &[113, 656, 599, 30, 113]);
        assert_eq!(value(&test, "OEM Keys"), "3 different, 1 without a name");
        assert_eq!(value(&test, "Last OEM Key"), "code 113: Mute");
        assert_eq!(value(&test, "113 (0x071)"), "2x Mute");
        assert_eq!(value(&test, "656 (0x290)"), "1x Macro1");
        assert_eq!(
            value(&test, "599 (0x257)"),
            "1x Key 0x257 (your FN key? Then press a)"
        );
        assert_eq!(test.detected_unknown(), [(KeyCode(599), 1)]);
    }

    #[test]
    fn results_come_first_and_fit_a_small_terminal() {
        let mut test = OemKeyTest::with_fn_mode(FnKeyMode::RestoreWithModifier);
        test.process_event(&make_event(464, true));
        tap(&mut test, &[57]);
        test.process_event(&make_event(464, false));
        tap(&mut test, &[228, 599, 143, 240]);
        tap(&mut test, &[125, 42]);
        let rows = test.get_results();
        // An 80x24 terminal shows 12 rows, with 57 columns for the value
        let shown: Vec<_> = rows.iter().take(12).collect();
        for name in ["Key 0x257", "KbdBacklightToggle", "PlayPause", "Fn"] {
            assert!(
                shown.iter().any(|r| r.value.contains(name)),
                "{name}: {rows:?}"
            );
        }
        for source in [
            InputSource::Evdev,
            InputSource::TerminalWithRelease,
            InputSource::TerminalPressOnly,
        ] {
            test.set_input_source(source);
            for mode in 0..5 {
                for row in test.get_results() {
                    let header = row.label.starts_with("---");
                    assert!(header || row.label.len() <= 17, "{row:?}");
                    assert!(row.value.chars().count() <= 57, "{mode}: {row:?}");
                }
                test.set_fn_mode(test.fn_mode().next());
            }
        }
    }

    #[test]
    fn the_last_key_without_a_name_becomes_the_fn_key() {
        let mut test = OemKeyTest::new();
        assert_eq!(test.add_last_unknown_as_fn(), None);
        // The macro key was tried more often, the Fn key last; Mute and the
        // letter after it have names
        tap(&mut test, &[598, 598, 598, 599, 113, 30]);
        assert_eq!(test.add_last_unknown_as_fn(), Some(KeyCode(599)));
        assert!(test.remapper().is_fn_key(599) && !test.remapper().is_fn_key(598));
        assert_eq!(value(&test, "599 (0x257)"), "1x Key 0x257 (counts as FN)");
        assert_eq!(test.detected_unknown(), [(KeyCode(598), 3)]);
        // Pressing it again does not offer it anew
        tap(&mut test, &[599]);
        assert_eq!(value(&test, "FN Key Held"), "No (pressed 1x so far)");
        assert_eq!(test.add_last_unknown_as_fn(), None);
        // And it can be undone
        assert_eq!(test.forget_added_fn_keys(), [KeyCode(599)]);
        assert!(!test.remapper().is_fn_key(599) && test.remapper().is_fn_key(464));
    }

    #[test]
    fn ordinary_keys_are_never_offered_as_fn() {
        let mut test = OemKeyTest::new();
        // Letters, numpad, regional, media, F13 and unidentified keys
        let named = [30, 76, 85, 89, 95, 121, 122, 123, 124, 113, 183, 240];
        tap(&mut test, &named);
        assert_eq!(test.add_last_unknown_as_fn(), None);
        assert!(test.detected_unknown().is_empty());
        // What many ThinkPads send for Fn has a name, but may be it
        tap(&mut test, &[143]);
        assert_eq!(test.add_last_unknown_as_fn(), Some(KeyCode(143)));
    }

    #[test]
    fn a_terminal_says_what_it_cannot_show() {
        for source in [
            InputSource::TerminalWithRelease,
            InputSource::TerminalPressOnly,
        ] {
            let mut test = OemKeyTest::new();
            test.set_input_source(source);
            assert_eq!(value(&test, "OEM Keys"), "n/a (terminal input)");
            assert_eq!(value(&test, "FN Key Held"), "n/a (terminal input)");
            // Some get through: F13 with the kitty protocol
            tap(&mut test, &[183]);
            assert_eq!(value(&test, "Last OEM Key"), "code 183: F13");
            assert_eq!(value(&test, "OEM Keys"), "1 (others n/a: terminal input)");
        }
    }

    #[test]
    fn keys_that_send_a_shortcut_are_named() {
        use KeyEventType::{Press, Release};
        let t0 = Instant::now();
        let mut test = OemKeyTest::new();
        let mut send = |at: u64, keys: &[u16]| {
            for (kind, at) in [(Press, at), (Release, at + 80)] {
                for (ms, key) in (at..).zip(keys) {
                    let at = t0 + std::time::Duration::from_millis(ms);
                    test.process_event(&KeyEvent::new(KeyCode(*key), kind, at, 0));
                }
            }
        };
        send(0, &[125, 42, 193]); // Copilot
        send(300, &[125, 25]); // Win+P
        send(600, &[125, 42, 193]);
        assert_eq!(test.seen.len(), 2, "{:?}", test.seen);
        assert_eq!(
            value(&test, "Last OEM Key"),
            "Copilot key (sends Win+Shift+F23)"
        );
        assert_eq!(
            value(&test, "shortcut"),
            "2x Copilot key (sends Win+Shift+F23)"
        );
        assert!(test
            .get_results()
            .iter()
            .any(|r| r.value == "1x a key that sends Win+P"));
    }

    #[test]
    fn test_custom_mapping() {
        let mut test = OemKeyTest::new();
        test.add_mapping(58, 1); // CapsLock -> Escape

        let event = make_event(58, true);
        test.process_event(&event);

        assert_eq!(test.remapped_count, 1);
    }

    #[test]
    fn test_reset() {
        let mut test = OemKeyTest::new();

        test.process_event(&make_event(464, true));
        test.process_event(&make_event(113, true));

        assert!(test.is_fn_held());
        assert_eq!(test.fn_press_count, 1);
        assert_eq!(test.seen.len(), 2);

        test.reset();

        assert!(!test.is_fn_held());
        assert_eq!(test.fn_press_count, 0);
        assert!(test.seen.is_empty());
    }

    #[test]
    fn test_get_results() {
        let test = OemKeyTest::new();
        let results = test.get_results();

        assert!(!results.is_empty());

        // Should contain FN status
        let labels: Vec<_> = results.iter().map(|r| r.label.as_str()).collect();
        assert!(labels.contains(&"FN Key Held"));
        assert!(labels.contains(&"FN Mode"));
    }
}
