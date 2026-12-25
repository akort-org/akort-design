use crate::raster::coverage::Passes;
use tiny_skia::{Path, PathBuilder, Pixmap, Transform};

use super::*;
use crate::ir::{BlendMode, ColorRgba, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::cpu::CpuReplayParams;
use crate::raster::display_list::{DisplayListBuilder, PathFillRule, ResolvedPaint};
use crate::traits::AssetLookup;

const EDGE: u32 = 40;
const MODES: [BlendMode; 5] = [
    BlendMode::Normal,
    BlendMode::Multiply,
    BlendMode::Screen,
    BlendMode::LinearBurn,
    BlendMode::Luminosity,
];

struct NoAssets;
impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

#[derive(Clone, Copy)]
struct Style {
    alpha: f32,
    opacity: f32,
    mode: BlendMode,
    clipped: bool,
    scale: f32,
}

const HALF: Style = Style {
    alpha: 0.5,
    opacity: 1.0,
    mode: BlendMode::Normal,
    clipped: false,
    scale: 1.0,
};

fn polygon(corners: &[[f32; 2]]) -> Path {
    let mut path = PathBuilder::new();
    path.move_to(corners[0][0], corners[0][1]);
    for [x, y] in &corners[1..] {
        path.line_to(*x, *y);
    }
    path.close();
    path.finish().unwrap()
}

fn circle(x: f32, y: f32, r: f32) -> Path {
    PathBuilder::from_circle(x, y, r).unwrap()
}

/// Glyphs over a coloured backdrop, as a run or as fills of their own.
fn scene(glyphs: &[Path], style: Style, is_run: bool) -> DisplayList {
    let edge = EDGE as f32;
    let budget = RequestMemoryBudget::new(8 * 1024 * 1024);
    let mut b = DisplayListBuilder::new([0.0, 0.0, edge, edge], None, budget).unwrap();
    let fill = |b: &mut DisplayListBuilder, path: &Path, color, blend_mode, opacity| {
        let path = b.push_tiny_skia_path(path).unwrap();
        b.push_cmd(PaintCmd::FillPath {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            node_size: [edge; 2],
            paint: ResolvedPaint::Solid(color),
            blend_mode,
            opacity,
        })
        .unwrap();
    };
    let backdrop = polygon(&[[0.0, 0.0], [edge, 0.0], [edge, edge], [0.0, 30.0]]);
    let color = ColorRgba::new(0.9, 0.7, 0.2, 1.0);
    fill(&mut b, &backdrop, color, BlendMode::Normal, 1.0);
    if style.clipped {
        let path = b.push_tiny_skia_path(&circle(17.3, 16.1, 11.4)).unwrap();
        b.push_cmd(PaintCmd::PushClip {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            inverted: false,
        })
        .unwrap();
    }
    // Over the backdrop a linear burn stays above black, so that a second one shows.
    let color = ColorRgba::new(0.2, 0.5, 0.8, style.alpha);
    for glyph in glyphs {
        fill(&mut b, glyph, color, style.mode, style.opacity);
        if is_run {
            b.mark_glyph(0).unwrap();
        }
    }
    if style.clipped {
        b.push_cmd(PaintCmd::PopClip).unwrap();
    }
    let list = b.finish();
    assert_eq!(list.glyph_runs().len(), usize::from(is_run));
    list
}

fn params(scale: f32) -> CpuReplayParams {
    CpuReplayParams {
        viewport_ts: Transform::from_scale(scale, scale),
        eff_scale: scale,
        passes: Passes::Mean,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    }
}

fn target(scale: f32) -> Pixmap {
    let edge = (EDGE as f32 * scale) as u32;
    Pixmap::new(edge, edge).unwrap()
}

fn draw(glyphs: &[Path], style: Style, is_run: bool) -> Vec<[u8; 4]> {
    let list = scene(glyphs, style, is_run);
    let budget = RequestMemoryBudget::new(8 * 1024 * 1024);
    let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget);
    let (mut out, mut found) = (target(style.scale), Vec::new());
    backend
        .replay_into_pixmap(&list, &mut out, params(style.scale), &mut found)
        .unwrap();
    assert!(found.is_empty());
    out.data().as_chunks::<4>().0.to_vec()
}

fn styles() -> impl Iterator<Item = Style> {
    let alphas = [(0.5, 1.0), (1.0, 0.37), (0.9, 0.8), (0.03, 1.0), (1.0, 1.0)];
    MODES.into_iter().flat_map(move |mode| {
        alphas.into_iter().flat_map(move |(alpha, opacity)| {
            [(false, 1.0), (true, 1.0), (true, 2.0)].map(|(clipped, scale)| Style {
                alpha,
                opacity,
                mode,
                clipped,
                scale,
            })
        })
    })
}

/// Whether two blends differ from one by enough to show in eight bits.
fn shows_twice(style: Style) -> bool {
    style.alpha * style.opacity < 1.0 || style.mode != BlendMode::Normal
}

#[test]
fn glyphs_of_opposite_direction_equal_their_union() {
    let clockwise = polygon(&[[4.0, 4.0], [20.0, 4.0], [20.0, 18.0], [4.0, 18.0]]);
    let other = polygon(&[[12.0, 10.0], [12.0, 28.0], [30.0, 28.0], [30.0, 10.0]]);
    let union = polygon(&[
        [4.0, 4.0],
        [20.0, 4.0],
        [20.0, 10.0],
        [30.0, 10.0],
        [30.0, 28.0],
        [12.0, 28.0],
        [12.0, 18.0],
        [4.0, 18.0],
    ]);
    for style in styles().filter(|style| !style.clipped) {
        let apart = draw(&[clockwise.clone(), other.clone()], style, false);
        let once = draw(&[clockwise.clone(), other.clone()], style, true);
        let whole = draw(std::slice::from_ref(&union), style, false);
        assert!(once == whole, "{:?} {}", style.mode, style.alpha);
        // An opaque colour gives its luminosity to a whole pixel once and for all.
        let is_done = style.mode == BlendMode::Luminosity && style.alpha * style.opacity == 1.0;
        let expected = shows_twice(style) && !is_done;
        assert_eq!(apart != whole, expected, "{:?}", style.mode);
    }
}

#[test]
fn a_third_glyph_does_not_blend_again() {
    let square = polygon(&[[4.0, 4.0], [20.0, 4.0], [20.0, 18.0], [4.0, 18.0]]);
    let once = draw(std::slice::from_ref(&square), HALF, false);
    assert!(draw(&[square.clone(), square.clone(), square], HALF, true) == once);
}

#[test]
fn text_whose_glyphs_share_no_pixel_keeps_its_bytes() {
    // Their boxes meet, and the circles do not.
    let diagonal = [circle(10.3, 10.2, 7.3), circle(21.4, 21.7, 7.6)];
    let beside = [circle(9.3, 12.2, 5.3), circle(22.4, 12.7, 5.6)];
    for style in styles() {
        for glyphs in [&diagonal, &beside] {
            assert!(draw(glyphs, style, true) == draw(glyphs, style, false));
        }
    }
}

#[test]
fn only_pixels_of_two_glyphs_change() {
    let glyphs = [circle(12.3, 14.2, 8.3), circle(21.4, 17.7, 7.6)];
    let bare = draw(&[], HALF, false);
    let [first, second] = glyphs.each_ref().map(|glyph| {
        let single = draw(std::slice::from_ref(glyph), HALF, false);
        let changed = single.iter().zip(&bare).map(|(a, b)| a != b);
        changed.collect::<Vec<_>>()
    });
    for style in styles().filter(|style| style.scale == 1.0) {
        let (run, single) = (draw(&glyphs, style, true), draw(&glyphs, style, false));
        assert_eq!(run != single, shows_twice(style), "{:?}", style.mode);
        for (at, (a, b)) in run.iter().zip(&single).enumerate() {
            assert!(a == b || (first[at] && second[at]), "{at}: {a:?} {b:?}");
        }
    }
}

#[test]
fn opaque_text_in_a_normal_blend_keeps_its_bytes() {
    let glyphs = [circle(12.3, 14.2, 8.3), circle(21.4, 17.7, 7.6)];
    for clipped in [false, true] {
        let style = Style {
            alpha: 1.0,
            clipped,
            ..HALF
        };
        assert!(draw(&glyphs, style, true) == draw(&glyphs, style, false));
    }
}

#[test]
fn a_band_shows_the_rows_of_the_whole_picture() {
    let glyphs = [
        circle(12.3, 9.2, 6.3),
        circle(14.4, 17.7, 7.6),
        circle(16.4, 25.7, 5.6),
    ];
    for clipped in [false, true] {
        let style = Style { clipped, ..HALF };
        let whole = draw(&glyphs, style, true);
        let list = scene(&glyphs, style, true);
        let mut backend =
            CpuTinySkiaBackend::new(&NoAssets, RequestMemoryBudget::new(8 * 1024 * 1024));
        for top in (0..EDGE).step_by(5) {
            let (mut out, rows) = (target(1.0), top..top + 5);
            backend
                .replay_band_into_pixmap(&list, &mut out, params(1.0), rows, &mut Vec::new())
                .unwrap();
            let kept = (top * EDGE) as usize..((top + 5) * EDGE) as usize;
            let out = out.data().as_chunks::<4>().0;
            assert!(out[kept.clone()] == whole[kept], "{clipped} {top}");
        }
    }
}
