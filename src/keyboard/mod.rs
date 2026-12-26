//! Keyboard event handling and state management
//!
//! This module provides the core keyboard input infrastructure for the TestKit.
//!
//! ## Components
//!
//! - [`KeyEvent`] - Represents a single keyboard event with timing data
//! - [`KeyEventType`] - Press or Release event types
//! - [`KeyboardListener`] - Converts crossterm key events for test processing
//! - [`TerminalKeys`] - Which key a terminal's key event stands for
//! - [`KeyboardState`] - Tracks per-key and global state statistics
//! - [`KeyState`] - Per-key metrics (press count, durations, polling intervals)
//! - [`KeyCode`] - Platform-independent key identifier (Linux evdev scancodes)
//! - [`KeyInfo`] - Key metadata including name, label, and position
//! - [`chord`] - Keys that send a whole shortcut, such as the Copilot key
//! - [`coverage`] - Which keys a keyboard of a given size and layout has
//! - [`device`] - Which keyboard is being tested and how it is connected
//! - [`detect`] - The layout and language the system is configured for
//! - [`legends`] - What is printed on the keys, by keyboard language
//! - [`remap`] - Key remapping and OEM/FN key restoration
//!
//! ## Usage
//!
//! ```no_run
//! use keyboard_testkit::keyboard::{KeyboardListener, KeyboardState, KeyEvent};
//! use std::sync::mpsc;
//!
//! // Create event channel
//! let (tx, rx) = mpsc::channel::<KeyEvent>();
//!
//! // Create listener and state tracker
//! let mut listener = KeyboardListener::new(tx);
//! let mut state = KeyboardState::new();
//!
//! // Poll for events
//! listener.poll();
//!
//! // Process received events
//! while let Ok(event) = rx.try_recv() {
//!     state.process_event(&event);
//! }
//! ```

pub mod chord;
pub mod coverage;
pub mod detect;
pub mod device;
mod event;
pub mod keymap;
pub mod layout;
pub mod legends;
pub mod remap;
mod state;
mod terminal;

#[cfg(target_os = "linux")]
pub mod evdev_listener;

pub use coverage::{key_plan, FormFactor, KeySection, SectionPlan};
pub use detect::{usual_layout, SystemKeyboard};
pub use device::{
    main_keyboard, InputPath, KeySource, KeyboardId, KeyboardUse, Link, NoRawInput, PressKind,
    SourceWatch,
};
pub use event::{KeyEvent, KeyEventType, KeyboardListener, AUTO_RELEASE_TIMEOUT};
pub use keymap::{get_key_info, key_name, KeyCode, KeyInfo, KEYMAP};
pub use layout::{KeyboardLayout, LayoutChoice};
pub use legends::Legend;
pub use state::{KeyState, KeyboardState};
pub(crate) use terminal::is_other_script;
pub use terminal::{crossterm_to_keycode, LayoutTrust, TerminalKeys, TerminalKind};

#[cfg(target_os = "linux")]
pub use evdev_listener::{evdev_status, is_evdev_available, EvdevDeviceChange, EvdevListener};
