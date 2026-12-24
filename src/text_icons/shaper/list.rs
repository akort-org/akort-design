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
    list: ListStyle,
    style: &TextStyle,
    (number, cluster): (usize, usize),
    tracker: &mut BudgetTracker<'_>,
) -> DesignResult<()> {
    let text = match list {
        ListStyle::None => return Ok(()),
        ListStyle::Ordered => format!("{number}."),
        ListStyle::Unordered => "•".to_owned(),
    };
    let (mut glyphs, width) = shape_sign(state, style, &text, tracker)?;
    let Some(size) = glyphs.first().map(|glyph| glyph.font_size) else {
        return Ok(());
    };
    let item = line.glyphs.iter().map(|glyph| glyph.x).reduce(f32::min);
    let item = item.unwrap_or(line.first_line_indent);
    let start = match list {
        ListStyle::Ordered => item - NUMBER_GAP * size - width,
        _ => item - BULLET_CENTER * size - width * 0.5,
    };
    for glyph in &mut glyphs {
        glyph.x += start;
        glyph.y += line.line_y;
        glyph.cluster = cluster as u32;
    }
    line.marker = Marker { text, glyphs };
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::ir::{LineList, ListStyle, ShapedText, TextAutoResize, TextData};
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
        assert_eq!(texts, ["p", "1.", "a", "1.", "b", "2.", "c", "2.", "d"]);
        let items = shaped.runs.iter().filter(|run| !run.is_marker);
        let items: Vec<_> = items.map(|run| run.x).collect();
        assert_eq!(items, [0.0, 30.0, 60.0, 60.0, 30.0]);
        let codes: Vec<_> = shaped.diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert_eq!(codes, ["ListMarkAssumed"]);
    }
}
