//! Which keyboard is being tested, and how it is connected
//!
//! What a result means depends on the connection: a radio stall can look
//! like switch chatter, a laptop's own keyboard has no USB polling rate, and
//! a remapper's virtual keyboard says nothing about the switches behind it.

use std::fmt;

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

/// The keyboard most presses came from.
pub fn main_keyboard(keyboards: &[KeyboardUse]) -> Option<&KeyboardUse> {
    keyboards.iter().max_by_key(|k| k.presses)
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
}
