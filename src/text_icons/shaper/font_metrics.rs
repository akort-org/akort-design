//! The heights a font gives its lines, and the distance Figma puts between them.

use cosmic_text::skrifa::{FontRef, MetadataProvider, Tag, instance::Size};

use crate::ir::LineHeight;

/// What a line is high without a font to ask, in font sizes.
pub(super) const UNKNOWN_LINE_HEIGHT: f32 = 1.2;

/// Heights in font sizes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FontHeights {
    pub(crate) ascent: f32,
    /// From the ascent to the descent, with the gap that the font wants between lines.
    pub(crate) line: f32,
}

impl FontHeights {
    /// `None` where the font states no height.
    pub(crate) fn of(font: &FontRef<'_>, weight: u16) -> Option<Self> {
        let location = [(Tag::new(b"wght"), f32::from(weight))];
        let location = font.axes().location(location);
        let metrics = font.metrics(Size::unscaled(), &location);
        let em = f32::from(metrics.units_per_em.max(1));
        let line = (metrics.ascent - metrics.descent + metrics.leading) / em;
        (line.is_finite() && line > 0.0).then_some(Self {
            ascent: metrics.ascent / em,
            line,
        })
    }
}

/// The distance of two lines whose font is `natural` font sizes high: a whole number of pixels, as
/// Figma lays out the texts of umcode, vesuvite, carbon, material3 and sds.
pub(crate) fn line_pitch(line_height: LineHeight, font_size: f32, natural: f32) -> f32 {
    let set = match line_height {
        LineHeight::Auto => None,
        LineHeight::Pixels(pixels) => Some(pixels),
        LineHeight::Percent(percent) => Some(font_size * (percent / 100.0)),
    };
    let set = set.filter(|height| height.is_finite() && *height > 0.0);
    // Heights in font units give exact halves, which f32 may miss.
    let nearest = (set.unwrap_or(font_size * natural) + 0.5 + 1e-4).floor();
    nearest.max(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Size, line height and font height of texts in vesuvite, umcode and sds, with the distance of their lines.
    #[test]
    fn lines_lie_as_far_apart_as_in_figma() {
        for (size, line_height, natural, pitch) in [
            (10.0, LineHeight::Auto, 1.32, 13.0),
            (11.0, LineHeight::Auto, 1.32, 15.0),
            (15.0, LineHeight::Auto, 1.3, 20.0),
            (32.0, LineHeight::Auto, 1.574, 50.0),
            (96.0, LineHeight::Auto, 1.210_227_3, 116.0),
            (16.0, LineHeight::Percent(140.0), 1.21, 22.0),
            (24.0, LineHeight::Percent(140.0), 1.21, 34.0),
            (11.0, LineHeight::Pixels(14.0), 1.32, 14.0),
        ] {
            assert_eq!(line_pitch(line_height, size, natural), pitch, "{size}");
        }
    }
}
