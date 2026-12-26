//! Which key a terminal's key event stands for
//!
//! A terminal does not say which key was pressed but what it types, and each
//! [`TerminalKind`] says that in its own way. So the key is looked up in the
//! [`Legend`]s of the layouts the user types on: `z` is the key next to T on
//! a German keyboard.
//!
//! What one plain press of a key arrives as also decides whether the auto
//! test can check that key at all ([`TerminalKeys::can_report`]). Both answers
//! come from the same mapping, so that the sweep never waits for a key that
//! cannot arrive.

use super::keymap::KeyCode;
use super::legends::Legend;
use crossterm::event::{
    KeyCode as CtKeyCode, KeyEvent as CtKeyEvent, KeyEventState, KeyModifiers, MediaKeyCode,
    ModifierKeyCode,
};

/// How a terminal names the key that was pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalKind {
    /// The kitty keyboard protocol: by the character the key types without
    /// Shift, with Shift as a modifier. Numpad keys are marked, and keys that
    /// type nothing (modifiers, Caps Lock, media keys) have names.
    Kitty,
    /// The Windows console: by the character typed under the modifiers held.
    /// Shift is reported, but the numpad is not told from the main block.
    Console,
    /// Any other terminal: only the character typed. Whether Shift was down
    /// is known for letters alone, and numpad keys look like the main block's.
    PressOnly,
}

/// A character typed since the layout was last forgotten.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Typed {
    c: char,
    modifiers: KeyModifiers,
    presses: u32,
}

/// AltGr, as Windows reports it.
const ALTGR: KeyModifiers = KeyModifiers::CONTROL.union(KeyModifiers::ALT);

/// How many different characters are remembered: more than a keyboard has.
const TYPED_MAX: usize = 512;

/// Letters in capitals that must arrive in a row, all different, to tell that
/// Caps Lock is on where the terminal does not say (see
/// [`TerminalKeys::caps_lock`]).
const CAPS_LOCK_RUN: usize = 3;

/// The keys behind the key events of a terminal.
///
/// The layouts to look characters up in are the ones the system or the user
/// says are in use ([`TerminalKeys::set_legends`]), but the system asked may
/// not be the one the keyboard is on (SSH), so the characters that arrive
/// have the last word: one that only another of those layouts has makes that
/// one current, and one that none of them has shows that the layout is not
/// known. Then only the letters can still be placed: `1` or `-` are on other
/// keys on other layouts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalKeys {
    kind: TerminalKind,
    /// The layouts as set
    configured: Vec<&'static Legend>,
    /// None was set
    assumed: bool,
    /// The same, the one in use first
    legends: Vec<&'static Legend>,
    /// The character that showed that the layout is none of `legends`
    stray: Option<char>,
    typed: Vec<Typed>,
    caps_lock: bool,
    /// Capitals typed in a row (see [`CAPS_LOCK_RUN`])
    capitals: Vec<char>,
    /// The keys a plain press of which can be told, for the state above
    reportable: Vec<KeyCode>,
}

impl TerminalKeys {
    /// Keys as named by a terminal of `kind`, typed on one of `legends`, the
    /// likeliest first. If there is none, US is assumed.
    pub fn new(kind: TerminalKind, legends: &[&'static Legend]) -> Self {
        let mut keys = Self {
            kind,
            configured: Vec::new(),
            assumed: false,
            legends: Vec::new(),
            stray: None,
            typed: Vec::new(),
            caps_lock: false,
            capitals: Vec::new(),
            reportable: Vec::new(),
        };
        keys.set_legends(legends);
        keys
    }

    /// Change the layouts to look characters up in (see [`TerminalKeys::new`]).
    pub fn set_legends(&mut self, legends: &[&'static Legend]) {
        let assumed = legends.is_empty();
        let mut legends = legends.to_vec();
        // Nobody types only Cyrillic or Greek: the other layout such a
        // keyboard is switched to is US, set up or not
        if !legends.iter().any(|l| l.key_for_char('a', None).is_some()) {
            legends.push(Legend::us());
        }
        if self.configured == legends && self.assumed == assumed {
            return;
        }
        self.assumed = assumed;
        self.configured = legends;
        self.legends = self.configured.clone();
        self.stray = None;
        // Those typed so far may well show again which layout it is
        for t in self.typed.clone() {
            self.learn_layout(t.c, t.modifiers);
        }
        self.update_reportable();
    }

    pub(super) fn set_kind(&mut self, kind: TerminalKind) {
        if self.kind != kind {
            self.kind = kind;
            self.update_reportable();
        }
    }

    /// How the terminal names keys.
    pub fn kind(&self) -> TerminalKind {
        self.kind
    }

    /// The layout in use, as far as known.
    pub fn legend(&self) -> &'static Legend {
        self.legends[0]
    }

    /// A character that shows that the layout in use is none of those set.
    pub fn stray_char(&self) -> Option<char> {
        self.stray
    }

    /// Whether the layout in use was set, and everything typed is on it: then
    /// a character that never arrived says that its key was not pressed or
    /// does not work.
    pub fn layout_known(&self) -> bool {
        !self.assumed && self.stray.is_none() && self.unplaced().0.is_empty()
    }

    /// Whether Caps Lock is on, as the letters typed show it.
    ///
    /// The kitty protocol says so, and the Windows console reports Shift, so
    /// a capital without it gives Caps Lock away. Other terminals send the
    /// same `R` for Caps Lock and for Shift: there it takes several capitals
    /// in a row, as when the auto test's sweep goes on after Caps Lock.
    pub fn caps_lock(&self) -> bool {
        self.caps_lock
    }

    /// Forget what was typed and what it showed about the layout, for a run
    /// that starts over.
    pub fn start_over(&mut self) {
        self.typed.clear();
        self.legends = self.configured.clone();
        self.stray = None;
        self.update_reportable();
    }

    /// Whether one plain press of `key` arrives as something that can be
    /// traced back to it.
    pub fn can_report(&self, key: KeyCode) -> bool {
        self.reportable.contains(&key)
    }

    /// The key an event came from; `None` if that cannot be told.
    pub fn key_for(&self, event: &CtKeyEvent) -> Option<KeyCode> {
        self.candidates(event).next()
    }

    /// The keys an event may have come from, the likeliest first: on the
    /// layout in use, then on the others set. (A Ctrl chord may be sent with
    /// the US letter of the key whatever the layout.)
    pub(super) fn candidates<'a>(
        &'a self,
        event: &'a CtKeyEvent,
    ) -> impl Iterator<Item = KeyCode> + 'a {
        let typed = match event.code {
            CtKeyCode::Char(c) if !names_a_key(self.kind, event) => Some(c),
            _ => None,
        };
        let named = match typed {
            Some(_) => None,
            None => named_key(self.kind, event),
        };
        let keys = typed
            .into_iter()
            .flat_map(move |c| self.keys_of_char(c, event.modifiers));
        named.into_iter().chain(keys)
    }

    fn keys_of_char(&self, c: char, modifiers: KeyModifiers) -> impl Iterator<Item = KeyCode> + '_ {
        let ctrl_chord = modifiers & ALTGR == KeyModifiers::CONTROL;
        self.legends
            .iter()
            .copied()
            .chain(ctrl_chord.then(Legend::us))
            .filter_map(move |legend| place(self.kind, legend, c, modifiers).key)
    }

    /// Note a key press: what it says about the layout, and the character if
    /// it is on no key. `again` is whether it may be the same press reported
    /// again (autorepeat).
    pub(super) fn note_press(&mut self, event: &CtKeyEvent, again: bool) {
        let CtKeyCode::Char(c) = event.code else {
            return;
        };
        if names_a_key(self.kind, event)
            // Ctrl chords do not say what the key types
            || event.modifiers & ALTGR == KeyModifiers::CONTROL
        {
            return;
        }
        let modifiers = event.modifiers & (ALTGR | KeyModifiers::SHIFT);
        let known = self
            .typed
            .iter_mut()
            .find(|t| t.c == c && t.modifiers == modifiers);
        if let Some(typed) = known {
            typed.presses = typed.presses.saturating_add(u32::from(!again));
        } else if self.typed.len() < TYPED_MAX {
            self.typed.push(Typed {
                c,
                modifiers,
                presses: 1,
            });
        }
        if self.learn_layout(c, modifiers) {
            self.update_reportable();
        }
    }

    /// What a typed character says about the layout. Returns whether that is
    /// news.
    fn learn_layout(&mut self, c: char, modifiers: KeyModifiers) -> bool {
        let before = (self.legends[0], self.stray);
        // Back from another script
        if c.is_ascii_alphabetic() && self.stray.is_some_and(is_other_script) {
            self.stray = None;
        }
        let fits = |l: &&'static Legend| {
            let place = place(self.kind, l, c, modifiers);
            place.key.is_some() && !place.foreign
        };
        match self.legends.iter().position(fits) {
            Some(0) => {}
            // (What AltGr types says nothing: it is not in the tables)
            Some(i) if !modifiers.contains(ALTGR) => {
                let legend = self.legends.remove(i);
                self.legends.insert(0, legend);
                self.stray = None;
            }
            _ if place(self.kind, self.legends[0], c, modifiers).foreign
                && (self.stray.is_none() || is_other_script(c)) =>
            {
                self.stray = Some(c);
            }
            _ => {}
        }
        before != (self.legends[0], self.stray)
    }

    /// The keys of the characters typed, as the layout is known by now.
    pub fn typed_keys(&self) -> Vec<KeyCode> {
        self.typed
            .iter()
            .filter_map(|t| place(self.kind, self.legends[0], t.c, t.modifiers).key)
            .collect()
    }

    /// The characters typed that no key of the layout types, with or without
    /// Shift, and how many key presses typed them.
    pub fn unplaced(&self) -> (Vec<char>, u32) {
        let mut chars = Vec::new();
        let mut presses = 0;
        for t in &self.typed {
            if self.keys_of_char(t.c, t.modifiers).next().is_none() {
                presses += t.presses;
                if !chars.contains(&t.c) {
                    chars.push(t.c);
                }
            }
        }
        (chars, presses)
    }

    /// Note what a key press says about Caps Lock.
    pub(super) fn note_caps_lock(&mut self, event: &CtKeyEvent) {
        if self.kind == TerminalKind::Kitty {
            self.caps_lock = event.state.contains(KeyEventState::CAPS_LOCK);
            return;
        }
        let CtKeyCode::Char(c) = event.code else {
            return;
        };
        if !(c.is_uppercase() || c.is_lowercase())
            || event.modifiers.contains(KeyModifiers::CONTROL)
        {
            return;
        }
        if self.kind == TerminalKind::Console {
            self.caps_lock = c.is_uppercase() != event.modifiers.contains(KeyModifiers::SHIFT);
        } else if c.is_lowercase() {
            self.capitals.clear();
            self.caps_lock = false;
        } else {
            if !self.capitals.contains(&c) {
                self.capitals.push(c);
            }
            self.caps_lock = self.capitals.len() >= CAPS_LOCK_RUN;
        }
    }

    /// The keystroke as a command key: what it would have typed on a US
    /// layout, as a legacy terminal names it.
    ///
    /// Commands are the letters printed on the keyboard. A Cyrillic or Greek
    /// layout types others, but its keyboards have the US letters printed
    /// too, so there the position decides. Shift+ß is `?` on a German
    /// keyboard and Shift+& is `1` on a French one, which the kitty protocol
    /// leaves to us. Caps Lock is left out where the terminal reports Shift.
    pub fn command_key(&self, event: &CtKeyEvent) -> CtKeyEvent {
        let CtKeyCode::Char(typed) = event.code else {
            return *event;
        };
        let shift = event.modifiers.contains(KeyModifiers::SHIFT);
        let mut c = typed;
        let mut capital = typed.is_uppercase();
        if is_other_script(typed) {
            if let Some(us) = self.us_letter(typed) {
                c = us;
            }
        }
        let mut modifiers = event.modifiers;
        if c.is_ascii_alphabetic() {
            if self.kind != TerminalKind::PressOnly {
                capital = shift;
            }
            c = if capital {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            };
            modifiers.set(KeyModifiers::SHIFT, capital);
        } else {
            if self.kind == TerminalKind::Kitty && shift {
                let key = place(self.kind, self.legends[0], c, event.modifiers).key;
                if let Some((_, shifted)) = key.and_then(|k| self.legends[0].chars(k)) {
                    c = shifted;
                }
            }
            modifiers.remove(KeyModifiers::SHIFT);
        }
        CtKeyEvent {
            code: CtKeyCode::Char(c),
            modifiers,
            ..*event
        }
    }

    /// The US letter on the key that types `c`, a letter of another script.
    ///
    /// The layouts set come first: the same letter is on another key of a
    /// Russian, a Bulgarian and a Serbian keyboard.
    fn us_letter(&self, c: char) -> Option<char> {
        self.legends
            .iter()
            .copied()
            .chain(Legend::known())
            .find_map(|l| l.key_for_char(c, None))
            .and_then(|key| Legend::us().chars(key))
            .map(|(plain, _)| plain)
    }

    /// The keys of a command keystroke's character, for telling it from test
    /// input: like [`TerminalKeys::key_for`], but for any script.
    pub fn command_keycode(&self, event: &CtKeyEvent) -> Option<KeyCode> {
        self.key_for(event)
            .or_else(|| self.key_for(&self.command_key(event)))
    }

    /// Work out which keys a plain press of which can be told: feed the
    /// mapping what each key sends.
    fn update_reportable(&mut self) {
        let kind = self.kind;
        let legend = self.legends[0];
        let named = named_events(kind);
        let mut keys: Vec<KeyCode> = named.iter().filter_map(|e| named_key(kind, e)).collect();
        keys.extend(Legend::typing_keys().filter(|key| {
            let Some(c) = plain_press(kind, legend, *key) else {
                return false;
            };
            let known = match self.stray {
                None => true,
                Some(stray) => c.is_ascii_alphabetic() && !is_other_script(stray),
            };
            known && place(kind, legend, c, KeyModifiers::NONE).key == Some(*key)
        }));
        self.reportable = keys;
    }
}

/// Where a character is on a layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    /// The key it came from
    key: Option<KeyCode>,
    /// The character shows that this is not the layout in use
    foreign: bool,
}

/// Trace the character `c`, typed with `modifiers`, to its key on `legend`.
fn place(kind: TerminalKind, legend: &Legend, c: char, modifiers: KeyModifiers) -> Place {
    let shift = modifiers.contains(KeyModifiers::SHIFT);
    let altgr = modifiers.contains(ALTGR);
    let us = legend == Legend::us();
    let letter = c.is_alphabetic();
    // A letter's case says which level it is on whatever Shift does: Caps
    // Lock types capitals too
    let level = match kind {
        TerminalKind::Kitty => Some(false),
        _ if letter => Some(c.is_uppercase()),
        TerminalKind::Console => Some(shift),
        TerminalKind::PressOnly => None,
    };
    let Some(key) = legend.key_for_char(c, level) else {
        // The US layout has nothing on AltGr, and no letters but its own.
        // Elsewhere AltGr types symbols the tables do not have. (Next to the
        // 1 of Apple's ISO keyboards a US layout types these two.)
        let apple = matches!(c, '§' | '±');
        return Place {
            key: None,
            foreign: (us && !apple) || (letter && !altgr),
        };
    };
    // A character of the Shift level without Shift is on another key, unless
    // Caps Lock (which shifts the digits of French keyboards, but no symbol
    // on a US one) or AltGr can be behind it
    let plain = legend
        .chars(key)
        .is_some_and(|(plain, _)| plain == c || plain.to_lowercase().eq(c.to_lowercase()));
    let bare = match kind {
        TerminalKind::Kitty => !plain && !shift,
        // There the extra key of an ISO keyboard types a backslash
        TerminalKind::Console => us && !letter && !shift && (!plain || c == '<'),
        TerminalKind::PressOnly => false,
    };
    Place {
        key: (!bare || altgr).then_some(key),
        foreign: bare,
    }
}

/// The character a terminal of `kind` gets for a plain press of `key`.
fn plain_press(kind: TerminalKind, legend: &Legend, key: KeyCode) -> Option<char> {
    let (c, _) = legend.chars(key)?;
    let grave_key = key == KeyCode(41);
    match c {
        // Dead keys wait for the next key and then type one character with
        // it, so they never arrive themselves. The tables show them as the
        // accent: these are live nowhere, or only on the keys named.
        '´' | '¨' | '¸' | 'ˇ' | '~' | '°' => None,
        '^' if legend.id() != "jp" => None,
        '`' if !grave_key || legend.id() == "mk" => None,
        // The key left of the 1 of a Japanese keyboard switches the input mode
        '半' | ' ' => None,
        '<' if kind == TerminalKind::Console && legend == Legend::us() => Some('\\'),
        '¥' if kind == TerminalKind::Console => Some('\\'),
        c => Some(c),
    }
}

/// Whether a character is a letter of a script other than Latin, whose
/// keyboards have the US letters printed on the keys as well.
pub(crate) fn is_other_script(c: char) -> bool {
    c >= '\u{370}' && c.is_alphabetic() && !('\u{1E00}'..='\u{1EFF}').contains(&c)
}

/// Whether an event with a character names the key itself rather than what it
/// types.
fn names_a_key(kind: TerminalKind, event: &CtKeyEvent) -> bool {
    event.code == CtKeyCode::Char(' ')
        || (kind == TerminalKind::Kitty && event.state.contains(KeyEventState::KEYPAD))
        || is_backspace(kind, event)
}

/// Whether the event is a Backspace key that sends ^H, as some terminals are
/// set up (PuTTY, xterm by configuration): the byte of Ctrl+H.
fn is_backspace(kind: TerminalKind, event: &CtKeyEvent) -> bool {
    kind == TerminalKind::PressOnly
        && event.code == CtKeyCode::Char('h')
        && event.modifiers == KeyModifiers::CONTROL
}

/// The key of an event that names it, whatever the layout.
fn named_key(kind: TerminalKind, event: &CtKeyEvent) -> Option<KeyCode> {
    if is_backspace(kind, event) {
        return Some(KeyCode(14));
    }
    let special = match kind {
        TerminalKind::Kitty if event.state.contains(KeyEventState::KEYPAD) => {
            keypad_key(event.code)
        }
        TerminalKind::Kitty => high_function_key(event.code).or_else(|| media_key(event.code)),
        TerminalKind::Console => high_function_key(event.code),
        // Legacy terminals number the function keys from F13 differently, and
        // some send one of them for the Menu key
        TerminalKind::PressOnly => None,
    };
    special.or_else(|| Some(crossterm_to_keycode(event.code)).filter(|k| k.0 != 0))
}

fn high_function_key(code: CtKeyCode) -> Option<KeyCode> {
    match code {
        CtKeyCode::F(n @ 13..=24) => Some(KeyCode(170 + u16::from(n))),
        _ => None,
    }
}

/// The keys of the numeric keypad, with NumLock on or off.
fn keypad_key(code: CtKeyCode) -> Option<KeyCode> {
    Some(KeyCode(match code {
        CtKeyCode::Char('0') | CtKeyCode::Insert => 82,
        CtKeyCode::Char('1') | CtKeyCode::End => 79,
        CtKeyCode::Char('2') | CtKeyCode::Down => 80,
        CtKeyCode::Char('3') | CtKeyCode::PageDown => 81,
        CtKeyCode::Char('4') | CtKeyCode::Left => 75,
        CtKeyCode::Char('5') | CtKeyCode::KeypadBegin => 76,
        CtKeyCode::Char('6') | CtKeyCode::Right => 77,
        CtKeyCode::Char('7') | CtKeyCode::Home => 71,
        CtKeyCode::Char('8') | CtKeyCode::Up => 72,
        CtKeyCode::Char('9') | CtKeyCode::PageUp => 73,
        CtKeyCode::Char('.') | CtKeyCode::Delete => 83,
        CtKeyCode::Char('/') => 98,
        CtKeyCode::Char('*') => 55,
        CtKeyCode::Char('-') => 74,
        CtKeyCode::Char('+') => 78,
        CtKeyCode::Char('=') => 117,
        CtKeyCode::Char(',') => 121,
        CtKeyCode::Enter => 96,
        _ => return None,
    }))
}

fn media_key(code: CtKeyCode) -> Option<KeyCode> {
    let CtKeyCode::Media(media) = code else {
        return None;
    };
    Some(KeyCode(match media {
        MediaKeyCode::MuteVolume => 113,
        MediaKeyCode::LowerVolume => 114,
        MediaKeyCode::RaiseVolume => 115,
        MediaKeyCode::TrackNext => 163,
        MediaKeyCode::PlayPause => 164,
        MediaKeyCode::TrackPrevious => 165,
        MediaKeyCode::Stop => 166,
        MediaKeyCode::Record => 167,
        MediaKeyCode::Rewind => 168,
        MediaKeyCode::Pause => 201,
        MediaKeyCode::Play => 207,
        MediaKeyCode::FastForward => 208,
        MediaKeyCode::Reverse => return None,
    }))
}

/// What a terminal of `kind` sends for the keys it names.
fn named_events(kind: TerminalKind) -> Vec<CtKeyEvent> {
    use CtKeyCode as Ct;
    use ModifierKeyCode as Mk;
    let mut codes = vec![
        Ct::Char(' '),
        Ct::Esc,
        Ct::Backspace,
        Ct::Tab,
        Ct::Enter,
        Ct::Up,
        Ct::Down,
        Ct::Left,
        Ct::Right,
        Ct::Home,
        Ct::End,
        Ct::PageUp,
        Ct::PageDown,
        Ct::Insert,
        Ct::Delete,
    ];
    let last = if kind == TerminalKind::PressOnly {
        12
    } else {
        24
    };
    codes.extend((1..=last).map(Ct::F));
    if kind == TerminalKind::Kitty {
        codes.extend([
            Ct::CapsLock,
            Ct::NumLock,
            Ct::ScrollLock,
            Ct::PrintScreen,
            Ct::Pause,
            Ct::Menu,
        ]);
        codes.extend(
            [
                Mk::LeftShift,
                Mk::RightShift,
                Mk::LeftControl,
                Mk::RightControl,
                Mk::LeftAlt,
                Mk::RightAlt,
                Mk::LeftSuper,
                Mk::RightSuper,
            ]
            .map(Ct::Modifier),
        );
        codes.extend(
            [
                MediaKeyCode::Play,
                MediaKeyCode::Pause,
                MediaKeyCode::PlayPause,
                MediaKeyCode::Stop,
                MediaKeyCode::FastForward,
                MediaKeyCode::Rewind,
                MediaKeyCode::TrackNext,
                MediaKeyCode::TrackPrevious,
                MediaKeyCode::Record,
                MediaKeyCode::LowerVolume,
                MediaKeyCode::RaiseVolume,
                MediaKeyCode::MuteVolume,
            ]
            .map(Ct::Media),
        );
    }
    let mut events: Vec<CtKeyEvent> = codes
        .into_iter()
        .map(|code| CtKeyEvent::new(code, KeyModifiers::NONE))
        .collect();
    if kind == TerminalKind::Kitty {
        events.extend(
            "0123456789./*-+=,"
                .chars()
                .map(Ct::Char)
                .chain([Ct::Enter])
                .map(|code| CtKeyEvent {
                    state: KeyEventState::KEYPAD,
                    ..CtKeyEvent::new(code, KeyModifiers::NONE)
                }),
        );
    }
    events
}

/// Convert a crossterm KeyCode to an evdev-compatible KeyCode, by the US
/// layout and without the rest of the event (see [`TerminalKeys::key_for`]).
pub fn crossterm_to_keycode(ct: CtKeyCode) -> KeyCode {
    use ModifierKeyCode as Mk;
    KeyCode(match ct {
        CtKeyCode::Char(' ') => 57,
        CtKeyCode::Char(c) => return Legend::us().key_for_char(c, None).unwrap_or(KeyCode(0)),
        CtKeyCode::Esc => 1,
        CtKeyCode::Backspace => 14,
        CtKeyCode::Tab | CtKeyCode::BackTab => 15,
        CtKeyCode::Enter => 28,
        CtKeyCode::CapsLock => 58,
        CtKeyCode::F(n @ 1..=10) => 58 + u16::from(n),
        CtKeyCode::F(11) => 87,
        CtKeyCode::F(12) => 88,
        CtKeyCode::ScrollLock => 70,
        CtKeyCode::Pause => 119,
        CtKeyCode::Insert => 110,
        CtKeyCode::Home => 102,
        CtKeyCode::PageUp => 104,
        CtKeyCode::Delete => 111,
        CtKeyCode::End => 107,
        CtKeyCode::PageDown => 109,
        CtKeyCode::Up => 103,
        CtKeyCode::Left => 105,
        CtKeyCode::Down => 108,
        CtKeyCode::Right => 106,
        CtKeyCode::NumLock => 69,
        CtKeyCode::PrintScreen => 99,
        CtKeyCode::Menu => 127,
        CtKeyCode::KeypadBegin => 76,
        // Modifier keys are only reported by terminals with the kitty
        // keyboard protocol (REPORT_ALL_KEYS_AS_ESCAPE_CODES) enabled.
        CtKeyCode::Modifier(Mk::LeftShift) => 42,
        CtKeyCode::Modifier(Mk::RightShift) => 54,
        CtKeyCode::Modifier(Mk::LeftControl) => 29,
        CtKeyCode::Modifier(Mk::RightControl) => 97,
        CtKeyCode::Modifier(Mk::LeftAlt) => 56,
        CtKeyCode::Modifier(Mk::RightAlt | Mk::IsoLevel3Shift) => 100,
        CtKeyCode::Modifier(Mk::LeftSuper | Mk::LeftMeta | Mk::LeftHyper) => 125,
        CtKeyCode::Modifier(Mk::RightSuper | Mk::RightMeta | Mk::RightHyper) => 126,
        _ => 0,
    })
}

#[cfg(test)]
mod tests {
    use super::TerminalKind::{Console, Kitty, PressOnly};
    use super::*;

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

    fn typed(c: char, modifiers: KeyModifiers) -> CtKeyEvent {
        CtKeyEvent::new(CtKeyCode::Char(c), modifiers)
    }

    fn legends(ids: &[&str]) -> Vec<&'static Legend> {
        ids.iter().map(|id| Legend::for_xkb(id).unwrap()).collect()
    }

    fn keys(kind: TerminalKind, ids: &[&str]) -> TerminalKeys {
        TerminalKeys::new(kind, &legends(ids))
    }

    /// Type characters as a terminal without Shift reporting sends them
    fn type_plain(keys: &mut TerminalKeys, text: &str) {
        for c in text.chars() {
            keys.note_press(&typed(c, NONE), false);
        }
    }

    #[test]
    fn a_character_is_traced_on_the_layout_and_in_the_way_of_the_terminal() {
        // (terminal, layout, character, modifiers, key)
        for (kind, layout, c, modifiers, key) in [
            // Shift+2 on a German keyboard, Shift+ß, and the ISO key
            (PressOnly, "de", '"', NONE, Some(3)),
            (PressOnly, "de", '?', NONE, Some(12)),
            (PressOnly, "de", '<', NONE, Some(86)),
            (Kitty, "de", '2', SHIFT, Some(3)),
            (Kitty, "de", '#', NONE, Some(43)),
            (Console, "de", '"', SHIFT, Some(3)),
            // AltGr+Q
            (PressOnly, "de", '@', NONE, None),
            (Console, "de", '@', ALTGR, None),
            // The digits of a French keyboard are on the Shift level
            (PressOnly, "fr", '1', NONE, Some(2)),
            (PressOnly, "fr", '&', NONE, Some(2)),
            (Kitty, "fr", '&', SHIFT, Some(2)),
            (Console, "fr", '1', SHIFT, Some(2)),
            // Caps Lock shifts them too
            (Console, "fr", '1', NONE, Some(2)),
            (PressOnly, "fr", 'M', SHIFT, Some(39)),
            // Turkish dotless and dotted i are two keys
            (PressOnly, "tr", 'I', SHIFT, Some(23)),
            (Console, "tr", 'I', NONE, Some(23)),
            (PressOnly, "tr", 'i', NONE, Some(40)),
            (PressOnly, "ru", 'ф', NONE, Some(30)),
            // US: '<' is Shift+Comma, or a key of its own where the terminal
            // names the key; Windows types a backslash there
            (PressOnly, "us", '<', NONE, Some(51)),
            (Kitty, "us", '<', NONE, Some(86)),
            (Kitty, "us", ',', SHIFT, Some(51)),
            (Console, "us", '<', SHIFT, Some(51)),
            (Console, "us", '<', NONE, None),
            // A bare '#' or '&' is no US Shift chord if Shift is reported
            (PressOnly, "us", '#', NONE, Some(4)),
            (Kitty, "us", '#', NONE, None),
            (Console, "us", '&', NONE, None),
            (Console, "us", '&', SHIFT, Some(8)),
        ] {
            assert_eq!(
                keys(kind, &[layout])
                    .key_for(&typed(c, modifiers))
                    .map(|k| k.0),
                key,
                "{kind:?} {layout} {c:?} {modifiers:?}"
            );
        }
    }

    #[test]
    fn numpad_function_and_media_keys_are_told_only_where_the_terminal_does() {
        let numpad = |c| CtKeyEvent {
            state: KeyEventState::KEYPAD | KeyEventState::NUM_LOCK,
            ..typed(c, NONE)
        };
        let key = |kind, event: &CtKeyEvent| keys(kind, &["us"]).key_for(event).map(|k| k.0);
        assert_eq!(key(Kitty, &numpad('0')), Some(82));
        assert_eq!(key(Kitty, &numpad('/')), Some(98));
        assert_eq!(key(Kitty, &typed('0', NONE)), Some(11));
        // NumLock off
        let home = CtKeyEvent {
            state: KeyEventState::KEYPAD,
            ..CtKeyEvent::new(CtKeyCode::Home, NONE)
        };
        assert_eq!(key(Kitty, &home), Some(71));
        assert_eq!(
            key(Kitty, &CtKeyEvent::new(CtKeyCode::Home, NONE)),
            Some(102)
        );

        let f = |n| CtKeyEvent::new(CtKeyCode::F(n), NONE);
        assert_eq!(key(Kitty, &f(24)), Some(194));
        assert_eq!(key(Console, &f(13)), Some(183));
        // There F14 may be the Menu key
        assert_eq!(key(PressOnly, &f(14)), None);
        let mute = CtKeyEvent::new(CtKeyCode::Media(MediaKeyCode::MuteVolume), NONE);
        assert_eq!(key(Kitty, &mute), Some(113));

        for k in [82, 96, 98, 183, 113, 42, 58, 69] {
            let can = |kind| keys(kind, &["us"]).can_report(KeyCode(k));
            assert!(can(Kitty), "{k}");
            assert!(!can(PressOnly), "{k}");
            assert_eq!(can(Console), k == 183, "{k}");
        }
    }

    #[test]
    fn a_backspace_that_sends_ctrl_h_is_told_from_the_letter() {
        let ctrl_h = typed('h', KeyModifiers::CONTROL);
        assert_eq!(keys(PressOnly, &["us"]).key_for(&ctrl_h), Some(KeyCode(14)));
        // Those that name the key mean the letter
        assert_eq!(keys(Kitty, &["us"]).key_for(&ctrl_h), Some(KeyCode(35)));
    }

    #[test]
    fn what_can_be_checked_is_what_a_plain_press_is_traced_to() {
        for legend in Legend::known() {
            for kind in [Kitty, Console, PressOnly] {
                let keys = TerminalKeys::new(kind, &[legend]);
                for key in Legend::typing_keys() {
                    let traced =
                        plain_press(kind, legend, key).and_then(|c| keys.key_for(&typed(c, NONE)));
                    assert_eq!(
                        keys.can_report(key),
                        traced == Some(key),
                        "{} {kind:?} {key:?}",
                        legend.name
                    );
                }
            }
        }
    }

    #[test]
    fn each_layout_has_its_own_checkable_keys() {
        let not_checkable = |kind, id: &str| -> Vec<u16> {
            let keys = keys(kind, &[id]);
            Legend::typing_keys()
                .filter(|k| !keys.can_report(*k))
                .map(|k| k.0)
                .collect()
        };
        // Only an ISO keyboard has key 86, and only Japanese and Brazilian
        // ones 89 and 124
        assert_eq!(not_checkable(PressOnly, "us"), [86, 89, 124]);
        assert_eq!(not_checkable(Console, "us"), [86, 89, 124]);
        assert_eq!(not_checkable(Kitty, "us"), [89, 124]);
        // ^ and ´ are dead keys: they type nothing until the next key
        assert_eq!(not_checkable(PressOnly, "de"), [41, 13, 89, 124]);
        assert_eq!(not_checkable(Kitty, "fr"), [26, 89, 124]);
        assert_eq!(not_checkable(Kitty, "gb"), [89, 124]);
        assert_eq!(not_checkable(Kitty, "ru"), [89, 124]);
        assert_eq!(not_checkable(Kitty, "br"), [26, 40, 124]);
        assert_eq!(not_checkable(Kitty, "jp"), [41]);
    }

    #[test]
    fn a_character_the_layout_lacks_leaves_only_the_letters() {
        // An AZERTY keyboard typed into an SSH session on a US machine: the
        // digits row types '&é"', and 'é' is on no US key
        let mut keys = keys(PressOnly, &["us"]);
        type_plain(&mut keys, "&");
        assert!(keys.stray_char().is_none());
        type_plain(&mut keys, "é\"a");
        assert!(keys.stray_char().is_some());
        for (key, checkable) in [(2, false), (12, false), (39, false), (30, true), (57, true)] {
            assert_eq!(keys.can_report(KeyCode(key)), checkable, "{key}");
        }
        assert_eq!(keys.unplaced(), (vec!['é'], 1));

        // The user then says that it is a French keyboard: what was typed
        // falls into place
        keys.set_legends(&legends(&["fr"]));
        assert!(keys.stray_char().is_none());
        assert_eq!(keys.unplaced(), (vec![], 0));
        assert_eq!(keys.typed_keys(), [2, 3, 4, 16].map(KeyCode));
        assert!(keys.can_report(KeyCode(2)));

        // A new run starts from what is configured
        type_plain(&mut keys, "ü");
        assert!(keys.stray_char().is_some());
        keys.start_over();
        assert!(keys.stray_char().is_none());
        assert_eq!(keys.unplaced(), (vec![], 0));
    }

    #[test]
    fn a_us_layout_is_disproved_by_symbols_too_where_shift_is_reported() {
        for kind in [Kitty, Console] {
            let mut keys = keys(kind, &["us"]);
            type_plain(&mut keys, "a1-");
            assert!(keys.stray_char().is_none());
            type_plain(&mut keys, "+");
            assert!(keys.stray_char().is_some(), "{kind:?}");
            assert_eq!(keys.unplaced(), (vec!['+'], 1));
        }
        // Without Shift reporting it may be Shift+=
        let mut keys = keys(PressOnly, &["us"]);
        type_plain(&mut keys, "+@");
        assert!(keys.stray_char().is_none());
        // Next to the 1 of a US ISO keyboard from Apple
        type_plain(&mut keys, "§");
        assert!(keys.stray_char().is_none());
        assert_eq!(keys.unplaced(), (vec!['§'], 1));
    }

    #[test]
    fn altgr_characters_do_not_disprove_a_layout_that_has_them() {
        for (kind, modifiers) in [(PressOnly, NONE), (Console, ALTGR)] {
            let mut keys = keys(kind, &["de", "us"]);
            for c in ['€', '@'] {
                keys.note_press(&typed(c, modifiers), false);
            }
            assert!(keys.stray_char().is_none(), "{kind:?}");
            assert_eq!(keys.unplaced().0[0], '€');
            assert!(keys.can_report(KeyCode(12)));
        }
    }

    #[test]
    fn the_layout_in_use_is_learned_from_what_only_it_types() {
        let mut keys = keys(PressOnly, &["us", "de", "ru"]);
        type_plain(&mut keys, "-");
        assert_eq!(keys.typed_keys(), [KeyCode(12)]);
        type_plain(&mut keys, "ö");
        assert_eq!(keys.legend().name, "German");
        assert_eq!(keys.typed_keys(), [KeyCode(53), KeyCode(39)]);
        assert!(keys.can_report(KeyCode(86)));
        assert!(keys.unplaced().0.is_empty());
        type_plain(&mut keys, "ф");
        assert_eq!(keys.legend().name, "Russian");
        type_plain(&mut keys, "[");
        assert_eq!(keys.legend().name, "US");
        // Ctrl chords do not say which layout is in use
        keys.note_press(&typed('ф', KeyModifiers::CONTROL), false);
        assert_eq!(keys.legend().name, "US");
    }

    #[test]
    fn no_letter_can_be_checked_in_another_script_until_it_is_switched_back() {
        let mut keys = keys(Kitty, &["us"]);
        type_plain(&mut keys, "фыва");
        assert!(!keys.can_report(KeyCode(30)));
        assert!(!keys.can_report(KeyCode(2)));
        assert!(keys.can_report(KeyCode(28)));
        assert_eq!(keys.unplaced(), (vec!['ф', 'ы', 'в', 'а'], 4));
        type_plain(&mut keys, "a");
        assert!(keys.stray_char().is_none());
        assert!(keys.can_report(KeyCode(30)));
        // A Cyrillic layout alone still has a Latin one to switch to
        let mut keys = super::TerminalKeys::new(Kitty, &legends(&["ru"]));
        type_plain(&mut keys, "фa");
        assert_eq!(keys.legend().name, "US");
        assert_eq!(keys.unplaced(), (vec![], 0));
    }

    #[test]
    fn command_keys_are_found_on_any_layout() {
        let command = |kind, ids: &[&str], c, modifiers| {
            let key = keys(kind, ids).command_key(&typed(c, modifiers));
            (key.code, key.modifiers)
        };
        let ctrl = KeyModifiers::CONTROL;
        let ch = CtKeyCode::Char;
        // Ctrl+C by position, on the layout set or a common one of the script
        assert_eq!(command(Kitty, &["ru"], 'с', ctrl), (ch('c'), ctrl));
        assert_eq!(command(Kitty, &["us"], 'с', ctrl), (ch('c'), ctrl));
        assert_eq!(command(Kitty, &["rs"], 'ц', ctrl), (ch('c'), ctrl));
        assert_eq!(command(Kitty, &["gr"], 'ψ', ctrl), (ch('c'), ctrl));
        assert_eq!(command(Kitty, &["us"], 'ב', ctrl), (ch('c'), ctrl));
        // Shift+A
        assert_eq!(command(Kitty, &["ru"], 'ф', SHIFT), (ch('A'), SHIFT));
        assert_eq!(command(PressOnly, &["ru"], 'Ф', SHIFT), (ch('A'), SHIFT));
        assert_eq!(command(Kitty, &["us"], 'a', SHIFT), (ch('A'), SHIFT));
        // '1' and '?' are typed with Shift on other keys
        assert_eq!(command(Kitty, &["fr"], '&', SHIFT), (ch('1'), NONE));
        assert_eq!(command(Kitty, &["de"], 'ß', SHIFT), (ch('?'), NONE));
        assert_eq!(command(Kitty, &["us"], '/', SHIFT), (ch('?'), NONE));
        assert_eq!(command(Console, &["de"], '/', SHIFT), (ch('/'), NONE));
        // Windows reports Shift, so Caps Lock does not matter
        assert_eq!(command(Console, &["us"], 'R', NONE), (ch('r'), NONE));
        assert_eq!(command(Console, &["us"], 'r', SHIFT), (ch('R'), SHIFT));
        // Letters of Latin layouts are no commands
        for c in ['é', 'ß', 'ü', 'ñ', '€'] {
            assert_eq!(command(Kitty, &["de"], c, NONE), (ch(c), NONE));
        }
    }

    #[test]
    fn caps_lock_shows_in_the_letters() {
        let caps_after = |kind, text: &str, shift: bool| {
            let mut keys = keys(kind, &["us"]);
            for c in text.chars() {
                let modifiers = if shift { SHIFT } else { NONE };
                keys.note_caps_lock(&typed(c, modifiers));
            }
            keys.caps_lock()
        };
        // A capital without Shift, or a small letter with it
        assert!(caps_after(Console, "A", false));
        assert!(caps_after(Console, "a", true));
        assert!(!caps_after(Console, "A", true));
        assert!(!caps_after(Console, "Aa", false));
        // Capitals look the same either way: several keys in a row tell
        assert!(!caps_after(PressOnly, "R", true));
        assert!(!caps_after(PressOnly, "RRRR", true));
        assert!(caps_after(PressOnly, "ASD", true));
        assert!(caps_after(PressOnly, "AS1DF", true));
        assert!(!caps_after(PressOnly, "ASDf", true));

        let mut keys = keys(Kitty, &["us"]);
        let enter = CtKeyEvent::new(CtKeyCode::Enter, NONE);
        keys.note_caps_lock(&CtKeyEvent {
            state: KeyEventState::CAPS_LOCK,
            ..enter
        });
        assert!(keys.caps_lock());
        keys.note_caps_lock(&enter);
        assert!(!keys.caps_lock());
    }
}
