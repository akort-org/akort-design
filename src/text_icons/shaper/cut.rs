//! The lines of a text that is cut with dots.
//!
//! Figma lays out and stores all of them. It wraps between words, but fills the last line that shows letter by letter
//! before it puts the dots there, and goes on between words behind it. All 30 cut texts that its present layout has
//! stored in umcode, carbon and material3 are like that.

use std::collections::BTreeSet;
use std::ops::Range;

use cosmic_text::{AttrsList, LayoutLine, Wrap};

use crate::error::DesignResult;
use crate::ir::TextStyle;
use crate::limits::RequestMemoryBudget;

use super::collect_feature_boundaries;
use super::font_resolve::ShaperState;
use super::metrics::{KeptVisualLine, LineGlyphItem, ParagraphLayoutOpts, layout_scratch_estimate};
use super::truncate::{floor_char_boundary, shape_and_layout_paragraph};

/// A paragraph that is laid out piece by piece.
pub(super) struct ParagraphPieces<'a> {
    pub(super) text: &'a str,
    pub(super) attrs: &'a AttrsList,
    pub(super) spans: &'a [(Range<usize>, usize)],
    pub(super) all_styles: &'a [&'a TextStyle],
    pub(super) default_style: &'a TextStyle,
    pub(super) opts: ParagraphLayoutOpts,
}

/// The lines of a piece, each with the place in the paragraph from which its glyphs count.
pub(super) type PlacedLines = Vec<(usize, LayoutLine)>;

impl ParagraphPieces<'_> {
    /// Lays out the paragraph from the byte `start` on; true for one from right to left.
    pub(super) fn lay_out(
        &self,
        state: &mut ShaperState,
        budget: &RequestMemoryBudget,
        start: usize,
        wrap: Wrap,
    ) -> DesignResult<(bool, PlacedLines)> {
        let text = &self.text[start..];
        let _scratch = budget.try_reserve(layout_scratch_estimate(budget, text.len())?)?;
        let boundaries = collect_feature_boundaries(
            self.spans,
            start,
            text.len(),
            self.all_styles,
            self.default_style,
        );
        let tail;
        let attrs = if start == 0 {
            self.attrs
        } else {
            tail = self.attrs.clone().split_off(start);
            &tail
        };
        let opts = ParagraphLayoutOpts { wrap, ..self.opts };
        let system = &mut state.font_system;
        let (is_rtl, lines) = shape_and_layout_paragraph(system, text, attrs, &boundaries, opts);
        Ok((
            is_rtl,
            lines.into_iter().map(|line| (start, line)).collect(),
        ))
    }

    /// Fills line `at` of `lines` letter by letter and lays out the rest again behind it.
    pub(super) fn fill_line(
        &self,
        state: &mut ShaperState,
        budget: &RequestMemoryBudget,
        lines: &mut PlacedLines,
        at: usize,
    ) -> DesignResult<()> {
        let Some((offset, line)) = lines.get(at) else {
            return Ok(());
        };
        let Some(start) = line.glyphs.iter().map(|glyph| glyph.start).min() else {
            return Ok(());
        };
        let start = offset + start;
        let (_, filled) = self.lay_out(state, budget, start, Wrap::Glyph)?;
        let Some((_, line)) = filled.into_iter().next() else {
            return Ok(());
        };
        let end = line.glyphs.iter().map(|glyph| glyph.end).max().unwrap_or(0);
        let end = floor_char_boundary(self.text, start + end);
        lines.truncate(at);
        lines.push((start, line));
        if end > start && end < self.text.len() {
            lines.extend(self.lay_out(state, budget, end, self.opts.wrap)?.1);
        }
        Ok(())
    }
}

/// Takes the letters that gave way to the dots of `shown` from its `natural` glyphs.
pub(super) fn left_out(shown: &KeptVisualLine<'_>, natural: &mut Vec<LineGlyphItem>) {
    let letters = shown.glyphs.iter().filter(|glyph| !glyph.is_ellipsis);
    let kept: BTreeSet<usize> = letters.map(|glyph| glyph.src_start).collect();
    natural.retain(|glyph| !kept.contains(&glyph.src_start));
}

#[cfg(test)]
mod tests {
    use crate::ir::{ShapedGlyphRun, ShapedText, TextAutoResize, TextData};
    use crate::text_icons::shaper::CosmicTextShaper;
    use crate::traits::TextShaper;

    fn cut(content: &str, max_lines: u32, width: f32) -> ShapedText {
        let mut text = TextData {
            content: content.to_owned(),
            auto_resize: TextAutoResize::TruncateHeight,
            max_lines: Some(max_lines),
            ..TextData::default()
        };
        text.default_style.font.family = "JetBrains Mono".to_owned();
        text.default_style.font_size = 11.5;
        let shaped = CosmicTextShaper::new().shape_text(&text, Some(width), None);
        shaped.expect("shaped")
    }

    fn characters(runs: &[ShapedGlyphRun]) -> Vec<u32> {
        let glyphs = runs.iter().flat_map(|run| &run.glyphs);
        glyphs.map(|glyph| glyph.cluster).collect()
    }

    /// "42,180 tok | 3m12s | 5/8" of umcode in its box of 141 pixels, whose dots follow the 18th letter.
    #[test]
    fn dots_follow_a_letter_and_the_rest_stays_where_it_was() {
        let shaped = cut("42,180 tok - 3m12s - 5/8", 1, 141.0);
        let behind = shaped.cut.as_ref().expect("cut");
        assert_eq!((shaped.metrics.line_count, behind.dots), (1, 1));
        assert_eq!(characters(&shaped.runs).len(), 19);
        assert_eq!(characters(&behind.hidden), (18..24).collect::<Vec<_>>());
        let first = &behind.hidden[0].glyphs[0];
        let dots = shaped.runs.last().and_then(|run| run.glyphs.last());
        assert_eq!(dots.map(|dots| dots.x), Some(first.x));
        assert!((behind.height - 2.0 * shaped.metrics.height).abs() < 1e-3);
    }

    #[test]
    fn only_the_last_line_that_shows_is_filled_letter_by_letter() {
        // Ten letters fit; the words would break after "abcd " and "ijkl ".
        let shaped = cut("abcd efghij klmnopqr stuvwxy", 2, 70.0);
        let behind = shaped.cut.as_ref().expect("cut");
        let starts = |runs: &[ShapedGlyphRun]| -> Vec<(i32, u32)> {
            let lines = runs
                .iter()
                .map(|run| (run.line_y as i32, run.glyphs[0].cluster));
            lines.collect()
        };
        let shown = starts(&shaped.runs);
        assert_eq!((shown[0].1, shown[1].1), (0, 5), "{shown:?}");
        let hidden = starts(&behind.hidden);
        assert_eq!(hidden[1].1, 15, "line 2 holds \"efghij klm\": {hidden:?}");
        assert_eq!(hidden[2].1, 21, "words again: {hidden:?}");
    }
}
