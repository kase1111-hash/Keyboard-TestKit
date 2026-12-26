//! What the measurements say about whole keyboards: key events as the kernel
//! would report them go through [`App`], and the findings and views are read
//! as the user sees them. Every fault has a healthy keyboard next to it that
//! comes close to looking the same.

use keyboard_testkit::config::Config;
use keyboard_testkit::keyboard::{KeyCode, KeyEvent, KeyEventType, KeyboardId, KeyboardUse, Link};
use keyboard_testkit::tests::{Finding, InputSource, ResultStatus, Severity, StepKind, TestResult};
use keyboard_testkit::ui::{App, AppView};
use std::time::{Duration, Instant};

/// Time in µs, key, whether it goes down.
type Ev = (u64, u16, bool);

/// One contact of `key`: down at `at` for `held` ms.
fn contact(key: u16, at: f64, held: f64) -> [Ev; 2] {
    let us = |ms: f64| (ms * 1000.0) as u64;
    [(us(at), key, true), (us(at + held), key, false)]
}

/// Contacts of `key`, each (ms down, ms up after it), from `at`.
fn contacts(key: u16, at: f64, list: &[(f64, f64)]) -> Vec<Ev> {
    let mut t = at;
    let mut events = Vec::new();
    for (held, up) in list {
        events.extend(contact(key, t, *held));
        t += held + up;
    }
    events
}

/// `keys` pressed 10 ms apart, held for `held` ms and let go one by one.
fn chord(keys: &[u16], held: f64) -> Vec<Ev> {
    let mut events: Vec<Ev> = keys
        .iter()
        .enumerate()
        .flat_map(|(i, k)| contact(*k, i as f64 * 10.0, held))
        .collect();
    events.sort();
    events
}

/// A keyboard with nothing pressed on it yet, read through evdev.
fn app() -> App {
    let mut app = App::new(Config::default());
    app.set_input_source(InputSource::Evdev);
    app
}

fn app_on(link: Link) -> App {
    let mut app = app();
    app.keyboards = vec![KeyboardUse {
        id: KeyboardId {
            name: "Test keyboard".into(),
            link,
            ..KeyboardId::default()
        },
        presses: 1,
    }];
    app
}

fn feed(app: &mut App, t0: Instant, events: &[Ev]) {
    let mut last = None;
    for (at, key, down) in events {
        let delta = last.map_or(0, |l| at - l);
        last = Some(*at);
        let kind = if *down {
            KeyEventType::Press
        } else {
            KeyEventType::Release
        };
        let when = t0 + Duration::from_micros(*at);
        app.process_event(&KeyEvent::new(KeyCode(*key), kind, when, delta));
    }
}

fn typed(mut events: Vec<Ev>) -> App {
    let mut app = app();
    events.sort();
    feed(&mut app, Instant::now(), &events);
    app.refresh_findings();
    app
}

fn finding<'a>(app: &'a App, category: &str) -> &'a Finding {
    app.findings
        .iter()
        .find(|f| f.category == category)
        .unwrap_or_else(|| panic!("no {category} in {:#?}", app.findings))
}

fn issues(app: &App) -> Vec<&Finding> {
    app.findings.iter().filter(|f| f.is_issue()).collect()
}

fn row(app: &mut App, view: AppView, label: &str) -> TestResult {
    app.view = view;
    let rows = app.current_results();
    rows.iter()
        .find(|r| r.label.trim() == label)
        .unwrap_or_else(|| panic!("no {label} in {rows:#?}"))
        .clone()
}

// ---------------------------------------------------------------------------
// Switch bounce
// ---------------------------------------------------------------------------

#[test]
fn keystrokes_a_firmware_makes_are_not_switch_bounce() {
    let vol_up = 115;
    let knob = |detent: f64, held: f64| contacts(vol_up, 0.0, &[(held, detent - held); 12]);
    let string = |keys: &[u16], held: f64, period: f64| -> Vec<Ev> {
        (0..2)
            .flat_map(|run| {
                keys.iter()
                    .enumerate()
                    .flat_map(move |(i, k)| {
                        contact(*k, run as f64 * 3000.0 + i as f64 * period, held)
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    };
    let hello = [35u16, 18, 38, 38, 24];
    let yubikey = [46u16, 46, 46, 46, 46, 20, 22, 47, 18, 18, 37];
    for (what, events) in [
        ("volume knob, 25 ms a detent", knob(25.0, 1.0)),
        ("volume knob, 35 ms a detent", knob(35.0, 10.0)),
        (
            "string macro 'hello', one report per event",
            string(&hello, 1.0, 2.0),
        ),
        ("macro with 15 ms delays", string(&hello, 15.0, 30.0)),
        // Now and then a report comes a poll late
        (
            "macro with 20 ms delays",
            contacts(38, 0.0, &[(19.0, 20.0), (21.0, 19.0), (20.0, 20.0)]),
        ),
        ("security key", string(&yubikey, 10.0, 20.0)),
    ] {
        let app = typed(events);
        assert!(issues(&app).is_empty(), "{what}: {:#?}", app.findings);
        assert_eq!(app.hold_release_test.total_bounces(), 0, "{what}");
    }

    // Space on a layer-tap key: the firmware sends the first tap once the
    // finger has let go, 1 ms long, and the finger is back 24-35 ms later
    for gap in [24.0, 35.0] {
        let app = typed(contacts(57, 0.0, &[(1.0, gap), (60.0, 600.0)].repeat(4)));
        assert!(issues(&app).is_empty(), "{gap}: {:#?}", app.findings);
    }
    // A contact that closes for a moment on the way down comes sooner
    let worn = typed(contacts(57, 0.0, &[(1.0, 6.0), (60.0, 600.0)].repeat(4)));
    assert_eq!(worn.hold_release_test.total_bounces(), 4);

    // The macro after every key was typed by hand is still no bounce, and a
    // volume key whose own switch chatters is
    let mut events = contacts(38, 0.0, &[(80.0, 500.0), (75.0, 500.0)]);
    events.extend(
        string(&hello, 1.0, 2.0)
            .iter()
            .map(|e| (e.0 + 2_000_000, e.1, e.2)),
    );
    assert!(issues(&typed(events)).is_empty());
    let worn = typed(contacts(
        vol_up,
        0.0,
        &[(80.0, 5.0), (4.0, 400.0), (3.0, 4.0), (90.0, 0.0)],
    ));
    let bounce = finding(&worn, "Switch bounce");
    assert_eq!(bounce.severity, Severity::Critical, "{bounce:?}");
}

#[test]
fn a_key_that_only_ever_makes_very_short_contacts_is_mentioned() {
    // A switch so worn that a press falls to pieces looks like a macro: not
    // judged, but not passed over in silence either
    let mut events = Vec::new();
    for tap in 0..4 {
        events.extend(contacts(
            18,
            tap as f64 * 400.0,
            &[(9.0, 6.0), (12.0, 4.0), (7.0, 0.0)],
        ));
    }
    let mut app = typed(events);
    assert!(issues(&app).is_empty(), "{:#?}", app.findings);
    let chatter = finding(&app, "Key chatter").clone();
    assert_eq!(chatter.severity, Severity::Info);
    assert!(chatter.detail.contains("E (8"), "{chatter:?}");
    assert!(row(&mut app, AppView::HoldRelease, "Not judged")
        .value
        .contains('E'));
}

#[test]
fn chatter_well_after_the_release_is_found() {
    // Every press of E is doubled by a 5 ms contact
    for gap in [12.0, 22.0, 30.0, 45.0] {
        let app = typed(contacts(18, 0.0, &[(85.0, gap), (5.0, 300.0)].repeat(20)));
        assert_eq!(app.hold_release_test.total_bounces(), 20, "{gap} ms");
        let bounce = finding(&app, "Switch bounce");
        assert_eq!(bounce.severity, Severity::Critical, "{gap} ms");
    }
}

#[test]
fn quick_fingers_are_not_chatter() {
    for (what, list) in [
        // Two fingers drumming one key, light and fast
        ("drumming", vec![(25.0, 35.0); 40]),
        // A magnetic switch with rapid trigger, tapped as fast as it goes
        (
            "rapid trigger",
            [(31.0, 14.0), (36.0, 19.0), (44.0, 25.0)].repeat(12),
        ),
        // A second tap that only brushes the key
        ("grazed second tap", [(70.0, 55.0), (14.0, 400.0)].repeat(5)),
        ("grazed key", [(70.0, 90.0), (6.0, 400.0)].repeat(5)),
    ] {
        let app = typed(contacts(17, 0.0, &list));
        assert!(issues(&app).is_empty(), "{what}: {:#?}", app.findings);
    }
}

#[test]
fn rapid_trigger_letting_go_under_a_finger_is_not_called_a_worn_switch() {
    // W held for 3 s on a hall-effect board while the finger eases off by a
    // hair three times
    let eased = [(900.0, 6.0), (794.0, 9.0), (691.0, 12.0), (588.0, 0.0)];
    let mut app = typed(contacts(17, 0.0, &eased));
    let bounce = finding(&app, "Switch bounce").clone();
    assert_eq!(bounce.severity, Severity::Warning, "{bounce:?}");
    assert!(bounce.advice.contains("rapid trigger"), "{bounce:?}");
    let shown = row(&mut app, AppView::HoldRelease, "Bounces Detected");
    assert_eq!(shown.status, ResultStatus::Warning);

    // A laptop's own keyboard has no such switches: there it is the contact
    let mut laptop = app_on(Link::Internal);
    laptop.note_radio_free_keys(&[KeyCode(17)]);
    feed(&mut laptop, Instant::now(), &contacts(17, 0.0, &eased));
    laptop.refresh_findings();
    let bounce = finding(&laptop, "Switch bounce");
    assert_eq!(bounce.severity, Severity::Critical, "{bounce:?}");
    assert!(!bounce.advice.contains("rapid trigger"), "{bounce:?}");
}

// ---------------------------------------------------------------------------
// The auto test, run in simulated time
// ---------------------------------------------------------------------------

struct Run {
    app: App,
    t0: Instant,
    /// Now, in µs since `t0`
    now: u64,
}

impl Run {
    fn new() -> Self {
        let mut app = app();
        app.start_auto_test();
        Run {
            app,
            t0: Instant::now(),
            now: 0,
        }
    }

    fn step(&mut self) -> Option<StepKind> {
        let at = self.t0 + Duration::from_micros(self.now);
        self.app.auto_test.tick_at(at);
        self.app.auto_test.current_step()
    }

    fn wait(&mut self, ms: u64) {
        for _ in 0..ms / 10 {
            self.now += 10_000;
            self.step();
        }
    }

    fn play(&mut self, mut events: Vec<Ev>) {
        events.sort();
        let base = self.now;
        for (at, key, down) in events {
            while self.now + 10_000 < base + at {
                self.wait(10);
            }
            self.now = base + at;
            self.step();
            feed(&mut self.app, self.t0, &[(self.now, key, down)]);
            self.step();
        }
    }

    /// Past the idle check, then tap `keys` once each; `slow` is a key that
    /// takes that many ms to come up.
    fn sweep(mut self, keys: &[u16], slow: Option<(u16, f64)>) -> Self {
        self.wait(3100);
        assert_eq!(self.step(), Some(StepKind::Sweep));
        let mut events = Vec::new();
        for (i, k) in keys.iter().enumerate() {
            let held = slow.filter(|s| s.0 == *k).map_or(90.0, |s| s.1);
            events.extend(contact(*k, 50.0 + i as f64 * 250.0, held));
        }
        self.play(events);
        while self.step() == Some(StepKind::Sweep) {
            self.wait(1000);
        }
        assert_eq!(self.step(), Some(StepKind::Hold));
        self
    }

    /// Every key of a full-size keyboard, then hold Space.
    fn at_rollover() -> Self {
        let mut run = Self::new();
        let keys: Vec<u16> = run.app.auto_test.plan_keys().iter().map(|k| k.0).collect();
        run = run.sweep(&keys, None);
        run.play(contact(57, 300.0, 1100.0).to_vec());
        run.wait(300);
        assert_eq!(run.step(), Some(StepKind::Rollover));
        run
    }

    /// Let the steps run out, tapping J when asked to.
    fn finish(mut self) -> App {
        while self.step().is_some_and(|s| s != StepKind::RapidTap) {
            self.wait(100);
        }
        if self.step().is_some() {
            self.play(contacts(36, 500.0, &[(70.0, 85.0); 32]));
        }
        while self.step().is_some() {
            self.wait(100);
        }
        self.app.refresh_findings();
        self.app
    }

    fn instruction(&mut self) -> String {
        row(&mut self.app, AppView::AutoTest, "Do this").value
    }
}

const QWEASD: [u16; 6] = [16, 17, 18, 30, 31, 32];
const HOME_ROW: [u16; 7] = [30, 31, 32, 33, 36, 37, 38];
const TEN: [u16; 10] = [16, 17, 18, 30, 31, 32, 36, 37, 38, 57];

/// The Rollover finding after `attempts`, each a chord of the keys that
/// registered.
fn rollover_after(attempts: &[&[u16]]) -> (Finding, App) {
    let mut run = Run::at_rollover();
    for keys in attempts {
        run.play(chord(keys, 1500.0));
        run.wait(600);
    }
    let app = run.finish();
    (finding(&app, "Rollover").clone(), app)
}

#[test]
fn the_rollover_step_asks_for_keys_that_can_block_each_other() {
    let mut run = Run::at_rollover();
    let asked = run.instruction();
    assert!(asked.contains("Q, W, E, A, S and D"), "{asked}");
}

#[test]
fn modifiers_do_not_pass_the_rollover_step() {
    // A 3-key keyboard: three of six letters register, and both Shifts and
    // Ctrl, which every keyboard reports apart
    let mut run = Run::at_rollover();
    run.play(chord(&[42, 54, 29, 30, 31, 32], 1500.0));
    run.wait(5000);
    assert_eq!(run.step(), Some(StepKind::Rollover));
    let keys = row(&mut run.app, AppView::AutoTest, "Keys held").value;
    assert!(keys.starts_with("0 now, most 3"), "{keys}");
    let app = run.finish();
    let f = finding(&app, "Rollover");
    assert_eq!(f.severity, Severity::Warning);
    assert!(f.title.contains('3') && !f.title.contains('6'), "{f:?}");
    assert!(f.detail.contains("A, S, D"), "{f:?}");
    assert!(f.detail.contains("3 modifier"), "{f:?}");
}

#[test]
fn keys_of_one_row_do_not_prove_that_nothing_is_blocked() {
    // A 2-key-rollover membrane registers a whole row at once
    let (f, _) = rollover_after(&[&HOME_ROW]);
    assert!(!f.title.contains("OK"), "{f:?}");
    assert_eq!(f.severity, Severity::Info, "{f:?}");
    assert!(f.detail.contains("A, S, D, F, J, K, L"), "{f:?}");
    assert!(f.advice.contains("Q, W, E, A, S and D"), "{f:?}");
}

#[test]
fn a_keyboard_that_blocks_the_keys_asked_for_is_not_passed_by_an_easier_chord() {
    // The user holds Q W E A S D as asked and only the upper row registers,
    // then mashes the home row
    let (f, _) = rollover_after(&[&QWEASD[..3], &HOME_ROW]);
    assert_eq!(f.severity, Severity::Warning, "{f:?}");
    assert!(f.title.contains("A, S, D"), "{f:?}");
    assert!(f.advice.contains("If you held"), "{f:?}");
    // On a good keyboard a first try with three fingers is forgiven once
    // keys that can block each other register together
    for good in [&QWEASD[..], &TEN] {
        let (f, app) = rollover_after(&[&QWEASD[..3], good]);
        assert_eq!(f.severity, Severity::Info, "{f:?}");
        assert!(issues(&app).is_empty(), "{:#?}", app.findings);
    }
}

#[test]
fn the_count_says_whether_it_is_the_keyboards_limit() {
    let (six, _) = rollover_after(&[&QWEASD]);
    assert_eq!(six.severity, Severity::Info);
    assert!(six.title.contains("6 keys"), "{six:?}");
    assert!(six.advice.contains("6-key limit"), "{six:?}");
    assert!(six.advice.contains("NKRO"), "{six:?}");
    let (ten, _) = rollover_after(&[&TEN]);
    assert!(ten.title.contains("10 keys"), "{ten:?}");
    assert!(!ten.advice.contains("6-key limit"), "{ten:?}");
    // Seven fingers do not make a "7KRO" keyboard
    let mut app = typed(chord(&[QWEASD.as_slice(), &[36]].concat(), 500.0));
    let shown = row(&mut app, AppView::Rollover, "Max Rollover");
    assert!(!shown.value.contains("7KRO"), "{shown:?}");
}

#[test]
fn a_second_attempt_still_counts_as_rollover() {
    let (f, app) = rollover_after(&[&QWEASD, &TEN]);
    assert!(f.title.contains("10 keys"), "{f:?}");
    let tap = finding(&app, "Rapid tap");
    assert!(tap.title.starts_with("32 presses"), "{tap:?}");
    assert!(tap.detail.contains('J'), "{tap:?}");
}

#[test]
fn a_contact_dropping_out_in_the_hold_step_is_reported() {
    let at_hold = || {
        let run = Run::new();
        let keys: Vec<u16> = run.app.auto_test.plan_keys().iter().map(|k| k.0).collect();
        run.sweep(&keys, None)
    };
    // W is held for 1.2 s and drops out for a moment every time
    for (before, gap) in [(300.0, 25.0), (550.0, 40.0), (900.0, 25.0), (900.0, 60.0)] {
        let mut run = at_hold();
        for _ in 0..3 {
            run.play(contacts(17, 300.0, &[(before, gap), (600.0, 0.0)]));
            run.wait(500);
        }
        let app = run.finish();
        let hold = finding(&app, "Hold/release");
        assert_eq!(hold.severity, Severity::Warning, "{before} {gap}: {hold:?}");
        assert!(hold.title.contains('W'), "{hold:?}");
        assert!(hold.advice.starts_with("If you"), "{hold:?}");
    }
    // Healthy: tapping instead of holding, or letting go and starting over
    for list in [
        vec![(60.0, 60.0); 12],
        vec![(600.0, 120.0), (1000.0, 0.0)],
        vec![(1000.0, 130.0), (1000.0, 0.0)],
    ] {
        let mut run = at_hold();
        run.play(contacts(17, 300.0, &list));
        run.wait(400);
        let app = run.finish();
        assert!(!app
            .findings
            .iter()
            .any(|f| f.category == "Hold/release" && f.is_issue()));
    }
}

#[test]
fn a_key_that_is_slow_to_come_up_in_the_sweep_is_named() {
    let run = Run::new();
    let keys: Vec<u16> = run.app.auto_test.plan_keys().iter().map(|k| k.0).collect();
    let app = run.sweep(&keys, Some((33, 1600.0))).finish();
    let slow = finding(&app, "Slow release");
    // Once may be a finger resting on the key
    assert_eq!(slow.severity, Severity::Info);
    assert!(slow.detail.starts_with("F (1.6 s"), "{slow:?}");

    // Every time it is tapped: something to look at
    let mut again = keys.clone();
    again.insert(40, 33);
    let app = Run::new().sweep(&again, Some((33, 1600.0))).finish();
    let slow = finding(&app, "Slow release");
    assert_eq!(slow.severity, Severity::Warning, "{slow:?}");

    // A finger that rested on F once and tapped it the next time, a slow
    // typist, and modifiers are no slow keys
    let mut run = Run::new();
    run.wait(3100);
    run.play(contact(33, 0.0, 1600.0).to_vec());
    let app = run.sweep_on(&keys).finish();
    assert!(!app.findings.iter().any(|f| f.category == "Slow release"));
    let app = Run::new().sweep(&keys, Some((33, 380.0))).finish();
    assert!(!app.findings.iter().any(|f| f.category == "Slow release"));
    let app = Run::new().sweep(&keys, Some((42, 1600.0))).finish();
    assert!(!app.findings.iter().any(|f| f.category == "Slow release"));
}

impl Run {
    /// The sweep, from inside it.
    fn sweep_on(mut self, keys: &[u16]) -> Self {
        let events = keys
            .iter()
            .enumerate()
            .flat_map(|(i, k)| contact(*k, 50.0 + i as f64 * 250.0, 90.0))
            .collect();
        self.play(events);
        while self.step() == Some(StepKind::Sweep) {
            self.wait(1000);
        }
        self
    }
}

#[test]
fn taps_that_did_not_register_can_be_noticed() {
    let app = Run::at_rollover().finish();
    let tap = finding(&app, "Rapid tap");
    assert!(tap.detail.contains('J'), "{tap:?}");
    assert!(tap.advice.contains("more"), "{tap:?}");
}

#[test]
fn healthy_pads_without_letters_pass_the_whole_run() {
    // NumLock / * - 7 8 9 + 4 5 6 1 2 3 Enter 0 .
    let numpad = [
        69u16, 98, 55, 74, 71, 72, 73, 78, 75, 76, 77, 79, 80, 81, 96, 82, 83,
    ];
    let macro_pad = [183u16, 184, 185, 186];
    for (keys, held) in [
        (&numpad[..], &[75u16, 76, 77, 79, 80, 81][..]),
        (&macro_pad, &macro_pad),
    ] {
        let mut run = Run::new().sweep(keys, None);
        let hold = run.instruction();
        assert!(!hold.contains("letter"), "{hold}");
        run.play(contact(keys[3], 300.0, 1100.0).to_vec());
        run.wait(300);
        assert_eq!(run.step(), Some(StepKind::Rollover));
        let asked = run.instruction();
        assert!(!asked.contains("letter") && !asked.contains('Q'), "{asked}");
        run.play(chord(held, 1000.0));
        run.wait(5000);
        assert_eq!(run.step(), Some(StepKind::RapidTap), "{held:?}");
        let app = run.finish();
        let steps = ["Hold/release", "Rollover", "Rapid tap", "Slow release"];
        let blamed = issues(&app)
            .into_iter()
            .find(|f| steps.contains(&f.category));
        assert_eq!(blamed, None);
        assert!(finding(&app, "Rollover").title.starts_with("Rollover OK"));
    }
}

// ---------------------------------------------------------------------------
// Polling rate and averages
// ---------------------------------------------------------------------------

/// A small deterministic random generator (xorshift).
struct Rng(u64);

impl Rng {
    fn range(&mut self, from: u64, to: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        from + (self.0 >> 8) % (to - from)
    }
}

/// 30 taps of J on a keyboard whose events arrive every `period` µs (0: when
/// they happen), up to 80 µs late, and some reports `late` µs late.
fn taps_every(period: u64, late: Option<(u64, u64)>, seed: u64) -> Vec<Ev> {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut t = 100_000u64;
    let mut events = Vec::new();
    for _ in 0..30 {
        for (down, from, to) in [(true, 45_000, 95_000), (false, 60_000, 95_000)] {
            let mut at = if period == 0 {
                t
            } else {
                t.div_ceil(period) * period
            };
            at += rng.range(0, 80);
            if let Some((percent, by)) = late {
                if rng.range(0, 100) < percent {
                    at += rng.range(0, by);
                }
            }
            events.push((at, 36, down));
            t += rng.range(from, to);
        }
    }
    events
}

#[test]
fn the_report_interval_that_is_there_is_shown() {
    for (period, shown) in [
        (1_000, "1000 Hz"),
        (2_000, "500 Hz"),
        (4_000, "250 Hz"),
        (5_000, "200 Hz"),
        (8_000, "125 Hz"),
        (10_000, "100 Hz"),
        (16_000, "62.5 Hz"),
    ] {
        for seed in 1..=10 {
            let mut app = app_on(Link::Usb);
            feed(&mut app, Instant::now(), &taps_every(period, None, seed));
            app.refresh_findings();
            let rate = row(&mut app, AppView::PollingRate, "Est. Poll Rate");
            assert!(rate.value.starts_with(shown), "{period} #{seed}: {rate:?}");
            assert!(finding(&app, "Polling rate").title.contains(shown));
        }
    }
}

#[test]
fn late_reports_do_not_make_a_slow_keyboard_fast() {
    for (link, period) in [
        (Link::Bluetooth, 10_000),
        (Link::Bluetooth, 20_000),
        (Link::Bluetooth, 30_000),
        (Link::Usb, 10_000),
        (Link::Usb, 8_000),
    ] {
        for seed in 1..=40 {
            let mut app = app_on(link);
            feed(
                &mut app,
                Instant::now(),
                &taps_every(period, Some((4, 5_000)), seed),
            );
            app.refresh_findings();
            let rate = app.polling_test.estimated_poll_rate_hz();
            let true_rate = 1e6 / period as f64;
            assert!(
                rate.is_none_or(|hz| hz <= true_rate),
                "{link:?} {period} #{seed}: {rate:?}"
            );
        }
    }
}

#[test]
fn the_polling_answer_fits_the_connection() {
    // (connection, interval, what must be said, what must not)
    for (link, period, says, not) in [
        (Link::Bluetooth, 15_000, "15 ms", "Hz"),
        (Link::Bluetooth, 0, "Bluetooth", "Hz"),
        (Link::Internal, 10_000, "10 ms", "USB default"),
        (Link::Internal, 8_000, "8 ms", "125 Hz"),
        (Link::Internal, 0, "built-in", "Hz"),
        (Link::Usb, 250, "1000 Hz or faster", "Bluetooth"),
        (Link::Receiver, 8_000, "receiver", "Bluetooth"),
        (Link::Virtual, 8_000, "remapper", "Hz"),
    ] {
        let mut app = app_on(link);
        feed(&mut app, Instant::now(), &taps_every(period, None, 7));
        app.refresh_findings();
        let f = finding(&app, "Polling rate").clone();
        let view = row(&mut app, AppView::PollingRate, "Est. Poll Rate").value;
        let text = format!("{view} | {} | {} | {}", f.title, f.detail, f.advice);
        assert!(text.contains(says), "{link:?} {period}: {text}");
        assert!(!text.contains(not), "{link:?} {period}: {text}");
        assert_eq!(f.severity, Severity::Info);
        let rate = app.generate_report().summary.estimated_polling_rate_hz;
        let has_rate = link == Link::Receiver;
        assert_eq!(rate.is_some(), has_rate, "{link:?} {period}: {rate:?}");
    }
}

#[test]
fn averages_describe_what_was_typed() {
    // Five presses a second, every key down for 80 ms
    let mut events = Vec::new();
    for i in 0..50u16 {
        events.extend(contact(30 + i % 8, f64::from(i) * 200.0, 80.0));
    }
    // and one more that is still down
    events.push((10_000_000, 30, true));
    let mut app = typed(events);
    let rate = row(&mut app, AppView::PollingRate, "Avg Key Rate");
    assert!(rate.value.starts_with("5.0 keys/s"), "{rate:?}");
    app.view = AppView::PollingRate;
    assert!(!app.current_results().iter().any(|r| r.value == "100.00 ms"));
    let hold = row(&mut app, AppView::HoldRelease, "Avg Hold Time");
    assert_eq!(hold.value, "80.0 ms");
    // The first key of a session has no gap before it
    let shortest = row(&mut app, AppView::Latency, "Shortest Gap");
    assert_eq!(shortest.value, "120.00 ms");

    let mut app = typed(vec![(0, 30, true)]);
    app.view = AppView::HoldRelease;
    assert!(!app
        .current_results()
        .iter()
        .any(|r| r.label == "Avg Hold Time"));
    assert_eq!(row(&mut app, AppView::Latency, "Samples").value, "0");
}
