//! Layouts that Figma stored for Inter 3.19, the version it uses. Ours is 4.001, whose letters have other widths.
//!
//! The font is not in the repository. Run the test with a directory that holds `Inter.ttf` of the official release 3.19:
//! `OPENPENCIL_FONT_DIRS=DIR cargo test --test text_icons_tests figma_inter -- --ignored`

use akort_design::ir::{LetterSpacing, LineHeight, TextAutoResize};
use akort_design::text_icons::CosmicTextShaper;
use akort_design::traits::TextShaper as _;
use sha2::{Digest as _, Sha256};

use super::text_with_font;

const INTER_3_19: &str = "9ee35efa458e90e993897c32c5101bd9e0b14d6d40716798aa8ce426216e72a9";

/// The advance of a space in em, which our widths of wrapped lines leave out.
const SPACE: f32 = 0.28125;

struct Stored {
    text: &'static str,
    weight: u16,
    size: f32,
    line_height: LineHeight,
    /// Per cent of the font size.
    spacing: f32,
    /// The width of the box, where the text does not set it.
    wrap: Option<f32>,
    /// With the space at the end of a line that wraps.
    lines: &'static [f32],
    layout: [f32; 2],
}

const fn line(
    text: &'static str,
    weight: u16,
    size: f32,
    line_height: LineHeight,
    spacing: f32,
    lines: &'static [f32],
    layout: [f32; 2],
) -> Stored {
    Stored {
        text,
        weight,
        size,
        line_height,
        spacing,
        wrap: None,
        lines,
        layout,
    }
}

const fn wrapped(
    text: &'static str,
    line_height: LineHeight,
    size: f32,
    lines: &'static [f32],
    layout: [f32; 2],
) -> Stored {
    Stored {
        text,
        weight: 400,
        size,
        line_height,
        spacing: 0.0,
        wrap: Some(layout[0]),
        lines,
        layout,
    }
}

/// From Figma's Simple Design System (Community), `derivedTextData`: 56:8544, 56:8542, 56:8523, 226:13845,
/// 197:23295, 226:13843, 226:13835, 93:10950, 3613:22663, 713:11776.
const STORED: [Stored; 10] = [
    line(
        "Rag 123",
        300,
        12.0,
        LineHeight::Percent(100.0),
        0.0,
        &[45.0469],
        [46.0, 12.0],
    ),
    line(
        "Rag 123",
        700,
        14.0,
        LineHeight::Percent(100.0),
        0.0,
        &[54.3047],
        [55.0, 14.0],
    ),
    line(
        "Rag 123",
        400,
        24.0,
        LineHeight::Percent(100.0),
        0.0,
        &[91.2188],
        [92.0, 24.0],
    ),
    line(
        "Subheading",
        400,
        20.0,
        LineHeight::Percent(120.0),
        0.0,
        &[112.5781],
        [113.0, 24.0],
    ),
    line(
        "Hello World",
        600,
        16.0,
        LineHeight::Percent(140.0),
        0.0,
        &[88.9844],
        [89.0, 22.0],
    ),
    line(
        "Heading",
        600,
        24.0,
        LineHeight::Percent(120.0),
        -2.0,
        &[93.9872],
        [94.0, 29.0],
    ),
    line(
        "Title Page",
        700,
        48.0,
        LineHeight::Percent(120.0),
        -2.0,
        &[225.8756],
        [226.0, 58.0],
    ),
    line(
        "Rag 123",
        700,
        72.0,
        LineHeight::Percent(120.0),
        -3.0,
        &[266.3213],
        [267.0, 86.0],
    ),
    line(
        "Rag 123",
        300,
        40.0,
        LineHeight::Pixels(48.0),
        -2.0,
        &[145.3562],
        [146.0, 48.0],
    ),
    wrapped(
        "Your developer partners will thank you too.",
        LineHeight::Percent(140.0),
        16.0,
        &[215.9062, 108.1875],
        [212.0, 44.0],
    ),
];

#[test]
#[ignore = "needs Inter 3.19, which is not in the repository; see the head of this file"]
fn texts_in_the_inter_of_figma_have_the_stored_layout() {
    let shaper = CosmicTextShaper::with_font_dirs();
    let mut wrong = Vec::new();
    for stored in &STORED {
        let mut text = text_with_font(stored.text, "Inter", stored.weight, stored.size);
        text.default_style.line_height = stored.line_height;
        text.default_style.letter_spacing = LetterSpacing::Percent(stored.spacing);
        text.auto_resize = match stored.wrap {
            Some(_) => TextAutoResize::Height,
            None => TextAutoResize::WidthAndHeight,
        };
        let shaped = shaper.shape_text(&text, stored.wrap, None).unwrap();
        let face = shaper.font_face(&shaped.runs[0].face_id).unwrap();
        assert_eq!(
            hex::encode(Sha256::digest(face.bytes.as_slice())),
            INTER_3_19,
            "OPENPENCIL_FONT_DIRS names no directory with Inter.ttf of release 3.19, so nothing was tested"
        );
        let last = shaped.runs.len() - 1;
        let lines = shaped.runs.iter().enumerate();
        let lines =
            lines.map(|(i, run)| run.width + if i < last { SPACE * stored.size } else { 0.0 });
        let lines: Vec<f32> = lines.collect();
        // The box of a text that sets its own width ends on a whole pixel.
        let width = stored.wrap.unwrap_or(shaped.metrics.width.ceil());
        let layout = [width, shaped.metrics.height];
        let near = |own: &[f32], of_figma: &[f32]| {
            own.len() == of_figma.len()
                && own.iter().zip(of_figma).all(|(a, b)| (a - b).abs() < 0.01)
        };
        if !near(&lines, stored.lines) || !near(&layout, &stored.layout) {
            let shown = (
                stored.text,
                stored.size,
                lines,
                stored.lines,
                layout,
                stored.layout,
            );
            wrong.push(format!("{shown:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
