//! Raw evdev-based keyboard listener for Linux
//!
//! This module provides raw scancode detection via evdev, which can detect
//! OEM keys and other special keys that device_query cannot handle.
//!
//! A keyboard is several event nodes (keys, media keys, NKRO reports), and
//! a computer has nodes that send keys without being a keyboard (a laptop's
//! hotkey drivers, a headset's volume buttons). Every node that sends keys is
//! read; [`NodeRole`] and [`physical_device`] say which belong to a keyboard,
//! and which one.

use super::{InputPath, KeySource, KeyboardId, Link, NoRawInput, PressKind};
use super::{KeyCode, KeyEvent, KeyEventType};
use libc;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Error type for evdev operations
#[derive(Debug)]
pub enum EvdevError {
    /// No keyboard devices found
    NoDevices,
    /// Permission denied accessing device
    PermissionDenied(String),
    /// IO error
    Io(io::Error),
    /// Device enumeration failed
    EnumerationFailed(String),
    /// The device asked for is not a keyboard
    NotAKeyboard(PathBuf),
}

impl EvdevError {
    /// What the error means for the user.
    pub fn no_raw_input(&self) -> NoRawInput {
        match self {
            Self::PermissionDenied(_) => NoRawInput::PermissionDenied { root: is_root() },
            Self::EnumerationFailed(_) => NoRawInput::NoInputDevices,
            Self::NoDevices | Self::Io(_) | Self::NotAKeyboard(_) => NoRawInput::NoKeyboard,
        }
    }
}

impl std::fmt::Display for EvdevError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EvdevError::NoDevices => write!(f, "No keyboard devices found"),
            EvdevError::PermissionDenied(path) => {
                write!(f, "Permission denied accessing {}", path)
            }
            EvdevError::Io(e) => write!(f, "IO error: {}", e),
            EvdevError::EnumerationFailed(msg) => write!(f, "Device enumeration failed: {}", msg),
            EvdevError::NotAKeyboard(path) => write!(f, "{} is not a keyboard", path.display()),
        }
    }
}

impl std::error::Error for EvdevError {}

impl From<io::Error> for EvdevError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::PermissionDenied {
            EvdevError::PermissionDenied("device".to_string())
        } else {
            EvdevError::Io(e)
        }
    }
}

/// A raw input event from the kernel (`struct input_event`). Its time is two
/// `unsigned long`s, also where `time_t` is wider: 8 bytes in all on 32-bit
/// systems, 16 on 64-bit ones.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct InputEvent {
    pub(crate) tv_sec: libc::c_ulong,
    pub(crate) tv_usec: libc::c_ulong,
    pub(crate) event_type: u16,
    pub(crate) code: u16,
    pub(crate) value: i32,
}

/// With another size every read event would be garbage.
const _: () = assert!(INPUT_EVENT_SIZE == 2 * std::mem::size_of::<libc::c_ulong>() + 8);

pub(crate) const EV_SYN: u16 = 0x00;
pub(crate) const EV_KEY: u16 = 0x01;
const SYN_REPORT: u16 = 0;
/// The kernel's event buffer overflowed and events were lost.
const SYN_DROPPED: u16 = 3;
pub(crate) const INPUT_EVENT_SIZE: usize = std::mem::size_of::<InputEvent>();

/// Number of key codes the kernel tracks (`KEY_CNT`).
const KEY_CNT: usize = 0x300;
const ULONG_BITS: usize = 8 * std::mem::size_of::<libc::c_ulong>();
/// Size of a bitmap of all key codes in `unsigned long`s.
const KEY_WORDS: usize = KEY_CNT.div_ceil(ULONG_BITS);

/// How often `/dev/input` is rescanned for keyboards that appeared: a
/// replugged cable or a Bluetooth reconnect creates a new event node, and the
/// old file descriptor stays dead. Rescanning reads a few sysfs files, so once
/// a second is cheap and still picks a keyboard up before the user notices.
const RESCAN_INTERVAL: Duration = Duration::from_secs(1);

// ioctl request numbers, built the same way the kernel's _IOW('E', 0xa0, int)
// and _IOR macros do so they are correct on every architecture.
#[cfg(any(
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "sparc",
    target_arch = "sparc64"
))]
const IOC_SIZEBITS: u64 = 13;
#[cfg(any(
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "sparc",
    target_arch = "sparc64"
))]
const IOC_WRITE: u64 = 4;
#[cfg(not(any(
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "sparc",
    target_arch = "sparc64"
)))]
const IOC_SIZEBITS: u64 = 14;
#[cfg(not(any(
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "sparc",
    target_arch = "sparc64"
)))]
const IOC_WRITE: u64 = 1;
const IOC_NRBITS: u64 = 8;
const IOC_TYPEBITS: u64 = 8;
/// `_IOC_READ` is 2 on every architecture Linux supports.
const IOC_READ: u64 = 2;

const fn ioc(dir: u64, group: u8, nr: u64, size: usize) -> u64 {
    (dir << (IOC_NRBITS + IOC_TYPEBITS + IOC_SIZEBITS))
        | ((size as u64) << (IOC_NRBITS + IOC_TYPEBITS))
        | ((group as u64) << IOC_NRBITS)
        | nr
}

/// `_IOW(group, nr, int)`: hand the kernel an int.
pub(crate) const fn iow_int(group: u8, nr: u64) -> u64 {
    ioc(IOC_WRITE, group, nr, std::mem::size_of::<libc::c_int>())
}

/// `EVIOCSCLOCKID`: ask the kernel to timestamp events with a given clock.
const fn eviocsclockid() -> u64 {
    iow_int(b'E', 0xa0)
}

/// `EVIOCGRAB`: take a device's events for this program alone (1), or let
/// everybody have them again (0).
pub(crate) const fn eviocgrab() -> u64 {
    iow_int(b'E', 0x90)
}

/// `EVIOCGKEY(len)`: read the device's current key-state bitmap.
const fn eviocgkey(len: usize) -> u64 {
    ioc(IOC_READ, b'E', 0x18, len)
}

/// Bus types (`BUS_*`) from `linux/input.h`.
const BUS_USB: u16 = 0x03;
const BUS_BLUETOOTH: u16 = 0x05;
const BUS_I8042: u16 = 0x11;
const BUS_I2C: u16 = 0x18;
const BUS_HOST: u16 = 0x19;
const BUS_SPI: u16 = 0x1C;

/// Words in the names of 2.4 GHz receivers and of keyboards paired to them:
/// "Logitech USB Receiver", "Microsoft Nano Transceiver", "2.4G Wireless
/// Receiver", "2.4G Wireless Keyboard", "... Dongle".
const RECEIVER_NAME_HINTS: [&str; 5] = ["receiver", "transceiver", "unifying", "2.4g", "dongle"];

/// Words that say a keyboard can go wireless, not always that it is:
/// tri-mode keyboards keep them in their USB name on the cable ("Logitech
/// G915 TKL LIGHTSPEED Wireless RGB Mechanical Gaming Keyboard", "Corsair
/// CORSAIR K63 Wireless Mechanical Gaming Keyboard"), while plenty of 2.4 GHz
/// receivers have nothing else in theirs ("YICHIP Wireless Device"). On USB
/// they count except for [`VENDORS_NAMING_RECEIVERS`].
const WIRELESS_NAME_HINTS: [&str; 2] = ["wireless", "lightspeed"];

/// USB vendors whose keyboards keep "Wireless" in their name on the cable
/// and whose receivers show what they are: Logitech's are named "USB
/// Receiver" with the paired keyboard behind them, Corsair's "USB Receiver"
/// or "Gaming Dongle". Their keyboards are wireless on USB only behind or as
/// such a receiver. Another maker's receiver may be named only after its
/// keyboard, and taking it for a cable would make radio stalls switch faults,
/// so for other makers "Wireless" in the name still counts (a keyboard of
/// theirs on its cable then gets the wireless caveat, which says that on the
/// cable a bounce is the switch).
const VENDORS_NAMING_RECEIVERS: [u16; 2] = [0x046d, 0x1b1c];

/// Whether a sysfs path component names a HID device ("0003:046D:C52B.0003":
/// bus, vendor, product, instance).
fn is_hid_device_dir(component: &str) -> bool {
    let b = component.as_bytes();
    b.len() == 19
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 9 => *c == b':',
            14 => *c == b'.',
            _ => c.is_ascii_hexdigit(),
        })
}

/// Whether a keyboard's bus (`id`: bus type and vendor ID) carries no radio
/// link: PS/2 (i8042), I2C, SPI or the platform itself, where laptops attach
/// their own keyboard. Its reports cannot be held back and delivered late
/// together. USB keyboards are not among them: a 2.4 GHz receiver is a USB
/// device too.
fn is_radio_free_bus(id: Option<(u16, u16)>) -> bool {
    matches!(id, Some((BUS_I8042 | BUS_I2C | BUS_HOST | BUS_SPI, _)))
}

/// Whether a keyboard reaches the computer over a radio link, whose reports
/// can be held back and delivered late and together. `id` is its bus type
/// and vendor ID, `sysfs_path` where its event node really lives
/// (`/sys/class/input/eventN`, resolved).
///
/// Bluetooth keyboards have the Bluetooth bus type, also LE ones that
/// bluetoothd feeds in through uhid. A 2.4 GHz receiver is a USB device: its
/// name says it is one ("Receiver", "Dongle", "2.4G", or "Wireless" from
/// makers other than [`VENDORS_NAMING_RECEIVERS`]), or (Logitech Unifying,
/// Bolt and Lightspeed receivers) the paired keyboard is a HID device under
/// the receiver's own. A receiver whose name gives nothing away is taken for
/// a cable.
fn is_wireless_link(id: Option<(u16, u16)>, name: &str, sysfs_path: &Path) -> bool {
    let name = name.to_lowercase();
    let named = |hints: &[&str]| hints.iter().any(|hint| name.contains(hint));
    let paired_behind_receiver = || {
        sysfs_path
            .iter()
            .filter(|c| c.to_str().is_some_and(is_hid_device_dir))
            .count()
            >= 2
    };
    match id {
        Some((BUS_BLUETOOTH, _)) => true,
        _ if is_radio_free_bus(id) => false,
        _ if named(&RECEIVER_NAME_HINTS) => true,
        Some((BUS_USB, vendor)) if VENDORS_NAMING_RECEIVERS.contains(&vendor) => {
            paired_behind_receiver()
        }
        Some((BUS_USB, _)) => paired_behind_receiver() || named(&WIRELESS_NAME_HINTS),
        _ => named(&WIRELESS_NAME_HINTS),
    }
}

/// Keychron's 2.4 GHz receiver, "Keychron Link": nothing in the name says
/// that it is one.
const KEYCHRON_LINK: (u16, u16) = (0x3434, 0xd030);

/// Whether the program runs as root, so that sudo would change nothing.
fn is_root() -> bool {
    // SAFETY: geteuid has no arguments and cannot fail
    unsafe { libc::geteuid() == 0 }
}

/// How the keyboard behind a device is connected.
fn link_of(node: &NodeInfo) -> Link {
    let bus = node.bus.map(|bus| (bus, node.vendor));
    if node.is_virtual() {
        Link::Virtual
    } else if is_radio_free_bus(bus) {
        Link::Internal
    } else if node.bus == Some(BUS_BLUETOOTH) {
        Link::Bluetooth
    } else if (node.vendor, node.product) == KEYCHRON_LINK
        || node.name.to_lowercase().contains("keychron link")
        || is_wireless_link(bus, &node.name, &node.sysfs_path)
    {
        Link::Receiver
    } else if node.bus == Some(BUS_USB) {
        Link::Usb
    } else {
        Link::Unknown
    }
}

/// A set of key codes, in the kernel's format (bit n is key n): the keys a
/// device has (sysfs), or those that are down (`EVIOCGKEY`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct KeyBits([libc::c_ulong; KEY_WORDS]);

impl KeyBits {
    /// Parse a sysfs bitmap: hex words, the most significant first.
    fn parse(text: &str) -> Self {
        let mut bits = Self::default();
        for (word, hex) in bits.0.iter_mut().zip(text.split_whitespace().rev()) {
            *word = libc::c_ulong::from_str_radix(hex, 16).unwrap_or(0);
        }
        bits
    }

    fn has(&self, code: u16) -> bool {
        let code = code as usize;
        code < KEY_CNT && (self.0[code / ULONG_BITS] >> (code % ULONG_BITS)) & 1 == 1
    }

    /// Every key in the set, lowest code first.
    fn iter(&self) -> impl Iterator<Item = u16> + '_ {
        (0..KEY_CNT as u16).filter(|code| self.has(*code))
    }
}

/// Whether a code is a button of a mouse, gamepad, tablet or touchpad
/// (`BTN_*`), not a key.
fn is_button(code: u16) -> bool {
    matches!(code, 0x100..=0x15f | 0x220..=0x223 | 0x2c0..=0x2e7)
}

/// What the keys of an event node make it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeRole {
    /// Types: letters, or the digits of a numpad
    Keyboard,
    /// Sends media, brightness, vendor or macro keys only: a hotkey driver
    /// of a laptop, the media keys of a USB keyboard, the volume buttons of a
    /// headset
    Hotkeys,
}

/// What a node with these keys is; `None` if it is not worth reading: a mouse
/// or a gamepad, or a device without keys.
fn node_role(keys: &KeyBits) -> Option<NodeRole> {
    let count = |codes: &mut dyn Iterator<Item = u16>| codes.filter(|c| keys.has(*c)).count();
    let letters = count(&mut (16..=25).chain(30..=38).chain(44..=50));
    let numpad_digits = count(&mut (71..=73).chain(75..=77).chain(79..=82));
    if letters >= 20 || numpad_digits == 10 {
        return Some(NodeRole::Keyboard);
    }
    let pointer = keys.iter().any(|c| matches!(c, 0x110..=0x14f));
    let sends_keys = keys.iter().any(|c| c != 0 && !is_button(c));
    (sends_keys && !pointer).then_some(NodeRole::Hotkeys)
}

/// What sysfs tells about an event node.
#[derive(Debug, Clone, Default)]
struct NodeInfo {
    /// "eventN"
    node: String,
    /// The device's name, or the node if it has none
    name: String,
    /// The keys it can send; `None` if they cannot be read
    keys: Option<KeyBits>,
    /// Bus type (`BUS_*`)
    bus: Option<u16>,
    vendor: u16,
    product: u16,
    /// Serial number or Bluetooth address
    uniq: String,
    /// Where the node really lives (`/sys/class/input/eventN`, resolved)
    sysfs_path: PathBuf,
}

impl NodeInfo {
    /// Read what `class` (`/sys/class/input`) has on `node`.
    fn read(class: &Path, node: &str) -> Self {
        let device = class.join(node).join("device");
        let text = |file: &str| {
            fs::read_to_string(device.join(file))
                .map(|t| t.trim().to_string())
                .unwrap_or_default()
        };
        let id = |file: &str| u16::from_str_radix(&text(file), 16).ok();
        let name = text("name");
        let keys = text("capabilities/key");
        Self {
            node: node.to_string(),
            name: if name.is_empty() {
                format!("/dev/input/{node}")
            } else {
                name
            },
            keys: (!keys.is_empty()).then(|| KeyBits::parse(&keys)),
            bus: id("id/bustype"),
            vendor: id("id/vendor").unwrap_or(0),
            product: id("id/product").unwrap_or(0),
            uniq: text("uniq"),
            sysfs_path: fs::canonicalize(class.join(node)).unwrap_or_default(),
        }
    }

    fn path(&self) -> PathBuf {
        Path::new("/dev/input").join(&self.node)
    }

    fn keyboard_id(&self) -> KeyboardId {
        // On other buses the numbers name no product: every keyboard behind
        // the i8042 controller is 0001:0001
        let numbered = matches!(self.bus, Some(BUS_USB | BUS_BLUETOOTH));
        KeyboardId {
            name: product_name(&self.name),
            link: link_of(self),
            vendor: if numbered { self.vendor } else { 0 },
            product: if numbered { self.product } else { 0 },
        }
    }

    fn role(&self) -> Option<NodeRole> {
        match &self.keys {
            Some(keys) => node_role(keys),
            // Without the list of its keys only the name is left to go by
            None => {
                let name = self.name.to_lowercase();
                (name.contains("keyboard") || name.contains("kbd")).then_some(NodeRole::Keyboard)
            }
        }
    }

    /// Whether a program made the device (uinput): a remapper, a remote
    /// desktop, an on-screen keyboard. Some laptop hotkey drivers have no
    /// parent device either, but they are on the host bus. (Bluetooth LE
    /// keyboards are under `/devices/virtual/misc/uhid`.)
    fn is_virtual(&self) -> bool {
        let path = self.sysfs_path.to_string_lossy();
        path.contains("/devices/virtual/input/") && self.bus != Some(BUS_HOST)
    }

    /// Whether the keys come from switches that report their own releases.
    /// Hotkey drivers release a key right after its press, and may send what
    /// the keyboard sends too.
    fn has_real_keys(&self) -> bool {
        matches!(self.bus, Some(BUS_USB | BUS_BLUETOOTH | BUS_I2C)) && !self.is_virtual()
    }
}

/// Whether a sysfs path component is a USB interface ("1-2.4:1.0": bus,
/// ports, configuration, interface).
fn is_usb_interface_dir(component: &str) -> bool {
    component.split_once(':').is_some_and(|(port, interface)| {
        port.contains('-')
            && port.starts_with(|c: char| c.is_ascii_digit())
            && interface.contains('.')
            && interface.chars().all(|c| c.is_ascii_digit() || c == '.')
    })
}

/// Which physical device an event node belongs to: the same text for every
/// node of one keyboard, different text for two keyboards of the same model,
/// and the same again after a reconnect at the same place.
fn physical_device(node: &NodeInfo) -> String {
    let parts: Vec<String> = node
        .sysfs_path
        .iter()
        .map(|c| c.to_string_lossy().into_owned())
        .collect();
    let up_to = |n: usize| parts[..n].join("/");
    let usb = parts.iter().rposition(|c| is_usb_interface_dir(c));
    let hid: Vec<&String> = parts.iter().filter(|c| is_hid_device_dir(c)).collect();
    // The number after the dot counts up at every reconnect
    let hid_id = hid.last().map(|h| h[..14].to_string());
    if node.is_virtual() {
        return format!("virtual/{}", node.node);
    }
    match (usb, hid_id) {
        // Keyboards paired to one receiver: HID devices under its own
        (Some(usb), Some(id)) if hid.len() >= 2 => format!("{}/{id}", up_to(usb)),
        (Some(usb), _) => up_to(usb),
        (None, Some(id)) => format!("{id}/{}", node.uniq),
        (None, None) => match parts.windows(2).rposition(|w| {
            w[0] == "input"
                && w[1]
                    .strip_prefix("input")
                    .is_some_and(|n| n.parse::<u32>().is_ok())
        }) {
            Some(input) => up_to(input),
            None => product_name(&node.name)
                .trim_end_matches(" Keyboard")
                .to_string(),
        },
    }
}

/// The product behind a device name: without the maker's name twice
/// ("Keychron Keychron V3") and without what the kernel adds for one of its
/// nodes ("... System Control").
fn product_name(name: &str) -> String {
    let mut name = name.trim();
    for part in [
        "Consumer Control",
        "System Control",
        "Wireless Radio Control",
    ] {
        if let Some(rest) = name.strip_suffix(part) {
            if !rest.trim().is_empty() {
                name = rest.trim();
            }
        }
    }
    match name.split_once(' ') {
        Some((maker, rest))
            if rest.contains(' ') && rest.to_lowercase().starts_with(&maker.to_lowercase()) =>
        {
            rest.to_string()
        }
        _ => name.to_string(),
    }
}

/// Which clock a device's event timestamps are expressed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventClock {
    /// `CLOCK_MONOTONIC` (set via `EVIOCSCLOCKID`) — same clock as `Instant`.
    Monotonic,
    /// `CLOCK_REALTIME` (kernel default) — mapped through `SystemTime`.
    Realtime,
}

/// Maps kernel event timestamps onto the process' `Instant` timeline.
///
/// `Instant` cannot be constructed from a raw clock value, so we capture a
/// (`Instant`, clock) pair once at startup and offset from it.
#[derive(Debug, Clone, Copy)]
struct ClockMapper {
    base_instant: Instant,
    /// Base value of CLOCK_MONOTONIC in microseconds
    base_monotonic_us: i128,
    /// Base value of CLOCK_REALTIME in microseconds
    base_realtime_us: i128,
}

impl ClockMapper {
    fn new() -> Self {
        let base_instant = Instant::now();
        let base_monotonic_us = monotonic_now_us();
        let base_realtime_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as i128)
            .unwrap_or(0);
        Self {
            base_instant,
            base_monotonic_us,
            base_realtime_us,
        }
    }

    /// Convert a kernel `(tv_sec, tv_usec)` timestamp to an `Instant`.
    ///
    /// Timestamps that fall before the mapper was created or noticeably in the
    /// future (clock jumps, suspend/resume) are clamped to `now` so callers
    /// never observe time running backwards by more than the clamp.
    fn to_instant(self, clock: EventClock, tv_sec: i64, tv_usec: i64, now: Instant) -> Instant {
        let event_us = tv_sec as i128 * 1_000_000 + tv_usec as i128;
        let base_us = match clock {
            EventClock::Monotonic => self.base_monotonic_us,
            EventClock::Realtime => self.base_realtime_us,
        };
        let offset_us = event_us - base_us;
        if offset_us < 0 {
            return self.base_instant;
        }
        let candidate = self.base_instant + Duration::from_micros(offset_us as u64);
        if candidate > now + Duration::from_secs(1) {
            now
        } else {
            candidate
        }
    }
}

/// Current CLOCK_MONOTONIC value in microseconds.
fn monotonic_now_us() -> i128 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime only writes to the provided, valid timespec.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    if rc != 0 {
        return 0;
    }
    ts.tv_sec as i128 * 1_000_000 + (ts.tv_nsec / 1000) as i128
}

/// Ask the kernel to timestamp this device's events with CLOCK_MONOTONIC.
fn set_monotonic_clock(file: &File) -> bool {
    let clock: libc::c_int = libc::CLOCK_MONOTONIC;
    // SAFETY: EVIOCSCLOCKID reads a single c_int from the pointer we pass;
    // the fd is a valid, open evdev device.
    let rc = unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            eviocsclockid() as _,
            &clock as *const libc::c_int,
        )
    };
    rc == 0
}

/// Ask the kernel which keys are down on this device right now.
fn read_key_state(file: &File) -> Option<KeyBits> {
    let mut bits = [0 as libc::c_ulong; KEY_WORDS];
    // SAFETY: EVIOCGKEY(len) writes at most `len` bytes to the pointer we
    // pass, and `len` is exactly the size of `bits`; the fd is an open device.
    let rc = unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            eviocgkey(std::mem::size_of_val(&bits)) as _,
            bits.as_mut_ptr(),
        )
    };
    (rc >= 0).then_some(KeyBits(bits))
}

/// Whether another program has the device's events for itself, as key
/// remappers do. Found out by trying the same for an instant, during which
/// nobody else gets events: only ask while no key of the device is down.
fn is_grabbed(file: &File) -> bool {
    let grab = |on: libc::c_int| {
        // SAFETY: EVIOCGRAB takes an int by value; the fd is an open device
        unsafe { libc::ioctl(file.as_raw_fd(), eviocgrab() as _, on) }
    };
    if grab(1) == 0 {
        grab(0);
        return false;
    }
    io::Error::last_os_error().raw_os_error() == Some(libc::EBUSY)
}

/// What one raw kernel event means for a device's key state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawOutcome {
    /// Nothing to report (other event types, autorepeat, duplicates)
    Nothing,
    /// A key went down or up on this device
    Key { code: u16, pressed: bool },
    /// Events were lost (`SYN_DROPPED`); the key state must be re-read
    Resync,
}

/// Per-device decoding of the raw event stream.
#[derive(Debug, Default)]
struct DeviceDecoder {
    /// Keys this device reported down
    pressed: HashSet<u16>,
    /// Between `SYN_DROPPED` and the next `SYN_REPORT`: the kernel says this
    /// stretch is incomplete, so it is discarded.
    dropping: bool,
}

impl DeviceDecoder {
    fn feed(&mut self, ev: &InputEvent) -> RawOutcome {
        if ev.event_type == EV_SYN {
            return match ev.code {
                SYN_DROPPED => {
                    self.dropping = true;
                    RawOutcome::Nothing
                }
                SYN_REPORT if self.dropping => {
                    self.dropping = false;
                    RawOutcome::Resync
                }
                _ => RawOutcome::Nothing,
            };
        }
        if self.dropping || ev.event_type != EV_KEY {
            return RawOutcome::Nothing;
        }
        let code = ev.code;
        // Keyboards with a touchpad or a mouse on the same receiver
        if is_button(code) {
            return RawOutcome::Nothing;
        }
        // Skip key repeats (value == 2) of keys already down. A repeat of a
        // key this device never reported down means it went down before the
        // device was opened (a jammed key, a key held through a replug) and
        // the key state could not be read: it is down now.
        if ev.value == 2 && self.pressed.contains(&code) {
            return RawOutcome::Nothing;
        }
        let pressed = ev.value != 0; // 1 = press, 2 = repeat, 0 = release

        // Drop duplicate presses/releases
        let changed = if pressed {
            self.pressed.insert(code)
        } else {
            self.pressed.remove(&code)
        };
        if changed {
            RawOutcome::Key { code, pressed }
        } else {
            RawOutcome::Nothing
        }
    }

    /// After lost events, bring the key state in line with the kernel's and
    /// return the changes as `(code, pressed)`: releases of keys that are no
    /// longer down, presses of keys that went down meanwhile. Without the
    /// kernel's state (`None`) nothing is known, so every held key is
    /// released: a key shown up while still held is less misleading than one
    /// shown stuck.
    fn resync(&mut self, kernel: Option<&KeyBits>) -> Vec<(u16, bool)> {
        let mut released: Vec<u16> = self
            .pressed
            .iter()
            .copied()
            .filter(|code| !kernel.is_some_and(|k| k.has(*code)))
            .collect();
        released.sort_unstable();
        for code in &released {
            self.pressed.remove(code);
        }
        let pressed: Vec<u16> = kernel
            .map(|k| {
                k.iter()
                    .filter(|code| !is_button(*code) && self.pressed.insert(*code))
                    .collect()
            })
            .unwrap_or_default();
        released
            .into_iter()
            .map(|code| (code, false))
            .chain(pressed.into_iter().map(|code| (code, true)))
            .collect()
    }
}

/// The keys that are down on any device. A key can be down on two keyboards
/// at once (jammed on one, typed on the other): it is up only when both have
/// let go.
#[derive(Debug, Default)]
struct HeldKeys {
    down: HashSet<u16>,
    /// How many devices hold each of them, and since when it is down
    holders: HashMap<u16, (usize, Instant)>,
}

impl HeldKeys {
    /// A device's key went down or up `at` a time; returns whether that
    /// changes what is down.
    fn change(&mut self, code: u16, pressed: bool, at: Instant) -> bool {
        let (holders, _) = self.holders.entry(code).or_insert((0, at));
        if pressed {
            *holders += 1;
        } else {
            *holders = holders.saturating_sub(1);
        }
        if pressed {
            self.down.insert(code)
        } else if *holders == 0 {
            self.holders.remove(&code);
            self.down.remove(&code)
        } else {
            false
        }
    }

    fn clear(&mut self) {
        self.down.clear();
        self.holders.clear();
    }
}

/// A key of one device going down or up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KeyChange {
    at: Instant,
    code: u16,
    pressed: bool,
    /// Whether the key is down or up now for the computer as a whole. Not if
    /// another device holds the same key (see [`HeldKeys`]).
    reported: bool,
}

/// Apply raw events from one device to the shared key state `held`,
/// collecting the changes of its keys.
fn apply_raw_events(
    decoder: &mut DeviceDecoder,
    held: &mut HeldKeys,
    raw: &[InputEvent],
    mut key_state: impl FnMut() -> Option<KeyBits>,
    mut timestamp: impl FnMut(&InputEvent) -> Instant,
    out: &mut Vec<KeyChange>,
) {
    for ev in raw {
        let changes = match decoder.feed(ev) {
            RawOutcome::Nothing => continue,
            RawOutcome::Key { code, pressed } => vec![(code, pressed)],
            // Changes lost in the overflow happened before this report
            RawOutcome::Resync => decoder.resync(key_state().as_ref()),
        };
        let at = timestamp(ev);
        out.extend(changes.into_iter().map(|(code, pressed)| KeyChange {
            at,
            code,
            pressed,
            reported: held.change(code, pressed, at),
        }));
    }
}

/// Result of draining a device's event queue.
#[derive(Debug, PartialEq, Eq)]
enum DeviceRead {
    /// Queue drained (or nothing pending)
    Drained,
    /// The device is gone (unplugged, Bluetooth link lost, access revoked)
    Gone,
}

/// Read every complete event currently queued on `reader` into `out`.
fn read_raw_events(
    reader: &mut impl Read,
    buffer: &mut [u8],
    out: &mut Vec<InputEvent>,
) -> DeviceRead {
    loop {
        match reader.read(buffer) {
            Ok(bytes_read) if bytes_read >= INPUT_EVENT_SIZE => {
                // Process all complete events in the buffer
                for chunk in buffer[..bytes_read].as_chunks::<INPUT_EVENT_SIZE>().0 {
                    // SAFETY: This is safe because:
                    // 1. chunk is guaranteed to have exactly INPUT_EVENT_SIZE bytes
                    // 2. InputEvent is #[repr(C)] and matches the kernel's input_event struct layout
                    // 3. The slice was obtained from a buffer read from the kernel evdev interface
                    // 4. All bit patterns are valid for InputEvent's primitive fields
                    out.push(unsafe {
                        std::ptr::read_unaligned(chunk.as_ptr() as *const InputEvent)
                    });
                }
            }
            Ok(_) => return DeviceRead::Drained, // Not enough bytes for a complete event
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => return DeviceRead::Drained,
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            // ENODEV after an unplug or a revoked fd; any other error also
            // means this descriptor will not deliver events again. The device
            // is dropped and picked up again by the next rescan if it exists.
            Err(_) => return DeviceRead::Gone,
        }
    }
}

/// Where the kernel lists input devices.
const SYSFS_INPUT: &str = "/sys/class/input";

/// An open event node.
#[derive(Debug)]
struct OpenDevice {
    file: File,
    path: PathBuf,
    /// The keyboard it belongs to, or what it is itself
    id: KeyboardId,
    /// Which physical device it belongs to (see [`physical_device`])
    physical: String,
    role: NodeRole,
    /// Its keys are key switches, not messages of a hotkey driver (see
    /// [`NodeInfo::has_real_keys`])
    real_keys: bool,
    /// It is part of a keyboard, so its keys are input for every test. The
    /// others are only listed as hotkeys.
    typing: bool,
    /// Clock the device's timestamps are expressed in
    clock: EventClock,
    decoder: DeviceDecoder,
    /// Keys the kernel reported down when the device was opened, not yet
    /// handed to the listener
    down_at_open: Vec<u16>,
    /// A moment before the key state was read: when the keys in
    /// `down_at_open` are known to have been down. Any event read from the
    /// device happened after it, so their releases sort after their presses.
    opened_at: Instant,
    /// Whether the device has delivered key events (see
    /// [`EvdevDeviceChange::Disconnected`])
    typed: bool,
    /// Whether another program has taken its events for itself; `None` until
    /// that could be found out (see [`is_grabbed`])
    grabbed: Option<bool>,
}

/// Open an evdev device for non-blocking reads with monotonic timestamps.
fn open_device(node: &NodeInfo) -> io::Result<OpenDevice> {
    let opened_at = Instant::now();
    let path = node.path();
    let file = File::open(&path)?;
    // Set non-blocking mode
    let fd = file.as_raw_fd();
    // SAFETY: fcntl F_GETFL/F_SETFL are safe operations on valid file descriptors.
    // The fd is valid because it was obtained from a successfully opened File.
    // O_NONBLOCK flag modification does not affect memory safety.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    // Prefer monotonic timestamps (immune to NTP/clock jumps)
    let clock = if set_monotonic_clock(&file) {
        EventClock::Monotonic
    } else {
        EventClock::Realtime
    };
    // A key that is already down sends no press, only autorepeat (dropped
    // as such) or nothing at all: read the kernel's key state so a key
    // jammed before launch, or held through a replug, is seen as down.
    let down_at_open: Vec<u16> = read_key_state(&file)
        .map(|k| k.iter().filter(|c| !is_button(*c)).collect())
        .unwrap_or_default();
    let decoder = DeviceDecoder {
        pressed: down_at_open.iter().copied().collect(),
        ..DeviceDecoder::default()
    };
    let role = node.role().unwrap_or(NodeRole::Hotkeys);
    Ok(OpenDevice {
        file,
        path,
        id: node.keyboard_id(),
        physical: physical_device(node),
        role,
        real_keys: node.has_real_keys(),
        typing: role == NodeRole::Keyboard,
        clock,
        decoder,
        down_at_open,
        opened_at,
        typed: false,
        grabbed: None,
    })
}

/// A keyboard appearing or disappearing while the listener runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvdevDeviceChange {
    /// The device stopped delivering events (unplugged, Bluetooth link lost,
    /// access revoked). Keys it held were reported released.
    ///
    /// `typed` says whether it is a keyboard that delivered key events this
    /// session, itself or as an earlier node of the same name (before a
    /// replug). Many devices that are not the keyboard under test have
    /// keyboard nodes (a YubiKey, a gaming or Bluetooth mouse, a barcode
    /// scanner), and a headset has volume buttons; one of those going away
    /// says nothing about the keyboard.
    Disconnected {
        path: PathBuf,
        name: String,
        typed: bool,
    },
    /// A keyboard appeared (replugged, reconnected, newly attached) and is
    /// now read.
    Connected { path: PathBuf, name: String },
}

/// The nodes under `/dev/input` that send keys, in the order of their
/// numbers; `only` those of one physical device (see [`physical_device`]).
fn find_key_nodes(only: Option<&str>) -> Result<Vec<NodeInfo>, EvdevError> {
    let input_dir = Path::new("/dev/input");
    if !input_dir.exists() {
        return Err(EvdevError::EnumerationFailed(
            "/dev/input does not exist".to_string(),
        ));
    }
    let mut nodes: Vec<NodeInfo> = fs::read_dir(input_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with("event"))
        .map(|name| NodeInfo::read(Path::new(SYSFS_INPUT), &name))
        .filter(|node| node.role().is_some())
        .filter(|node| only.is_none_or(|only| physical_device(node) == only))
        .collect();
    nodes.sort_by_key(|n| (n.node.len(), n.node.clone()));
    Ok(nodes)
}

/// Find all keyboards, and the other nodes that send keys along with them
fn find_keyboard_devices(only: Option<&str>) -> Result<Vec<NodeInfo>, EvdevError> {
    let nodes = find_key_nodes(only)?;
    let found = nodes
        .iter()
        .any(|n| only.is_some() || n.role() == Some(NodeRole::Keyboard));
    if found {
        Ok(nodes)
    } else {
        Err(EvdevError::NoDevices)
    }
}

/// The physical device behind `path`: an event node, or a link to one
/// (`/dev/input/by-id/...`).
fn physical_device_at(path: &Path) -> Result<String, EvdevError> {
    let node = fs::canonicalize(path)?;
    let name = node.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let node = NodeInfo::read(Path::new(SYSFS_INPUT), name);
    if name.starts_with("event") && node.role().is_some() {
        Ok(physical_device(&node))
    } else {
        Err(EvdevError::NotAKeyboard(path.to_path_buf()))
    }
}

/// Two devices reporting the same hotkey (a laptop's brightness keys on the
/// "Video Bus" and on the maker's driver, mute on the keyboard and on the
/// driver) do so a few ms apart.
const HOTKEY_ECHO: Duration = Duration::from_millis(50);

/// Leaves out a hotkey that another device just reported.
#[derive(Debug, Default)]
struct HotkeyEchoes {
    /// Latest presses, of keyboards and of hotkeys let through
    recent: Vec<(u16, Instant)>,
    /// Keys whose press was left out, so that the release is too
    left_out: HashSet<u16>,
}

impl HotkeyEchoes {
    fn note_press(&mut self, code: u16, at: Instant) {
        self.recent
            .retain(|(_, t)| at.saturating_duration_since(*t) < HOTKEY_ECHO);
        self.recent.push((code, at));
    }

    /// Whether to let a change of a hotkey through.
    fn is_new(&mut self, change: &KeyChange) -> bool {
        if !change.pressed {
            return !self.left_out.remove(&change.code);
        }
        let echo = self.recent.iter().any(|(code, at)| {
            *code == change.code
                && change.at.saturating_duration_since(*at) < HOTKEY_ECHO
                && at.saturating_duration_since(change.at) < HOTKEY_ECHO
        });
        if echo {
            self.left_out.insert(change.code);
        } else {
            self.note_press(change.code, change.at);
        }
        !echo
    }
}

/// Evdev-based keyboard listener for raw scancode detection
///
/// Keyboards that disappear (unplug, Bluetooth disconnect) are dropped and
/// their held keys released; `/dev/input` is rescanned every
/// [`RESCAN_INTERVAL`] so a keyboard that comes back (or a new one) is read
/// again. [`EvdevListener::take_device_changes`] reports both.
///
/// Devices that only send hotkeys and are no part of a keyboard are read
/// too, but their keys come out of [`EvdevListener::take_hotkeys`]: they are
/// not typed on the keyboard under test, and drivers make up their releases.
pub struct EvdevListener {
    devices: Vec<OpenDevice>,
    /// Paths of the open devices (parallel to `devices`)
    device_paths: Vec<PathBuf>,
    /// The one physical device to read, if not all of them
    only: Option<String>,
    /// Keys reported down, across all keyboards
    held: HeldKeys,
    /// Keys down on the devices with hotkeys only
    held_hotkeys: HeldKeys,
    /// Timestamp of the last emitted event (for `delta_us`)
    last_event: Option<Instant>,
    clock: ClockMapper,
    event_tx: mpsc::Sender<KeyEvent>,
    buffer: Vec<u8>,
    enabled: bool,
    /// When `/dev/input` was last scanned for new keyboards
    last_scan: Instant,
    /// Devices lost or found since the last `take_device_changes`
    changes: Vec<EvdevDeviceChange>,
    /// Key events not yet sent: presses of keys found down when a device
    /// was opened
    queued: Vec<KeyChange>,
    /// Names of the keyboards that delivered key events this session
    typed_names: HashSet<String>,
    /// Names of the keyboards that could not be opened for lack of permission
    unreadable: Vec<String>,
    /// Whether what [`EvdevListener::update_input_path`] tells has changed
    path_changed: bool,
    /// Keys that went down on a keyboard since the last `take_key_sources`
    sources: Vec<KeySource>,
    /// Hotkey events since the last `take_hotkeys`
    hotkeys: Vec<KeyEvent>,
    echoes: HotkeyEchoes,
    /// Keys whose events came from a wireless keyboard since the last
    /// `take_wireless_keys`
    wireless_keys: Vec<KeyCode>,
    /// Keys whose events came from a keyboard whose bus carries no radio
    /// since the last `take_radio_free_keys`
    radio_free_keys: Vec<KeyCode>,
}

impl EvdevListener {
    /// Create a new evdev listener
    pub fn new(event_tx: mpsc::Sender<KeyEvent>) -> Result<Self, EvdevError> {
        Self::open(event_tx, None)
    }

    /// Create a listener for all keyboards, or for the `only` one that the
    /// event node at this path belongs to.
    pub fn open(event_tx: mpsc::Sender<KeyEvent>, only: Option<&Path>) -> Result<Self, EvdevError> {
        let only = only.map(physical_device_at).transpose()?;
        let found = find_keyboard_devices(only.as_deref())?;
        let mut listener = Self::with_devices(event_tx, Vec::new());
        listener.only = only;
        listener.add_new_devices(&found, open_device);
        // Only what happens from now on is news
        listener.changes.clear();
        if listener.devices.iter().any(|d| d.typing) {
            Ok(listener)
        } else if listener.unreadable.is_empty() {
            // Unplugged since the scan
            Err(EvdevError::NoDevices)
        } else {
            Err(EvdevError::PermissionDenied(listener.unreadable.join(", ")))
        }
    }

    fn with_devices(event_tx: mpsc::Sender<KeyEvent>, devices: Vec<OpenDevice>) -> Self {
        let mut listener = Self {
            device_paths: Vec::new(),
            devices: Vec::new(),
            only: None,
            held: HeldKeys::default(),
            held_hotkeys: HeldKeys::default(),
            last_event: None,
            clock: ClockMapper::new(),
            event_tx,
            buffer: vec![0u8; INPUT_EVENT_SIZE * 64], // Buffer for multiple events
            enabled: true,
            last_scan: Instant::now(),
            changes: Vec::new(),
            queued: Vec::new(),
            typed_names: HashSet::new(),
            unreadable: Vec::new(),
            path_changed: true,
            sources: Vec::new(),
            hotkeys: Vec::new(),
            echoes: HotkeyEchoes::default(),
            wireless_keys: Vec::new(),
            radio_free_keys: Vec::new(),
        };
        for device in devices {
            listener.add_device(device);
        }
        listener
    }

    /// Start reading `device`. Keys it already holds are reported pressed
    /// as of when it was opened: not later, when the listener gets to it (at
    /// startup only after every other device was opened), or a release read
    /// meanwhile would sort before its press and leave the key down for good
    /// (the Enter that launched the app, still held as the keyboard opens).
    fn add_device(&mut self, mut device: OpenDevice) {
        self.join_keyboard(&mut device);
        let down = std::mem::take(&mut device.down_at_open);
        if device.typing {
            for code in down {
                device.typed = true;
                let reported = self.held.change(code, true, device.opened_at);
                self.sources.push(KeySource {
                    keyboard: device.id.clone(),
                    key: KeyCode::new(code),
                    at: device.opened_at,
                    kind: if reported {
                        PressKind::FoundDown
                    } else {
                        PressKind::AlsoHeldElsewhere
                    },
                });
                self.queued.push(KeyChange {
                    at: device.opened_at,
                    code,
                    pressed: true,
                    reported,
                });
            }
        }
        if device.typed {
            self.typed_names.insert(device.id.name.clone());
        }
        self.path_changed = true;
        self.device_paths.push(device.path.clone());
        self.devices.push(device);
    }

    /// Give the nodes of one keyboard one name, and make its media keys part
    /// of it. A second keyboard of the same model gets a number.
    fn join_keyboard(&mut self, device: &mut OpenDevice) {
        if self.only.is_some() {
            // The user says that it is the keyboard to test
            device.role = NodeRole::Keyboard;
            device.typing = true;
        }
        let siblings = || {
            self.devices
                .iter()
                .filter(|d| d.physical == device.physical && d.typing)
        };
        if let Some(id) = siblings().map(|d| d.id.clone()).next() {
            device.typing |= device.real_keys;
            if device.typing {
                device.id = id;
            }
            return;
        }
        if !device.typing {
            return;
        }
        let model = device.id.name.clone();
        let mut number = 1;
        while self.devices.iter().any(|d| d.typing && d.id == device.id) {
            number += 1;
            device.id.name = format!("{model} #{number}");
        }
        for media in &mut self.devices {
            if media.physical == device.physical && media.real_keys {
                media.typing = true;
                media.id = device.id.clone();
            }
        }
    }

    /// Try to create an evdev listener, return None if not available
    pub fn try_new(event_tx: mpsc::Sender<KeyEvent>) -> Option<Self> {
        Self::new(event_tx).ok()
    }

    /// Check if evdev listener is enabled
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Enable or disable the listener
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Get the number of connected devices
    pub fn device_count(&self) -> usize {
        self.devices.len()
    }

    /// The number of physical keyboards being read
    pub fn keyboard_count(&self) -> usize {
        self.devices
            .iter()
            .filter(|d| d.typing)
            .map(|d| d.physical.as_str())
            .collect::<HashSet<_>>()
            .len()
    }

    /// Get the paths of the connected devices
    pub fn device_paths(&self) -> &[PathBuf] {
        &self.device_paths
    }

    /// Get currently pressed keys (scancodes)
    pub fn pressed_keys(&self) -> &HashSet<u16> {
        &self.held.down
    }

    /// The presses of the keys that are down, for whoever starts listening
    /// late.
    pub fn held_key_presses(&self) -> Vec<KeyEvent> {
        self.held
            .holders
            .iter()
            .map(|(code, (_, since))| {
                KeyEvent::new(KeyCode::new(*code), KeyEventType::Press, *since, 0)
            })
            .collect()
    }

    /// Whether every opened device delivers monotonic (drift-free) timestamps.
    pub fn uses_monotonic_timestamps(&self) -> bool {
        self.devices
            .iter()
            .all(|d| d.clock == EventClock::Monotonic)
    }

    /// Keyboards that disconnected or connected since the last call.
    pub fn take_device_changes(&mut self) -> Vec<EvdevDeviceChange> {
        std::mem::take(&mut self.changes)
    }

    /// Keys that went down since the last call, with the keyboard they are
    /// on.
    pub fn take_key_sources(&mut self) -> Vec<KeySource> {
        std::mem::take(&mut self.sources)
    }

    /// Events since the last call of devices that send hotkeys only.
    pub fn take_hotkeys(&mut self) -> Vec<KeyEvent> {
        std::mem::take(&mut self.hotkeys)
    }

    /// Bring what `path` says about the devices up to date.
    pub fn update_input_path(&mut self, path: &mut InputPath) {
        if !std::mem::take(&mut self.path_changed) {
            return;
        }
        path.attached.clear();
        path.grabbed.clear();
        path.hotkey_devices.clear();
        path.unreadable = self.unreadable.clone();
        let grabbed = |id: &KeyboardId| {
            self.devices
                .iter()
                .any(|d| d.typing && d.id == *id && d.grabbed == Some(true))
        };
        for device in &self.devices {
            if !device.typing {
                add_once(&mut path.hotkey_devices, device.id.name.clone());
            } else if grabbed(&device.id) {
                add_once(&mut path.grabbed, device.id.name.clone());
            } else {
                add_once(&mut path.attached, device.id.clone());
            }
        }
    }

    /// Keys whose events since the last call came from a wireless keyboard
    /// (Bluetooth or a 2.4 GHz receiver), each once. The radio can deliver
    /// their reports late and together, which timing checks need to know.
    pub fn take_wireless_keys(&mut self) -> Vec<KeyCode> {
        Self::take_keys(&mut self.wireless_keys)
    }

    /// Keys whose events since the last call came from a keyboard whose bus
    /// carries no radio (a laptop's own keyboard, a PS/2 one), each once: no
    /// report of theirs can arrive late, which timing checks need to know.
    pub fn take_radio_free_keys(&mut self) -> Vec<KeyCode> {
        Self::take_keys(&mut self.radio_free_keys)
    }

    fn take_keys(keys: &mut Vec<KeyCode>) -> Vec<KeyCode> {
        let mut keys = std::mem::take(keys);
        keys.sort_unstable_by_key(|k| k.0);
        keys.dedup();
        keys
    }

    /// Whether the keyboard behind the virtual one of a remapper is
    /// wireless: known if the remapper has taken exactly one.
    fn remapped_keyboard_is_wireless(&self) -> bool {
        let mut taken: Vec<&KeyboardId> = Vec::new();
        for device in self.devices.iter().filter(|d| d.grabbed == Some(true)) {
            if !taken.contains(&&device.id) {
                taken.push(&device.id);
            }
        }
        matches!(taken[..], [id] if id.link.is_wireless())
    }

    /// Poll for keyboard events
    /// Returns the number of events generated
    ///
    /// Events are timestamped with the kernel's own event time, not the time
    /// the poll ran, so intervals between events reflect the keyboard rather
    /// than the UI refresh rate.
    pub fn poll(&mut self) -> usize {
        if !self.enabled {
            return 0;
        }

        let now = Instant::now();
        let mut pending: Vec<KeyChange> = std::mem::take(&mut self.queued);
        let mut hotkeys: Vec<KeyChange> = Vec::new();
        let mut gone = Vec::new();
        let mut raw = Vec::new();
        let mapper = self.clock;
        let remapped_wireless = self.remapped_keyboard_is_wireless();

        for (index, device) in self.devices.iter_mut().enumerate() {
            raw.clear();
            let read = read_raw_events(&mut device.file, &mut self.buffer, &mut raw);
            let clock = device.clock;
            let (held, out) = if device.typing {
                (&mut self.held, &mut pending)
            } else {
                (&mut self.held_hotkeys, &mut hotkeys)
            };
            let before = out.len();
            apply_raw_events(
                &mut device.decoder,
                held,
                &raw,
                || read_key_state(&device.file),
                |ev| mapper.to_instant(clock, ev.tv_sec as i64, ev.tv_usec as i64, now),
                out,
            );
            if out.len() > before {
                device.typed = true;
                if device.grabbed == Some(true) {
                    // The other program has let go of it
                    device.grabbed = Some(false);
                    self.path_changed = true;
                }
            }
            if device.typing && out.len() > before {
                if !self.typed_names.contains(&device.id.name) {
                    self.typed_names.insert(device.id.name.clone());
                }
                self.sources
                    .extend(
                        out[before..]
                            .iter()
                            .filter(|c| c.pressed)
                            .map(|change| KeySource {
                                keyboard: device.id.clone(),
                                key: KeyCode::new(change.code),
                                at: change.at,
                                kind: if change.reported {
                                    PressKind::Pressed
                                } else {
                                    PressKind::AlsoHeldElsewhere
                                },
                            }),
                    );
                let link_keys = match device.id.link {
                    Link::Bluetooth | Link::Receiver => Some(&mut self.wireless_keys),
                    Link::Virtual if remapped_wireless => Some(&mut self.wireless_keys),
                    Link::Internal => Some(&mut self.radio_free_keys),
                    _ => None,
                };
                if let Some(keys) = link_keys {
                    keys.extend(out[before..].iter().map(|c| KeyCode::new(c.code)));
                }
            }
            let ask = device.grabbed.is_none()
                && device.role == NodeRole::Keyboard
                && device.id.link != Link::Virtual;
            if ask {
                let state = read_key_state(&device.file);
                device.grabbed = match &state {
                    None => Some(false),
                    // Asked again once no key is down
                    Some(down) if down.iter().next().is_some() => None,
                    Some(_) => Some(is_grabbed(&device.file)),
                };
                if device.grabbed == Some(true) {
                    self.path_changed = true;
                    // The releases of keys found down went to that program
                    let up = device.decoder.resync(state.as_ref());
                    out.extend(up.into_iter().map(|(code, pressed)| KeyChange {
                        at: now,
                        code,
                        pressed,
                        reported: self.held.change(code, pressed, now),
                    }));
                }
            }
            if read == DeviceRead::Gone {
                gone.push(index);
            }
        }
        for index in gone.into_iter().rev() {
            self.drop_device(index, now, &mut pending);
        }

        if now.saturating_duration_since(self.last_scan) >= RESCAN_INTERVAL {
            self.last_scan = now;
            let found = find_key_nodes(self.only.as_deref()).unwrap_or_default();
            self.add_new_devices(&found, open_device);
        }

        // Events from several devices may interleave; deliver them in time order.
        pending.retain(|change| change.reported);
        pending.sort_by_key(|change| change.at);
        hotkeys.retain(|change| change.reported);
        hotkeys.sort_by_key(|change| change.at);
        for change in pending.iter().filter(|c| c.pressed) {
            self.echoes.note_press(change.code, change.at);
        }
        for change in hotkeys {
            if self.echoes.is_new(&change) {
                self.hotkeys.push(key_event(&change, 0));
            }
        }

        let mut event_count = 0;
        for change in pending {
            let delta_us = self
                .last_event
                .map(|last| change.at.saturating_duration_since(last).as_micros() as u64)
                .unwrap_or(0);
            self.last_event = Some(change.at);
            if self.event_tx.send(key_event(&change, delta_us)).is_err() {
                // Nobody listens any more (nothing may be printed here: the
                // screen belongs to the TUI)
                self.enabled = false;
                return event_count;
            }
            event_count += 1;
        }

        event_count
    }

    /// Forget a device that stopped delivering events. Keys it held are
    /// released at `now` so they do not look stuck.
    fn drop_device(&mut self, index: usize, now: Instant, out: &mut Vec<KeyChange>) {
        let device = self.devices.remove(index);
        self.device_paths.remove(index);
        self.path_changed = true;
        let mut held: Vec<u16> = device.decoder.pressed.iter().copied().collect();
        held.sort_unstable();
        if device.typing {
            out.extend(held.into_iter().map(|code| KeyChange {
                at: now,
                code,
                pressed: false,
                reported: self.held.change(code, false, now),
            }));
        } else {
            for code in held {
                self.held_hotkeys.change(code, false, now);
            }
        }
        let typed = device.role == NodeRole::Keyboard
            && (device.typed || self.typed_names.contains(&device.id.name));
        self.changes.push(EvdevDeviceChange::Disconnected {
            path: device.path,
            name: device.id.name,
            typed,
        });
    }

    /// Open the devices in `found` that are not open yet.
    fn add_new_devices(
        &mut self,
        found: &[NodeInfo],
        open: impl Fn(&NodeInfo) -> io::Result<OpenDevice>,
    ) {
        let mut unreadable = Vec::new();
        for node in found {
            if self.device_paths.contains(&node.path()) {
                continue;
            }
            // udev may still be setting permissions on a fresh node; a
            // failure here is retried on the next scan.
            match open(node) {
                Ok(device) => {
                    self.add_device(device);
                    self.changes.extend(
                        self.devices
                            .last()
                            .filter(|d| d.role == NodeRole::Keyboard)
                            .map(|d| EvdevDeviceChange::Connected {
                                path: d.path.clone(),
                                name: d.id.name.clone(),
                            }),
                    );
                }
                Err(e) => {
                    if e.kind() == io::ErrorKind::PermissionDenied
                        && (self.only.is_some() || node.role() == Some(NodeRole::Keyboard))
                    {
                        add_once(&mut unreadable, product_name(&node.name));
                    }
                }
            }
        }
        if unreadable != self.unreadable {
            self.unreadable = unreadable;
            self.path_changed = true;
        }
    }

    /// Reset the listener state
    pub fn reset(&mut self) {
        self.held.clear();
        self.held_hotkeys.clear();
        for device in &mut self.devices {
            device.decoder.pressed.clear();
        }
        self.last_event = None;
    }
}

fn add_once<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn key_event(change: &KeyChange, delta_us: u64) -> KeyEvent {
    KeyEvent::new(
        KeyCode::new(change.code),
        if change.pressed {
            KeyEventType::Press
        } else {
            KeyEventType::Release
        },
        change.at,
        delta_us,
    )
}

/// Check if evdev is available (Linux only, with device access)
pub fn is_evdev_available() -> bool {
    find_keyboard_devices(None).is_ok()
}

/// Get a status message about evdev availability
pub fn evdev_status() -> String {
    match find_keyboard_devices(None) {
        Ok(nodes) => {
            let keyboards: HashSet<String> = nodes
                .iter()
                .filter(|n| n.role() == Some(NodeRole::Keyboard))
                .map(physical_device)
                .collect();
            format!("{} keyboard(s) found", keyboards.len())
        }
        Err(EvdevError::NoDevices) => "No keyboard devices found".to_string(),
        Err(e) => format!("Error: {}", e),
    }
}

/// A device for [`device_list`].
struct ListedDevice {
    node: NodeInfo,
    /// It could not be opened
    unreadable: bool,
    /// Another program has it for itself
    grabbed: bool,
}

/// The input devices that send keys, for `--list-devices`.
pub fn list_devices() -> Result<String, EvdevError> {
    let devices: Vec<ListedDevice> = find_key_nodes(None)?
        .into_iter()
        .map(|node| {
            let file = File::open(node.path());
            let nothing_down =
                |f: &File| read_key_state(f).is_some_and(|k| k.iter().next().is_none());
            ListedDevice {
                unreadable: file.is_err(),
                grabbed: file.is_ok_and(|f| nothing_down(&f) && is_grabbed(&f)),
                node,
            }
        })
        .collect();
    if devices.is_empty() {
        return Err(EvdevError::NoDevices);
    }
    Ok(device_list(&devices, is_root()))
}

/// One line per keyboard, then the devices that send hotkeys only.
fn device_list(devices: &[ListedDevice], root: bool) -> String {
    let is_keyboard = |d: &ListedDevice| d.node.role() == Some(NodeRole::Keyboard);
    let mut keyboards: Vec<(String, &ListedDevice, Vec<&str>)> = Vec::new();
    let mut hotkeys: Vec<&ListedDevice> = Vec::new();
    for device in devices.iter().filter(|d| is_keyboard(d)) {
        let physical = physical_device(&device.node);
        match keyboards.iter_mut().find(|(p, ..)| *p == physical) {
            Some((_, _, more)) => more.push(&device.node.node),
            None => keyboards.push((physical, device, Vec::new())),
        }
    }
    for device in devices.iter().filter(|d| !is_keyboard(d)) {
        let physical = physical_device(&device.node);
        match keyboards.iter_mut().find(|(p, ..)| *p == physical) {
            Some((_, _, more)) if device.node.has_real_keys() => more.push(&device.node.node),
            _ => hotkeys.push(device),
        }
    }
    let notes = |device: &ListedDevice| {
        let mut notes = String::new();
        if device.unreadable {
            notes.push_str(match root {
                true => "  - not readable",
                false => "  - not readable without sudo",
            });
        }
        if device.grabbed {
            notes.push_str("  - in use by another program (a key remapper?)");
        }
        notes
    };
    let mut lines = vec!["Keyboards:".to_string()];
    for (_, device, more) in &keyboards {
        let mut line = format!(
            "  {:<20}  {}",
            device.node.path().display().to_string(),
            device.node.keyboard_id()
        );
        if !more.is_empty() {
            line.push_str(&format!(", with {}", more.join(", ")));
        }
        lines.push(line + &notes(device));
    }
    if keyboards.is_empty() {
        lines.push("  none".to_string());
    }
    if !hotkeys.is_empty() {
        lines.push(String::new());
        lines.push("Other devices with keys (media, brightness, vendor keys):".to_string());
        for device in hotkeys {
            lines.push(format!(
                "  {:<20}  {}{}",
                device.node.path().display().to_string(),
                device.node.name,
                notes(device)
            ));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_find_devices() {
        // This test may fail without proper permissions
        let result = find_keyboard_devices(None);
        // Just check it doesn't panic
        match result {
            Ok(devices) => println!("Found {} devices", devices.len()),
            Err(e) => println!("Expected error in test environment: {}", e),
        }
    }

    #[test]
    fn test_evdev_status() {
        let status = evdev_status();
        assert!(!status.is_empty());
    }

    #[test]
    fn eviocsclockid_matches_kernel_value_on_common_arches() {
        // _IOW('E', 0xa0, int) == 0x400445a0 on x86/arm/riscv
        #[cfg(not(any(
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "sparc",
            target_arch = "sparc64"
        )))]
        assert_eq!(eviocsclockid(), 0x4004_45a0);
    }

    #[test]
    fn clock_mapper_monotonic_roundtrip() {
        let mapper = ClockMapper::new();
        let now = Instant::now();
        // An event 5ms after the base maps 5ms after base_instant
        let ev_us = mapper.base_monotonic_us + 5_000;
        let ts = mapper.to_instant(
            EventClock::Monotonic,
            (ev_us / 1_000_000) as i64,
            (ev_us % 1_000_000) as i64,
            now + Duration::from_secs(1),
        );
        assert_eq!(
            ts.duration_since(mapper.base_instant),
            Duration::from_millis(5)
        );
    }

    #[test]
    fn clock_mapper_realtime_roundtrip() {
        let mapper = ClockMapper::new();
        let ev_us = mapper.base_realtime_us + 12_345;
        let ts = mapper.to_instant(
            EventClock::Realtime,
            (ev_us / 1_000_000) as i64,
            (ev_us % 1_000_000) as i64,
            Instant::now() + Duration::from_secs(1),
        );
        assert_eq!(
            ts.duration_since(mapper.base_instant),
            Duration::from_micros(12_345)
        );
    }

    #[test]
    fn clock_mapper_clamps_past_and_future() {
        let mapper = ClockMapper::new();
        let now = Instant::now();
        // Before the base: clamped to base_instant
        let past = mapper.to_instant(EventClock::Monotonic, 0, 0, now);
        assert_eq!(past, mapper.base_instant);
        // Far future (clock jump): clamped to now
        let ev_us = mapper.base_monotonic_us + 3_600_000_000;
        let future = mapper.to_instant(
            EventClock::Monotonic,
            (ev_us / 1_000_000) as i64,
            (ev_us % 1_000_000) as i64,
            now,
        );
        assert_eq!(future, now);
    }

    #[test]
    fn input_event_layout_matches_kernel_struct() {
        // struct input_event: two longs + type (2) + code (2) + value (4)
        #[cfg(target_pointer_width = "64")]
        assert_eq!(INPUT_EVENT_SIZE, 24);
        #[cfg(target_pointer_width = "32")]
        assert_eq!(INPUT_EVENT_SIZE, 16);
    }

    #[test]
    fn eviocgkey_matches_kernel_value_on_common_arches() {
        // EVIOCGKEY(96) == _IOR('E', 0x18, char[96]) == 0x80604518 on x86/arm/riscv
        #[cfg(not(any(
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "sparc",
            target_arch = "sparc64"
        )))]
        assert_eq!(eviocgkey(96), 0x8060_4518);
        // The bitmap covers KEY_CNT bits in 96 bytes on every word size
        assert_eq!(KEY_WORDS * std::mem::size_of::<libc::c_ulong>(), 96);
    }

    #[test]
    fn eviocgrab_matches_kernel_value_on_common_arches() {
        // EVIOCGRAB == _IOW('E', 0x90, int) == 0x40044590
        #[cfg(not(any(
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "sparc",
            target_arch = "sparc64"
        )))]
        assert_eq!(eviocgrab(), 0x4004_4590);
    }

    /// Logitech's USB vendor ID.
    const VENDOR_LOGITECH: u16 = 0x046d;

    #[test]
    fn wireless_keyboards_are_told_from_wired_ones() {
        let wireless = |id, name, sysfs: &str| is_wireless_link(id, name, Path::new(sysfs));
        // Bluetooth classic, and LE through bluetoothd's uhid device
        assert!(wireless(
            Some((BUS_BLUETOOTH, 0x05ac)),
            "Keychron K2",
            "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-10/1-10:1.0/bluetooth/hci0/\
             hci0:256/0005:05AC:024F.000A/input/input31/event22"
        ));
        assert!(wireless(
            Some((BUS_BLUETOOTH, VENDOR_LOGITECH)),
            "MX Keys Mini",
            "/sys/devices/virtual/misc/uhid/0005:046D:B369.0009/input/input30/event21"
        ));
        // A Logitech receiver's paired keyboard, renamed by hid-logitech-hidpp
        // so that its name gives nothing away: a HID device under another
        assert!(wireless(
            Some((BUS_USB, VENDOR_LOGITECH)),
            "Logitech K270",
            "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-2/1-2:1.2/0003:046D:C52B.0003/\
             0003:046D:4003.0004/input/input20/event7"
        ));
        // Receivers known by name
        for (vendor, name) in [
            (VENDOR_LOGITECH, "Logitech USB Receiver"),
            (0x1a2c, "Compx 2.4G Receiver"),
            (0x045e, "Microsoft Microsoft® Nano Transceiver v2.0"),
            (0x1a2c, "2.4G Wireless Keyboard"),
            (0x1532, "Razer Razer Dongle"),
        ] {
            assert!(
                wireless(
                    Some((BUS_USB, vendor)),
                    name,
                    "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-3/1-3:1.0/\
                     0003:1A2C:2124.0005/input/input9/event5"
                ),
                "{}",
                name
            );
        }
        // A Logitech keyboard on its cable keeps "LIGHTSPEED Wireless" in its
        // name; paired to its receiver it sits behind it
        let g915 = "Logitech G915 TKL LIGHTSPEED Wireless RGB Mechanical Gaming Keyboard";
        assert!(!wireless(
            Some((BUS_USB, VENDOR_LOGITECH)),
            g915,
            "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-4/1-4:1.0/0003:046D:C343.0006/\
             input/input11/event6"
        ));
        assert!(wireless(
            Some((BUS_USB, VENDOR_LOGITECH)),
            g915,
            "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-4/1-4:1.2/0003:046D:C545.0007/\
             0003:046D:408E.0008/input/input12/event7"
        ));
        // Corsair keyboards keep "Wireless" in their name on the cable too;
        // their receivers say what they are
        assert!(!wireless(
            Some((BUS_USB, 0x1b1c)),
            "Corsair CORSAIR K63 Wireless Mechanical Gaming Keyboard",
            "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-5/1-5:1.0/\
             0003:1B1C:1B45.0009/input/input14/event9"
        ));
        for name in [
            "Corsair CORSAIR SLIPSTREAM WIRELESS USB Receiver",
            "Corsair CORSAIR K57 RGB WIRELESS Gaming Dongle",
        ] {
            assert!(
                wireless(
                    Some((BUS_USB, 0x1b1c)),
                    name,
                    "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-5/1-5:1.0/\
                     0003:1B1C:1BA6.000A/input/input15/event10"
                ),
                "{}",
                name
            );
        }
        // Other makers' receivers may carry nothing but "Wireless": taking
        // one for a cable would turn its radio stalls into switch faults, so
        // the word still counts for them (also for a keyboard of theirs on
        // its cable, whose bounces then come with the wireless caveat)
        for (vendor, name) in [
            (0x3151, "YICHIP Wireless Device"),
            (0x1038, "SteelSeries SteelSeries Apex Pro Mini Wireless"),
            (0x0b05, "ASUSTeK ROG STRIX SCOPE II 96 WIRELESS"),
        ] {
            assert!(
                wireless(
                    Some((BUS_USB, vendor)),
                    name,
                    "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-6/1-6:1.0/\
                     0003:3151:3020.000B/input/input16/event11"
                ),
                "{}",
                name
            );
        }
        // Off USB nothing carries the name over a cable
        assert!(wireless(None, "Keychron K2 Wireless Keyboard", ""));
        // Cables: a USB keyboard and a laptop's own
        assert!(!wireless(
            Some((BUS_USB, 0x04d9)),
            "Holtek USB Keyboard",
            "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-1/1-1:1.0/0003:04D9:0169.0001/\
             input/input5/event3"
        ));
        assert!(!wireless(
            Some((BUS_I8042, 0x0001)),
            "AT Translated Set 2 keyboard",
            "/sys/devices/platform/i8042/serio0/input/input3/event2"
        ));
        // A laptop keyboard on I2C whose name happens to hold a hint: no radio
        assert!(!wireless(
            Some((BUS_I2C, 0x06cb)),
            "Wireless Hotkeys Keyboard",
            "/sys/devices/pci0000:00/0000:00:15.1/i2c_designware.1/i2c-2/\
             i2c-SYNA0001:00/0018:06CB:CE44.0002/input/input18/event16"
        ));
        // Nothing known about the device: not called wireless
        assert!(!wireless(None, "/dev/input/event9", ""));
        assert!(is_hid_device_dir("0003:046D:C52B.0003"));
        assert!(!is_hid_device_dir("1-2:1.2"));
        assert!(!is_hid_device_dir("0003:046D:C52B:0003"));
    }

    #[test]
    fn keyboards_on_a_bus_without_radio_are_known() {
        for bus in [BUS_I8042, BUS_I2C, BUS_SPI, BUS_HOST] {
            assert!(is_radio_free_bus(Some((bus, 0x0001))), "{:#x}", bus);
        }
        // USB may be a receiver, Bluetooth is a radio, a uinput device
        // (BUS_VIRTUAL) relays anything, and an unknown bus is not assumed
        for bus in [BUS_USB, BUS_BLUETOOTH, 0x06] {
            assert!(!is_radio_free_bus(Some((bus, 0x0001))), "{:#x}", bus);
        }
        assert!(!is_radio_free_bus(None));
    }

    #[test]
    fn keys_typed_on_a_wireless_keyboard_are_reported() {
        let file = std::env::temp_dir().join(format!("kt-evdev-bt-{}", std::process::id()));
        let raw = [
            key(30, 1, 1_000),
            syn(SYN_REPORT, 1_000),
            key(30, 0, 60_000),
            syn(SYN_REPORT, 60_000),
            key(48, 1, 90_000),
            syn(SYN_REPORT, 90_000),
        ];
        fs::write(&file, event_bytes(&raw)).unwrap();
        let mut bluetooth = fake_device("/dev/input/event-bt").unwrap();
        bluetooth.file = File::open(&file).unwrap();
        bluetooth.id.link = Link::Bluetooth;
        let _ = fs::remove_file(&file);
        let cable = fake_device("/dev/input/event-usb").unwrap();
        let laptop_file =
            std::env::temp_dir().join(format!("kt-evdev-i8042-{}", std::process::id()));
        fs::write(
            &laptop_file,
            event_bytes(&[key(18, 1, 2_000), syn(SYN_REPORT, 2_000)]),
        )
        .unwrap();
        let mut laptop = fake_device("/dev/input/event-i8042").unwrap();
        laptop.file = File::open(&laptop_file).unwrap();
        laptop.id.link = Link::Internal;
        let _ = fs::remove_file(&laptop_file);
        let (tx, _rx) = mpsc::channel();
        let mut listener = EvdevListener::with_devices(tx, vec![cable, bluetooth, laptop]);
        assert_eq!(listener.poll(), 4);
        assert_eq!(
            listener.take_wireless_keys(),
            vec![KeyCode::new(30), KeyCode::new(48)]
        );
        assert_eq!(listener.take_radio_free_keys(), vec![KeyCode::new(18)]);
        // Handed out once
        listener.poll();
        assert!(listener.take_wireless_keys().is_empty());
        assert!(listener.take_radio_free_keys().is_empty());
    }

    fn ev(event_type: u16, code: u16, value: i32, usec: libc::c_ulong) -> InputEvent {
        InputEvent {
            tv_sec: 0,
            tv_usec: usec,
            event_type,
            code,
            value,
        }
    }

    fn key(code: u16, value: i32, usec: libc::c_ulong) -> InputEvent {
        ev(EV_KEY, code, value, usec)
    }

    fn syn(code: u16, usec: libc::c_ulong) -> InputEvent {
        ev(EV_SYN, code, 0, usec)
    }

    fn key_state(down: &[u16]) -> KeyBits {
        let mut bits = [0 as libc::c_ulong; KEY_WORDS];
        for &code in down {
            bits[code as usize / ULONG_BITS] |= 1 << (code as usize % ULONG_BITS);
        }
        KeyBits(bits)
    }

    #[allow(clippy::unnecessary_cast)] // needed on 32-bit systems
    fn usec(event: &InputEvent) -> u64 {
        event.tv_usec as u64
    }

    /// Run raw events through a decoder; timestamps are `base + tv_usec`.
    fn decode(
        decoder: &mut DeviceDecoder,
        held: &mut HeldKeys,
        raw: &[InputEvent],
        kernel: Option<KeyBits>,
        base: Instant,
    ) -> Vec<(u64, u16, bool)> {
        let mut out = Vec::new();
        apply_raw_events(
            decoder,
            held,
            raw,
            || kernel,
            |e| base + Duration::from_micros(usec(e)),
            &mut out,
        );
        out.into_iter()
            .filter(|c| c.reported)
            .map(|c| {
                (
                    c.at.duration_since(base).as_micros() as u64,
                    c.code,
                    c.pressed,
                )
            })
            .collect()
    }

    #[test]
    fn decoder_reports_presses_and_releases_and_skips_repeats() {
        let mut d = DeviceDecoder::default();
        let mut held = HeldKeys::default();
        let base = Instant::now();
        let raw = [
            key(30, 1, 1_000),
            syn(SYN_REPORT, 1_000),
            key(30, 2, 500_000), // autorepeat
            key(30, 1, 500_100), // duplicate press
            key(30, 0, 600_000),
            key(30, 0, 600_100), // duplicate release
        ];
        assert_eq!(
            decode(&mut d, &mut held, &raw, None, base),
            vec![(1_000, 30, true), (600_000, 30, false)]
        );
        assert!(held.down.is_empty());
    }

    #[test]
    fn syn_dropped_releases_keys_the_kernel_no_longer_holds() {
        // A held, buffer overflow loses A's release: without a resync A
        // would look stuck until it is pressed again.
        let mut d = DeviceDecoder::default();
        let mut held = HeldKeys::default();
        let base = Instant::now();
        let raw = [
            key(30, 1, 1_000),
            syn(SYN_REPORT, 1_000),
            syn(SYN_DROPPED, 50_000),
            key(31, 1, 50_000), // part of the incomplete packet: discarded
            syn(SYN_REPORT, 50_000),
            key(32, 1, 60_000),
        ];
        let out = decode(&mut d, &mut held, &raw, Some(key_state(&[31])), base);
        // S's press was part of the incomplete packet, but the kernel says
        // S is down after it: the resync reports it, and its release later
        assert_eq!(
            out,
            vec![
                (1_000, 30, true),
                (50_000, 30, false),
                (50_000, 31, true),
                (60_000, 32, true)
            ]
        );
        assert_eq!(held.down, HashSet::from([31, 32]));
        assert_eq!(
            decode(&mut d, &mut held, &[key(31, 0, 70_000)], None, base),
            vec![(70_000, 31, false)]
        );
    }

    #[test]
    fn syn_dropped_reports_keys_that_went_down_in_the_lost_events() {
        // B pressed (and held) during the overflow: without the kernel's
        // state its press is lost and the key is invisible until released
        let mut d = DeviceDecoder::default();
        let mut held = HeldKeys::default();
        let base = Instant::now();
        let raw = [
            key(30, 1, 1_000),
            syn(SYN_DROPPED, 50_000),
            syn(SYN_REPORT, 50_000),
        ];
        let out = decode(&mut d, &mut held, &raw, Some(key_state(&[30, 48])), base);
        assert_eq!(out, vec![(1_000, 30, true), (50_000, 48, true)]);
        assert_eq!(held.down, HashSet::from([30, 48]));
        let out = decode(&mut d, &mut held, &[key(48, 0, 90_000)], None, base);
        assert_eq!(out, vec![(90_000, 48, false)]);
    }

    #[test]
    fn autorepeat_of_a_key_never_seen_down_is_a_press() {
        // Backspace jammed before the device was opened (key state not
        // readable): only its autorepeat arrives. It must show up as down
        // (and later stuck), not stay invisible until the sweep calls it dead.
        let mut d = DeviceDecoder::default();
        let mut held = HeldKeys::default();
        let base = Instant::now();
        let raw = [key(14, 2, 1_000), key(14, 2, 34_000), key(14, 2, 67_000)];
        assert_eq!(
            decode(&mut d, &mut held, &raw, None, base),
            vec![(1_000, 14, true)]
        );
        assert_eq!(
            decode(&mut d, &mut held, &[key(14, 0, 900_000)], None, base),
            vec![(900_000, 14, false)]
        );
        // Autorepeat of a key that was seen going down stays silent
        let raw = [key(30, 1, 1_000), key(30, 2, 500_000), key(30, 0, 600_000)];
        assert_eq!(
            decode(&mut d, &mut held, &raw, None, base),
            vec![(1_000, 30, true), (600_000, 30, false)]
        );
    }

    #[test]
    fn syn_dropped_keeps_keys_that_are_still_held() {
        // Holding a key through an overflow is normal and must not end the hold
        let mut d = DeviceDecoder::default();
        let mut held = HeldKeys::default();
        let base = Instant::now();
        let raw = [
            key(42, 1, 1_000),
            syn(SYN_DROPPED, 2_000),
            syn(SYN_REPORT, 2_000),
        ];
        let out = decode(&mut d, &mut held, &raw, Some(key_state(&[42])), base);
        assert_eq!(out, vec![(1_000, 42, true)]);
        assert_eq!(held.down, HashSet::from([42]));
        // The real release still arrives later
        let out = decode(&mut d, &mut held, &[key(42, 0, 900_000)], None, base);
        assert_eq!(out, vec![(900_000, 42, false)]);
    }

    #[test]
    fn syn_dropped_without_key_state_releases_all_held_keys() {
        let mut d = DeviceDecoder::default();
        let mut held = HeldKeys::default();
        let base = Instant::now();
        let raw = [
            key(30, 1, 1_000),
            key(31, 1, 2_000),
            syn(SYN_DROPPED, 3_000),
            syn(SYN_REPORT, 3_000),
        ];
        let out = decode(&mut d, &mut held, &raw, None, base);
        assert_eq!(
            out,
            vec![
                (1_000, 30, true),
                (2_000, 31, true),
                (3_000, 30, false),
                (3_000, 31, false)
            ]
        );
        assert!(held.down.is_empty());
    }

    #[test]
    fn key_held_on_two_devices_is_reported_once() {
        let (mut a, mut b) = (DeviceDecoder::default(), DeviceDecoder::default());
        let mut held = HeldKeys::default();
        let base = Instant::now();
        assert_eq!(
            decode(&mut a, &mut held, &[key(30, 1, 1_000)], None, base),
            vec![(1_000, 30, true)]
        );
        assert!(decode(&mut b, &mut held, &[key(30, 1, 1_100)], None, base).is_empty());
        // It is up once both have let go
        assert!(decode(&mut a, &mut held, &[key(30, 0, 1_200)], None, base).is_empty());
        assert_eq!(
            decode(&mut b, &mut held, &[key(30, 0, 1_300)], None, base),
            vec![(1_300, 30, false)]
        );
    }

    fn event_bytes(events: &[InputEvent]) -> Vec<u8> {
        events
            .iter()
            .flat_map(|e| {
                // SAFETY: InputEvent is a plain #[repr(C)] struct of integers
                // without padding on 64-bit targets.
                unsafe {
                    std::slice::from_raw_parts(
                        e as *const InputEvent as *const u8,
                        INPUT_EVENT_SIZE,
                    )
                }
                .to_vec()
            })
            .collect()
    }

    /// A device whose reads return scripted results, then WouldBlock.
    struct ScriptedDevice(std::collections::VecDeque<io::Result<Vec<u8>>>);

    impl Read for ScriptedDevice {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.0.pop_front() {
                Some(Ok(bytes)) => {
                    buf[..bytes.len()].copy_from_slice(&bytes);
                    Ok(bytes.len())
                }
                Some(Err(e)) => Err(e),
                None => Err(io::ErrorKind::WouldBlock.into()),
            }
        }
    }

    #[test]
    fn unplugged_device_is_reported_gone_after_its_last_events() {
        let mut device = ScriptedDevice(
            vec![
                Ok(event_bytes(&[key(30, 1, 1_000), key(30, 0, 2_000)])),
                Err(io::Error::from_raw_os_error(libc::EINTR)),
                Ok(event_bytes(&[key(31, 1, 3_000)])),
                Err(io::Error::from_raw_os_error(libc::ENODEV)),
            ]
            .into(),
        );
        let mut buffer = vec![0u8; INPUT_EVENT_SIZE * 64];
        let mut raw = Vec::new();
        assert_eq!(
            read_raw_events(&mut device, &mut buffer, &mut raw),
            DeviceRead::Gone
        );
        assert_eq!(raw.len(), 3);
        assert_eq!(raw[2].code, 31);
    }

    #[test]
    fn idle_device_is_drained_not_gone() {
        let mut device = ScriptedDevice(Default::default());
        let mut buffer = vec![0u8; INPUT_EVENT_SIZE * 64];
        let mut raw = Vec::new();
        assert_eq!(
            read_raw_events(&mut device, &mut buffer, &mut raw),
            DeviceRead::Drained
        );
        assert!(raw.is_empty());
    }

    fn fake_device(path: &str) -> io::Result<OpenDevice> {
        Ok(OpenDevice {
            file: File::open("/dev/null")?,
            path: PathBuf::from(path),
            id: KeyboardId {
                name: format!("Test keyboard {}", path),
                ..KeyboardId::default()
            },
            physical: path.to_string(),
            role: NodeRole::Keyboard,
            real_keys: true,
            typing: true,
            clock: EventClock::Monotonic,
            decoder: DeviceDecoder::default(),
            down_at_open: Vec::new(),
            opened_at: Instant::now(),
            typed: false,
            grabbed: Some(false),
        })
    }

    /// A keyboard's node as a scan finds it.
    fn fake_node(node: &str) -> NodeInfo {
        NodeInfo {
            node: node.to_string(),
            name: "Test keyboard".to_string(),
            ..NodeInfo::default()
        }
    }

    fn open_fake(node: &NodeInfo) -> io::Result<OpenDevice> {
        fake_device(node.path().to_str().unwrap())
    }

    /// A fake device that holds `down` when it is opened.
    fn fake_device_holding(path: &str, down: &[u16]) -> OpenDevice {
        let mut device = fake_device(path).unwrap();
        device.decoder.pressed = down.iter().copied().collect();
        device.down_at_open = down.to_vec();
        device
    }

    #[test]
    fn keys_down_when_a_device_is_opened_are_reported_pressed() {
        // Backspace jammed before launch, and Shift held on a keyboard that
        // is replugged: both are down, and their releases come through
        let (tx, rx) = mpsc::channel();
        let mut listener = EvdevListener::with_devices(
            tx,
            vec![fake_device_holding("/dev/input/event-t0", &[14])],
        );
        listener.add_new_devices(&[fake_node("event-t1")], |node| {
            Ok(fake_device_holding(
                node.path().to_str().unwrap(),
                &[42, 14],
            ))
        });
        assert_eq!(listener.poll(), 2);
        let events: Vec<(u16, KeyEventType)> =
            rx.try_iter().map(|e| (e.key.0, e.event_type)).collect();
        // Backspace held on both devices is one key down
        assert_eq!(
            events,
            vec![(14, KeyEventType::Press), (42, KeyEventType::Press)]
        );
        assert_eq!(listener.pressed_keys(), &HashSet::from([14, 42]));
        // A device found with nothing down reports nothing
        let (tx, rx) = mpsc::channel();
        let mut listener =
            EvdevListener::with_devices(tx, vec![fake_device("/dev/input/event-t2").unwrap()]);
        assert_eq!(listener.poll(), 0);
        assert!(rx.try_iter().next().is_none());
    }

    #[test]
    fn a_key_released_while_the_devices_open_is_not_left_down() {
        // `sudo keyboard-testkit` + Enter: Enter is still down when the
        // keyboard is opened, and comes up while the other devices are being
        // opened, before the listener starts. Its release must follow its
        // press, or the app sees Enter go down for good (a "Stuck key").
        let mut device = fake_device_holding("/dev/input/event-t3", &[28]);
        std::thread::sleep(Duration::from_millis(2));
        let us = monotonic_now_us();
        let at = |event_type, code, value| InputEvent {
            tv_sec: (us / 1_000_000) as libc::c_ulong,
            tv_usec: (us % 1_000_000) as libc::c_ulong,
            event_type,
            code,
            value,
        };
        let mut bytes = Vec::new();
        for ev in [at(EV_KEY, 28, 0), at(EV_SYN, SYN_REPORT, 0)] {
            // SAFETY: InputEvent is #[repr(C)] plain data, read back the
            // same way by read_raw_events
            bytes.extend_from_slice(unsafe {
                std::slice::from_raw_parts(&ev as *const InputEvent as *const u8, INPUT_EVENT_SIZE)
            });
        }
        let file = std::env::temp_dir().join(format!("kt-evdev-{}", std::process::id()));
        fs::write(&file, &bytes).unwrap();
        device.file = File::open(&file).unwrap();
        let _ = fs::remove_file(&file);
        // ...more devices are opened before the listener is created
        std::thread::sleep(Duration::from_millis(2));
        let (tx, rx) = mpsc::channel();
        let mut listener = EvdevListener::with_devices(tx, vec![device]);
        assert_eq!(listener.poll(), 2);
        let events: Vec<(u16, KeyEventType)> =
            rx.try_iter().map(|e| (e.key.0, e.event_type)).collect();
        assert_eq!(
            events,
            vec![(28, KeyEventType::Press), (28, KeyEventType::Release)]
        );
        assert!(listener.pressed_keys().is_empty());
    }

    #[test]
    fn only_devices_that_typed_count_as_a_lost_keyboard() {
        let (tx, _rx) = mpsc::channel();
        let keyboard = fake_device("/dev/input/event-k").unwrap();
        let yubikey = fake_device("/dev/input/event-y").unwrap();
        let mut listener = EvdevListener::with_devices(tx, vec![keyboard, yubikey]);
        listener.devices[0].typed = true;
        listener
            .typed_names
            .insert(listener.devices[0].id.name.clone());
        let now = Instant::now();
        let mut out = Vec::new();
        // The YubiKey (never typed on) is pulled out, then the keyboard
        listener.drop_device(1, now, &mut out);
        listener.drop_device(0, now, &mut out);
        let typed: Vec<(String, bool)> = listener
            .take_device_changes()
            .into_iter()
            .map(|c| match c {
                EvdevDeviceChange::Disconnected { path, typed, .. } => {
                    (path.display().to_string(), typed)
                }
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            typed,
            vec![
                ("/dev/input/event-y".to_string(), false),
                ("/dev/input/event-k".to_string(), true)
            ]
        );

        // The keyboard comes back as a new node and drops out again before
        // anything is typed on it: still the keyboard
        listener.add_new_devices(&[fake_node("event-k")], open_fake);
        listener.take_device_changes();
        listener.drop_device(0, now, &mut out);
        assert!(matches!(
            listener.take_device_changes()[..],
            [EvdevDeviceChange::Disconnected { typed: true, .. }]
        ));
    }

    #[test]
    fn lost_device_releases_its_keys_and_is_reported() {
        let (tx, rx) = mpsc::channel();
        let device = fake_device_holding("/dev/input/event-test0", &[30]);
        let mut listener = EvdevListener::with_devices(tx, vec![device]);

        let now = Instant::now();
        let mut out = Vec::new();
        listener.drop_device(0, now, &mut out);
        assert_eq!(
            out,
            vec![KeyChange {
                at: now,
                code: 30,
                pressed: false,
                reported: true,
            }]
        );
        assert_eq!(listener.device_count(), 0);
        assert!(listener.device_paths().is_empty());
        assert!(listener.pressed_keys().is_empty());
        assert_eq!(
            listener.take_device_changes(),
            vec![EvdevDeviceChange::Disconnected {
                path: PathBuf::from("/dev/input/event-test0"),
                name: "Test keyboard /dev/input/event-test0".to_string(),
                typed: true,
            }]
        );
        // Changes are handed out once
        assert!(listener.take_device_changes().is_empty());
        drop(rx);
    }

    #[test]
    fn rescan_adds_keyboards_that_appear() {
        let (tx, _rx) = mpsc::channel();
        let first = fake_device("/dev/input/event-test1").unwrap();
        let mut listener = EvdevListener::with_devices(tx, vec![first]);
        let found = vec![fake_node("event-test1"), fake_node("event-test2")];
        listener.add_new_devices(&found, open_fake);
        assert_eq!(listener.device_count(), 2);
        assert_eq!(
            listener.take_device_changes(),
            vec![EvdevDeviceChange::Connected {
                path: PathBuf::from("/dev/input/event-test2"),
                name: "Test keyboard /dev/input/event-test2".to_string(),
            }]
        );
        // Already open: nothing new
        listener.add_new_devices(&found, open_fake);
        assert_eq!(listener.device_count(), 2);
        assert!(listener.take_device_changes().is_empty());
        // A node that cannot be opened yet (permissions) is retried later
        listener.add_new_devices(&[fake_node("event-test3")], |_| {
            Err(io::ErrorKind::PermissionDenied.into())
        });
        assert_eq!(listener.device_count(), 2);
        assert!(listener.take_device_changes().is_empty());
    }

    /// A fake device whose queue holds `events`.
    fn fake_device_sending(path: &str, events: &[InputEvent]) -> OpenDevice {
        let name = path.replace('/', "-");
        let file = std::env::temp_dir().join(format!("kt{}-{}", name, std::process::id()));
        fs::write(&file, event_bytes(events)).unwrap();
        let mut device = fake_device(path).unwrap();
        device.file = File::open(&file).unwrap();
        let _ = fs::remove_file(&file);
        device
    }

    #[test]
    fn a_key_held_on_one_keyboard_stays_down_when_tapped_on_another() {
        // Backspace is jammed on the laptop; the user taps Backspace on the
        // USB keyboard
        let (tx, rx) = mpsc::channel();
        let laptop = fake_device_holding("/dev/input/event-l", &[14]);
        let usb = fake_device_sending(
            "/dev/input/event-u",
            &[key(14, 1, 1_000), key(14, 0, 60_000)],
        );
        let mut listener = EvdevListener::with_devices(tx, vec![laptop, usb]);
        listener.poll();
        let events: Vec<(u16, KeyEventType)> =
            rx.try_iter().map(|e| (e.key.0, e.event_type)).collect();
        assert_eq!(events, vec![(14, KeyEventType::Press)]);
        assert_eq!(listener.pressed_keys(), &HashSet::from([14]));
        // Whoever starts listening now is told since when it is down
        let held = listener.held_key_presses();
        assert_eq!(held.len(), 1);
        assert!(held[0].timestamp <= listener.devices[0].opened_at);
        // The laptop's keyboard goes away: up at last
        listener.drop_device(0, Instant::now(), &mut Vec::new());
        assert!(listener.pressed_keys().is_empty());
    }

    #[test]
    fn mouse_buttons_are_not_keys() {
        // One node of a keyboard with a touchpad sends both
        let mut d = DeviceDecoder::default();
        for button in [0x110, 0x111, 0x14a, 0x130] {
            assert_eq!(
                d.feed(&key(button, 1, 1_000)),
                RawOutcome::Nothing,
                "{button:#x}"
            );
        }
        assert_ne!(d.feed(&key(0x160, 1, 1_000)), RawOutcome::Nothing); // KEY_OK
    }

    /// The bits of `codes`.
    fn keys_of(codes: impl IntoIterator<Item = u16>) -> KeyBits {
        key_state(&codes.into_iter().collect::<Vec<_>>())
    }

    #[test]
    fn nodes_are_told_apart_by_their_keys() {
        let role = |codes: &[u16]| node_role(&key_state(codes));
        let letters: Vec<u16> = (16..=25).chain(30..=38).chain(44..=50).collect();
        assert_eq!(role(&letters), Some(NodeRole::Keyboard));
        // A separate numpad is a keyboard
        let numpad = [
            55, 69, 71, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 83, 96, 98,
        ];
        assert_eq!(role(&numpad), Some(NodeRole::Keyboard));
        // What the "more than 50 keys" rule left out: ThinkPad and Asus
        // hotkeys, the media keys of a USB keyboard, a macro pad, volume
        // buttons of a headset
        for hotkeys in [
            &[
                113, 114, 115, 120, 148, 190, 224, 225, 236, 248, 372, 466, 634,
            ][..],
            &[113, 114, 115, 163, 164, 165, 166],
            &[116, 142, 143],
            &[183, 184, 185, 186, 187, 188],
            &[114, 115],
        ] {
            assert_eq!(role(hotkeys), Some(NodeRole::Hotkeys), "{hotkeys:?}");
        }
        // A consumer control node can name hundreds of keys, no letters
        assert_eq!(node_role(&keys_of(128..=255)), Some(NodeRole::Hotkeys));
        // Mice, touchpads, gamepads, tablets and lid switches
        for other in [
            &[0x110, 0x111, 0x112][..],
            &[0x14a, 0x145],
            &[0x130, 0x131],
            &[],
        ] {
            assert_eq!(role(other), None, "{other:?}");
        }
    }

    #[test]
    fn sysfs_key_lists_are_read() {
        // Volume keys and mute, as sysfs prints them: most significant first
        let text = match ULONG_BITS {
            64 => "e000000000000 0",
            _ => "e0000 0 0 0",
        };
        let keys: Vec<u16> = KeyBits::parse(text).iter().collect();
        assert_eq!(keys, vec![113, 114, 115]);
        assert_eq!(KeyBits::parse(""), KeyBits::default());
    }

    /// A node below `/sys/devices`, on USB unless changed.
    fn node_at(node: &str, name: &str, path: &str) -> NodeInfo {
        NodeInfo {
            name: name.to_string(),
            bus: Some(BUS_USB),
            sysfs_path: PathBuf::from(format!("/sys/devices/{path}/{node}")),
            ..fake_node(node)
        }
    }

    const USB: &str = "pci0000:00/0000:00:14.0/usb1";

    #[test]
    fn links_of_virtual_devices_and_receivers() {
        let keychron = |product, name| NodeInfo {
            vendor: 0x3434,
            product,
            ..node_at(
                "event5",
                name,
                &format!("{USB}/1-3/1-3:1.0/0003:3434:0331.0005/input/input9"),
            )
        };
        assert_eq!(
            link_of(&keychron(0x0331, "Keychron Keychron V3")),
            Link::Usb
        );
        assert_eq!(
            link_of(&keychron(0xd030, "Keychron Keychron Link ")),
            Link::Receiver
        );
        // keyd claims to be on USB; other programs name other buses
        for bus in [Some(BUS_USB), Some(0x06), None] {
            let keyd = NodeInfo {
                bus,
                ..node_at("event20", "keyd virtual keyboard", "virtual/input/input20")
            };
            assert_eq!(link_of(&keyd), Link::Virtual, "{bus:?}");
        }
        // The kernel's hotkey drivers live there too, and Bluetooth LE
        // keyboards next door
        let hp = NodeInfo {
            bus: Some(BUS_HOST),
            ..node_at("event8", "HP WMI hotkeys", "virtual/input/input8")
        };
        assert_eq!(link_of(&hp), Link::Internal);
        let mx_keys = NodeInfo {
            bus: Some(BUS_BLUETOOTH),
            ..node_at(
                "event21",
                "MX Keys Mini",
                "virtual/misc/uhid/0005:046D:B369.0009/input/input30",
            )
        };
        assert_eq!(link_of(&mx_keys), Link::Bluetooth);
        let laptop = NodeInfo {
            bus: Some(BUS_I8042),
            ..node_at(
                "event3",
                "AT Translated Set 2 keyboard",
                "platform/i8042/serio0/input/input3",
            )
        };
        assert_eq!(link_of(&laptop), Link::Internal);
    }

    #[test]
    fn nodes_of_one_keyboard_belong_together() {
        let at = |path: &str| physical_device(&node_at("event7", "Some Keyboard", path));
        let v3 = at(&format!(
            "{USB}/1-2/1-2:1.0/0003:3434:0331.0001/input/input7"
        ));
        // Its media keys, and the same port after a replug
        assert_eq!(
            v3,
            at(&format!(
                "{USB}/1-2/1-2:1.1/0003:3434:0331.0002/input/input9"
            ))
        );
        assert_eq!(
            v3,
            at(&format!(
                "{USB}/1-2/1-2:1.0/0003:3434:0331.0042/input/input61"
            ))
        );
        // A second one of the same model, behind a hub or not
        assert_ne!(
            v3,
            at(&format!(
                "{USB}/1-3/1-3:1.0/0003:3434:0331.0003/input/input12"
            ))
        );
        assert_ne!(
            v3,
            at(&format!(
                "{USB}/1-2/1-2.4/1-2.4:1.0/0003:3434:0331.0003/input/input12"
            ))
        );
        // Two keyboards paired to one receiver
        let paired = |id: &str| {
            at(&format!(
                "{USB}/1-2/1-2:1.2/0003:046D:C52B.0003/0003:046D:{id}/input/input20"
            ))
        };
        assert_eq!(paired("4003.0004"), paired("4003.0009"));
        assert_ne!(paired("4003.0004"), paired("4024.0005"));
        // Bluetooth: the connection's path changes, the address stays
        let bluetooth = |path: &str, uniq: &str| {
            physical_device(&NodeInfo {
                bus: Some(BUS_BLUETOOTH),
                uniq: uniq.to_string(),
                ..node_at("event7", "K2", path)
            })
        };
        let one = bluetooth(
            "virtual/misc/uhid/0005:05AC:024F.0009/input/input30",
            "dc:2c:26:00:00:01",
        );
        assert_eq!(
            one,
            bluetooth(
                "virtual/misc/uhid/0005:05AC:024F.0011/input/input44",
                "dc:2c:26:00:00:01"
            )
        );
        assert_ne!(
            one,
            bluetooth(
                "virtual/misc/uhid/0005:05AC:024F.0010/input/input31",
                "dc:2c:26:00:00:02"
            )
        );
        // Two virtual keyboards, and no sysfs at all
        assert_ne!(
            at("virtual/input/input20"),
            physical_device(&node_at("event8", "x", "virtual/input/input21"))
        );
        let bare = |name: &str| {
            physical_device(&NodeInfo {
                name: name.to_string(),
                ..fake_node("event7")
            })
        };
        assert_eq!(
            bare("Keychron Keychron V3"),
            bare("Keychron Keychron V3 System Control")
        );
        assert_ne!(bare("Keychron Keychron V3"), bare("Holtek USB Keyboard"));
    }

    #[test]
    fn keyboards_are_called_what_they_are() {
        for (name, product) in [
            ("Keychron Keychron V3", "Keychron V3"),
            ("Keychron Keychron V3 System Control", "Keychron V3"),
            (
                "Corsair CORSAIR K63 Wireless Mechanical Gaming Keyboard",
                "CORSAIR K63 Wireless Mechanical Gaming Keyboard",
            ),
            (
                "AT Translated Set 2 keyboard",
                "AT Translated Set 2 keyboard",
            ),
            (
                "Logitech USB Receiver Consumer Control",
                "Logitech USB Receiver",
            ),
            ("Consumer Control", "Consumer Control"),
            // Taking the repeated word away would leave nothing useful
            ("Razer Razer", "Razer Razer"),
        ] {
            assert_eq!(product_name(name), product);
        }
    }

    #[test]
    fn a_node_is_read_from_sysfs() {
        let root = std::env::temp_dir().join(format!("kt-sysfs-{}", std::process::id()));
        let device = root.join("event7/device");
        fs::create_dir_all(device.join("capabilities")).unwrap();
        fs::create_dir_all(device.join("id")).unwrap();
        for (file, text) in [
            ("name", "Keychron Keychron V3\n"),
            ("capabilities/key", "e000000000000 0\n"),
            ("id/bustype", "0003\n"),
            ("id/vendor", "3434\n"),
            ("id/product", "0331\n"),
        ] {
            fs::write(device.join(file), text).unwrap();
        }
        let node = NodeInfo::read(&root, "event7");
        let nothing = NodeInfo::read(&root, "event8");
        let _ = fs::remove_dir_all(&root);
        assert_eq!(
            node.keyboard_id().to_string(),
            "Keychron V3 (USB, 3434:0331)"
        );
        assert_eq!(node.role(), Some(NodeRole::Hotkeys));
        assert_eq!(node.path(), Path::new("/dev/input/event7"));
        assert_eq!(nothing.name, "/dev/input/event8");
        assert_eq!(nothing.role(), None);
    }

    /// Make `device` a node that is part of physical device `physical`.
    fn part_of(mut device: OpenDevice, physical: &str, name: &str, role: NodeRole) -> OpenDevice {
        device.physical = physical.to_string();
        device.id.name = name.to_string();
        device.role = role;
        device.typing = role == NodeRole::Keyboard;
        device
    }

    #[test]
    fn hotkeys_are_kept_apart_from_typing() {
        let (tx, rx) = mpsc::channel();
        let hotkeys = |n: &str, events: &[InputEvent]| {
            let device = fake_device_sending(&format!("/dev/input/event-h{n}"), events);
            let mut device = part_of(device, n, n, NodeRole::Hotkeys);
            device.real_keys = false;
            device
        };
        let tap = |code, at| [key(code, 1, at), key(code, 0, at + 100)];
        // Asus drivers: Fn+F2 (Wi-Fi) from one node, brightness from two
        let mut wmi = tap(238, 1_000).to_vec();
        wmi.extend(tap(224, 500_000));
        // ...and mute, which the keyboard sends as well
        wmi.extend(tap(113, 900_500));
        let keyboard = fake_device_sending("/dev/input/event-hk", &tap(113, 900_000));
        let usb = |path, role, code| {
            part_of(
                fake_device_sending(path, &tap(code, 2_000_000)),
                "usb",
                "Keychron V3",
                role,
            )
        };
        let mut listener = EvdevListener::with_devices(
            tx,
            vec![
                keyboard,
                hotkeys("Asus WMI hotkeys", &wmi),
                hotkeys("Video Bus", &tap(224, 501_000)),
                // The media keys of a keyboard are switches like the others,
                // whichever node is found first
                usb("/dev/input/event-hm", NodeRole::Hotkeys, 115),
                usb("/dev/input/event-hu", NodeRole::Keyboard, 30),
            ],
        );
        assert_eq!(listener.keyboard_count(), 2);
        assert_eq!(listener.poll(), 6);
        let presses = |events: Vec<KeyEvent>| -> Vec<u16> {
            let pressed = events
                .iter()
                .filter(|e| e.event_type == KeyEventType::Press);
            pressed.map(|e| e.key.0).collect()
        };
        let mut typed = presses(rx.try_iter().collect());
        typed.sort_unstable();
        assert_eq!(typed, vec![30, 113, 115]);
        let hot = listener.take_hotkeys();
        assert_eq!(hot.len(), 4, "a release for each press: {hot:?}");
        assert_eq!(presses(hot), vec![238, 224]);
        let sources: Vec<(String, u16)> = listener
            .take_key_sources()
            .into_iter()
            .map(|s| (s.keyboard.name, s.key.0))
            .collect();
        assert!(sources.contains(&("Keychron V3".to_string(), 115)));
        assert_eq!(sources.len(), 3);

        let mut path = InputPath::default();
        listener.update_input_path(&mut path);
        assert_eq!(path.attached.len(), 2);
        assert_eq!(path.hotkey_devices, vec!["Asus WMI hotkeys", "Video Bus"]);
        // A hotkey device going away is not the keyboard's loss
        listener.drop_device(1, Instant::now(), &mut Vec::new());
        assert!(matches!(
            listener.take_device_changes()[..],
            [EvdevDeviceChange::Disconnected { typed: false, .. }]
        ));
    }

    #[test]
    fn a_keyboard_taken_by_a_remapper_is_named() {
        let (tx, rx) = mpsc::channel();
        let mut k2 = part_of(
            fake_device("/dev/input/event-g1").unwrap(),
            "k2",
            "K2",
            NodeRole::Keyboard,
        );
        k2.id.link = Link::Bluetooth;
        k2.grabbed = Some(true);
        // Its media keys are not asked about
        let mut media = part_of(
            fake_device("/dev/input/event-g2").unwrap(),
            "k2",
            "K2",
            NodeRole::Hotkeys,
        );
        media.grabbed = None;
        let mut keyd = part_of(
            fake_device_sending("/dev/input/event-g3", &[key(30, 1, 1_000)]),
            "keyd",
            "keyd virtual keyboard",
            NodeRole::Keyboard,
        );
        keyd.id.link = Link::Virtual;
        let mut listener = EvdevListener::with_devices(tx, vec![k2, media, keyd]);
        listener.poll();
        let mut path = InputPath::default();
        listener.update_input_path(&mut path);
        assert_eq!(path.grabbed, vec!["K2"]);
        assert_eq!(path.attached.len(), 1);
        assert_eq!(path.attached[0].name, "keyd virtual keyboard");
        // The radio is still in the way of what the remapper sends
        assert_eq!(listener.take_wireless_keys(), vec![KeyCode::new(30)]);
        drop(rx);
    }

    #[test]
    fn two_keyboards_of_one_model_have_different_names() {
        let (tx, _rx) = mpsc::channel();
        let v3 = |path: &str, port: &str, role| {
            part_of(fake_device(path).unwrap(), port, "Keychron V3", role)
        };
        let listener = EvdevListener::with_devices(
            tx,
            vec![
                v3("/dev/input/event-m1", "1-2", NodeRole::Keyboard),
                v3("/dev/input/event-m2", "1-2", NodeRole::Hotkeys),
                v3("/dev/input/event-m3", "1-3", NodeRole::Keyboard),
                v3("/dev/input/event-m4", "1-3", NodeRole::Keyboard),
            ],
        );
        let names: Vec<&str> = listener
            .devices
            .iter()
            .map(|d| d.id.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "Keychron V3",
                "Keychron V3",
                "Keychron V3 #2",
                "Keychron V3 #2"
            ]
        );
        assert_eq!(listener.keyboard_count(), 2);
    }

    #[test]
    fn devices_are_listed_by_keyboard() {
        let letters: Vec<u16> = (16..=25).chain(30..=38).chain(44..=50).collect();
        let listed = |mut node: NodeInfo, codes: &[u16], unreadable, grabbed| {
            node.keys = Some(key_state(codes));
            ListedDevice {
                node,
                unreadable,
                grabbed,
            }
        };
        let v3 = |node: &str, name: &str, interface: &str| NodeInfo {
            vendor: 0x3434,
            product: 0x0331,
            ..node_at(
                node,
                name,
                &format!("{USB}/1-2/1-2:1.{interface}/0003:3434:0331.0001/input/input7"),
            )
        };
        let laptop = NodeInfo {
            bus: Some(BUS_I8042),
            vendor: 1,
            product: 1,
            ..node_at(
                "event3",
                "AT Translated Set 2 keyboard",
                "platform/i8042/serio0/input/input3",
            )
        };
        let video = NodeInfo {
            bus: Some(BUS_HOST),
            ..node_at("event10", "Video Bus", "LNXSYSTM:00/input/input10")
        };
        let list = device_list(
            &[
                listed(laptop, &letters, false, true),
                listed(
                    v3("event7", "Keychron Keychron V3", "0"),
                    &letters,
                    true,
                    false,
                ),
                listed(
                    v3("event9", "Keychron Keychron V3 Consumer Control", "1"),
                    &[113, 114],
                    true,
                    false,
                ),
                listed(video, &[224, 225], false, false),
            ],
            false,
        );
        assert_eq!(
            list,
            "Keyboards:\n  \
             /dev/input/event3     AT Translated Set 2 keyboard (built-in or PS/2)  \
             - in use by another program (a key remapper?)\n  \
             /dev/input/event7     Keychron V3 (USB, 3434:0331), with event9  \
             - not readable without sudo\n\n\
             Other devices with keys (media, brightness, vendor keys):\n  \
             /dev/input/event10    Video Bus"
        );
    }

    #[test]
    fn why_no_keyboard_is_read_is_known() {
        let denied = EvdevError::PermissionDenied("K2".to_string()).no_raw_input();
        assert!(matches!(denied, NoRawInput::PermissionDenied { .. }));
        assert_eq!(EvdevError::NoDevices.no_raw_input(), NoRawInput::NoKeyboard);
        assert_eq!(
            EvdevError::EnumerationFailed(String::new()).no_raw_input(),
            NoRawInput::NoInputDevices
        );
    }

    #[test]
    fn only_keyboards_that_may_not_be_opened_are_unreadable() {
        let (tx, _rx) = mpsc::channel();
        let mut listener = EvdevListener::with_devices(tx, Vec::new());
        let node = |n: &str, name: &str, codes| NodeInfo {
            name: name.to_string(),
            keys: Some(keys_of(codes)),
            ..fake_node(n)
        };
        let found = [
            node("event-p1", "Keychron Keychron V3", 1..=88),
            node("event-p2", "Power Button", 116..=116),
        ];
        listener.add_new_devices(&found, |_| Err(io::ErrorKind::PermissionDenied.into()));
        assert_eq!(listener.unreadable, vec!["Keychron V3"]);
        // Gone since the scan: not a question of permissions
        listener.add_new_devices(&found, |_| Err(io::Error::from_raw_os_error(libc::ENODEV)));
        assert!(listener.unreadable.is_empty());
    }
}
