//! Keyboard TestKit - Portable keyboard testing utility
//!
//! A single-executable keyboard diagnostic tool for USB portability.
//!
//! ## Mapper Daemon Mode (Linux)
//!
//! Run as a key mapping daemon for special keyboard keys:
//! ```bash
//! sudo keyboard-testkit --mapper                    # Use config file mappings
//! sudo keyboard-testkit --mapper --preset asus-g14  # Use ASUS G14 preset
//! sudo keyboard-testkit --mapper-install             # Install as systemd service
//! sudo keyboard-testkit --mapper-uninstall           # Remove systemd service
//! sudo keyboard-testkit --list-presets               # Show available presets
//! ```

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

// Lightweight logging macros to replace log + env_logger crates.
// info!/error! print to stderr, so they are only used outside the TUI (the
// mapper, before the alternate screen is entered); inside it messages go to
// the status line.
macro_rules! info    { ($($arg:tt)*) => { eprintln!("[INFO]  {}", format_args!($($arg)*)) } }
#[cfg_attr(not(target_os = "linux"), allow(unused_macros))]
macro_rules! error   { ($($arg:tt)*) => { eprintln!("[ERROR] {}", format_args!($($arg)*)) } }

use crossterm::{
    cursor,
    event::{
        self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
        EnableFocusChange, EnableMouseCapture, Event, KeyCode as CtKeyCode, KeyEvent as CtKeyEvent,
        KeyEventKind, KeyModifiers, KeyboardEnhancementFlags, MouseEventKind,
        PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};
use std::io::stdout;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use keyboard_testkit::{
    config::{Config, KeyboardConfig},
    keyboard::{
        keymap, FormFactor, InputPath, KeyCode, KeyEvent, KeyboardListener, LayoutChoice, Legend,
        SystemKeyboard, TerminalKeys, TerminalKind,
    },
    report::{new_file_name, SessionReport},
    tests::InputSource,
    ui::{draw, App, AppState, AppView},
};

#[cfg(target_os = "linux")]
use keyboard_testkit::keyboard::{
    evdev_listener::{list_devices, EvdevError},
    EvdevDeviceChange, EvdevListener, NoRawInput, PressKind, SourceWatch,
};

#[cfg(target_os = "linux")]
use keyboard_testkit::mapper;

/// Restore the terminal to its original state after a panic.
fn restore_terminal() {
    let _ = leave_tui(
        &mut std::io::stdout(),
        KEYBOARD_ENHANCED.swap(false, Ordering::SeqCst),
    );
    let _ = disable_raw_mode();
}

/// Enter the TUI screen, where pasted text arrives as such and not as
/// keystrokes nobody made: keys that never come up, and commands.
fn enter_tui(out: &mut impl std::io::Write) -> std::io::Result<()> {
    execute!(out, EnterAlternateScreen, EnableMouseCapture)?;
    // (Old Windows consoles do not have it)
    let _ = execute!(out, EnableBracketedPaste);
    Ok(())
}

/// Leave the TUI screen: undo [`push_keyboard_flags`] (if `enhanced`) while
/// still on the alternate screen, whose flag stack they were pushed on, then
/// switch back to the shell's screen and show the cursor ratatui hid. A mode
/// that cannot be undone does not keep the others from it.
fn leave_tui(out: &mut impl std::io::Write, enhanced: bool) -> std::io::Result<()> {
    if enhanced {
        // (Windows has no such flags)
        let _ = pop_keyboard_flags(out);
    }
    let _ = execute!(out, DisableBracketedPaste);
    execute!(out, LeaveAlternateScreen, DisableMouseCapture, cursor::Show)
}

/// Whether kitty keyboard-protocol enhancement flags were pushed (must be popped on exit).
static KEYBOARD_ENHANCED: AtomicBool = AtomicBool::new(false);

/// What the terminal can tell about keys, once it was asked.
#[derive(Default)]
struct TerminalSupport {
    /// Whether it speaks the kitty keyboard protocol
    kitty: Option<bool>,
}

impl TerminalSupport {
    /// The input source the terminal is: with key releases where it supports
    /// them (kitty, foot, Ghostty, Alacritty 0.13+, WezTerm with
    /// enable_kitty_keyboard = true); Windows consoles report them natively.
    fn source(&mut self) -> InputSource {
        let releases = cfg!(windows)
            || *self.kitty.get_or_insert_with(|| {
                matches!(
                    crossterm::terminal::supports_keyboard_enhancement(),
                    Ok(true)
                )
            });
        if releases {
            InputSource::TerminalWithRelease
        } else {
            InputSource::TerminalPressOnly
        }
    }
}

/// Have the terminal report key releases (kitty keyboard protocol) while it
/// is the test input, and only then: evdev has real releases already, and
/// leaves the terminal in its normal mode.
///
/// Call it on the alternate screen: terminals keep separate flag stacks for
/// the main and alternate screens, so flags pushed before entering it would
/// not apply to the TUI (presses only, no releases) and would be left
/// active on the shell's screen after exit.
fn report_key_releases(out: &mut impl std::io::Write, source: InputSource) {
    let wanted = source == InputSource::TerminalWithRelease && !cfg!(windows);
    if KEYBOARD_ENHANCED.load(Ordering::SeqCst) == wanted {
        return;
    }
    let done = if wanted {
        push_keyboard_flags(out)
    } else {
        pop_keyboard_flags(out)
    };
    if done.is_ok() {
        KEYBOARD_ENHANCED.store(wanted, Ordering::SeqCst);
    }
}

/// Ask for press/repeat/release events for every key, modifiers included, and
/// to be told when the window loses the keyboard focus: keys let go after that
/// are not reported.
fn push_keyboard_flags(out: &mut impl std::io::Write) -> std::io::Result<()> {
    let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
        | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
        | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES;
    execute!(out, PushKeyboardEnhancementFlags(flags), EnableFocusChange)
}

/// Undo [`push_keyboard_flags`].
fn pop_keyboard_flags(out: &mut impl std::io::Write) -> std::io::Result<()> {
    execute!(out, PopKeyboardEnhancementFlags, DisableFocusChange)
}

/// Global flag for signal handler to indicate shutdown.
static SIGNAL_RUNNING: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();

/// Install a signal handler that sets the running flag to false on SIGINT/SIGTERM.
fn install_signal_handler(running: Arc<AtomicBool>) {
    SIGNAL_RUNNING.get_or_init(|| running.clone());

    #[cfg(unix)]
    {
        // SAFETY: The handler only performs an atomic store, which is
        // async-signal-safe. SIGNAL_RUNNING is initialized above before
        // signal() is called.
        unsafe {
            extern "C" fn handler(_sig: libc::c_int) {
                if let Some(flag) = SIGNAL_RUNNING.get() {
                    flag.store(false, Ordering::SeqCst);
                }
            }
            libc::signal(libc::SIGINT, handler as *const () as libc::sighandler_t);
            libc::signal(libc::SIGTERM, handler as *const () as libc::sighandler_t);
        }
    }

    // On non-Unix platforms, Ctrl+C is handled by crossterm's raw mode event loop.
    #[cfg(not(unix))]
    {
        let _ = running;
    }
}

/// The options that take a value.
const VALUE_OPTIONS: [&str; 6] = [
    "--config",
    "--preset",
    "--device",
    "--size",
    "--layout",
    "--legends",
];

/// The options without a value.
const FLAGS: [&str; 11] = [
    "--auto",
    "--auto-test",
    "--mapper",
    "--mapper-install",
    "--mapper-uninstall",
    "--list-presets",
    "--list-devices",
    "--help",
    "-h",
    "--version",
    "-V",
];

/// Check the command line (without the program's name) and split every
/// `--option=value` in two, so that the rest only knows one form.
///
/// What the program does not know or cannot follow is an error: ignored, it
/// would have the user test something else than they asked for.
fn check_args(args: impl IntoIterator<Item = String>) -> std::result::Result<Vec<String>, String> {
    let mut args = args.into_iter();
    let mut checked: Vec<String> = Vec::new();
    while let Some(arg) = args.next() {
        let (name, joined) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        if VALUE_OPTIONS.contains(&name) {
            let value = joined
                .or_else(|| args.next())
                .filter(|value| !value.is_empty() && !value.starts_with("--"))
                .ok_or_else(|| value_missing(name))?;
            if checked.iter().any(|a| a == name) {
                return Err(format!("{name} can only be given once"));
            }
            checked.extend([name.to_string(), value]);
        } else if !FLAGS.contains(&name) {
            return Err(if name.starts_with('-') {
                format!("Unknown option {name} (--help lists the options)")
            } else {
                format!("'{arg}' belongs to no option (see --help)")
            });
        } else if joined.is_some() {
            return Err(format!("{name} takes no value"));
        } else {
            checked.push(arg);
        }
    }
    let has = |option: &str| checked.iter().any(|a| a == option);
    if has("--mapper-install") && has("--device") {
        return Err(
            "--device does not work with --mapper-install: the service looks for the \
             keyboard at every start, when its path may be another one"
                .to_string(),
        );
    }
    if has("--preset") && !checked.iter().any(|a| a.starts_with("--mapper")) {
        return Err("--preset: only works with --mapper or --mapper-install".to_string());
    }
    Ok(checked)
}

/// What to say about an option that lacks its value.
fn value_missing(name: &str) -> String {
    match name {
        "--config" => format!("{name}: give the path of a config file"),
        "--preset" => format!("{name}: give the name of a preset (see --list-presets)"),
        "--device" => format!("{name}: give the path of a keyboard (see --list-devices)"),
        // These list the values there are
        _ => keyboard_args(&mut KeyboardConfig::default(), &[name.to_string()])
            .err()
            .unwrap_or_default(),
    }
}

/// Parse CLI arguments (see [`check_args`]) and return the mode to run
fn parse_args(args: &[String]) -> CliMode {
    // First of all: asked for help, no other option may do its work
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return CliMode::Help;
    }

    if args.iter().any(|a| a == "--version" || a == "-V") {
        return CliMode::Version;
    }

    // Check for mapper-related flags
    if args.iter().any(|a| a == "--mapper") {
        let preset = args
            .windows(2)
            .find(|w| w[0] == "--preset")
            .map(|w| w[1].clone());

        let device = args
            .windows(2)
            .find(|w| w[0] == "--device")
            .map(|w| std::path::PathBuf::from(&w[1]));

        return CliMode::Mapper { preset, device };
    }

    if args.iter().any(|a| a == "--mapper-install") {
        let preset = args
            .windows(2)
            .find(|w| w[0] == "--preset")
            .map(|w| w[1].clone());
        return CliMode::MapperInstall { preset };
    }

    if args.iter().any(|a| a == "--mapper-uninstall") {
        return CliMode::MapperUninstall;
    }

    if args.iter().any(|a| a == "--list-presets") {
        return CliMode::ListPresets;
    }

    if args.iter().any(|a| a == "--list-devices") {
        return CliMode::ListDevices;
    }

    CliMode::Tui {
        auto_start: args.iter().any(|a| a == "--auto" || a == "--auto-test"),
    }
}

/// The `--config <path>` option: a config file other than the default one.
fn config_arg(args: &[String]) -> Option<std::path::PathBuf> {
    args.windows(2)
        .find(|w| w[0] == "--config")
        .map(|w| std::path::PathBuf::from(&w[1]))
}

/// The `--device <path>` option of the TUI: the one keyboard to test.
fn device_arg(args: &[String]) -> std::result::Result<Option<std::path::PathBuf>, String> {
    let Some(at) = args.iter().position(|a| a == "--device") else {
        return Ok(None);
    };
    match args.get(at + 1).filter(|v| !v.starts_with("--")) {
        Some(path) if cfg!(target_os = "linux") => Ok(Some(path.into())),
        Some(_) => Err("--device: only works on Linux".to_string()),
        None => Err("--device: give the path of a keyboard (see --list-devices)".to_string()),
    }
}

/// Override the keyboard settings with `--size`, `--layout` and `--legends`.
fn keyboard_args(config: &mut KeyboardConfig, args: &[String]) -> std::result::Result<(), String> {
    let option = |name: &str| {
        args.iter().position(|a| a == name).map(|i| {
            args.get(i + 1)
                .filter(|v| !v.starts_with("--"))
                .cloned()
                .unwrap_or_default()
        })
    };
    let unknown = |name: &str, value: &str, known: String| {
        Err(format!("{name}: '{value}' is not one of: {known}"))
    };
    if let Some(size) = option("--size") {
        let ids = FormFactor::ALL.map(|f| f.id()).join(", ");
        match FormFactor::from_id(&size) {
            Some(f) => config.size = f,
            None => return unknown("--size", &size, ids),
        }
    }
    if let Some(layout) = option("--layout") {
        let ids = LayoutChoice::ALL.map(|l| l.id()).join(", ");
        match LayoutChoice::from_id(&layout) {
            Some(l) => config.layout = l,
            None => return unknown("--layout", &layout, ids),
        }
    }
    if let Some(id) = option("--legends") {
        if id == "auto" {
            config.legends.clear();
        } else if let Some(legend) = Legend::for_xkb(&id) {
            config.legends = legend.id().to_string();
        } else {
            let ids: Vec<&str> = Legend::known().map(|l| l.id()).collect();
            return unknown("--legends", &id, format!("auto, {}", ids.join(", ")));
        }
    }
    Ok(())
}

/// CLI operating mode
// (Elsewhere the mapper only says that it needs Linux)
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum CliMode {
    /// Normal TUI mode; `auto_start` launches straight into the auto test
    Tui { auto_start: bool },
    /// Run as key mapper daemon
    Mapper {
        preset: Option<String>,
        device: Option<std::path::PathBuf>,
    },
    /// Install mapper as systemd service
    MapperInstall { preset: Option<String> },
    /// Uninstall mapper systemd service
    MapperUninstall,
    /// List available presets
    ListPresets,
    /// List input devices
    ListDevices,
    /// Show help
    Help,
    /// Show version
    Version,
}

fn main() -> Result<()> {
    let args = check_args(std::env::args().skip(1)).unwrap_or_else(|message| {
        eprintln!("{message}");
        std::process::exit(2);
    });
    let mode = parse_args(&args);

    let auto_start = match mode {
        CliMode::Help => {
            print_help();
            return Ok(());
        }

        CliMode::Version => {
            println!("keyboard-testkit {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }

        #[cfg(target_os = "linux")]
        CliMode::ListPresets => {
            println!("Available key mapping presets:\n");
            for (name, desc) in mapper::MapperPreset::available() {
                println!("  {:15} {}", name, desc);
            }
            println!("\nUsage: keyboard-testkit --mapper --preset <name>");
            return Ok(());
        }

        #[cfg(target_os = "linux")]
        CliMode::ListDevices => {
            match list_devices() {
                Ok(devices) => {
                    println!("{devices}");
                    println!();
                    println!("Test one keyboard only:  keyboard-testkit --device <path>");
                    println!("Remap keys of a device:  keyboard-testkit --mapper --device <path>");
                }
                Err(e) => {
                    eprintln!("{}", no_devices_message(&e));
                    std::process::exit(1);
                }
            }
            return Ok(());
        }

        #[cfg(target_os = "linux")]
        CliMode::Mapper { preset, device } => {
            info!(
                "Keyboard TestKit v{} — Mapper Daemon",
                env!("CARGO_PKG_VERSION")
            );

            let running = Arc::new(AtomicBool::new(true));
            install_signal_handler(running.clone());

            let config = config_arg(&args);
            if let Err(e) =
                mapper::run_mapper(preset.as_deref(), device, config.as_deref(), &[], running)
            {
                error!("Mapper error: {}", e);
                // Its own exit status, which the service does not restart on
                if matches!(e, mapper::MapperError::NoMappings) {
                    std::process::exit(mapper::EXIT_NOTHING_TO_MAP);
                }
                return Err(e.into());
            }
            return Ok(());
        }

        #[cfg(target_os = "linux")]
        CliMode::MapperInstall { preset } => {
            info!("Installing key mapper service...");
            if let Err(e) = mapper::install_service(preset.as_deref(), config_arg(&args).as_deref())
            {
                error!("Install error: {}", e);
                return Err(e.into());
            }
            return Ok(());
        }

        #[cfg(target_os = "linux")]
        CliMode::MapperUninstall => {
            info!("Uninstalling key mapper service...");
            if let Err(e) = mapper::uninstall_service() {
                error!("Uninstall error: {}", e);
                return Err(e.into());
            }
            return Ok(());
        }

        #[cfg(not(target_os = "linux"))]
        CliMode::Mapper { .. }
        | CliMode::MapperInstall { .. }
        | CliMode::MapperUninstall
        | CliMode::ListPresets
        | CliMode::ListDevices => {
            eprintln!("Key mapper daemon is only supported on Linux.");
            return Ok(());
        }

        CliMode::Tui { auto_start } => auto_start,
    };

    // A mistyped value is told before the screen is taken over
    if let Err(message) = keyboard_args(&mut KeyboardConfig::default(), &args) {
        eprintln!("{message}");
        std::process::exit(2);
    }

    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    let device = match device_arg(&args) {
        Ok(device) => device,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
    #[cfg(target_os = "linux")]
    if let Some(path) = &device {
        if let Err(e) = EvdevListener::open(mpsc::channel().0, Some(path)) {
            eprintln!("--device {}: {}", path.display(), no_devices_message(&e));
            std::process::exit(2);
        }
    }

    // Normal TUI mode
    info!("Keyboard TestKit v{}", env!("CARGO_PKG_VERSION"));

    // Install panic hook so a panic always restores the terminal first
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        original_hook(info);
    }));

    // Setup terminal
    enable_raw_mode()?;
    let mut stdout = stdout();
    enter_tui(&mut stdout)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    // Ctrl+C is handled via crossterm key events in raw mode.
    // The `running` flag is set to false when the user presses q/Esc.
    let running = Arc::new(AtomicBool::new(true));
    install_signal_handler(running.clone());

    // Run the application; cleanup runs regardless of success or failure
    let result = run_app(&mut terminal, running, auto_start, &args);

    // Cleanup terminal — always runs, even after signal or error
    let left = leave_tui(
        terminal.backend_mut(),
        KEYBOARD_ENHANCED.swap(false, Ordering::SeqCst),
    );
    disable_raw_mode()?;
    left?;

    if let Ok(Some(outcome)) = &result {
        print!("\n{}", outcome.summary());
    }

    result.map(|_| ())
}

/// What the TUI session reports on exit.
struct SessionOutcome {
    /// What was tested and found, as the export would have it now
    report: SessionReport,
    elapsed: String,
    /// Problems with the config file (it could not be used, values clamped)
    config_notes: Vec<String>,
    /// Reports the user saved (the text versions)
    saved_reports: Vec<std::path::PathBuf>,
}

impl SessionOutcome {
    /// The text left on the shell's screen. The TUI cuts long lines and is
    /// gone now, so this is where everything can be read in full.
    fn summary(&self) -> String {
        let mut text = format!(
            "Keyboard TestKit session complete ({}).\n{}",
            self.elapsed,
            self.report.outcome_text()
        );
        for note in &self.config_notes {
            text.push_str(&format!("\nConfig: {note}"));
        }
        for path in &self.saved_reports {
            text.push_str(&format!("\nReport saved: {} (and .json)", path.display()));
        }
        if self.saved_reports.is_empty() && self.report.summary.total_events > 0 {
            text.push_str(
                "\nNo report was saved. To keep or send the details, press Ctrl+E before you quit.",
            );
        }
        text.trim_end().to_string() + "\n"
    }
}

fn print_help() {
    println!("Keyboard TestKit v{}", env!("CARGO_PKG_VERSION"));
    println!();
    println!("USAGE:");
    println!("  keyboard-testkit              Launch the interactive TUI");
    println!("  keyboard-testkit --auto       Launch straight into the automatic diagnostic");
    println!("  keyboard-testkit --mapper     Run as key mapping daemon (Linux, needs root)");
    println!();
    println!("OPTIONS:");
    println!("  -h, --help                    Show this help message");
    println!("  -V, --version                 Show the version");
    println!("  --auto                        Start the guided auto test immediately");
    println!("  --config <path>               Use this config file (TUI and mapper)");
    println!(
        "  --size <size>                 Keyboard size: full, 96, tkl, 75, 65, 60, 40, laptop,"
    );
    println!(
        "                                numpad, pad (macro pad, one-handed keypad, half of a"
    );
    println!("                                split keyboard) or auto (from the keys you press)");
    println!("  --layout <layout>             Physical layout: ansi, iso, jis, abnt2, ks or auto");
    println!("  --legends <language>          What is printed on the keys, for key names and to");
    println!("                                trace what you type to its key: us, gb, de, fr, es,");
    println!("                                jp, br, ru, ... or auto (system setting)");
    println!("  --device <path>               Test only this keyboard, ignore all others (Linux)");
    println!("  --list-devices                List the keyboards and their paths (Linux)");
    println!();
    println!("MAPPER OPTIONS (Linux only):");
    println!("  --mapper                      Run as a key mapping daemon");
    println!("  --preset <name>               Use a vendor preset (e.g. asus-g14)");
    println!("  --device <path>               Target specific input device");
    println!("  --mapper-install              Install as a systemd service (runs on boot)");
    println!("  --mapper-uninstall            Remove the systemd service");
    println!("  --list-presets                List available vendor presets");
    println!();
    println!("EXAMPLES:");
    println!("  # Map ASUS G14 special keys");
    println!("  sudo keyboard-testkit --mapper --preset asus-g14");
    println!();
    println!("  # Install as startup service with ASUS G14 preset");
    println!("  sudo keyboard-testkit --mapper-install --preset asus-g14");
    println!();
    println!("  # Test the USB keyboard, not the laptop's own");
    println!("  sudo keyboard-testkit --device /dev/input/event7");
    println!();
    println!("  # Use a specific device");
    println!("  sudo keyboard-testkit --mapper --device /dev/input/event5");
    println!();
    println!("  # Custom mappings via config file (under sudo, ~ is your own home;");
    println!("  # the installed service is given your config file's path)");
    println!("  # Edit ~/.config/keyboard-testkit/config.toml:");
    println!("  # [oem_keys]");
    println!("  # key_mappings = [[148, 125], [149, 228]]");
    println!();
    println!("TUI CONTROLS:");
    println!("  Tab/Shift+Tab    Navigate views");
    println!("  Esc/Ctrl+C       Quit");
    println!("  Ctrl+P/R/E       Pause, reset current test, save a report (any view");
    println!("                   but Shortcuts, where Ctrl combos are test input)");
    println!("  In the test views (Polling ... OEM/FN) every other key is test input.");
    println!("  On the Dashboard, Auto and Help screens these single keys also work:");
    println!("  A                Run the automatic diagnostic (Ctrl+N skip step, Ctrl+C abort)");
    println!("  1-9,0            Jump to view (when shortcuts enabled)");
    println!("  Space            Pause/Resume");
    println!("  r/R  e  q        Reset current/all, save a report, quit");
    println!("  PgUp/PgDn        Scroll; Ctrl+U/Ctrl+D and the mouse wheel scroll in any view");
    println!("  S  t  m  ?       Settings, theme, number-key shortcuts, help");
    println!();
    println!("REPORT:");
    println!("  Ctrl+E (or e) saves keyboard_report_<date>.txt, to read or to send to");
    println!("  somebody, and the same as .json for programs, in the folder you started in:");
    println!("  which keyboard and keys were tested, what was found and what to do about");
    println!("  it. A summary is also printed when you quit.");
    println!();
    println!("INPUT:");
    println!("  On Linux, raw evdev access (sudo, or membership of the 'input' group) gives");
    println!("  precise timestamps and real key releases. Otherwise the terminal is used;");
    println!("  terminals with the kitty keyboard protocol still report key releases (tmux and");
    println!("  screen hide them). Over SSH the keys you type are read from the terminal: to");
    println!("  test a keyboard fully, run this on the computer it is plugged into.");
}

/// Why no input device can be read, and what to do about it.
#[cfg(target_os = "linux")]
fn no_devices_message(error: &EvdevError) -> String {
    match error {
        EvdevError::NotAKeyboard(_) | EvdevError::Io(_) => {
            format!("{error}. --list-devices shows the keyboards.")
        }
        _ => {
            let path = InputPath {
                no_raw_input: Some(error.no_raw_input()),
                ..InputPath::detect()
            };
            format!("{error}\n{}", path.raw_input_advice())
        }
    }
}

fn run_app(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    running: Arc<AtomicBool>,
    auto_start: bool,
    args: &[String],
) -> Result<Option<SessionOutcome>> {
    let config_load = match config_arg(args) {
        Some(path) => Config::load_reporting_from(&path),
        None => Config::load_reporting(),
    };
    let mut config = config_load.config.clone();
    // Checked before the screen was taken over
    let _ = keyboard_args(&mut config.keyboard, args);
    let mut app = App::on_system(config, SystemKeyboard::detect());
    app.input_path = InputPath::detect();

    // Keys read from the terminal
    let (event_tx, event_rx) = mpsc::channel::<KeyEvent>();
    let mut listener = KeyboardListener::new(event_tx);
    let mut terminal_support = TerminalSupport::default();

    // On Linux, read the keyboards directly if possible
    #[cfg(target_os = "linux")]
    let mut devices = Devices::open(&mut app, device_arg(args).unwrap_or_default());
    #[cfg(target_os = "linux")]
    let use_devices = devices.listener.is_some();
    #[cfg(not(target_os = "linux"))]
    let use_devices = false;

    app.set_input_source(if use_devices {
        InputSource::Evdev
    } else {
        terminal_support.source()
    });
    // After the evdev status: a config file that could not be used must be seen
    app.set_config_load(&config_load);

    if auto_start {
        app.start_auto_test();
    }
    let mut held = HeldKeyFilter::default();

    // Main loop
    loop {
        // Check if Ctrl+C / SIGTERM was received
        if !running.load(Ordering::SeqCst) {
            break;
        }

        // Read the keyboards (Linux), which may also show that the terminal
        // is, or is no longer, the place where the user types
        #[cfg(target_os = "linux")]
        devices.poll(&mut app, Instant::now(), || terminal_support.source());

        let source = app.input_source;
        report_key_releases(terminal.backend_mut(), source);
        listener.set_release_reporting(source == InputSource::TerminalWithRelease);
        if source == InputSource::Evdev {
            // Keys the terminal had down are not its business any more
            listener.reset();
        } else {
            // Synthesize overdue key releases
            listener.poll();
        }
        while let Ok(key_event) = event_rx.try_recv() {
            app.process_event(&key_event);
        }

        share_layout(&mut app, &mut listener);

        // Timers: auto-test steps, stuck keys, live findings
        app.tick();

        // Draw UI
        terminal.draw(|frame| draw(frame, &mut app))?;

        // Handle terminal events (for navigation/control). Drain everything
        // that is queued so a burst of keys is not spread over several frames.
        // The refresh rate is read every frame so Settings changes apply.
        if event::poll(frame_interval(app.config.ui.refresh_rate_hz))? {
            loop {
                let use_evdev = app.input_source == InputSource::Evdev;
                match event::read()? {
                    Event::FocusLost => {
                        held = HeldKeyFilter::default();
                        if !use_evdev {
                            listener.focus_lost();
                            app.set_status(FOCUS_LOST_STATUS.to_string());
                        }
                    }
                    Event::Key(key) => {
                        #[cfg(target_os = "linux")]
                        if use_evdev && is_test_input(&key, &app) {
                            devices.watch.terminal_press(key.code, Instant::now());
                        }
                        handle_terminal_key(&mut app, &mut listener, &mut held, use_evdev, key);
                        // The tests see each keystroke before the next key's
                        // command is decided: an Enter read in the same burst
                        // as other keys is typing, not a pause (AutoKeys::Ended)
                        while let Ok(key_event) = event_rx.try_recv() {
                            app.process_event(&key_event);
                        }
                    }
                    Event::Mouse(mouse) => scroll_with_wheel(&mut app, mouse.kind),
                    _ => {}
                }
                if app.state == AppState::Quitting || !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }

        // Execute pending virtual key sends. (Nothing may be printed to
        // stderr while the TUI is up: it would land at the hidden cursor,
        // where ratatui never repaints it. Results go to the status line.)
        if app.virtual_test.has_pending_send() {
            match app.virtual_test.execute_virtual_send() {
                Ok(()) => app.set_status("Virtual keys sent (z, x, c)".to_string()),
                Err(e) => app.set_status(format!("Virtual send failed: {}", e)),
            }
        }

        // Check if we should quit
        if app.state == AppState::Quitting {
            break;
        }
    }

    app.refresh_findings();
    Ok(Some(SessionOutcome {
        report: app.generate_report(),
        elapsed: app.elapsed_formatted(),
        config_notes: app.config_notes().to_vec(),
        saved_reports: app.saved_reports().to_vec(),
    }))
}

/// Status shown while evdev has no keyboard to read.
#[cfg(target_os = "linux")]
const NO_KEYBOARD_STATUS: &str =
    "No keyboard connected - plug it in or reconnect it, it is picked up automatically";

/// The same with `--device`. The keyboard is known by its place: that tells
/// two of the same model apart, but it is not found anywhere else.
#[cfg(target_os = "linux")]
const CHOSEN_KEYBOARD_GONE_STATUS: &str =
    "The keyboard given with --device is gone - connect it the same way again, on USB to the \
     same port, or start again with its new path (see --list-devices)";

/// How often opening the keyboards is tried again while there is none.
#[cfg(target_os = "linux")]
const REOPEN_INTERVAL: Duration = Duration::from_secs(1);

/// The keyboards that are read directly, and whether the user types on them.
#[cfg(target_os = "linux")]
struct Devices {
    /// `None` until there is a keyboard to read
    listener: Option<EvdevListener>,
    event_tx: mpsc::Sender<KeyEvent>,
    events: mpsc::Receiver<KeyEvent>,
    /// The one keyboard to read, if not all of them (`--device`)
    only: Option<std::path::PathBuf>,
    /// When opening them was last tried
    tried: Instant,
    watch: SourceWatch,
    /// Whether the tests got the keys of the last poll
    in_use: bool,
}

#[cfg(target_os = "linux")]
impl Devices {
    fn open(app: &mut App, only: Option<std::path::PathBuf>) -> Self {
        let (event_tx, events) = mpsc::channel();
        let mut devices = Self {
            listener: None,
            event_tx,
            events,
            only,
            tried: Instant::now(),
            watch: SourceWatch::default(),
            in_use: false,
        };
        devices.try_open(app);
        let path = &app.input_path;
        let names: Vec<&str> = path.attached.iter().map(|k| k.name.as_str()).collect();
        let status = match (path.reason(), &names[..]) {
            (Some(reason), _) => format!("Keys are read from the terminal: {reason}"),
            (None, _) if path.remote => {
                "Reading this computer's keyboards - over SSH, type a few keys to use yours"
                    .to_string()
            }
            (None, [name]) => format!("Reading {name}"),
            (None, names) => format!("Reading {} keyboards: {}", names.len(), names.join(", ")),
        };
        app.set_status(status);
        devices
    }

    fn try_open(&mut self, app: &mut App) {
        match EvdevListener::open(self.event_tx.clone(), self.only.as_deref()) {
            Ok(mut listener) => {
                app.input_path.no_raw_input = None;
                listener.update_input_path(&mut app.input_path);
                self.listener = Some(listener);
            }
            Err(e) => app.input_path.no_raw_input = Some(e.no_raw_input()),
        }
    }

    /// Read the keyboards and feed the tests, if they are the input source.
    /// `terminal` tells what kind of source the terminal is.
    fn poll(&mut self, app: &mut App, now: Instant, terminal: impl FnOnce() -> InputSource) {
        if self.listener.is_none() {
            if now.saturating_duration_since(self.tried) < REOPEN_INTERVAL {
                return;
            }
            self.tried = now;
            self.try_open(app);
            if let Some(keyboard) = app.input_path.attached.first() {
                let status = connected_status(&keyboard.name, false);
                // So far the keys come from the terminal
                app.input_path.no_raw_input = Some(NoRawInput::OnlyTerminal);
                app.set_status(status);
            }
        }
        let Some(listener) = &mut self.listener else {
            return;
        };
        listener.poll();
        listener.update_input_path(&mut app.input_path);
        let events: Vec<KeyEvent> = self.events.try_iter().collect();
        let sources = listener.take_key_sources();
        let hotkeys = listener.take_hotkeys();
        let wireless = listener.take_wireless_keys();
        let radio_free = listener.take_radio_free_keys();
        let changes = listener.take_device_changes();

        for source in sources.iter().filter(|s| s.kind == PressKind::Pressed) {
            self.watch.device_press(source.key, now);
        }
        if app.input_path.no_raw_input.is_some() && self.watch.on_devices() {
            app.typing_on_devices();
            self.watch.chose(false);
        }

        if app.input_source != InputSource::Evdev {
            self.in_use = false;
            for change in changes {
                if let EvdevDeviceChange::Connected { name, .. } = change {
                    app.set_status(connected_status(&name, false));
                }
            }
            return;
        }
        app.note_wireless_keys(&wireless);
        app.note_radio_free_keys(&radio_free);
        app.note_key_sources(&sources);
        for event in &events {
            app.process_event(event);
        }
        if !self.in_use {
            // Keys that went down before the tests listened: jammed ones
            for press in listener.held_key_presses() {
                if !app.keyboard_state.pressed_keys().contains(&press.key) {
                    app.process_event(&press);
                }
            }
            self.in_use = true;
        }
        for event in &hotkeys {
            app.process_hotkey(event);
        }
        let keyboards = listener.keyboard_count();
        report_device_changes(app, changes, keyboards, self.only.is_some());

        if self.watch.terminal_only(now) {
            if self.only.is_some() {
                self.watch.chose(false);
                app.set_status(
                    match keyboards {
                        // It may be the same keyboard at another port
                        0 => CHOSEN_KEYBOARD_GONE_STATUS,
                        _ => "You are typing on another keyboard than the one given with --device",
                    }
                    .to_string(),
                );
            } else {
                self.watch.chose(true);
                app.typing_only_in_terminal(terminal());
            }
        }
    }
}

/// The status when a keyboard appears; `in_use` is whether keys are read from
/// keyboards directly.
#[cfg(target_os = "linux")]
fn connected_status(name: &str, in_use: bool) -> String {
    if in_use {
        format!("Keyboard connected: {name}")
    } else {
        format!("Keyboard connected: {name} - type on it to have it read directly")
    }
}

/// Whether a terminal keystroke is input for the tests only, not a command:
/// commands may come over SSH while the keyboard under test is on the desk.
#[cfg(target_os = "linux")]
fn is_test_input(key: &CtKeyEvent, app: &App) -> bool {
    let auto = AutoKeys::of(app, Instant::now());
    key.kind == KeyEventKind::Press
        && command_for_key(key, app.view, auto, app.shortcuts_enabled) == Command::None
}

/// Make keyboards that disappear or come back visible in the status line,
/// and record disconnects as a finding (Dashboard, report, exit summary).
/// `keyboards_left` are still connected; `chosen` is whether only the one
/// given with `--device` is read.
#[cfg(target_os = "linux")]
fn report_device_changes(
    app: &mut App,
    changes: Vec<EvdevDeviceChange>,
    keyboards_left: usize,
    chosen: bool,
) {
    let mut batch = DeviceBatch::default();
    for mut change in changes {
        if let EvdevDeviceChange::Disconnected { typed, .. } = &mut change {
            // The user named it: it is the one to test before they type on it
            *typed |= chosen && keyboards_left == 0;
        }
        apply_device_change(app, change, keyboards_left, &mut batch);
    }
    // Keep saying so while nothing is connected (other messages expire)
    if keyboards_left == 0 && app.get_status().is_none() {
        app.set_status(
            if chosen {
                CHOSEN_KEYBOARD_GONE_STATUS
            } else {
                NO_KEYBOARD_STATUS
            }
            .to_string(),
        );
    }
}

/// What the device changes read in one poll did so far: unplugging one
/// keyboard removes several nodes at once.
#[cfg(target_os = "linux")]
#[derive(Debug, Default)]
struct DeviceBatch {
    /// A keyboard that was typed on went away
    keyboard_lost: bool,
    /// That stopped the auto test
    stopped: bool,
}

/// Handle one device appearing or disappearing; `keyboards_left` are still
/// connected.
///
/// A keyboard that was typed on going away is a disconnect: a finding, and
/// it stops a running auto test, whose steps would otherwise time out and
/// blame the missing input on dead keys. A node nothing was typed on (a
/// YubiKey, the keyboard interface of a mouse) is only mentioned, unless a
/// keyboard went away with it.
#[cfg(target_os = "linux")]
fn apply_device_change(
    app: &mut App,
    change: EvdevDeviceChange,
    keyboards_left: usize,
    batch: &mut DeviceBatch,
) {
    match change {
        EvdevDeviceChange::Disconnected {
            name, typed: true, ..
        } => {
            app.keyboard_disconnected(&name);
            batch.keyboard_lost = true;
            if app.auto_test_running() {
                app.abort_auto_test();
                batch.stopped = true;
            }
            let left = match keyboards_left {
                0 => "no keyboard left".to_string(),
                n => format!("{} other keyboard(s) connected", n),
            };
            app.set_status(format!(
                "Keyboard disconnected: {} ({}){}",
                name,
                left,
                if batch.stopped {
                    " - auto test stopped"
                } else {
                    ""
                }
            ));
        }
        EvdevDeviceChange::Disconnected { name, .. } => {
            if !batch.keyboard_lost {
                let which = match keyboards_left {
                    0 => "no keyboard left",
                    _ => "not the keyboard you type on",
                };
                app.set_status(format!("Input device removed: {name} ({which})"));
            }
        }
        EvdevDeviceChange::Connected { name, .. } => {
            app.keyboard_connected();
            app.set_status(connected_status(&name, true));
        }
    }
}

/// Status shown when the terminal is the test input and loses the focus.
const FOCUS_LOST_STATUS: &str =
    "This window lost the keyboard focus: keys are not seen until you click it";

/// Status shown when the auto test's result is dismissed with Caps Lock on.
const CAPS_LOCK_STATUS: &str =
    "Caps Lock is on: press it to turn it off - A runs again, e exports, q quits";

/// Status hint shown when a key-test view is opened.
const TEST_VIEW_HINT: &str =
    "Keys here are test input - Ctrl+P pause, Ctrl+R reset, Ctrl+E export, Esc quit";

/// Status hint shown when the Shortcuts view is opened.
const SHORTCUTS_VIEW_HINT: &str =
    "Keys and Ctrl combos here are test input - Tab to leave, Esc or Ctrl+C quit";

/// What a terminal keystroke asks the app to do, besides being test input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    None,
    Quit,
    AbortAutoTest,
    SkipAutoStep,
    NextView,
    PrevView,
    ShowView(AppView),
    ScrollUp,
    ScrollDown,
    PageUp,
    PageDown,
    StartAutoTest,
    DismissAutoResult,
    TogglePause,
    ResetCurrent,
    ResetAll,
    Export,
    ToggleShortcuts,
    ToggleTheme,
    SendVirtualKeys,
    AddOemMapping,
    CycleFnMode,
    ClearOemMappings,
    SettingsBack,
    SettingsUp,
    SettingsDown,
    SettingsIncrease,
    SettingsDecrease,
    SettingsSave,
}

impl Command {
    /// Whether the command may fire again while its key is held: moving
    /// between views or settings values and scrolling, which is what holding
    /// Tab or an arrow key is for, and dismissing a run's result, which does
    /// nothing once done (Enter pressed again and again on a terminal without
    /// releases looks held). Everything else changes state once per
    /// keystroke.
    fn repeats_safely(self) -> bool {
        matches!(
            self,
            Command::None
                | Command::DismissAutoResult
                | Command::NextView
                | Command::PrevView
                | Command::ShowView(_)
                | Command::ScrollUp
                | Command::ScrollDown
                | Command::PageUp
                | Command::PageDown
                | Command::SettingsUp
                | Command::SettingsDown
                | Command::SettingsIncrease
                | Command::SettingsDecrease
        )
    }
}

/// How much of the keyboard the auto test claims.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutoKeys {
    /// No run in progress: the usual commands
    Free,
    /// A run is in progress: every key is test input but Ctrl+N and Ctrl+C
    Running,
    /// A run ended and its result is still up (see
    /// `App::auto_result_pending`): plain keys are still test input and only
    /// Ctrl chords are commands, except that Enter dismisses the result once
    /// the keyboard has been `quiet` (see `App::auto_test_just_ended`)
    Ended { quiet: bool },
}

impl AutoKeys {
    fn of(app: &App, now: Instant) -> Self {
        if app.auto_test_running() {
            AutoKeys::Running
        } else if app.auto_result_pending() {
            AutoKeys::Ended {
                quiet: !app.auto_test_just_ended_at(now),
            }
        } else {
            AutoKeys::Free
        }
    }
}

/// Reports of a held key come this soon after the previous report of it:
/// the first autorepeat after the repeat delay (Windows and GNOME 500 ms,
/// KDE 600 ms, X11 660 ms, plus read latency), then one every 30-50 ms.
const HELD_KEY_WINDOW: Duration = Duration::from_millis(750);

/// Recognises a held command key. Legacy terminals and the Windows console
/// report autorepeat as more presses of the same key (only the kitty
/// protocol marks them as repeats), so holding Ctrl+N would skip one step
/// per repeat and holding Ctrl+C would abort the auto test and then quit.
///
/// A press identical to the previous report (same key and modifiers) within
/// [`HELD_KEY_WINDOW`] of it, with no release of that key in between, is
/// that key still held. The cost, on terminals without release events, is
/// that pressing the same command key twice within 750 ms counts once.
#[derive(Debug, Default)]
struct HeldKeyFilter {
    /// The latest report of a key and when it arrived
    last: Option<(CtKeyCode, KeyModifiers, Instant)>,
}

impl HeldKeyFilter {
    /// Note `key` arriving at `now`; returns whether it is a held key
    /// reporting again rather than a new keystroke.
    fn is_held(&mut self, key: &CtKeyEvent, now: Instant) -> bool {
        let same = |(code, modifiers, _): &(CtKeyCode, KeyModifiers, Instant)| {
            *code == key.code && *modifiers == key.modifiers
        };
        match key.kind {
            KeyEventKind::Release => {
                // The key came up, whatever is still held: the Ctrl of Ctrl+N
                // is often let go first ('n' comes up alone), and Shift+R
                // comes up as 'r' once Shift is up
                if self
                    .last
                    .as_ref()
                    .is_some_and(|(code, _, _)| same_key(*code, key.code))
                {
                    self.last = None;
                }
                false
            }
            KeyEventKind::Repeat => {
                self.last = Some((key.code, key.modifiers, now));
                true
            }
            KeyEventKind::Press => {
                let held = self.last.as_ref().is_some_and(|last| {
                    same(last) && now.saturating_duration_since(last.2) < HELD_KEY_WINDOW
                });
                self.last = Some((key.code, key.modifiers, now));
                held
            }
        }
    }
}

/// Whether two key codes are the same key, whatever the case of a letter.
fn same_key(a: CtKeyCode, b: CtKeyCode) -> bool {
    match (a, b) {
        (CtKeyCode::Char(a), CtKeyCode::Char(b)) => a.to_lowercase().eq(b.to_lowercase()),
        _ => a == b,
    }
}

/// Views whose purpose is pressing keys: there every plain key (letters,
/// digits, Space, punctuation, with or without Shift) is test input, so
/// mashing keys can never quit, reset, export or pause by accident.
fn is_key_test_view(view: AppView) -> bool {
    matches!(
        view,
        AppView::PollingRate
            | AppView::HoldRelease
            | AppView::Stickiness
            | AppView::Rollover
            | AppView::Latency
            | AppView::Shortcuts
            | AppView::Virtual
            | AppView::OemKeys
    )
}

/// Whether Page Up and Page Down scroll `view`: where they are not test
/// input, and in the Shortcuts view, which only tests combos.
fn scrolls_with_page_keys(key: &CtKeyEvent, view: AppView) -> bool {
    !is_key_test_view(view) || (view == AppView::Shortcuts && key.modifiers.is_empty())
}

/// The character a key stands for as a command key.
///
/// Terminals using the kitty keyboard protocol report Shift+a as 'a' with
/// SHIFT (crossterm only folds the case when comparing whole events), and
/// Shift+/ as '/' with SHIFT; legacy terminals and Windows send 'A' and '?'.
fn command_char(key: &CtKeyEvent) -> Option<char> {
    let CtKeyCode::Char(c) = key.code else {
        return None;
    };
    if key.modifiers.contains(KeyModifiers::SHIFT) {
        if c.is_ascii_lowercase() {
            return Some(c.to_ascii_uppercase());
        }
        if c == '/' {
            return Some('?');
        }
    }
    Some(c)
}

/// Map a terminal keystroke to a command.
///
/// The rule, also shown in the help panel and README:
/// - while the auto test runs, every key is test input except Ctrl+N (skip
///   step) and Ctrl+C (abort), and after it ends plain keys stay test input
///   until the user pauses and presses Enter (see [`AutoKeys::Ended`]);
/// - Ctrl+U / Ctrl+D scroll the panel, at any time and in any view but
///   Shortcuts, which scrolls with Page Up / Page Down;
/// - everywhere else Tab / Shift+Tab switch views, Esc and Ctrl+C quit, and
///   Ctrl+P / Ctrl+R / Ctrl+E pause, reset the current test and export,
///   except in the Shortcuts view, where Ctrl combos are the test input;
/// - single-key commands (q, Space, r, R, e, A, S, t, m, ?, 1-9/0) only work
///   on the Dashboard, Auto and Help screens, as do Page Up / Page Down and
///   the arrows, which scroll; in the key-test views every
///   other key is test input, apart from the view's own action keys (v on
///   Virtual; a, f, c on OEM/FN).
fn command_for_key(
    key: &CtKeyEvent,
    view: AppView,
    auto: AutoKeys,
    shortcuts_enabled: bool,
) -> Command {
    // Controls only fire on the initial press, never on repeat or release
    // (repeats a terminal reports as presses: see `HeldKeyFilter`).
    if key.kind != KeyEventKind::Press {
        return Command::None;
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let ch = command_char(key);
    let ctrl_char = if ctrl {
        ch.map(|c| c.to_ascii_lowercase())
    } else {
        None
    };

    // Ctrl+C: abort a running auto test, otherwise quit.
    if ctrl_char == Some('c') {
        return if auto == AutoKeys::Running {
            Command::AbortAutoTest
        } else {
            Command::Quit
        };
    }

    // Ctrl+U / Ctrl+D scroll in every view, a running auto test's included
    // (its list of missing keys can be long): that changes nothing, so the
    // keys may count as test input as well. Only the Shortcuts view, where
    // Ctrl combos are what is tested, scrolls with Page Up / Page Down.
    if view != AppView::Shortcuts && !key.modifiers.contains(KeyModifiers::ALT) {
        match ctrl_char {
            Some('u') => return Command::PageUp,
            Some('d') => return Command::PageDown,
            _ => {}
        }
    }

    // While the auto test runs, every key is test input: only the two
    // Ctrl chords are interpreted, so 'q', 'r', Esc... can be verified like
    // any other key.
    if auto == AutoKeys::Running {
        return if ctrl_char == Some('n') {
            Command::SkipAutoStep
        } else {
            Command::None
        };
    }
    // The run ended, maybe under the user's fingers (the rapid-tap step ends
    // on a timer, a disconnect stops a sweep the user may go on with after a
    // pause): plain keys are not commands until the user says so with Enter,
    // and an Enter typed along with other keys (a sweep has one) does not.
    if let AutoKeys::Ended { quiet } = auto {
        if !ctrl {
            return if quiet && key.code == CtKeyCode::Enter {
                Command::DismissAutoResult
            } else {
                Command::None
            };
        }
    }

    // Ctrl chords work in every view but Shortcuts, which records Ctrl
    // combos (Ctrl+R, Ctrl+P...) as its test input. Ctrl+Alt is AltGr on
    // Windows, which types characters on many layouts, so it is never a
    // command.
    if ctrl {
        if key.modifiers.contains(KeyModifiers::ALT) || view == AppView::Shortcuts {
            return Command::None;
        }
        return match ctrl_char {
            Some('p') => Command::TogglePause,
            Some('r') => Command::ResetCurrent,
            Some('e') => Command::Export,
            _ => Command::None,
        };
    }

    // Settings view has its own key handling
    if view == AppView::Settings {
        return match key.code {
            CtKeyCode::Char('q' | 'Q') | CtKeyCode::Esc => Command::SettingsBack,
            CtKeyCode::Up => Command::SettingsUp,
            CtKeyCode::Down => Command::SettingsDown,
            CtKeyCode::Right => Command::SettingsIncrease,
            CtKeyCode::Left => Command::SettingsDecrease,
            CtKeyCode::Char('s' | 'S') => Command::SettingsSave,
            CtKeyCode::Tab => Command::NextView,
            CtKeyCode::BackTab => Command::PrevView,
            _ => Command::None,
        };
    }

    match key.code {
        CtKeyCode::Esc => return Command::Quit,
        CtKeyCode::BackTab => return Command::PrevView,
        CtKeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT) => return Command::PrevView,
        CtKeyCode::Tab => return Command::NextView,
        CtKeyCode::PageUp if scrolls_with_page_keys(key, view) => return Command::PageUp,
        CtKeyCode::PageDown if scrolls_with_page_keys(key, view) => return Command::PageDown,
        CtKeyCode::Up if !is_key_test_view(view) => return Command::ScrollUp,
        CtKeyCode::Down if !is_key_test_view(view) => return Command::ScrollDown,
        _ => {}
    }

    let Some(c) = ch else {
        return Command::None;
    };

    if is_key_test_view(view) {
        return match (view, c) {
            (AppView::Virtual, 'v') => Command::SendVirtualKeys,
            (AppView::OemKeys, 'a') => Command::AddOemMapping,
            (AppView::OemKeys, 'f') => Command::CycleFnMode,
            (AppView::OemKeys, 'c') => Command::ClearOemMappings,
            _ => Command::None,
        };
    }

    // Dashboard, Auto and Help: single-key commands. They work with and
    // without Shift ("press A" is the A key to most people, and the sweep
    // leaves Caps Lock on), but for the two on one letter (see
    // `command_for_event`)
    match c {
        'q' | 'Q' => Command::Quit,
        ' ' => Command::TogglePause,
        'r' => Command::ResetCurrent,
        'R' => Command::ResetAll,
        'e' | 'E' => Command::Export,
        'a' | 'A' => Command::StartAutoTest,
        's' | 'S' => Command::ShowView(AppView::Settings),
        '?' => Command::ShowView(AppView::Help),
        'm' | 'M' => Command::ToggleShortcuts,
        't' | 'T' => Command::ToggleTheme,
        '0'..='9' if shortcuts_enabled => {
            // 1-9 are the first nine tabs, 0 the tenth (Auto)
            let index = c.to_digit(10).map_or(0, |d| (d as usize + 9) % 10);
            Command::ShowView(AppView::from_index(index))
        }
        _ => Command::None,
    }
}

/// The command a terminal key event asks for, given what came before it.
fn command_for_event(
    key: &CtKeyEvent,
    app: &App,
    held: &mut HeldKeyFilter,
    now: Instant,
) -> Command {
    let command_for = |key: &CtKeyEvent| {
        command_for_key(key, app.view, AutoKeys::of(app, now), app.shortcuts_enabled)
    };
    let keys = app.auto_test.terminal_keys();
    let typed = keys.command_key(key);
    let mut command = command_for(&typed);
    // With Caps Lock on, a letter arrives in the other case where the terminal
    // does not report Shift. An `R` is most likely `r` then, and of the two
    // that is also the one that clears less.
    if keys.kind() == TerminalKind::PressOnly && keys.caps_lock() {
        command = match command {
            Command::None => command_for(&in_other_case(&typed)),
            Command::ResetAll => Command::ResetCurrent,
            command => command,
        };
    }
    if held.is_held(key, now) && !command.repeats_safely() {
        Command::None
    } else {
        command
    }
}

/// A letter key as it arrives with Caps Lock the other way round.
fn in_other_case(key: &CtKeyEvent) -> CtKeyEvent {
    let CtKeyCode::Char(c) = key.code else {
        return *key;
    };
    let mut other = *key;
    if c.is_ascii_uppercase() {
        other.code = CtKeyCode::Char(c.to_ascii_lowercase());
        other.modifiers.remove(KeyModifiers::SHIFT);
    } else {
        other.code = CtKeyCode::Char(c.to_ascii_uppercase());
    }
    other
}

/// Let the listener know which layouts the user may be typing on (Settings can
/// change that), and the app what the characters typed say about it.
fn share_layout(app: &mut App, listener: &mut KeyboardListener) {
    listener.set_layouts(&app.typed_legends(), app.layout_trust());
    app.set_terminal_keys(listener.terminal_keys());
}

/// Lines a notch of the mouse wheel scrolls.
const WHEEL_LINES: usize = 3;

/// The mouse wheel scrolls the panel whatever the keyboard is being used
/// for.
fn scroll_with_wheel(app: &mut App, kind: MouseEventKind) {
    match kind {
        MouseEventKind::ScrollUp => app.scroll.up(WHEEL_LINES),
        MouseEventKind::ScrollDown => app.scroll.down(WHEEL_LINES),
        _ => {}
    }
}

/// Feed a terminal key event to the test pipeline and handle UI controls.
fn handle_terminal_key(
    app: &mut App,
    listener: &mut KeyboardListener,
    held: &mut HeldKeyFilter,
    use_evdev: bool,
    key: CtKeyEvent,
) {
    listener.note_caps_lock(&key);
    share_layout(app, listener);
    let command = command_for_event(&key, app, held, Instant::now());

    // When evdev is not in use, the terminal is the test input. Presses,
    // repeats and releases each mean something different to the tests.
    // The keystroke that starts the auto test must not be counted by the
    // test it starts (it would show up as phantom input in the idle step),
    // and neither may its autorepeat and release when the key is held a
    // little long. (With evdev its kernel copy predates the run.)
    if !use_evdev {
        if matches!(command, Command::StartAutoTest | Command::ResetAll) {
            listener.start_over();
        }
        if command == Command::StartAutoTest {
            listener.swallow_press(&key);
        } else {
            listener.send_event(&key);
        }
    }

    // A reset clears the tests under the keystroke that asked for it: its
    // keys (Ctrl and R) are not rollover or stuck-key input for them
    let keys = keystroke_keys(&key, listener.terminal_keys());
    match command {
        Command::ResetCurrent => app.reset_current_on_chord(&keys),
        Command::ResetAll => app.reset_all_on_chord(&keys),
        _ => apply_command(app, command),
    }
    if command == Command::DismissAutoResult && listener.terminal_keys().caps_lock() {
        app.set_status(CAPS_LOCK_STATUS.to_string());
    }
    if use_evdev && command == Command::StartAutoTest && app.input_source != InputSource::Evdev {
        // The run reads the terminal now, which still reports this key
        listener.swallow_press(&key);
    }
}

/// The keys of a command keystroke: the key itself and both keys of each
/// modifier it was typed with (the terminal does not say which one was
/// held). Legacy terminals send Shift+r as 'R'.
///
/// The key is traced from the character it typed on the layouts set. Where
/// the system does not say that it is set to Colemak or Dvorak, evdev reports
/// another key for the R, which the cleared tests then count.
fn keystroke_keys(key: &CtKeyEvent, terminal: &TerminalKeys) -> Vec<KeyCode> {
    let mut keys: Vec<KeyCode> = terminal.command_keycode(key).into_iter().collect();
    let shift = key.modifiers.contains(KeyModifiers::SHIFT)
        || matches!(key.code, CtKeyCode::Char(c) if c.is_uppercase());
    for (held, pair) in [
        (
            key.modifiers.contains(KeyModifiers::CONTROL),
            [keymap::KEY_LCTRL, keymap::KEY_RCTRL],
        ),
        (shift, [keymap::KEY_LSHIFT, keymap::KEY_RSHIFT]),
        (
            key.modifiers.contains(KeyModifiers::ALT),
            [keymap::KEY_LALT, keymap::KEY_RALT],
        ),
        (
            key.modifiers.contains(KeyModifiers::SUPER),
            [keymap::KEY_LSUPER, keymap::KEY_RSUPER],
        ),
    ] {
        if held {
            keys.extend(pair);
        }
    }
    keys
}

/// Carry out a command.
fn apply_command(app: &mut App, command: Command) {
    let view_before = app.view;
    match command {
        Command::None => {}
        Command::Quit => app.quit(),
        Command::AbortAutoTest => app.abort_auto_test(),
        Command::SkipAutoStep => app.skip_auto_step(),
        Command::NextView => app.next_view(),
        Command::PrevView => app.prev_view(),
        Command::ShowView(view) => app.view = view,
        Command::ScrollUp => app.scroll.up(1),
        Command::ScrollDown => app.scroll.down(1),
        Command::PageUp => app.scroll.up(app.scroll.page()),
        Command::PageDown => app.scroll.down(app.scroll.page()),
        Command::StartAutoTest => app.start_auto_test(),
        Command::DismissAutoResult => app.dismiss_auto_result(),
        Command::TogglePause => app.toggle_pause(),
        Command::ResetCurrent => app.reset_current(),
        Command::ResetAll => app.reset_all(),
        Command::Export => {
            // The outcome goes to the status line (export_report sets it on
            // success), never to stderr while the TUI is drawn
            if let Err(e) = app.export_report(&new_file_name()) {
                app.set_status(format!("Export failed: {}", e));
            }
        }
        Command::ToggleShortcuts => app.toggle_shortcuts(),
        Command::ToggleTheme => app.toggle_theme(),
        Command::SendVirtualKeys => app.virtual_test.request_virtual_test(),
        Command::AddOemMapping => app.add_oem_mapping_for_last_unknown(),
        Command::CycleFnMode => app.cycle_fn_mode(),
        Command::ClearOemMappings => app.clear_oem_mappings(),
        Command::SettingsBack => app.view = AppView::Dashboard,
        Command::SettingsUp => {
            if app.settings_selected > 0 {
                app.settings_selected -= 1;
            }
        }
        Command::SettingsDown => {
            let item_count = app.settings_items().len();
            if app.settings_selected + 1 < item_count {
                app.settings_selected += 1;
            }
        }
        Command::SettingsIncrease => app.adjust_setting(true),
        Command::SettingsDecrease => app.adjust_setting(false),
        Command::SettingsSave => app.save_config(),
    }
    // Entering a key-test view: say how commands work there
    if app.view != view_before && is_key_test_view(app.view) {
        let hint = if app.view == AppView::Shortcuts {
            SHORTCUTS_VIEW_HINT
        } else {
            TEST_VIEW_HINT
        };
        app.set_status(hint.to_string());
    }
}

/// Main-loop frame interval for a refresh rate read from the config.
///
/// The config file is hand-editable, so 0 Hz (division by zero) and absurd
/// rates (a busy loop) are clamped to 1-1000 Hz.
fn frame_interval(refresh_rate_hz: u32) -> Duration {
    Duration::from_micros(1_000_000 / u64::from(refresh_rate_hz.clamp(1, 1000)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyboard_testkit::tests::Finding;

    #[test]
    fn keyboard_options_set_what_they_name() {
        let parse = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            let mut config = KeyboardConfig {
                legends: "de".to_string(),
                ..KeyboardConfig::default()
            };
            keyboard_args(&mut config, &args).map(|()| config)
        };
        let set = parse(&["--size", "tkl", "--layout", "iso", "--legends", "fi"]).unwrap();
        assert_eq!(set.size, FormFactor::Tkl);
        assert_eq!(set.layout, LayoutChoice::Iso);
        assert_eq!(set.legends, "se");
        // The config file applies where no option is given
        assert_eq!(parse(&["--size", "60"]).unwrap().legends, "de");
        assert_eq!(parse(&["--legends", "auto"]).unwrap().legends, "");
        assert_eq!(parse(&["--size", "40"]).unwrap().size.id(), "40");
        assert_eq!(parse(&["--size", "pad"]).unwrap().size, FormFactor::Pad);
        // A wrong or missing value names the ones there are
        for (args, known) in [
            (&["--size", "huge"][..], "tkl"),
            (&["--size", "30"], "40, laptop, pad"),
            (&["--size"], "numpad"),
            (&["--layout", "--legends", "de"], "abnt2"),
            (&["--legends", "klingon"], "de"),
        ] {
            let message = parse(args).unwrap_err();
            assert!(message.contains(known), "{message}");
        }
    }

    fn press(code: CtKeyCode, modifiers: KeyModifiers) -> CtKeyEvent {
        CtKeyEvent::new_with_kind(code, modifiers, KeyEventKind::Press)
    }

    fn plain(c: char) -> CtKeyEvent {
        press(CtKeyCode::Char(c), KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> CtKeyEvent {
        press(CtKeyCode::Char(c), KeyModifiers::CONTROL)
    }

    /// Legacy terminals and Windows: Shift+a arrives as 'A' with SHIFT
    fn legacy_shift(c: char) -> CtKeyEvent {
        press(CtKeyCode::Char(c), KeyModifiers::SHIFT)
    }

    /// Kitty keyboard protocol: Shift+a arrives as the base key 'a' with SHIFT
    fn kitty_shift(c: char) -> CtKeyEvent {
        press(CtKeyCode::Char(c), KeyModifiers::SHIFT)
    }

    fn cmd(key: CtKeyEvent, view: AppView) -> Command {
        command_for_key(&key, view, AutoKeys::Free, true)
    }

    const TEST_VIEWS: [AppView; 8] = [
        AppView::PollingRate,
        AppView::HoldRelease,
        AppView::Stickiness,
        AppView::Rollover,
        AppView::Latency,
        AppView::Shortcuts,
        AppView::Virtual,
        AppView::OemKeys,
    ];

    #[test]
    fn mashing_keys_in_test_views_never_triggers_commands() {
        // Every printable key a user may hit while testing, plain and shifted
        let mut keys: Vec<CtKeyEvent> = "abcdefghijklmnopqrstuvwxyz0123456789 -=[];',./`\\"
            .chars()
            .flat_map(|c| [plain(c), kitty_shift(c)])
            .collect();
        keys.extend("ASRE?!@QZ".chars().map(legacy_shift));
        keys.extend(
            [
                CtKeyCode::Enter,
                CtKeyCode::Backspace,
                CtKeyCode::Up,
                CtKeyCode::F(5),
            ]
            .map(|k| press(k, KeyModifiers::NONE)),
        );
        for view in TEST_VIEWS {
            for key in &keys {
                let command = cmd(*key, view);
                let view_action = matches!(
                    (view, key.code),
                    (AppView::Virtual, CtKeyCode::Char('v'))
                        | (AppView::OemKeys, CtKeyCode::Char('a' | 'f' | 'c'))
                ) && key.modifiers.is_empty();
                assert!(
                    command == Command::None || view_action,
                    "{:?} in {:?} gave {:?}",
                    key,
                    view,
                    command
                );
            }
        }
    }

    #[test]
    fn test_views_keep_navigation_quit_and_ctrl_commands() {
        for view in TEST_VIEWS {
            assert_eq!(
                cmd(press(CtKeyCode::Esc, KeyModifiers::NONE), view),
                Command::Quit
            );
            assert_eq!(cmd(ctrl('c'), view), Command::Quit);
            assert_eq!(
                cmd(press(CtKeyCode::Tab, KeyModifiers::NONE), view),
                Command::NextView
            );
            assert_eq!(
                cmd(press(CtKeyCode::BackTab, KeyModifiers::SHIFT), view),
                Command::PrevView
            );
            assert_eq!(
                cmd(press(CtKeyCode::Tab, KeyModifiers::SHIFT), view),
                Command::PrevView
            );
            if view != AppView::Shortcuts {
                assert_eq!(cmd(ctrl('p'), view), Command::TogglePause);
                assert_eq!(cmd(ctrl('r'), view), Command::ResetCurrent);
                assert_eq!(cmd(ctrl('e'), view), Command::Export);
            }
        }
        assert_eq!(cmd(plain('v'), AppView::Virtual), Command::SendVirtualKeys);
        assert_eq!(cmd(plain('a'), AppView::OemKeys), Command::AddOemMapping);
        assert_eq!(cmd(plain('f'), AppView::OemKeys), Command::CycleFnMode);
        assert_eq!(cmd(plain('c'), AppView::OemKeys), Command::ClearOemMappings);
    }

    #[test]
    fn every_view_can_be_scrolled() {
        let page_up = press(CtKeyCode::PageUp, KeyModifiers::NONE);
        let page_down = press(CtKeyCode::PageDown, KeyModifiers::NONE);
        let views =
            TEST_VIEWS
                .into_iter()
                .chain([AppView::Dashboard, AppView::AutoTest, AppView::Help]);
        for view in views {
            let page_keys = view == AppView::Shortcuts || !is_key_test_view(view);
            let ctrl_keys = view != AppView::Shortcuts;
            for (key, works, command) in [
                (page_up, page_keys, Command::PageUp),
                (page_down, page_keys, Command::PageDown),
                (ctrl('u'), ctrl_keys, Command::PageUp),
                (ctrl('d'), ctrl_keys, Command::PageDown),
            ] {
                let expected = if works { command } else { Command::None };
                assert_eq!(cmd(key, view), expected, "{key:?} in {view:?}");
            }
        }
        // A combo with Page Down is what the Shortcuts view tests
        assert_eq!(
            cmd(
                press(CtKeyCode::PageDown, KeyModifiers::ALT),
                AppView::Shortcuts
            ),
            Command::None
        );
        // While the auto test runs, and before its result is dismissed
        for auto in [AutoKeys::Running, AutoKeys::Ended { quiet: false }] {
            let run = |key| command_for_key(&key, AppView::AutoTest, auto, true);
            assert_eq!(run(ctrl('d')), Command::PageDown);
            assert_eq!(run(ctrl('u')), Command::PageUp);
            assert_eq!(run(page_down), Command::None);
        }
    }

    #[test]
    fn the_wheel_and_the_keys_move_the_panel() {
        let drawn = |app: &mut App| {
            let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
            terminal.draw(|frame| draw(frame, app)).unwrap();
            let screen = terminal.backend().to_string();
            // (Without the status bar, where the clock goes on)
            screen.trim_end().rsplit_once('\n').unwrap().0.to_string()
        };
        let mut app = App::default();
        app.view = AppView::Help;
        let top = drawn(&mut app);
        for (down, up) in [
            (Command::PageDown, Command::PageUp),
            (Command::ScrollDown, Command::ScrollUp),
        ] {
            apply_command(&mut app, down);
            assert_ne!(drawn(&mut app), top, "{down:?}");
            apply_command(&mut app, up);
            assert_eq!(drawn(&mut app), top, "{up:?}");
        }
        scroll_with_wheel(&mut app, MouseEventKind::ScrollDown);
        assert_ne!(drawn(&mut app), top);
        scroll_with_wheel(&mut app, MouseEventKind::ScrollUp);
        scroll_with_wheel(&mut app, MouseEventKind::Moved);
        assert_eq!(drawn(&mut app), top);
    }

    #[test]
    fn ctrl_combos_are_test_input_in_the_shortcuts_view() {
        // Testing Ctrl+R / Ctrl+P / Ctrl+E there must not reset the recorded
        // shortcuts, pause the capture or write a report.
        for c in "abcdefghijklmnopqrstuvwxyz".chars().filter(|c| *c != 'c') {
            assert_eq!(cmd(ctrl(c), AppView::Shortcuts), Command::None, "Ctrl+{c}");
        }
        assert_eq!(cmd(ctrl('c'), AppView::Shortcuts), Command::Quit);
        let mut app = App::default();
        apply_command(&mut app, Command::ShowView(AppView::Shortcuts));
        assert_eq!(app.get_status(), Some(SHORTCUTS_VIEW_HINT));
    }

    #[test]
    fn overview_screens_keep_single_key_commands() {
        for view in [AppView::Dashboard, AppView::AutoTest, AppView::Help] {
            assert_eq!(cmd(plain('q'), view), Command::Quit);
            assert_eq!(cmd(plain(' '), view), Command::TogglePause);
            assert_eq!(cmd(plain('r'), view), Command::ResetCurrent);
            assert_eq!(cmd(plain('e'), view), Command::Export);
            assert_eq!(cmd(plain('m'), view), Command::ToggleShortcuts);
            assert_eq!(cmd(plain('t'), view), Command::ToggleTheme);
            assert_eq!(cmd(plain('5'), view), Command::ShowView(AppView::Rollover));
            assert_eq!(cmd(plain('1'), view), Command::ShowView(AppView::Dashboard));
            assert_eq!(cmd(plain('0'), view), Command::ShowView(AppView::AutoTest));
            // "Press A for the full auto test": the A key, without Shift
            assert_eq!(cmd(plain('a'), view), Command::StartAutoTest);
            assert_eq!(cmd(plain('s'), view), Command::ShowView(AppView::Settings));
            // View actions belong to their views only
            assert_eq!(cmd(plain('v'), view), Command::None);
            assert_eq!(cmd(plain('f'), view), Command::None);
        }
        // Number keys freed with 'm'
        assert_eq!(
            command_for_key(&plain('5'), AppView::Dashboard, AutoKeys::Free, false),
            Command::None
        );
    }

    #[test]
    fn shifted_commands_work_with_legacy_and_kitty_terminals() {
        // (legacy/Windows character, kitty base key) for the same keystroke
        for (legacy, kitty, expected) in [
            ('A', 'a', Command::StartAutoTest),
            ('S', 's', Command::ShowView(AppView::Settings)),
            ('R', 'r', Command::ResetAll),
            ('?', '/', Command::ShowView(AppView::Help)),
        ] {
            assert_eq!(cmd(legacy_shift(legacy), AppView::Dashboard), expected);
            assert_eq!(cmd(kitty_shift(kitty), AppView::Dashboard), expected);
            assert_eq!(cmd(kitty_shift(kitty), AppView::AutoTest), expected);
        }
        // Ctrl+Shift chords are still Ctrl chords
        assert_eq!(
            cmd(
                press(
                    CtKeyCode::Char('c'),
                    KeyModifiers::CONTROL | KeyModifiers::SHIFT
                ),
                AppView::Rollover
            ),
            Command::Quit
        );
    }

    #[test]
    fn running_auto_test_captures_every_key() {
        let run =
            |key: CtKeyEvent| command_for_key(&key, AppView::AutoTest, AutoKeys::Running, true);
        for key in [
            plain('q'),
            plain(' '),
            plain('A'),
            legacy_shift('A'),
            press(CtKeyCode::Esc, KeyModifiers::NONE),
            press(CtKeyCode::Tab, KeyModifiers::NONE),
            ctrl('p'),
            ctrl('r'),
            ctrl('e'),
        ] {
            assert_eq!(run(key), Command::None, "{:?}", key);
        }
        assert_eq!(run(ctrl('n')), Command::SkipAutoStep);
        assert_eq!(run(ctrl('c')), Command::AbortAutoTest);
    }

    #[test]
    fn keys_still_typed_as_the_auto_test_ends_are_not_commands() {
        // Tapping 'r' (or q, Space, a digit...) for the rapid-tap step a
        // moment after it ended must not reset the run, quit or pause, and
        // neither may those keys after a pause
        let enter = press(CtKeyCode::Enter, KeyModifiers::NONE);
        for quiet in [false, true] {
            let ended = |key: CtKeyEvent| {
                command_for_key(&key, AppView::AutoTest, AutoKeys::Ended { quiet }, true)
            };
            for key in [
                plain('q'),
                plain('r'),
                plain(' '),
                plain('e'),
                plain('5'),
                legacy_shift('R'),
                legacy_shift('A'),
                press(CtKeyCode::Esc, KeyModifiers::NONE),
                press(CtKeyCode::Tab, KeyModifiers::NONE),
            ] {
                assert_eq!(ended(key), Command::None, "{:?}", key);
            }
            // Deliberate Ctrl chords still work (there is nothing left to skip)
            assert_eq!(ended(ctrl('c')), Command::Quit);
            assert_eq!(ended(ctrl('e')), Command::Export);
            assert_eq!(ended(ctrl('r')), Command::ResetCurrent);
            assert_eq!(ended(ctrl('n')), Command::None);
            // Enter typed along with other keys is test input; after a
            // pause it gives the commands back
            let dismiss = if quiet {
                Command::DismissAutoResult
            } else {
                Command::None
            };
            assert_eq!(ended(enter), dismiss);
        }
        // Once the result is dismissed the Auto view's keys are back
        assert_eq!(cmd(plain('r'), AppView::AutoTest), Command::ResetCurrent);
        assert_eq!(cmd(enter, AppView::AutoTest), Command::None);
    }

    #[test]
    fn pausing_after_a_disconnect_stops_the_run_does_not_free_command_keys() {
        // The keyboard drops out mid-sweep and comes back; the user goes on
        // with the sweep after a pause of several seconds
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        app.start_auto_test();
        app.keyboard_disconnected("USB Keyboard");
        app.abort_auto_test();
        let ended = app.auto_test.finished_at().unwrap();
        let at = |ms: u64| ended + Duration::from_millis(ms);
        let mut held = HeldKeyFilter::default();
        for (ms, key) in [
            (6_000, plain('q')),
            (6_400, plain('r')),
            (6_900, legacy_shift('R')),
            (7_300, plain(' ')),
            (7_800, press(CtKeyCode::Esc, KeyModifiers::NONE)),
            (8_200, press(CtKeyCode::Tab, KeyModifiers::NONE)),
        ] {
            let command = command_for_event(&key, &app, &mut held, at(ms));
            assert_eq!(command, Command::None, "{key:?} {ms} ms after the stop");
            apply_command(&mut app, command);
            // The evdev copy of the key, read in the same frame
            app.process_event(&KeyEvent::new(
                keyboard_testkit::keyboard::crossterm_to_keycode(key.code),
                keyboard_testkit::keyboard::KeyEventType::Press,
                at(ms),
                0,
            ));
        }
        // An Enter typed in the sweep, right after other keys, is test input
        let enter = press(CtKeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            command_for_event(&enter, &app, &mut held, at(8_700)),
            Command::None
        );
        assert!(app.auto_result_pending());

        // Enter after a pause gives the commands back
        let command = command_for_event(&enter, &app, &mut held, at(12_000));
        assert_eq!(command, Command::DismissAutoResult);
        apply_command(&mut app, command);
        assert!(!app.auto_result_pending());
        let command = command_for_event(&plain('q'), &app, &mut held, at(13_000));
        assert_eq!(command, Command::Quit);
    }

    #[test]
    fn enter_pressed_again_and_again_dismisses_the_result_once_quiet() {
        // A press-only terminal (no releases): the user taps on as the
        // rapid-tap step ends, then presses Enter every 600 ms until the
        // commands come back. Enter pressed again that soon looks held.
        let mut app = App::default();
        app.set_input_source(InputSource::TerminalPressOnly);
        app.start_auto_test();
        app.abort_auto_test();
        let ended = app.auto_test.finished_at().unwrap();
        let at = |ms: u64| ended + Duration::from_millis(ms);
        app.process_event(&KeyEvent::new(
            KeyCode(30),
            keyboard_testkit::keyboard::KeyEventType::Press,
            at(500),
            0,
        ));
        let enter = press(CtKeyCode::Enter, KeyModifiers::NONE);
        let mut held = HeldKeyFilter::default();
        let mut commands = Vec::new();
        for ms in (1_500..4_000).step_by(600) {
            let command = command_for_event(&enter, &app, &mut held, at(ms));
            apply_command(&mut app, command);
            commands.push((ms, command));
        }
        assert_eq!(
            commands,
            vec![
                (1_500, Command::None),
                (2_100, Command::None),
                (2_700, Command::DismissAutoResult),
                (3_300, Command::None),
                (3_900, Command::None),
            ]
        );
        assert!(!app.auto_result_pending());
    }

    /// Commands for `keys`, each `(ms after the first, key)`, fed to `app`
    /// the way the main loop does, applying each command as it comes.
    fn commands_for(app: &mut App, keys: &[(u64, CtKeyEvent)]) -> Vec<Command> {
        let mut held = HeldKeyFilter::default();
        let t0 = Instant::now();
        keys.iter()
            .map(|(ms, key)| {
                let command =
                    command_for_event(key, app, &mut held, t0 + Duration::from_millis(*ms));
                apply_command(app, command);
                command
            })
            .collect()
    }

    /// A key held down in a terminal without release events: the press, then
    /// autorepeat after 500 ms every 33 ms until `until_ms`.
    fn held_down(key: CtKeyEvent, until_ms: u64) -> Vec<(u64, CtKeyEvent)> {
        let mut reports = vec![(0, key)];
        reports.extend((500..=until_ms).step_by(33).map(|ms| (ms, key)));
        reports
    }

    #[test]
    fn holding_a_command_key_fires_it_once() {
        // Ctrl+N held for 0.7 s during the auto test skips one step, not all
        let mut app = App::default();
        app.start_auto_test();
        let commands = commands_for(&mut app, &held_down(ctrl('n'), 700));
        assert_eq!(
            commands
                .iter()
                .filter(|c| **c == Command::SkipAutoStep)
                .count(),
            1
        );
        assert!(app.auto_test_running());

        // Ctrl+C held a little long aborts the run but does not then quit
        let commands = commands_for(&mut app, &held_down(ctrl('c'), 700));
        assert_eq!(commands[0], Command::AbortAutoTest);
        assert!(
            commands[1..].iter().all(|c| *c == Command::None),
            "{commands:?}"
        );
        assert_eq!(app.state, AppState::Running);

        // Space held on the Dashboard pauses once, and stays paused
        let mut app = App::default();
        commands_for(&mut app, &held_down(plain(' '), 900));
        assert_eq!(app.state, AppState::Paused);

        // Esc held in Settings goes back, and does not quit from the Dashboard
        let mut app = App::default();
        app.view = AppView::Settings;
        commands_for(
            &mut app,
            &held_down(press(CtKeyCode::Esc, KeyModifiers::NONE), 900),
        );
        assert_eq!(app.view, AppView::Dashboard);
        assert_eq!(app.state, AppState::Running);
    }

    #[test]
    fn separate_presses_and_moving_keys_still_work() {
        // Two separate Ctrl+N presses skip two steps
        let mut app = App::default();
        app.start_auto_test();
        let commands = commands_for(&mut app, &[(0, ctrl('n')), (1200, ctrl('n'))]);
        assert_eq!(commands, vec![Command::SkipAutoStep; 2]);

        // A reported release ends the keystroke (kitty, Windows console), so
        // a quick second press is a new one
        let release = CtKeyEvent::new_with_kind(
            CtKeyCode::Char(' '),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        let mut app = App::default();
        commands_for(
            &mut app,
            &[(0, plain(' ')), (90, release), (200, plain(' '))],
        );
        assert_eq!(app.state, AppState::Running);

        // The release ends the keystroke also when it comes after the
        // modifier was let go (kitty, Windows console): Ctrl+N up as a
        // plain 'n', Shift+R up as 'r'. Two quick Ctrl+N skip two steps.
        let up = |c| {
            CtKeyEvent::new_with_kind(
                CtKeyCode::Char(c),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            )
        };
        let mut app = App::default();
        app.start_auto_test();
        let commands = commands_for(
            &mut app,
            &[(0, ctrl('n')), (120, up('n')), (350, ctrl('n'))],
        );
        assert_eq!(
            commands,
            vec![Command::SkipAutoStep, Command::None, Command::SkipAutoStep]
        );
        let mut app = App::default();
        let commands = commands_for(
            &mut app,
            &[
                (0, legacy_shift('R')),
                (100, up('r')),
                (300, legacy_shift('R')),
            ],
        );
        assert_eq!(
            commands,
            vec![Command::ResetAll, Command::None, Command::ResetAll]
        );

        // Holding Tab or an arrow key keeps moving
        let mut app = App::default();
        let commands = commands_for(
            &mut app,
            &held_down(press(CtKeyCode::Tab, KeyModifiers::NONE), 600),
        );
        assert!(commands.iter().all(|c| *c == Command::NextView));
        assert_eq!(
            app.view,
            AppView::from_index(commands.len() % AppView::all().len())
        );
    }

    #[test]
    fn only_key_presses_are_commands() {
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            let key = CtKeyEvent::new_with_kind(CtKeyCode::Esc, KeyModifiers::NONE, kind);
            assert_eq!(cmd(key, AppView::Dashboard), Command::None);
        }
    }

    #[test]
    fn altgr_and_unmapped_characters_are_never_commands() {
        // AltGr is Ctrl+Alt on Windows; Ctrl+Q is not a command
        let altgr = press(
            CtKeyCode::Char('e'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        assert_eq!(cmd(altgr, AppView::Rollover), Command::None);
        assert_eq!(cmd(ctrl('q'), AppView::Dashboard), Command::None);
        for c in ['é', 'ß', 'ü', '€', 'ñ'] {
            for view in [AppView::Dashboard, AppView::Rollover, AppView::Settings] {
                assert_eq!(cmd(plain(c), view), Command::None);
                assert_eq!(cmd(kitty_shift(c), view), Command::None);
            }
        }
    }

    #[test]
    fn settings_view_keys() {
        let v = AppView::Settings;
        assert_eq!(cmd(plain('q'), v), Command::SettingsBack);
        assert_eq!(
            cmd(press(CtKeyCode::Esc, KeyModifiers::NONE), v),
            Command::SettingsBack
        );
        assert_eq!(cmd(plain('s'), v), Command::SettingsSave);
        assert_eq!(
            cmd(press(CtKeyCode::Right, KeyModifiers::NONE), v),
            Command::SettingsIncrease
        );
        assert_eq!(
            cmd(press(CtKeyCode::Tab, KeyModifiers::NONE), v),
            Command::NextView
        );
        assert_eq!(cmd(ctrl('c'), v), Command::Quit);
    }

    #[test]
    fn entering_a_test_view_shows_the_command_hint() {
        let mut app = App::default();
        apply_command(&mut app, Command::ShowView(AppView::Rollover));
        assert_eq!(app.get_status(), Some(TEST_VIEW_HINT));
        // Mashing keys there leaves the app running and data intact
        app.process_event(&keyboard_testkit::keyboard::KeyEvent::new(
            keyboard_testkit::keyboard::KeyCode(16),
            keyboard_testkit::keyboard::KeyEventType::Press,
            std::time::Instant::now(),
            0,
        ));
        for c in "qre ".chars() {
            let command = cmd(plain(c), app.view);
            apply_command(&mut app, command);
        }
        assert_eq!(app.state, AppState::Running);
        assert_eq!(app.total_events, 1);
    }

    /// Feed `keys` to a fresh app through the terminal path (no evdev), the
    /// way the main loop does, then let the idle step of the auto test the
    /// first one started run its course.
    fn idle_findings_after(source: InputSource, keys: &[CtKeyEvent]) -> Vec<Finding> {
        let (tx, rx) = mpsc::channel();
        let mut listener = KeyboardListener::new(tx);
        listener.set_release_reporting(source.has_release_events());
        let mut app = App::default();
        app.set_input_source(source);
        let mut held = HeldKeyFilter::default();
        for key in keys {
            handle_terminal_key(&mut app, &mut listener, &mut held, false, *key);
            listener.poll();
            while let Ok(event) = rx.try_recv() {
                app.process_event(&event);
            }
        }
        assert!(app.auto_test_running());
        app.auto_test
            .tick_at(Instant::now() + keyboard_testkit::tests::IDLE_DURATION);
        app.refresh_findings();
        app.findings.clone()
    }

    #[test]
    fn holding_the_start_key_is_not_phantom_input() {
        let shift_a =
            |kind| CtKeyEvent::new_with_kind(CtKeyCode::Char('A'), KeyModifiers::SHIFT, kind);
        let kitty_a =
            |kind| CtKeyEvent::new_with_kind(CtKeyCode::Char('a'), KeyModifiers::SHIFT, kind);
        // Press-only terminal: the held 'A' arrives again as autorepeat
        let press_only = vec![shift_a(KeyEventKind::Press); 12];
        // Kitty protocol: repeat events, then the release
        let mut kitty = vec![kitty_a(KeyEventKind::Press)];
        kitty.extend([kitty_a(KeyEventKind::Repeat); 10]);
        kitty.push(kitty_a(KeyEventKind::Release));
        // Windows console: repeats are presses, then the release
        let mut console = vec![shift_a(KeyEventKind::Press); 10];
        console.push(shift_a(KeyEventKind::Release));
        for (source, keys) in [
            (InputSource::TerminalPressOnly, press_only),
            (InputSource::TerminalWithRelease, kitty),
            (InputSource::TerminalWithRelease, console),
        ] {
            let findings = idle_findings_after(source, &keys);
            assert!(
                !findings.iter().any(|f| f.category == "Phantom input"),
                "{:?}: {:?}",
                source,
                findings
            );
        }

        // A different key pressed during the idle step is still caught
        let keys = [
            shift_a(KeyEventKind::Press),
            press(CtKeyCode::Char('j'), KeyModifiers::NONE),
        ];
        let findings = idle_findings_after(InputSource::TerminalPressOnly, &keys);
        assert!(findings.iter().any(|f| f.category == "Phantom input"));
    }

    /// Escape sequences crossterm writes for the terminal modes involved.
    #[cfg(unix)]
    mod seq {
        pub const ALT_SCREEN_ON: &str = "\x1b[?1049h";
        pub const ALT_SCREEN_OFF: &str = "\x1b[?1049l";
        pub const FLAGS_PUSH: &str = "\x1b[>";
        pub const FLAGS_POP: &str = "\x1b[<1u";
        pub const CURSOR_SHOW: &str = "\x1b[?25h";
    }

    // (Unix only: on Windows crossterm drives the console through its API
    // rather than writing these sequences.)
    #[cfg(unix)]
    #[test]
    fn keyboard_flags_live_on_the_alternate_screen_and_the_cursor_comes_back() {
        // Terminals keep one flag stack per screen: the flags must be pushed
        // after entering the alternate screen and popped before leaving it,
        // or the TUI gets no releases and the shell keeps the flags.
        let mut out = Vec::new();
        execute!(out, EnterAlternateScreen).unwrap();
        push_keyboard_flags(&mut out).unwrap();
        leave_tui(&mut out, true).unwrap();
        let out = String::from_utf8(out).unwrap();
        let at = |s: &str| out.find(s).unwrap_or_else(|| panic!("{s:?} in {out:?}"));
        assert!(at(seq::ALT_SCREEN_ON) < at(seq::FLAGS_PUSH));
        assert!(at(seq::FLAGS_PUSH) < at(seq::FLAGS_POP));
        assert!(at(seq::FLAGS_POP) < at(seq::ALT_SCREEN_OFF));
        // ratatui hides the cursor on every frame; a panic must not leave
        // the shell without one
        assert!(at(seq::ALT_SCREEN_OFF) < at(seq::CURSOR_SHOW));

        // Without pushed flags (evdev input, or a terminal without the
        // protocol) nothing is popped from the shell's stack
        let mut out = Vec::new();
        leave_tui(&mut out, false).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(!out.contains(seq::FLAGS_POP), "{out:?}");
        assert!(out.contains(seq::CURSOR_SHOW), "{out:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_device_option_names_one_keyboard() {
        let args = |list: &[&str]| -> Vec<String> { list.iter().map(|a| a.to_string()).collect() };
        assert_eq!(device_arg(&args(&["kt", "--auto"])), Ok(None));
        assert_eq!(
            device_arg(&args(&["kt", "--device", "/dev/input/event7", "--auto"])),
            Ok(Some("/dev/input/event7".into()))
        );
        assert!(device_arg(&args(&["kt", "--device"])).is_err());
        assert!(device_arg(&args(&["kt", "--device", "--auto"])).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn commands_do_not_show_where_the_user_types() {
        let key = |c| CtKeyEvent::new(CtKeyCode::Char(c), KeyModifiers::NONE);
        let mut app = App::default();
        // Views and commands may be chosen over SSH while the keyboard under
        // test is on the desk
        assert!(!is_test_input(&key('3'), &app));
        assert!(!is_test_input(&key('q'), &app));
        assert!(is_test_input(&key('h'), &app));
        app.view = AppView::Rollover;
        assert!(is_test_input(&key('3'), &app));
        app.start_auto_test();
        assert!(is_test_input(&key('q'), &app));
        let ctrl_n = CtKeyEvent::new(CtKeyCode::Char('n'), KeyModifiers::CONTROL);
        assert!(!is_test_input(&ctrl_n, &app));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_key_that_starts_a_run_on_the_terminal_is_not_phantom_input() {
        // The run was stopped because the keys only reach the terminal; A
        // starts one that reads them there, and is held a little too long
        let (tx, rx) = mpsc::channel();
        let mut listener = KeyboardListener::new(tx);
        listener.set_release_reporting(true);
        let mut held = HeldKeyFilter::default();
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        app.start_auto_test();
        app.typing_only_in_terminal(InputSource::TerminalWithRelease);
        app.dismiss_auto_result();
        let a = |kind| CtKeyEvent::new_with_kind(CtKeyCode::Char('A'), KeyModifiers::SHIFT, kind);
        handle_terminal_key(
            &mut app,
            &mut listener,
            &mut held,
            true,
            a(KeyEventKind::Press),
        );
        assert!(app.auto_test_running());
        assert_eq!(app.input_source, InputSource::TerminalWithRelease);
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            handle_terminal_key(&mut app, &mut listener, &mut held, false, a(kind));
        }
        assert!(rx.try_iter().next().is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_keyboard_that_was_typed_on_counts_as_disconnected() {
        let gone = |name: &str, typed| EvdevDeviceChange::Disconnected {
            path: std::path::PathBuf::from("/dev/input/event9"),
            name: name.to_string(),
            typed,
        };
        // Pulling out a YubiKey mid-sweep leaves the run and the findings alone
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        app.start_auto_test();
        let mut batch = DeviceBatch::default();
        let yubikey = gone("Yubico YubiKey OTP+FIDO+CCID", false);
        apply_device_change(&mut app, yubikey, 2, &mut batch);
        assert!(app.auto_test_running());
        assert_eq!(app.keyboard_disconnects(), 0);
        assert!(app.get_status().unwrap().contains("YubiKey"));

        // The keyboard being typed on going away (with its media-key node,
        // never typed on, in the same poll) stops the run and is a finding
        let mut batch = DeviceBatch::default();
        apply_device_change(&mut app, gone("USB Keyboard", true), 2, &mut batch);
        let media = gone("USB Keyboard Consumer Control", false);
        apply_device_change(&mut app, media, 1, &mut batch);
        assert!(!app.auto_test_running());
        assert_eq!(app.keyboard_disconnects(), 1);
        assert!(app.findings.iter().any(|f| f.category == "Connection"));
        let status = app.get_status().unwrap();
        assert!(
            status.starts_with("Keyboard disconnected: USB Keyboard"),
            "{status}"
        );
        assert!(status.ends_with("auto test stopped"), "{status}");
    }

    #[test]
    fn aborting_the_idle_check_with_ctrl_c_is_not_phantom_input() {
        use keyboard_testkit::keyboard::{KeyCode, KeyEventType};
        let issues = |app: &App| -> Vec<&'static str> {
            app.findings
                .iter()
                .filter(|f| f.is_issue())
                .map(|f| f.category)
                .collect()
        };
        // Evdev: the Ctrl press is read from the device a frame or more
        // before the terminal delivers Ctrl+C
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        app.start_auto_test();
        app.process_event(&KeyEvent::new(
            KeyCode(29),
            KeyEventType::Press,
            Instant::now(),
            0,
        ));
        let (tx, _rx) = mpsc::channel();
        let mut listener = KeyboardListener::new(tx);
        let mut held = HeldKeyFilter::default();
        handle_terminal_key(&mut app, &mut listener, &mut held, true, ctrl('c'));
        assert!(!app.auto_test_running());
        assert!(issues(&app).is_empty(), "{:?}", app.findings);

        // Kitty protocol: the bare Ctrl press is reported as a key event
        let ctrl_key = CtKeyCode::Modifier(crossterm::event::ModifierKeyCode::LeftControl);
        let keys = [
            press(CtKeyCode::Char('a'), KeyModifiers::SHIFT),
            press(ctrl_key, KeyModifiers::CONTROL),
            ctrl('c'),
        ];
        let (tx, rx) = mpsc::channel();
        let mut listener = KeyboardListener::new(tx);
        listener.set_release_reporting(true);
        let mut app = App::default();
        app.set_input_source(InputSource::TerminalWithRelease);
        let mut held = HeldKeyFilter::default();
        for key in keys {
            handle_terminal_key(&mut app, &mut listener, &mut held, false, key);
            while let Ok(event) = rx.try_recv() {
                app.process_event(&event);
            }
        }
        assert!(!app.auto_test_running());
        assert!(issues(&app).is_empty(), "{:?}", app.findings);
        // Quitting with Ctrl still held is not a key without a release either
        app.refresh_findings();
        assert!(issues(&app).is_empty(), "{:?}", app.findings);
    }

    /// An evdev key event: kernel time `at`.
    fn evdev(key: u16, kind: keyboard_testkit::keyboard::KeyEventType, at: Instant) -> KeyEvent {
        KeyEvent::new(keyboard_testkit::keyboard::KeyCode(key), kind, at, 0)
    }

    #[test]
    fn the_reset_chord_is_not_counted_as_rollover() {
        use keyboard_testkit::keyboard::KeyEventType::{Press, Release};
        const CTRL: u16 = 29;
        const R: u16 = 19;
        // Evdev: Ctrl is read from the device long before the terminal
        // delivers Ctrl+R; the R press is read either just before the
        // terminal key (`r_first`) or on the next loop iteration
        for r_first in [false, true] {
            let mut app = App::default();
            app.set_input_source(InputSource::Evdev);
            app.view = AppView::Rollover;
            let t0 = Instant::now() - Duration::from_millis(300);
            app.process_event(&evdev(CTRL, Press, t0));
            let r_down = t0 + Duration::from_millis(150);
            if r_first {
                app.process_event(&evdev(R, Press, r_down));
            }
            let (tx, _rx) = mpsc::channel();
            let mut listener = KeyboardListener::new(tx);
            let mut held = HeldKeyFilter::default();
            handle_terminal_key(&mut app, &mut listener, &mut held, true, ctrl('r'));
            if !r_first {
                app.process_event(&evdev(R, Press, r_down));
            }
            let later = Instant::now() + Duration::from_millis(100);
            app.process_event(&evdev(R, Release, later));
            app.process_event(&evdev(CTRL, Release, later));
            assert_eq!(
                app.rollover_test.max_rollover(),
                0,
                "R read first: {r_first}"
            );
            assert_eq!(app.rollover_test.rollover_rating(), "Not tested");
            assert_eq!(app.rollover_test.peak_summary(), "0");

            // The next keys are counted as usual
            let t = Instant::now() + Duration::from_millis(200);
            for key in [30, 31, 32] {
                app.process_event(&evdev(key, Press, t));
            }
            assert_eq!(app.rollover_test.rollover_rating(), "3KRO");
        }

        // Kitty protocol: Ctrl comes as a key of its own; Shift+R (Reset All)
        // on the Dashboard the same way
        let ctrl_key = CtKeyCode::Modifier(crossterm::event::ModifierKeyCode::LeftControl);
        let shift_key = CtKeyCode::Modifier(crossterm::event::ModifierKeyCode::LeftShift);
        let up =
            |code, modifiers| CtKeyEvent::new_with_kind(code, modifiers, KeyEventKind::Release);
        for (view, modifier, modifiers, key) in [
            (AppView::Rollover, ctrl_key, KeyModifiers::CONTROL, 'r'),
            (AppView::Dashboard, shift_key, KeyModifiers::SHIFT, 'r'),
        ] {
            let (tx, rx) = mpsc::channel();
            let mut listener = KeyboardListener::new(tx);
            listener.set_release_reporting(true);
            let mut app = App::default();
            app.set_input_source(InputSource::TerminalWithRelease);
            app.view = view;
            let mut held = HeldKeyFilter::default();
            for event in [
                press(modifier, modifiers),
                press(CtKeyCode::Char(key), modifiers),
                up(CtKeyCode::Char(key), modifiers),
                up(modifier, KeyModifiers::NONE),
            ] {
                handle_terminal_key(&mut app, &mut listener, &mut held, false, event);
                while let Ok(event) = rx.try_recv() {
                    app.process_event(&event);
                }
            }
            assert_eq!(app.rollover_test.max_rollover(), 0, "{view:?}");
            assert_eq!(app.stickiness_test.held_keys().len(), 0, "{view:?}");
        }
    }

    #[test]
    fn keys_held_before_the_reset_chord_are_kept() {
        use keyboard_testkit::keyboard::KeyEventType::Press;
        const CTRL: u16 = 29;
        const J: u16 = 36;
        let reset = |app: &mut App| {
            let (tx, _rx) = mpsc::channel();
            let mut listener = KeyboardListener::new(tx);
            let mut held = HeldKeyFilter::default();
            handle_terminal_key(app, &mut listener, &mut held, true, ctrl('r'));
        };
        let stuck = |app: &App| -> Vec<u16> {
            app.stickiness_test
                .stuck_keys()
                .iter()
                .map(|(k, _)| k.0)
                .collect()
        };
        let ago = |ms| Instant::now() - Duration::from_millis(ms);
        // A jammed J, then Ctrl+R in the Sticky view to re-check it
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        app.view = AppView::Stickiness;
        app.process_event(&evdev(J, Press, ago(5000)));
        app.process_event(&evdev(CTRL, Press, ago(300)));
        reset(&mut app);
        assert_eq!(stuck(&app), vec![J]);

        // A jammed Ctrl: pressing R alone types Ctrl+R. Ctrl has been down
        // past the stuck-key threshold, so it is no part of the keystroke
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        app.view = AppView::Stickiness;
        app.process_event(&evdev(CTRL, Press, ago(5000)));
        reset(&mut app);
        assert_eq!(stuck(&app), vec![CTRL]);

        // A key held for rollover while Ctrl+R is pressed still counts
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        app.view = AppView::Rollover;
        app.process_event(&evdev(30, Press, ago(800)));
        app.process_event(&evdev(CTRL, Press, ago(300)));
        reset(&mut app);
        assert_eq!(app.rollover_test.peak_summary(), "1");
    }

    /// An app and listener fed through the terminal path (no evdev).
    struct TypedKeys {
        app: App,
        listener: KeyboardListener,
        events: mpsc::Receiver<KeyEvent>,
        held: HeldKeyFilter,
        /// Keys that went down
        pressed: Vec<u16>,
    }

    impl TypedKeys {
        fn new(source: InputSource, legends: &str) -> Self {
            let (tx, events) = mpsc::channel();
            let mut listener = KeyboardListener::new(tx);
            listener.set_release_reporting(source.has_release_events());
            let mut config = Config::default();
            config.keyboard.legends = legends.to_string();
            let mut app = App::new(config);
            app.set_input_source(source);
            Self {
                app,
                listener,
                events,
                held: HeldKeyFilter::default(),
                pressed: Vec::new(),
            }
        }

        fn feed(&mut self, key: CtKeyEvent) {
            handle_terminal_key(
                &mut self.app,
                &mut self.listener,
                &mut self.held,
                false,
                key,
            );
            while let Ok(event) = self.events.try_recv() {
                if event.event_type == keyboard_testkit::keyboard::KeyEventType::Press {
                    self.pressed.push(event.key.0);
                }
                self.app.process_event(&event);
            }
        }

        fn tap(&mut self, key: CtKeyEvent) {
            self.feed(key);
            if self.listener.release_reporting() {
                self.feed(CtKeyEvent {
                    kind: KeyEventKind::Release,
                    ..key
                });
            }
        }

        /// The rows of the Auto view, as one text
        fn auto_view(&mut self) -> String {
            self.app.view = AppView::AutoTest;
            let rows = self.app.current_results();
            let rows: Vec<String> = rows
                .iter()
                .map(|r| format!("{}: {}", r.label, r.value))
                .collect();
            rows.join("\n")
        }
    }

    // (Windows names keys in its own way: see keyboard::terminal)
    #[cfg(not(windows))]
    #[test]
    fn numpad_keys_are_numpad_keys_where_the_terminal_says_so() {
        let mut t = TypedKeys::new(InputSource::TerminalWithRelease, "us");
        t.tap(CtKeyEvent {
            state: crossterm::event::KeyEventState::KEYPAD,
            ..plain('5')
        });
        t.tap(plain('5'));
        assert_eq!(t.pressed, [76, 6]);
        // F13 and media keys only come from such terminals
        t.tap(press(CtKeyCode::F(13), KeyModifiers::NONE));
        assert_eq!(t.pressed[2..], [183]);
    }

    #[test]
    fn a_sweep_that_cannot_tell_the_numpad_does_not_ask_for_it() {
        let mut t = TypedKeys::new(InputSource::TerminalPressOnly, "us");
        t.app.start_auto_test();
        t.app
            .auto_test
            .tick_at(Instant::now() + keyboard_testkit::tests::IDLE_DURATION);
        let view = t.auto_view();
        assert!(!view.contains("arrows, numpad"), "{view}");
        assert!(view.contains("main block's digits and Enter"), "{view}");
    }

    #[test]
    fn backspace_that_sends_ctrl_h_is_backspace() {
        let mut t = TypedKeys::new(InputSource::TerminalPressOnly, "us");
        t.tap(ctrl('h'));
        assert_eq!(t.pressed, [14]);
    }

    #[test]
    fn typed_characters_are_traced_on_the_users_layout() {
        for source in [
            InputSource::TerminalPressOnly,
            InputSource::TerminalWithRelease,
        ] {
            let mut t = TypedKeys::new(source, "de");
            for c in "zy-ß<".chars() {
                t.tap(plain(c));
            }
            assert_eq!(t.pressed, [21, 44, 53, 12, 86], "{source:?}");
        }
    }

    #[test]
    fn ctrl_chords_work_on_a_cyrillic_layout() {
        for (key, expected) in [('с', AppState::Quitting), ('з', AppState::Paused)] {
            let mut t = TypedKeys::new(InputSource::TerminalWithRelease, "us");
            t.tap(ctrl(key));
            assert_eq!(t.app.state, expected, "{key}");
        }
        let mut t = TypedKeys::new(InputSource::TerminalWithRelease, "us");
        t.app.start_auto_test();
        t.tap(ctrl('с'));
        assert!(!t.app.auto_test_running());
    }

    #[test]
    fn letters_no_key_types_are_shown_with_the_reason() {
        let mut t = TypedKeys::new(InputSource::TerminalWithRelease, "us");
        t.app.start_auto_test();
        t.app
            .auto_test
            .tick_at(Instant::now() + keyboard_testkit::tests::IDLE_DURATION);
        for c in "фыва".chars() {
            t.tap(plain(c));
        }
        assert_eq!(t.app.total_events, 0);
        let view = t.auto_view();
        assert!(view.contains("ф ы в а"), "{view}");
        t.app.auto_test.skip_step();
        t.app.refresh_findings();
        let findings = &t.app.findings;
        assert!(!findings.iter().any(|f| f.is_issue()), "{findings:?}");
        assert!(
            findings.iter().any(|f| f.title.contains("ф ы в а")),
            "{findings:?}"
        );
    }

    #[test]
    fn a_full_reset_forgets_characters_that_could_not_be_traced() {
        let mut t = TypedKeys::new(InputSource::TerminalPressOnly, "de");
        t.tap(plain('@'));
        share_layout(&mut t.app, &mut t.listener);
        assert!(t.app.auto_test.untraced_row().is_some());
        t.tap(legacy_shift('R'));
        share_layout(&mut t.app, &mut t.listener);
        assert!(t.app.auto_test.untraced_row().is_none());
    }

    #[test]
    fn caps_lock_left_on_by_the_sweep_does_not_change_what_keys_do() {
        // A legacy terminal sends capitals, as it does for Shift
        let mut t = TypedKeys::new(InputSource::TerminalPressOnly, "us");
        t.tap(legacy_shift('Q'));
        assert_eq!(t.app.state, AppState::Quitting);

        // `R` alone is Shift+R, but not after a row of capitals: resetting
        // every test takes a Shift+R that is known to be one
        let command = |t: &TypedKeys, view: AppView, key: CtKeyEvent| {
            let mut app = App::new(t.app.config.clone());
            app.set_terminal_keys(t.app.auto_test.terminal_keys());
            app.view = view;
            command_for_event(&key, &app, &mut HeldKeyFilter::default(), Instant::now())
        };
        let mut t = TypedKeys::new(InputSource::TerminalPressOnly, "us");
        t.app.view = AppView::Rollover;
        let (dashboard, oem) = (AppView::Dashboard, AppView::OemKeys);
        assert_eq!(command(&t, dashboard, legacy_shift('R')), Command::ResetAll);
        assert_eq!(command(&t, oem, legacy_shift('C')), Command::None);
        for c in "ASDF".chars() {
            t.tap(legacy_shift(c));
        }
        share_layout(&mut t.app, &mut t.listener);
        assert_eq!(
            command(&t, dashboard, legacy_shift('R')),
            Command::ResetCurrent
        );
        assert_eq!(command(&t, dashboard, plain('r')), Command::ResetCurrent);
        assert_eq!(
            command(&t, dashboard, legacy_shift('A')),
            Command::StartAutoTest
        );
        assert_eq!(command(&t, dashboard, plain('a')), Command::StartAutoTest);
        assert_eq!(
            command(&t, oem, legacy_shift('C')),
            Command::ClearOemMappings
        );
        // Switched off again
        t.tap(plain('g'));
        share_layout(&mut t.app, &mut t.listener);
        assert_eq!(command(&t, dashboard, legacy_shift('R')), Command::ResetAll);
    }

    // (The kitty protocol: Windows types the digit itself)
    #[cfg(not(windows))]
    #[test]
    fn digits_typed_with_shift_on_azerty_switch_views() {
        let mut t = TypedKeys::new(InputSource::TerminalWithRelease, "fr");
        for (c, view) in [('é', 1), ('"', 2), ('à', 9)] {
            t.tap(kitty_shift(c));
            assert_eq!(t.app.view.index(), view, "Shift+{c}");
            t.app.view = AppView::Dashboard;
        }
    }

    #[cfg(unix)]
    #[test]
    fn focus_changes_are_reported_while_keys_are_held() {
        let mut out = Vec::new();
        push_keyboard_flags(&mut out).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("\x1b[?1004h"));
        let mut out = Vec::new();
        leave_tui(&mut out, true).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("\x1b[?1004l"));
    }

    /// What is printed when the session ends now.
    fn exit_text(app: &mut App) -> String {
        app.refresh_findings();
        SessionOutcome {
            report: app.generate_report(),
            elapsed: "01:34".to_string(),
            config_notes: app.config_notes().to_vec(),
            saved_reports: app.saved_reports().to_vec(),
        }
        .summary()
    }

    #[test]
    fn the_exit_summary_says_what_no_issues_covers() {
        // Opened and closed again
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        let text = exit_text(&mut app);
        assert!(text.contains("Nothing was tested"), "{text}");
        assert!(!text.contains("No issues"), "{text}");
        assert!(!text.contains("report was saved"), "{text}");

        // A few keys typed: the others are not passed along with them
        let now = Instant::now();
        app.process_event(&KeyEvent::new(
            KeyCode(30),
            keyboard_testkit::keyboard::KeyEventType::Press,
            now,
            0,
        ));
        let text = exit_text(&mut app);
        assert!(
            text.contains("No issues found in the 1 key pressed, but the auto test was not run"),
            "{text}"
        );
        assert!(text.contains("Numpad: not tested"), "{text}");
        assert!(text.contains("No report was saved"), "{text}");

        // Steps skipped, and a run stopped half-way
        app.start_auto_test();
        app.skip_auto_step();
        app.skip_auto_step();
        app.abort_auto_test();
        let text = exit_text(&mut app);
        for expected in [
            "before the auto test was stopped",
            "Key sweep skipped",
            "Rapid tap not reached",
        ] {
            assert!(text.contains(expected), "no '{expected}' in:\n{text}");
        }
    }

    #[test]
    fn the_exit_summary_gives_the_advice_and_the_way_to_the_report() {
        let mut app = App::default();
        app.set_input_source(InputSource::TerminalPressOnly);
        app.keyboard_disconnected("USB Keyboard");
        let name = format!("keyboard-testkit-exit-{}.json", std::process::id());
        let path = std::env::temp_dir().join(name);
        app.export_report(&path.to_string_lossy()).unwrap();
        for file in [path.with_extension("txt"), path.clone()] {
            std::fs::remove_file(file).unwrap();
        }
        let text = exit_text(&mut app);
        assert!(text.contains("[warning] Connection:"), "{text}");
        assert!(
            text.contains("What to do: If you did not unplug it"),
            "{text}"
        );
        // Checks the input has no way of making are missing for a reason
        assert!(text.contains("[info] Limited capture:"), "{text}");
        assert!(text.contains("Keyboard: not identified"), "{text}");
        let saved = path.with_extension("txt").display().to_string();
        assert!(text.contains(&format!("Report saved: {saved}")), "{text}");
    }

    #[test]
    fn frame_interval_follows_refresh_rate_and_survives_bad_values() {
        assert_eq!(frame_interval(60), Duration::from_micros(16_666));
        assert_eq!(frame_interval(120), Duration::from_micros(8_333));
        // refresh_rate_hz = 0 in a hand-edited config used to divide by zero
        assert_eq!(frame_interval(0), Duration::from_secs(1));
        assert_eq!(frame_interval(u32::MAX), Duration::from_millis(1));
    }

    #[test]
    fn pasted_text_is_told_from_keystrokes() {
        // Asked for on every terminal, and undone however the program ends
        let mut out = Vec::new();
        enter_tui(&mut out).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("\x1b[?2004h"));
        for enhanced in [false, true] {
            let mut out = Vec::new();
            leave_tui(&mut out, enhanced).unwrap();
            assert!(String::from_utf8(out).unwrap().contains("\x1b[?2004l"));
        }
    }

    #[test]
    fn a_layout_there_is_no_table_for_cannot_be_chosen() {
        let mut config = Config::default().keyboard;
        let args = |id: &str| ["--legends", id].map(String::from).to_vec();
        for (id, legend) in [("bg:phonetic", "bg:phonetic"), ("de:nodeadkeys", "de")] {
            keyboard_args(&mut config, &args(id)).unwrap();
            assert_eq!(config.legends, legend);
        }
        let error = keyboard_args(&mut config, &args("fr:ergol")).unwrap_err();
        assert!(error.contains("'fr:ergol' is not one of"), "{error}");
        assert!(error.contains("fr:bepo"), "{error}");
    }

    #[test]
    fn a_layout_typed_on_over_ssh_is_shared_as_a_guess() {
        let mut t = TypedKeys::new(InputSource::TerminalPressOnly, "");
        t.app.input_path.remote = true;
        share_layout(&mut t.app, &mut t.listener);
        assert!(t.listener.terminal_keys().trust().guessed);
        let mut t = TypedKeys::new(InputSource::TerminalPressOnly, "de");
        t.app.input_path.remote = true;
        share_layout(&mut t.app, &mut t.listener);
        assert!(!t.listener.terminal_keys().trust().guessed);
        Legend::us().activate();
    }

    /// The options of a command line, checked, without the program's name.
    fn options(line: &str) -> std::result::Result<Vec<String>, String> {
        check_args(line.split_whitespace().map(String::from))
    }

    #[test]
    fn options_may_be_joined_to_their_values() {
        let args = options("--size=tkl --layout=iso --legends=de --auto").unwrap();
        assert_eq!(
            args,
            options("--size tkl --layout iso --legends de --auto").unwrap()
        );
        let mut config = KeyboardConfig::default();
        keyboard_args(&mut config, &args).unwrap();
        assert_eq!(config.size, FormFactor::Tkl);
        assert_eq!(config.layout, LayoutChoice::Iso);
        assert_eq!(config.legends, "de");
        assert!(matches!(
            parse_args(&args),
            CliMode::Tui { auto_start: true }
        ));
        // Only the first '=' separates: paths may contain more
        let args = options("--config=/tmp/a=b/c.toml").unwrap();
        assert_eq!(config_arg(&args), Some("/tmp/a=b/c.toml".into()));
        let args = options("--config /tmp/a=b/c.toml").unwrap();
        assert_eq!(config_arg(&args), Some("/tmp/a=b/c.toml".into()));
        #[cfg(target_os = "linux")]
        {
            let args = options("--device=/dev/input/event9").unwrap();
            assert_eq!(device_arg(&args), Ok(Some("/dev/input/event9".into())));
        }
        let args = options("--mapper --preset=asus-g14 --device=/dev/input/event5").unwrap();
        let CliMode::Mapper { preset, device } = parse_args(&args) else {
            panic!("not the mapper");
        };
        assert_eq!(preset.as_deref(), Some("asus-g14"));
        assert_eq!(device, Some("/dev/input/event5".into()));
    }

    #[test]
    fn options_that_would_be_ignored_are_refused() {
        for (line, named) in [
            ("--lengends de", "--lengends"),
            ("--lengends=de", "--lengends"),
            ("--auto -v", "-v"),
            ("--mapper --presets asus-g14", "--presets"),
            // A value nobody asked for, and one left out
            ("--size tkl iso", "iso"),
            ("/dev/input/event7", "/dev/input/event7"),
            ("--auto=yes", "--auto"),
            ("--config", "--config"),
            ("--config=", "--config"),
            ("--device --auto", "--device"),
            ("--mapper --preset", "--preset"),
            ("--preset=--mapper", "--preset"),
            // The keyboard would be tested without the mapping
            ("--preset asus-g14", "--mapper"),
        ] {
            let message = options(line).expect_err(line);
            assert!(message.contains(named), "{line}: {message}");
        }
        assert!(options("--lengends de").unwrap_err().contains("--help"));
        assert_eq!(options(""), Ok(Vec::new()));
    }

    #[test]
    fn every_option_the_help_lists_is_accepted() {
        let source = include_str!("main.rs");
        // (A checkout on Windows may have other line ends)
        let help = source.lines().skip_while(|l| *l != "fn print_help() {");
        let help: String = help.take_while(|l| *l != "}").collect();
        let mut found = 0;
        for word in help.split(|c: char| c.is_whitespace() || "\",()/".contains(c)) {
            let is_option = word.strip_prefix('-').is_some_and(|w| {
                w.trim_start_matches('-')
                    .starts_with(|c: char| c.is_ascii_alphabetic())
            });
            if !is_option {
                continue;
            }
            found += 1;
            let alone = options(word);
            let with_value = options(&format!("{word} x"));
            let for_mapper = options(&format!("--mapper {word} x"));
            let accepted = alone.is_ok() || with_value.is_ok() || for_mapper.is_ok();
            assert!(accepted, "{word}: {alone:?}");
        }
        assert!(found > 20, "{found}");
        assert!(options("--auto-test").is_ok());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_installed_service_runs_with_these_options() {
        let config = std::path::Path::new("/home/a b/.config/x=y/config.toml");
        for (preset, config) in [
            (Some("asus-g14"), Some(config)),
            (None, Some(config)),
            (None, None),
        ] {
            let unit = mapper::generate_systemd_service(preset, config);
            let line = unit.lines().find_map(|l| l.strip_prefix("ExecStart="));
            // The path is the only part in quotes
            let args: Vec<String> = line
                .unwrap()
                .split('"')
                .enumerate()
                .flat_map(|(i, part)| match i % 2 {
                    0 => part.split_whitespace().map(String::from).collect(),
                    _ => vec![part.to_string()],
                })
                .collect();
            let args = check_args(args.into_iter().skip(1)).unwrap();
            assert_eq!(config_arg(&args).as_deref(), config);
            match parse_args(&args) {
                CliMode::Mapper { preset: p, device } => {
                    assert_eq!(p.as_deref(), preset);
                    assert_eq!(device, None);
                }
                _ => panic!("not the mapper: {args:?}"),
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_chosen_keyboard_that_is_gone_is_not_promised_from_any_port() {
        let status = |only: bool| {
            let mut app = App::default();
            app.set_input_source(InputSource::Evdev);
            report_device_changes(&mut app, Vec::new(), 0, only);
            app.get_status().unwrap().to_string()
        };
        assert!(status(false).contains("picked up automatically"));
        let chosen = status(true);
        assert!(!chosen.contains("automatically"), "{chosen}");
        for part in ["--device", "same port", "--list-devices"] {
            assert!(chosen.contains(part), "no '{part}' in {chosen}");
        }
        // Nothing of the kind while it is connected
        let mut app = App::default();
        report_device_changes(&mut app, Vec::new(), 1, true);
        assert_eq!(app.get_status(), None);
    }

    #[test]
    fn a_missing_value_is_answered_with_the_ones_there_are() {
        for (line, known) in [
            ("--size", "tkl, 75"),
            ("--layout=", "abnt2"),
            // More than --help has room for
            ("--legends", "us:colemak"),
            ("--legends --auto", "us:colemak"),
            ("--preset", "--list-presets"),
            ("--device", "--list-devices"),
        ] {
            let message = options(line).expect_err(line);
            assert!(message.contains(known), "{line}: {message}");
        }
    }

    #[test]
    fn options_that_contradict_each_other_are_refused() {
        // Only the first one was read, without a word
        for line in [
            "--device /dev/input/event3 --device /dev/input/event5",
            "--size tkl --size=60",
        ] {
            let message = options(line).expect_err(line);
            assert!(message.contains("only be given once"), "{message}");
        }
        assert!(options("--auto --auto --size tkl --layout iso").is_ok());
        // The service file has no place for it
        let message = options("--mapper-install --device=/dev/input/event5").unwrap_err();
        assert!(message.contains("--device"), "{message}");
        assert!(options("--mapper-install --preset asus-g14 --config a").is_ok());
        assert!(options("--mapper --device /dev/input/event5").is_ok());
    }

    #[test]
    fn asking_for_help_does_nothing_else() {
        for line in ["--mapper-install --help", "--mapper -h", "--help --auto"] {
            let args = options(line).unwrap();
            assert!(matches!(parse_args(&args), CliMode::Help), "{line}");
        }
        let args = options("--mapper-uninstall --version").unwrap();
        assert!(matches!(parse_args(&args), CliMode::Version));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_chosen_keyboard_is_the_one_under_test_before_it_is_typed_on() {
        let run = |left: usize, chosen: bool| {
            let mut app = App::default();
            app.set_input_source(InputSource::Evdev);
            app.start_auto_test();
            // The keyboard and its media keys
            let gone = |name: &str| EvdevDeviceChange::Disconnected {
                path: "/dev/input/event3".into(),
                name: name.to_string(),
                typed: false,
            };
            let changes = vec![gone("Keychron V3"), gone("Keychron V3")];
            report_device_changes(&mut app, changes, left, chosen);
            app
        };
        // The sweep would wait for it, and then report that no key registered
        let app = run(0, true);
        assert!(!app.auto_test_running());
        assert_eq!(app.keyboard_disconnects(), 1);
        let status = app.get_status().unwrap();
        assert!(status.starts_with("Keyboard disconnected"), "{status}");
        // One of its nodes, or a device that nobody chose
        for (left, chosen, which) in [
            (1, true, "(not the keyboard you type on)"),
            (1, false, "(not the keyboard you type on)"),
            // It may well have been the one to be typed on
            (0, false, "(no keyboard left)"),
        ] {
            let app = run(left, chosen);
            assert!(app.auto_test_running(), "{left} {chosen}");
            assert_eq!(app.keyboard_disconnects(), 0);
            let status = app.get_status().unwrap();
            assert!(status.ends_with(which), "{status}");
        }
    }
}
