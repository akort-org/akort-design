//! What Figma leaves out of a line at its end when it aligns the line or fits a box to it.
//!
//! The letter spacing after the last letter never counts. Spaces at the end of a text hang over: the line ends where the
//! first of them starts, letter spacing included. Before a line break they count like letters, which one text shows.
//! Measured on all 61 grown boxes with spaces at the end in umcode, vesuvite, carbon and dashstack, and on their 1,138
//! centred or right-aligned lines with letter spacing. Where a line wraps, the layout itself leaves the space out.

use cosmic_text::{AttrsList, LayoutLine, ShapeGlyph, ShapeLine};

/// The spaces that hang over the end of a paragraph, by their place in the text, with their advance in font sizes.
pub(super) struct HangingSpaces(Vec<(usize, f32)>);

/// Takes what does not count from the advances of a paragraph, before it is laid out. Lines that end from right to left
/// stay as they are; no file shows how Figma ends them.
pub(super) fn trim_line_end(
    line: &mut ShapeLine,
    text: &str,
    attrs: &AttrsList,
    has_break: bool,
) -> HangingSpaces {
    let mut hanging = HangingSpaces(Vec::new());
    if line.rtl || line.spans.last().is_none_or(|span| span.level.is_rtl()) {
        return hanging;
    }
    let is_space = |glyph: &ShapeGlyph| text.as_bytes().get(glyph.start) == Some(&b' ');
    let words = line.spans.iter_mut().flat_map(|span| &mut span.words);
    let mut glyphs: Vec<_> = words.flat_map(|word| &mut word.glyphs).collect();
    let letters = glyphs.iter().rposition(|glyph| !is_space(glyph));
    if let Some(last) = glyphs.last_mut() {
        let spacing = attrs.get_span(last.start).letter_spacing_opt;
        last.x_advance -= spacing.map_or(0.0, |spacing| spacing.0);
    }
    if let Some(letters) = letters
        && !has_break
    {
        for space in &mut glyphs[letters + 1..] {
            hanging.0.push((space.start, space.x_advance));
            space.x_advance = 0.0;
        }
    }
    hanging
}

impl HangingSpaces {
    /// Puts the spaces behind the end of the laid out line, whose width stays without them.
    pub(super) fn restore(&self, lines: &mut [LayoutLine]) {
        for line in lines {
            let mut shift = 0.0;
            for glyph in &mut line.glyphs {
                if let Some((_, advance)) = self.0.iter().find(|(start, _)| *start == glyph.start) {
                    glyph.x += shift;
                    glyph.w = advance * glyph.font_size;
                    shift += glyph.w;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::ir::{LetterSpacing, ShapedText, TextAlign, TextData};
    use crate::text_icons::shaper::CosmicTextShaper;
    use crate::traits::TextShaper;

    fn shape(content: &str, align: TextAlign, width: Option<f32>) -> ShapedText {
        let mut text = TextData {
            content: content.to_owned(),
            align,
            ..TextData::default()
        };
        text.default_style.letter_spacing = LetterSpacing::Pixels(2.0);
        let shaped = CosmicTextShaper::new().shape_text(&text, width, None);
        shaped.expect("shaped")
    }

    fn width(content: &str) -> f32 {
        shape(content, TextAlign::Left, None).metrics.width
    }

    /// Where the first line starts and where its last glyph ends.
    fn ends(shaped: &ShapedText) -> (f32, f32) {
        let glyphs: Vec<_> = shaped.runs.iter().flat_map(|run| &run.glyphs).collect();
        let (first, last) = (glyphs[0], glyphs[glyphs.len() - 1]);
        (first.x, last.x + last.x_advance)
    }

    #[test]
    fn spaces_hang_over_the_end_and_letter_spacing_ends_with_the_letters() {
        let bare = width("ab");
        assert!((width("ab ") - bare - 2.0).abs() < 1e-3);
        assert!((width("ab   ") - bare - 2.0).abs() < 1e-3);
        // Before a line break they count, but for the letter spacing after the last one.
        assert!(width("ab \nc") > bare + 4.0);
        let (start, end) = ends(&shape("ab  ", TextAlign::Left, None));
        assert!(end - start > bare + 6.0, "the spaces keep their advances");
    }

    #[test]
    fn a_line_is_aligned_by_the_end_that_counts() {
        let bare = width("ab");
        for (content, extent) in [("ab", bare), ("ab  ", bare + 2.0)] {
            let (start, _) = ends(&shape(content, TextAlign::Right, Some(100.0)));
            assert!((start - (100.0 - extent)).abs() < 1e-3, "{content:?}");
            let (start, _) = ends(&shape(content, TextAlign::Center, Some(100.0)));
            assert!((start - (100.0 - extent) * 0.5).abs() < 1e-3, "{content:?}");
        }
    }

    #[test]
    fn a_text_fits_into_the_box_that_it_asked_for() {
        for content in ["ab cd", "ab cd   "] {
            let shaped = shape(content, TextAlign::Center, Some(width(content).ceil()));
            assert_eq!(shaped.metrics.line_count, 1, "{content:?}");
        }
    }
}
