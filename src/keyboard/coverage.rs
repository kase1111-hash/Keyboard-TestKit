//! Which keys a keyboard is expected to have
//!
//! Keyboards range from numpads to 108-key boards, and nothing the system
//! reports says which one is connected: USB keyboards claim every key of the
//! HID table. So the keys are grouped into [`KeySection`]s, blocks a keyboard
//! either has or lacks as a whole. With [`FormFactor::Auto`] only the main
//! block is taken for granted; pressing one key of another section shows the
//! keyboard has it, and from then on all of its keys are expected. A section
//! nobody pressed a key of is reported as not tested, never as fine or dead.
//!
//! A [`FormFactor`] chosen in Settings (or `keyboard.size` in config.toml)
//! says exactly what to expect instead, or with [`FormFactor::Pad`] that there
//! is nothing to expect.

use super::keymap;
use super::layout::{layout_rows, KeyboardLayout};
use super::KeyCode;
use serde::{Deserialize, Serialize};

/// A block of keys that a keyboard has or lacks as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeySection {
    /// Letters, digits, punctuation, modifiers, Space and Esc
    Main,
    /// F1-F12
    FunctionRow,
    /// Insert to Page Down, Print Screen, Scroll Lock, Pause
    Navigation,
    /// The four arrow keys
    Arrows,
    /// The numeric keypad
    Numpad,
}

impl KeySection {
    /// Every section, in the order the sweep lists them.
    pub const ALL: [KeySection; 5] = [
        Self::Main,
        Self::FunctionRow,
        Self::Navigation,
        Self::Arrows,
        Self::Numpad,
    ];

    /// Name shown in the UI and in reports.
    pub fn name(self) -> &'static str {
        match self {
            Self::Main => "Main block",
            Self::FunctionRow => "Function row",
            Self::Navigation => "Navigation",
            Self::Arrows => "Arrow keys",
            Self::Numpad => "Numpad",
        }
    }
}

/// The size of a keyboard: which [`KeySection`]s it has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FormFactor {
    /// Worked out from the keys that are pressed
    #[default]
    Auto,
    /// Full size (100%): 104, 105 or 108 keys
    Full,
    /// 96% / 1800: numpad, but few navigation keys
    #[serde(rename = "96")]
    Compact96,
    /// Tenkeyless (80%): no numpad
    Tkl,
    /// 75%: function row and arrows, few navigation keys
    #[serde(rename = "75")]
    Compact75,
    /// 65%: arrows, no function row
    #[serde(rename = "65")]
    Compact65,
    /// 60%: the main block only
    #[serde(rename = "60")]
    Compact60,
    /// 40%: letters, Space and the like, the rest of the main block on a
    /// layer
    #[serde(rename = "40")]
    Compact40,
    /// Laptop: no separate navigation block, maybe a numpad
    Laptop,
    /// A macro pad, a one-handed keypad, half of a split keyboard: no telling
    /// which keys it has, so only those that are pressed are checked
    Pad,
    /// A numeric keypad on its own
    Numpad,
}

impl FormFactor {
    /// Every size, in the order Settings steps through them.
    pub const ALL: [FormFactor; 11] = [
        Self::Auto,
        Self::Full,
        Self::Compact96,
        Self::Tkl,
        Self::Compact75,
        Self::Compact65,
        Self::Compact60,
        Self::Compact40,
        Self::Laptop,
        Self::Pad,
        Self::Numpad,
    ];

    /// Display name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "Auto (from the keys pressed)",
            Self::Full => "Full size (100%)",
            Self::Compact96 => "96% / 1800",
            Self::Tkl => "Tenkeyless (80%)",
            Self::Compact75 => "75%",
            Self::Compact65 => "65%",
            Self::Compact60 => "60%",
            Self::Compact40 => "40%",
            Self::Laptop => "Laptop",
            Self::Pad => "Macro/game pad, split half",
            Self::Numpad => "Numpad only",
        }
    }

    /// The size as written in config.toml and on the command line.
    pub fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Full => "full",
            Self::Compact96 => "96",
            Self::Tkl => "tkl",
            Self::Compact75 => "75",
            Self::Compact65 => "65",
            Self::Compact60 => "60",
            Self::Compact40 => "40",
            Self::Laptop => "laptop",
            Self::Pad => "pad",
            Self::Numpad => "numpad",
        }
    }

    /// The size an id stands for ("100%" and "80%" work too).
    pub fn from_id(id: &str) -> Option<Self> {
        let id = id.trim().trim_end_matches('%').to_ascii_lowercase();
        match id.as_str() {
            "100" => Some(Self::Full),
            "80" => Some(Self::Tkl),
            id => Self::ALL.into_iter().find(|f| f.id() == id),
        }
    }

    /// The next (or previous) size, wrapping around.
    pub fn step(self, forward: bool) -> Self {
        let n = Self::ALL.len();
        let i = Self::ALL.iter().position(|f| *f == self).unwrap_or(0);
        Self::ALL[(i + if forward { 1 } else { n - 1 }) % n]
    }
}

/// What the sweep expects of one section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionPlan {
    pub section: KeySection,
    /// The section's keys
    pub keys: Vec<KeyCode>,
    /// Those of `keys` that a healthy keyboard with this section may simply
    /// not have (or not send), some of them only together with others (see
    /// [`SectionPlan::lacked`])
    pub may_lack: Vec<KeyCode>,
    /// The keyboard is known to have the section. Otherwise it is expected
    /// only once one of its keys has been pressed.
    pub expected: bool,
}

impl SectionPlan {
    /// Those of the `missing` keys that a healthy keyboard may not have.
    ///
    /// A keyboard with a whole navigation block has Print Screen, Scroll Lock
    /// and Pause, only the first of them, or none; it may have another key in
    /// place of Insert, and of Scroll Lock or Pause. Any other gap in the block
    /// is a dead key.
    pub fn lacked(&self, missing: &[KeyCode]) -> Vec<KeyCode> {
        let gone = |keys: &[u16]| keys.iter().all(|k| missing.contains(&KeyCode(*k)));
        let edit_keys_gone = missing.iter().filter(|k| EDIT_KEYS.contains(&k.0)).count();
        // (Where Home need not be there, no key of the block tells anything
        // about another, unless Insert and Scroll Lock or Pause show that the
        // keyboard has the whole block)
        let has = |key: KeyCode| self.keys.contains(&key) && !missing.contains(&key);
        let shown_whole = has(INSERT) && (has(SCROLL_LOCK) || has(PAUSE)) && edit_keys_gone <= 1;
        let whole_block = self.section == KeySection::Navigation
            && (shown_whole || !self.may_lack.contains(&HOME));
        let lacks = |key: KeyCode| {
            !whole_block
                || match key.0 {
                    99 => gone(&SYSTEM_KEYS),
                    // (Smaller keyboards have just one of the two)
                    70 | 119 => {
                        gone(&[70, 119])
                            || !missing.contains(&PRINT_SCREEN)
                            || self.may_lack.contains(&HOME)
                    }
                    _ => key == INSERT && edit_keys_gone == 1,
                }
        };
        let may_lack = |k: &KeyCode| self.may_lack.contains(k) && lacks(*k);
        missing.iter().copied().filter(may_lack).collect()
    }
}

const ESC: KeyCode = KeyCode(1);
const GRAVE: KeyCode = KeyCode(41);
const CAPS_LOCK: KeyCode = KeyCode(58);
const MENU: KeyCode = KeyCode(127);
/// Even laptops without any other key of the navigation block have it.
pub const DELETE: KeyCode = KeyCode(111);
const HOME: KeyCode = KeyCode(102);
const PRINT_SCREEN: KeyCode = KeyCode(99);
/// Not on every full-size keyboard: some have an Fn key there.
pub const INSERT: KeyCode = KeyCode(110);
/// Few keyboards have one of these two, but not the other.
pub const SCROLL_LOCK: KeyCode = KeyCode(70);
pub const PAUSE: KeyCode = KeyCode(119);

const FUNCTION_ROW: [u16; 12] = [59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 87, 88];
/// Insert, Delete, Home, End, Page Up, Page Down
const EDIT_KEYS: [u16; 6] = [110, 111, 102, 107, 104, 109];
/// Print Screen, Scroll Lock, Pause
const SYSTEM_KEYS: [u16; 3] = [99, 70, 119];
const ARROWS: [u16; 4] = [103, 105, 108, 106];
/// NumLock / * - 7 8 9 + 4 5 6 1 2 3 Enter 0 .
const NUMPAD: [u16; 17] = [
    69, 98, 55, 74, 71, 72, 73, 78, 75, 76, 77, 79, 80, 81, 96, 82, 83,
];

fn codes(list: &[u16]) -> Vec<KeyCode> {
    list.iter().copied().map(KeyCode).collect()
}

/// The keys of the main block a keyboard may lack whatever its size.
///
/// The Windows key is also switched off by the game-mode lock of many gaming
/// keyboards; Caps Lock is missing on Chromebooks and Unix-style layouts; the
/// right-hand Windows, Menu and Ctrl keys are missing on many compact and
/// laptop keyboards.
const MAIN_MAY_LACK: [KeyCode; 5] = [
    CAPS_LOCK,
    keymap::KEY_LSUPER,
    keymap::KEY_RSUPER,
    MENU,
    keymap::KEY_RCTRL,
];

/// Whether a keyboard may lack a main block key without a fault, whatever its
/// size and layout.
pub fn may_be_absent(key: KeyCode) -> bool {
    MAIN_MAY_LACK.contains(&key)
        || KeyboardLayout::ALL
            .iter()
            .any(|l| l.extra_keys().contains(&key))
}

/// Whether `key` is a letter on a US keyboard.
pub fn is_letter(key: KeyCode) -> bool {
    matches!(key.0, 16..=25 | 30..=38 | 44..=50)
}

/// Whether every keyboard with letters has `key`, down to a 40% one, which
/// leaves out the number row, punctuation, Caps Lock and the right-hand
/// modifiers or has them on a layer: the letters, Esc, Tab, Enter, Backspace,
/// Space, left Ctrl, left Shift and left Alt.
pub fn on_every_size(key: KeyCode) -> bool {
    is_letter(key) || matches!(key.0, 1 | 14 | 15 | 28 | 29 | 42 | 56 | 57)
}

/// The size of a keyboard below 60% that would do without so many of the
/// `missing` keys, and which of them it would do without.
///
/// Hardly a fault takes out every key of one hand, every digit or most of the
/// punctuation and nothing else. On half a keyboard, a one-handed keypad or a
/// 40% keyboard they are missing by design. Keys that such a keyboard has, or
/// some digits but not others, tell nothing about the size.
pub fn smaller_size(missing: &[KeyCode]) -> Option<(FormFactor, Vec<KeyCode>)> {
    // Without the columns in the middle, which either half may have
    const LEFT_HAND: [u16; 11] = [16, 17, 18, 19, 30, 31, 32, 33, 44, 45, 46];
    const RIGHT_HAND: [u16; 8] = [22, 23, 24, 25, 36, 37, 38, 50];
    const DIGITS: [u16; 10] = [2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
    /// More keys than a few faults explain
    const MANY: usize = 5;
    let gone = |keys: &[u16]| keys.iter().all(|k| missing.contains(&KeyCode(*k)));
    if gone(&LEFT_HAND) || gone(&RIGHT_HAND) {
        return Some((FormFactor::Pad, missing.to_vec()));
    }
    let no_digits = gone(&DIGITS);
    let (basic, mut others): (Vec<KeyCode>, Vec<KeyCode>) = missing
        .iter()
        .filter(|k| section_of(**k) == KeySection::Main)
        .partition(|k| on_every_size(**k));
    if no_digits && basic.len() > MANY && !basic.iter().any(|k| is_letter(*k)) {
        // Letters and little else: 30%
        return Some((FormFactor::Pad, missing.to_vec()));
    }
    if !no_digits {
        others.retain(|k| !DIGITS.contains(&k.0));
        if others.len() <= MANY || basic.len() > MANY {
            return None;
        }
    }
    Some((FormFactor::Compact40, others))
}

/// Whether `key` is one that a function row sends in place of F1-F12 when its
/// media functions come first: brightness, tracks, a vendor's key. Volume
/// keys do not show that, as many keyboards have them, or a knob, besides
/// the function row; nor do power, Fn and macro keys.
pub fn replaces_function_key(key: KeyCode) -> bool {
    keymap::is_oem_key(key)
        && !matches!(key.0, 113..=116 | 142 | 143 | 183..=189 | 193 | 464 | 656..)
}

/// The keys to check on a keyboard of `size` with `layout`, by section: none
/// for a [`FormFactor::Pad`], where any key may be missing.
///
/// `layout_known` is whether the user chose the layout. A guess from the
/// system's settings does not prove the keyboard has the keys only that
/// layout has, so they may be missing without a fault.
pub fn key_plan(layout: KeyboardLayout, layout_known: bool, size: FormFactor) -> Vec<SectionPlan> {
    use FormFactor as F;
    if size == F::Pad {
        return Vec::new();
    }
    let mut main_keys = vec![ESC];
    main_keys.extend(
        layout_rows(layout)
            .iter()
            .flat_map(|row| row.iter().map(|k| KeyCode(k.code))),
    );
    let mut main_lacks = MAIN_MAY_LACK.to_vec();
    main_lacks.extend(layout.often_missing_keys());
    if !layout_known {
        main_lacks.extend(layout.extra_keys());
    }
    if matches!(size, F::Compact65 | F::Compact60) {
        // Esc sits where the grave key is, which is on the Fn layer
        main_lacks.push(GRAVE);
    }
    if size == F::Compact40 {
        main_lacks.extend(main_keys.iter().filter(|k| !on_every_size(**k)));
    }

    let navigation: Vec<KeyCode> = codes(&EDIT_KEYS)
        .into_iter()
        .chain(codes(&SYSTEM_KEYS))
        .collect();
    let all_but_delete = || {
        navigation
            .iter()
            .copied()
            .filter(|k| *k != DELETE)
            .collect()
    };
    let numpad: Vec<KeyCode> = codes(&NUMPAD)
        .into_iter()
        .chain(layout.numpad_extra_keys())
        .collect();

    let plan = |section, keys: Vec<KeyCode>, mut may_lack: Vec<KeyCode>, expected| {
        may_lack.retain(|k| keys.contains(k));
        SectionPlan {
            section,
            keys,
            may_lack,
            expected,
        }
    };
    let mut sections = Vec::new();
    if size != F::Numpad {
        sections.push(plan(KeySection::Main, main_keys, main_lacks, true));
    }
    if !matches!(size, F::Compact65 | F::Compact60 | F::Compact40 | F::Numpad) {
        let expected = size != F::Auto;
        sections.push(plan(
            KeySection::FunctionRow,
            codes(&FUNCTION_ROW),
            Vec::new(),
            expected,
        ));
    }
    match size {
        // (see `SectionPlan::lacked`)
        F::Full | F::Tkl => {
            let mut lacks = codes(&SYSTEM_KEYS);
            lacks.push(INSERT);
            sections.push(plan(KeySection::Navigation, navigation, lacks, true));
        }
        F::Compact96 | F::Compact75 | F::Compact65 => {
            let lacks = all_but_delete();
            sections.push(plan(KeySection::Navigation, navigation, lacks, true));
        }
        F::Auto | F::Laptop => {
            let lacks = navigation.clone();
            sections.push(plan(KeySection::Navigation, navigation, lacks, false));
        }
        F::Compact60 | F::Compact40 | F::Numpad | F::Pad => {}
    }
    if !matches!(size, F::Compact60 | F::Numpad) {
        // Some 40% keyboards have arrow keys, others a layer with them
        sections.push(plan(
            KeySection::Arrows,
            codes(&ARROWS),
            Vec::new(),
            !matches!(size, F::Auto | F::Compact40),
        ));
    }
    if matches!(
        size,
        F::Auto | F::Full | F::Compact96 | F::Laptop | F::Numpad
    ) {
        let expected = matches!(size, F::Full | F::Compact96 | F::Numpad);
        // A pad of its own may have no NumLock key
        let mut lacks = layout.numpad_extra_keys();
        if size == F::Numpad {
            lacks.push(keymap::KEY_NUMLOCK);
        }
        sections.push(plan(KeySection::Numpad, numpad, lacks, expected));
    }
    sections
}

/// Where a key is on the keyboard, for listing keys in reading order: by
/// section, then row by row. Keys of no section come last, by code.
pub fn reading_order(key: KeyCode) -> (usize, u16) {
    let all = [
        &FUNCTION_ROW[..],
        &EDIT_KEYS,
        &SYSTEM_KEYS,
        &ARROWS,
        &NUMPAD,
    ];
    let main = [1, 41]
        .into_iter()
        .chain(2..=13) // number row
        .chain([124, 14, 15])
        .chain(16..=27) // Q row
        .chain([58])
        .chain(30..=40) // home row
        .chain([43, 28, 42, 86])
        .chain(44..=53) // bottom row
        .chain([
            89, 54, 29, 125, 56, 94, 123, 57, 92, 93, 122, 100, 126, 127, 97,
        ]);
    match main
        .chain(all.iter().flat_map(|s| s.iter().copied()))
        .position(|c| c == key.0)
    {
        Some(i) => (i, key.0),
        None => (usize::MAX, key.0),
    }
}

/// The section of a key, for keys that belong to one on any keyboard.
pub fn section_of(key: KeyCode) -> KeySection {
    match key.0 {
        c if FUNCTION_ROW.contains(&c) => KeySection::FunctionRow,
        c if EDIT_KEYS.contains(&c) || SYSTEM_KEYS.contains(&c) => KeySection::Navigation,
        c if ARROWS.contains(&c) => KeySection::Arrows,
        c if NUMPAD.contains(&c) || matches!(c, 95 | 117 | 118 | 121 | 179 | 180) => {
            KeySection::Numpad
        }
        _ => KeySection::Main,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_size_has_an_id_of_its_own() {
        for size in FormFactor::ALL {
            assert_eq!(FormFactor::from_id(size.id()), Some(size));
            assert_eq!(size.step(true).step(false), size);
            // It fits the settings of an 80-column terminal
            assert!(size.name().len() <= FormFactor::Auto.name().len());
        }
        assert_eq!(FormFactor::from_id("40%"), Some(FormFactor::Compact40));
        assert_eq!(FormFactor::from_id("PAD"), Some(FormFactor::Pad));
    }

    #[test]
    fn a_forty_percent_keyboard_must_have_letters_and_little_else() {
        for layout in KeyboardLayout::ALL {
            let plan = key_plan(layout, true, FormFactor::Compact40);
            let main = &plan[0];
            let needed = main.keys.iter().filter(|k| !main.may_lack.contains(k));
            assert_eq!(needed.count(), 26 + 8, "{layout:?}");
            // Its arrow keys are checked once one was pressed
            assert_eq!(plan.len(), 2);
            assert!(!plan[1].expected);
            assert_eq!(key_plan(layout, true, FormFactor::Pad), []);
        }
    }

    #[test]
    fn a_gap_in_the_navigation_block_is_told_from_a_smaller_block() {
        let lacked = |size, missing: &[u16]| {
            let plan = key_plan(KeyboardLayout::Ansi, true, size);
            let block = plan.iter().find(|s| s.section == KeySection::Navigation);
            let lacked = block.unwrap().lacked(&codes(missing));
            lacked.iter().map(|k| k.0).collect::<Vec<u16>>()
        };
        for size in [FormFactor::Full, FormFactor::Tkl] {
            assert_eq!(lacked(size, &[99, 70, 119]), [99, 70, 119]);
            assert_eq!(lacked(size, &[70, 119]), [70, 119]);
            assert_eq!(lacked(size, &[110, 99, 70, 119]), [110, 99, 70, 119]);
            assert_eq!(lacked(size, &[99]), [0; 0]);
            assert_eq!(lacked(size, &[99, 119]), [0; 0]);
            assert_eq!(lacked(size, &[119]), [119]);
            assert_eq!(lacked(size, &[70]), [70]);
            assert_eq!(lacked(size, &[110, 102]), [0; 0]);
            assert_eq!(lacked(size, &[104]), [0; 0]);
        }
        // Smaller ones have some of the keys, in no set way
        assert_eq!(
            lacked(FormFactor::Compact75, &[110, 102, 99]),
            [110, 102, 99]
        );
        assert_eq!(lacked(FormFactor::Compact75, &[111]), [0; 0]);
        assert_eq!(lacked(FormFactor::Auto, &[110, 111, 99]), [110, 111, 99]);
        // ... but one with Insert and Pause has all of them
        assert_eq!(lacked(FormFactor::Auto, &[111]), [0; 0]);
        assert_eq!(lacked(FormFactor::Auto, &[110]), [110]);
        assert_eq!(lacked(FormFactor::Auto, &[119]), [119]);
        assert_eq!(lacked(FormFactor::Auto, &[102, 107]), [102, 107]);
        // Without Scroll Lock, a dead Print Screen does not make that dead
        assert_eq!(lacked(FormFactor::Compact75, &[99, 70]), [70]);
        assert_eq!(lacked(FormFactor::Auto, &[99, 70]), [70]);
    }

    #[test]
    fn a_smaller_keyboard_is_told_by_what_is_missing() {
        let main: Vec<KeyCode> = key_plan(KeyboardLayout::Ansi, true, FormFactor::Compact60)[0]
            .keys
            .clone();
        let size = |has: &dyn Fn(u16) -> bool| {
            let missing: Vec<KeyCode> = main.iter().copied().filter(|k| !has(k.0)).collect();
            smaller_size(&missing).map(|(size, _)| size)
        };
        let digit = |k: u16| (2..=11).contains(&k);
        assert_eq!(size(&|_| true), None);
        assert_eq!(size(&|k| !digit(k) || k == 5), None);
        assert_eq!(size(&|k| !digit(k)), Some(FormFactor::Compact40));
        // With digits, but no - = [ ] \ and right-hand modifiers: 50%
        let fifty = |k| !matches!(k, 12 | 13 | 26 | 27 | 43 | 54 | 100);
        assert_eq!(size(&fifty), Some(FormFactor::Compact40));
        assert_eq!(size(&|k| fifty(k) || k > 40), None);
        // Six keys of the numpad say nothing about the main block
        assert_eq!(smaller_size(&codes(&NUMPAD[..6])), None);
        assert_eq!(
            size(&|k| on_every_size(KeyCode(k))),
            Some(FormFactor::Compact40)
        );
        assert_eq!(size(&|k| is_letter(KeyCode(k))), Some(FormFactor::Pad));
        // A row of letters is dead, not missing
        assert_eq!(size(&|k| !(16..=25).contains(&k)), None);
        let left = |k| matches!(k, 1..=6 | 15..=20 | 30..=34 | 42 | 44..=48 | 57);
        assert_eq!(size(&left), Some(FormFactor::Pad));
        assert_eq!(size(&|k| !left(k) || k == 57), Some(FormFactor::Pad));
    }
}
