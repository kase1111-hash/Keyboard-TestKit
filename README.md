# Keyboard TestKit

[![CI](https://github.com/kase1111-hash/Keyboard-TestKit/actions/workflows/ci.yml/badge.svg)](https://github.com/kase1111-hash/Keyboard-TestKit/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE.md)

A portable, single-executable keyboard testing and diagnostic utility with a terminal UI. Identify hardware issues, detect software conflicts, and measure keyboard performance—all from a USB drive.

## Features

| Test | Description |
|------|-------------|
| **Polling Rate** | How often the keyboard reports (1000, 500, 250, 125, 100, 62.5 Hz ...), worked out from evdev timestamps; says why where there is no such rate (Bluetooth, built-in and PS/2 keyboards) |
| **Stickiness** | Detect keys that stay down (stuck) |
| **Bounce** | Identify mechanical key bounce and measure hold/release timing |
| **N-Key Rollover** | Test simultaneous key capability (ghost keys are shown, not auto-detected) |
| **Timing** | Gaps between key events: typing-rhythm statistics, not a keyboard rating |
| **Shortcuts** | Record modifier combos and flag known system shortcuts (needs evdev or the kitty keyboard protocol) |
| **Virtual** | Check that injected keys reach the app, and flag automated (non-human) input |
| **OEM/FN** | Show media, macro and vendor keys with name and code, which key is FN, and what your FN combos and key mappings stand for |
| **Auto** | Guided automatic diagnostic that finds issues for you (dead, stuck, slow and chattering keys, phantom input, limited rollover, polling rate, lost connections) |

It adapts to the keyboard: full size to 40%, laptops, numpads and macro pads,
ANSI, ISO, JIS, ABNT2 and KS layouts, and the letters of your language. See
[Any keyboard size](#any-keyboard-size) and [Any layout or
language](#any-layout-or-language).

## Screenshots

```
1.Dash 2.Poll 3.Bounce 4.Sticky 5.NKRO 6.Time 7.Short 8.Virt 9.OEM 0.Auto ?.Help
╭ ⌨ Keyboard ──────────────────    held down     checked     never registered  ╮
│ Es    F1 F2 F3 F4 F5 F6 F7 F8 F9 10 11 12      Ps SL Pa                      │
│ `  1  2  3  4  5  6  7  8  9  0  -  =    ←     In Ho P↑   NL /  *  -         │
│  ⇥   Q  W  E  R  T  Y  U  I  O  P  [  ]   \    De En P↓   7  8  9  +         │
│  ⇪   A  S  D  F  G  H  J  K  L  ;  '    ↵                 4  5  6            │
│   ⇧   Z  X  C  V  B  N  M  ,  .  /     ⇧          ▲       1  2  3  ↵         │
│ Ct ◆  Al         ──          Al ◆  ☰  Ct       ◀  ▼  ▶      0   .            │
╰──────────────────────────────────────────────────────────────────────────────╯
╭ Auto ────────────────────────────────────────────────────────────────────────╮
│ ✗ Status             Complete in 31s - 1 issue(s) found. Press A to run      │
│                      again, e to export.                                     │
│ ! Keys               keys stay test input; pause, then Enter for commands    │
│ · Keyboard           Keychron V3 (USB, 3434:0331), 129 presses               │
│                                                                              │
│ Findings                                                                     │
│ ✗ Switch bounce      3 bounce(s) on 1 key(s)                                 │
│     E (3 bounces)                                                            │
│     → Contact bounce causes doubled characters. Clean the switch or increase │
│       firmware debounce; replace the switch if it continues. If the keyboard │
╰────────────────────────────────────── ▼ 40 more lines: Ctrl+D or mouse wheel ╯
Auto test complete: 1 issue(s) found - keys stay test input; pause, then Enter
for commands
 ▶ RUNNING │ Auto                                                   00:31 │ 258
```

*The end of an automatic diagnostic on a keyboard with a worn E switch, in an
80x24 terminal. Larger terminals show more at once.*

## Installation

### From Source (Recommended)

**Prerequisites:**
- [Rust](https://rustup.rs/) 1.88 or later. No other libraries are needed.

```bash
# Clone the repository
git clone https://github.com/kase1111-hash/Keyboard-TestKit.git
cd Keyboard-TestKit

# Build release binary
make release

# Run
./target/release/keyboard-testkit
```

### System Install (Optional)

```bash
# Install to /usr/local/bin
sudo make install

# Run from anywhere
keyboard-testkit

# Uninstall
sudo make uninstall
```

### Cross-Compile for Windows

```bash
# Install Windows target and MinGW
rustup target add x86_64-pc-windows-gnu
sudo apt install mingw-w64  # Debian/Ubuntu

# Build Windows executable
make windows
# Output: target/x86_64-pc-windows-gnu/release/keyboard-testkit.exe
```

## Usage

```bash
# Run the application
./keyboard-testkit

# Jump straight into the automatic diagnostic
./keyboard-testkit --auto

# Say which keyboard it is (see below; otherwise it is worked out)
./keyboard-testkit --size tkl --layout iso --legends de

# Use another config file
./keyboard-testkit --config my-keyboard.toml
```

`--help` lists every option. `--size=tkl` works like `--size tkl`. The program
does not start with an option it does not know or one without its value, and
says so.

### Reading the keyboard

How much can be tested depends on how the keys reach the app:

| Input | How to get it | What it can tell |
|-------|---------------|------------------|
| **evdev** (Linux) | Run with `sudo`, or add your user to the `input` group and log in again | Everything: every key by its position, exact times, real releases |
| **Terminal with releases** | kitty, foot, Ghostty, Alacritty 0.13+, WezTerm with `enable_kitty_keyboard = true`, or the Windows console | Keys and releases; no switch bounce and no polling rate |
| **Other terminals** | - | Presses only: no hold times, stuck keys or rollover either |

What an input cannot measure is shown as "n/a (terminal input)", never as a
good or a bad result. Without evdev:

- Which key you pressed is worked out from the character it typed, on the
  layout your system is set to or the one you choose (`--legends`, Settings >
  Key Labels). Accent keys and `AltGr` characters cannot be traced; characters
  on no key of that layout are listed as "Not traced" and count against no
  key.
- If your system uses a layout this program has no table for, no typing key
  is called faulty. To have them judged, switch the system to a US layout,
  start the program again and choose US (`--legends us`).
- Leave Caps Lock off during the sweep: with it on, some keys of a few layouts
  type the same as another key, or nothing.
- The Yen and Ro keys of a Japanese keyboard type the same character, so they
  are listed as not checked.
- Modifiers, Caps Lock, the numpad, PrintScreen, ScrollLock, Pause, Menu,
  media keys and F13-F24 can only be checked with the kitty protocol (the
  Windows console reports F13-F24, too).
- No terminal reports accent keys that type nothing by themselves, the
  conversion keys of Japanese keyboards, or the Hangul and Hanja keys of
  Korean ones.
- In a terminal that only reports presses, a held key is recognised by its
  autorepeat, so press counts and rates are approximate and marked so.
- tmux and screen hide key releases and modifier keys: start the app outside
  of them.

**Which keyboard?** The Dashboard and the Auto view name the keyboard you type
on and how it is connected. If keys came from two keyboards in one run, a
warning says so, because a key that is dead on one passes when you press it
on the other. What you type on another keyboard after the sweep does not
change the result, so you can use a laptop's own keys for the commands if
Enter is dead on the one you test. To test one of several:

```bash
keyboard-testkit --list-devices
```

```bash
sudo keyboard-testkit --device /dev/input/event7
```

**Unplugging and replugging.** A keyboard that is unplugged is reported, a
running auto test stops, and the keyboard is picked up again when it comes
back. One that you plug in later is read as soon as you type on it. With
`--device` the keyboard has to come back the same way, on USB to the same
port; at another one, start again with its new path. A wireless keyboard on a
USB receiver can lose its link without the computer noticing: if it goes
silent in the middle of the sweep, that is reported as a lost connection and
not as a lot of dead keys. It stays that way when the keyboard comes back
later: run the auto test again.

**SSH, remote desktops, KVM software, on-screen keyboards.** These keys never
pass through the computer's keyboard devices. The app notices after a few
keys and reads the terminal instead. For a full test, run it on the computer
the keyboard is plugged into. Over SSH the layout is taken from the computer
you are connected to, which may not be that of your keyboard. Letters are
judged all the same; choose your layout with `--legends` or in Settings > Key
Labels to have digits and punctuation judged as well.

**Key remappers** (keyd, kanata, input-remapper, this program's own mapper
service) take over the keyboard, so the results are about the keys the
remapper sends. Stop it to test the keyboard itself.

### Automatic Diagnostic

Press `A` (or start with `--auto`) and follow the on-screen instructions. The
auto test runs five short steps and then writes a ranked list of findings:

| Step | You do | It checks for |
|------|--------|---------------|
| Idle check | Nothing for 3 s | Phantom input, keys already stuck |
| Key sweep | Press every key once: main block, function row, arrows, numpad, whatever your keyboard has | Dead keys, keys that stay down or come up slowly |
| Hold & release | Hold a letter key or Space ~1 s | Release reporting, contacts that drop out |
| Rollover | Hold Q, W, E, A, S and D together, let go, then hold as many keys as you can | Limited N-key rollover |
| Rapid tap | Tap one key quickly with one finger for 5 s | Switch chatter, missed presses, polling rate (evdev only) |

A pad without these keys is asked for the ones it has. Hold & release and
Rollover need real key releases, so they are skipped on terminals that only
report presses. The sweep leaves out keys that the input cannot report and
lists them as not checked, and through a terminal a key that never registers
is reported as "not registered" rather than dead. A key that is held down
(jammed) through the sweep is reported as stuck, not dead.

Each finding says what was seen, on which keys, and what to do about it. Only
a proven fault is red. What may as well be your doing (a key you did not
press, fewer fingers than six) is a warning worded as a condition, and what
was not tested is listed as not tested.

Keys that send a whole shortcut are recognised: a Copilot key arrives as Left
Shift + Win + F23, which does not count as a test of Left Shift and Win.
Press those on their own. Win and another key pressed at the same moment look
the same, so the sweep asks for each of them again.

#### Any keyboard size

The sweep works by section (main block, function row, navigation keys, arrow
keys, numpad), so it fits a full-size board, a TKL, a 60% or a laptop as well
as a standalone numpad. You do not have to say which of these you have: once
you press a third of the keys of a section, the whole section is
checked, and a section you never touched is listed as not tested instead of
as dead. The sweep ends by itself 10 s after the last key when every section
you started is complete, or when only keys are left that many keyboards do
not have (the second Windows key, Menu, Right Ctrl, a Chromebook's missing
Caps Lock, or Print Screen, Scroll Lock and Pause together). If more is
missing it waits, and lists the missing keys for you to press again. If you
leave the sweep with `Ctrl+N` while it lists the last missing keys, the result
names them in a warning: if you pressed them, they are dead.

Telling the app the size (Settings > Keyboard Size, or `--size`) makes it
stricter: then every section that size has must work, and one that does
nothing at all is a finding. If F1-F12 send media keys instead, hold Fn or
turn Fn Lock on for the sweep.

**Do set the size for a keyboard smaller than 60%, half of a split keyboard, a
macro pad or a one-handed keypad.** Otherwise the keys it does not have are listed in a
warning, which names the size to choose.

| `--size` | Keyboard |
|----------|----------|
| `auto` | Work it out from the keys pressed (default) |
| `full` / `96` | Full size, or 96%/1800 with a numpad squeezed in |
| `tkl` / `75` / `65` / `60` | Without a numpad, down to no function row, navigation or arrow keys (`60`) |
| `40` | Letters, Space, Enter, Backspace, Tab, Esc and the left-hand modifiers must work; the number row, punctuation and right-hand modifiers may be missing or on a layer |
| `laptop` | Function row and arrows, no navigation block |
| `numpad` | A numpad on its own |
| `pad` | Macro pad, one-handed keypad, half of a split keyboard: only the keys you press in the sweep are checked, and the result lists them for you to compare |

#### Any layout or language

ANSI, ISO, JIS (Japanese), ABNT2 (Brazilian) and KS (Korean) keyboards are
told apart by the keys they have. The first guess comes from the system
settings (X11, GNOME, KDE, the Linux console, macOS or Windows) and is
corrected as soon as you press a key the guessed layout does not have.
`--layout ansi|iso|jis|abnt2|ks` or Settings > Keyboard Layout sets it.

Keys are named after what is printed on them, so on a German keyboard a dead
key next to left Shift reads "Y", not "Z". The names follow the system's
language, and in a terminal the layout you turn out to type on; `--legends de`
(or `fr`, `gb`, `es`, `jp`, `bg:phonetic`, `us:dvorak`, ...; an unknown value
prints the list) or Settings > Key Labels sets another. Variants such as BEPO,
Neo or Programmer Dvorak are used to trace what you type; the keys keep the
names of the keyboard they are typed on.

While the auto test runs every key is treated as test input, so `q`, `r`,
`Esc` and the other shortcuts can be verified like any other key. `Ctrl+N`
skips the current step and `Ctrl+C` aborts the run; `Ctrl+U` and `Ctrl+D`
scroll, and still count as key presses. When the run ends (the
rapid-tap step stops on a timer, a disconnect stops a sweep you may go on
with after a pause) keys stay test input, so a last tap of `r` or `q` does
not wipe the run or quit: stop typing for 2 s and press `Enter` to get the
single-key commands back (the Auto view says so; `Ctrl` chords work
throughout). The findings also appear on the Dashboard (updated live, even
without running the guided test), in the exported report and on stdout when
you quit.

### Keyboard Controls

Keys you press while testing never trigger a command by accident: in the test
views (Polling ... OEM/FN, `2`-`9`) every key is test input except `Tab`,
`Esc` and `Ctrl` chords, and in the Shortcuts view `Ctrl` combos are test
input too (except `Ctrl+C`, which quits). Single-key commands only work on
the Dashboard, Auto and Help screens, with or without Shift (only `r` and `R`
differ). Commands go by the letters printed on
your keys, on any layout and with Caps Lock on. Holding a command key runs it
once, also in terminals that report a held key as repeated presses (only
moving between views or Settings values may repeat).

| Key | Where | Action |
|-----|-------|--------|
| `Tab` / `Shift+Tab` | Any view | Next / previous view |
| `Esc` / `Ctrl+C` | Any view | Quit (`Ctrl+C` aborts a running auto test; `Esc` leaves Settings) |
| `Ctrl+P` | Any view but Shortcuts | Pause/resume testing |
| `Ctrl+R` | Any view but Shortcuts | Reset the current test |
| `Ctrl+E` | Any view but Shortcuts | Save a report (`.txt` and `.json`) |
| `Ctrl+U` / `Ctrl+D` | Any view but Shortcuts | Scroll up / down a page |
| Mouse wheel | Any view | Scroll |
| `PgUp` / `PgDn` | Dashboard, Auto, Help, Shortcuts | Scroll up / down a page |
| `Up` / `Down` | Dashboard, Auto, Help | Scroll up / down a line |
| `v` | Virtual view | Send virtual keys |
| `a` / `f` / `c` | OEM/FN view | Count the last key without a name as FN / next FN mode / forget key mappings and the FN keys added with `a` |
| `A` | Dashboard, Auto, Help | Run the automatic diagnostic |
| `Ctrl+N` | Auto test running | Skip the current auto-test step |
| `Enter` | Auto, after a run | Back to single-key commands (after 2 s without typing) |
| `1-9`, `0` | Dashboard, Auto, Help | Jump to specific view |
| `m` | Dashboard, Auto, Help | Toggle menu shortcuts (free number keys for testing) |
| `Space` | Dashboard, Auto, Help | Pause/resume testing |
| `r` / `R` | Dashboard, Auto, Help | Reset current test / all tests |
| `e` | Dashboard, Auto, Help | Save a report (`.txt` and `.json`) |
| `S` | Dashboard, Auto, Help | Settings (`q`/`Esc` returns) |
| `t` | Dashboard, Auto, Help | Toggle dark/light theme |
| `?` | Dashboard, Auto, Help | Show help |
| `q` | Dashboard, Auto, Help | Quit |

When a view has more lines than fit, its border says how many are above and
below. Above the keyboard drawing is the meaning of its colours. A key
combination is shown on top of any view for a few seconds, with what it does
if it is a known system shortcut.

### Test Views

1. **Dashboard** - Issues found, the keyboard in use, session stats
2. **Polling** - Report-rate estimate from evdev timestamps, plus key-rate statistics
3. **Bounce** - Key bounce detection and hold duration analysis
4. **Sticky** - Stuck key detection with a configurable threshold (needs real key releases)
5. **NKRO** - N-key rollover testing (needs real key releases); the rating counts keys other than modifiers, which are shown next to it; watch Active Keys for ghost keys
6. **Timing** - Informational gaps between key events (the keyboard's report interval is in Polling)
7. **Shortcuts** - Modifier combos pressed, flagging known system shortcuts (n/a where the terminal does not report modifier keys), and the shortcuts set up in GNOME
8. **Virtual** - Whether injected keys reach the app (see [Diagnostic Logic](#diagnostic-logic))
9. **OEM/FN** - Media, macro and vendor keys with name and code, and the FN key
0. **Auto** - Guided automatic diagnostic with ranked findings
- **Help** - In-app help and key reference (`?`)

In narrow terminals the tabs have short names (Dash, Poll, Time, Short, Virt).

#### FN key and vendor keys

The OEM/FN view shows what the keyboard sends for keys beyond the usual ones.
On laptops many of them come from a separate device (brightness, WMI or media
keys); these are read as well. The view only shows what a key or combination
would stand for. To really change what a key does (Linux), list it in
`oem_keys.key_mappings` and run `sudo keyboard-testkit --mapper`, or
`--mapper-install` to have it run at every start. `--list-presets` shows
ready-made mappings for some laptops.

Most keyboards handle FN themselves and send nothing for it, so nothing can
be shown for it. Where it does send a code, `f` chooses what FN combinations
stand for (needs evdev):

| FN mode | Combinations shown |
|---------|--------------------|
| Disabled | None |
| Capture Only (default) | Your own `oem_keys.fn_combos` |
| Map to F-Keys | Your own, and FN+1 ... FN+= for F1-F12 |
| Map to Media | Your own, and FN+arrows and FN+Space for volume and playback |
| Restore as Modifier | All of these, and FN+Backspace for Delete, FN+Esc for Sleep |

## Configuration

The config file is `~/.config/keyboard-testkit/config.toml` on Linux,
`~/Library/Application Support/keyboard-testkit/config.toml` on macOS and
`%APPDATA%\keyboard-testkit\config.toml` on Windows; `--config <path>` uses
another file. Run with `sudo` on Linux, the app still uses your own file
(not root's), and files it creates there stay yours. The mapper service
installed with `--mapper-install` is given that file's path.

Default configuration values (in `src/config.rs`):

| Setting | Default | Description |
|---------|---------|-------------|
| `polling.test_duration_secs` | 10 | Duration for polling rate test |
| `polling.sample_window_ms` | 100 | How far back the current key rate in the Polling view looks |
| `stickiness.stuck_threshold_ms` | 2000 | Time before key is considered stuck |
| `hold_release.bounce_window_ms` | 20 | A same-key press this soon after its release is checked for bounce (20-40, also in Settings; older 5 ms values load as 20) |
| `ui.refresh_rate_hz` | 60 | UI refresh rate |
| `ui.theme` | `"Dark"` | `"Dark"` or `"Light"` |
| `ui.warning_duration_secs` | 3 | How long a key combination stays on the screen |
| `keyboard.size` | `"auto"` | Which sections the keyboard has: `auto`, `full`, `96`, `tkl`, `75`, `65`, `60`, `40`, `laptop`, `numpad`, `pad` (`--size` overrides) |
| `keyboard.layout` | `"auto"` | `auto`, `ansi`, `iso`, `jis`, `abnt2`, `ks` (`--layout` overrides) |
| `keyboard.legends` | `""` | Language printed on the keys, as an xkb name such as `"de"`, `"fr"` or `"ch:fr"`; empty follows the system, and an unknown name is reported and ignored (`--legends` overrides) |
| `oem_keys.fn_mode` | `"CaptureOnly"` | What FN combinations stand for: `"Disabled"`, `"CaptureOnly"`, `"MapToFKeys"`, `"MapToMedia"`, `"RestoreWithModifier"` (see [above](#fn-key-and-vendor-keys)) |
| `oem_keys.fn_scancodes` | `[]` | Codes of further keys to take for FN; `a` in the OEM/FN view adds one |
| `oem_keys.fn_combos` | `[]` | Your own FN combinations, as `[key, result]` pairs |
| `oem_keys.key_mappings` | `[]` | Keys to change, as `[from, to]` pairs, such as `[[58, 1]]` for Caps Lock to Escape |
| `oem_keys.enabled` | `true` | `false` turns the key mappings off |

Keys are given by their Linux key codes: the OEM/FN view shows those of media
and vendor keys, the JSON report those of every key.

Out-of-range values in a hand-edited `config.toml` are clamped when it is
loaded (for example `ui.refresh_rate_hz` to 10-240 Hz,
`stickiness.stuck_threshold_ms` to 250-60000 ms and
`polling.test_duration_secs` to 5-3600 s; see `src/config.rs` for all
ranges), and missing entries fall back to their defaults. The Settings view
(`S`) stays within the same ranges. A stuck threshold below 250 ms, such as
the 50 ms that older versions saved as their default, is replaced by the
2000 ms default. Adjusted values are listed on the Dashboard and on exit.

A `config.toml` that cannot be read at all (a syntax error, `theme =
"light"` instead of `"Light"`, `2000.0` where a whole number is expected)
is not used: the status line, the Dashboard and the exit summary say so and
the defaults are in effect. Saving from Settings then keeps the old file as
`config.toml.bak` before writing, so its key mappings are not lost.

A key counts as stuck only while it is still down past the threshold. Keys
you held that long and then released are listed as long holds in the Sticky
view, not as faults (if you did not hold one that long, the key is
sticking). While paused (`Space` or `Ctrl+P`) nothing new is recorded, but
keys that were already down still register their release. Resetting (`r`,
`R`, `Ctrl+R`) forgets keystrokes, not keys that are still down: a jammed
key stays listed as stuck. The reset keystroke itself (Ctrl and R) is not
counted by the tests it clears. On Colemak or Dvorak that takes the layout to
be known, from the system or from `--legends`.

## Diagnostic Logic

The Virtual Keyboard test (`v`, `virtual-send` builds) injects `z`, `x`, `c` and
checks that they reach the app, using your own `v` key press as the physical
baseline:

| Your key press | Injected keys | Diagnosis |
|----------------|---------------|-----------|
| Arrived | Arrived | Input path OK |
| Arrived | Missing | API/Permission Issue (synthetic input blocked) |
| Missing | Any | Inconclusive (e.g. the app was paused) |

With evdev input the check is unavailable, because injected keys bypass the
keyboard device. Faults of individual keys are found by the auto test's sweep.

### Switch bounce

Bounce and polling-rate results need evdev's kernel timestamps. A key that
comes back inside the bounce window (20-40 ms after its release, or 40 ms
after its press) is checked, and one that comes back for less than 10 ms up to
60 ms after the release is, too. It counts as a bounce only when it cannot
have been a finger:

- One of the contacts lasted less than 20 ms, right next to one of 30 ms or
  more. No finger holds a key that briefly, while a switch that chatters
  closes for a report or two.
- Or the contact dropped out under the finger: after the key was held for half
  a second or more, or on a keyboard whose bus has no radio (a laptop's own
  keyboard, or a PS/2 one).

Not counted are:

- Very short taps with no finger's contact among them: volume knobs, macro
  keys and security keys send those. The Bounce view lists them as not judged.
- A fast double letter whose release a radio link delivered late, together
  with the next press.

One bounce on a key is a warning, two or more are a fault. Two cases stay a
warning, because something else may explain them:

- On a wireless keyboard a radio stall that delivers a whole keystroke at once
  looks like a bounce. Reset (`R`) and retest on the cable or next to the
  receiver; if the key still bounces there, it is the switch. Receivers are
  recognised by their name ("Receiver", "Dongle", ...) or, for Logitech, by
  the paired keyboard behind them.
- On a USB keyboard a held key that lets go for a moment may be rapid trigger
  (magnetic switches) set too sensitive.

### Polling rate

The report interval is worked out from the gaps between key events, so it is
the rate at which the keyboard really reports: many keyboards that are polled
at 1000 Hz look at their own keys only every 5 or 10 ms, and the result then
is 200 or 100 Hz. Rates above 1000 Hz cannot be told apart. Bluetooth,
built-in, PS/2 and virtual keyboards have no polling rate; for those the view
says so, and shows the interval at which their events arrive if there is one.

### Rollover

Modifiers do not count, since keyboards treat them separately. The result is
"OK" only when six or more keys registered that can block each other (in at
least two rows and two columns): keys of a single row prove little, and the
result then says "not proven yet". Six is the limit of ordinary USB keyboards,
seven or more is shown as NKRO.

### Other findings

Input during the idle check that looks like whole keystrokes (you pressed a
key) is a warning worded as a condition; a key left down or firing again and
again is critical. Stopping the run with `Ctrl+C` during the idle check is
not counted as input. A hold step that ran out of time is only a warning
when no key release arrived during the whole run. Stuck keys
and rollover need real key releases, so a terminal that only reports presses
shows "n/a (terminal input)" there too (and `max_rollover` is `null` in the
exported report).

A keyboard that disconnects (evdev) is reported as a "Connection" warning on
the Dashboard, in the exported report and on exit. An unplug you made on
purpose, or a wireless keyboard going to sleep, looks the same, so the
finding is worded as a condition; resetting all tests (`R`) or starting the
auto test clears it. Only a device that keys were typed on counts: many
other devices have keyboard nodes (a YubiKey, gaming and Bluetooth mice, a
barcode scanner), and one of those going away is only mentioned in the
status line. Keys that are already down when evdev opens a keyboard (a key
jammed before launch, or held while a keyboard reconnects) are read from the
kernel and count as pressed from that moment.

## Reports

`Ctrl+E` (or `e` on the Dashboard, Auto and Help screens) saves two files in
the folder you started the program in:

- `keyboard_report_<date>_<time>Z.txt`, to read or to paste into a support
  ticket
- the same name with `.json`, for programs

Both say which keyboard was tested and how, which keys registered, did not
register or were not tested, what was found and what to do about it, and list
the numbers of all tests. Your user name, home folder and computer name are
left out. A Bluetooth keyboard named after you, as in "Kim's Magic Keyboard",
is listed as "Magic Keyboard". That does not work in every language, so check
the keyboard's name before you publish a report. An existing file is never
overwritten. When you quit, a summary is printed too: what was tested, skipped
or not reached, and the issues with their advice.

```json
{
  "schema_version": 2,
  "metadata": { "generated_at": "2026-12-26T00:21:22Z", "version": "0.1.0", "os": "linux", "duration_secs": 33.8 },
  "summary": {
    "result": "1 issue found: auto test complete, 65 keys registered",
    "total_events": 258,
    "max_rollover": 6,
    "estimated_polling_rate_hz": 100.0,
    "issues_detected": 1
  },
  "keyboard": {
    "input_source": "evdev (raw device)",
    "devices": [
      { "name": "Keychron V3", "connection": "USB", "vendor_id": "3434", "product_id": "0331", "presses": 129 }
    ],
    "layout": "ANSI (US)", "layout_source": "assumed", "size": "auto", "key_names": "US"
  },
  "auto_test": {
    "state": "complete",
    "steps": [ { "step": "Idle check", "outcome": "completed" }, ... ]
  },
  "keys": {
    "swept": true,
    "sections": [
      { "section": "Main block", "expected": true,
        "registered": [ { "code": 1, "name": "Escape" }, ... ],
        "missing": [], "unconfirmed": [ { "code": 126, "name": "RightMeta" } ],
        "not_tested": [], "not_checkable": [] },
      ...
    ],
    "other": [], "presses_approximate": false,
    "per_key": [ { "code": 18, "name": "E", "presses": 9, "longest_hold_ms": 1241, "bounces": 3 }, ... ]
  },
  "findings": [
    { "severity": "critical", "category": "Switch bounce", "title": "3 bounce(s) on 1 key(s)",
      "detail": "E (3 bounces)", "advice": "Contact bounce causes doubled characters. ...",
      "keys": [ { "code": 18, "name": "E" } ] },
    ...
  ],
  "tests": { "polling": [ { "label": "Est. Poll Rate", "value": "100 Hz (report every 10 ms)", "status": "info" }, ... ], ... }
}
```

`null` means that the input could not measure the value. Of the keys that did
not register, `missing` are those a finding names, `unconfirmed` those your
keyboard may not have, `not_tested` those nobody pressed as far as is known,
and `not_checkable` those the input never reports.

## Build Targets

```bash
make help          # Show all available targets

# Build
make release       # Optimized release binary (default)
make debug         # Debug binary with symbols
make release-full  # Build with virtual-send feature

# Test
make test          # Run tests and clippy
make check         # Check without building

# Distribution
make dist          # Create distribution package
make dist-windows  # Create Windows package
make dist-all      # Build all platforms

# Utilities
make run           # Build and run (debug)
make run-release   # Build and run (release)
make size          # Show binary size analysis
make fmt           # Format code
make doc           # Generate documentation
make clean         # Remove build artifacts
```

## Binary Size

The release binary is optimized for portability:

- **Size:** about 1.5 MB (stripped, LTO enabled)
- **Dependencies:** Only the C library every system has
- **Portability:** Single executable, runs from USB drive

## Platform Support

| Platform | Status | Notes |
|----------|--------|-------|
| Linux | Full support | Primary development platform. All tests, with evdev |
| Windows | Built and tested in CI | Reads the console: keys and releases, no switch bounce or polling rate |
| macOS | Built and tested in CI | Reads the terminal, see [Reading the keyboard](#reading-the-keyboard) |

## Contributing

1. Fork the repository
2. Create a feature branch (`git checkout -b feature/amazing-feature`)
3. Commit your changes (`git commit -m 'Add amazing feature'`)
4. Push to the branch (`git push origin feature/amazing-feature`)
5. Open a Pull Request

### Development

```bash
# Format code before committing
make fmt

# Run lints
cargo clippy --all-targets --all-features -- -D warnings

# Run tests
cargo test
```

## License

This project is licensed under the MIT License - see the [LICENSE](LICENSE.md) file for details.

## Acknowledgments

- [Ratatui](https://ratatui.rs/) - Terminal UI framework
- [Crossterm](https://crates.io/crates/crossterm) - Terminal manipulation
- [enigo](https://crates.io/crates/enigo) - Virtual key presses (`virtual-send` builds)

---

**Keyboard TestKit** - Diagnose your keyboard, anywhere.
