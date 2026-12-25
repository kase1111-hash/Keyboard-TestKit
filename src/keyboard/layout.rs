//! Physical keyboard layouts
//!
//! Which keys a layout (ANSI, ISO, JIS, ABNT2, KS) has and where they are,
//! for the keyboard drawing and the sweep. What the keys type is up to the
//! language, see [`super::legends`].

use super::detect::SystemKeyboard;
use super::KeyCode;
use serde::{Deserialize, Serialize};

/// Physical keyboard layout variant
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyboardLayout {
    /// US ANSI layout (default) - standard US keyboard
    #[default]
    Ansi,
    /// ISO layout (UK, DE, FR, etc.) - L-shaped Enter, extra key left of Z
    Iso,
    /// JIS layout (Japanese) - shorter space, extra keys on bottom row
    Jis,
    /// ABNT2 layout (Brazilian) - ISO plus a key left of right Shift and a
    /// thousands separator on the numpad
    Abnt2,
    /// KS layout (Korean 106-key) - ANSI plus Hangul and Hanja keys
    Ks,
}

impl KeyboardLayout {
    /// Every layout, in the order Settings steps through them.
    pub const ALL: [KeyboardLayout; 5] = [Self::Ansi, Self::Iso, Self::Jis, Self::Abnt2, Self::Ks];

    /// The layout most keyboards have that are sold for the configured
    /// language (see [`super::detect`]).
    pub fn detect() -> Self {
        SystemKeyboard::detect().layout
    }

    /// Display name for the layout
    pub fn name(&self) -> &'static str {
        match self {
            Self::Ansi => "ANSI (US)",
            Self::Iso => "ISO (EU)",
            Self::Jis => "JIS (JP)",
            Self::Abnt2 => "ABNT2 (BR)",
            Self::Ks => "KS (KR)",
        }
    }

    /// Whether the layout has an extra key between left shift and Z (scancode 86)
    pub fn has_iso_key(&self) -> bool {
        matches!(self, Self::Iso | Self::Abnt2)
    }

    /// Whether the layout has extra keys on the bottom row (Henkan, Muhenkan, etc.)
    pub fn has_jis_keys(&self) -> bool {
        matches!(self, Self::Jis)
    }

    /// Keys of the main block that only this layout has: pressing one shows
    /// the keyboard has the layout, whatever the system is set to.
    pub fn extra_keys(&self) -> Vec<KeyCode> {
        let codes: &[u16] = match self {
            Self::Ansi => &[],
            Self::Iso => &[86],
            Self::Jis => &[124, 89, 94, 92, 93],
            Self::Abnt2 => &[86, 89],
            Self::Ks => &[123, 122],
        };
        codes.iter().copied().map(KeyCode).collect()
    }

    /// The layout a pressed key shows the keyboard to have, if it cannot be
    /// this one: a key only another layout has settles what the system's
    /// settings leave open.
    pub fn shown_by(self, key: KeyCode) -> Option<Self> {
        match (key.0, self) {
            (86, Self::Ansi | Self::Ks) => Some(Self::Iso),
            // Yen, Henkan, Katakana/Hiragana, Muhenkan
            (124 | 92..=94, l) if l != Self::Jis => Some(Self::Jis),
            // Next to right Shift on JIS too, which has no key 86
            (89, Self::Iso) => Some(Self::Abnt2),
            // Hangul and Hanja; Japanese Apple keyboards send them as well
            (122 | 123, Self::Ansi) => Some(Self::Ks),
            _ => None,
        }
    }

    /// Keys of the layout that many keyboards sold with it leave out: Korean
    /// boards send either Right Alt and Right Ctrl or the Hangul and Hanja
    /// codes.
    pub fn often_missing_keys(&self) -> Vec<KeyCode> {
        match self {
            Self::Ks => vec![KeyCode(122), KeyCode(123), KeyCode(100), KeyCode(97)],
            _ => Vec::new(),
        }
    }

    /// Numpad keys that only this layout has.
    pub fn numpad_extra_keys(&self) -> Vec<KeyCode> {
        match self {
            Self::Abnt2 => vec![KeyCode(121)],
            _ => Vec::new(),
        }
    }
}

/// The layout setting: a fixed layout, or the one detected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutChoice {
    /// Guess it from the system's keyboard settings and the keys pressed
    #[default]
    Auto,
    Ansi,
    Iso,
    Jis,
    Abnt2,
    Ks,
}

impl LayoutChoice {
    /// Every choice, in the order Settings steps through them.
    pub const ALL: [LayoutChoice; 6] = [
        Self::Auto,
        Self::Ansi,
        Self::Iso,
        Self::Jis,
        Self::Abnt2,
        Self::Ks,
    ];

    /// The layout chosen, if one was.
    pub fn layout(self) -> Option<KeyboardLayout> {
        match self {
            Self::Auto => None,
            Self::Ansi => Some(KeyboardLayout::Ansi),
            Self::Iso => Some(KeyboardLayout::Iso),
            Self::Jis => Some(KeyboardLayout::Jis),
            Self::Abnt2 => Some(KeyboardLayout::Abnt2),
            Self::Ks => Some(KeyboardLayout::Ks),
        }
    }

    /// The choice as written in config.toml and on the command line.
    pub fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ansi => "ansi",
            Self::Iso => "iso",
            Self::Jis => "jis",
            Self::Abnt2 => "abnt2",
            Self::Ks => "ks",
        }
    }

    /// The choice an id stands for.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|c| c.id().eq_ignore_ascii_case(id.trim()))
    }

    /// The next (or previous) choice, wrapping around.
    pub fn step(self, forward: bool) -> Self {
        let n = Self::ALL.len();
        let i = Self::ALL.iter().position(|c| *c == self).unwrap_or(0);
        Self::ALL[(i + if forward { 1 } else { n - 1 }) % n]
    }
}

/// Key definition for rendering in the keyboard visual
pub struct VisualKey {
    /// Label to display
    pub label: &'static str,
    /// Evdev scancode
    pub code: u16,
    /// Width in half keys (2 = a letter key)
    pub width: u16,
}

/// A key as wide as a letter.
const fn key(label: &'static str, code: u16) -> VisualKey {
    wide(label, code, 2)
}

/// A key `width` half keys wide.
const fn wide(label: &'static str, code: u16, width: u16) -> VisualKey {
    VisualKey { label, code, width }
}

/// The main block of a layout, without the function row.
///
/// Returns 5 rows (number row, QWERTY, home, shift, bottom), labelled as on
/// a US keyboard except for the keys only the layout has.
#[rustfmt::skip]
pub fn layout_rows(layout: KeyboardLayout) -> [Vec<VisualKey>; 5] {
    use KeyboardLayout as L;
    let digits = [
        key("1", 2), key("2", 3), key("3", 4), key("4", 5), key("5", 6), key("6", 7),
        key("7", 8), key("8", 9), key("9", 10), key("0", 11), key("-", 12), key("=", 13),
    ];
    let top = [
        key("Q", 16), key("W", 17), key("E", 18), key("R", 19), key("T", 20), key("Y", 21),
        key("U", 22), key("I", 23), key("O", 24), key("P", 25), key("[", 26), key("]", 27),
    ];
    let home = [
        key("A", 30), key("S", 31), key("D", 32), key("F", 33), key("G", 34), key("H", 35),
        key("J", 36), key("K", 37), key("L", 38), key(";", 39), key("'", 40),
    ];
    let bottom = [
        key("Z", 44), key("X", 45), key("C", 46), key("V", 47), key("B", 48), key("N", 49),
        key("M", 50), key(",", 51), key(".", 52), key("/", 53),
    ];

    // Number row: JIS has the Yen key before a narrow Backspace
    let mut row0 = vec![key("`", 41)];
    row0.extend(digits);
    if layout == L::Jis {
        row0.push(key("\u{a5}", 124)); // ¥
        row0.push(key("\u{2190}", 14)); // ←
    } else {
        row0.push(wide("\u{2190}", 14, 4));
    }

    // QWERTY row: the ANSI backslash is on it; elsewhere key 43 is next to
    // Enter on the home row
    let backslash_on_top_row = matches!(layout, L::Ansi | L::Ks);
    let mut row1 = vec![wide("\u{21E5}", 15, 3)]; // ⇥
    row1.extend(top);
    if backslash_on_top_row {
        row1.push(wide("\\", 43, 3));
    }

    // Home row
    let mut row2 = vec![wide("\u{21EA}", 58, 3)]; // ⇪
    row2.extend(home);
    if backslash_on_top_row {
        row2.push(wide("\u{21B5}", 28, 5)); // ↵
    } else {
        row2.push(key(if layout == L::Iso { "\\" } else { "]" }, 43));
        row2.push(wide("\u{21B5}", 28, 3));
    }

    // Shift row: ISO and ABNT2 have a key between Shift and Z, JIS and
    // ABNT2 one more before right Shift
    let mut row3 = Vec::new();
    if layout.has_iso_key() {
        row3.push(key("\u{21E7}", 42)); // ⇧
        row3.push(key("<>", 86));
    } else {
        row3.push(wide("\u{21E7}", 42, 4));
    }
    row3.extend(bottom);
    if matches!(layout, L::Jis | L::Abnt2) {
        row3.push(key(if layout == L::Jis { "_" } else { "/" }, 89));
        row3.push(wide("\u{21E7}", 54, 3));
    } else {
        row3.push(wide("\u{21E7}", 54, 5));
    }

    // Bottom row
    let mut row4 = vec![
        key("Ctl", 29),
        key("\u{25C6}", 125), // ◆
        key("Alt", 56),
    ];
    match layout {
        L::Jis => {
            row4.push(key("\u{7121}", 94)); // 無 (Muhenkan)
            row4.push(wide("\u{2500}\u{2500}", 57, 7));
            row4.push(key("\u{5909}", 92)); // 変 (Henkan)
            row4.push(key("\u{30AB}", 93)); // カ (Katakana/Hiragana)
        }
        L::Ks => {
            row4.push(key("\u{6F22}", 123)); // 漢 (Hanja)
            row4.push(wide("\u{2500}\u{2500}", 57, 9));
            row4.push(key("\u{D55C}", 122)); // 한 (Hangul)
        }
        _ => row4.push(wide("\u{2500}\u{2500}\u{2500}\u{2500}", 57, 13)),
    }
    row4.extend([
        key("Alt", 100),
        key("\u{25C6}", 126),
        key("\u{2630}", 127), // ☰ (Menu)
        key("Ctl", 97),
    ]);

    [row0, row1, row2, row3, row4]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_ansi() {
        assert_eq!(KeyboardLayout::default(), KeyboardLayout::Ansi);
    }

    #[test]
    fn pressed_keys_correct_the_layout() {
        use KeyboardLayout as L;
        let after = |mut layout: L, keys: &[u16]| {
            for k in keys {
                layout = layout.shown_by(KeyCode(*k)).unwrap_or(layout);
            }
            layout
        };
        assert_eq!(after(L::Ansi, &[30, 43, 44]), L::Ansi);
        assert_eq!(after(L::Ansi, &[86]), L::Iso);
        assert_eq!(after(L::Ansi, &[86, 89]), L::Abnt2);
        assert_eq!(after(L::Ansi, &[89, 124]), L::Jis);
        assert_eq!(after(L::Iso, &[92]), L::Jis);
        assert_eq!(after(L::Jis, &[89, 124, 122]), L::Jis);
        assert_eq!(after(L::Ansi, &[122]), L::Ks);
        // Every key of a layout leaves it as it is
        for layout in L::ALL {
            for row in layout_rows(layout) {
                for k in row {
                    assert_eq!(
                        layout.shown_by(KeyCode(k.code)),
                        None,
                        "{layout:?} {}",
                        k.code
                    );
                }
            }
        }
    }

    #[test]
    fn layout_names() {
        assert_eq!(KeyboardLayout::Ansi.name(), "ANSI (US)");
        assert_eq!(KeyboardLayout::Iso.name(), "ISO (EU)");
        assert_eq!(KeyboardLayout::Jis.name(), "JIS (JP)");
    }

    #[test]
    fn iso_has_extra_key() {
        assert!(!KeyboardLayout::Ansi.has_iso_key());
        assert!(KeyboardLayout::Iso.has_iso_key());
        assert!(!KeyboardLayout::Jis.has_iso_key());
    }

    #[test]
    fn jis_has_extra_keys() {
        assert!(!KeyboardLayout::Ansi.has_jis_keys());
        assert!(!KeyboardLayout::Iso.has_jis_keys());
        assert!(KeyboardLayout::Jis.has_jis_keys());
    }

    #[test]
    fn ansi_layout_rows_have_5_rows() {
        let rows = layout_rows(KeyboardLayout::Ansi);
        assert_eq!(rows.len(), 5);
    }

    #[test]
    fn iso_shift_row_has_extra_key() {
        let rows = layout_rows(KeyboardLayout::Iso);
        // Row 3 (shift) should have the extra ISO key (scancode 86)
        let has_iso_key = rows[3].iter().any(|k| k.code == 86);
        assert!(has_iso_key);
    }

    #[test]
    fn jis_bottom_row_has_henkan() {
        let rows = layout_rows(KeyboardLayout::Jis);
        // Row 4 (bottom) should have Henkan (scancode 92)
        let has_henkan = rows[4].iter().any(|k| k.code == 92);
        assert!(has_henkan);
    }

    #[test]
    fn ansi_no_iso_key() {
        let rows = layout_rows(KeyboardLayout::Ansi);
        let has_iso_key = rows[3].iter().any(|k| k.code == 86);
        assert!(!has_iso_key);
    }
}
