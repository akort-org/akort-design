//! Color emoji text icon tests.

use akort_design::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, DerivedTextData, DerivedTextGlyph,
    EmojiSource, NodeId, NodeKind, NodeRecord, PreservedFigData, RawBlobRef, ResolvedView,
    RgbaImage, WireGuid,
};
use akort_design::raster::display_list::{DisplayList, InlineImage, PaintCmd};
use akort_design::raster::{RasterOptions, Rasterizer};
use akort_design::text_icons::{CosmicTextShaper, LucideIconResolver};
use akort_design::traits::{AssetLookup, TextShaper};
use base64::Engine as _;

use super::text_with_font;

const PLACEHOLDER_BLOB: u32 = 1658;
const SQUARE_BLOB: u32 = 7;
const PLAY: [u32; 2] = [0x25B6, 0xFE0F];
const UNKNOWN: u32 = 0x10_FFFD;
/// The placeholder at 18px with its baseline snapped from 20.264 to 20: x0, y0, x1, y1.
const EMOJI_QUAD: [f32; 4] = [0.45, 3.26, 18.45, 21.26];

struct NoAssets;

impl AssetLookup for NoAssets {
    fn get_asset(&self, _hash: &str) -> Option<&[u8]> {
        None
    }
}

fn square_blob([x0, y0, x1, y1]: [f32; 4]) -> RawBlobRef {
    let mut bytes = Vec::new();
    for (command, x, y) in [(1_u8, x0, y0), (2, x1, y0), (2, x1, y1), (2, x0, y1)] {
        bytes.push(command);
        bytes.extend(x.to_le_bytes());
        bytes.extend(y.to_le_bytes());
    }
    bytes.push(0);
    RawBlobRef {
        bytes_b64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        ..RawBlobRef::default()
    }
}

fn emoji_glyph(code_points: &[u32]) -> DerivedTextGlyph {
    DerivedTextGlyph {
        commands_blob: PLACEHOLDER_BLOB,
        position_x: Some(0.45),
        position_y: Some(20.264),
        rotation: 0.0,
        font_size: 18.0,
        first_character: Some(0),
        style_id: None,
        emoji_code_points: code_points.to_vec(),
    }
}

struct Drawn {
    list: DisplayList,
    diagnostics: Vec<CapabilityDiagnostic>,
    image: RgbaImage,
}

impl Drawn {
    fn inline_images(&self) -> Vec<(&InlineImage, [f32; 4], f32)> {
        let commands = self.list.commands.iter();
        commands
            .filter_map(|cmd| match cmd {
                PaintCmd::DrawInlineImage {
                    image,
                    transform,
                    node_size: [w, h],
                    opacity,
                    ..
                } => {
                    let (x, y) = (transform.m02, transform.m12);
                    Some((image, [x, y, x + w, y + h], *opacity))
                }
                _ => None,
            })
            .collect()
    }

    fn fill_count(&self) -> usize {
        let commands = self.list.commands.iter();
        commands
            .filter(|cmd| matches!(cmd, PaintCmd::FillPath { .. }))
            .count()
    }

    fn unavailable(&self) -> Vec<&str> {
        let diagnostics = self.diagnostics.iter();
        diagnostics
            .filter(|diag| diag.code == "EmojiGlyphUnavailable")
            .map(|diag| diag.message.as_str())
            .collect()
    }

    fn pixels(&self) -> impl Iterator<Item = (f32, f32, [u8; 4])> + '_ {
        let width = self.image.width as usize;
        let pixels = self.image.pixels.as_chunks::<4>().0.iter().enumerate();
        pixels.map(move |(idx, px)| {
            let (x, y) = (idx % width, idx / width);
            (x as f32 + 0.5, y as f32 + 0.5, *px)
        })
    }
}

/// Draws a black "▶ Play" text node from saved glyphs, the way an imported Figma file does.
fn draw(glyphs: Vec<DerivedTextGlyph>, glyph_blobs: Vec<u32>) -> Drawn {
    draw_with_options(glyphs, glyph_blobs, RasterOptions::default())
}

fn draw_with_options(
    glyphs: Vec<DerivedTextGlyph>,
    glyph_blobs: Vec<u32>,
    options: RasterOptions,
) -> Drawn {
    let guid = WireGuid::new(1, 42);
    let mut preserved = PreservedFigData::default();
    let blobs = &mut preserved.extra_blobs;
    blobs.insert(PLACEHOLDER_BLOB, square_blob([0.0, -0.07, 1.0, 0.93]));
    blobs.insert(SQUARE_BLOB, square_blob([0.0, 0.0, 0.5, 0.5]));
    let derived = DerivedTextData {
        glyphs,
        glyph_blobs,
        ..DerivedTextData::default()
    };
    preserved.derived_text.insert(guid, derived);

    let mut text = text_with_font("\u{25B6}\u{FE0F} Play", "Inter", 400, 18.0);
    text.default_style.color = Some(ColorRgba::new(0.0, 0.0, 0.0, 1.0));
    let node = NodeRecord {
        id: NodeId::new("play"),
        kind: NodeKind::Text,
        name: "play".to_owned(),
        width: 60.0,
        height: 28.0,
        wire_guid: Some(guid),
        text: Some(text),
        ..NodeRecord::default()
    };
    let id = node.id.clone();
    let mut doc = AkDesignDocument {
        preserved: Some(preserved.into()),
        ..AkDesignDocument::default()
    };
    doc.nodes.insert(id.clone(), node);

    let (resolved, shaper) = (ResolvedView::default(), CosmicTextShaper::new());
    let rasterizer = Rasterizer::new(&doc, &resolved, &NoAssets, &shaper, &LucideIconResolver);
    let (list, diagnostics) = rasterizer.record_node(&id, &options).expect("record");
    let output = rasterizer.render_node(&id, &options).expect("render");
    Drawn {
        list,
        diagnostics,
        image: output.image,
    }
}

fn require_noto_color_emoji() {
    let fonts = CosmicTextShaper::with_system_fonts().available_fonts();
    assert!(
        fonts.iter().any(|family| family == "Noto Color Emoji"),
        "install the `Noto Color Emoji` system font: color emoji cannot be tested without it"
    );
}

fn is_inside([x0, y0, x1, y1]: [f32; 4], x: f32, y: f32) -> bool {
    (x0..=x1).contains(&x) && (y0..=y1).contains(&y)
}

#[test]
fn emoji_draws_its_color_bitmap_inside_the_placeholder() {
    require_noto_color_emoji();
    let drawn = draw(vec![emoji_glyph(&PLAY)], vec![PLACEHOLDER_BLOB]);
    assert!(drawn.unavailable().is_empty(), "{:?}", drawn.diagnostics);
    assert_eq!(drawn.fill_count(), 0, "the placeholder must not be filled");

    let images = drawn.inline_images();
    let [(image, [x0, y0, x1, y1], opacity)] = images[..] else {
        panic!("expected one inline image, got {}", images.len());
    };
    assert_eq!(opacity, 1.0);
    assert!(image.rgba().as_chunks::<4>().0.iter().any(|px| px[3] > 0));
    let [qx0, qy0, qx1, qy1] = EMOJI_QUAD;
    let slack = 1e-3;
    assert!(x0 >= qx0 - slack && y0 >= qy0 - slack && x1 <= qx1 + slack && y1 <= qy1 + slack);
    let aspect = image.width() as f32 / image.height() as f32;
    assert!(((x1 - x0) / (y1 - y0) - aspect).abs() < 1e-3, "distorted");
    // Noto pads its square drawings to 136x128, and the padding must not shrink them.
    assert!((x1 - x0).min(y1 - y0) > 17.9, "does not fill the quad");
    assert!((x0 + x1 - qx0 - qx1).abs() < 1e-2 && (y0 + y1 - qy0 - qy1).abs() < 1e-2);

    let chromatic = drawn.pixels().filter(|(x, y, [r, g, b, a])| {
        let spread = r.max(g).max(b) - r.min(g).min(b);
        *a == 255 && spread > 40 && is_inside(EMOJI_QUAD, *x, *y)
    });
    let count = chromatic.count();
    assert!(count > 40, "only {count} colored pixels");
    let around = [qx0 - 1.0, qy0 - 1.0, qx1 + 1.0, qy1 + 1.0];
    let spill = drawn
        .pixels()
        .find(|(x, y, px)| px[3] > 0 && !is_inside(around, *x, *y));
    assert_eq!(spill, None);
}

#[test]
fn unknown_emoji_is_reported_and_leaves_no_ink() {
    for glyph_blobs in [Vec::new(), vec![PLACEHOLDER_BLOB]] {
        let drawn = draw(vec![emoji_glyph(&[UNKNOWN])], glyph_blobs.clone());
        let unavailable = drawn.unavailable();
        assert_eq!(unavailable.len(), 1, "{:?}", drawn.diagnostics);
        assert!(unavailable[0].contains("U+10FFFD"), "{unavailable:?}");
        assert!(drawn.inline_images().is_empty());
        assert_eq!(drawn.fill_count(), 0, "glyph_blobs {glyph_blobs:?}");
        let ink = drawn.pixels().find(|(.., px)| *px != [0; 4]);
        assert_eq!(ink, None, "glyph_blobs {glyph_blobs:?}");
    }
}

#[test]
fn outline_glyphs_beside_an_emoji_still_fill() {
    require_noto_color_emoji();
    let square = DerivedTextGlyph {
        commands_blob: SQUARE_BLOB,
        position_x: Some(30.0),
        first_character: Some(2),
        ..emoji_glyph(&[])
    };
    let drawn = draw(vec![emoji_glyph(&PLAY), square], Vec::new());
    assert_eq!(drawn.inline_images().len(), 1);
    assert_eq!(drawn.fill_count(), 1);
    // The square spans 30..39 by 11..20.
    let filled = drawn
        .pixels()
        .filter(|(x, y, _)| is_inside([31.0, 12.0, 38.0, 19.0], *x, *y));
    let mut count = 0;
    for (x, y, px) in filled {
        assert_eq!(px, [0, 0, 0, 255], "at {x}, {y}");
        count += 1;
    }
    assert_eq!(count, 49);
}

#[test]
fn emoji_source_options_do_not_fall_back_and_report_non_figma_font_once() {
    require_noto_color_emoji();
    let second = DerivedTextGlyph {
        position_x: Some(24.0),
        first_character: Some(2),
        ..emoji_glyph(&PLAY)
    };
    let noto = draw_with_options(
        vec![emoji_glyph(&PLAY), second],
        vec![PLACEHOLDER_BLOB],
        RasterOptions {
            emoji: EmojiSource::Noto,
            ..RasterOptions::default()
        },
    );
    assert_eq!(noto.inline_images().len(), 2);
    let non_figma: Vec<_> = noto
        .diagnostics
        .iter()
        .filter(|d| d.code == "EmojiFontNotFigma")
        .collect();
    assert_eq!(non_figma.len(), 1, "{:?}", noto.diagnostics);
    assert!(non_figma[0].node_id.is_none(), "{:?}", non_figma[0]);
    assert!(
        non_figma[0].message.contains("Noto Color Emoji")
            && non_figma[0].message.contains("Apple Color Emoji"),
        "{:?}",
        non_figma[0]
    );

    let apple = draw_with_options(
        vec![emoji_glyph(&PLAY)],
        vec![PLACEHOLDER_BLOB],
        RasterOptions {
            emoji: EmojiSource::Apple,
            ..RasterOptions::default()
        },
    );
    assert!(apple.inline_images().is_empty());
    let unavailable = apple.unavailable();
    assert_eq!(unavailable.len(), 1, "{:?}", apple.diagnostics);
    assert!(
        unavailable[0].contains("apple") && unavailable[0].contains("Apple Color Emoji"),
        "{unavailable:?}"
    );
}

fn draw_authored_text(content: &str, options: RasterOptions, shaper: &CosmicTextShaper) -> Drawn {
    let mut text = text_with_font(content, "Inter", 400, 18.0);
    text.default_style.color = Some(ColorRgba::new(0.0, 0.0, 0.0, 1.0));
    let node = NodeRecord {
        id: NodeId::new("authored"),
        kind: NodeKind::Text,
        name: "authored".to_owned(),
        width: 140.0,
        height: 28.0,
        text: Some(text),
        ..NodeRecord::default()
    };
    let id = node.id.clone();
    let mut doc = AkDesignDocument::default();
    doc.nodes.insert(id.clone(), node);

    let resolved = ResolvedView::default();
    let rasterizer =
        Rasterizer::new_with_cosmic_shaper(&doc, &resolved, &NoAssets, shaper, &LucideIconResolver);
    let (list, diagnostics) = rasterizer.record_node(&id, &options).expect("record");
    let output = rasterizer.render_node(&id, &options).expect("render");
    Drawn {
        list,
        diagnostics,
        image: output.image,
    }
}

#[test]
fn self_shaped_text_honors_emoji_source_with_same_diagnostics() {
    require_noto_color_emoji();
    let shaper = CosmicTextShaper::new();

    let noto = draw_authored_text(
        "Hi \u{1F680} \u{25B6}\u{FE0F}",
        RasterOptions {
            emoji: EmojiSource::Noto,
            ..RasterOptions::default()
        },
        &shaper,
    );
    assert_eq!(
        noto.inline_images().len(),
        2,
        "expected both emoji to render as inline images: {:?}",
        noto.diagnostics
    );
    assert!(noto.unavailable().is_empty(), "{:?}", noto.diagnostics);
    assert!(
        !noto
            .diagnostics
            .iter()
            .any(|d| d.code == "MissingGlyphTofu"),
        "emoji must not emit MissingGlyphTofu: {:?}",
        noto.diagnostics
    );
    let non_figma: Vec<_> = noto
        .diagnostics
        .iter()
        .filter(|d| d.code == "EmojiFontNotFigma")
        .collect();
    assert_eq!(non_figma.len(), 1, "{:?}", noto.diagnostics);

    let apple = draw_authored_text(
        "Hi \u{1F680}",
        RasterOptions {
            emoji: EmojiSource::Apple,
            ..RasterOptions::default()
        },
        &shaper,
    );
    assert!(apple.inline_images().is_empty());
    let unavailable = apple.unavailable();
    assert_eq!(unavailable.len(), 1, "{:?}", apple.diagnostics);
    assert!(
        unavailable[0].contains("apple") && unavailable[0].contains("Apple Color Emoji"),
        "{unavailable:?}"
    );
}
