//! Key code definitions and keyboard layout mapping
//!
//! This module provides key code definitions using Linux evdev scancodes,
//! as well as key metadata like display names and labels.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::LazyLock;

/// Represents a physical key code (Linux evdev scancode)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyCode(pub u16);

// ============================================================================
// Modifier Key Constants
// ============================================================================

/// Left Control key (evdev scancode 29)
pub const KEY_LCTRL: KeyCode = KeyCode(29);
/// Right Control key (evdev scancode 97)
pub const KEY_RCTRL: KeyCode = KeyCode(97);
/// Left Shift key (evdev scancode 42)
pub const KEY_LSHIFT: KeyCode = KeyCode(42);
/// Right Shift key (evdev scancode 54)
pub const KEY_RSHIFT: KeyCode = KeyCode(54);
/// Left Alt key (evdev scancode 56)
pub const KEY_LALT: KeyCode = KeyCode(56);
/// Right Alt key (evdev scancode 100)
pub const KEY_RALT: KeyCode = KeyCode(100);
/// Left Super/Windows/Meta key (evdev scancode 125)
pub const KEY_LSUPER: KeyCode = KeyCode(125);
/// Right Super/Windows/Meta key (evdev scancode 126)
pub const KEY_RSUPER: KeyCode = KeyCode(126);

/// All modifier key codes for easy iteration
pub const MODIFIER_KEYS: &[KeyCode] = &[
    KEY_LCTRL, KEY_RCTRL, KEY_LSHIFT, KEY_RSHIFT, KEY_LALT, KEY_RALT, KEY_LSUPER, KEY_RSUPER,
];

/// Returns true if the given key code is a modifier key
pub fn is_modifier(key: KeyCode) -> bool {
    MODIFIER_KEYS.contains(&key)
}

// ============================================================================
// OEM / Vendor-Specific Key Constants
// ============================================================================
// These scancodes are commonly used by laptop/keyboard manufacturers for
// special function keys that are typically handled by OEM software.

/// Fn key - commonly used scancode (vendor-specific, may vary)
/// Note: The Fn key often doesn't generate a scancode at the OS level
/// as it's typically handled in keyboard firmware. These are fallback codes.
pub const KEY_FN: KeyCode = KeyCode(464); // KEY_FN in Linux input.h

/// Fn + Esc combination key (some keyboards)
pub const KEY_FN_ESC: KeyCode = KeyCode(465);

/// Fn + F1-F12 for secondary functions (brightness, volume, etc.)
pub const KEY_FN_F1: KeyCode = KeyCode(466);
pub const KEY_FN_F2: KeyCode = KeyCode(467);
pub const KEY_FN_F3: KeyCode = KeyCode(468);
pub const KEY_FN_F4: KeyCode = KeyCode(469);
pub const KEY_FN_F5: KeyCode = KeyCode(470);
pub const KEY_FN_F6: KeyCode = KeyCode(471);
pub const KEY_FN_F7: KeyCode = KeyCode(472);
pub const KEY_FN_F8: KeyCode = KeyCode(473);
pub const KEY_FN_F9: KeyCode = KeyCode(474);
pub const KEY_FN_F10: KeyCode = KeyCode(475);
pub const KEY_FN_F11: KeyCode = KeyCode(476);
pub const KEY_FN_F12: KeyCode = KeyCode(477);

// Media / Multimedia Keys (common OEM keys)
/// Mute key (evdev scancode 113)
pub const KEY_MUTE: KeyCode = KeyCode(113);
/// Volume Down (evdev scancode 114)
pub const KEY_VOLUMEDOWN: KeyCode = KeyCode(114);
/// Volume Up (evdev scancode 115)
pub const KEY_VOLUMEUP: KeyCode = KeyCode(115);
/// Play/Pause media key (evdev scancode 164)
pub const KEY_PLAYPAUSE: KeyCode = KeyCode(164);
/// Stop media key (evdev scancode 166)
pub const KEY_STOPCD: KeyCode = KeyCode(166);
/// Previous track (evdev scancode 165)
pub const KEY_PREVIOUSSONG: KeyCode = KeyCode(165);
/// Next track (evdev scancode 163)
pub const KEY_NEXTSONG: KeyCode = KeyCode(163);

// Display / Brightness Keys
/// Brightness Down (evdev scancode 224)
pub const KEY_BRIGHTNESSDOWN: KeyCode = KeyCode(224);
/// Brightness Up (evdev scancode 225)
pub const KEY_BRIGHTNESSUP: KeyCode = KeyCode(225);
/// Display toggle / switch displays (evdev scancode 227)
pub const KEY_SWITCHVIDEOMODE: KeyCode = KeyCode(227);

// Laptop-specific Keys
/// Keyboard backlight toggle (evdev scancode 228)
pub const KEY_KBDILLUMTOGGLE: KeyCode = KeyCode(228);
/// Keyboard backlight down (evdev scancode 229)
pub const KEY_KBDILLUMDOWN: KeyCode = KeyCode(229);
/// Keyboard backlight up (evdev scancode 230)
pub const KEY_KBDILLUMUP: KeyCode = KeyCode(230);
/// WiFi toggle (evdev scancode 238)
pub const KEY_WLAN: KeyCode = KeyCode(238);
/// Bluetooth toggle (evdev scancode 237)
pub const KEY_BLUETOOTH: KeyCode = KeyCode(237);
/// Touchpad toggle (evdev scancode 530)
pub const KEY_TOUCHPAD_TOGGLE: KeyCode = KeyCode(530);
/// Camera toggle (evdev scancode 212)
pub const KEY_CAMERA: KeyCode = KeyCode(212);
/// Sleep key (evdev scancode 142)
pub const KEY_SLEEP: KeyCode = KeyCode(142);
/// Power key (evdev scancode 116)
pub const KEY_POWER: KeyCode = KeyCode(116);

// Print Screen / Screenshot related
/// Print Screen (evdev scancode 99, which the kernel calls KEY_SYSRQ; its
/// KEY_PRINT is the "print the document" key, 210)
pub const KEY_PRINT: KeyCode = KeyCode(99);
/// SysRq (evdev scancode 99, same as PrtSc)
pub const KEY_SYSRQ: KeyCode = KeyCode(99);
/// Scroll Lock (evdev scancode 70)
pub const KEY_SCROLLLOCK: KeyCode = KeyCode(70);
/// Pause/Break (evdev scancode 119)
pub const KEY_PAUSE: KeyCode = KeyCode(119);

// ============================================================================
// Vendor Key Constants
// ============================================================================

/// Microphone mute key (evdev scancode 248)
pub const KEY_MICMUTE: KeyCode = KeyCode(248);
/// RF kill / Airplane mode toggle (evdev scancode 247)
pub const KEY_RFKILL: KeyCode = KeyCode(247);
/// Programmable key 1 (evdev scancode 148). What the four of these do is up to
/// the maker: the same code is the ROG key on one laptop and the ThinkVantage
/// or OMEN key on others, so their names say no more than the kernel's do.
pub const KEY_PROG1: KeyCode = KeyCode(148);
/// Programmable key 2 (evdev scancode 149)
pub const KEY_PROG2: KeyCode = KeyCode(149);
/// Programmable key 3 (evdev scancode 202)
pub const KEY_PROG3: KeyCode = KeyCode(202);
/// Programmable key 4 (evdev scancode 203)
pub const KEY_PROG4: KeyCode = KeyCode(203);
/// Screen lock key (evdev scancode 152)
pub const KEY_SCREENLOCK: KeyCode = KeyCode(152);
/// Battery info key (evdev scancode 236)
pub const KEY_BATTERY: KeyCode = KeyCode(236);
/// Suspend key (evdev scancode 205)
pub const KEY_SUSPEND: KeyCode = KeyCode(205);
/// Config/Settings key (evdev scancode 171)
pub const KEY_CONFIG: KeyCode = KeyCode(171);
/// Screenshot/Snipping key (evdev scancode 0x27a = 634)
pub const KEY_SELECTIVE_SCREENSHOT: KeyCode = KeyCode(634);
/// Calculator key (evdev scancode 140)
pub const KEY_CALC: KeyCode = KeyCode(140);
/// File manager/explorer key (evdev scancode 144)
pub const KEY_FILE: KeyCode = KeyCode(144);
/// Mail key (evdev scancode 155)
pub const KEY_MAIL: KeyCode = KeyCode(155);
/// WWW/Browser key (evdev scancode 150)
pub const KEY_WWW: KeyCode = KeyCode(150);
/// NumLock key (evdev scancode 69) — needed for compact laptop layouts
pub const KEY_NUMLOCK: KeyCode = KeyCode(69);

/// F23 (evdev scancode 193). Macro pads aside, no keyboard has a key for it;
/// the Copilot key sends it together with Win and Shift.
pub const KEY_F23: KeyCode = KeyCode(193);
/// Wake-up key (evdev scancode 143). Many ThinkPads send it for Fn.
pub const KEY_WAKEUP: KeyCode = KeyCode(143);
/// What drivers send for a key they have no code for (evdev KEY_UNKNOWN, 240)
pub const KEY_UNIDENTIFIED: KeyCode = KeyCode(240);

/// Whether a key is one keyboard makers add to the standard ones: Fn, media,
/// brightness, application and macro keys, F13-F24.
pub fn is_oem_key(key: KeyCode) -> bool {
    // The standard keys, those of ISO, JIS, Korean and ABNT2 keyboards and
    // of every numpad included
    let standard = matches!(key.0, 1..=111 | 117..=119 | 121..=127 | 179 | 180);
    !standard && KEYMAP.contains_key(&key)
}

// ============================================================================
// KeyCode Implementation
// ============================================================================

impl KeyCode {
    pub fn new(code: u16) -> Self {
        Self(code)
    }

    pub fn as_u16(&self) -> u16 {
        self.0
    }
}

impl From<u16> for KeyCode {
    fn from(code: u16) -> Self {
        Self(code)
    }
}

/// Information about a key
#[derive(Debug, Clone)]
pub struct KeyInfo {
    /// Display name for the key
    pub name: &'static str,
    /// Short label (for keyboard visualization)
    pub label: &'static str,
    /// Row position on standard layout (0 = function row, 1-5 = main rows)
    pub row: u8,
    /// Column position on standard layout
    pub col: u8,
    /// Width in units (1.0 = standard key)
    pub width: f32,
}

impl KeyInfo {
    const fn new(name: &'static str, label: &'static str, row: u8, col: u8, width: f32) -> Self {
        Self {
            name,
            label,
            row,
            col,
            width,
        }
    }
}

/// Static keymap for standard US keyboard layout
pub static KEYMAP: LazyLock<HashMap<KeyCode, KeyInfo>> = LazyLock::new(|| {
    let mut map = HashMap::new();

    // Function row
    map.insert(KeyCode(1), KeyInfo::new("Escape", "Esc", 0, 0, 1.0));
    map.insert(KeyCode(59), KeyInfo::new("F1", "F1", 0, 2, 1.0));
    map.insert(KeyCode(60), KeyInfo::new("F2", "F2", 0, 3, 1.0));
    map.insert(KeyCode(61), KeyInfo::new("F3", "F3", 0, 4, 1.0));
    map.insert(KeyCode(62), KeyInfo::new("F4", "F4", 0, 5, 1.0));
    map.insert(KeyCode(63), KeyInfo::new("F5", "F5", 0, 7, 1.0));
    map.insert(KeyCode(64), KeyInfo::new("F6", "F6", 0, 8, 1.0));
    map.insert(KeyCode(65), KeyInfo::new("F7", "F7", 0, 9, 1.0));
    map.insert(KeyCode(66), KeyInfo::new("F8", "F8", 0, 10, 1.0));
    map.insert(KeyCode(67), KeyInfo::new("F9", "F9", 0, 12, 1.0));
    map.insert(KeyCode(68), KeyInfo::new("F10", "F10", 0, 13, 1.0));
    map.insert(KeyCode(87), KeyInfo::new("F11", "F11", 0, 14, 1.0));
    map.insert(KeyCode(88), KeyInfo::new("F12", "F12", 0, 15, 1.0));

    // Number row
    map.insert(KeyCode(41), KeyInfo::new("Grave", "`", 1, 0, 1.0));
    map.insert(KeyCode(2), KeyInfo::new("1", "1", 1, 1, 1.0));
    map.insert(KeyCode(3), KeyInfo::new("2", "2", 1, 2, 1.0));
    map.insert(KeyCode(4), KeyInfo::new("3", "3", 1, 3, 1.0));
    map.insert(KeyCode(5), KeyInfo::new("4", "4", 1, 4, 1.0));
    map.insert(KeyCode(6), KeyInfo::new("5", "5", 1, 5, 1.0));
    map.insert(KeyCode(7), KeyInfo::new("6", "6", 1, 6, 1.0));
    map.insert(KeyCode(8), KeyInfo::new("7", "7", 1, 7, 1.0));
    map.insert(KeyCode(9), KeyInfo::new("8", "8", 1, 8, 1.0));
    map.insert(KeyCode(10), KeyInfo::new("9", "9", 1, 9, 1.0));
    map.insert(KeyCode(11), KeyInfo::new("0", "0", 1, 10, 1.0));
    map.insert(KeyCode(12), KeyInfo::new("Minus", "-", 1, 11, 1.0));
    map.insert(KeyCode(13), KeyInfo::new("Equals", "=", 1, 12, 1.0));
    map.insert(KeyCode(14), KeyInfo::new("Backspace", "Bksp", 1, 13, 2.0));

    // Top letter row
    map.insert(KeyCode(15), KeyInfo::new("Tab", "Tab", 2, 0, 1.5));
    map.insert(KeyCode(16), KeyInfo::new("Q", "Q", 2, 1, 1.0));
    map.insert(KeyCode(17), KeyInfo::new("W", "W", 2, 2, 1.0));
    map.insert(KeyCode(18), KeyInfo::new("E", "E", 2, 3, 1.0));
    map.insert(KeyCode(19), KeyInfo::new("R", "R", 2, 4, 1.0));
    map.insert(KeyCode(20), KeyInfo::new("T", "T", 2, 5, 1.0));
    map.insert(KeyCode(21), KeyInfo::new("Y", "Y", 2, 6, 1.0));
    map.insert(KeyCode(22), KeyInfo::new("U", "U", 2, 7, 1.0));
    map.insert(KeyCode(23), KeyInfo::new("I", "I", 2, 8, 1.0));
    map.insert(KeyCode(24), KeyInfo::new("O", "O", 2, 9, 1.0));
    map.insert(KeyCode(25), KeyInfo::new("P", "P", 2, 10, 1.0));
    map.insert(KeyCode(26), KeyInfo::new("LeftBracket", "[", 2, 11, 1.0));
    map.insert(KeyCode(27), KeyInfo::new("RightBracket", "]", 2, 12, 1.0));
    map.insert(KeyCode(43), KeyInfo::new("Backslash", "\\", 2, 13, 1.5));

    // Home row
    map.insert(KeyCode(58), KeyInfo::new("CapsLock", "Caps", 3, 0, 1.75));
    map.insert(KeyCode(30), KeyInfo::new("A", "A", 3, 1, 1.0));
    map.insert(KeyCode(31), KeyInfo::new("S", "S", 3, 2, 1.0));
    map.insert(KeyCode(32), KeyInfo::new("D", "D", 3, 3, 1.0));
    map.insert(KeyCode(33), KeyInfo::new("F", "F", 3, 4, 1.0));
    map.insert(KeyCode(34), KeyInfo::new("G", "G", 3, 5, 1.0));
    map.insert(KeyCode(35), KeyInfo::new("H", "H", 3, 6, 1.0));
    map.insert(KeyCode(36), KeyInfo::new("J", "J", 3, 7, 1.0));
    map.insert(KeyCode(37), KeyInfo::new("K", "K", 3, 8, 1.0));
    map.insert(KeyCode(38), KeyInfo::new("L", "L", 3, 9, 1.0));
    map.insert(KeyCode(39), KeyInfo::new("Semicolon", ";", 3, 10, 1.0));
    map.insert(KeyCode(40), KeyInfo::new("Apostrophe", "'", 3, 11, 1.0));
    map.insert(KeyCode(28), KeyInfo::new("Enter", "Enter", 3, 12, 2.25));

    // Bottom letter row
    map.insert(KeyCode(42), KeyInfo::new("LeftShift", "Shift", 4, 0, 2.25));
    map.insert(KeyCode(44), KeyInfo::new("Z", "Z", 4, 1, 1.0));
    map.insert(KeyCode(45), KeyInfo::new("X", "X", 4, 2, 1.0));
    map.insert(KeyCode(46), KeyInfo::new("C", "C", 4, 3, 1.0));
    map.insert(KeyCode(47), KeyInfo::new("V", "V", 4, 4, 1.0));
    map.insert(KeyCode(48), KeyInfo::new("B", "B", 4, 5, 1.0));
    map.insert(KeyCode(49), KeyInfo::new("N", "N", 4, 6, 1.0));
    map.insert(KeyCode(50), KeyInfo::new("M", "M", 4, 7, 1.0));
    map.insert(KeyCode(51), KeyInfo::new("Comma", ",", 4, 8, 1.0));
    map.insert(KeyCode(52), KeyInfo::new("Period", ".", 4, 9, 1.0));
    map.insert(KeyCode(53), KeyInfo::new("Slash", "/", 4, 10, 1.0));
    map.insert(
        KeyCode(54),
        KeyInfo::new("RightShift", "Shift", 4, 11, 2.75),
    );

    // ISO key between left Shift and Z (KEY_102ND: "\\|" on UK, "<>" on DE)
    map.insert(KeyCode(86), KeyInfo::new("IsoBackslash", "\\", 4, 1, 1.0));

    // Bottom row (modifiers + space)
    map.insert(KeyCode(29), KeyInfo::new("LeftCtrl", "Ctrl", 5, 0, 1.25));
    map.insert(KeyCode(125), KeyInfo::new("LeftMeta", "Win", 5, 1, 1.25));
    map.insert(KeyCode(56), KeyInfo::new("LeftAlt", "Alt", 5, 2, 1.25));
    map.insert(KeyCode(57), KeyInfo::new("Space", "Space", 5, 3, 6.25));
    map.insert(KeyCode(100), KeyInfo::new("RightAlt", "Alt", 5, 4, 1.25));
    map.insert(KeyCode(126), KeyInfo::new("RightMeta", "Win", 5, 5, 1.25));
    map.insert(KeyCode(127), KeyInfo::new("Menu", "Menu", 5, 6, 1.25));
    map.insert(KeyCode(97), KeyInfo::new("RightCtrl", "Ctrl", 5, 7, 1.25));

    // JIS bottom-row keys
    map.insert(KeyCode(94), KeyInfo::new("Muhenkan", "無", 5, 3, 1.0));
    map.insert(KeyCode(92), KeyInfo::new("Henkan", "変", 5, 4, 1.0));
    map.insert(
        KeyCode(93),
        KeyInfo::new("KatakanaHiragana", "カナ", 5, 5, 1.0),
    );

    // Arrow keys
    map.insert(KeyCode(103), KeyInfo::new("Up", "↑", 5, 9, 1.0));
    map.insert(KeyCode(105), KeyInfo::new("Left", "←", 6, 8, 1.0));
    map.insert(KeyCode(108), KeyInfo::new("Down", "↓", 6, 9, 1.0));
    map.insert(KeyCode(106), KeyInfo::new("Right", "→", 6, 10, 1.0));

    // Navigation cluster
    map.insert(KeyCode(110), KeyInfo::new("Insert", "Ins", 1, 15, 1.0));
    map.insert(KeyCode(102), KeyInfo::new("Home", "Home", 1, 16, 1.0));
    map.insert(KeyCode(104), KeyInfo::new("PageUp", "PgUp", 1, 17, 1.0));
    map.insert(KeyCode(111), KeyInfo::new("Delete", "Del", 2, 15, 1.0));
    map.insert(KeyCode(107), KeyInfo::new("End", "End", 2, 16, 1.0));
    map.insert(KeyCode(109), KeyInfo::new("PageDown", "PgDn", 2, 17, 1.0));

    // OEM / Special keys
    map.insert(KeyCode(464), KeyInfo::new("Fn", "Fn", 5, 8, 1.0));
    map.insert(KeyCode(480), KeyInfo::new("Fn+D", "FnD", 5, 8, 1.0));
    map.insert(KeyCode(465), KeyInfo::new("Fn+Esc", "FnEs", 0, 0, 1.0));
    map.insert(KeyCode(466), KeyInfo::new("Fn+F1", "FnF1", 0, 2, 1.0));
    map.insert(KeyCode(467), KeyInfo::new("Fn+F2", "FnF2", 0, 3, 1.0));
    map.insert(KeyCode(468), KeyInfo::new("Fn+F3", "FnF3", 0, 4, 1.0));
    map.insert(KeyCode(469), KeyInfo::new("Fn+F4", "FnF4", 0, 5, 1.0));
    map.insert(KeyCode(470), KeyInfo::new("Fn+F5", "FnF5", 0, 7, 1.0));
    map.insert(KeyCode(471), KeyInfo::new("Fn+F6", "FnF6", 0, 8, 1.0));
    map.insert(KeyCode(472), KeyInfo::new("Fn+F7", "FnF7", 0, 9, 1.0));
    map.insert(KeyCode(473), KeyInfo::new("Fn+F8", "FnF8", 0, 10, 1.0));
    map.insert(KeyCode(474), KeyInfo::new("Fn+F9", "FnF9", 0, 12, 1.0));
    map.insert(KeyCode(475), KeyInfo::new("Fn+F10", "Fn10", 0, 13, 1.0));
    map.insert(KeyCode(476), KeyInfo::new("Fn+F11", "Fn11", 0, 14, 1.0));
    map.insert(KeyCode(477), KeyInfo::new("Fn+F12", "Fn12", 0, 15, 1.0));

    // Media keys
    map.insert(KeyCode(113), KeyInfo::new("Mute", "Mute", 0, 17, 1.0));
    map.insert(KeyCode(114), KeyInfo::new("VolumeDown", "Vol-", 0, 18, 1.0));
    map.insert(KeyCode(115), KeyInfo::new("VolumeUp", "Vol+", 0, 19, 1.0));
    map.insert(KeyCode(164), KeyInfo::new("PlayPause", "Play", 0, 20, 1.0));
    map.insert(KeyCode(166), KeyInfo::new("Stop", "Stop", 0, 21, 1.0));
    map.insert(KeyCode(165), KeyInfo::new("Previous", "Prev", 0, 22, 1.0));
    map.insert(KeyCode(163), KeyInfo::new("Next", "Next", 0, 23, 1.0));

    // Brightness keys
    map.insert(
        KeyCode(224),
        KeyInfo::new("BrightnessDown", "Bri-", 0, 24, 1.0),
    );
    map.insert(
        KeyCode(225),
        KeyInfo::new("BrightnessUp", "Bri+", 0, 25, 1.0),
    );
    map.insert(
        KeyCode(227),
        KeyInfo::new("DisplaySwitch", "Disp", 0, 26, 1.0),
    );

    // Keyboard backlight
    map.insert(
        KeyCode(228),
        KeyInfo::new("KbdBacklightToggle", "KbdL", 0, 27, 1.0),
    );
    map.insert(
        KeyCode(229),
        KeyInfo::new("KbdBacklightDown", "Kbd-", 0, 28, 1.0),
    );
    map.insert(
        KeyCode(230),
        KeyInfo::new("KbdBacklightUp", "Kbd+", 0, 29, 1.0),
    );

    // Connectivity
    map.insert(KeyCode(238), KeyInfo::new("WiFiToggle", "WiFi", 0, 30, 1.0));
    map.insert(
        KeyCode(237),
        KeyInfo::new("BluetoothToggle", "BT", 0, 31, 1.0),
    );

    // Other laptop keys
    map.insert(
        KeyCode(530),
        KeyInfo::new("TouchpadToggle", "TPad", 0, 32, 1.0),
    );
    map.insert(KeyCode(212), KeyInfo::new("Camera", "Cam", 0, 33, 1.0));
    map.insert(KeyCode(142), KeyInfo::new("Sleep", "Slp", 0, 34, 1.0));
    map.insert(KeyCode(116), KeyInfo::new("Power", "Pwr", 0, 35, 1.0));

    // Print, Scroll Lock, Pause
    map.insert(KeyCode(99), KeyInfo::new("PrintScreen", "PrSc", 1, 18, 1.0));
    map.insert(KeyCode(70), KeyInfo::new("ScrollLock", "ScLk", 1, 19, 1.0));
    map.insert(KeyCode(119), KeyInfo::new("Pause", "Paus", 1, 20, 1.0));

    // Numlock and numpad enter (missing from original)
    map.insert(KeyCode(69), KeyInfo::new("NumLock", "NmLk", 1, 21, 1.0));
    map.insert(KeyCode(96), KeyInfo::new("NumpadEnter", "KpEn", 4, 18, 1.0));
    map.insert(KeyCode(83), KeyInfo::new("NumpadDot", "Kp.", 6, 17, 1.0));

    // Vendor keys
    map.insert(KeyCode(248), KeyInfo::new("MicMute", "Mic", 0, 36, 1.0));
    map.insert(
        KeyCode(247),
        KeyInfo::new("AirplaneMode", "Air", 0, 37, 1.0),
    );
    map.insert(KeyCode(148), KeyInfo::new("Prog1", "Prg1", 0, 38, 1.0));
    map.insert(KeyCode(149), KeyInfo::new("Prog2", "Prg2", 0, 39, 1.0));
    map.insert(KeyCode(202), KeyInfo::new("Prog3", "Prg3", 0, 40, 1.0));
    map.insert(KeyCode(203), KeyInfo::new("Prog4", "Prg4", 0, 41, 1.0));
    map.insert(KeyCode(152), KeyInfo::new("ScreenLock", "SLck", 0, 42, 1.0));
    map.insert(KeyCode(236), KeyInfo::new("Battery", "Batt", 0, 43, 1.0));
    map.insert(KeyCode(205), KeyInfo::new("Suspend", "Susp", 0, 44, 1.0));
    map.insert(KeyCode(171), KeyInfo::new("Config", "Conf", 0, 45, 1.0));
    map.insert(KeyCode(634), KeyInfo::new("Screenshot", "Snip", 0, 46, 1.0));
    map.insert(KeyCode(140), KeyInfo::new("Calculator", "Calc", 0, 47, 1.0));
    map.insert(
        KeyCode(144),
        KeyInfo::new("FileManager", "File", 0, 48, 1.0),
    );
    map.insert(KeyCode(155), KeyInfo::new("Mail", "Mail", 0, 49, 1.0));
    map.insert(KeyCode(150), KeyInfo::new("Browser", "Web", 0, 50, 1.0));

    for &(code, name, label) in MORE_KEYS {
        map.insert(KeyCode(code), KeyInfo::new(name, label, 0, 0, 1.0));
    }
    for (code, (name, label)) in (FIRST_MACRO_KEY..).zip(MACRO_KEYS) {
        map.insert(KeyCode(code), KeyInfo::new(name, label, 0, 0, 1.0));
    }

    map
});

/// The rest of the keys real keyboards send, by section: `(code, name,
/// label)`. Codes and names follow `linux/input-event-codes.h`.
const MORE_KEYS: &[(u16, &str, &str)] = &[
    // Numpad (NumLock, Enter and the decimal point are in the map above)
    (55, "Numpad*", "Kp*"),
    (71, "Numpad7", "Kp7"),
    (72, "Numpad8", "Kp8"),
    (73, "Numpad9", "Kp9"),
    (74, "Numpad-", "Kp-"),
    (75, "Numpad4", "Kp4"),
    (76, "Numpad5", "Kp5"),
    (77, "Numpad6", "Kp6"),
    (78, "Numpad+", "Kp+"),
    (79, "Numpad1", "Kp1"),
    (80, "Numpad2", "Kp2"),
    (81, "Numpad3", "Kp3"),
    (82, "Numpad0", "Kp0"),
    (98, "Numpad/", "Kp/"),
    (117, "Numpad=", "Kp="),        // Apple keyboards
    (118, "Numpad+/-", "Kp\u{b1}"), // calculator pads
    (121, "NumpadComma", "Kp,"),    // ABNT2, PC-98 (thousands separator)
    (95, "NumpadJpComma", "Kp,"),   // Japanese pads
    (179, "Numpad(", "Kp("),        // programmer pads
    (180, "Numpad)", "Kp)"),
    // Japanese (JIS), Korean and Brazilian (ABNT2) keys
    (85, "ZenkakuHankaku", "Zen"),
    (89, "Ro", "Ro"), // JIS: \\ and _, ABNT2: / and ?
    (90, "Katakana", "Kata"),
    (91, "Hiragana", "Hira"),
    (122, "Hangul", "Han"), // Apple JIS: Kana
    (123, "Hanja", "Hnj"),  // Apple JIS: Eisu
    (124, "Yen", "\u{a5}"),
    // F13-F24: Apple full-size keyboards, macro pads, the Copilot key (F23)
    (183, "F13", "F13"),
    (184, "F14", "F14"),
    (185, "F15", "F15"),
    (186, "F16", "F16"),
    (187, "F17", "F17"),
    (188, "F18", "F18"),
    (189, "F19", "F19"),
    (190, "F20", "F20"),
    (191, "F21", "F21"),
    (192, "F22", "F22"),
    (193, "F23", "F23"),
    (194, "F24", "F24"),
    // Editing keys of Sun and terminal-style keyboards
    (101, "LineFeed", "LF"),
    (128, "BrowserStop", "Stop"),
    (129, "Again", "Agn"),
    (130, "Props", "Prop"),
    (131, "Undo", "Undo"),
    (132, "Front", "Frnt"),
    (133, "Copy", "Copy"),
    (134, "Open", "Open"),
    (135, "Paste", "Pste"),
    (136, "Find", "Find"),
    (137, "Cut", "Cut"),
    (138, "Help", "Help"),
    (139, "MenuKey", "Menu"),
    (182, "Redo", "Redo"),
    (353, "Select", "Sel"),
    (355, "Clear", "Clr"),
    // Media, browser and application keys
    (112, "Macro", "Mac"),
    (120, "Overview", "Ovw"), // Mission Control, Chromebook window overview
    (141, "Setup", "Setp"),
    (143, "WakeUp", "Wake"),
    (145, "SendFile", "SndF"),
    (146, "DeleteFile", "DelF"),
    (147, "Transfer", "Xfer"),
    (151, "MSDOS", "DOS"),
    (153, "RotateDisplay", "Rot"),
    (154, "CycleWindows", "CycW"),
    (156, "Bookmarks", "Bkmk"),
    (157, "Computer", "Comp"),
    (158, "Back", "Back"),
    (159, "Forward", "Fwd"),
    (160, "CloseCD", "ClCD"),
    (161, "Eject", "Ejct"),
    (162, "EjectClose", "EjCl"),
    (167, "Record", "Rec"),
    (168, "Rewind", "Rew"),
    (169, "Phone", "Phon"),
    (172, "HomePage", "HomP"),
    (173, "Refresh", "Refr"),
    (174, "Exit", "Exit"),
    (175, "Move", "Move"),
    (176, "Edit", "Edit"),
    (177, "ScrollUp", "ScrU"),
    (178, "ScrollDown", "ScrD"),
    (181, "New", "New"),
    (200, "PlayCD", "PlCD"),
    (201, "PauseCD", "PaCD"),
    (204, "AllApplications", "Apps"), // Launchpad, Chromebook launcher
    (206, "Close", "Clos"),
    (207, "Play", "Play"),
    (208, "FastForward", "FFwd"),
    (209, "BassBoost", "Bass"),
    (210, "Print", "Prnt"),
    (211, "HP", "HP"),
    (213, "Sound", "Snd"),
    (214, "Question", "Ques"),
    (215, "Email", "Emal"),
    (216, "Chat", "Chat"),
    (217, "Search", "Srch"),
    (218, "Connect", "Conn"),
    (219, "Finance", "Fin"),
    (220, "Sport", "Sprt"),
    (221, "Shop", "Shop"),
    (222, "AltErase", "AErs"),
    (223, "Cancel", "Cncl"),
    (226, "Media", "Med"),
    (231, "Send", "Send"),
    (232, "Reply", "Rply"),
    (233, "ForwardMail", "FwdM"),
    (234, "Save", "Save"),
    (235, "Documents", "Docs"),
    (392, "Audio", "Aud"),
    (393, "Video", "Vid"),
    (402, "ChannelUp", "Ch+"),
    (403, "ChannelDown", "Ch-"),
    (410, "Shuffle", "Shuf"),
    (421, "WordProcessor", "Word"),
    (422, "TextEditor", "TxtE"),
    (423, "Spreadsheet", "Shee"),
    (424, "GraphicsEditor", "GfxE"),
    (425, "Presentation", "Pres"),
    (426, "Database", "DB"),
    (427, "News", "News"),
    (428, "VoiceMail", "VMal"),
    (429, "Contacts", "Cont"),
    (430, "Messenger", "Msgr"),
    (432, "SpellCheck", "Spel"),
    (439, "Repeat", "Rpt"),
    (442, "Pictures", "Pics"),
    // Laptop and convertible keys
    (239, "UWBToggle", "UWB"),
    (240, "UnidentifiedKey", "?"), // KEY_UNKNOWN: the driver knows no code
    (241, "NextVideoMode", "Vid+"),
    (242, "PrevVideoMode", "Vid-"),
    (243, "BrightnessCycle", "Bri"),
    (244, "BrightnessAuto", "BriA"),
    (245, "DisplayOff", "DOff"),
    (246, "WWANToggle", "WWAN"),
    (358, "Info", "Info"),
    (360, "Vendor", "Vndr"), // ThinkVantage
    (364, "Favorites", "Fav"),
    (372, "FullScreen", "Full"),
    (374, "KeyboardSelect", "Kbd"),
    (397, "Calendar", "Cal"),
    (418, "ZoomIn", "Zm+"),
    (419, "ZoomOut", "Zm-"),
    (420, "ZoomReset", "Zm0"),
    (431, "DisplayToggle", "DTog"),
    (433, "LogOff", "LogO"),
    (438, "ContextMenu", "Menu"),
    (444, "NotificationCenter", "Ntfy"),
    (445, "PickUpPhone", "PkUp"),
    (446, "HangUpPhone", "HgUp"),
    (478, "Fn+1", "Fn1"),
    (479, "Fn+2", "Fn2"),
    (481, "Fn+E", "FnE"),
    (482, "Fn+F", "FnF"),
    (483, "Fn+S", "FnS"),
    (484, "Fn+B", "FnB"),
    (485, "Fn+RightShift", "FnRS"),
    (531, "TouchpadOn", "TPon"),
    (532, "TouchpadOff", "TPof"),
    (560, "AmbientLightToggle", "ALS"),
    (561, "RotateLock", "RotL"),
    (562, "RefreshRateToggle", "Hz"),
    (577, "TaskManager", "Task"),
    (579, "ControlPanel", "CtlP"),
    (580, "AppSelect", "AppS"),
    (581, "ScreenSaver", "SSav"),
    (582, "VoiceCommand", "Voic"),
    (583, "Assistant", "Asst"),         // Copilot / Google Assistant key
    (584, "NextKeyboardLayout", "KbL"), // Apple Globe key
    (585, "EmojiPicker", "Emoj"),
    (586, "Dictate", "Dict"),
    (587, "CameraEnable", "Cam+"),
    (588, "CameraDisable", "Cam-"),
    (589, "CameraToggle", "CamT"),
    (590, "Accessibility", "A11y"),
    (591, "DoNotDisturb", "DND"),
    (592, "BrightnessMin", "BrMn"),
    (593, "BrightnessMax", "BrMx"),
    // On-screen suggestions
    (608, "PrevSuggestion", "Sug-"),
    (609, "NextSuggestion", "Sug+"),
    (610, "PrevSuggestGroup", "SgG-"),
    (611, "NextSuggestGroup", "SgG+"),
    (612, "AcceptSuggestion", "SugY"),
    (613, "CancelSuggestion", "SugN"),
    (632, "OnScreenKeyboard", "OSK"),
    (633, "PrivacyScreen", "Priv"),
    (649, "BrightnessMenu", "BriM"),
    // Gaming keyboards, besides the macro keys below
    (688, "MacroRecord", "MR"),
    (689, "MacroRecordStop", "MRst"),
    (690, "MacroPresetNext", "MPst"),
    (691, "MacroPreset1", "MP1"),
    (692, "MacroPreset2", "MP2"),
    (693, "MacroPreset3", "MP3"),
    (696, "LcdMenu1", "LCD1"),
    (697, "LcdMenu2", "LCD2"),
    (698, "LcdMenu3", "LCD3"),
    (699, "LcdMenu4", "LCD4"),
    (700, "LcdMenu5", "LCD5"),
    // Corsair K90 (the kernel's BTN_TRIGGER_HAPPY1-18)
    (704, "G1", "G1"),
    (705, "G2", "G2"),
    (706, "G3", "G3"),
    (707, "G4", "G4"),
    (708, "G5", "G5"),
    (709, "G6", "G6"),
    (710, "G7", "G7"),
    (711, "G8", "G8"),
    (712, "G9", "G9"),
    (713, "G10", "G10"),
    (714, "G11", "G11"),
    (715, "G12", "G12"),
    (716, "G13", "G13"),
    (717, "G14", "G14"),
    (718, "G15", "G15"),
    (719, "G16", "G16"),
    (720, "G17", "G17"),
    (721, "G18", "G18"),
];

/// Names of the macro keys KEY_MACRO1-KEY_MACRO30 (codes 656-685): the G, M
/// and P keys of gaming keyboards.
const MACRO_KEYS: [(&str, &str); 30] = [
    ("Macro1", "M1"),
    ("Macro2", "M2"),
    ("Macro3", "M3"),
    ("Macro4", "M4"),
    ("Macro5", "M5"),
    ("Macro6", "M6"),
    ("Macro7", "M7"),
    ("Macro8", "M8"),
    ("Macro9", "M9"),
    ("Macro10", "M10"),
    ("Macro11", "M11"),
    ("Macro12", "M12"),
    ("Macro13", "M13"),
    ("Macro14", "M14"),
    ("Macro15", "M15"),
    ("Macro16", "M16"),
    ("Macro17", "M17"),
    ("Macro18", "M18"),
    ("Macro19", "M19"),
    ("Macro20", "M20"),
    ("Macro21", "M21"),
    ("Macro22", "M22"),
    ("Macro23", "M23"),
    ("Macro24", "M24"),
    ("Macro25", "M25"),
    ("Macro26", "M26"),
    ("Macro27", "M27"),
    ("Macro28", "M28"),
    ("Macro29", "M29"),
    ("Macro30", "M30"),
];

/// Code of the first macro key (KEY_MACRO1).
const FIRST_MACRO_KEY: u16 = 656;

/// Get key info by code, returns a default if not found.
///
/// To show a key to the user take [`key_name`]: it follows what is printed
/// on the keyboard, and tells keys without a name apart.
pub fn get_key_info(code: KeyCode) -> KeyInfo {
    KEYMAP
        .get(&code)
        .cloned()
        .unwrap_or_else(|| KeyInfo::new("Unknown", "?", 0, 0, 1.0))
}

/// Name of a key, for display: what is printed on it, going by the active
/// [`Legend`](super::legends::Legend).
///
/// A key without a known name is shown by its scancode, so that every key can
/// be told apart in the results.
pub fn key_name(code: KeyCode) -> Cow<'static, str> {
    super::legends::Legend::active().key_name(code)
}

/// Name of the key at this position on a US keyboard.
pub fn position_name(code: KeyCode) -> Cow<'static, str> {
    match KEYMAP.get(&code) {
        Some(info) => Cow::Borrowed(info.name),
        None => Cow::Owned(format!("Key 0x{:03X}", code.0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // KeyCode tests

    #[test]
    fn keycode_new() {
        let code = KeyCode::new(42);
        assert_eq!(code.as_u16(), 42);
    }

    #[test]
    fn keycode_from_u16() {
        let code: KeyCode = 30u16.into();
        assert_eq!(code.0, 30);
    }

    #[test]
    fn keycode_equality() {
        let a = KeyCode(30);
        let b = KeyCode(30);
        let c = KeyCode(31);

        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn keycode_hash() {
        use std::collections::HashSet;

        let mut set = HashSet::new();
        set.insert(KeyCode(30));
        set.insert(KeyCode(30)); // Duplicate
        set.insert(KeyCode(31));

        assert_eq!(set.len(), 2);
    }

    // KeyInfo tests

    #[test]
    fn keyinfo_new() {
        let info = KeyInfo::new("Test", "T", 1, 2, 1.5);
        assert_eq!(info.name, "Test");
        assert_eq!(info.label, "T");
        assert_eq!(info.row, 1);
        assert_eq!(info.col, 2);
        assert!((info.width - 1.5).abs() < 0.01);
    }

    // KEYMAP tests

    #[test]
    fn keymap_contains_common_keys() {
        // Check that common keys are in the map
        assert!(KEYMAP.contains_key(&KeyCode(30))); // A
        assert!(KEYMAP.contains_key(&KeyCode(57))); // Space
        assert!(KEYMAP.contains_key(&KeyCode(28))); // Enter
        assert!(KEYMAP.contains_key(&KeyCode(1))); // Escape
    }

    #[test]
    fn keymap_key_info_correct() {
        let a_info = KEYMAP.get(&KeyCode(30)).unwrap();
        assert_eq!(a_info.name, "A");
        assert_eq!(a_info.label, "A");
        assert_eq!(a_info.row, 3); // Home row

        let space_info = KEYMAP.get(&KeyCode(57)).unwrap();
        assert_eq!(space_info.name, "Space");
        assert!((space_info.width - 6.25).abs() < 0.01); // Wide key
    }

    #[test]
    fn keymap_names_iso_and_jis_keys() {
        // The ISO and JIS layouts expect these keys; they must not show as "Unknown"
        for code in [86, 92, 93, 94] {
            assert_ne!(get_key_info(KeyCode(code)).name, "Unknown", "code {}", code);
        }
        assert_eq!(get_key_info(KeyCode(86)).name, "IsoBackslash");
    }

    #[test]
    fn key_names_are_unique_short_and_fit_in_a_list() {
        let mut names = std::collections::HashMap::new();
        for (code, info) in KEYMAP.iter() {
            if let Some(other) = names.insert(info.name, code) {
                panic!("{} names both {:?} and {:?}", info.name, code, other);
            }
            let len = info.name.chars().count();
            assert!((1..=20).contains(&len), "{}", info.name);
            // Findings list names separated by commas
            assert!(!info.name.contains([',', ' ']), "{}", info.name);
            assert!(!info.name.eq_ignore_ascii_case("unknown"));
        }
    }

    #[test]
    fn labels_fit_a_key_of_the_drawing() {
        for info in KEYMAP.values() {
            // A key of width 1 takes five columns, one of them the gap
            let room = (info.width * 5.0) as usize - 1;
            let columns = ratatui::text::Span::raw(info.label).width();
            assert!((1..=room).contains(&columns), "{:?}", info);
        }
    }

    #[test]
    fn vendor_keys_have_neutral_names() {
        // Every maker uses these codes for something else
        for (code, name) in [
            (148, "Prog1"),
            (149, "Prog2"),
            (202, "Prog3"),
            (203, "Prog4"),
        ] {
            assert_eq!(key_name(KeyCode(code)), name);
        }
        assert_eq!(key_name(KeyCode(480)), "Fn+D");
        assert_eq!(key_name(KeyCode(634)), "Screenshot");
        assert_eq!(key_name(KeyCode(193)), "F23");
        assert_eq!(key_name(KeyCode(704)), "G1");
        assert_eq!(key_name(KeyCode(721)), "G18");
        assert_eq!(key_name(KeyCode(700)), "LcdMenu5");
        assert_eq!(key_name(KeyCode(0x257)), "Key 0x257");
    }

    #[test]
    fn oem_keys_are_the_named_ones_beyond_the_standard_keyboards() {
        use crate::keyboard::{key_plan, FormFactor, KeyboardLayout};
        for layout in KeyboardLayout::ALL {
            for section in key_plan(layout, true, FormFactor::Full) {
                for key in section.keys {
                    assert!(!is_oem_key(key), "{:?} {}", layout, key_name(key));
                }
            }
        }
        // Mute, wake-up, macro 1, G1, F13, Fn
        for code in [113, 143, 656, 704, 183, 464] {
            assert!(is_oem_key(KeyCode(code)), "{}", key_name(KeyCode(code)));
        }
        // Without a name it is an unknown key, not a vendor one
        assert!(!is_oem_key(KeyCode(0x257)));
    }

    #[test]
    fn keymap_function_keys_in_row_0() {
        for code in [59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 87, 88] {
            let info = KEYMAP.get(&KeyCode(code)).unwrap();
            assert_eq!(info.row, 0, "F-key {} should be in row 0", info.name);
        }
    }

    // get_key_info tests

    #[test]
    fn get_key_info_known_key() {
        let info = get_key_info(KeyCode(30));
        assert_eq!(info.name, "A");
    }

    #[test]
    fn get_key_info_unknown_key() {
        let info = get_key_info(KeyCode(9999));
        assert_eq!(info.name, "Unknown");
        assert_eq!(info.label, "?");
    }

    #[test]
    fn get_key_info_modifier_widths() {
        let lshift = get_key_info(KeyCode(42));
        assert!((lshift.width - 2.25).abs() < 0.01);

        let rshift = get_key_info(KeyCode(54));
        assert!((rshift.width - 2.75).abs() < 0.01);

        let tab = get_key_info(KeyCode(15));
        assert!((tab.width - 1.5).abs() < 0.01);
    }

    // Modifier key constants tests

    #[test]
    fn modifier_key_constants_correct() {
        assert_eq!(KEY_LCTRL.0, 29);
        assert_eq!(KEY_RCTRL.0, 97);
        assert_eq!(KEY_LSHIFT.0, 42);
        assert_eq!(KEY_RSHIFT.0, 54);
        assert_eq!(KEY_LALT.0, 56);
        assert_eq!(KEY_RALT.0, 100);
        assert_eq!(KEY_LSUPER.0, 125);
        assert_eq!(KEY_RSUPER.0, 126);
    }

    #[test]
    fn modifier_keys_array_contains_all() {
        assert_eq!(MODIFIER_KEYS.len(), 8);
        assert!(MODIFIER_KEYS.contains(&KEY_LCTRL));
        assert!(MODIFIER_KEYS.contains(&KEY_RCTRL));
        assert!(MODIFIER_KEYS.contains(&KEY_LSHIFT));
        assert!(MODIFIER_KEYS.contains(&KEY_RSHIFT));
        assert!(MODIFIER_KEYS.contains(&KEY_LALT));
        assert!(MODIFIER_KEYS.contains(&KEY_RALT));
        assert!(MODIFIER_KEYS.contains(&KEY_LSUPER));
        assert!(MODIFIER_KEYS.contains(&KEY_RSUPER));
    }

    #[test]
    fn is_modifier_returns_true_for_modifiers() {
        assert!(is_modifier(KEY_LCTRL));
        assert!(is_modifier(KEY_RCTRL));
        assert!(is_modifier(KEY_LSHIFT));
        assert!(is_modifier(KEY_RSHIFT));
        assert!(is_modifier(KEY_LALT));
        assert!(is_modifier(KEY_RALT));
        assert!(is_modifier(KEY_LSUPER));
        assert!(is_modifier(KEY_RSUPER));
    }

    #[test]
    fn is_modifier_returns_false_for_non_modifiers() {
        assert!(!is_modifier(KeyCode(30))); // A
        assert!(!is_modifier(KeyCode(57))); // Space
        assert!(!is_modifier(KeyCode(28))); // Enter
        assert!(!is_modifier(KeyCode(1))); // Escape
    }
}
