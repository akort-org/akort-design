//! Where the letters of a text stand inside its box.

use crate::ir::{LetterSpacing, LineHeight, TextAlign, TextAlignVertical, TextData, TextGrowth};

use super::shape::Edges;

/// Part of a full line that even the raggedest break leaves filled.
const LEAST_FILL: f32 = 0.6;
/// Line height of `Auto` over the font size; every bundled font is close to it.
const AUTO_LINE: f32 = 1.21;

/// The area of the letters in the space of the node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct InkArea {
    /// No letter stands outside of it.
    pub outer: Edges,
    /// Letters reach every side of it.
    pub sure: Edges,
}

impl InkArea {
    /// `stored` is the exact ink of an imported text; otherwise it is estimated from the letters, as layout states only the box.
    pub(super) fn of(text: &TextData, [w, h]: [f32; 2], stored: Option<Edges>) -> Self {
        if let Some(ink) = stored {
            return Self {
                outer: ink,
                sure: ink,
            };
        }
        let runs = text.runs.iter().map(|run| &run.style);
        let size = runs
            .clone()
            .map(|style| style.font_size)
            .fold(text.default_style.font_size, f32::max);
        let line = std::iter::once(&text.default_style)
            .chain(runs)
            .map(|style| match style.line_height {
                LineHeight::Pixels(px) => px,
                LineHeight::Percent(percent) => percent / 100.0 * style.font_size,
                LineHeight::Auto => AUTO_LINE * style.font_size,
            })
            .fold(1.0_f32, f32::max);
        let (least, most, lines) = extent(text, size, w.max(1.0));

        let (least_w, most_w) = if text.auto_resize.growth() == TextGrowth::WidthAndHeight {
            (w, w)
        } else {
            (least, most)
        };
        let least_h = lines[0] * line;
        let most_h = if text.auto_resize.growth() == TextGrowth::None {
            (lines[1] * line).min(h.max(least_h))
        } else {
            h
        };
        // Half of what a line is taller than its letters lies above them, the other half below.
        let leading = ((line - size) * 0.5).clamp(0.0, line * 0.35);
        let across = |width: f32| {
            let left = match text.align {
                TextAlign::Left | TextAlign::Justified => 0.0,
                TextAlign::Center => (w - width) * 0.5,
                TextAlign::Right => w - width,
            };
            [left, left + width]
        };
        let down = |height: f32| {
            let top = match text.align_vertical {
                TextAlignVertical::Top => 0.0,
                TextAlignVertical::Center => (h - height) * 0.5,
                TextAlignVertical::Bottom => h - height,
            };
            [top + leading, (top + height - leading).max(top + leading)]
        };
        let area = |width, height| {
            let ([left, right], [top, bottom]) = (across(width), down(height));
            [left, top, right, bottom]
        };
        Self {
            outer: area(most_w, most_h),
            sure: area(least_w, least_h.min(most_h)),
        }
    }
}

/// The least and the most width of the widest line, and the least and the most number of lines.
fn extent(text: &TextData, size: f32, room: f32) -> (f32, f32, [f32; 2]) {
    let spacing = match text.default_style.letter_spacing {
        LetterSpacing::Pixels(px) => px,
        LetterSpacing::Percent(percent) => percent / 100.0 * size,
    };
    let (mut widest, mut lines) = ([0.0_f32; 2], [0.0_f32; 2]);
    for paragraph in text.content.split('\n') {
        let mut width = [0.0_f32; 2];
        for letter in paragraph.trim_end().chars() {
            let [least, most] = advance(letter);
            width[0] += (least * size + spacing).max(0.0);
            width[1] += (most * size + spacing).max(0.0);
        }
        let wraps = width[1] > room;
        widest[0] = widest[0].max(width[0].min(room * LEAST_FILL));
        widest[1] = widest[1].max(width[1].min(room));
        lines[0] += (width[0] / room).ceil().max(1.0);
        lines[1] += if wraps {
            (width[1] / (room * LEAST_FILL)).ceil()
        } else {
            1.0
        };
    }
    (widest[0], widest[1], lines)
}

/// Bounds of the advance of a letter over the font size, wide enough for upper case and bold.
fn advance(letter: char) -> [f32; 2] {
    match letter {
        ' ' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' | 'i' | 'j' | 'l' | 'I' | '(' | ')' => {
            [0.18, 0.45]
        }
        'm' | 'w' | 'M' | 'W' | '@' | '%' | '—' => [0.6, 1.2],
        _ if letter.is_ascii() => [0.3, 0.85],
        _ => [0.0, 1.3],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::TextAutoResize;

    fn label(content: &str, align: TextAlign) -> TextData {
        TextData {
            content: content.to_owned(),
            align,
            ..TextData::default()
        }
    }

    #[test]
    fn a_short_label_fills_only_the_middle_of_a_wide_box() {
        let area = InkArea::of(&label("Buy", TextAlign::Center), [400.0, 40.0], None);
        assert!(area.outer[0] > 170.0 && area.outer[2] < 230.0, "{area:?}");
        assert!(area.sure[0] > area.outer[0] && area.sure[2] < area.outer[2]);
        assert!(area.outer[3] < 20.0, "one line at the top: {area:?}");
    }

    #[test]
    fn a_wrapped_text_may_fill_its_whole_width() {
        let text = label(&"many words ".repeat(20), TextAlign::Left);
        let area = InkArea::of(&text, [200.0, 200.0], None);
        assert_eq!([area.outer[0], area.outer[2]], [0.0, 200.0]);
        assert!((area.sure[2] - 120.0).abs() < 0.01, "{area:?}");
    }

    #[test]
    fn a_growing_box_and_stored_ink_are_exact() {
        let mut text = label("Buy", TextAlign::Left);
        text.auto_resize = TextAutoResize::WidthAndHeight;
        let area = InkArea::of(&text, [24.0, 17.0], None);
        assert_eq!([area.sure[0], area.sure[2]], [0.0, 24.0]);
        let ink = [1.0, 2.0, 20.0, 12.0];
        let area = InkArea::of(&text, [24.0, 17.0], Some(ink));
        assert_eq!((area.outer, area.sure), (ink, ink));
    }
}
