//! The OEM/FN view through `App`: vendor keys, the user's FN key, and
//! whether every result names the key it is about.

use keyboard_testkit::config::Config;
use keyboard_testkit::keyboard::remap::FnKeyMode;
use keyboard_testkit::keyboard::{KeyCode, KeyEvent, KeyEventType};
use keyboard_testkit::tests::InputSource;
use keyboard_testkit::ui::{App, AppView};
use std::time::{Duration, Instant};

/// Codes the kernel has not given a meaning, so they have no name
const UNNAMED: u16 = 599;
const ALSO_UNNAMED: u16 = 600;
const FN: u16 = 464;

fn app_with(config: Config, source: InputSource) -> App {
    let mut app = App::new(config);
    app.set_input_source(source);
    app.view = AppView::OemKeys;
    app
}

fn send(app: &mut App, key: u16, kind: KeyEventType, at: Instant) {
    app.process_event(&KeyEvent::new(KeyCode(key), kind, at, 1000));
}

fn tap(app: &mut App, key: u16) {
    let now = Instant::now();
    send(app, key, KeyEventType::Press, now);
    send(app, key, KeyEventType::Release, now);
}

/// The message after 'a'. The status bar centres it between the view's name
/// and the counters, which leaves 42 columns of an 80-column terminal.
fn status(app: &App) -> &str {
    let status = app.get_status().expect("a message");
    assert!(status.chars().count() <= 42, "{status}");
    status
}

fn value(app: &App, label: &str) -> Option<String> {
    app.current_results()
        .into_iter()
        .find(|r| r.label.trim() == label)
        .map(|r| r.value)
}

#[test]
fn the_key_pressed_last_becomes_the_fn_key_and_can_be_saved() {
    let mut app = app_with(Config::default(), InputSource::Evdev);
    app.add_oem_mapping_for_last_unknown();
    assert!(status(&app).contains("press your FN key"));

    // A macro key tried three times, then the FN key
    for key in [ALSO_UNNAMED, ALSO_UNNAMED, ALSO_UNNAMED, UNNAMED] {
        tap(&mut app, key);
    }
    app.add_oem_mapping_for_last_unknown();
    assert!(status(&app).starts_with("Key 0x257 is FN now"));
    send(&mut app, UNNAMED, KeyEventType::Press, Instant::now());
    assert_eq!(value(&app, "FN Key Held").as_deref(), Some("Yes"));
    send(&mut app, UNNAMED, KeyEventType::Release, Instant::now());
    send(&mut app, ALSO_UNNAMED, KeyEventType::Press, Instant::now());
    assert_ne!(value(&app, "FN Key Held").as_deref(), Some("Yes"));
    // Settings > Save writes this config
    assert_eq!(app.config.oem_keys.fn_scancodes, [UNNAMED]);

    app.clear_oem_mappings();
    assert!(app.config.oem_keys.fn_scancodes.is_empty());
    send(&mut app, UNNAMED, KeyEventType::Press, Instant::now());
    assert_ne!(value(&app, "FN Key Held").as_deref(), Some("Yes"));
}

#[test]
fn clearing_keeps_the_fn_keys_of_the_config_file() {
    let mut config = Config::default();
    config.oem_keys.fn_scancodes = vec![ALSO_UNNAMED];
    let mut app = app_with(config, InputSource::Evdev);
    tap(&mut app, UNNAMED);
    app.add_oem_mapping_for_last_unknown();
    app.clear_oem_mappings();
    assert_eq!(app.config.oem_keys.fn_scancodes, [ALSO_UNNAMED]);
    send(&mut app, ALSO_UNNAMED, KeyEventType::Press, Instant::now());
    assert_eq!(value(&app, "FN Key Held").as_deref(), Some("Yes"));
}

#[test]
fn a_terminal_is_not_asked_for_keys_it_cannot_report() {
    for source in [
        InputSource::TerminalPressOnly,
        InputSource::TerminalWithRelease,
    ] {
        let mut app = app_with(Config::default(), source);
        for label in ["OEM Keys", "FN Key Held"] {
            assert_eq!(value(&app, label).as_deref(), Some("n/a (terminal input)"));
        }
        app.add_oem_mapping_for_last_unknown();
        assert!(status(&app).starts_with("n/a"));
    }
}

#[test]
fn fn_modes_differ_in_the_view_and_the_users_combos_count() {
    let mut config = Config::default();
    config.oem_keys.fn_combos = vec![(33, 113)]; // FN+F: Mute
    let mut app = app_with(config, InputSource::Evdev);
    let mut seen = Vec::new();
    for _ in 0..5 {
        app.reset_current();
        send(&mut app, FN, KeyEventType::Press, Instant::now());
        let combos: Vec<Option<String>> = [2, 57, 33]
            .into_iter()
            .map(|key| {
                tap(&mut app, key);
                value(&app, "Last FN Combo")
            })
            .collect();
        seen.push((app.oem_test.fn_mode(), combos));
        app.cycle_fn_mode();
    }
    let row = |text: &str| Some(text.to_string());
    let f1 = row("FN+1 stands for F1 (1 so far)");
    let play = "FN+Space stands for PlayPause";
    let mute = "FN+F stands for Mute";
    let expected = [
        (
            FnKeyMode::CaptureOnly,
            vec![None, None, row(&format!("{mute} (1 so far)"))],
        ),
        (
            FnKeyMode::MapToFKeys,
            vec![f1.clone(), f1.clone(), row(&format!("{mute} (2 so far)"))],
        ),
        (
            FnKeyMode::MapToMedia,
            vec![
                None,
                row(&format!("{play} (1 so far)")),
                row(&format!("{mute} (2 so far)")),
            ],
        ),
        (
            FnKeyMode::RestoreWithModifier,
            vec![
                f1,
                row(&format!("{play} (2 so far)")),
                row(&format!("{mute} (3 so far)")),
            ],
        ),
        (FnKeyMode::Disabled, vec![None, None, None]),
    ];
    assert_eq!(seen, expected);
}

#[test]
fn every_result_names_the_key_even_one_without_a_name() {
    let mut app = app_with(Config::default(), InputSource::Evdev);
    let ago = |ms| Instant::now() - Duration::from_millis(ms);
    // Numpad 5 and two keys without a name chatter; one of those then stays
    // down, together with F13
    let keys = [76, UNNAMED, ALSO_UNNAMED];
    for key in keys {
        for bounce in 0..3 {
            let at = 60_000 - 500 * bounce;
            send(&mut app, key, KeyEventType::Press, ago(at));
            send(&mut app, key, KeyEventType::Release, ago(at - 1));
            send(&mut app, key, KeyEventType::Press, ago(at - 2));
            send(&mut app, key, KeyEventType::Release, ago(at - 80));
        }
    }
    for key in [ALSO_UNNAMED, 183] {
        send(&mut app, key, KeyEventType::Press, ago(20_000));
    }
    app.refresh_findings();

    let finding = |category: &str| {
        let found = app.findings.iter().find(|f| f.category == category);
        found.unwrap_or_else(|| panic!("{category}: {:?}", app.findings))
    };
    for name in ["Numpad5", "Key 0x257", "Key 0x258"] {
        assert!(finding("Switch bounce").detail.contains(name), "{name}");
    }
    for name in ["Key 0x258", "F13"] {
        assert!(finding("Stuck key").detail.contains(name), "{name}");
    }
    let mut texts: Vec<String> = app
        .findings
        .iter()
        .map(|f| format!("{} {}", f.title, f.detail))
        .collect();
    for view in AppView::all() {
        app.view = *view;
        let rows = app.current_results();
        texts.extend(rows.iter().map(|r| format!("{} {}", r.label, r.value)));
    }
    for text in texts {
        assert!(!text.contains("Unknown") && !text.contains("? +"), "{text}");
    }
}
