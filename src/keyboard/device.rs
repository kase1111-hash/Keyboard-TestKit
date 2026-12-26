//! Which keyboard is being tested, and how it is connected
//!
//! What a result means depends on the connection: a radio stall can look
//! like switch chatter, a laptop's own keyboard has no USB polling rate, and
//! a remapper's virtual keyboard says nothing about the switches behind it.
//! It also depends on the path the keys take: over SSH they arrive through
//! the terminal while the devices of this computer hear nothing (see
//! [`InputPath`] and [`SourceWatch`]).

use super::KeyCode;
use crossterm::event::KeyCode as CtKeyCode;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::time::{Duration, Instant};

/// How a keyboard is connected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Link {
    /// USB cable
    Usb,
    /// Bluetooth
    Bluetooth,
    /// 2.4 GHz radio through a USB receiver
    Receiver,
    /// Built in, or PS/2: the i8042 controller, I2C or SPI
    Internal,
    /// A software keyboard: a remapper such as keyd or kanata, or a remote
    /// desktop
    Virtual,
    /// Not known (terminal input, or the device does not say)
    #[default]
    Unknown,
}

impl Link {
    /// Name shown in the UI and in reports.
    pub fn name(self) -> &'static str {
        match self {
            Self::Usb => "USB",
            Self::Bluetooth => "Bluetooth",
            Self::Receiver => "2.4 GHz receiver",
            Self::Internal => "built-in or PS/2",
            Self::Virtual => "virtual",
            Self::Unknown => "unknown connection",
        }
    }

    /// Whether keystrokes travel by radio.
    pub fn is_wireless(self) -> bool {
        matches!(self, Self::Bluetooth | Self::Receiver)
    }
}

/// A physical keyboard. One keyboard often has several input devices (keys,
/// media keys, NKRO reports), which share an id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyboardId {
    /// Product name as the system gives it
    pub name: String,
    pub link: Link,
    /// USB or Bluetooth vendor and product id; 0 if there is none
    pub vendor: u16,
    pub product: u16,
}

impl fmt::Display for KeyboardId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}", self.name, self.link.name())?;
        if self.vendor != 0 {
            write!(f, ", {:04x}:{:04x}", self.vendor, self.product)?;
        }
        write!(f, ")")
    }
}

/// How much of the input came from a keyboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyboardUse {
    pub id: KeyboardId,
    /// Key presses since the tests were last reset
    pub presses: u64,
}

impl KeyboardUse {
    /// "1 press", "61 presses".
    pub fn count(&self) -> String {
        match self.presses {
            1 => "1 press".to_string(),
            n => format!("{n} presses"),
        }
    }
}

/// The keyboard most presses came from, the one typed on first if several
/// had as many.
pub fn main_keyboard(keyboards: &[KeyboardUse]) -> Option<&KeyboardUse> {
    keyboards.iter().rev().max_by_key(|k| k.presses)
}

/// A key that went down, and the keyboard it is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeySource {
    pub keyboard: KeyboardId,
    pub key: KeyCode,
    pub at: Instant,
    pub kind: PressKind,
}

/// What a [`KeySource`] tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressKind {
    /// The key was pressed
    Pressed,
    /// The key was pressed while another keyboard held the same key, so the
    /// tests see no new press
    AlsoHeldElsewhere,
    /// The key was already down when the keyboard was opened
    FoundDown,
}

/// Why keys are read from the terminal and not from the keyboard's device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoRawInput {
    /// The keyboard's device may not be read
    PermissionDenied {
        /// Not even by root, which this program runs as
        root: bool,
    },
    /// The system has no input devices at all: a container, WSL, some VMs
    NoInputDevices,
    /// There are input devices, but no keyboard among them
    NoKeyboard,
    /// Devices are read, but what is typed only reaches the terminal
    OnlyTerminal,
}

impl NoRawInput {
    /// Short reason, for the status line and the Dashboard.
    pub fn reason(self) -> &'static str {
        match self {
            Self::PermissionDenied { root: false } => "the keyboard is not readable without sudo",
            Self::PermissionDenied { root: true } => "access to the keyboard is blocked here",
            Self::NoInputDevices => "this system has no keyboard devices",
            Self::NoKeyboard => "no keyboard is attached to this computer",
            Self::OnlyTerminal => "you are not typing on a keyboard of this computer",
        }
    }
}

/// What is known about the way keys take to this program, besides the keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputPath {
    /// The keyboards that are read
    pub attached: Vec<KeyboardId>,
    /// Devices read for their media, brightness and vendor keys only
    pub hotkey_devices: Vec<String>,
    /// Keyboards that may not be read
    pub unreadable: Vec<String>,
    /// Keyboards another program has taken for itself
    pub grabbed: Vec<String>,
    /// Why no keyboard is read (Linux; `None` elsewhere)
    pub no_raw_input: Option<NoRawInput>,
    /// The terminal is on another computer (SSH)
    pub remote: bool,
    /// The terminal is tmux or screen, which hide key releases
    pub multiplexer: bool,
    /// Which keyboard each key that is down is on
    pub held_on: HashMap<KeyCode, String>,
    /// The keyboard under test: the one most presses of the auto test's sweep
    /// came from, without a sweep of its other steps, without those of all
    /// typing (see [`InputPath::main_keyboard`])
    pub tested: Option<KeyboardId>,
    /// Keys pressed on some keyboard, but not on the one under test: on
    /// another half of it, or in the sweep on any
    pub elsewhere: Vec<KeyCode>,
    /// Keys pressed only on keyboards that had no part in the sweep, which
    /// says nothing about the one under test
    pub foreign: HashSet<KeyCode>,
    /// Presses on those keyboards outside the sweep, of any key
    pub foreign_presses: HashMap<KeyCode, u32>,
    /// Keyboards that only gave commands in the run (Ctrl+N), beside the one
    /// under test
    pub commanding: Vec<KeyboardId>,
    /// Presses on each keyboard since the auto test ended
    pub after_run: Vec<KeyboardUse>,
    /// The latest press of the sweep on the keyboard under test or a part of
    /// it, not on one that only a few keys were tried on
    pub sweep_last_press: Option<(KeyCode, Instant)>,
    /// When a key was last pressed on the same, or first after the sweep
    pub last_press: Option<Instant>,
}

impl InputPath {
    /// The keyboard under test among `keyboards`: once the sweep has shown
    /// which one that is it stays, whatever is typed on another one later.
    pub fn main_keyboard<'a>(&self, keyboards: &'a [KeyboardUse]) -> Option<&'a KeyboardUse> {
        self.tested
            .as_ref()
            .and_then(|id| keyboards.iter().find(|k| k.id == *id))
            .or_else(|| main_keyboard(keyboards))
    }

    /// What the environment says about the terminal.
    pub fn detect() -> Self {
        let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
        let term = std::env::var("TERM").unwrap_or_default();
        Self {
            remote: ["SSH_CONNECTION", "SSH_TTY", "SSH_CLIENT"]
                .into_iter()
                .any(set)
                || started_by_ssh(),
            multiplexer: set("TMUX")
                || set("STY")
                || term.starts_with("tmux")
                || term.starts_with("screen"),
            ..Self::default()
        }
    }

    /// Why keys are read from the terminal, in short (Linux).
    pub fn reason(&self) -> Option<&'static str> {
        self.no_raw_input.map(|reason| {
            if self.remote {
                "you are connected over SSH"
            } else {
                reason.reason()
            }
        })
    }

    /// How to have the keyboard read directly (Linux).
    pub fn raw_input_advice(&self) -> &'static str {
        match self.no_raw_input {
            Some(NoRawInput::OnlyTerminal) => {
                "Run this program on the computer the keyboard is plugged into."
            }
            _ if self.remote => {
                "You are connected over SSH: run this program on the computer the keyboard \
                 is plugged into."
            }
            Some(NoRawInput::PermissionDenied { root: true }) => {
                "This container or sandbox blocks access to the keyboard, even for root: run \
                 this program outside it."
            }
            Some(NoRawInput::NoInputDevices) => {
                "This system has no keyboard devices (a container, WSL or a VM): run this \
                 program on the computer itself; on Windows, use its Windows version."
            }
            Some(NoRawInput::NoKeyboard) => {
                "No keyboard is attached to this computer. One that is plugged in is read \
                 as soon as you type on it."
            }
            Some(NoRawInput::PermissionDenied { root: false }) | None => {
                "Run with sudo (or add your user to the 'input' group) so that the keyboard \
                 is read directly."
            }
        }
    }

    /// How to have the terminal report key releases and modifier keys.
    pub fn release_advice(&self) -> &'static str {
        if self.multiplexer {
            "tmux and screen hide key releases and modifier keys: run this program outside \
             them, in a terminal with the kitty keyboard protocol (kitty, foot, Ghostty, \
             Alacritty 0.13+, or WezTerm with enable_kitty_keyboard = true)."
        } else {
            "A terminal with the kitty keyboard protocol (kitty, foot, Ghostty, Alacritty \
             0.13+, or WezTerm with enable_kitty_keyboard = true) reports key releases and \
             modifier keys."
        }
    }

    /// Keyboards that send nothing here, and why: for when no key arrives.
    pub fn silent_keyboards(&self) -> Option<String> {
        let mut notes = Vec::new();
        if !self.grabbed.is_empty() {
            notes.push(format!(
                "{}: in use by another program (a key remapper?), stop it to test the keyboard.",
                self.grabbed.join(", ")
            ));
        }
        if !self.unreadable.is_empty() {
            notes.push(format!(
                "{}: may not be read, run with sudo to test it.",
                self.unreadable.join(", ")
            ));
        }
        (!notes.is_empty()).then(|| notes.join(" "))
    }
}

/// Whether an SSH server started this program. `sudo` drops the variables
/// that say so, but the processes above still show it.
fn started_by_ssh() -> bool {
    #[cfg(target_os = "linux")]
    {
        let mut pid = std::process::id();
        // Far more levels than a login shell, sudo and a script need
        for _ in 0..32 {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            match parse_stat(&stat) {
                Some((name, _)) if name.starts_with("sshd") || name == "mosh-server" => {
                    return true
                }
                Some((_, parent)) if parent > 1 => pid = parent,
                _ => return false,
            }
        }
    }
    false
}

/// The name and the parent of a process, from its `/proc/<pid>/stat`.
#[cfg(any(target_os = "linux", test))]
fn parse_stat(stat: &str) -> Option<(&str, u32)> {
    // The name is in parentheses and may itself hold spaces and parentheses
    let name = stat.get(stat.find('(')? + 1..stat.rfind(')')?)?;
    let parent = stat[stat.rfind(')')? + 1..].split_whitespace().nth(1)?;
    Some((name, parent.parse().ok()?))
}

/// How many different keys must come one way only before that is taken for
/// the way the user types. The virtual-key check types three on its own.
const TELLING_KEYS: usize = 5;
/// A key the devices reported this recently shows that the user is typing on
/// one of them: the terminal's copies of its keys may lag behind.
const DEVICES_QUIET: Duration = Duration::from_secs(2);
/// How long the device's copy of a key may take to be read after the
/// terminal's: a few frames.
const DEVICE_LAG: Duration = Duration::from_millis(300);
/// Characters arriving closer together than this are pasted, not typed.
const PASTE_GAP: Duration = Duration::from_millis(5);
/// Keys on the devices further apart than this are not one go at typing.
const TYPING_GAP: Duration = Duration::from_secs(10);

/// Tells which way the user types: on a keyboard that is read directly, or
/// on something only the terminal hears (over SSH, a remote desktop or a
/// software KVM, on an on-screen keyboard, or on a keyboard that may not be
/// read).
#[derive(Debug, Default)]
pub struct SourceWatch {
    /// Different keys the terminal delivered with the devices silent
    terminal_keys: HashSet<CtKeyCode>,
    /// When the terminal last delivered a key
    last_terminal: Option<Instant>,
    /// Different keys the devices reported
    device_keys: HashSet<KeyCode>,
    /// When a device last reported a key
    last_device: Option<Instant>,
    /// The user was seen typing where only the terminal hears it: one stray
    /// key on a device does not change that
    remote: bool,
}

impl SourceWatch {
    /// The terminal delivered a press of `key`.
    pub fn terminal_press(&mut self, key: CtKeyCode, now: Instant) {
        let since = |t: Option<Instant>| t.map(|t| now.saturating_duration_since(t));
        let pasted = since(self.last_terminal).is_some_and(|gap| gap < PASTE_GAP);
        self.last_terminal = Some(now);
        if !pasted && since(self.last_device).is_none_or(|gap| gap >= DEVICES_QUIET) {
            self.terminal_keys.insert(key);
        }
    }

    /// A device reported a press of `key`.
    pub fn device_press(&mut self, key: KeyCode, now: Instant) {
        if self
            .last_device
            .is_some_and(|t| now.saturating_duration_since(t) > TYPING_GAP)
        {
            self.device_keys.clear();
        }
        self.last_device = Some(now);
        self.device_keys.insert(key);
        self.terminal_keys.clear();
    }

    /// Whether the user types on something the devices do not hear. Ask after
    /// reading the devices.
    pub fn terminal_only(&self, now: Instant) -> bool {
        self.terminal_keys.len() >= TELLING_KEYS
            && self
                .last_terminal
                .is_some_and(|t| now.saturating_duration_since(t) >= DEVICE_LAG)
    }

    /// Whether the user types on a device that is read.
    pub fn on_devices(&self) -> bool {
        self.device_keys.len() >= if self.remote { TELLING_KEYS } else { 1 }
    }

    /// The keys are taken from the terminal (or the devices) from now on.
    pub fn chose(&mut self, terminal: bool) {
        self.remote = terminal;
        self.terminal_keys.clear();
        self.device_keys.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_names_the_keyboard_and_its_connection() {
        let usb = KeyboardId {
            name: "Keychron V3".into(),
            link: Link::Usb,
            vendor: 0x3434,
            product: 0x0331,
        };
        assert_eq!(usb.to_string(), "Keychron V3 (USB, 3434:0331)");
        let laptop = KeyboardId {
            name: "AT Translated Set 2 keyboard".into(),
            link: Link::Internal,
            ..KeyboardId::default()
        };
        assert_eq!(
            laptop.to_string(),
            "AT Translated Set 2 keyboard (built-in or PS/2)"
        );
    }

    /// Type `keys` through the terminal, `gap` apart, starting at `from`.
    fn type_keys(watch: &mut SourceWatch, keys: &str, from: Instant, gap: Duration) -> Instant {
        let mut at = from;
        for c in keys.chars() {
            watch.terminal_press(CtKeyCode::Char(c), at);
            at += gap;
        }
        at
    }

    #[test]
    fn typing_that_no_device_hears_is_noticed() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut watch = SourceWatch::default();
        let end = type_keys(&mut watch, "hell", t0, ms(100));
        // Three different keys: may still be the virtual-key check
        assert!(!watch.terminal_only(end + DEVICE_LAG));
        let end = type_keys(&mut watch, "o wor", end, ms(100));
        // The devices may just not have been read yet
        assert!(!watch.terminal_only(end - ms(50)));
        assert!(watch.terminal_only(end + DEVICE_LAG));
        // They were: the keys come from a keyboard after all
        watch.device_press(KeyCode(30), end + ms(200));
        assert!(!watch.terminal_only(end + DEVICE_LAG));
    }

    #[test]
    fn keys_a_device_reported_are_not_taken_for_terminal_input() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        // Fast typing on a local keyboard through a terminal that lags a
        // second behind
        let mut watch = SourceWatch::default();
        for i in 0..8 {
            watch.device_press(KeyCode(30 + i as u16), t0 + ms(100 * i));
        }
        let end = type_keys(&mut watch, "abcdefgh", t0 + ms(1_000), ms(100));
        assert!(!watch.terminal_only(end + DEVICE_LAG));
        // Holding a key repeats it in the terminal only
        let end = type_keys(&mut watch, &"x".repeat(100), t0 + ms(10_000), ms(33));
        assert!(!watch.terminal_only(end + DEVICE_LAG));
        // Pasted text arrives at once
        let mut watch = SourceWatch::default();
        let end = type_keys(
            &mut watch,
            "a pasted sentence",
            t0,
            Duration::from_micros(80),
        );
        assert!(!watch.terminal_only(end + DEVICE_LAG));
        // Long after the last key of the local keyboard, someone types over
        // the network
        let mut watch = SourceWatch::default();
        watch.device_press(KeyCode(30), t0);
        let end = type_keys(&mut watch, "remote", t0 + ms(60_000), ms(120));
        assert!(watch.terminal_only(end + DEVICE_LAG));
    }

    #[test]
    fn a_stray_key_does_not_end_remote_typing() {
        let t0 = Instant::now();
        let secs = Duration::from_secs;
        // A keyboard plugged in while the terminal was read for lack of one
        let mut watch = SourceWatch::default();
        assert!(!watch.on_devices());
        watch.device_press(KeyCode(30), t0);
        assert!(watch.on_devices());
        // Someone types over SSH; now and then a key goes down on the desk
        watch.chose(true);
        for i in 0..20 {
            watch.device_press(KeyCode(30 + i), t0 + secs(60 * u64::from(i)));
            assert!(!watch.on_devices(), "{i}");
        }
        // Someone sits down at the desk
        for i in 0..5 {
            watch.device_press(KeyCode(30 + i), t0 + secs(5_000 + u64::from(i)));
        }
        assert!(watch.on_devices());
    }

    #[test]
    fn advice_never_sends_the_user_in_circles() {
        let advice = |no_raw_input, remote| {
            InputPath {
                no_raw_input: Some(no_raw_input),
                remote,
                ..InputPath::default()
            }
            .raw_input_advice()
        };
        let denied = |root| NoRawInput::PermissionDenied { root };
        assert!(advice(denied(false), false).contains("sudo"));
        for useless in [
            // Already root
            advice(denied(true), false),
            // Nothing there to read
            advice(NoRawInput::NoInputDevices, false),
            advice(NoRawInput::NoKeyboard, false),
            // Would read the keyboard of the wrong computer
            advice(denied(false), true),
            advice(NoRawInput::OnlyTerminal, false),
        ] {
            assert!(!useless.contains("sudo"), "{useless}");
        }
        let tmux = InputPath {
            multiplexer: true,
            ..InputPath::default()
        };
        assert!(tmux.release_advice().contains("outside"));
    }

    #[test]
    fn the_processes_above_are_read() {
        assert_eq!(
            parse_stat("4242 (sshd-session) S 1200 4242 4242 0 -1"),
            Some(("sshd-session", 1200))
        );
        assert_eq!(
            parse_stat("7 (tmux: server (1)) S 1 7 7"),
            Some(("tmux: server (1)", 1))
        );
        assert_eq!(parse_stat(""), None);
    }
}
