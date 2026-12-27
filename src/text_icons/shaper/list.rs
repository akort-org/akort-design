//! Where Figma puts the items of a list and their marks, in font sizes.
//!
//! The lines of an item start at 1.5 for each level, wrapped ones too. A bullet has its middle .75 and a
//! number its end a third of a size before the item, so that one with two digits reaches further to the left, even out of the box. Measured on
//! every list that carbon and sds store, with IBM Plex Sans and Inter, in versions 3 to 5 of Figma's layout.

use crate::error::DesignResult;
use crate::ir::{LineList, ListStyle, TextStyle};

use super::font_resolve::ShaperState;
use super::metrics::{BudgetTracker, KeptVisualLine, LineGlyphItem};
use super::truncate::shape_sign;

const ITEM_AT: f32 = 1.5;
const BULLET_CENTER: f32 = 0.75;
const NUMBER_GAP: f32 = 1.0 / 3.0;

/// The mark of item `number` of an ordered list, and whether it is known to be the one of Figma.
pub(super) fn ordered_mark(level: u8, number: usize) -> (String, bool) {
    match level.max(1) % 3 {
        1 => (number.to_string(), level <= 5),
        2 => (letters(number), level <= 5 && number <= 26),
        _ => (roman(number), level <= 5),
    }
}

/// a, b, .. z, aa, ab, ..
fn letters(mut number: usize) -> String {
    let mut out = Vec::new();
    while number > 0 {
        number -= 1;
        out.push(char::from(b'a' + (number % 26) as u8));
        number /= 26;
    }
    out.iter().rev().collect()
}

fn roman(mut number: usize) -> String {
    const SIGNS: [(usize, &str); 13] = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut out = String::new();
    for (value, sign) in SIGNS {
        out.push_str(&sign.repeat(number / value));
        number %= value;
    }
    out
}

/// How far a line is moved to the right on its level.
pub(super) fn item_offset(line: LineList, font_size: f32) -> f32 {
    ITEM_AT * f32::from(line.level) * font_size
}

/// The mark of a list item, on its first line.
#[derive(Default)]
pub(super) struct Marker {
    pub(super) text: String,
    pub(super) glyphs: Vec<LineGlyphItem>,
}

/// Puts the mark of item `number`, which starts at byte `cluster` of the text, in front of `line`.
pub(super) fn place_marker(
    state: &mut ShaperState,
    line: &mut KeptVisualLine<'_>,
    list: LineList,
    style: &TextStyle,
    style_idx: usize,
    (number, cluster): (usize, usize),
    tracker: &mut BudgetTracker<'_>,
) -> DesignResult<()> {
    let text = match list.style {
        ListStyle::None => return Ok(()),
        ListStyle::Ordered => format!("{}.", ordered_mark(list.level, number).0),
        ListStyle::Unordered => "•".to_owned(),
    };
    let (mut glyphs, width) = shape_sign(state, style, &text, tracker)?;
    let Some(size) = glyphs.first().map(|glyph| glyph.font_size) else {
        return Ok(());
    };
    let item = line.glyphs.iter().map(|glyph| glyph.x).reduce(f32::min);
    let item = item.unwrap_or(line.first_line_indent);
    let start = match list.style {
        ListStyle::Ordered => item - NUMBER_GAP * size - width,
        _ => item - BULLET_CENTER * size - width * 0.5,
    };
    for glyph in &mut glyphs {
        glyph.x += start;
        glyph.y += line.line_y;
        glyph.cluster = cluster as u32;
        glyph.style_idx = style_idx;
    }
    line.marker = Marker { text, glyphs };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ordered_mark;
    use crate::ir::{
        ColorRgba, LineList, ListStyle, ShapedText, TextAutoResize, TextData, TextRun, TextStyle,
    };
    use crate::text_icons::shaper::CosmicTextShaper;
    use crate::traits::TextShaper;

    fn list(content: &str, list_style: ListStyle, width: Option<f32>) -> ShapedText {
        let mut text = TextData {
            content: content.to_owned(),
            list: vec![LineList::new(list_style)],
            auto_resize: TextAutoResize::Height,
            ..TextData::default()
        };
        text.default_style.font.family = "JetBrains Mono".to_owned();
        text.default_style.font_size = 20.0;
        let shaped = CosmicTextShaper::new().shape_text(&text, width, None);
        shaped.expect("shaped")
    }

    #[test]
    fn items_start_at_one_and_a_half_sizes_and_numbers_end_before_them() {
        let content = ["a"; 10].join("\n");
        let shaped = list(&content, ListStyle::Ordered, None);
        let (marks, items): (Vec<_>, Vec<_>) = shaped.runs.iter().partition(|run| run.is_marker);
        assert_eq!((marks.len(), items.len()), (10, 10));
        assert_eq!(marks[9].text, "10.");
        assert!(items.iter().all(|run| run.x == 30.0));
        for mark in &marks {
            assert!((mark.x + mark.width - (30.0 - 20.0 / 3.0)).abs() < 1e-3);
        }
        assert!(marks[9].x < marks[8].x);
        let advance = 614.0 / 1024.0 * 20.0;
        assert!((shaped.metrics.width - 30.0 - advance).abs() < 1e-3);
    }

    #[test]
    fn a_bullet_is_centered_and_wrapped_lines_hang() {
        let shaped = list("aa bb", ListStyle::Unordered, Some(60.0));
        let texts: Vec<_> = shaped.runs.iter().map(|run| run.text.as_str()).collect();
        assert_eq!(texts, ["•", "aa", "bb"]);
        let mark = &shaped.runs[0];
        assert!((mark.x + mark.width * 0.5 - 15.0).abs() < 1e-3);
        assert_eq!([shaped.runs[1].x, shaped.runs[2].x], [30.0, 30.0]);
    }

    #[test]
    fn deeper_items_start_further_right_and_count_for_themselves() {
        let [outer, inner] = [1, 2].map(|level| LineList {
            style: ListStyle::Ordered,
            level,
        });
        let mut text = TextData {
            content: "p\na\nb\nc\nd".to_owned(),
            list: vec![LineList::default(), outer, inner, inner, outer],
            ..TextData::default()
        };
        text.default_style.font_size = 20.0;
        let shaped = CosmicTextShaper::new().shape_text(&text, None, None);
        let shaped = shaped.expect("shaped");
        let texts: Vec<_> = shaped.runs.iter().map(|run| run.text.as_str()).collect();
        assert_eq!(texts, ["p", "1.", "a", "a.", "b", "b.", "c", "2.", "d"]);
        let items = shaped.runs.iter().filter(|run| !run.is_marker);
        let items: Vec<_> = items.map(|run| run.x).collect();
        assert_eq!(items, [0.0, 30.0, 60.0, 60.0, 30.0]);
        assert!(shaped.diagnostics.is_empty(), "{:?}", shaped.diagnostics);
    }

    #[test]
    fn marks_turn_from_numbers_to_letters_to_roman_numerals() {
        let marks = |level, numbers: &[usize]| -> Vec<String> {
            let mark = |number: &usize| ordered_mark(level, *number).0;
            numbers.iter().map(mark).collect()
        };
        assert_eq!(marks(1, &[1, 27]), ["1", "27"]);
        assert_eq!(marks(2, &[1, 4, 26, 27, 703]), ["a", "d", "z", "aa", "aaa"]);
        assert_eq!(
            marks(3, &[1, 4, 9, 14, 49]),
            ["i", "iv", "ix", "xiv", "xlix"]
        );
        assert_eq!(marks(4, &[3]), ["3"]);
        let known = [(1, 99), (2, 26), (2, 27), (3, 1), (4, 1), (5, 26), (6, 1)];
        let known = known.map(|(level, number)| ordered_mark(level, number).1);
        assert_eq!(known, [true, true, false, true, true, true, false]);
    }

    #[test]
    fn marker_size_gap_and_indent_come_from_first_character_of_line() {
        let red = ColorRgba {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let mut text = TextData {
            content: "aA\nb".to_owned(),
            list: vec![LineList::new(ListStyle::Ordered)],
            auto_resize: TextAutoResize::WidthAndHeight,
            ..TextData::default()
        };
        text.default_style.font.family = "Inter".to_owned();
        text.default_style.font_size = 16.0;
        let first_style = TextStyle {
            font_size: 32.0,
            color: Some(red),
            ..text.default_style.clone()
        };
        text.runs.push(TextRun {
            start: 0,
            end: 1,
            style: first_style,
        });
        let shaped = CosmicTextShaper::new()
            .shape_text(&text, None, None)
            .expect("shaped");
        let marks: Vec<_> = shaped.runs.iter().filter(|r| r.is_marker).collect();
        let items: Vec<_> = shaped.runs.iter().filter(|r| !r.is_marker).collect();
        assert_eq!(marks.len(), 2);
        assert_eq!(marks[0].text, "1.");
        assert_eq!(marks[0].font_size, 32.0);
        assert_eq!(marks[0].glyphs[0].cluster, 0);
        assert!((items[0].x - 48.0).abs() < 1e-3, "item x={}", items[0].x);
        assert!(
            (marks[0].x + marks[0].width - (48.0 - 32.0 / 3.0)).abs() < 1e-2,
            "mark end={}",
            marks[0].x + marks[0].width
        );
        assert_eq!(marks[1].text, "2.");
        assert_eq!(marks[1].font_size, 16.0);
        let second_item = items.iter().find(|r| r.text == "b").expect("second item");
        assert!((second_item.x - 24.0).abs() < 1e-3);
    }
}
