//! Visual keyboard layout rendering

use super::theme::ThemeColors;
use crate::keyboard::coverage::KeySection;
use crate::keyboard::layout::{layout_rows, KeyboardLayout};
use crate::keyboard::legends::Legend;
use crate::keyboard::{KeyCode, KeyboardState};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Widget,
};
use std::collections::HashSet;

/// Terminal rows the drawing needs: the function row and the main block.
pub const VISUAL_ROWS: u16 = 6;

/// Visual representation of a keyboard
pub struct KeyboardVisual<'a> {
    keyboard_state: &'a KeyboardState,
    colors: ThemeColors,
    layout: KeyboardLayout,
    /// The blocks of keys to draw
    sections: Vec<KeySection>,
    /// Keys verified by the auto-test sweep (highlighted distinctly)
    verified: Option<&'a HashSet<KeyCode>>,
    /// Keys the finished sweep missed (highlighted as faults)
    missing: Option<&'a HashSet<KeyCode>>,
}

/// How big the keys are drawn, which depends on the terminal's width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Scale {
    /// Columns from one letter key to the next, the gap included
    pitch: u16,
}

impl Scale {
    /// Four columns a key
    const WIDE: Scale = Scale { pitch: 5 };
    /// Two columns a key: a full-size keyboard on an 80-column terminal
    const COMPACT: Scale = Scale { pitch: 3 };

    /// Columns of a key `half_keys` wide with the gap after it.
    fn span(self, half_keys: u16) -> u16 {
        (self.pitch * half_keys).div_ceil(2)
    }
}

/// A key placed in the drawing.
struct Placed {
    label: &'static str,
    code: KeyCode,
    x: u16,
    y: u16,
    width: u16,
}

/// Half keys from the left edge to the navigation block and to the numpad.
const MAIN_HALVES: u16 = 30;
const NAV_HALVES: u16 = 6;
const NUMPAD_HALVES: u16 = 8;

/// `(column, row, label, code, width)` in keys, relative to the block.
type BlockKey = (u16, u16, &'static str, u16, u16);

#[rustfmt::skip]
const FUNCTION_KEYS: [BlockKey; 12] = [
    (0, 0, "F1", 59, 1), (1, 0, "F2", 60, 1), (2, 0, "F3", 61, 1), (3, 0, "F4", 62, 1),
    (4, 0, "F5", 63, 1), (5, 0, "F6", 64, 1), (6, 0, "F7", 65, 1), (7, 0, "F8", 66, 1),
    (8, 0, "F9", 67, 1), (9, 0, "F10", 68, 1), (10, 0, "F11", 87, 1), (11, 0, "F12", 88, 1),
];
#[rustfmt::skip]
const NAVIGATION_KEYS: [BlockKey; 9] = [
    (0, 0, "Prt", 99, 1), (1, 0, "Scr", 70, 1), (2, 0, "Pau", 119, 1),
    (0, 1, "Ins", 110, 1), (1, 1, "Hom", 102, 1), (2, 1, "PgU", 104, 1),
    (0, 2, "Del", 111, 1), (1, 2, "End", 107, 1), (2, 2, "PgD", 109, 1),
];
#[rustfmt::skip]
const ARROW_KEYS: [BlockKey; 4] = [
    (1, 4, "\u{25B2}", 103, 1), // ▲
    (0, 5, "\u{25C0}", 105, 1), // ◀
    (1, 5, "\u{25BC}", 108, 1), // ▼
    (2, 5, "\u{25B6}", 106, 1), // ▶
];
#[rustfmt::skip]
const NUMPAD_KEYS: [BlockKey; 17] = [
    (0, 1, "Num", 69, 1), (1, 1, "/", 98, 1), (2, 1, "*", 55, 1), (3, 1, "-", 74, 1),
    (0, 2, "7", 71, 1), (1, 2, "8", 72, 1), (2, 2, "9", 73, 1), (3, 2, "+", 78, 1),
    (0, 3, "4", 75, 1), (1, 3, "5", 76, 1), (2, 3, "6", 77, 1),
    (0, 4, "1", 79, 1), (1, 4, "2", 80, 1), (2, 4, "3", 81, 1), (3, 4, "\u{21B5}", 96, 1),
    (0, 5, "0", 82, 2), (2, 5, ".", 83, 1),
];

/// The two-column form of a label too long for the compact drawing.
fn compact_label(label: &'static str) -> &'static str {
    match label {
        "F10" => "10",
        "F11" => "11",
        "F12" => "12",
        "Esc" => "Es",
        "Ctl" => "Ct",
        "Alt" => "Al",
        "Prt" => "Ps",
        "Scr" => "SL",
        "Pau" => "Pa",
        "Ins" => "In",
        "Hom" => "Ho",
        "PgU" => "P\u{2191}",
        "Del" => "De",
        "End" => "En",
        "PgD" => "P\u{2193}",
        "Num" => "NL",
        "\u{2500}\u{2500}\u{2500}\u{2500}" => "\u{2500}\u{2500}",
        other => other,
    }
}

impl<'a> KeyboardVisual<'a> {
    pub fn new(keyboard_state: &'a KeyboardState) -> Self {
        Self {
            keyboard_state,
            colors: ThemeColors::dark(),
            layout: KeyboardLayout::Ansi,
            sections: KeySection::ALL.to_vec(),
            verified: None,
            missing: None,
        }
    }

    /// Highlight the given keys as verified by the auto test. All others are
    /// drawn as not pressed, or as [missing](Self::missing).
    pub fn verified(mut self, keys: &'a HashSet<KeyCode>) -> Self {
        self.verified = Some(keys);
        self
    }

    /// Highlight the given keys as missed by the auto test.
    pub fn missing(mut self, keys: &'a HashSet<KeyCode>) -> Self {
        self.missing = Some(keys);
        self
    }

    pub fn theme(mut self, colors: ThemeColors) -> Self {
        self.colors = colors;
        self
    }

    pub fn layout(mut self, layout: KeyboardLayout) -> Self {
        self.layout = layout;
        self
    }

    /// Draw only the given blocks of keys.
    pub fn sections(mut self, sections: Vec<KeySection>) -> Self {
        self.sections = sections;
        self
    }

    /// What the colours of the keys mean, as a line: the auto test's where
    /// its keys were given, else the plain ones.
    pub fn color_legend(&self) -> Line<'static> {
        let c = &self.colors;
        let entries = if self.verified.is_some() {
            [
                (c.key_on, "held down"),
                (c.key_verified, "checked"),
                (c.red, "never registered"),
            ]
        } else {
            [
                (c.key_on, "held down"),
                (c.key_used, "pressed before"),
                (c.key_off, "not pressed yet"),
            ]
        };
        let mut line = Line::raw(" ");
        for (color, meaning) in entries {
            line.push_span(Span::styled("  ", Style::default().bg(color)));
            line.push_span(Span::styled(
                format!(" {meaning}  "),
                Style::default().fg(c.fg),
            ));
        }
        line
    }

    fn key_style(&self, code: KeyCode) -> (Color, Color, bool) {
        let pressed = self.keyboard_state.pressed_keys().contains(&code);
        if pressed {
            (self.colors.key_on, self.colors.key_text_on, true)
        } else if self.missing.is_some_and(|m| m.contains(&code)) {
            (self.colors.red, self.colors.key_text_on, true)
        } else if self.verified.is_some_and(|v| v.contains(&code)) {
            (self.colors.key_verified, self.colors.key_text, false)
        } else if self.verified.is_none()
            && self
                .keyboard_state
                .get_key_state(code)
                .is_some_and(|s| s.press_count > 0)
        {
            (self.colors.key_used, self.colors.key_text, false)
        } else {
            (self.colors.key_off, self.colors.key_text, false)
        }
    }

    /// Columns the drawing takes at `scale`, and the sections it shows.
    fn width(&self, scale: Scale, sections: &[KeySection]) -> u16 {
        let has = |s| sections.contains(&s);
        let mut halves = 0;
        if has(KeySection::Main) || has(KeySection::FunctionRow) {
            halves += MAIN_HALVES + 1;
        }
        if has(KeySection::Navigation) || has(KeySection::Arrows) {
            halves += NAV_HALVES + 1;
        }
        if has(KeySection::Numpad) {
            halves += NUMPAD_HALVES;
        }
        scale.span(halves)
    }

    /// The largest scale at which every section fits in `width` columns. A
    /// terminal too narrow for the compact drawing loses the numpad, then
    /// the navigation block; the main block needs 45 columns.
    fn fit(&self, width: u16) -> Option<(Scale, Vec<KeySection>)> {
        let mut sections = self.sections.clone();
        if self.width(Scale::WIDE, &sections) <= width {
            return Some((Scale::WIDE, sections));
        }
        for dropped in [None, Some(KeySection::Numpad), Some(KeySection::Navigation)] {
            if let Some(dropped) = dropped {
                sections.retain(|s| {
                    *s != dropped
                        && !(dropped == KeySection::Navigation && *s == KeySection::Arrows)
                });
            }
            if !sections.is_empty() && self.width(Scale::COMPACT, &sections) <= width {
                return Some((Scale::COMPACT, sections));
            }
        }
        None
    }

    /// Where every key goes at `scale`.
    fn place(&self, scale: Scale, sections: &[KeySection]) -> Vec<Placed> {
        let has = |s| sections.contains(&s);
        let mut placed = Vec::new();
        let mut left = 0;
        let cell = |label, code, x, y, span: u16| Placed {
            label: if scale == Scale::COMPACT {
                compact_label(label)
            } else {
                label
            },
            code: KeyCode(code),
            x,
            y,
            width: span - 1,
        };
        let block = |placed: &mut Vec<Placed>, left: u16, keys: &[BlockKey]| {
            for &(column, y, label, code, width) in keys {
                let x = left + column * scale.pitch;
                placed.push(cell(label, code, x, y, width * scale.pitch));
            }
        };
        if has(KeySection::Main) || has(KeySection::FunctionRow) {
            if has(KeySection::Main) {
                placed.push(cell("Esc", 1, 0, 0, scale.pitch));
                for (y, row) in (1..).zip(layout_rows(self.layout)) {
                    let mut halves = 0;
                    for key in row {
                        // From the running total, so rounding never adds up
                        let x = scale.span(halves);
                        halves += key.width;
                        placed.push(cell(key.label, key.code, x, y, scale.span(halves) - x));
                    }
                }
            }
            if has(KeySection::FunctionRow) {
                block(&mut placed, scale.span(4), &FUNCTION_KEYS);
            }
            left += scale.span(MAIN_HALVES + 1);
        }
        if has(KeySection::Navigation) || has(KeySection::Arrows) {
            if has(KeySection::Navigation) {
                block(&mut placed, left, &NAVIGATION_KEYS);
            }
            if has(KeySection::Arrows) {
                block(&mut placed, left, &ARROW_KEYS);
            }
            left += scale.span(NAV_HALVES + 1);
        }
        if has(KeySection::Numpad) {
            block(&mut placed, left, &NUMPAD_KEYS);
            if self.layout == KeyboardLayout::Abnt2 {
                block(&mut placed, left, &[(3, 3, ",", 121, 1)]);
            }
        }
        placed
    }
}

impl<'a> Widget for KeyboardVisual<'a> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let inner = Rect {
            x: area.x + 1,
            width: area.width.saturating_sub(1),
            ..area
        };
        let fitted = self
            .fit(inner.width)
            .filter(|_| inner.height >= VISUAL_ROWS);
        let Some((scale, sections)) = fitted else {
            buf.set_stringn(
                area.x,
                area.y,
                "\u{2328} Window too small to draw the keyboard",
                area.width as usize,
                Style::default().fg(self.colors.key_text),
            );
            return;
        };
        for key in self.place(scale, &sections) {
            let (bg, fg, bold) = self.key_style(key.code);
            let mut style = Style::default().fg(fg).bg(bg);
            if bold {
                style = style.add_modifier(Modifier::BOLD);
            }
            let (x, y) = (inner.x + key.x, inner.y + key.y);
            let cell = Rect::new(x, y, key.width, 1).intersection(inner);
            buf.set_style(cell, style);
            // What the user's keyboard has printed there, if not the US label
            let printed = Legend::active().key_label(key.code);
            let label = printed.as_deref().unwrap_or(key.label);
            // Centred by columns: the CJK labels are two columns wide
            let columns = Span::raw(label).width() as u16;
            let pad = key.width.saturating_sub(columns) / 2;
            for column in cell.left()..cell.right() {
                buf[(column, y)].set_char(' ');
            }
            buf.set_stringn(
                x + pad,
                y,
                label,
                cell.width.saturating_sub(pad) as usize,
                style,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyboard::coverage::{key_plan, FormFactor};

    fn placed_at(layout: KeyboardLayout, width: u16) -> (Scale, Vec<Placed>) {
        let state = KeyboardState::new();
        let visual = KeyboardVisual::new(&state).layout(layout);
        let (scale, sections) = visual.fit(width).expect("drawn");
        (scale, visual.place(scale, &sections))
    }

    #[test]
    fn every_key_the_sweep_checks_is_drawn_once_without_overlap() {
        for layout in KeyboardLayout::ALL {
            for width in [77, 118] {
                let (scale, placed) = placed_at(layout, width);
                assert_eq!(scale == Scale::WIDE, width == 118);
                for section in key_plan(layout, true, FormFactor::Auto) {
                    for key in section.keys {
                        let n = placed.iter().filter(|p| p.code == key).count();
                        assert_eq!(n, 1, "{:?} {:?} at {}", layout, key, width);
                    }
                }
                let mut taken = HashSet::new();
                for p in &placed {
                    assert!(p.width >= 2 && p.x + p.width <= width, "{}", p.label);
                    for x in p.x..p.x + p.width {
                        assert!(taken.insert((x, p.y)), "{:?} {} overlaps", layout, p.label);
                    }
                }
            }
        }
    }

    #[test]
    fn labels_fit_their_keys() {
        for layout in KeyboardLayout::ALL {
            for width in [77, 118] {
                for p in placed_at(layout, width).1 {
                    let columns = ratatui::text::Span::raw(p.label).width() as u16;
                    assert!(columns <= p.width, "{:?} {:?}", layout, p.label);
                }
            }
        }
    }

    #[test]
    fn narrow_terminals_lose_the_numpad_first() {
        let state = KeyboardState::new();
        let visual = KeyboardVisual::new(&state);
        let (_, sections) = visual.fit(60).unwrap();
        assert!(!sections.contains(&KeySection::Numpad));
        assert!(sections.contains(&KeySection::Arrows));
        let (_, sections) = visual.fit(50).unwrap();
        assert_eq!(sections, [KeySection::Main, KeySection::FunctionRow]);
        assert!(visual.fit(30).is_none());
    }
}
