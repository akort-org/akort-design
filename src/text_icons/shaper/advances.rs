//! How far Figma moves on from glyph to glyph.
//!
//! It shapes a text on a grid of 1,024 steps per font size. The advance of the font and the kerning are rounded to that
//! grid each on its own; letter spacing is added afterwards and not rounded. Seen in every glyph of the texts of umcode
//! and vesuvite, and in the kerned pairs of carbon.

use cosmic_text::{
    AttrsList, FontSystem, ShapeGlyph, ShapeLine, Weight, fontdb,
    skrifa::{
        FontRef, GlyphId, MetadataProvider, Tag,
        instance::{LocationRef, Size},
    },
};

const GRID: f32 = 1024.0;

/// Half up, like the shaper that Figma uses.
fn on_grid(units: f32, units_per_em: f32) -> f32 {
    (units * GRID / units_per_em + 0.5).floor()
}

/// An advance in font sizes as Figma adds it up.
pub(crate) fn grid_advance(advance: f32) -> f32 {
    on_grid(advance, 1.0) / GRID
}

/// The advance in font sizes of a glyph that the font draws `own` units wide and that was shaped to `shaped` units, at
/// a size of which the font knows only that the glyph is `plain` units wide.
fn settled(own: f32, plain: f32, shaped: f32, units_per_em: f32) -> f32 {
    let kerning = shaped.round() - plain.round();
    (on_grid(own.round(), units_per_em) + on_grid(kerning, units_per_em)) / GRID
}

/// The font, the weight and the size as bits: glyphs that share them share their font instance.
type Instance = (fontdb::ID, Weight, u32);

fn instance_of(glyph: &ShapeGlyph, font_size: f32) -> Instance {
    let font_size = glyph
        .metrics_opt
        .map_or(font_size, |metrics| metrics.font_size);
    (glyph.font_id, glyph.font_weight, font_size.to_bits())
}

/// Gives the glyphs of a shaped line, before it is laid out, the advances of Figma. The shaper knows no optical size,
/// so that comes in here too; `font_size` is for glyphs without one of their own.
pub(super) fn settle_advances(
    font_system: &FontSystem,
    line: &mut ShapeLine,
    attrs: &AttrsList,
    font_size: f32,
) {
    let words = line.spans.iter_mut().flat_map(|span| &mut span.words);
    for word in words {
        let runs = word
            .glyphs
            .chunk_by_mut(|a, b| instance_of(a, font_size) == instance_of(b, font_size));
        for run in runs {
            let Some(first) = run.first() else { continue };
            let (font_id, weight, size) = instance_of(first, font_size);
            // A face that cannot be read has shaped nothing.
            let _ = font_system.db().with_face_data(font_id, |bytes, index| {
                if let Ok(font) = FontRef::from_index(bytes, index) {
                    settle_run(&font, run, attrs, f32::from(weight.0), f32::from_bits(size));
                }
            });
        }
    }
}

fn settle_run(font: &FontRef<'_>, run: &mut [ShapeGlyph], attrs: &AttrsList, wght: f32, size: f32) {
    let weight = (Tag::new(b"wght"), wght);
    let plain = font.axes().location([weight]);
    let own = font.axes().location([weight, (Tag::new(b"opsz"), size)]);
    let units_per_em = font.metrics(Size::unscaled(), LocationRef::default());
    let units_per_em = f32::from(units_per_em.units_per_em.max(1));
    let plain = font.glyph_metrics(Size::unscaled(), &plain);
    let own = font.glyph_metrics(Size::unscaled(), &own);
    for glyph in run {
        let id = GlyphId::from(glyph.glyph_id);
        let (Some(own), Some(plain)) = (own.advance_width(id), plain.advance_width(id)) else {
            continue;
        };
        let spacing = attrs.get_span(glyph.start).letter_spacing_opt;
        let spacing = spacing.map_or(0.0, |spacing| spacing.0);
        let shaped = (glyph.x_advance - spacing) * units_per_em;
        glyph.x_advance = settled(own, plain, shaped, units_per_em) + spacing;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advance_and_kerning_are_rounded_each_on_its_own() {
        let steps = |own, plain, shaped, em| (settled(own, plain, shaped, em) * GRID).round();
        // JetBrains Mono: 0.6 becomes 614 of 1,024.
        assert_eq!(steps(600.0, 600.0, 600.0, 1000.0), 614.0);
        // "ke" of IBM Plex Sans SemiBold in carbon: 562 units, kerned by -24, is 550 steps.
        assert_eq!(steps(562.0, 562.0, 538.0, 1000.0), 550.0);
        // 20 units are 20.48 steps, twice: 40 on their own, 41 together.
        assert_eq!(steps(20.0, 20.0, 40.0, 1000.0), 40.0);
        // The optical size widens the glyph and leaves the kerning.
        assert_eq!(steps(1534.0, 1566.0, 1546.0, 2048.0), 757.0);
    }
}
