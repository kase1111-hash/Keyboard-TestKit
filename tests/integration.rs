//! Integration tests for Keyboard TestKit
//!
//! These tests exercise the full App pipeline: event processing through
//! all 8 test modules, state management, and report generation.

use keyboard_testkit::config::{Config, Theme};
use keyboard_testkit::keyboard::{KeyCode, KeyEvent, KeyEventType};
use keyboard_testkit::tests::KeyboardTest;
use keyboard_testkit::ui::{App, AppState, AppView};
use std::time::Instant;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn press(key: u16, delta_us: u64) -> KeyEvent {
    KeyEvent::new(KeyCode(key), KeyEventType::Press, Instant::now(), delta_us)
}

fn release(key: u16, delta_us: u64) -> KeyEvent {
    KeyEvent::new(
        KeyCode(key),
        KeyEventType::Release,
        Instant::now(),
        delta_us,
    )
}

/// Press and release a key in sequence
fn tap(app: &mut App, key: u16, delta_us: u64) {
    app.process_event(&press(key, delta_us));
    app.process_event(&release(key, delta_us));
}

/// Simulate a rapid key sequence (e.g., typing)
fn type_keys(app: &mut App, keys: &[u16], delta_us: u64) {
    for &key in keys {
        tap(app, key, delta_us);
    }
}

// ---------------------------------------------------------------------------
// Full pipeline tests
// ---------------------------------------------------------------------------

#[test]
fn full_pipeline_processes_through_all_tests() {
    let mut app = App::default();

    // Type several keys
    type_keys(&mut app, &[30, 31, 32, 33], 1000);

    assert_eq!(app.total_events, 8); // 4 press + 4 release

    // Verify each test module received events
    assert!(!app.polling_test.get_results().is_empty());
    assert!(!app.rollover_test.get_results().is_empty());
    assert!(!app.event_timing_test.get_results().is_empty());
}

#[test]
fn full_pipeline_shortcut_detection() {
    let mut app = App::default();
    // A bare Ctrl press only arrives through evdev (or the kitty protocol)
    app.set_input_source(InputSource::Evdev);

    // Press Ctrl+C (scancode 29=LCtrl, 46=C)
    app.process_event(&press(29, 1000));
    app.process_event(&press(46, 1000));
    app.process_event(&release(46, 1000));
    app.process_event(&release(29, 1000));

    let results = app.shortcut_test.get_results();
    let has_shortcut = results
        .iter()
        .any(|r| r.label == "Total Shortcuts" && r.value != "0");
    assert!(has_shortcut);
}

#[test]
fn full_pipeline_rollover_tracking() {
    let mut app = App::default();

    // Press 6 keys simultaneously (WASD + Space + Shift)
    let keys = [17, 30, 31, 32, 57, 42]; // W, A, S, D, Space, LShift
    for &k in &keys {
        app.process_event(&press(k, 1000));
    }

    assert_eq!(app.keyboard_state.max_rollover(), 6);
    assert_eq!(app.rollover_test.max_rollover(), 6);

    // Release all
    for &k in &keys {
        app.process_event(&release(k, 1000));
    }
    assert_eq!(app.keyboard_state.current_rollover(), 0);

    // The rating, the Dashboard and the report count Shift apart: a 6KRO
    // keyboard held with modifiers is not "7KRO" or "NKRO"
    app.set_input_source(InputSource::Evdev);
    app.view = AppView::Dashboard;
    let dash = app.current_results();
    let max = dash.iter().find(|r| r.label == "Max Rollover").unwrap();
    assert_eq!(max.value, "5 + 1 modifier(s)");
    assert_eq!(app.rollover_test.rollover_rating(), "5KRO");
    let report = app.generate_report();
    assert_eq!(report.summary.max_rollover, Some(5));
    assert!(report.to_text().contains("Max Rollover:    5KRO"));
}

// ---------------------------------------------------------------------------
// State management
// ---------------------------------------------------------------------------

#[test]
fn pause_resume_cycle() {
    let mut app = App::default();
    assert_eq!(app.state, AppState::Running);

    // Events processed while running
    tap(&mut app, 30, 1000);
    assert_eq!(app.total_events, 2);

    // Pause
    app.toggle_pause();
    assert_eq!(app.state, AppState::Paused);

    // Events ignored while paused
    tap(&mut app, 31, 1000);
    assert_eq!(app.total_events, 2); // unchanged

    // Resume
    app.toggle_pause();
    assert_eq!(app.state, AppState::Running);

    // Events processed again
    tap(&mut app, 32, 1000);
    assert_eq!(app.total_events, 4);
}

#[test]
fn reset_all_clears_every_test() {
    let mut app = App::default();
    type_keys(&mut app, &[30, 31, 32], 1000);
    assert!(app.total_events > 0);

    app.reset_all();

    assert_eq!(app.total_events, 0);
    assert_eq!(app.keyboard_state.current_rollover(), 0);
    assert_eq!(app.keyboard_state.max_rollover(), 0);
    assert_eq!(app.rollover_test.max_rollover(), 0);
}

#[test]
fn reset_current_only_affects_active_view() {
    let mut app = App::default();

    // Build up state in multiple tests
    type_keys(&mut app, &[30, 31], 1000);
    let events_before = app.total_events;

    // Switch to rollover view and reset
    app.view = AppView::Rollover;
    app.reset_current();

    // Rollover test reset
    assert_eq!(app.rollover_test.max_rollover(), 0);
    // But total events unchanged (that's app-level, not test-level)
    assert_eq!(app.total_events, events_before);
}

// ---------------------------------------------------------------------------
// View navigation
// ---------------------------------------------------------------------------

#[test]
fn view_navigation_cycles_all_views() {
    let mut app = App::default();
    let view_count = AppView::all().len();

    // Navigate forward through all views
    for i in 0..view_count {
        assert_eq!(app.view.index(), i);
        app.next_view();
    }
    // Should wrap back to Dashboard
    assert_eq!(app.view, AppView::Dashboard);
}

#[test]
fn view_navigation_backward_wraps() {
    let mut app = App::default();
    app.prev_view();
    assert_eq!(app.view, AppView::Help);

    app.prev_view();
    assert_eq!(app.view, AppView::AutoTest);

    app.prev_view();
    assert_eq!(app.view, AppView::OemKeys);
}

#[test]
fn view_from_index_all_views() {
    for view in AppView::all() {
        let idx = view.index();
        let roundtrip = AppView::from_index(idx);
        assert_eq!(*view, roundtrip);
    }
}

// ---------------------------------------------------------------------------
// Report generation & export
// ---------------------------------------------------------------------------

#[test]
fn report_generation_produces_valid_json() {
    let mut app = App::default();
    type_keys(&mut app, &[30, 31, 32], 1000);

    let report = app.generate_report();

    // Metadata
    assert_eq!(report.summary.total_events, 6);
    assert!(!report.metadata.generated_at.is_empty());
    assert!(!report.metadata.version.is_empty());

    // JSON roundtrip
    let json = report.to_json().expect("JSON serialization failed");
    assert!(json.contains("\"polling\""));
    assert!(json.contains("\"hold_release\""));
    assert!(json.contains("\"stickiness\""));
    assert!(json.contains("\"rollover\""));
    assert!(json.contains("\"event_timing\""));
    assert!(json.contains("\"shortcuts\""));
    assert!(json.contains("\"virtual_detect\""));
    assert!(json.contains("\"oem_keys\""));
}

#[test]
fn report_csv_export() {
    let mut app = App::default();
    type_keys(&mut app, &[30, 31], 1000);

    let report = app.generate_report();
    let csv = report.to_csv();

    // Should have header
    assert!(csv.starts_with("Category,Label,Value,Status"));
    // Should have at least some data rows
    assert!(csv.lines().count() > 1);
}

#[test]
fn report_markdown_export() {
    let mut app = App::default();
    type_keys(&mut app, &[30, 31], 1000);

    let report = app.generate_report();
    let md = report.to_markdown();

    assert!(md.contains("# Keyboard TestKit Report"));
    assert!(md.contains("## Session Information"));
    assert!(md.contains("## Summary"));
}

#[test]
fn report_text_export() {
    let mut app = App::default();
    type_keys(&mut app, &[30, 31], 1000);

    let report = app.generate_report();
    let text = report.to_text();

    assert!(text.contains("KEYBOARD TESTKIT REPORT"));
    assert!(text.contains("SUMMARY"));
    assert!(text.contains("Total Events:"));
}

#[test]
fn report_file_export_json() {
    let mut app = App::default();
    tap(&mut app, 30, 1000);

    let path =
        std::env::temp_dir().join(format!("keyboard-testkit-test-{}.json", std::process::id()));
    let filename = path.to_string_lossy().to_string();

    let result = app.export_report(&filename);
    assert!(result.is_ok());

    // Verify file exists and contains valid JSON
    let contents = std::fs::read_to_string(&path).expect("Failed to read exported file");
    assert!(contents.contains("\"total_events\""));

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("txt"));
}

// ---------------------------------------------------------------------------
// Configuration integration
// ---------------------------------------------------------------------------

#[test]
fn custom_config_applied_to_tests() {
    let mut config = Config::default();
    config.polling.test_duration_secs = 30;
    config.stickiness.stuck_threshold_ms = 100;
    config.hold_release.bounce_window_ms = 10;

    let app = App::new(config);

    // Config should be stored in app
    assert_eq!(app.config.polling.test_duration_secs, 30);
    assert_eq!(app.config.stickiness.stuck_threshold_ms, 100);
    assert_eq!(app.config.hold_release.bounce_window_ms, 10);
}

#[test]
fn config_theme_roundtrip() {
    let mut config = Config::default();
    assert_eq!(config.ui.theme, Theme::Dark);

    config.ui.theme = Theme::Light;

    let toml_str = toml::to_string_pretty(&config).expect("Serialize failed");
    let loaded: Config = toml::from_str(&toml_str).expect("Deserialize failed");

    assert_eq!(loaded.ui.theme, Theme::Light);
}

// ---------------------------------------------------------------------------
// Dashboard results
// ---------------------------------------------------------------------------

#[test]
fn dashboard_results_include_session_info() {
    let mut app = App::default();
    tap(&mut app, 30, 1000);

    app.view = AppView::Dashboard;
    let results = app.current_results();

    let labels: Vec<&str> = results.iter().map(|r| r.label.as_str()).collect();
    assert!(labels.contains(&"Session Time"));
    assert!(labels.contains(&"Total Events"));
    assert!(labels.contains(&"Max Rollover"));
}

// ---------------------------------------------------------------------------
// Edge cases
// ---------------------------------------------------------------------------

#[test]
fn no_events_produces_empty_report() {
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    let report = app.generate_report();

    assert_eq!(report.summary.total_events, 0);
    assert_eq!(report.summary.max_rollover, Some(0));
    assert_eq!(report.summary.issues_detected, 0);
}

#[test]
fn press_only_rollover_is_not_presented_as_a_measurement() {
    // A press-only terminal keeps each tap "down" for up to 750 ms, so
    // typing "hello" quickly looks like 4 keys held at once (h, e, l, o)
    // although the user never held more than one.
    let mut app = App::default();
    app.set_input_source(InputSource::TerminalPressOnly);
    let t0 = Instant::now();
    for (i, key) in [35u16, 18, 38, 38, 24].iter().enumerate() {
        let when = t0 + Duration::from_millis(i as u64 * 110);
        app.process_event(&timed(*key, KeyEventType::Press, when, 110_000));
    }
    assert_eq!(app.keyboard_state.max_rollover(), 4);

    app.view = AppView::Dashboard;
    let dash = app.current_results();
    let max = dash.iter().find(|r| r.label == "Max Rollover").unwrap();
    assert_eq!(max.value, "n/a (terminal input)");

    let nkro = {
        app.view = AppView::Rollover;
        app.current_results()
    };
    let max = nkro.iter().find(|r| r.label == "Max Rollover").unwrap();
    assert_eq!(max.value, "n/a (terminal input)");
    assert!(!nkro.iter().any(|r| r.value.contains("4KRO")));

    let report = app.generate_report();
    assert_eq!(report.summary.max_rollover, None);
    assert!(report.to_text().contains("Max Rollover:    n/a"));

    // The auto test does not run (or judge) its rollover step either
    app.start_auto_test();
    assert!(!app.auto_test.steps().contains(&StepKind::Rollover));
    app.abort_auto_test();
    assert!(!app.findings.iter().any(|f| f.category == "Rollover"));

    // With real releases the same view shows the measured peak
    let mut app = App::default();
    app.set_input_source(InputSource::TerminalWithRelease);
    for key in 30..36 {
        app.process_event(&press(key, 1000));
    }
    app.view = AppView::Dashboard;
    let dash = app.current_results();
    assert_eq!(
        dash.iter()
            .find(|r| r.label == "Max Rollover")
            .unwrap()
            .value,
        "6"
    );
    assert_eq!(app.generate_report().summary.max_rollover, Some(6));
}

#[test]
fn keyboard_disconnect_is_a_finding_everywhere_not_only_at_exit() {
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    app.start_auto_test();
    // The cable drops out mid-run: main.rs records it, then stops the run
    app.keyboard_disconnected("USB Keyboard");
    app.abort_auto_test();
    app.keyboard_connected();

    let connection = app
        .findings
        .iter()
        .find(|f| f.category == "Connection")
        .expect("connection finding");
    assert_eq!(connection.severity, Severity::Warning);
    assert!(connection.detail.contains("USB Keyboard"));
    assert_eq!(app.issue_count(), 1, "{:?}", app.findings);

    // Dashboard: a warning-only result is yellow, not a red verdict
    app.view = AppView::Dashboard;
    let dash = app.current_results();
    assert!(dash
        .iter()
        .any(|r| r.label.contains("Connection") && r.value.contains("disconnected 1 time")));
    let issues = dash.iter().find(|r| r.label == "Issues Found").unwrap();
    assert_eq!(
        issues.status,
        keyboard_testkit::tests::ResultStatus::Warning
    );
    // Exported report
    let report = app.generate_report();
    assert_eq!(report.summary.issues_detected, 1);
    assert!(report.to_csv().contains("Diagnostics,Connection"));

    // A clean slate forgets it (e.g. replugged on purpose before a new run)
    app.start_auto_test();
    assert!(!app.findings.iter().any(|f| f.category == "Connection"));
    app.keyboard_disconnected("USB Keyboard");
    app.reset_all();
    assert_eq!(app.keyboard_disconnects(), 0);
    assert_eq!(app.issue_count(), 0);
}

#[test]
fn key_stuck_before_the_auto_test_starts_is_reported_as_stuck() {
    // Backspace jammed down 5 s ago; the user then presses Shift+A to
    // start the auto test. Starting must not forget the jammed key (the idle
    // step is there to catch it), nor flag the Shift used to type 'A'.
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    let jammed = Instant::now() - Duration::from_secs(5);
    app.process_event(&timed(14, KeyEventType::Press, jammed, 0));
    app.process_event(&timed(42, KeyEventType::Press, Instant::now(), 0));
    app.start_auto_test();
    app.process_event(&timed(42, KeyEventType::Release, Instant::now(), 0));
    app.tick();
    app.refresh_findings();

    let stuck = app
        .findings
        .iter()
        .find(|f| f.category == "Stuck key")
        .expect("stuck key finding");
    assert_eq!(stuck.severity, Severity::Critical);
    assert!(
        stuck.detail.starts_with("Backspace (5."),
        "{}",
        stuck.detail
    );
    assert!(!stuck.detail.contains("Shift"), "{}", stuck.detail);
    assert!(
        !app.findings.iter().any(|f| f.category == "Phantom input"),
        "{:?}",
        app.findings
    );

    // Released keys from before the run stay forgotten: a clean slate
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    tap(&mut app, 30, 1000);
    app.start_auto_test();
    assert_eq!(app.keyboard_state.total_events(), 0);
    assert!(app.stickiness_test.held_keys().is_empty());
}

#[test]
fn export_includes_findings_from_the_last_moment() {
    // A bounce typed right before Ctrl+E (no tick in between) is in the file
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    let t0 = Instant::now();
    app.process_event(&timed(30, KeyEventType::Press, t0, 0));
    app.process_event(&timed(
        30,
        KeyEventType::Release,
        t0 + Duration::from_millis(1),
        1000,
    ));
    app.process_event(&timed(
        30,
        KeyEventType::Press,
        t0 + Duration::from_millis(2),
        1000,
    ));
    app.process_event(&timed(
        30,
        KeyEventType::Release,
        t0 + Duration::from_millis(82),
        80_000,
    ));
    let path = std::env::temp_dir().join(format!(
        "keyboard-testkit-fresh-{}.json",
        std::process::id()
    ));
    app.export_report(&path.to_string_lossy()).unwrap();
    let json = std::fs::read_to_string(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("txt"));
    assert!(json.contains("Switch bounce"), "{}", json);
    assert!(json.contains("\"issues_detected\": 1"), "{}", json);
}

#[test]
fn healthy_session_without_disconnects_reports_no_connection_issue() {
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    type_keys(&mut app, &[30, 31, 32], 1000);
    app.keyboard_connected(); // a second keyboard plugged in is not a fault
    app.refresh_findings();
    assert!(!app.findings.iter().any(|f| f.category == "Connection"));
    assert_eq!(app.issue_count(), 0, "{:?}", app.findings);
}

#[test]
fn press_only_sticky_view_does_not_claim_no_stuck_keys() {
    let mut app = App::default();
    app.set_input_source(InputSource::TerminalPressOnly);
    app.process_event(&press(14, 1000));
    app.view = AppView::Stickiness;
    let results = app.current_results();
    let stuck = results.iter().find(|r| r.label == "Stuck Keys").unwrap();
    assert_eq!(stuck.value, "n/a (terminal input)");
    assert!(!results
        .iter()
        .any(|r| r.status != keyboard_testkit::tests::ResultStatus::Info));
}

#[test]
fn rapid_press_release_same_key() {
    let mut app = App::default();

    // Rapidly tap same key 50 times
    for _ in 0..50 {
        tap(&mut app, 30, 500); // 500us = 2000Hz
    }

    assert_eq!(app.total_events, 100);
    assert_eq!(app.keyboard_state.max_rollover(), 1); // Single key at a time
}

#[test]
fn high_rollover_scenario() {
    let mut app = App::default();

    // Press 10 keys simultaneously
    for key in 30..40 {
        app.process_event(&press(key, 1000));
    }

    assert_eq!(app.keyboard_state.max_rollover(), 10);
    assert_eq!(app.keyboard_state.current_rollover(), 10);

    // Release all
    for key in 30..40 {
        app.process_event(&release(key, 1000));
    }
    assert_eq!(app.keyboard_state.current_rollover(), 0);
    assert_eq!(app.keyboard_state.max_rollover(), 10); // Max preserved
}

#[test]
fn quit_state() {
    let mut app = App::default();
    app.quit();
    assert_eq!(app.state, AppState::Quitting);

    // Quitting state ignores events (paused → no processing)
    // Note: process_event checks for Running state
    app.process_event(&press(30, 1000));
    assert_eq!(app.total_events, 0);
}

#[test]
fn status_message_lifecycle() {
    let mut app = App::default();

    // Initially no status
    assert!(app.get_status().is_none());

    // Set status
    app.set_status("Test message".to_string());
    assert_eq!(app.get_status(), Some("Test message"));

    // Status should still be visible (within 3 seconds)
    assert!(app.status_message.is_some());
}

#[test]
fn toggle_shortcuts() {
    let mut app = App::default();
    assert!(app.shortcuts_enabled);

    app.toggle_shortcuts();
    assert!(!app.shortcuts_enabled);

    app.toggle_shortcuts();
    assert!(app.shortcuts_enabled);
}

#[test]
fn export_to_invalid_path_returns_error() {
    let mut app = App::default();
    tap(&mut app, 30, 1000);
    let result = app.export_report("/nonexistent/dir/report.json");
    assert!(result.is_err());
}

#[test]
fn process_event_after_pause_is_noop() {
    let mut app = App::default();
    tap(&mut app, 30, 1000);
    assert_eq!(app.total_events, 2);

    app.toggle_pause();
    tap(&mut app, 31, 1000);
    assert_eq!(app.total_events, 2); // unchanged — paused
}

#[test]
fn reset_current_on_dashboard_is_noop() {
    let mut app = App::default();
    type_keys(&mut app, &[30, 31, 32], 1000);
    let events_before = app.total_events;

    app.view = AppView::Dashboard;
    app.reset_current();

    // Dashboard has no resettable test, so total_events should persist
    assert_eq!(app.total_events, events_before);
}

#[test]
fn current_results_returns_correct_test_results() {
    let mut app = App::default();
    tap(&mut app, 30, 1000);

    // Each view should return non-panic results
    for view in AppView::all() {
        app.view = *view;
        let results = app.current_results();
        // Help view returns empty, all others should have results
        if *view != AppView::Help {
            assert!(!results.is_empty(), "View {:?} should have results", view);
        }
    }
}

// ---------------------------------------------------------------------------
// Automatic diagnostic (auto test)
// ---------------------------------------------------------------------------

use keyboard_testkit::tests::{AutoTestState, InputSource, Severity, StepKind, IDLE_DURATION};
use std::time::Duration;

fn timed(key: u16, event_type: KeyEventType, at: Instant, delta_us: u64) -> KeyEvent {
    KeyEvent::new(KeyCode(key), event_type, at, delta_us)
}

#[test]
fn auto_test_starts_switches_view_and_resets_state() {
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    tap(&mut app, 30, 1000);
    assert_eq!(app.total_events, 2);

    app.start_auto_test();
    assert_eq!(app.view, AppView::AutoTest);
    assert!(app.auto_test_running());
    assert_eq!(app.auto_test.state(), AutoTestState::Running);
    assert_eq!(app.auto_test.current_step(), Some(StepKind::Idle));
    // A fresh run starts from a clean slate
    assert_eq!(app.total_events, 0);
    assert_eq!(app.keyboard_state.total_events(), 0);
}

#[test]
fn auto_test_view_renders_instructions_and_findings() {
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    app.view = AppView::AutoTest;
    let idle = app.current_results();
    assert!(idle.iter().any(|r| r.value.contains("Not started")));

    app.start_auto_test();
    let running = app.current_results();
    assert!(running.iter().any(|r| r.label == "Do this"));
    assert!(running.iter().any(|r| r.value.contains("Hands off")));
}

/// Let the idle step of a running auto test run its course.
fn finish_idle_step(app: &mut App) {
    app.auto_test.tick_at(Instant::now() + IDLE_DURATION);
    app.refresh_findings();
}

#[test]
fn auto_test_phantom_input_during_idle_is_reported() {
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    app.start_auto_test();
    // A key fires again and again while the user was told to keep hands off
    for _ in 0..3 {
        tap(&mut app, 30, 1000);
    }
    finish_idle_step(&mut app);
    assert_eq!(app.auto_test.current_step(), Some(StepKind::Sweep));
    let phantom = app
        .findings
        .iter()
        .find(|f| f.category == "Phantom input")
        .expect("phantom finding present");
    assert_eq!(phantom.severity, Severity::Critical);
    assert!(app.issue_count() >= 1);

    // One whole keystroke may just be the user: a conditional Warning
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    app.start_auto_test();
    tap(&mut app, 30, 1000);
    finish_idle_step(&mut app);
    let phantom = app
        .findings
        .iter()
        .find(|f| f.category == "Phantom input")
        .unwrap();
    assert_eq!(phantom.severity, Severity::Warning);

    // Stopping the run during the idle step does not judge it
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    app.start_auto_test();
    app.process_event(&press(29, 1000));
    app.abort_auto_test();
    assert_eq!(app.auto_test.state(), AutoTestState::Aborted);
    assert_eq!(app.issue_count(), 0, "{:?}", app.findings);
}

#[test]
fn auto_test_skip_all_steps_completes_run() {
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    app.start_auto_test();
    let steps = app.auto_test.steps().len();
    assert_eq!(steps, 5);
    for _ in 0..steps {
        app.skip_auto_step();
    }
    assert!(app.auto_test.is_complete());
    assert!(!app.auto_test_running());
    // Skipping the sweep leaves the keys "not tested" as an informational finding
    assert!(app
        .findings
        .iter()
        .any(|f| f.category == "Not tested" && f.severity == Severity::Info));
    // Dashboard summarises the result
    app.view = AppView::Dashboard;
    let dash = app.current_results();
    assert!(dash
        .iter()
        .any(|r| r.label == "Issues Found" && r.value.contains("5 auto-test step(s) skipped")));
}

#[test]
fn auto_test_press_only_terminal_skips_release_steps_and_informs() {
    let mut app = App::default();
    app.set_input_source(InputSource::TerminalPressOnly);
    app.start_auto_test();
    assert_eq!(
        app.auto_test.steps(),
        &[StepKind::Idle, StepKind::Sweep, StepKind::RapidTap]
    );
    app.refresh_findings();
    // A limitation of the setup, not a keyboard issue
    assert!(app
        .findings
        .iter()
        .any(|f| f.category == "Limited capture" && f.severity == Severity::Info));
    assert_eq!(app.issue_count(), 0, "{:?}", app.findings);
}

#[test]
fn auto_test_start_keystroke_read_late_from_evdev_is_not_phantom() {
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    // The kernel stamped the 'A' press before the terminal copy started the test
    let pressed = Instant::now();
    std::thread::sleep(Duration::from_millis(2));
    app.start_auto_test();
    app.process_event(&timed(30, KeyEventType::Press, pressed, 0));
    app.process_event(&release(30, 1000));
    finish_idle_step(&mut app);
    assert!(
        !app.findings.iter().any(|f| f.category == "Phantom input"),
        "{:?}",
        app.findings
    );
}

#[test]
fn auto_test_terminal_sweep_expects_only_reportable_keys() {
    // App sets the layout's keys before it learns the input source
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    let all = app.auto_test.expected_keys().len();
    app.set_input_source(InputSource::TerminalPressOnly);
    let expected = app.auto_test.expected_keys();
    assert!(expected.len() < all);
    for modifier in [29u16, 42, 54, 56, 58, 97, 100, 125] {
        assert!(!expected.contains(&KeyCode(modifier)), "{}", modifier);
    }
    assert!(expected.contains(&KeyCode(30)));
    app.set_input_source(InputSource::Evdev);
    assert_eq!(app.auto_test.expected_keys().len(), all);
}

#[test]
fn long_hold_released_normally_is_not_a_stuck_key() {
    let mut config = Config::default();
    config.stickiness.stuck_threshold_ms = 10;
    let mut app = App::new(config);
    app.set_input_source(InputSource::Evdev);
    app.process_event(&press(17, 1000));
    std::thread::sleep(Duration::from_millis(30));
    app.tick();
    app.process_event(&release(17, 1000));
    app.refresh_findings();
    assert!(
        !app.findings.iter().any(|f| f.category == "Stuck key"),
        "{:?}",
        app.findings
    );
    assert_eq!(app.issue_count(), 0, "{:?}", app.findings);
}

#[test]
fn live_findings_detect_switch_bounce_without_running_auto_test() {
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    let t0 = Instant::now();
    // press, release 1ms later, press again 1ms later: classic contact bounce
    let bounce_at = |app: &mut App, at: Instant| {
        let ms = Duration::from_millis;
        app.process_event(&timed(30, KeyEventType::Press, at, 0));
        app.process_event(&timed(30, KeyEventType::Release, at + ms(1), 1000));
        app.process_event(&timed(30, KeyEventType::Press, at + ms(2), 1000));
        app.process_event(&timed(30, KeyEventType::Release, at + ms(80), 1000));
    };
    bounce_at(&mut app, t0);
    app.refresh_findings();
    // Once is worth a look, worded as a condition
    let bounce = app
        .findings
        .iter()
        .find(|f| f.category == "Switch bounce")
        .expect("bounce finding");
    assert_eq!(bounce.severity, Severity::Warning);
    // The same key bouncing again is a fault
    bounce_at(&mut app, t0 + Duration::from_millis(300));
    app.refresh_findings();
    let bounce = app
        .findings
        .iter()
        .find(|f| f.category == "Switch bounce")
        .expect("bounce finding");
    assert_eq!(bounce.severity, Severity::Critical);
    assert!(bounce.detail.contains('A'));

    // And the report carries the diagnostics
    let report = app.generate_report();
    assert!(!report.tests.diagnostics.is_empty());
    let json = report.to_json().unwrap();
    assert!(json.contains("\"diagnostics\""));
    assert!(json.contains("Switch bounce"));
    assert!(report.to_csv().contains("Diagnostics,Switch bounce"));
    assert!(report.to_markdown().contains("## Diagnostics"));
    assert!(report.to_text().contains("DIAGNOSTICS"));
}

#[test]
fn bounce_on_a_wireless_keyboard_is_worded_for_the_radio_until_reset() {
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    let t0 = Instant::now();
    let us = Duration::from_micros;
    // Two radio stalls that each delivered a whole tap of A at once
    let stall_at = |app: &mut App, at: Instant| {
        app.note_wireless_keys(&[KeyCode(30)]);
        let burst = at + Duration::from_millis(150);
        app.process_event(&timed(30, KeyEventType::Press, at, 0));
        app.process_event(&timed(30, KeyEventType::Release, burst, 0));
        app.process_event(&timed(30, KeyEventType::Press, burst + us(80), 0));
        app.process_event(&timed(30, KeyEventType::Release, burst + us(160), 0));
    };
    stall_at(&mut app, t0);
    stall_at(&mut app, t0 + Duration::from_millis(500));
    app.refresh_findings();
    let bounce = app
        .findings
        .iter()
        .find(|f| f.category == "Switch bounce")
        .expect("bounce finding");
    assert_eq!(bounce.severity, Severity::Warning);
    assert!(bounce.advice.contains("wireless link"), "{}", bounce.advice);

    // Retested on the cable after a reset: a key that chatters twice is a fault
    app.reset_all();
    for at in [t0 + Duration::from_secs(2), t0 + Duration::from_secs(3)] {
        let ms = Duration::from_millis;
        app.process_event(&timed(30, KeyEventType::Press, at, 0));
        app.process_event(&timed(30, KeyEventType::Release, at + ms(80), 0));
        app.process_event(&timed(30, KeyEventType::Press, at + ms(83), 0));
        app.process_event(&timed(30, KeyEventType::Release, at + ms(86), 0));
    }
    app.refresh_findings();
    let bounce = app
        .findings
        .iter()
        .find(|f| f.category == "Switch bounce")
        .expect("bounce finding");
    assert_eq!(bounce.severity, Severity::Critical);
    assert!(!bounce.advice.contains("wireless"), "{}", bounce.advice);
}

#[test]
fn clean_typing_produces_no_issues() {
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    let mut at = Instant::now();
    for key in [30u16, 31, 32, 33, 36, 37, 38, 39] {
        app.process_event(&timed(key, KeyEventType::Press, at, 120_000));
        at += Duration::from_millis(70);
        app.process_event(&timed(key, KeyEventType::Release, at, 70_000));
        at += Duration::from_millis(50);
    }
    app.refresh_findings();
    assert_eq!(app.issue_count(), 0, "{:?}", app.findings);
    assert_eq!(app.findings[0].category, "Summary");
}

#[test]
fn stuck_key_flagged_via_tick_without_further_events() {
    let mut config = Config::default();
    config.stickiness.stuck_threshold_ms = 10;
    let mut app = App::new(config);
    app.set_input_source(InputSource::Evdev);
    app.process_event(&press(30, 1000));
    std::thread::sleep(Duration::from_millis(30));
    // No further key events: tick alone must notice the stuck key
    app.tick();
    assert!(app
        .status_message
        .as_deref()
        .is_some_and(|m| m.contains("stuck")));
    app.refresh_findings();
    assert!(app.findings.iter().any(|f| f.category == "Stuck key"));
}

#[test]
fn reset_all_clears_auto_test_and_findings() {
    let mut app = App::default();
    app.set_input_source(InputSource::Evdev);
    app.start_auto_test();
    app.process_event(&press(30, 1000));
    app.reset_all();
    assert_eq!(app.auto_test.state(), AutoTestState::Idle);
    assert_eq!(app.issue_count(), 0);
}

/// Run the auto test to its rapid-tap step and tap A `taps` times, 120 ms
/// apart (with releases where the source has them).
fn rapid_tap_run(source: InputSource, taps: u32) -> App {
    let mut app = App::default();
    app.set_input_source(source);
    app.start_auto_test();
    while app.auto_test.current_step() != Some(StepKind::RapidTap) {
        app.skip_auto_step();
    }
    let start = Instant::now() + Duration::from_millis(10);
    for i in 0..taps {
        let at = start + Duration::from_millis(u64::from(i) * 120);
        app.process_event(&timed(30, KeyEventType::Press, at, 120_000));
        if source.has_release_events() {
            let up = at + Duration::from_millis(50);
            app.process_event(&timed(30, KeyEventType::Release, up, 50_000));
        }
    }
    app.view = AppView::AutoTest;
    app
}

#[test]
fn press_only_tap_counts_are_not_presented_as_exact() {
    for source in [
        InputSource::TerminalPressOnly,
        InputSource::TerminalWithRelease,
        InputSource::Evdev,
    ] {
        let mut app = rapid_tap_run(source, 12);
        let presses = app
            .current_results()
            .into_iter()
            .find(|r| r.label == "Presses")
            .expect("presses row");
        let approximate = source == InputSource::TerminalPressOnly;
        assert!(
            presses.value.starts_with("12"),
            "{source:?}: {}",
            presses.value
        );
        assert_eq!(
            presses.value.contains("approximate"),
            approximate,
            "{source:?}: {}",
            presses.value
        );

        // Stopped with Ctrl+C at the end: the taps so far are judged
        app.abort_auto_test();
        let rapid = app
            .findings
            .iter()
            .find(|f| f.category == "Rapid tap")
            .expect("rapid tap finding");
        assert!(rapid.title.starts_with("12 presses"), "{}", rapid.title);
        // Only press-only input can miss taps; terminals time them roughly
        assert_eq!(
            rapid.detail.contains("count and the rate are approximate"),
            approximate,
            "{source:?}: {}",
            rapid.detail
        );
        assert_eq!(
            rapid.detail.contains("approximate"),
            !source.has_precise_timestamps(),
            "{source:?}: {}",
            rapid.detail
        );
        assert_eq!(rapid.severity, Severity::Info);
    }
}

#[test]
fn the_auto_view_says_keys_stay_test_input_until_enter() {
    let mut app = rapid_tap_run(InputSource::Evdev, 3);
    app.abort_auto_test();
    assert!(app.auto_result_pending());
    let rows = app.current_results();
    let status = rows.iter().position(|r| r.label == "Status").unwrap();
    assert_eq!(rows[status + 1].label, "Keys");
    assert!(
        rows[status + 1].value.contains("Enter"),
        "{:?}",
        rows[status + 1]
    );
    assert!(app
        .status_message
        .as_deref()
        .is_some_and(|m| m.contains("Enter")));

    app.dismiss_auto_result();
    assert!(!app.current_results().iter().any(|r| r.label == "Keys"));
}
