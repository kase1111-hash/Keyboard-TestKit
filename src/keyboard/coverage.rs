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
//! says exactly what to expect instead.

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
    /// 60% and smaller: the main block only
    #[serde(rename = "60")]
    Compact60,
    /// Laptop: no separate navigation block, maybe a numpad
    Laptop,
    /// A numeric keypad on its own
    Numpad,
}

impl FormFactor {
    /// Every size, in the order Settings steps through them.
    pub const ALL: [FormFactor; 9] = [
        Self::Auto,
        Self::Full,
        Self::Compact96,
        Self::Tkl,
        Self::Compact75,
        Self::Compact65,
        Self::Compact60,
        Self::Laptop,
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
            Self::Compact60 => "60% or smaller",
            Self::Laptop => "Laptop",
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
            Self::Laptop => "laptop",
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
    /// not have (or not send)
    pub may_lack: Vec<KeyCode>,
    /// The keyboard is known to have the section. Otherwise it is expected
    /// only once one of its keys has been pressed.
    pub expected: bool,
}

const ESC: KeyCode = KeyCode(1);
const GRAVE: KeyCode = KeyCode(41);
const CAPS_LOCK: KeyCode = KeyCode(58);
const MENU: KeyCode = KeyCode(127);
const DELETE: KeyCode = KeyCode(111);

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

/// The keys to check on a keyboard of `size` with `layout`, by section.
///
/// `layout_known` is whether the user chose the layout. A guess from the
/// system's settings does not prove the keyboard has the keys only that
/// layout has, so they may be missing without a fault.
pub fn key_plan(layout: KeyboardLayout, layout_known: bool, size: FormFactor) -> Vec<SectionPlan> {
    use FormFactor as F;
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
    if !matches!(size, F::Compact65 | F::Compact60 | F::Numpad) {
        let expected = size != F::Auto;
        sections.push(plan(
            KeySection::FunctionRow,
            codes(&FUNCTION_ROW),
            Vec::new(),
            expected,
        ));
    }
    match size {
        F::Full => sections.push(plan(KeySection::Navigation, navigation, Vec::new(), true)),
        // Some leave out Scroll Lock and Pause
        F::Tkl => sections.push(plan(
            KeySection::Navigation,
            navigation,
            codes(&SYSTEM_KEYS),
            true,
        )),
        F::Compact96 | F::Compact75 | F::Compact65 => {
            let lacks = all_but_delete();
            sections.push(plan(KeySection::Navigation, navigation, lacks, true));
        }
        F::Auto | F::Laptop => {
            let lacks = navigation.clone();
            sections.push(plan(KeySection::Navigation, navigation, lacks, false));
        }
        F::Compact60 | F::Numpad => {}
    }
    if !matches!(size, F::Compact60 | F::Numpad) {
        sections.push(plan(
            KeySection::Arrows,
            codes(&ARROWS),
            Vec::new(),
            size != F::Auto,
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
