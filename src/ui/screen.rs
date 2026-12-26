//! The whole screen: tab bar, keyboard drawing, the view's panel, status bar

use super::keyboard_visual::{KeyboardVisual, VISUAL_ROWS};
use super::widgets::{HelpPanel, ResultsPanel, SettingsPanel, ShortcutOverlay, StatusBar, TabBar};
use super::{App, AppState, AppView};
use crate::keyboard::KeyCode;
use crate::tests::{AutoTest, StepKind};
use ratatui::{
    layout::{Constraint, Layout},
    style::Style,
    symbols::border,
    widgets::{Block, Borders},
    Frame,
};
use std::collections::HashSet;

/// Rows the view's panel needs at least: a window too low for them and the
/// keyboard is drawn without the keyboard.
const MIN_PANEL_ROWS: u16 = 8;

/// Draw the app. The scroll position of the view's panel is kept within what
/// there is to scroll.
pub fn draw(frame: &mut Frame, app: &mut App) {
    let colors = app.theme_colors;
    let size = frame.area();

    // Status bar: a long message takes rows of its own
    let state_str = match app.state {
        AppState::Running => {
            if app.auto_test.is_running() {
                "AUTO TEST"
            } else {
                "RUNNING"
            }
        }
        AppState::Paused => "PAUSED",
        AppState::Quitting => "QUITTING",
    };
    let elapsed = app.elapsed_formatted();
    let status = StatusBar::new(state_str, app.view.name(), &elapsed, app.total_events)
        .message(app.get_status())
        .theme(colors);
    let status_rows = status.height(size.width);
    let visual_rows = VISUAL_ROWS + 2;
    let has_visual = size.height >= 1 + visual_rows + MIN_PANEL_ROWS + status_rows;
    let [tab_area, visual_area, panel_area, status_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(if has_visual { visual_rows } else { 0 }),
        Constraint::Fill(1),
        Constraint::Length(status_rows),
    ])
    .areas(size);
    frame.render_widget(status, status_area);
    frame.render_widget(TabBar::new(app.view).theme(colors), tab_area);

    // Keyboard visual
    if has_visual {
        let mut kb_visual = KeyboardVisual::new(&app.keyboard_state)
            .theme(colors)
            .layout(app.keyboard_layout)
            .sections(app.auto_test.key_sections());
        let failed = AutoTest::failed_keys(&app.findings);
        let checked = checked_keys(app);
        // The colours of a run that was stopped before its sweep would say
        // less than the plain ones
        let swept = |(step, _): &(StepKind, _)| *step == StepKind::Sweep;
        if app.auto_test.is_running() || app.auto_test.outcomes().iter().any(swept) {
            kb_visual = kb_visual.verified(&checked).missing(&failed);
        }
        let title = " ⌨ Keyboard ";
        let mut kb_block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_set(border::ROUNDED)
            .border_style(Style::default().fg(colors.dim));
        let legend = kb_visual.color_legend();
        if title.chars().count() + legend.width() + 2 <= size.width as usize {
            kb_block = kb_block.title_top(legend.right_aligned());
        }
        let kb_inner = kb_block.inner(visual_area);
        frame.render_widget(kb_block, visual_area);
        frame.render_widget(kb_visual, kb_inner);
    }

    // Main content area
    match app.view {
        AppView::Help => {
            let panel = HelpPanel::new().theme(colors);
            frame.render_stateful_widget(panel, panel_area, app.panel_scroll());
        }
        AppView::Settings => {
            let items = app.settings_items();
            let panel = SettingsPanel::new(&items, app.settings_selected).theme(colors);
            frame.render_widget(panel, panel_area);
        }
        view => {
            let results = app.current_results();
            let mut panel = ResultsPanel::new(&results, view.name()).theme(colors);
            if view == AppView::Shortcuts {
                // Ctrl combos are test input there
                panel = panel.scroll_keys("PgUp or mouse wheel", "PgDn or mouse wheel");
            }
            frame.render_stateful_widget(panel, panel_area, app.panel_scroll());
        }
    }

    // Shortcut warning (shown in any view)
    if let Some((combo, desc)) = app.shortcut_overlay() {
        let overlay = ShortcutOverlay::new(combo).description(desc).theme(colors);
        frame.render_widget(overlay, panel_area);
    }
}

/// The keys to draw as checked in and after an auto test: those that
/// registered at any time, but none that the sweep still asks for or a
/// finding calls not registered (one that only another key's shortcut sent).
fn checked_keys(app: &App) -> HashSet<KeyCode> {
    let mut checked = app.auto_test.verified_keys().clone();
    if matches!(
        app.auto_test.current_step(),
        Some(StepKind::Idle | StepKind::Sweep)
    ) {
        return checked;
    }
    let pressed = app.keyboard_state.all_keys();
    checked.extend(
        pressed
            .filter(|(_, k)| k.press_count > 0)
            .map(|(key, _)| key),
    );
    for finding in &app.findings {
        if finding.category == "Not registered" {
            checked.retain(|key| !finding.keys.contains(key));
        }
    }
    checked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::keyboard::coverage::{key_plan, FormFactor};
    use crate::keyboard::layout::KeyboardLayout;
    use crate::keyboard::LayoutChoice;
    use crate::keyboard::{KeyEvent, KeyEventType};
    use crate::tests::{Finding, InputSource, Severity};
    use ratatui::{backend::TestBackend, buffer::Buffer, Terminal};
    use std::time::{Duration, Instant};

    const SIZES: [(u16, u16); 3] = [(80, 24), (100, 30), (120, 40)];

    fn render(app: &mut App, (width, height): (u16, u16)) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    /// The text of the screen's rows. A wide character takes two cells, the
    /// second of which is blank.
    fn rows(buffer: &Buffer) -> Vec<String> {
        let area = buffer.area;
        (area.top()..area.bottom())
            .map(|y| {
                let mut row = String::new();
                let mut x = area.left();
                while x < area.right() {
                    let symbol = buffer[(x, y)].symbol();
                    row.push_str(symbol);
                    x += (ratatui::text::Span::raw(symbol).width() as u16).max(1);
                }
                row
            })
            .collect()
    }

    fn screen(app: &mut App, size: (u16, u16)) -> String {
        rows(&render(app, size)).join("\n")
    }

    /// The rows inside the view's panel, its borders cut off.
    fn panel(app: &mut App, size: (u16, u16)) -> Vec<String> {
        let rows = rows(&render(app, size));
        let edge = |corner: char| rows.iter().rposition(|r| r.starts_with(corner)).unwrap();
        rows[edge('╭') + 1..edge('╰')]
            .iter()
            .map(|r| r.trim_matches('│').to_string())
            .collect()
    }

    /// Everything the view's panel shows from its first line to its last,
    /// scrolling down a line at a time, with single spaces between words.
    fn whole_panel(app: &mut App, size: (u16, u16)) -> String {
        let mut lines = panel(app, size);
        for _ in 0..2000 {
            let before = panel(app, size);
            app.scroll.down(1);
            let after = panel(app, size);
            if after == before {
                return words(&lines.join(" "));
            }
            lines.push(after.last().unwrap().clone());
        }
        panic!("the panel never ends");
    }

    fn words(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// `text` without its numbers, which go on counting while a test reads
    /// the screen.
    fn without_numbers(text: &str) -> String {
        text.replace(|c: char| c.is_ascii_digit() || c == '.', "")
    }

    fn app_with(layout: KeyboardLayout, legends: &str) -> App {
        let mut config = Config::default();
        config.keyboard.layout = LayoutChoice::ALL
            .into_iter()
            .find(|c| c.layout() == Some(layout))
            .unwrap();
        config.keyboard.legends = legends.to_string();
        let mut app = App::new(config);
        app.set_input_source(InputSource::Evdev);
        app
    }

    fn tap(app: &mut App, key: u16, at: Instant, hold_ms: u64) {
        let up = at + Duration::from_millis(hold_ms);
        app.process_event(&KeyEvent::new(KeyCode(key), KeyEventType::Press, at, 0));
        app.process_event(&KeyEvent::new(KeyCode(key), KeyEventType::Release, up, 0));
    }

    /// A German keyboard on which much is wrong: keys bouncing, one held
    /// down, vendor keys the app does not know, a disconnect, and shortcuts.
    fn busy_german_app() -> App {
        let mut app = app_with(KeyboardLayout::Iso, "de");
        let start = Instant::now() - Duration::from_secs(30);
        // Umschalt, Strg, Entf, Bild auf, Bild ab, Eingabe...: long names
        for (i, key) in [42, 54, 97, 111, 104, 109, 28, 96].into_iter().enumerate() {
            let at = start + Duration::from_millis(i as u64 * 400);
            for bounce in 0..2 {
                let at = at + Duration::from_millis(bounce * 160);
                tap(&mut app, key, at, 72);
                tap(&mut app, key, at + Duration::from_millis(88), 8);
            }
        }
        for (i, key) in [600, 601, 602].into_iter().enumerate() {
            tap(&mut app, key, start + Duration::from_secs(5 + i as u64), 60);
        }
        // Rollover, and Strg+W and friends for the Shortcuts view
        let at = start + Duration::from_secs(10);
        for key in [29, 17, 30, 31, 32] {
            app.process_event(&KeyEvent::new(KeyCode(key), KeyEventType::Press, at, 0));
        }
        for key in [17, 30, 31, 32, 29] {
            app.process_event(&KeyEvent::new(
                KeyCode(key),
                KeyEventType::Release,
                at + Duration::from_millis(500),
                0,
            ));
        }
        // Bild ab down for good
        app.process_event(&KeyEvent::new(
            KeyCode(109),
            KeyEventType::Press,
            start + Duration::from_secs(12),
            0,
        ));
        app.keyboard_disconnected("Logitech USB Receiver Consumer Control and Keyboard");
        app.refresh_findings();
        app
    }

    /// Ten findings of 300 characters each, no two words of them alike.
    fn long_findings() -> Vec<Finding> {
        (0..10u8)
            .map(|n| {
                let text = |part: &str, length: usize| {
                    let mut text = String::new();
                    for i in b'a'.. {
                        let (n, i) = (char::from(b'a' + n), char::from(i));
                        text.push_str(&format!("{part}-{n}-Schalter-{i}"));
                        if text.chars().count() >= length {
                            break;
                        }
                        text.push(' ');
                    }
                    text
                };
                Finding {
                    severity: if n % 2 == 0 {
                        Severity::Critical
                    } else {
                        Severity::Warning
                    },
                    category: "Switch bounce",
                    title: text("titel", 60),
                    detail: text("tasten", 110),
                    advice: text("rat", 130),
                    keys: Vec::new(),
                }
            })
            .collect()
    }

    fn finished_run(app: &mut App) {
        app.start_auto_test();
        while app.auto_test_running() {
            app.skip_auto_step();
        }
    }

    #[test]
    fn every_word_of_every_view_can_be_reached() {
        for size in SIZES {
            let mut app = busy_german_app();
            finished_run(&mut app);
            app.findings = long_findings();
            for view in AppView::all().iter().copied() {
                app.view = view;
                let shown = without_numbers(&whole_panel(&mut app, size));
                for row in app.current_results() {
                    for text in [row.label.trim_matches(['-', '=']), &row.value] {
                        let text = without_numbers(&words(text));
                        assert!(
                            shown.contains(&text),
                            "{view:?} at {size:?} does not show {text:?}:\n{shown}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn labels_never_run_into_their_values() {
        for size in SIZES {
            let mut app = busy_german_app();
            for view in AppView::all().iter().copied() {
                app.view = view;
                let shown = whole_panel(&mut app, size);
                for row in app.current_results() {
                    let (label, value) = (words(&row.label), words(&row.value));
                    if label.is_empty() || value.is_empty() || label.starts_with('-') {
                        continue;
                    }
                    assert!(
                        !shown.contains(&format!("{label}{value}")),
                        "{view:?} at {size:?}: {label}{value}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_tab_bar_shows_every_tab_with_the_key_that_opens_it() {
        for size in [(80, 24), (90, 24), (100, 30), (112, 30), (120, 40)] {
            for view in AppView::all().iter().copied() {
                let mut app = App::default();
                app.view = view;
                let buffer = render(&mut app, size);
                let bar = rows(&buffer)[0].clone();
                for key in ["1.", "2.", "3.", "4.", "5.", "6.", "7.", "8.", "9."] {
                    assert_eq!(bar.matches(key).count(), 1, "{key} at {size:?}: {bar}");
                }
                assert!(bar.contains("0.Auto"), "{size:?}: {bar}");
                assert!(bar.contains("?.Help"), "{size:?}: {bar}");
                // The current one stands out
                let selected: String = (0..size.0)
                    .filter(|x| buffer[(*x, 0)].fg == app.theme_colors.cyan)
                    .map(|x| buffer[(x, 0)].symbol())
                    .collect();
                let selected = selected.trim().trim_start_matches('.');
                assert!(
                    selected.len() >= 3 && view.name().starts_with(&selected[..3]),
                    "{view:?} at {size:?}: {selected:?}"
                );
            }
        }
    }

    #[test]
    fn a_narrow_tab_bar_shows_the_current_tab() {
        let mut app = App::default();
        for view in AppView::all().iter().copied() {
            app.view = view;
            let bar = rows(&render(&mut app, (40, 24)))[0].clone();
            let tab = format!("{}.{}", view.tab_key(), view.short_name());
            assert!(bar.contains(&tab), "{tab}: {bar}");
        }
    }

    #[test]
    fn the_status_message_never_covers_the_state_or_the_clock() {
        for size in SIZES {
            for message in [
                "Paused",
                "Keys here are test input - Ctrl+P pause, Ctrl+R reset, Ctrl+E export, Esc quit",
                "Keyboard disconnected: Logitech USB Receiver Consumer Control (no keyboard \
                 left) - auto test stopped, plug it in again and start over",
                "Taste \u{2190} klemmt \u{2013} l\u{f6}sen",
            ] {
                let mut app = App::default();
                app.view = AppView::Shortcuts;
                app.total_events = 12_345;
                app.set_status(message.to_string());
                let shown = words(&screen(&mut app, size));
                assert!(shown.contains(message), "{size:?}: {shown}");
                let bar = screen(&mut app, size).lines().last().unwrap().to_string();
                assert!(
                    bar.starts_with(" \u{25b6} RUNNING \u{2502} Shortcuts "),
                    "{bar}"
                );
                assert!(bar.contains(" 00:0"), "{bar}");
                assert!(bar.ends_with(" \u{2502} 12345 "), "{bar}");
            }
        }
    }

    #[test]
    fn help_shows_every_command() {
        for size in SIZES {
            let mut app = App::default();
            app.view = AppView::Help;
            let shown = whole_panel(&mut app, size);
            for command in [
                "Tab",
                "Esc",
                "Ctrl+P",
                "Ctrl+R",
                "Ctrl+E",
                "Ctrl+N",
                "Ctrl+C",
                "Run auto test",
                "Space",
                "r / R",
                "Save a report",
                "Settings",
                "Skip step",
                "Abort test",
                "Virtual:",
                "OEM:",
                "Timing",
            ] {
                assert!(shown.contains(command), "{command} at {size:?}:\n{shown}");
            }
        }
    }

    #[test]
    fn every_key_of_every_layout_lights_up_when_pressed() {
        let now = Instant::now();
        for layout in KeyboardLayout::ALL {
            let mut app = app_with(layout, "us");
            let on = app.theme_colors.key_on;
            for section in key_plan(layout, true, FormFactor::Full) {
                for key in section.keys {
                    app.process_event(&KeyEvent::new(key, KeyEventType::Press, now, 0));
                    for size in SIZES {
                        let buffer = render(&mut app, size);
                        let lit = (2..8)
                            .flat_map(|y| (0..size.0).map(move |x| (x, y)))
                            .any(|at| buffer[at].bg == on);
                        assert!(lit, "{layout:?} {key:?} at {size:?}");
                    }
                    app.process_event(&KeyEvent::new(key, KeyEventType::Release, now, 0));
                }
            }
        }
    }

    #[test]
    fn small_windows_do_not_panic() {
        let mut app = busy_german_app();
        app.set_status("Keyboard disconnected - plug it in again".to_string());
        for view in AppView::all().iter().copied().chain([AppView::Settings]) {
            app.view = view;
            for size in [
                (1, 1),
                (2, 3),
                (10, 4),
                (15, 9),
                (30, 40),
                (44, 20),
                (200, 5),
            ] {
                render(&mut app, size);
            }
        }
    }

    #[test]
    fn the_border_says_what_is_above_and_below() {
        let size = (80, 24);
        let count = |app: &mut App, arrow: char, key: &str| -> usize {
            let shown = screen(app, size);
            let Some((_, hint)) = shown.split_once(arrow) else {
                return 0;
            };
            let hint: Vec<&str> = hint.split_whitespace().take(4).collect();
            assert!(hint[3] == key && hint[1] == "more", "{hint:?}");
            hint[0].parse().unwrap()
        };
        // A keyboard drawn without arrow keys: only the hints have arrows
        let mut config = Config::default();
        config.keyboard.size = FormFactor::Compact60;
        let mut app = App::new(config);
        app.findings = long_findings();
        app.view = AppView::AutoTest;
        let (above, below) = ('\u{25b2}', '\u{25bc}');
        assert_eq!(count(&mut app, above, "Ctrl+U"), 0);
        let hidden = count(&mut app, below, "Ctrl+D");
        assert!(hidden > 40, "{hidden}");
        app.scroll.down(5);
        assert_eq!(count(&mut app, above, "Ctrl+U"), 5);
        assert_eq!(count(&mut app, below, "Ctrl+D"), hidden - 5);
        app.scroll.down(1000);
        assert_eq!(count(&mut app, above, "Ctrl+U"), hidden);
        assert_eq!(count(&mut app, below, "Ctrl+D"), 0);
        // It stops at the end: one line up shows
        app.scroll.up(1);
        assert_eq!(count(&mut app, below, "Ctrl+D"), 1);
        // Ctrl combos are what the Shortcuts view tests
        app.view = AppView::Shortcuts;
        assert!(count(&mut app, below, "PgDn") > 0);
    }

    #[test]
    fn a_new_view_or_step_starts_at_the_top() {
        let size = (80, 18);
        let mut app = App::default();
        app.set_input_source(InputSource::Evdev);
        app.start_auto_test();
        assert!(screen(&mut app, size).contains("Hands off"));
        app.scroll.down(3);
        assert!(!screen(&mut app, size).contains("Hands off"));
        // The next step's instructions must be seen
        app.skip_auto_step();
        assert!(screen(&mut app, size).contains("Press every key once"));
        app.view = AppView::Help;
        screen(&mut app, size);
        app.scroll.down(4);
        assert!(!screen(&mut app, size).contains("ANY VIEW"));
        app.view = AppView::OemKeys;
        screen(&mut app, size);
        app.view = AppView::Help;
        assert!(screen(&mut app, size).contains("ANY VIEW"));
    }

    #[test]
    fn the_selected_setting_is_always_in_sight() {
        let mut app = App::default();
        app.view = AppView::Settings;
        for size in [(80, 24), (80, 14)] {
            for selected in 0..app.settings_items().len() {
                app.settings_selected = selected;
                let shown = screen(&mut app, size);
                let label = app.settings_items()[selected].label.clone();
                assert!(shown.contains(&format!("\u{25b8} {label}")), "{shown}");
            }
        }
    }

    #[test]
    fn a_shortcut_warning_covers_no_result() {
        let mut app = busy_german_app();
        for view in AppView::all().iter().copied() {
            app.view = view;
            app.last_shortcut_time = None;
            let before = panel(&mut app, (80, 24));
            app.last_shortcut_combo = Some("Ctrl+Alt+Delete".to_string());
            app.last_shortcut_desc = Some("Task manager / log out".to_string());
            app.last_shortcut_time = Some(Instant::now());
            let shown = words(&screen(&mut app, (80, 24)));
            assert!(
                shown.contains("Ctrl+Alt+Delete - Task manager / log out"),
                "{shown}"
            );
            let after = panel(&mut app, (80, 24));
            let numberless = |rows: &[String]| without_numbers(&rows.join("\n"));
            assert_eq!(numberless(&before), numberless(&after), "{view:?}");
        }
    }

    #[test]
    fn the_drawing_says_what_its_colours_mean() {
        for size in SIZES {
            let mut app = busy_german_app();
            let border = |app: &mut App| rows(&render(app, size))[1].clone();
            let plain = border(&mut app);
            for meaning in ["held down", "pressed before", "not pressed yet"] {
                assert!(plain.contains(meaning), "{plain}");
            }
            app.start_auto_test();
            let sweep = border(&mut app);
            for meaning in ["held down", "checked", "never registered"] {
                assert!(sweep.contains(meaning), "{sweep}");
            }
        }
    }

    /// The colour behind the key labelled `label` in the drawing.
    fn key_color(app: &mut App, label: &str) -> ratatui::style::Color {
        let buffer = render(app, (120, 40));
        let mut cells = (2..8).flat_map(|y| (1..119).map(move |x| (x, y)));
        let at = cells.find(|at| buffer[*at].symbol() == label);
        buffer[at.unwrap_or_else(|| panic!("no key {label}"))].bg
    }

    /// The line above the drawing.
    fn color_legend(app: &mut App) -> String {
        rows(&render(app, (120, 40)))[1].clone()
    }

    /// The keys of the main block of an ANSI keyboard but those in `dead`,
    /// tapped in the sweep. Returns when the last one was.
    fn sweep_without(app: &mut App, dead: &[u16]) -> Instant {
        app.start_auto_test();
        let mut now = Instant::now() + crate::tests::IDLE_DURATION;
        app.auto_test.tick_at(now);
        let main = key_plan(KeyboardLayout::Ansi, true, FormFactor::Full).remove(0);
        for key in main.keys.iter().filter(|k| !dead.contains(&k.0)) {
            now += Duration::from_millis(100);
            tap(app, key.0, now, 60);
        }
        app.refresh_findings();
        now
    }

    #[test]
    fn a_stopped_sweep_is_drawn_with_the_keys_it_missed() {
        let mut app = app_with(KeyboardLayout::Ansi, "us");
        let colors = app.theme_colors;
        sweep_without(&mut app, &[37, 38]);
        app.abort_auto_test();
        assert_eq!(AutoTest::failed_keys(&app.findings).len(), 2);
        assert_eq!(key_color(&mut app, "K"), colors.red);
        assert_eq!(key_color(&mut app, "L"), colors.red);
        assert_eq!(key_color(&mut app, "J"), colors.key_verified);
        let legend = color_legend(&mut app);
        assert!(legend.contains("never registered"), "{legend}");

        // One stopped before the sweep has no such keys to show
        let mut app = app_with(KeyboardLayout::Ansi, "us");
        app.start_auto_test();
        tap(&mut app, 36, Instant::now(), 60);
        app.abort_auto_test();
        assert_eq!(key_color(&mut app, "J"), colors.key_used);
        assert_eq!(key_color(&mut app, "K"), colors.key_off);
        let legend = color_legend(&mut app);
        assert!(legend.contains("pressed before"), "{legend}");
    }

    #[test]
    fn a_key_that_registers_after_the_run_is_drawn_as_checked() {
        let mut app = app_with(KeyboardLayout::Ansi, "us");
        let colors = app.theme_colors;
        let now = sweep_without(&mut app, &[37, 38]) + Duration::from_secs(300);
        app.auto_test.tick_at(now);
        while app.auto_test_running() {
            app.skip_auto_step();
        }
        app.refresh_findings();
        assert_eq!(key_color(&mut app, "K"), colors.red);
        tap(&mut app, 37, now, 60);
        app.refresh_findings();
        assert_eq!(key_color(&mut app, "K"), colors.key_verified);
        assert_eq!(key_color(&mut app, "L"), colors.red);
        // Every colour drawn is one that the line above explains
        let buffer = render(&mut app, (120, 40));
        for at in (2..8).flat_map(|y| (1..119).map(move |x| (x, y))) {
            assert_ne!(buffer[at].bg, colors.key_used, "{at:?}");
        }
    }

    #[test]
    fn keys_the_sweep_still_asks_for_are_not_drawn_as_checked() {
        let mut app = app_with(KeyboardLayout::Ansi, "us");
        let colors = app.theme_colors;
        let checked = |app: &mut App, label| key_color(app, label) == colors.key_verified;
        app.start_auto_test();
        // Pressed too early, in the idle check: the sweep wants it again
        let now = Instant::now();
        tap(&mut app, 37, now, 60);
        let mut now = now + crate::tests::IDLE_DURATION;
        app.auto_test.tick_at(now);
        // The Copilot key sends left Win and left Shift: it checks neither
        now += Duration::from_millis(100);
        for (kind, after) in [(KeyEventType::Press, 0), (KeyEventType::Release, 60)] {
            for key in [125, 42, 193] {
                let at = now + Duration::from_millis(after);
                app.process_event(&KeyEvent::new(KeyCode(key), kind, at, 0));
            }
        }
        now += Duration::from_millis(100);
        tap(&mut app, 36, now, 60);
        app.refresh_findings();
        assert!(checked(&mut app, "J"));
        assert!(!checked(&mut app, "K"));
        assert!(app.auto_test.sweep_missing().contains(&KeyCode(42)));
        let shift = |app: &mut App| {
            let buffer = render(app, (120, 40));
            let mut cells = (2..8).flat_map(|y| (1..119).map(move |x| (x, y)));
            buffer[cells.find(|at| buffer[*at].symbol() == "\u{21e7}").unwrap()].bg
        };
        assert_eq!(shift(&mut app), colors.key_off);
        app.abort_auto_test();
        assert_ne!(shift(&mut app), colors.key_verified);
    }

    #[test]
    fn settings_can_be_read_and_saved_in_a_narrow_window() {
        for size in [(40, 24), (44, 24), (52, 24), (60, 24), (80, 24), (120, 40)] {
            let mut app = App::default();
            app.view = AppView::Settings;
            let title = panel_title(&mut app, size);
            for part in ["Settings", "s save", "Esc back"] {
                assert!(title.contains(part), "{size:?}: {title}");
            }
            for selected in 0..app.settings_items().len() {
                app.settings_selected = selected;
                // Every value the setting can have (the numbers: a few)
                for _ in 0..40 {
                    app.adjust_setting(true);
                    let shown = panel(&mut app, size);
                    for (item, row) in app.settings_items().iter().zip(&shown) {
                        assert!(
                            row.contains(&item.label) && row.contains(&format!(" {}", item.value)),
                            "{size:?}: '{} {}' is '{row}'",
                            item.label,
                            item.value
                        );
                    }
                }
            }
        }
        // A window as low as it is narrow keeps the selection and the keys
        let mut app = App::default();
        app.view = AppView::Settings;
        app.settings_selected = app.settings_items().len() - 1;
        for size in [(40, 10), (80, 10)] {
            let shown = screen(&mut app, size);
            assert!(shown.contains("\u{25b8} Key Labels"), "{shown}");
            assert!(shown.contains("s save, Esc back"), "{shown}");
            assert!(shown.contains("more lines: \u{2191}"), "{shown}");
        }
    }

    /// The panel's upper border.
    fn panel_title(app: &mut App, size: (u16, u16)) -> String {
        let rows = rows(&render(app, size));
        rows.iter().rfind(|r| r.starts_with('╭')).unwrap().clone()
    }
}
