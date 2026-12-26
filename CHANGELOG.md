# Changelog

All notable changes to Keyboard TestKit will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Every keyboard size: the key sweep, the coverage and the drawing cover the function row, navigation keys, arrows and numpad. A section counts once a third of it was pressed, so 60% boards, TKLs, laptops and numpads all pass or fail on the keys they have. Sizes `40` and `pad` are for 40% keyboards and for macro pads, one-handed keypads and halves of split keyboards; tested as `auto` or `60`, those get one warning that names the size to choose. `--size`, Settings > Keyboard Size and `keyboard.size` set the size, and then a section that does nothing at all is a finding
- Every physical layout: ANSI, ISO, JIS (Apple's too), ABNT2 and KS, taken from the system and corrected by the keys pressed, or set with `--layout`
- Keys are named and drawn as they are printed on the keyboard, for about 50 national layouts and some 30 variants (`--legends`, Settings > Key Labels)
- Terminal input is traced on that layout, too, instead of assuming a US keyboard. Characters on no key of it are listed as "Not traced". F13-F24 and media keys are read with the kitty protocol
- The keyboard under test is named, with its connection and IDs, on the Dashboard, in the Auto view, in reports and on exit. Keys from two keyboards in one run give a warning, and what is typed on another one after the sweep changes nothing
- `--device <path>` tests one keyboard and ignores the others, `--list-devices` says which keyboard is which
- A keyboard plugged in after the start is read once it is typed on. Over SSH, a remote desktop or an on-screen keyboard the app notices that no device sends the keys and reads the terminal instead
- Hotkeys that laptops send through separate devices (WMI, brightness, media) are read. Names for G1-G18, Prog1-Prog4 and about 55 more keys. Keys that send a whole shortcut, such as the Copilot key, are named and do not vouch for the keys of the shortcut
- New findings: slow release, a contact that drops out while a key is held, lost connection during the sweep, input path, keys that were not checked and why
- Reports are saved as text next to the JSON, and hold the keyboard, the auto-test steps, the key coverage and structured findings
- Scrolling in every view (mouse wheel, `Ctrl+U`/`Ctrl+D`, `PgUp`/`PgDn`), a colour legend above the keyboard drawing
- Automatic diagnostic ("Auto" view, `A` key, `--auto` flag): a guided idle / key-sweep / hold / rollover / rapid-tap sequence that produces ranked findings (phantom input, dead keys, stuck keys, switch bounce and chatter, limited rollover, ghosting, polling rate, unknown scancodes). Findings are shown live on the Dashboard, included in exported reports under `diagnostics`, and printed on exit
- Polling-rate estimate inferred from event timestamp quantization when evdev timestamps are available
- Key-release reporting through the kitty keyboard protocol on supporting terminals; on other terminals releases are synthesized after a short timeout so keys no longer look permanently pressed
- Shifted symbols (`!@#$%^&*()_+{}|:"<>?~`) and kitty-reported modifier keys are mapped to their physical keys instead of being dropped
- `--version` flag. `--option=value` works like `--option value`
- OEM key detection and remapping support
- Keyboard shortcuts for OEM/FN (9) and Auto (0) views; Help remains on `?`
- evdev-based keyboard listener for improved Linux support

### Changed
- An unknown option, a stray word, a missing value, an option given twice, `--preset` without the mapper, or `--mapper-install` with `--device` ends the program with a message and exit code 2 instead of being ignored. `--help` and `--version` come before everything else, so `--mapper-install --help` installs nothing
- The JSON report has a new layout (`schema_version` 2): RFC 3339 time, explanation rows left out, `tests.diagnostics` with titles only, and file names with date and time instead of Unix seconds
- The polling rate shown is the report interval really found (1000 to 20 Hz). Bluetooth, built-in, PS/2 and virtual keyboards say that they have none
- The rollover step asks for Q, W, E, A, S and D, keeps open for a second attempt, and passes only on six keys that can block each other. Seven or more keys are NKRO
- Views show their results first and the explanations last. The Dashboard starts with the issues found and is green only after a complete run
- The exit summary says what was tested, skipped or not reached
- OEM/FN view: names first, and the FN modes say what they do. Code 480 (Fn+D) is no longer taken for the FN key
- In the test views (Polling ... OEM/FN) every key is test input except `Tab`/`Shift+Tab`, `Esc` and `Ctrl` chords, so mashing keys in the NKRO view no longer quits, resets or writes a report. Pause, reset and export are `Ctrl+P`, `Ctrl+R` and `Ctrl+E` there; single-key commands still work on the Dashboard, Auto and Help screens, `a` (auto test) and `s` (settings) now without Shift as well. In the Shortcuts view `Ctrl` combos are test input too (`Ctrl+C` still quits)
- The Timing view shows the gaps between keystrokes as information only: they measure the typist, not the keyboard, and previously rated every keyboard "Poor"
- Views, findings and reports say "n/a (terminal input)" for what terminal input cannot measure (polling rate, bounce, stuck keys, rollover peak) instead of a green "None" or ">= 1000 Hz"; `max_rollover` is `null` in exported JSON in that mode. Ghosting is reported as not measured instead of "None detected", and the virtual-keyboard check reports Inconclusive instead of verdicts it could never reach
- Bounce/chatter is a same-key re-press less than 20 ms after its release or 40 ms after its previous press, judged only from evdev kernel timestamps. The old 5 ms window could never fire on a 125 Hz keyboard; saved values are clamped to 20-40 ms. One bounce on a key is a warning (a delayed wireless report looks the same); two or more on the same key are critical
- The NKRO rating counts keys other than modifiers ("6 keys + 4 modifier(s)"), so a 6KRO keyboard is no longer rated NKRO; the Bounce view's "Repeat Rate" is renamed "Press Rate", which is what it measures
- Warning-only results are shown in yellow on the Dashboard and Auto view instead of as a red error
- Out-of-range values in `config.toml` are clamped on load (with a warning) instead of the whole file being discarded, and old files with the former 50 ms stuck-key default get the current default
- Updated dependencies to latest major versions: ratatui 0.29 → 0.30, crossterm 0.28 → 0.29, toml 0.8 → 1.1, enigo 0.2 → 0.6
- Refreshed Cargo.lock so all transitive dependencies are current
- Declared minimum supported Rust version (1.88) in Cargo.toml and README
- Renamed "Latency" view to "Timing": it measures the time between key events, not end-to-end input latency

### Fixed
- Healthy keyboards accused: volume knobs, macro, security and layer-tap keys reported as switch bounce; rapid trigger reported as a faulty switch; a link lost in mid-sweep or a remapped key reported as dead keys, also when the keyboard came back later; the last keys before a disconnect reported as dead; a key that registered after the sweep still reported as dead; Caps Lock on macOS and keys held while the window lost the focus shown as stuck
- Faulty keyboards passed: chatter 20-60 ms after a release; contacts that drop out in the hold step; rollover passed with modifiers or with one row of keys; missing keys passed by leaving the sweep with `Ctrl+N`; dead keys outside the main block; Left Shift and Win passed by a Copilot key; "no issues" and "none detected" in green before anything was tested
- Through a terminal, healthy keys called dead or the wrong key named: on layout variants, over SSH, after switching the layout in the sweep, with Caps Lock on. Pasted text is not taken for keystrokes. An unknown `keyboard.legends` is reported
- Reports named the owner of a keyboard whose Bluetooth name contains it ("Kim's Magic Keyboard")
- Numpad keys counted as main block keys. A second rollover attempt counted as rapid taps. 500 Hz claimed for slower keyboards
- Input and commands on Cyrillic, Greek and other non-Latin layouts were lost, `Ctrl+C` and `Ctrl+N` included. Caps Lock left on by the sweep changed or disabled commands
- Results, tabs, help and status messages cut off or overlapping in an 80-column terminal, and lists of faulty keys cut after 5, 6 or 8 keys
- Average key rate, average hold time and the first gap of a session; "Keys Tested" counted presses
- Advice to use `sudo` where it cannot help (SSH, macOS, Windows). Reports saved under `sudo` belonged to root
- evdev on 32-bit systems, and mouse buttons counted as keys
- Switch chatter is judged from contact durations instead of timing alone: a fast same-key re-press counts as a bounce only when a contact or gap is shorter than a finger can make (under 20 ms), when the contact drops out under a held key, or on a built-in keyboard that cannot be on a radio. A double letter whose release arrived late over Bluetooth or a 2.4 GHz receiver is no longer called chatter. Wireless keyboards are recognised (Bluetooth bus, receivers by name and sysfs nesting, not tri-mode keyboards on their cable); bounces that came over a radio are worded as a possible radio delay and are never a fault on their own. The Bounce view and exported rows follow the same rule as the finding, so one bounce is a warning everywhere
- Windows console: holding a shifted or AltGr symbol past the autorepeat delay and letting go of Shift first left the key looking held (also at slow repeat rates)
- `Ctrl+R` in the NKRO view counted its own keys as rollover input (on layouts with R in its US position)
- After an auto test ended or was aborted, plain keys turned back into single-key commands after a 2 s pause (so `r` could wipe the result); they now stay test input until you stop typing for 2 s and press Enter
- Press-only terminals: press counts and rates on the Dashboard and in the Bounce, Polling and Rollover views are marked approximate, like the rapid-tap count
- Auto test false alarms on healthy keyboards:
  - Holding a key for 2 s or more and releasing it (the Rollover step asks for exactly that) was a permanent Critical "Stuck key". Only a key that is still down is stuck now; long holds are informational
  - The evdev copy of the keystroke that starts the test (or of `Ctrl+N`), and the autorepeat of a held start key on terminals, were recorded as phantom input
  - The key sweep expected keys the input source cannot report (Shift/Ctrl/Alt/Win in the Windows console, modifiers in legacy terminals), so it could never pass and ended with "Dead keys". It now expects only reportable keys; keys a keyboard may lack (ISO, JIS, Right Ctrl, a locked Windows key) are warnings; only an evdev timeout is critical; a sweep still making progress is not cut off; a key jammed before the start is reported as stuck rather than dead
  - US keyboards on systems configured as `pc105` were treated as ISO and expected to press a key they do not have
  - The Rollover step accepted the first attempt with two keys; it now waits for a real attempt (6+ keys) and words a low peak as a condition
  - "Limited capture" was a warning, so terminal runs could never report no issues
- Auto test missed real faults: the chatter check could never fire (15 ms press-to-press on keyboards that report every 8 ms). Chatter is now judged once, by the bounce check, which also ignores laptop keys whose driver releases them automatically; the rapid-tap rate uses the measured time
- More auto test false alarms: the `Ctrl+C` that aborts a run, pressing `A` twice to start, and keys still being typed when a run ends (which also ran as commands, so `r` could wipe the finished run) are no longer faults; a timed-out Hold step on evdev is informational; a key already down when the keyboard is opened is seen, so a jammed key is reported as stuck, not dead
- evdev keyboards that are unplugged, replugged or reconnect over Bluetooth are picked up again (rescanned every second) instead of silently going dead; disconnects are reported as a Connection finding on the Dashboard, in reports and on exit. `SYN_DROPPED` re-reads the key state, so a release lost in a buffer overflow no longer leaves a key looking stuck
- Press-only terminals: fast same-key presses (double letters, chatter) were swallowed as repeats, holds were cut short before the autorepeat delay, and a held key could turn into a burst of presses
- Shift commands (`A`, `S`, `R`, `?`) did nothing in kitty-protocol terminals
- Kitty-protocol terminals (kitty, Ghostty, Alacritty, foot, WezTerm with its option on) never delivered key releases to the app, because the protocol was enabled before entering the alternate screen, so every key looked stuck; on exit the shell was left in kitty mode until `reset`. The cursor is also restored after a panic
- Windows console: releasing a shifted or AltGr symbol after its modifier (e.g. `"` on a German layout) mapped the release to another key, leaving the pressed key down for good
- Holding a command key in terminals that autorepeat it fired it repeatedly (holding `Ctrl+N` skipped several steps, holding `Ctrl+C` aborted and then quit)
- Reset All and `Ctrl+R` forgot keys that were still physically down, so a jammed key then showed "None detected"
- Removing an unrelated device that exposes keys (e.g. a security key) was reported as a keyboard disconnect and stopped the auto test; only devices that were typed on count now
- The polling-rate estimate claimed 500/250 Hz for Bluetooth LE keyboards whose connection interval is a multiple of 2 ms, and could not use the one-finger rapid tap it asks for; it now uses the gaps between all key events and rejects coarser periods
- The Shortcuts view showed a green "0 conflicts" on terminal input, which cannot report modifier combos
- Keys released while paused stayed down after resuming and were later flagged as stuck
- The Bounce Window, Polling Duration and Refresh Rate settings never reached the running tests or the main loop, and `refresh_rate_hz = 0` crashed at startup
- A `config.toml` that could not be parsed was silently replaced by defaults and then overwritten (with the user's key mappings) by Settings > Save; the problem is now shown and the file is kept as `config.toml.bak`. The FN key mode chosen in Settings or with `f` is saved
- Under `sudo` (the documented way to get evdev) the app read and saved root's config instead of the user's; it now uses the invoking user's config, and `--config <path>` selects a file explicitly, and says so if there is none
- The OEM key mapper ignored `oem_keys.enabled = false`, grabbed an arbitrary keyboard node, and as a systemd service restarted every 3 s forever when nothing was mapped. A relative `--config` path is stored in the service as a full one
- Status messages are shown in the status line instead of being written over the TUI
- Ctrl+Alt+Del, Ctrl+Shift+Esc and PrtSc in the known-shortcut table could never match; normal chords and switch chatter were called virtual input; laptop keys whose driver auto-releases them were counted as bounce
- CI: the workflow referenced a non-existent action (`dtolnay/rust-action`), so every job failed at setup since it was added; new clippy lints are fixed
- evdev events are now timestamped with the kernel's event time instead of the UI poll time. Previously every event in a poll batch shared one timestamp, which quantized all timing to the refresh rate and made a quick tap look like switch bounce
- Terminal key events are dispatched by kind: releases and repeats are no longer treated as new presses (on Windows every key was counted twice and controls such as Tab fired on release too), and controls only fire on the initial press
- All queued terminal events are drained each frame instead of one per frame, so bursts of keys are not spread across several redraws
- Stuck-key detection runs every frame rather than only when another key event arrives
- Default stuck-key threshold raised from 50 ms to 2 s; the old value flagged ordinary key presses as stuck
- Pressing one or two keys no longer shows the rollover result in red, and polling-view rows that reflected typing rhythm rather than the keyboard are no longer coloured as errors
- Ctrl+C now quits (raw mode previously swallowed it)
- Resolved new clippy lints (`println_empty_string`) and formatting drift so `cargo clippy -D warnings` and `cargo fmt --check` pass on current stable Rust
- Documentation now accurately describes the timing test as measuring inter-event intervals
- README export section updated to reflect all 8 tests included in JSON reports
- README keyboard controls table now documents OEM/FN view keys (a, f, c)
- SPEC.md now notes unimplemented features (shortcut listing, layout auto-detection, settings panel, shortcut overlay)
- SPEC.md dependencies list corrected to remove unused capabilities (USB enumeration, window overlay)
- Source code doc comments fixed: `LatencyTest` renamed to `EventTimingTest` with accurate description
- `lib.rs` and `claude.md` updated to reflect multi-format report export (JSON, CSV, Markdown, Text)
- EVALUATION.md updated to reflect resolved issues (report export, FnKeyMode duplication, timing labeling)
- View count updated to reflect all 10 views including OEM/FN

## [0.1.0] - 2026-01-23

### Added
- Initial release of Keyboard TestKit
- Terminal-based user interface with ratatui
- Dashboard view with session statistics
- Polling rate measurement (125-8000Hz support)
- Key bounce detection and hold duration analysis
- Stickiness (stuck key) detection
- N-Key Rollover (NKRO) testing
- Per-key inter-event timing measurement
- System shortcut conflict detection
- Virtual keyboard comparison testing
- Real-time keyboard visualization
- JSON report export functionality (polling, bounce, stickiness, rollover, and timing tests)
- Cross-platform support (Linux, Windows, macOS)
- Makefile with build targets for all platforms
- GitHub Actions CI/CD pipeline

### Technical
- Single portable executable (~700-800 KB)
- No runtime dependencies (statically linked)
- Optimized release profile with LTO
- Modular codebase architecture

[Unreleased]: https://github.com/kase1111-hash/Keyboard-TestKit/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/kase1111-hash/Keyboard-TestKit/releases/tag/v0.1.0
