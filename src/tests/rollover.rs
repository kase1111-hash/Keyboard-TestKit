//! N-Key Rollover and Ghosting test module

use super::auto_test::GOOD_ROLLOVER;
use super::{InputSource, KeyboardTest, ResultStatus, TestResult};
use crate::keyboard::coverage::reading_order;
use crate::keyboard::{key_name, keymap, KeyCode, KeyEvent, KeyEventType};
use std::collections::HashSet;
use std::time::Instant;

/// Where a key of the main block or the numpad sits: its row, and its place
/// in the row, which is its column (keyboards wire the rows, offset as they
/// are, one below the other).
fn matrix_place(key: KeyCode) -> Option<(u16, u16)> {
    let rows = [2..=13, 16..=27, 30..=40, 44..=53, 71..=73, 75..=77, 79..=81];
    rows.iter()
        .zip(0..)
        .find(|(row, _)| row.contains(&key.0))
        .map(|(row, n)| (n, key.0 - row.start()))
}

/// Whether `keys`, held together, are keys that block each other on a
/// keyboard with limited rollover.
///
/// Such a keyboard loses (or makes up) a key when three others form a corner
/// in its key matrix: two in one row, two in one column. Keys of a single
/// row never do, so a hand laid on the home row registers in full on the
/// cheapest keyboard and proves nothing. Q, W, A and S do: they share two
/// rows and two columns.
pub fn can_block_each_other(keys: &[KeyCode]) -> bool {
    let places: Vec<(u16, u16)> = keys.iter().filter_map(|k| matrix_place(*k)).collect();
    places.iter().any(|(row, column)| {
        places.iter().any(|(other_row, other_column)| {
            row != other_row
                && column != other_column
                && places.contains(&(*row, *other_column))
                && places.contains(&(*other_row, *column))
        })
    })
}

/// Test for N-Key Rollover: how many keys register at once.
///
/// The rating counts keys other than modifiers, as a keyboard's rollover
/// limit does: a USB boot-protocol keyboard reports 6 keys plus 8 modifier
/// bits, so 6 letters held with Ctrl, Shift, Alt and Win is still 6KRO.
/// Modifiers are shown next to it.
///
/// Ghost keys are shown (Active Keys) but not detected automatically: a ghost
/// arrives as an ordinary press (see [`RolloverTest::ghost_count`]).
pub struct RolloverTest {
    /// Currently pressed keys
    pressed_keys: HashSet<KeyCode>,
    /// Maximum simultaneous keys achieved, modifiers included
    max_simultaneous: usize,
    /// Maximum simultaneous keys other than modifiers (what the rating uses)
    max_keys: usize,
    /// Modifiers held when `max_keys` was reached
    peak_modifiers: usize,
    /// The keys other than modifiers of that peak, in keyboard order
    peak_keys: Vec<KeyCode>,
    /// Most keys other than modifiers held at once with some among them that
    /// can block each other (see [`can_block_each_other`])
    proven_keys: usize,
    /// History of simultaneous key counts
    rollover_history: Vec<usize>,
    /// Detected ghost keys (keys registered without being pressed)
    ghost_detections: Vec<GhostEvent>,
    /// Total key events processed
    total_events: u64,
    /// Test start time
    start_time: Option<Instant>,
    /// Expected keys (for ghost detection - set by user)
    expected_keys: HashSet<KeyCode>,
    /// Whether key releases are real. With press-only terminal input releases
    /// are synthesized on a timer, so the number of keys "down" at once is
    /// a guess.
    real_releases: bool,
    /// Whether the input source reports modifier keys (the Windows console
    /// does not, so they cannot be counted there)
    modifiers_reported: bool,
}

/// A detected ghosting event
#[derive(Debug, Clone)]
struct GhostEvent {
    ghost_key: KeyCode,
    context_keys: usize,
}

impl RolloverTest {
    pub fn new() -> Self {
        Self {
            pressed_keys: HashSet::new(),
            max_simultaneous: 0,
            max_keys: 0,
            peak_modifiers: 0,
            peak_keys: Vec::new(),
            proven_keys: 0,
            rollover_history: Vec::new(),
            ghost_detections: Vec::new(),
            total_events: 0,
            start_time: None,
            expected_keys: HashSet::new(),
            real_releases: true,
            modifiers_reported: true,
        }
    }

    /// Tell the test where events come from. Without real releases the peak
    /// count is not a measurement and is not shown.
    pub fn set_input_source(&mut self, source: InputSource) {
        self.real_releases = source.has_release_events();
        self.modifiers_reported = source.can_report(keymap::KEY_LSHIFT);
    }

    /// Whether the peak rollover is a measurement with the current input
    /// source (key releases are real).
    pub fn rollover_measurable(&self) -> bool {
        self.real_releases
    }

    /// Get current number of pressed keys
    pub fn current_count(&self) -> usize {
        self.pressed_keys.len()
    }

    /// Get maximum achieved rollover, modifiers included
    pub fn max_rollover(&self) -> usize {
        self.max_simultaneous
    }

    /// Most keys other than modifiers registered at once: the rollover
    /// rating's number.
    pub fn max_keys(&self) -> usize {
        self.max_keys
    }

    /// The keys other than modifiers that registered at the peak, in the
    /// order they are on the keyboard.
    pub fn peak_keys(&self) -> &[KeyCode] {
        &self.peak_keys
    }

    /// Modifiers held at the peak, which do not count toward it.
    pub fn peak_modifiers(&self) -> usize {
        self.peak_modifiers
    }

    /// Whether [`GOOD_ROLLOVER`] keys registered together that a keyboard
    /// with limited rollover would not all have registered.
    pub fn is_proven_good(&self) -> bool {
        self.proven_keys >= GOOD_ROLLOVER
    }

    /// Currently held keys other than modifiers, in keyboard order.
    pub fn held_keys(&self) -> Vec<KeyCode> {
        let mut keys: Vec<KeyCode> = self
            .pressed_keys
            .iter()
            .copied()
            .filter(|k| !keymap::is_modifier(*k))
            .collect();
        keys.sort_by_key(|k| reading_order(*k));
        keys
    }

    /// The peak as shown on the Dashboard: "6", or "6 + 4 modifiers".
    pub fn peak_summary(&self) -> String {
        match self.peak_modifiers {
            0 => format!("{}", self.max_keys),
            n => format!("{} + {} modifier(s)", self.max_keys, n),
        }
    }

    /// Get the rollover rating string (modifiers are not counted). Keyboards
    /// stop at 6 keys or not at all, so 7 fingers do not make a "7KRO" one.
    pub fn rollover_rating(&self) -> String {
        match self.max_keys {
            0 => "Not tested".to_string(),
            n if n > GOOD_ROLLOVER => "NKRO".to_string(),
            n => format!("{}KRO", n),
        }
    }

    /// Number of ghost key events detected.
    ///
    /// Ghosting is not detected automatically: a ghost key arrives as an
    /// ordinary press, and telling it apart needs to know which keys the user
    /// is holding (`expected_keys`), which nothing sets yet. This is 0 unless
    /// that information is supplied.
    pub fn ghost_count(&self) -> usize {
        self.ghost_detections.len()
    }

    /// Get currently pressed keys
    pub fn pressed_keys(&self) -> Vec<KeyCode> {
        self.pressed_keys.iter().copied().collect()
    }

    /// Check for potential ghosting
    /// Returns true if ghosting was detected
    // TODO: Real ghosting detection needs keyboard matrix layout knowledge.
    // This heuristic only works when expected_keys is pre-populated.
    fn check_ghosting(&mut self, new_key: KeyCode) -> bool {
        // Simple ghosting detection: if we have 3+ keys and this key wasn't expected
        // Note: This is a simplified heuristic. Real ghosting detection would need
        // to understand the keyboard matrix layout.

        // For now, we track ghost detections when the user marks keys as unexpected
        // In practice, this would integrate with a visual UI where user can flag ghosts

        if self.pressed_keys.len() >= 3
            && !self.expected_keys.is_empty()
            && !self.expected_keys.contains(&new_key)
        {
            self.ghost_detections.push(GhostEvent {
                ghost_key: new_key,
                context_keys: self.pressed_keys.len(),
            });
            return true;
        }

        false
    }

    /// Get average rollover from history
    pub fn avg_rollover(&self) -> f64 {
        if self.rollover_history.is_empty() {
            return 0.0;
        }
        self.rollover_history.iter().sum::<usize>() as f64 / self.rollover_history.len() as f64
    }
}

/// Key names for a row of the view.
fn names(keys: &[KeyCode]) -> String {
    let names: Vec<_> = keys.iter().map(|k| key_name(*k)).collect();
    names.join(" + ")
}

impl Default for RolloverTest {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyboardTest for RolloverTest {
    fn name(&self) -> &'static str {
        "N-Key Rollover Test"
    }

    fn description(&self) -> &'static str {
        "Tests how many keys can be pressed simultaneously"
    }

    fn process_event(&mut self, event: &KeyEvent) {
        if self.start_time.is_none() {
            self.start_time = Some(Instant::now());
        }

        self.total_events += 1;

        match event.event_type {
            KeyEventType::Press => {
                self.pressed_keys.insert(event.key);

                // Check for ghosting before updating max
                self.check_ghosting(event.key);

                let count = self.pressed_keys.len();
                self.rollover_history.push(count);

                if count > self.max_simultaneous {
                    self.max_simultaneous = count;
                }
                let modifiers = self
                    .pressed_keys
                    .iter()
                    .filter(|k| keymap::is_modifier(**k))
                    .count();
                let keys = count - modifiers;
                if keys > self.max_keys
                    || (keys == self.max_keys && modifiers > self.peak_modifiers)
                {
                    self.max_keys = keys;
                    self.peak_modifiers = modifiers;
                    self.peak_keys = self.held_keys();
                }
                if keys > self.proven_keys && can_block_each_other(&self.held_keys()) {
                    self.proven_keys = keys;
                }
            }
            KeyEventType::Release => {
                self.pressed_keys.remove(&event.key);
            }
        }
    }

    fn is_complete(&self) -> bool {
        // This test runs continuously
        false
    }

    fn get_results(&self) -> Vec<TestResult> {
        let mut results = Vec::new();

        // Tooltip: Explain what this test measures
        results.push(TestResult::hint("--- What This Measures ---", ""));
        results.push(TestResult::info(
            "N-Key Rollover = max keys",
            "pressed simultaneously",
        ));
        results.push(TestResult::info(
            "Ghosting = extra key that",
            "you did not press shows up",
        ));
        results.push(TestResult::info(
            "Look for: 6KRO+ gaming,",
            "NKRO for pro, no extra keys",
        ));
        results.push(TestResult::info("", ""));

        // Current state
        results.push(TestResult::info(
            "Currently Pressed",
            if self.real_releases {
                format!("{} keys", self.current_count())
            } else {
                "n/a (terminal input)".to_string()
            },
        ));

        // Max rollover
        if !self.real_releases {
            // Releases are guessed: a tap stays "down" for up to 750 ms, so
            // fast typing looks like several keys held at once, while the
            // keys of a held chord are let go once autorepeat moves on to
            // the last one. The peak is neither an upper nor a lower bound.
            results.push(TestResult::info("Max Rollover", "n/a (terminal input)"));
            results.push(TestResult::hint(
                "Terminal reports",
                "presses only; releases guessed",
            ));
            results.push(TestResult::hint(
                "rollover needs",
                "releases: evdev or kitty protocol",
            ));
        } else {
            // 1-2 keys is not enough evidence either way (hold more keys to
            // test). 3-5 may be the keyboard's limit or just the number of
            // keys the user held, which the test cannot tell apart. And 6
            // or more only say something if they can block each other.
            let (value, status) = match self.max_keys {
                0 => (self.rollover_rating(), ResultStatus::Info),
                n if n <= 2 => (
                    format!("{n} so far: hold {GOOD_ROLLOVER}+ keys to test"),
                    ResultStatus::Info,
                ),
                n if n < GOOD_ROLLOVER => (self.rollover_rating(), ResultStatus::Warning),
                _ if self.is_proven_good() => (self.rollover_rating(), ResultStatus::Ok),
                n => (format!("{n} keys, not proven yet"), ResultStatus::Info),
            };
            results.push(TestResult::new("Max Rollover", value, status));
            results.push(TestResult::info(
                "Peak Keys",
                match self.peak_modifiers {
                    0 => format!("{} simultaneous", self.max_keys),
                    n => format!("{} keys + {} modifier(s)", self.max_keys, n),
                },
            ));
            if self.max_keys > 2 {
                results.push(TestResult::info("  Registered", names(&self.peak_keys)));
            }
            if self.max_keys >= GOOD_ROLLOVER && !self.is_proven_good() {
                results.push(TestResult::info(
                    "  Hold Q W E A S D",
                    "too: keys like these rarely block each other",
                ));
            } else if self.max_keys == GOOD_ROLLOVER {
                results.push(TestResult::hint(
                    "  Held more than 6?",
                    "6 is the usual USB limit (see NKRO mode)",
                ));
            }
            if !self.modifiers_reported {
                results.push(TestResult::info(
                    "  Shift/Ctrl/Alt/Win",
                    "not reported by this console",
                ));
            }
            if status == ResultStatus::Warning {
                results.push(TestResult::hint(
                    format!("  Held more than {} keys?", self.max_keys),
                    "the keyboard limits rollover",
                ));
                results.push(TestResult::hint(
                    format!("  Held only {}?", self.max_keys),
                    format!("not a fault: hold {}+ keys", GOOD_ROLLOVER),
                ));
                results.push(TestResult::hint(
                    "  (Modifiers",
                    "do not count toward the limit)",
                ));
            }
            results.push(TestResult::info(
                "Avg Rollover",
                format!("{:.1} keys", self.avg_rollover()),
            ));
        }

        // Ghost detections. A ghost arrives as an ordinary key press, so it
        // cannot be told apart without knowing which keys are really held.
        // Nor can the user where the active keys are a guess.
        if self.ghost_detections.is_empty() {
            if self.real_releases {
                results.push(TestResult::info(
                    "Ghosting",
                    "not auto-detected: watch Active Keys for extras",
                ));
            }
        } else {
            results.push(TestResult::error(
                "Ghost Events",
                format!("{} detected", self.ghost_detections.len()),
            ));
            for ghost in self.ghost_detections.iter().take(3) {
                let key_name = key_name(ghost.ghost_key);
                results.push(TestResult::error(
                    format!("  Ghost: {}", key_name),
                    format!("with {} keys held", ghost.context_keys),
                ));
            }
        }

        // Currently pressed key names
        if !self.pressed_keys.is_empty() {
            let mut keys = self.pressed_keys();
            keys.sort_by_key(|k| reading_order(*k));
            results.push(TestResult::info("Active Keys", names(&keys)));
        }

        // Without releases the terminal listener tells taps from autorepeat
        // by their timing alone and estimates the releases
        results.push(TestResult::info(
            "Total Events",
            if self.real_releases {
                format!("{}", self.total_events)
            } else {
                format!("{} (approximate: no key releases)", self.total_events)
            },
        ));

        results
    }

    fn reset(&mut self) {
        self.pressed_keys.clear();
        self.max_simultaneous = 0;
        self.max_keys = 0;
        self.peak_modifiers = 0;
        self.peak_keys.clear();
        self.proven_keys = 0;
        self.rollover_history.clear();
        self.ghost_detections.clear();
        self.total_events = 0;
        self.start_time = None;
        self.expected_keys.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::test_helpers::{press, release};

    #[test]
    fn new_test_initial_state() {
        let test = RolloverTest::new();
        assert_eq!(test.current_count(), 0);
        assert_eq!(test.max_rollover(), 0);
        assert_eq!(test.avg_rollover(), 0.0);
        assert!(test.pressed_keys().is_empty());
    }

    #[test]
    fn rollover_rating_not_tested() {
        let test = RolloverTest::new();
        assert_eq!(test.rollover_rating(), "Not tested");
    }

    #[test]
    fn rollover_rating_2kro() {
        let mut test = RolloverTest::new();
        test.max_keys = 2;
        assert_eq!(test.rollover_rating(), "2KRO");
    }

    #[test]
    fn rollover_rating_6kro() {
        let mut test = RolloverTest::new();
        test.max_keys = 6;
        assert_eq!(test.rollover_rating(), "6KRO");
    }

    #[test]
    fn rollover_rating_nkro() {
        let mut test = RolloverTest::new();
        test.max_keys = 10;
        assert_eq!(test.rollover_rating(), "NKRO");

        test.max_keys = 15;
        assert_eq!(test.rollover_rating(), "NKRO");
    }

    fn row(test: &RolloverTest, label: &str) -> TestResult {
        test.get_results()
            .into_iter()
            .find(|r| r.label == label)
            .unwrap_or_else(|| panic!("no {label} row"))
    }

    #[test]
    fn modifiers_do_not_make_a_6kro_keyboard_nkro() {
        // A USB boot keyboard (6 keys + 8 modifier bits), a palm over Ctrl,
        // Win, Alt and Shift plus six letters: 10 keys down, but 6KRO
        let mut test = RolloverTest::new();
        test.set_input_source(InputSource::Evdev);
        for key in [29u16, 125, 56, 42, 16, 17, 18, 30, 31, 32] {
            test.process_event(&press(KeyCode(key)));
        }
        assert_eq!(test.max_rollover(), 10);
        assert_eq!(test.rollover_rating(), "6KRO");
        assert_eq!(row(&test, "Max Rollover").status, ResultStatus::Ok);
        assert_eq!(row(&test, "Peak Keys").value, "6 keys + 4 modifier(s)");
        assert_eq!(test.peak_summary(), "6 + 4 modifier(s)");
        // Shift with six letters is not a "7KRO"
        let mut test = RolloverTest::new();
        for key in [42u16, 30, 31, 32, 33, 34, 35] {
            test.process_event(&press(KeyCode(key)));
        }
        assert_eq!(test.rollover_rating(), "6KRO");
    }

    #[test]
    fn keys_block_each_other_across_two_rows_and_two_columns() {
        let blocks = |keys: &[u16]| {
            let keys: Vec<KeyCode> = keys.iter().copied().map(KeyCode).collect();
            can_block_each_other(&keys)
        };
        // Q W / A S, U I / J K, and on the numpad 4 5 / 1 2
        assert!(blocks(&[16, 17, 30, 31]));
        assert!(blocks(&[22, 23, 36, 37]));
        assert!(blocks(&[75, 76, 79, 80]));
        // One row, however long; one column; three corners only
        assert!(!blocks(&[30, 31, 32, 33, 36, 37, 38, 39]));
        assert!(!blocks(&[2, 16, 30, 44]));
        assert!(!blocks(&[16, 17, 30]));
        // Keys whose place in the matrix is anyone's guess
        assert!(!blocks(&[57, 28, 103, 105, 106, 108]));
        // The digits and the numpad are not above one another
        assert!(!blocks(&[2, 3, 82, 83]));
    }

    #[test]
    fn the_peak_names_its_keys_and_forgets_none_that_proves_more() {
        // Six keys that can block each other, then eight that cannot: the
        // count is the later one, the proof the earlier one's
        let mut test = RolloverTest::new();
        for key in [32u16, 16, 17, 30, 18, 31] {
            test.process_event(&press(KeyCode(key)));
        }
        let keys = [16u16, 17, 18, 30, 31, 32].map(KeyCode);
        assert_eq!(test.peak_keys(), keys);
        assert!(test.is_proven_good());
        for key in keys {
            test.process_event(&release(key));
        }
        for key in 30..38 {
            test.process_event(&press(KeyCode(key)));
        }
        assert_eq!(test.max_keys(), 8);
        assert!(test.is_proven_good());
        test.reset();
        assert!(test.peak_keys().is_empty() && !test.is_proven_good());
    }

    #[test]
    fn typing_one_key_is_no_1kro_verdict() {
        let mut test = RolloverTest::new();
        test.process_event(&press(KeyCode(30)));
        test.process_event(&release(KeyCode(30)));
        let max = row(&test, "Max Rollover");
        assert_eq!(max.value, "1 so far: hold 6+ keys to test");
        assert_eq!(max.status, ResultStatus::Info);
    }

    #[test]
    fn console_without_modifiers_says_they_were_not_counted() {
        // Windows console: Shift and Ctrl never arrive, so Shift+Ctrl+4
        // letters shows 4 keys; the view must not leave that unexplained
        let mut test = RolloverTest::new();
        test.modifiers_reported = false;
        for key in 30..34 {
            test.process_event(&press(KeyCode(key)));
        }
        let results = test.get_results();
        let note = results
            .iter()
            .find(|r| r.label.contains("Shift/Ctrl/Alt/Win"))
            .expect("modifiers note");
        assert!(note.value.contains("not reported"), "{:?}", note);
        // With modifiers reported there is no such note
        let mut test = RolloverTest::new();
        test.set_input_source(InputSource::Evdev);
        test.process_event(&press(KeyCode(30)));
        assert!(!test
            .get_results()
            .iter()
            .any(|r| r.label.contains("Shift/Ctrl/Alt/Win")));
    }

    #[test]
    fn process_press_increments_count() {
        let mut test = RolloverTest::new();

        test.process_event(&press(KeyCode(30))); // A
        assert_eq!(test.current_count(), 1);

        test.process_event(&press(KeyCode(31))); // S
        assert_eq!(test.current_count(), 2);

        test.process_event(&press(KeyCode(32))); // D
        assert_eq!(test.current_count(), 3);
    }

    #[test]
    fn process_release_decrements_count() {
        let mut test = RolloverTest::new();

        test.process_event(&press(KeyCode(30)));
        test.process_event(&press(KeyCode(31)));
        assert_eq!(test.current_count(), 2);

        test.process_event(&release(KeyCode(30)));
        assert_eq!(test.current_count(), 1);
    }

    #[test]
    fn max_rollover_tracking() {
        let mut test = RolloverTest::new();

        // Press 4 keys
        for i in 30..34 {
            test.process_event(&press(KeyCode(i)));
        }
        assert_eq!(test.max_rollover(), 4);

        // Release 2 keys
        test.process_event(&release(KeyCode(30)));
        test.process_event(&release(KeyCode(31)));
        assert_eq!(test.current_count(), 2);
        assert_eq!(test.max_rollover(), 4); // Max stays at 4
    }

    #[test]
    fn avg_rollover_calculation() {
        let mut test = RolloverTest::new();

        // Press 3 keys one by one: history = [1, 2, 3]
        test.process_event(&press(KeyCode(30)));
        test.process_event(&press(KeyCode(31)));
        test.process_event(&press(KeyCode(32)));

        // Average of [1, 2, 3] = 2.0
        assert!((test.avg_rollover() - 2.0).abs() < 0.01);
    }

    #[test]
    fn ghost_detection_with_expected_keys() {
        let mut test = RolloverTest::new();

        // Set up expected keys (A, S, D)
        test.expected_keys.insert(KeyCode(30));
        test.expected_keys.insert(KeyCode(31));
        test.expected_keys.insert(KeyCode(32));

        // Press expected keys
        test.process_event(&press(KeyCode(30)));
        test.process_event(&press(KeyCode(31)));
        test.process_event(&press(KeyCode(32)));

        // Press an unexpected key (F = 33) - should trigger ghost detection
        test.process_event(&press(KeyCode(33)));

        assert_eq!(test.ghost_detections.len(), 1);
    }

    #[test]
    fn no_ghost_detection_without_expected_keys() {
        let mut test = RolloverTest::new();

        // Press 4 keys without setting expected keys
        for i in 30..34 {
            test.process_event(&press(KeyCode(i)));
        }

        // No ghost detection because expected_keys is empty
        assert!(test.ghost_detections.is_empty());
    }

    #[test]
    fn reset_clears_all() {
        let mut test = RolloverTest::new();

        test.process_event(&press(KeyCode(30)));
        test.process_event(&press(KeyCode(31)));
        test.max_simultaneous = 5;
        test.expected_keys.insert(KeyCode(30));

        test.reset();

        assert_eq!(test.current_count(), 0);
        assert_eq!(test.max_rollover(), 0);
        assert!(test.rollover_history.is_empty());
        assert!(test.ghost_detections.is_empty());
        assert_eq!(test.total_events, 0);
        assert!(test.expected_keys.is_empty());
    }

    #[test]
    fn test_name_and_description() {
        let test = RolloverTest::new();
        assert_eq!(test.name(), "N-Key Rollover Test");
        assert!(!test.description().is_empty());
    }

    #[test]
    fn is_never_complete() {
        let mut test = RolloverTest::new();
        test.process_event(&press(KeyCode(30)));
        assert!(!test.is_complete()); // Continuous test
    }

    #[test]
    fn ghosting_is_not_claimed_clean_when_it_was_not_measured() {
        // A membrane keyboard that ghosts: holding A, S, D makes F appear.
        // The test cannot tell F from a real press, so it must not say
        // "None detected" in green.
        let mut test = RolloverTest::new();
        for key in [30, 31, 32, 33] {
            test.process_event(&press(KeyCode(key)));
        }
        let results = test.get_results();
        let ghost = results
            .iter()
            .find(|r| r.label == "Ghosting")
            .expect("ghosting row");
        assert_eq!(ghost.status, ResultStatus::Info);
        assert!(!ghost.value.contains("None"), "{:?}", ghost);
        // ...but the extra key is visible for the user to judge
        let active = results.iter().find(|r| r.label == "Active Keys").unwrap();
        assert!(active.value.contains('F'), "{:?}", active);
    }

    fn max_rollover_status(test: &RolloverTest) -> ResultStatus {
        test.get_results()
            .into_iter()
            .find(|r| r.label == "Max Rollover")
            .unwrap()
            .status
    }

    #[test]
    fn limited_rollover_is_flagged_with_real_releases() {
        // A 4KRO keyboard: only 4 of the keys the user holds register
        let mut test = RolloverTest::new();
        test.set_input_source(InputSource::Evdev);
        for key in 30..34 {
            test.process_event(&press(KeyCode(key)));
        }
        assert_eq!(max_rollover_status(&test), ResultStatus::Warning);
        // 7 keys of one row prove nothing, but with Q and W they do: the
        // keyboard is fine
        for key in 34..37 {
            test.process_event(&press(KeyCode(key)));
        }
        assert_eq!(max_rollover_status(&test), ResultStatus::Info);
        for key in [16, 17] {
            test.process_event(&press(KeyCode(key)));
        }
        assert_eq!(max_rollover_status(&test), ResultStatus::Ok);
        assert!(!test
            .get_results()
            .iter()
            .any(|r| r.label.contains("Held only")));
    }

    #[test]
    fn low_peak_is_worded_as_a_condition() {
        // 4 keys at once: a 4KRO keyboard, or a user who held only 4 keys on
        // a healthy one. The view must not call it the keyboard's limit.
        let mut test = RolloverTest::new();
        test.set_input_source(InputSource::Evdev);
        for key in 30..34 {
            test.process_event(&press(KeyCode(key)));
        }
        let results = test.get_results();
        let more = results
            .iter()
            .find(|r| r.label.contains("Held more than 4 keys?"))
            .expect("condition for a real limit");
        assert!(more.value.contains("limits rollover"));
        let only = results
            .iter()
            .find(|r| r.label.contains("Held only 4?"))
            .expect("condition for a user who held few keys");
        assert!(only.value.contains("not a fault"), "{:?}", only);
    }

    #[test]
    fn press_only_input_does_not_show_a_rollover_number() {
        // A press-only terminal keeps a tap "down" for up to 750 ms: typing
        // five letters quickly looks like five keys held at once, although
        // the user never held more than one. No count, no grade.
        let mut test = RolloverTest::new();
        test.set_input_source(InputSource::TerminalPressOnly);
        for key in 30..35 {
            test.process_event(&press(KeyCode(key)));
        }
        assert_eq!(test.max_rollover(), 5);
        assert!(!test.rollover_measurable());
        let results = test.get_results();
        let max = results.iter().find(|r| r.label == "Max Rollover").unwrap();
        assert_eq!(max.status, ResultStatus::Info);
        assert_eq!(max.value, "n/a (terminal input)");
        assert!(!results
            .iter()
            .any(|r| r.value.contains("5KRO") || r.value.contains("5 simultaneous")));
        // Taps can be taken for autorepeat: the count says it is approximate
        let total = results.iter().find(|r| r.label == "Total Events").unwrap();
        assert_eq!(total.value, "5 (approximate: no key releases)");
        test.set_input_source(InputSource::TerminalWithRelease);
        let results = test.get_results();
        let total = results.iter().find(|r| r.label == "Total Events").unwrap();
        assert_eq!(total.value, "5");
    }

    #[test]
    fn total_events_counted() {
        let mut test = RolloverTest::new();

        test.process_event(&press(KeyCode(30)));
        test.process_event(&release(KeyCode(30)));
        test.process_event(&press(KeyCode(31)));

        assert_eq!(test.total_events, 3);
    }

    #[test]
    fn press_only_input_shows_no_count_of_held_keys() {
        // The releases are guessed: neither how many keys are down nor which
        // one is an extra can be told
        let mut test = RolloverTest::new();
        for key in [16, 17, 18] {
            test.process_event(&press(KeyCode(key)));
        }
        let value = |test: &RolloverTest, label: &str| {
            let rows = test.get_results();
            let row = rows.into_iter().find(|r| r.label == label);
            row.map(|r| r.value)
        };
        test.set_input_source(InputSource::TerminalPressOnly);
        assert_eq!(
            value(&test, "Currently Pressed").as_deref(),
            Some("n/a (terminal input)")
        );
        assert_eq!(value(&test, "Ghosting"), None);
        // Real releases are counted, wherever they come from
        for source in [InputSource::Evdev, InputSource::TerminalWithRelease] {
            test.set_input_source(source);
            assert_eq!(value(&test, "Currently Pressed").as_deref(), Some("3 keys"));
            assert!(value(&test, "Ghosting").is_some());
        }
    }
}
