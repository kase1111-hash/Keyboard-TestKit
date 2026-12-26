# Keyboard TestKit - Specification Sheet

## Overview

Keyboard TestKit is a comprehensive keyboard testing and diagnostic utility designed to evaluate keyboard hardware performance, detect software conflicts, and provide real-time feedback on keyboard behavior.

---

## Core Features

### 1. Key Polling Rate Test

**Purpose:** Measure how frequently the keyboard reports key states to the computer.

| Specification | Details |
|---------------|---------|
| Measurement Unit | Hertz (Hz) |
| Display Format | Estimated report rate, plus key-rate statistics |
| Target Range | Any report interval of 1 to 50 ms (1000, 500, 250, 200, 125, 100, 62.5 Hz ...). Faster rates cannot be told apart, and no rate is claimed for them |
| Accuracy | The interval itself; needs evdev kernel timestamps (terminal input shows "n/a") |
| Test Duration | User-configurable (default: 10 seconds), and at least 24 gaps between key events |

**Implementation Requirements:**
- Timestamp each key event with the kernel's time (evdev)
- Infer the report interval from the quantization of the gaps between key
  events (presses and releases): the longest interval of 1-50 ms (whole
  milliseconds, and multiples of 1.25 ms from 7.5) that explains at least
  three quarters of the gaps, more when there are few
- Word the result by the connection: Bluetooth, built-in, PS/2 and virtual
  keyboards have no polling rate, so the view says "n/a" and why, with the
  interval at which events arrive
- Key rates, gap spread and the Timing view are typing rhythm, shown for
  information, never as a keyboard rating

> **Current status:** jitter detection and comparison against manufacturer
> specs are not implemented.

---

### 2. Key Stickiness Detection

**Purpose:** Identify keys that remain registered after physical release (stuck keys).

| Specification | Details |
|---------------|---------|
| Detection Method | Monitor key-up event timing |
| Threshold | Configurable (default: 2000ms held without release) |
| Alert Type | Visual highlight |
| Logging | Record all sticky key incidents with timestamps |

**Implementation Requirements:**
- Track press duration for each key
- Compare against expected release timing
- Detect keys that fail to send key-up events
- Identify intermittent sticking patterns
- Generate report of problematic keys

> **Current status:** keys that are down past the threshold are listed as
> stuck, and keys that came up again later as long holds, which are no fault
> by themselves. A key that is slow to come up on every tap is found by the
> automatic diagnostic. Incidents are not logged with their time.

---

### 3. Hold Down & Release Test

**Purpose:** Verify proper key registration during sustained holds and clean release behavior.

| Specification | Details |
|---------------|---------|
| Hold Times | Per-key hold durations (needs real key releases) |
| Release Accuracy | Verify single key-up event on release |
| Bounce Detection | Same key re-pressed less than 20-40 ms (configurable) after its release, or less than 40 ms after its press, with the hold before it or the re-press's own hold under 20 ms (judged when the re-press ends), the hold before it 500 ms or more, or the keyboard on a bus with no radio (i8042, I2C, SPI, platform); also a contact under 10 ms up to 60 ms after the release. Counts only next to a contact of 30 ms or more; evdev kernel timestamps only |
| Press Rate | Presses per second of any keys (typing pace) |

**Implementation Requirements:**
- Display real-time hold duration counter
- Detect key bounce from kernel timestamps; keys whose releases come from
  the driver (laptop hotkeys with a force-release quirk) are not judged
- A fast re-press between two finger-length holds is not a bounce: a
  wireless link can deliver a late release together with the next press.
  After a hold of 500 ms or more, or on a keyboard whose bus carries no
  radio (a laptop's own keyboard, a PS/2 one), it is the contact dropping
  out and is a bounce
- Runs of very short taps with no finger's contact among them (volume knobs,
  macro keys, security keys) are listed as not judged
- A held key that lets go for a moment on a USB keyboard stays a warning:
  rapid trigger (magnetic switches) does that by design. On a bus with no
  radio it is a fault
- A single bounce is a warning; a key that bounces again is a fault, except
  on a wireless keyboard (Bluetooth bus type from `EVIOCGID`, a receiver
  name, or a HID device paired behind a receiver), where a radio stall that
  delivers a whole keystroke at once looks the same: it stays a warning that
  says so. On USB "Wireless" alone in the name does not make a Logitech or
  Corsair keyboard wireless (they keep it on their cable and name their
  receivers), while for other makers it does (some receivers carry no other
  hint), and the warning does not send a keyboard already on its cable to
  the cable

> **Current status:** autorepeat rate and delay are not measured (evdev and
> the terminal listener drop autorepeat events), and there is no waveform
> view.

---

### 4. Virtual Keyboard Signal Testing

**Purpose:** Differentiate between hardware and software keyboard issues by sending synthetic key events.

| Specification | Details |
|---------------|---------|
| Input Methods | Windows SendInput API / Linux uinput / evdev |
| Event Types | Key down, key up, key press (combined) |
| Target Selection | Specific application or system-wide |
| Comparison Mode | Side-by-side physical vs virtual results |

**Implementation Requirements:**
- Send virtual keypress events programmatically
- Monitor if virtual keys are received by target application
- Compare physical keyboard behavior to virtual keyboard
- Identify when physical keys fail but virtual keys work (hardware issue)
- Identify when both fail (software/driver issue)

**Diagnostic Logic:**
```
Physical Works + Virtual Works = Keyboard OK
Physical Fails + Virtual Works = Hardware Issue
Physical Fails + Virtual Fails = Software/Driver Issue
Physical Works + Virtual Fails = API/Permission Issue
```

> **Current status:** needs a build with `virtual-send`. The keys are sent to
> the app itself, and the user's own press of `v` is the physical key, so the
> results are "Input path OK", "API/Permission Issue" and, when that press
> did not arrive, "Inconclusive". A verdict on the hardware or the drivers is
> never given: the automatic diagnostic finds faulty keys. With evdev the
> view shows "Not available", because injected keys bypass the device.

---

### 5. Shortcut Conflict Detection

**Purpose:** Identify when keystrokes are intercepted by system or application shortcuts.

| Specification | Details |
|---------------|---------|
| Detection Scope | System-wide global hotkeys |
| Monitoring Method | Low-level keyboard hooks |
| Real-time Alert | Visual indicator when shortcut intercepts key |
| Conflict Database | Store known conflicts for reference |

**Implementation Requirements:**
- Install low-level keyboard hook to intercept all key events
- Detect when key events don't reach target application
- Identify which process registered the conflicting hotkey
- Real-time "interrupt indicator" showing interception occurred
- Quick-test mode: rapidly test all key combinations

> **Current status:** the Shortcuts view records the modifier combos that
> reach the app and flags known system shortcuts; interception itself is not
> detected, and no keyboard hook is installed. Modifier keys only arrive
> through evdev or the kitty keyboard protocol, so with other terminal input
> the view shows "n/a".

---

### 6. Program Shortcut Listing

> **Current status:** on Linux the Shortcuts view lists the shortcuts set up
> in GNOME (window manager, media keys, shell), as far as `gsettings` has
> them. Other desktops, Windows and macOS, the owning process, searching and
> a separate export are not implemented.

**Purpose:** Display all currently registered global hotkeys on the system.

| Specification | Details |
|---------------|---------|
| Data Sources | Windows: RegisterHotKey registry, WM_HOTKEY messages |
| | Linux: gsettings, dconf, window manager configs |
| Display Format | Table with Key Combo, Owning Process, Description |
| Export Options | CSV, JSON, plain text |

**Implementation Requirements:**
- Enumerate all registered global hotkeys
- Identify owning process for each hotkey
- Group by application/category
- Search/filter functionality
- Detect conflicts (same combo registered multiple times)

**Sample Output:**
```
| Shortcut       | Application      | Action              |
|----------------|------------------|---------------------|
| Ctrl+Shift+S   | ShareX           | Screenshot region   |
| Ctrl+Alt+T     | Terminal         | Open terminal       |
| Win+Shift+S    | Windows          | Snipping tool       |
| F12            | Discord          | Toggle overlay      |
```

---

### 7. Shortcut Usage Warning Light

**Purpose:** Provide immediate visual feedback when a shortcut key combination is triggered.

| Specification | Details |
|---------------|---------|
| Indicator Type | In-app visual indicator |
| Display Duration | 2-3 seconds (configurable) |
| Information Shown | Key combo detected |

> **Current status:** a key combination is shown on top of any view, with what
> it does if it is a known system shortcut, for `ui.warning_duration_secs`
> (default: 3). The Shortcuts view lists the latest ones. It is part of the
> terminal UI: an overlay window outside of it, the application that took the
> shortcut, the fade-out and details on click are not implemented.

**Planned Implementation:**
- Overlay window that appears on shortcut detection
- Display the captured key combination
- Show which application consumed the shortcut
- Fade-out animation after display duration
- Option to click for more details
- History log of recent shortcut activations

---

## Additional Standard Testing Features

### 8. N-Key Rollover (NKRO) Test

**Purpose:** Determine maximum simultaneous key registration capability.

| Specification | Details |
|---------------|---------|
| Test Method | Count maximum concurrent key-down states (needs real key releases) |
| Display | Visual keyboard with active key highlighting |
| Reporting | X-Key Rollover rating (2KRO, 6KRO, NKRO) counting keys other than modifiers, which are shown next to it |
| Proof | Six or more keys that can block each other (two rows and two columns at least); keys of one row prove little. Seven or more are NKRO |
| Matrix Analysis | Identify which key combinations fail (not implemented) |

---

### 9. Ghosting Detection

**Purpose:** Identify phantom key registrations when pressing multiple keys.

| Specification | Details |
|---------------|---------|
| Detection Method | Compare pressed keys vs registered keys |
| Alert Type | Highlight phantom keys in different color |
| Common Combos | Pre-test gaming combinations (WASD+Space+Shift) |

> **Current status:** ghosting is not detected automatically: a ghost key
> arrives as an ordinary press, and nothing tells the app which keys are
> really held. The NKRO view lists the active keys for the user to judge.

---

### 10. Inter-Event Timing Measurement

**Purpose:** Show the gaps between consecutive key events.

| Specification | Details |
|---------------|---------|
| Measurement | Milliseconds (ms) |
| Method | Time between consecutive key events |
| Per-Key Testing | Individual timing per key option |

> **Note:** These gaps are set by the typing rhythm, so they are shown for
> information and never rate the keyboard. The keyboard's report interval is
> estimated by the polling test. True end-to-end latency (switch actuation to
> software registration) needs specialized hardware.

---

### 11. Automatic Diagnostic

**Purpose:** Lead the user through all the tests above and turn the results
into ranked findings with advice.

| Specification | Details |
|---------------|---------|
| Steps | Idle check, key sweep, hold & release, rollover, rapid tap |
| Severity | Critical (a proven fault, red), Warning (worded as a condition when it may be the user), Info (no issue) |
| Key sweep | By section (main block, function row, navigation, arrows, numpad); a section counts once a third of it was pressed, or when the chosen size has it. Size `pad` has no sections: the keys pressed are listed |

**Rules:**
- A dead key is Critical only over evdev and only when the user finished or
  timed out the sweep; keys that many keyboards lack are Info
- A key pressed after the sweep is not dead, if the press came from a keyboard
  that had a part in the sweep (or the input does not say which it came from)
- A sweep left with Ctrl+N gives a warning on the missing keys of a section
  when most of it registered and the view listed them (14 or fewer), unless a
  whole row at the end was still to go. So does a whole section that is all
  that was left, if it is the arrow keys or the chosen size has it. Other keys
  not reached are Info
- A main block without any digit, without most punctuation or without the keys
  of one hand is taken for a smaller keyboard (sizes `auto` and `60`; `40` for
  a missing hand): one warning names the keys and the size to choose. Letters
  and other keys that every size has stay Critical
- A keyboard of unknown size on which a third of a numpad registered, but no
  letter, no F key and at most six keys of the main block, is a numpad of its
  own: the main block is not judged. It is none if Insert and Scroll Lock or
  Pause registered, or two media keys of a laptop: then a main block that does
  nothing is a warning. A pad without NumLock and
  without `/ * - +` is taken for a macro pad: one warning names the size to
  choose
- With a size chosen, arrow keys or a main block that do nothing are a
  warning. A function row that does nothing is Info on a laptop, or when at
  least two media, brightness or vendor keys (not volume) registered instead
- On full size and TKL, Print Screen, Scroll Lock and Pause may be missing
  together, or the last two; Insert, Scroll Lock or Pause missing alone is a
  warning, as is NumLock on a numpad of its own; any other gap is a dead key.
  On a keyboard of another or unknown size a gap in the navigation block is one
  only once Insert and Scroll Lock or Pause have registered and no more than one
  of the six keys around Home is missing; Scroll Lock and Pause may be missing
  there
- Without a function row (fewer than a third of the F keys) the grave key may
  be missing, but not on a built-in keyboard that sent two media keys or more
  instead. (Being built in is not enough: for all the system says, so is any
  keyboard on PS/2 or in a virtual machine)
- A Japanese keyboard with Eisu or Kana is Apple's: it may lack Henkan,
  Muhenkan, Katakana and the key left of the 1, and right Alt if it has no right
  Ctrl either
- Silence is not a dead keyboard: a sweep that times out after 20 s without
  any key, with more than 5 keys and more than a tenth of them missing, is a
  "Connection" warning. F keys do not count where media keys arrived instead. Only a key within 20 s after the sweep shows that the
  keyboard was working; one that comes back later keeps the warning. Hotkeys
  from separate devices and a few keys (fewer than 10) tried on another
  keyboard do not break the silence
- Keys not reached because the keyboard disconnected are listed as not tested
- A key that takes over 400 ms, and four times as long as the others, to come
  up on every tap is a slow release, however long it takes; it is not listed
  as a long hold as well
- A key that sends a whole shortcut does not vouch for the keys of that
  shortcut, in the sweep or after it. Only a chord with F23 (the Copilot key)
  or of all four modifiers is named as a special key; any other may be two
  fingers, and the user is asked to press each key by itself
- Keys pressed on a second keyboard during the run are a warning ("Two
  keyboards"), except for commands (Ctrl and up to four letters) and for fewer
  than ten keys that all registered on the keyboard under test as well. Such a
  keyboard vouches for no key, and keys that only came from it do not count as
  registered. One used only after the run is information. The keyboard under
  test is the one most presses of the sweep came from
- Dead keys behind a virtual keyboard (a key remapper) are warnings: the
  remapper may have swallowed them

---

### 12. Input Sources

| Source | Used when | Limits |
|--------|-----------|--------|
| evdev | Linux, `/dev/input` readable | None |
| Terminal with releases | kitty keyboard protocol, Windows console | No kernel timestamps: no bounce, no polling rate |
| Terminal, presses only | Everything else | No hold times, stuck keys or rollover either |

**Rules:**
- Every keyboard node is read, and so are nodes that only send hotkeys (WMI,
  brightness, media), which never count as a keyboard. `--device` limits the
  app to one keyboard
- Keyboards are opened when they appear and reopened when they come back
- When five different keys reach the terminal while the devices stay silent
  for 2 s, the terminal becomes the source (SSH, remote desktops, on-screen
  keyboards); when a device sends keys, it becomes the source again
- Terminal characters are traced to keys on the layout in use when they were
  typed. A variant counts as its base layout only if it types the same plain
  characters. On a Latin layout without a table no typing key is called dead,
  letters included. Characters on no key of the layout are listed as "Not
  traced"
- Letters that never arrive are a warning on any Latin layout there is a table
  for. Digits and punctuation are a warning only when the layout is known (set
  on this computer or chosen by the user, not guessed over SSH) and fits
  everything typed. If another layout that is set fits as well, both possible
  keys are named, or none
- Keys that type the same as another one (Yen and Ro on a Japanese keyboard)
  are neither credited nor accused
- A sweep in which the input can tell no key ends as "not possible with this
  input"
- Bracketed paste is on, so pasted text is not taken for keys
- When the terminal loses the focus, held keys are released

---

## User Interface Requirements

### Main Dashboard
- Visual keyboard layout (ANSI, ISO, JIS, ABNT2 or KS, detected from the
  system, corrected by the keys pressed, or set by the user) with function
  row, navigation block, arrows and numpad, labelled as the keys are printed
- Real-time key highlighting on press
- Status indicators for each test module
- Tab-based navigation between test views
- Results first (issues found, keyboard, session numbers), explanations last;
  green only after something was tested
- Usable at 80x24: every line can be reached by scrolling, tabs have short
  names, and a window too low for both leaves out the keyboard drawing

### Test Results Panel
- Per-key statistics and health indicators
- Export functionality (`Ctrl+E` saves text and JSON; CSV and Markdown are
  available from the library)

### Configuration
- Settings managed via TOML configuration file
- Platform-specific config file locations (see README)
- Threshold configurations editable in config file
- In-app Settings view (`S`) for the polling duration, the stuck and bounce
  thresholds, refresh rate, theme, FN key mode, how long a key combination is
  shown, keyboard size, layout and key labels, saved to the same file
- Command-line options for one run (`--help`); unknown ones are refused

---

## Technical Requirements

### Platform Support
| Platform | Minimum Version |
|----------|-----------------|
| Windows  | Windows 10 1903+ |
| Linux    | Kernel 5.0+ with evdev |
| macOS    | macOS 11+ (Big Sur) |

### Dependencies
- Linux: read access to `/dev/input` for all tests (`sudo`, or the `input`
  group); without it, and on Windows and macOS, the terminal is read, which
  needs no rights
- No libraries but the system's own

### Performance Targets
| Metric | Target |
|--------|--------|
| CPU Usage | <2% during passive monitoring |
| Memory | <50MB base, <100MB during intensive tests |
| Latency Overhead | <0.5ms added latency |
| Startup Time | <2 seconds |

---

## Data Logging & Reports

### Report Format

`Ctrl+E` saves `keyboard_report_<date>_<time>Z.txt` and the same as `.json`
(see the README for an example). The JSON has these parts:

| Part | Content |
|------|---------|
| `schema_version` | 2. Raised when a field changes its meaning or goes away |
| `metadata` | Time (RFC 3339), program version, operating system, duration |
| `summary` | Result in one sentence, events, rollover, polling rate, issues |
| `keyboard` | Input source, devices (name, connection, IDs, presses), layout and where it is known from, size, key names |
| `auto_test` | State of the run, and the outcome of each step |
| `keys` | Per section the keys that registered, are missing, unconfirmed, not tested or not checkable; numbers per key |
| `findings` | Severity, category, title, detail, advice and keys |
| `tests` | The rows of each test view, without the explanations |

**Rules:**
- `null` stands for what the input could not measure
- No user name, host name or home folder; the owner's name is taken out of a
  keyboard's name where it is recognised ("Kim's Magic Keyboard")
- Existing files are never overwritten; under `sudo` the files belong to the
  user who called it

> **Current status:** single keystrokes are not logged, and reports are not
> compared with earlier ones.

---

## Security Considerations

- Keyboard hooks must not log passwords or sensitive input
- Configurable exclusion list for secure applications
- No network transmission of keystroke data
- Secure local storage with optional encryption
- Clear indication when logging is active

> **Current status:** no hook is installed and nothing leaves the computer.
> Reports are written only when the user saves one. They hold numbers per key
> and the last few key combinations, not the text that was typed. There is no
> exclusion list, encryption or logging indicator.

---

## Research Sources

- [PassMark KeyboardTest](https://www.passmark.com/products/keytest/) - Industry standard testing tool
- [Keyboard Test Utility](https://www.filehorse.com/download-keyboard-test-utility/) - Rollover and ghosting testing
- [VIA Keyboard Configuration](https://caniusevia.com/) - QMK keyboard configuration
- [LTT Labs Keyboard Testing](https://www.lttlabs.com/blog/2025/12/03/how-labs-conducts-keyboard-testing) - Professional testing methodology
- [KeyboardTester.com](https://www.keyboardtester.com/) - Browser-based testing reference
- [Tom's Hardware - Hotkey Conflicts](https://www.tomshardware.com/software/windows/how-to-resolve-hotkey-conflicts-in-windows) - Shortcut conflict resolution
- [PowerToys Shortcut Conflict Request](https://github.com/microsoft/PowerToys/issues/28197) - Feature reference
