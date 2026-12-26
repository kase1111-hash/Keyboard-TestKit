//! The exported report as a record of the test: what was tested, on which
//! keyboard, and what was found, in the JSON and in the text file next to it.

use keyboard_testkit::keyboard::{KeyCode, KeyEvent, KeyEventType, KeyboardId, KeyboardUse, Link};
use keyboard_testkit::tests::{InputSource, IDLE_DURATION};
use keyboard_testkit::ui::{App, AppView};
use serde_json::Value;
use std::time::{Duration, Instant};

fn event(key: u16, kind: KeyEventType, at: Instant) -> KeyEvent {
    KeyEvent::new(KeyCode(key), kind, at, 100_000)
}

fn tap_at(app: &mut App, key: u16, at: Instant) {
    app.process_event(&event(key, KeyEventType::Press, at));
    app.process_event(&event(
        key,
        KeyEventType::Release,
        at + Duration::from_millis(60),
    ));
}

/// The main block of an ANSI keyboard.
const MAIN: [u16; 62] = [
    1, 41, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 43, 58, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 28, 42, 44, 45, 46, 47, 48, 49, 50,
    51, 52, 53, 54, 29, 125, 56, 57, 100, 126, 127, 97,
];

fn evdev_app() -> App {
    let mut config = keyboard_testkit::Config::default();
    config.keyboard.layout = keyboard_testkit::keyboard::LayoutChoice::Ansi;
    config.keyboard.legends = "us".into();
    let mut app = App::new(config);
    app.set_input_source(InputSource::Evdev);
    app
}

/// Run the auto test with a sweep over [`MAIN`] in which the keys `dead`
/// never register, and skip the steps after it.
fn run_with_dead_keys(app: &mut App, dead: &[u16]) {
    app.start_auto_test();
    let mut now = Instant::now() + IDLE_DURATION;
    app.auto_test.tick_at(now);
    for key in MAIN.iter().filter(|k| !dead.contains(k)) {
        now += Duration::from_millis(100);
        tap_at(app, *key, now);
    }
    now += Duration::from_secs(300);
    app.auto_test.tick_at(now);
    // The keyboard still works in the next step, so it did not lose its
    // connection in the sweep
    tap_at(app, 58, now + Duration::from_secs(1));
    while app.auto_test_running() {
        app.skip_auto_step();
    }
    app.refresh_findings();
}

fn json(app: &App) -> Value {
    serde_json::from_str(&app.generate_report().to_json().unwrap()).unwrap()
}

fn names(keys: &Value) -> Vec<&str> {
    keys.as_array()
        .unwrap_or_else(|| panic!("no key list: {keys}"))
        .iter()
        .map(|k| k["name"].as_str().unwrap())
        .collect()
}

#[test]
fn the_report_says_when_it_was_made_in_a_form_programs_parse() {
    let report = json(&evdev_app());
    let at = report["metadata"]["generated_at"].as_str().unwrap();
    let shape: String = at
        .chars()
        .map(|c| if c.is_ascii_digit() { '0' } else { c })
        .collect();
    assert_eq!(shape, "0000-00-00T00:00:00Z", "{at}");
    assert!(report["schema_version"].as_u64().is_some_and(|v| v >= 2));
}

#[test]
fn the_report_names_the_keyboard_and_what_was_assumed_about_it() {
    let mut app = evdev_app();
    let used = |name: &str, link, vendor, product, presses| KeyboardUse {
        id: KeyboardId {
            name: name.into(),
            link,
            vendor,
            product,
        },
        presses,
    };
    app.keyboards = vec![
        used("AT Translated Set 2 keyboard", Link::Internal, 0, 0, 2),
        used("Keychron V3", Link::Usb, 0x3434, 0x0331, 187),
    ];
    let keyboard = &json(&app)["keyboard"];
    assert_eq!(keyboard["input_source"], "evdev (raw device)");
    assert_eq!(keyboard["layout"], "ANSI (US)");
    assert_eq!(keyboard["size"], "auto");
    // The one most keys came from first
    let devices = keyboard["devices"].as_array().unwrap();
    assert_eq!(devices[0]["name"], "Keychron V3");
    assert_eq!(devices[0]["connection"], "USB");
    assert_eq!(devices[0]["vendor_id"], "3434");
    assert_eq!(devices[0]["product_id"], "0331");
    assert_eq!(devices[1]["vendor_id"], Value::Null);
    assert!(app
        .generate_report()
        .to_text()
        .contains("Keychron V3 (USB, 3434:0331)"));

    // Nothing is made up where the source does not say
    app.set_input_source(InputSource::TerminalPressOnly);
    app.keyboards.clear();
    let text = app.generate_report().to_text();
    assert!(text.contains("Keyboard: not identified"), "{text}");
}

#[test]
fn dead_keys_are_in_the_report_with_their_section_and_advice() {
    let mut app = evdev_app();
    // More keys than fit any short list
    let dead: Vec<u16> = (16..=27).chain([30, 31, 32]).collect();
    run_with_dead_keys(&mut app, &dead);
    let report = json(&app);

    let finding = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["category"] == "Dead keys")
        .expect("dead key finding");
    assert_eq!(finding["severity"], "critical");
    assert!(!finding["advice"].as_str().unwrap().is_empty());
    assert_eq!(finding["keys"].as_array().unwrap().len(), dead.len());
    assert_eq!(finding["keys"][0]["code"], 16);
    assert_eq!(finding["keys"][0]["name"], "Q");

    let sections = report["keys"]["sections"].as_array().unwrap();
    let main = &sections[0];
    assert_eq!(main["section"], "Main block");
    assert_eq!(names(&main["missing"]).len(), dead.len());
    assert!(names(&main["missing"]).contains(&"RightBracket"));
    assert_eq!(names(&main["registered"]).len(), MAIN.len() - dead.len());
    // Sections nobody touched are not passed over
    let numpad = sections.iter().find(|s| s["section"] == "Numpad").unwrap();
    assert!(names(&numpad["registered"]).is_empty());
    assert_eq!(numpad["not_tested"].as_array().unwrap().len(), 17);

    // How each step went
    assert_eq!(report["auto_test"]["state"], "complete");
    let outcome = |step: &str| {
        report["auto_test"]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["step"] == step)
            .map(|s| s["outcome"].as_str().unwrap().to_string())
    };
    assert_eq!(outcome("Key sweep").as_deref(), Some("timed_out"));
    assert_eq!(outcome("Rollover").as_deref(), Some("skipped"));

    // The other formats carry the same
    let r = app.generate_report();
    for text in [r.to_text(), r.to_markdown(), r.to_csv()] {
        for expected in ["RightBracket", "Numpad", "skipped", "replace the switch"] {
            assert!(text.contains(expected), "no '{expected}' in:\n{text}");
        }
    }
}

#[test]
fn a_report_without_an_auto_test_does_not_pass_the_keys() {
    let mut app = evdev_app();
    let now = Instant::now();
    for (i, key) in [30u16, 31, 32].into_iter().enumerate() {
        tap_at(&mut app, key, now + Duration::from_millis(i as u64 * 200));
    }
    app.refresh_findings();
    let report = json(&app);
    assert_eq!(report["auto_test"]["state"], "not_run");
    let main = &report["keys"]["sections"][0];
    assert_eq!(names(&main["registered"]), ["A", "S", "D"]);
    assert!(names(&main["missing"]).is_empty());
    assert_eq!(main["not_tested"].as_array().unwrap().len(), MAIN.len() - 3);
    // Per-key numbers
    let a = &report["keys"]["per_key"][0];
    assert_eq!(a["name"], "A");
    assert_eq!(a["presses"], 1);
    assert_eq!(a["longest_hold_ms"], 60);
    assert_eq!(a["bounces"], 0);
    let verdict = report["summary"]["result"].as_str().unwrap();
    assert!(verdict.contains("auto test was not run"), "{verdict}");
}

#[test]
fn what_the_input_cannot_measure_is_null_in_the_report() {
    let mut app = evdev_app();
    app.set_input_source(InputSource::TerminalPressOnly);
    tap_at(&mut app, 30, Instant::now());
    let report = json(&app);
    let a = &report["keys"]["per_key"][0];
    assert_eq!(a["bounces"], Value::Null);
    assert_eq!(a["longest_hold_ms"], Value::Null);
    let main = &report["keys"]["sections"][0];
    assert!(names(&main["not_checkable"]).contains(&"LeftShift"));
}

#[test]
fn explanations_stay_out_of_the_measurements() {
    for source in [
        InputSource::Evdev,
        InputSource::TerminalWithRelease,
        InputSource::TerminalPressOnly,
    ] {
        let mut app = evdev_app();
        app.set_input_source(source);
        let now = Instant::now();
        // Three keys held, two of them with Ctrl: the views show all they have
        for (i, key) in [29u16, 46, 47].into_iter().enumerate() {
            app.process_event(&event(
                key,
                KeyEventType::Press,
                now + Duration::from_millis(i as u64 * 30),
            ));
        }
        let report = json(&app);
        for (test, rows) in report["tests"].as_object().unwrap() {
            for row in rows.as_array().unwrap() {
                let label = row["label"].as_str().unwrap();
                let value = row["value"].as_str().unwrap();
                let context = format!("{source:?} {test}: {row}");
                assert!(!label.trim().is_empty(), "{context}");
                assert!(!value.trim().is_empty(), "{context}");
                assert!(
                    !label.starts_with("---") && !label.starts_with("==="),
                    "{context}"
                );
                // The first half of a sentence that goes on in the next row
                assert!(
                    !value.ends_with([';', ',']) && !label.ends_with('?'),
                    "{context}"
                );
                for help in ["What This Measures", "Look for", "Ctrl+Q", "[a]"] {
                    assert!(!label.contains(help) && !value.contains(help), "{context}");
                }
            }
        }
        // What was measured is still there
        let text = report["tests"].to_string();
        for label in ["Est. Poll Rate", "Stuck Keys", "Max Rollover"] {
            assert!(text.contains(label), "{source:?}: {label}");
        }
    }
}

#[test]
fn every_faulty_key_is_named_however_many_there_are() {
    let mut app = evdev_app();
    let keys: Vec<u16> = (16..=27).collect();
    let now = Instant::now();
    for (i, key) in keys.iter().enumerate() {
        // Each key fires twice, twice over
        for n in 0..2 {
            let at = now + Duration::from_millis(i as u64 * 1000 + n * 400);
            let ms = Duration::from_millis;
            app.process_event(&event(*key, KeyEventType::Press, at));
            app.process_event(&event(*key, KeyEventType::Release, at + ms(80)));
            app.process_event(&event(*key, KeyEventType::Press, at + ms(83)));
            app.process_event(&event(*key, KeyEventType::Release, at + ms(86)));
        }
    }
    app.refresh_findings();
    let bounce = app
        .findings
        .iter()
        .find(|f| f.category == "Switch bounce")
        .expect("bounce finding");
    assert!(bounce.detail.contains("RightBracket"), "{}", bounce.detail);
    assert_eq!(bounce.keys.len(), keys.len());
    app.view = AppView::HoldRelease;
    assert!(app
        .current_results()
        .iter()
        .any(|r| r.label.trim() == "RightBracket"));

    // The same for keys that stay down
    let mut app = evdev_app();
    let long_ago = now - Duration::from_secs(60);
    for key in &keys {
        app.process_event(&event(*key, KeyEventType::Press, long_ago));
    }
    app.refresh_findings();
    let stuck = app
        .findings
        .iter()
        .find(|f| f.category == "Stuck key")
        .expect("stuck key finding");
    assert!(stuck.detail.contains("RightBracket"), "{}", stuck.detail);
    assert_eq!(stuck.keys.len(), keys.len());
}

#[test]
fn nothing_in_the_report_says_whose_it_is() {
    let mut app = evdev_app();
    let id = KeyboardId {
        name: "Kim's Magic Keyboard".into(),
        link: Link::Bluetooth,
        ..KeyboardId::default()
    };
    app.keyboards = vec![KeyboardUse { id, presses: 3 }];
    app.set_config_load(&keyboard_testkit::ConfigLoad {
        path: Some("/home/kim/.config/keyboard-testkit/config.toml".into()),
        error: Some("/home/kim/.config/keyboard-testkit/config.toml: no".into()),
        ..Default::default()
    });
    app.keyboard_disconnected("Kim's Magic Keyboard");
    let report = app.generate_report();
    for text in [
        report.to_json().unwrap(),
        report.to_text(),
        report.to_markdown(),
        report.to_csv(),
    ] {
        assert!(text.contains("Magic Keyboard"), "{text}");
        assert!(text.contains("disconnected 1 time"), "{text}");
        assert!(!text.to_lowercase().contains("kim"), "{text}");
    }
}

#[test]
fn the_export_writes_a_readable_copy_and_remembers_where() {
    let mut app = evdev_app();
    tap_at(&mut app, 30, Instant::now());
    let json =
        std::env::temp_dir().join(format!("keyboard-testkit-copy-{}.json", std::process::id()));
    let text = json.with_extension("txt");
    app.export_report(&json.to_string_lossy()).unwrap();
    assert_eq!(app.saved_reports(), std::slice::from_ref(&text));
    // A second export does not write over the first
    assert!(app.export_report(&json.to_string_lossy()).is_err());
    assert_eq!(app.saved_reports().len(), 1);
    let written = std::fs::read_to_string(&text);
    let _ = std::fs::remove_file(&json);
    let _ = std::fs::remove_file(&text);
    assert!(written.unwrap().starts_with("KEYBOARD TESTKIT REPORT"));
}

#[test]
fn a_key_that_registers_after_the_sweep_is_not_reported_dead() {
    // Space was passed over in the sweep, then used for the Hold step
    let mut app = evdev_app();
    run_with_dead_keys(&mut app, &[48, 57]);
    let dead = |app: &App| {
        let missing = &json(app)["keys"]["sections"][0]["missing"];
        names(missing).join(" ")
    };
    assert_eq!(dead(&app), "B Space");
    tap_at(&mut app, 57, Instant::now());
    app.refresh_findings();
    assert_eq!(dead(&app), "B", "{:?}", app.findings);
    let finding = app.findings.iter().find(|f| f.category == "Dead keys");
    assert_eq!(finding.unwrap().detail, "Keys: B");
}

#[test]
fn half_a_keyboard_is_reported_by_the_keys_that_were_pressed() {
    let mut config = keyboard_testkit::Config::default();
    config.keyboard.size = keyboard_testkit::keyboard::FormFactor::Pad;
    let mut app = App::new(config);
    app.set_input_source(InputSource::Evdev);
    // The right half
    let left: Vec<u16> = (1..=6)
        .chain(15..=20)
        .chain(30..=34)
        .chain(44..=47)
        .collect();
    run_with_dead_keys(&mut app, &left);
    let issues = app.findings.iter().filter(|f| f.is_issue());
    assert_eq!(issues.count(), 0, "{:?}", app.findings);
    let report = json(&app);
    assert_eq!(report["keyboard"]["size"], "pad");
    assert_eq!(report["summary"]["issues_detected"], 0);
    let keys = names(&report["keys"]["other"]).len();
    assert_eq!(keys, MAIN.len() - left.len());
    let text = app.generate_report().to_text();
    assert!(text.contains("Keys: registered: "), "{text}");
    assert!(!text.contains("Other keys"), "{text}");
    assert!(text.contains(&format!("{keys} key(s) checked in the sweep")));
    assert!(app
        .auto_test
        .clean_run_summary()
        .contains(&format!("{keys} keys")));
}

#[test]
fn the_keys_of_a_pad_are_listed_without_those_of_the_keyboard_beside_it() {
    let mut config = keyboard_testkit::Config::default();
    config.keyboard.size = keyboard_testkit::keyboard::FormFactor::Pad;
    let mut app = App::new(config);
    app.set_input_source(InputSource::Evdev);
    app.start_auto_test();
    let mut now = Instant::now() + IDLE_DURATION;
    app.auto_test.tick_at(now);
    // F13-F15, a key that sends Win+D, then Ctrl+N on the other keyboard
    for key in [183, 184, 185] {
        now += Duration::from_millis(300);
        tap_at(&mut app, key, now);
    }
    now += Duration::from_millis(300);
    for (key, kind, after) in [
        (125, KeyEventType::Press, 0),
        (32, KeyEventType::Press, 1),
        (32, KeyEventType::Release, 80),
        (125, KeyEventType::Release, 81),
        (29, KeyEventType::Press, 700),
        (49, KeyEventType::Press, 900),
    ] {
        app.process_event(&event(key, kind, now + Duration::from_millis(after)));
    }
    while app.auto_test_running() {
        app.skip_auto_step();
    }
    app.refresh_findings();
    let report = json(&app);
    assert_eq!(
        names(&report["keys"]["other"]),
        ["D", "LeftMeta", "F13", "F14", "F15"]
    );
}
