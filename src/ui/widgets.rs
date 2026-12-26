//! Custom TUI widgets

use super::theme::ThemeColors;
use super::AppView;
use crate::tests::{ResultStatus, TestResult};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    symbols::border,
    text::{Line, Span},
    widgets::{Block, Borders, StatefulWidget, Widget},
};

/// Columns a text takes on the screen.
fn columns(text: &str) -> usize {
    Span::raw(text).width()
}

/// Break a text at its spaces into lines of at most `rest` columns, the
/// first one of at most `first`. Only a word longer than a line is split.
fn wrap(text: &str, first: usize, rest: usize) -> Vec<String> {
    let rest = rest.max(2);
    let mut lines = vec![String::new()];
    let mut room = first;
    for word in text.split(' ') {
        let line = lines.last_mut().expect("starts with one line");
        let gap = usize::from(!line.is_empty());
        if gap + columns(word) <= room {
            line.push_str(&" "[..gap]);
            line.push_str(word);
            room -= gap + columns(word);
            continue;
        }
        if !line.is_empty() || room < rest {
            lines.push(String::new());
            room = rest;
        }
        for c in word.chars() {
            let width = columns(c.encode_utf8(&mut [0; 4]));
            if width > room {
                lines.push(String::new());
                room = rest;
            }
            lines.last_mut().expect("starts with one line").push(c);
            room -= width;
        }
    }
    lines
}

/// Spaces at the start of a text.
fn indent(text: &str) -> usize {
    text.len() - text.trim_start_matches(' ').len()
}

/// How far a panel is scrolled down. Drawing the panel keeps it within what
/// there is to show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Scroll {
    /// The first line shown
    first: usize,
    /// How many lines fit, as of the last drawing
    fit: usize,
}

impl Scroll {
    /// Move up (towards the start) by some lines.
    pub fn up(&mut self, lines: usize) {
        self.first = self.first.saturating_sub(lines);
    }

    /// Move down by some lines.
    pub fn down(&mut self, lines: usize) {
        self.first = self.first.saturating_add(lines);
    }

    /// Lines of a page: a panel's worth, less two to read on from.
    pub fn page(&self) -> usize {
        self.fit.saturating_sub(2).max(1)
    }
}

/// A bordered panel showing as many of its lines as fit, from where it is
/// scrolled to. Its border says how many there are above and below, and how
/// to get there.
struct ScrollPanel<'a> {
    title: String,
    lines: Vec<Line<'a>>,
    border: Color,
    colors: ThemeColors,
    /// What scrolls up and what scrolls down
    keys: (&'static str, &'static str),
}

/// What scrolls the panel of nearly every view.
const SCROLL_KEYS: (&str, &str) = ("Ctrl+U or mouse wheel", "Ctrl+D or mouse wheel");

impl ScrollPanel<'_> {
    fn render(self, area: Rect, buf: &mut Buffer, scroll: &mut Scroll) {
        scroll.fit = area.height.saturating_sub(2) as usize;
        scroll.first = scroll
            .first
            .min(self.lines.len().saturating_sub(scroll.fit));
        let above = scroll.first;
        let below = self.lines.len().saturating_sub(above + scroll.fit);
        let hint = |arrow, count, key| {
            let lines = if count == 1 { "line" } else { "lines" };
            Line::styled(
                format!(" {arrow} {count} more {lines}: {key} "),
                Style::default().fg(self.colors.yellow),
            )
        };
        let mut block = Block::default()
            .title(format!(" {} ", self.title))
            .borders(Borders::ALL)
            .border_set(border::ROUNDED)
            .border_style(Style::default().fg(self.border));
        if above > 0 {
            block = block.title_top(hint("\u{25b2}", above, self.keys.0).right_aligned());
        }
        if below > 0 {
            block = block.title_bottom(hint("\u{25bc}", below, self.keys.1).right_aligned());
        }
        let inner = block.inner(area);
        block.render(area, buf);
        for (y, line) in (inner.top()..inner.bottom()).zip(self.lines.iter().skip(above)) {
            buf.set_line(inner.x, y, line, inner.width);
        }
    }
}

/// Columns of the sign in front of a row, and of its label.
const SIGN: usize = 3;
const LABEL: usize = 18;

/// Widget for displaying test results. Long rows are wrapped; what does not
/// fit is reached by scrolling.
pub struct ResultsPanel<'a> {
    results: &'a [TestResult],
    title: &'a str,
    colors: ThemeColors,
    keys: (&'static str, &'static str),
}

impl<'a> ResultsPanel<'a> {
    pub fn new(results: &'a [TestResult], title: &'a str) -> Self {
        Self {
            results,
            title,
            colors: ThemeColors::dark(),
            keys: SCROLL_KEYS,
        }
    }

    pub fn theme(mut self, colors: ThemeColors) -> Self {
        self.colors = colors;
        self
    }

    /// What scrolls the panel up and down, for its border to name.
    pub fn scroll_keys(mut self, up: &'static str, down: &'static str) -> Self {
        self.keys = (up, down);
        self
    }

    fn status_style(&self, status: ResultStatus) -> (Color, &'static str) {
        match status {
            ResultStatus::Ok => (self.colors.green, "✓"),
            ResultStatus::Warning => (self.colors.yellow, "!"),
            ResultStatus::Error => (self.colors.red, "✗"),
            ResultStatus::Info => (self.colors.fg, "·"),
        }
    }

    /// The lines of one result in a panel `width` columns wide.
    fn lines(&self, result: &TestResult, width: usize) -> Vec<Line<'static>> {
        let TestResult { label, value, .. } = result;
        if label.starts_with("---") || label.starts_with("===") {
            let heading = label.trim_matches(['-', '=']).trim();
            return vec![Line::styled(
                format!(" {heading} {value}"),
                Style::default()
                    .fg(self.colors.cyan)
                    .add_modifier(Modifier::BOLD),
            )];
        }
        if label.is_empty() && value.is_empty() {
            return vec![Line::default()];
        }
        let (color, sign) = self.status_style(result.status);
        let fg = Style::default().fg(self.colors.fg);
        if label.trim().is_empty() {
            // Belongs to the row above it: indented text over the full width
            let left = SIGN + indent(label) + indent(value);
            let text = value.trim_start_matches(' ');
            let arrow = if text.starts_with("→ ") { 2 } else { 0 };
            let room = width.saturating_sub(left);
            return wrap(text, room, room.saturating_sub(arrow))
                .into_iter()
                .enumerate()
                .map(|(i, text)| {
                    let left = left + if i == 0 { 0 } else { arrow };
                    Line::styled(format!("{:left$}{text}", ""), fg.fg(color))
                })
                .collect();
        }
        // The value goes on below itself, or below the label where a narrow
        // window leaves no column for it
        let gap = LABEL.saturating_sub(columns(label)) + 1;
        let start = SIGN + columns(label) + gap;
        let left = if width >= 50 { SIGN + LABEL + 1 } else { 5 };
        let value_style = Style::default().fg(color).add_modifier(Modifier::BOLD);
        let sign_color = match result.status {
            ResultStatus::Info => self.colors.dim,
            _ => color,
        };
        wrap(
            value,
            width.saturating_sub(start),
            width.saturating_sub(left),
        )
        .into_iter()
        .enumerate()
        .map(|(i, text)| {
            if i > 0 {
                return Line::styled(format!("{:left$}{text}", ""), value_style);
            }
            Line::from(vec![
                Span::styled(format!(" {sign} "), Style::default().fg(sign_color)),
                Span::styled(format!("{label}{:gap$}", ""), fg),
                Span::styled(text, value_style),
            ])
        })
        .collect()
    }
}

impl StatefulWidget for ResultsPanel<'_> {
    type State = Scroll;

    fn render(self, area: Rect, buf: &mut Buffer, scroll: &mut Scroll) {
        let width = area.width.saturating_sub(2) as usize;
        ScrollPanel {
            title: self.title.to_string(),
            lines: self
                .results
                .iter()
                .flat_map(|r| self.lines(r, width))
                .collect(),
            border: self.colors.dim,
            colors: self.colors,
            keys: self.keys,
        }
        .render(area, buf, scroll);
    }
}

/// A heading of the help screen and its `(key, what it does)` lines.
type HelpSection = (&'static str, &'static [(&'static str, &'static str)]);

/// The help screen's left column, or its first half in a narrow window.
const HELP_LEFT: [HelpSection; 3] = [
    (
        "ANY VIEW",
        &[
            ("Tab", "Next view, Shift+Tab back"),
            ("Esc", "Quit (Ctrl+C too)"),
            ("Ctrl+P", "Pause / resume"),
            ("Ctrl+R", "Reset current test"),
            ("Ctrl+E", "Save a report"),
            ("Ctrl+D U", "Scroll (or mouse wheel)"),
        ],
    ),
    (
        "AUTO TEST",
        &[
            ("Ctrl+N", "Skip step"),
            ("Ctrl+C", "Abort test"),
            ("Enter", "After it: commands back"),
        ],
    ),
    (
        "TEST VIEWS 2-9",
        &[
            ("keys", "Every other key is test input"),
            (
                "7",
                "Shortcuts: Ctrl combos are test input too; PgUp and PgDn scroll",
            ),
            ("8", "Virtual: v sends test keys"),
            (
                "9",
                "OEM: a adds the last unknown key as FN, f FN mode, c clears",
            ),
        ],
    ),
];

const HELP_RIGHT: [HelpSection; 2] = [
    (
        "DASHBOARD / AUTO / HELP",
        &[
            ("A", "Run auto test"),
            ("1-9 0", "Jump to view (m: on/off)"),
            ("Space", "Pause"),
            ("r / R", "Reset current / all"),
            ("e  q", "Save a report, quit"),
            ("S t ?", "Settings, theme, help"),
            ("PgUp Dn", "Scroll (arrows too)"),
        ],
    ),
    (
        "VIEWS",
        &[
            ("1", "Dashboard: overview"),
            ("2", "Polling: report rate"),
            ("3", "Bounce: worn switches"),
            ("4", "Sticky: stuck keys"),
            ("5", "NKRO: keys held at once"),
            ("6", "Timing: typing rhythm"),
            ("7", "Shortcuts: key combos"),
            ("8", "Virtual: injected keys"),
            ("9", "OEM/FN: laptop keys"),
            ("0", "Auto: checks everything"),
        ],
    ),
];

/// Widget for the help screen
pub struct HelpPanel {
    colors: ThemeColors,
}

impl HelpPanel {
    pub fn new() -> Self {
        Self {
            colors: ThemeColors::dark(),
        }
    }

    pub fn theme(mut self, colors: ThemeColors) -> Self {
        self.colors = colors;
        self
    }

    /// Sections one below the other, in a column `width` wide.
    fn column(&self, sections: &[HelpSection], width: usize) -> Vec<Line<'static>> {
        const KEYS: usize = 12;
        let mut lines = Vec::new();
        for (heading, entries) in sections {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(Line::styled(
                format!("  {heading}"),
                Style::default()
                    .fg(self.colors.cyan)
                    .add_modifier(Modifier::BOLD),
            ));
            for (key, what) in *entries {
                let room = width.saturating_sub(KEYS + 1);
                for (i, text) in wrap(what, room, room).into_iter().enumerate() {
                    let key = if i == 0 { *key } else { "" };
                    lines.push(Line::from(vec![
                        Span::styled(
                            format!("  {key:<9} "),
                            Style::default().fg(self.colors.yellow),
                        ),
                        Span::styled(text, Style::default().fg(self.colors.fg)),
                    ]));
                }
            }
        }
        lines
    }
}

impl Default for HelpPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl StatefulWidget for HelpPanel {
    type State = Scroll;

    fn render(self, area: Rect, buf: &mut Buffer, scroll: &mut Scroll) {
        let width = area.width.saturating_sub(2) as usize;
        let lines = if width >= 70 {
            // Two columns side by side
            let half = width / 2;
            let left = self.column(&HELP_LEFT, half);
            let right = self.column(&HELP_RIGHT, half);
            (0..left.len().max(right.len()))
                .map(|i| {
                    let mut line = left.get(i).cloned().unwrap_or_default();
                    line.push_span(" ".repeat(half.saturating_sub(line.width())));
                    line.extend(right.get(i).cloned().unwrap_or_default().spans);
                    line
                })
                .collect()
        } else {
            let mut lines = self.column(&HELP_LEFT, width);
            lines.push(Line::default());
            lines.extend(self.column(&HELP_RIGHT, width));
            lines
        };
        ScrollPanel {
            title: format!("⌨ Help (v{})", env!("CARGO_PKG_VERSION")),
            lines,
            border: self.colors.cyan,
            colors: self.colors,
            keys: SCROLL_KEYS,
        }
        .render(area, buf, scroll);
    }
}

/// Status bar widget
pub struct StatusBar<'a> {
    state: &'a str,
    view: &'a str,
    elapsed: &'a str,
    events: u64,
    message: Option<&'a str>,
    colors: ThemeColors,
}

impl<'a> StatusBar<'a> {
    pub fn new(state: &'a str, view: &'a str, elapsed: &'a str, events: u64) -> Self {
        Self {
            state,
            view,
            elapsed,
            events,
            message: None,
            colors: ThemeColors::dark(),
        }
    }

    pub fn message(mut self, message: Option<&'a str>) -> Self {
        self.message = message;
        self
    }

    pub fn theme(mut self, colors: ThemeColors) -> Self {
        self.colors = colors;
        self
    }
}

impl StatusBar<'_> {
    /// What the bar says on its left and on its right.
    fn ends(&self) -> (String, String) {
        (
            format!(" {} \u{2502} {}", self.state, self.view),
            format!("{} \u{2502} {} ", self.elapsed, self.events),
        )
    }

    /// Columns between the two, less a gap on either side.
    fn room(&self, width: u16) -> usize {
        let (left, right) = self.ends();
        (width as usize).saturating_sub(2 + columns(&left) + columns(&right) + 4)
    }

    /// Rows the bar takes in a window `width` columns wide: a message too
    /// long for the space between the state and the clock goes above them.
    pub fn height(&self, width: u16) -> u16 {
        let message = self.message.unwrap_or_default();
        if columns(message) <= self.room(width) {
            1
        } else {
            1 + wrap(message, width as usize, width as usize).len() as u16
        }
    }
}

impl<'a> Widget for StatusBar<'a> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let bg = Style::default().bg(self.colors.bg).fg(self.colors.fg);
        let yellow = bg.fg(self.colors.yellow);
        for row in area.rows() {
            buf.set_string(row.x, row.y, " ".repeat(row.width as usize), bg);
        }
        let Some(bar) = area.rows().next_back() else {
            return;
        };
        let (left, right) = self.ends();

        if let Some(msg) = self.message {
            let room = self.room(area.width);
            if columns(msg) <= room {
                let x = bar.x + (2 + columns(&left) + 2 + (room - columns(msg)) / 2) as u16;
                buf.set_string(x, bar.y, msg, yellow);
            } else {
                let width = area.width as usize;
                for (row, line) in area.rows().zip(wrap(msg, width, width)) {
                    if row != bar {
                        buf.set_string(row.x, row.y, line, yellow);
                    }
                }
            }
        }

        let (icon, color) = if self.state == "RUNNING" {
            ("▶", self.colors.green)
        } else {
            ("▪", self.colors.yellow)
        };
        // A window too narrow for both keeps the state
        let line = Line::from(vec![
            Span::raw(" "),
            Span::styled(icon, bg.fg(color)),
            Span::styled(left, bg.add_modifier(Modifier::BOLD)),
        ]);
        buf.set_line(bar.x, bar.y, &line, bar.width);
        if line.width() + columns(&right) <= bar.width as usize {
            buf.set_string(bar.right() - columns(&right) as u16, bar.y, &right, bg);
        }
    }
}

/// The views' tabs, each with the key that opens it. In a window too narrow
/// for the names they are abbreviated, and one too narrow for that shows the
/// tabs around the current one.
pub struct TabBar {
    current: AppView,
    colors: ThemeColors,
}

impl TabBar {
    pub fn new(current: AppView) -> Self {
        Self {
            current,
            colors: ThemeColors::dark(),
        }
    }

    pub fn theme(mut self, colors: ThemeColors) -> Self {
        self.colors = colors;
        self
    }

    /// The names to show in `width` columns, the space between them, and how
    /// many of the first tabs to leave out.
    fn fit(&self, width: usize) -> (Vec<&'static str>, usize, usize) {
        let views = AppView::tab_views();
        let needed = |names: &[&str], gap: usize| {
            names.iter().map(|n| 2 + columns(n) + gap).sum::<usize>() - gap
        };
        let full: Vec<&str> = views.iter().map(|v| v.name()).collect();
        let short: Vec<&str> = views.iter().map(|v| v.short_name()).collect();
        for (names, gap) in [(&full, 2), (&full, 1), (&short, 1)] {
            if needed(names, gap) <= width {
                return (names.clone(), gap, 0);
            }
        }
        let current = self.current.index().min(views.len() - 1);
        let skipped = (0..current)
            .find(|first| needed(&short[*first..=current], 1) <= width)
            .unwrap_or(current);
        (short, 1, skipped)
    }
}

impl Widget for TabBar {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let bg = Style::default().bg(self.colors.bg);
        let (names, gap, skipped) = self.fit(area.width as usize);
        let mut line = Line::default();
        for (view, name) in AppView::tab_views().iter().zip(names).skip(skipped) {
            let (key, text) = if *view == self.current {
                let bold = bg.add_modifier(Modifier::BOLD);
                (bold.fg(self.colors.yellow), bold.fg(self.colors.cyan))
            } else {
                (bg.fg(self.colors.dim), bg.fg(self.colors.dim))
            };
            line.push_span(Span::styled(view.tab_key().to_string(), key));
            line.push_span(Span::styled(format!(".{name}"), text));
            line.push_span(" ".repeat(gap));
        }
        for row in area.rows() {
            buf.set_style(row, bg);
            buf.set_line(row.x, row.y, &line, row.width);
        }
    }
}

/// Settings panel widget for in-app configuration
pub struct SettingsPanel<'a> {
    items: &'a [SettingsItem],
    selected: usize,
    colors: ThemeColors,
}

/// A single setting in the settings panel
pub struct SettingsItem {
    pub label: String,
    pub value: String,
    pub editable: bool,
}

impl<'a> SettingsPanel<'a> {
    pub fn new(items: &'a [SettingsItem], selected: usize) -> Self {
        Self {
            items,
            selected,
            colors: ThemeColors::dark(),
        }
    }

    pub fn theme(mut self, colors: ThemeColors) -> Self {
        self.colors = colors;
        self
    }
}

impl<'a> Widget for SettingsPanel<'a> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        // The values line up in a column. In a narrow window it moves left
        // until they fit, past the ends of the shorter labels
        let width = area.width.saturating_sub(2) as usize;
        let widest = self.items.iter().map(|i| columns(&i.value)).max();
        let label_column = 29.min(width.saturating_sub(2 + 1 + widest.unwrap_or(0)));
        let lines = self
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let (cursor, label, value) = if i == self.selected {
                    ("▸ ", self.colors.cyan, self.colors.yellow)
                } else {
                    ("  ", self.colors.fg, self.colors.fg)
                };
                let weight = if i == self.selected {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                };
                Line::from(vec![
                    Span::styled(cursor, Style::default().fg(self.colors.cyan)),
                    Span::styled(
                        format!("{:<label_column$} ", item.label),
                        Style::default().fg(label).add_modifier(weight),
                    ),
                    Span::styled(&item.value, Style::default().fg(value).add_modifier(weight)),
                ])
            })
            .collect();
        // Where the selection is always in sight
        let rows = area.height.saturating_sub(2) as usize;
        let mut scroll = Scroll::default();
        scroll.down((self.selected + 1).saturating_sub(rows));
        // How to save must be seen, beside the hint that there is more above
        let more_above = if scroll.first > 0 { 19 } else { 0 };
        let titles = [
            "⚙ Settings - ↑↓ select, ←→ change, s save, Esc back",
            "⚙ Settings: ↑↓←→, s save, Esc back",
            "s save, Esc back",
        ];
        let fits = |title: &&str| columns(title) + 2 + more_above <= width;
        ScrollPanel {
            title: titles
                .into_iter()
                .find(fits)
                .unwrap_or(titles[2])
                .to_string(),
            lines,
            border: self.colors.cyan,
            colors: self.colors,
            keys: ("↑", "↓"),
        }
        .render(area, buf, &mut scroll);
    }
}

/// Shortcut warning - displayed in any view when a shortcut is detected. It
/// takes the place of the panel's upper border, so that it covers nothing the
/// user is reading.
pub struct ShortcutOverlay<'a> {
    combo: &'a str,
    description: Option<&'a str>,
    colors: ThemeColors,
}

impl<'a> ShortcutOverlay<'a> {
    pub fn new(combo: &'a str) -> Self {
        Self {
            combo,
            description: None,
            colors: ThemeColors::dark(),
        }
    }

    pub fn description(mut self, desc: Option<&'a str>) -> Self {
        self.description = desc;
        self
    }

    pub fn theme(mut self, colors: ThemeColors) -> Self {
        self.colors = colors;
        self
    }
}

impl<'a> Widget for ShortcutOverlay<'a> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let style = Style::default().bg(self.colors.bg).fg(self.colors.yellow);
        let mut line = Line::styled(
            format!(" ⚡ {} ", self.combo),
            style.add_modifier(Modifier::BOLD),
        );
        if let Some(desc) = self.description {
            line.push_span(Span::styled(format!("- {desc} "), style));
        }
        let width = (line.width() as u16).min(area.width.saturating_sub(2));
        if width > 0 && area.height > 0 {
            buf.set_line(area.right() - 1 - width, area.y, &line, width);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_wraps_at_spaces_and_by_columns() {
        assert_eq!(wrap("one two three", 7, 7), ["one two", "three"]);
        assert_eq!(wrap("one two three", 3, 9), ["one", "two three"]);
        // No room beside the label: the value starts on the next line
        assert_eq!(wrap("one two", 0, 7), ["", "one two"]);
        assert_eq!(wrap("a  b", 9, 9), ["a  b"]);
        assert_eq!(wrap("", 9, 9), [""]);
        // Only a word that fits on no line is split
        assert_eq!(wrap("x abcdefgh", 4, 4), ["x", "abcd", "efgh"]);
        assert_eq!(wrap("abcdefgh", 4, 4), ["abcd", "efgh"]);
        // A CJK character is two columns wide
        assert_eq!(wrap("\u{7121}\u{5909}\u{6f22}", 4, 4).len(), 2);
        // A window with no room at all still ends
        assert_eq!(wrap("ab", 0, 0), ["", "ab"]);
    }

    #[test]
    fn long_rows_line_up_below_their_text() {
        let results = [
            TestResult::error("Dead keys", "one two three four five six seven eight nine"),
            TestResult::info(
                "",
                "  \u{2192} clean the switch, or replace it if that did not help",
            ),
            TestResult::info("Longer than its column", "value"),
        ];
        let panel = ResultsPanel::new(&results, "Auto");
        let text = |result, width| -> Vec<String> {
            let lines = panel.lines(result, width);
            lines.iter().map(|l| l.to_string()).collect()
        };
        assert_eq!(
            text(&results[0], 50),
            [
                " \u{2717} Dead keys          one two three four five six",
                "                      seven eight nine",
            ]
        );
        assert_eq!(
            text(&results[1], 40),
            [
                "     \u{2192} clean the switch, or replace it",
                "       if that did not help",
            ]
        );
        assert_eq!(
            text(&results[2], 80),
            [" \u{b7} Longer than its column value"]
        );
        // A narrow window has no column for the values
        for line in text(&results[0], 30) {
            assert!(line.chars().count() <= 30, "{line}");
        }
    }

    #[test]
    fn scrolling_stops_at_both_ends() {
        let colors = ThemeColors::dark();
        let mut scroll = Scroll::default();
        let draw = |scroll: &mut Scroll| {
            let area = Rect::new(0, 0, 60, 12);
            let mut buf = Buffer::empty(area);
            ScrollPanel {
                title: "Panel".to_string(),
                lines: (0..25).map(|i| Line::raw(format!("line {i}"))).collect(),
                border: colors.dim,
                colors,
                keys: SCROLL_KEYS,
            }
            .render(area, &mut buf, scroll);
        };
        scroll.up(3);
        draw(&mut scroll);
        assert_eq!(scroll, Scroll { first: 0, fit: 10 });
        assert_eq!(scroll.page(), 8);
        scroll.down(500);
        draw(&mut scroll);
        assert_eq!(scroll.first, 15);
        scroll.up(1);
        draw(&mut scroll);
        assert_eq!(scroll.first, 14);
    }
}
