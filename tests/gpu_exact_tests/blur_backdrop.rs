//! A background blur sees the page behind the export, then every open frame from the root inwards.

use akort_design::ir::{BlendMode, ColorRgba, FigmaRounding, Transform2D};
use akort_design::raster::RequestMemoryBudget;
use akort_design::raster::display_list::{
    BgBlurSpec, DisplayList, DisplayListBuilder, PaintCmd, PathFillRule, PathId,
};
use akort_design::raster::exact::over;
use tiny_skia::PathBuilder;

use super::harness::{
    Canvas, Gpu, MODES, View, assert_exact, assert_exact_straight, fill, four_passes, list,
    rect_path, unit,
};

const SIZE: [u32; 2] = [64, 48];
const EVERYWHERE: [f32; 4] = [-20.0, -20.0, 90.0, 90.0];
const GLASS: [f32; 4] = [12.0, 10.0, 52.0, 38.0];
/// Black at 80 %.
const TINT: [u8; 4] = [0, 0, 0, 204];
const PAGE: [u8; 4] = [245, 245, 245, 255];
const SECTION: [u8; 4] = [30, 30, 30, 255];

fn view(canvas: Canvas, rounding: FigmaRounding) -> View {
    View {
        size: SIZE,
        canvas,
        background: None,
        rounding,
    }
}

/// The page, and these boxes on it as the fills of ancestors.
fn page(color: Option<[u8; 4]>, sections: &[([f32; 4], [u8; 4])]) -> DisplayList {
    let budget = RequestMemoryBudget::default();
    let mut below = DisplayListBuilder::new([0.0; 4], color.map(unit), budget).unwrap();
    for &(bounds, ink) in sections {
        let path = rect_path(&mut below, bounds);
        below.push_cmd(fill(path, ink)).unwrap();
    }
    below.finish()
}

fn glass(path: PathId) -> [PaintCmd; 2] {
    let spec = BgBlurSpec {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        radius: 4.0,
        is_rect: true,
        is_in_round_clip: false,
        cut: None,
        ink: None,
    };
    [
        PaintCmd::BackgroundBlur { spec, opacity: 1.0 },
        fill(path, TINT),
    ]
}

fn isolated() -> PaintCmd {
    PaintCmd::PushIsolatedLayer {
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: None,
        bg_blurs: Vec::new(),
        bounds_hint: None,
    }
}

fn pass_through() -> PaintCmd {
    PaintCmd::PushPassThroughLayer {
        opacity: 1.0,
        layer_blur_radius: None,
        max_bg_blur_radius: 0.0,
        roi_scene_bounds: None,
    }
}

/// The glass on nothing, inside `groups`, which are closed again after it.
fn export(
    below: DisplayList,
    groups: impl Fn(&mut DisplayListBuilder) -> Vec<PaintCmd>,
) -> DisplayList {
    list(|b| {
        b.set_underlay(below);
        let closing = groups(b);
        let path = rect_path(b, GLASS);
        for cmd in glass(path).into_iter().chain(closing) {
            b.push_cmd(cmd).unwrap();
        }
    })
}

/// A box with round corners that holds the whole glass.
fn round_path(b: &mut DisplayListBuilder) -> PathId {
    let mut outline = PathBuilder::new();
    outline.move_to(20.0, 4.0);
    outline.line_to(44.0, 4.0);
    outline.quad_to(60.0, 4.0, 60.0, 20.0);
    outline.line_to(60.0, 28.0);
    outline.quad_to(60.0, 44.0, 44.0, 44.0);
    outline.line_to(20.0, 44.0);
    outline.quad_to(4.0, 44.0, 4.0, 28.0);
    outline.line_to(4.0, 20.0);
    outline.quad_to(4.0, 4.0, 20.0, 4.0);
    outline.close();
    b.push_tiny_skia_path(&outline.finish().unwrap()).unwrap()
}

fn clip(path: PathId) -> PaintCmd {
    PaintCmd::PushClip {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        inverted: false,
    }
}

/// A clipping frame with round corners and no fill.
fn round_clip_frame(b: &mut DisplayListBuilder) -> Vec<PaintCmd> {
    let path = round_path(b);
    for cmd in [isolated(), clip(path)] {
        b.push_cmd(cmd).unwrap();
    }
    vec![PaintCmd::PopClip, PaintCmd::PopIsolatedLayer]
}

fn nested_groups(b: &mut DisplayListBuilder) -> Vec<PaintCmd> {
    for cmd in [isolated(), pass_through(), isolated()] {
        b.push_cmd(cmd).unwrap();
    }
    vec![
        PaintCmd::PopIsolatedLayer,
        PaintCmd::PopPassThroughLayer,
        PaintCmd::PopIsolatedLayer,
    ]
}

/// Four passes over a glass of one colour with nothing around it.
fn flat_glass(view: View, ink: [u8; 4]) -> Vec<[u8; 4]> {
    let [left, top, right, bottom] = GLASS.map(|v| v as u32 * 32);
    four_passes(view, |[x, y]| {
        let inside = (left..right).contains(&x) && (top..bottom).contains(&y);
        if inside { ink } else { [0; 4] }
    })
}

#[test]
fn a_glass_over_nothing_shows_the_section_and_leaves_the_rest_clear() {
    let Some(mut gpu) = Gpu::open("a_glass_over_nothing") else {
        return;
    };
    type Groups = fn(&mut DisplayListBuilder) -> Vec<PaintCmd>;
    let groups: [(&str, Groups); 3] = [
        ("bare", |_| Vec::new()),
        ("in a rounded clip frame", round_clip_frame),
        ("in nested groups", nested_groups),
    ];
    let shown = over(TINT, SECTION);
    assert_eq!(shown, [6, 6, 6, 255]);
    for (canvas, rounding) in [Canvas::Double, Canvas::Single]
        .into_iter()
        .flat_map(|canvas| MODES.map(|mode| (canvas, mode)))
    {
        let view = view(canvas, rounding);
        for (name, groups) in groups {
            let dl = export(page(Some(PAGE), &[(EVERYWHERE, SECTION)]), groups);
            let what = format!("glass {name}, {canvas:?}, {rounding}");
            let expected = flat_glass(view, shown);
            assert_exact(&what, view, &gpu.premultiplied(&dl, view), &expected);
            assert_exact_straight(&what, view, &gpu.straight(&dl, view), &expected);
        }
    }
}

/// The pixel at `[x, y]`.
fn at(pixels: &[[u8; 4]], [x, y]: [u32; 2]) -> [u8; 4] {
    pixels[(y * SIZE[0] + x) as usize]
}

#[test]
fn a_glass_sees_each_layer_of_the_canvas_where_it_lies() {
    let Some(mut gpu) = Gpu::open("a_glass_sees_each_layer") else {
        return;
    };
    let view = view(Canvas::Double, FigmaRounding::Export);
    // The section ends in the middle of the glass, so the page shows beside it.
    let split = page(Some(PAGE), &[([-20.0, -20.0, 32.0, 90.0], SECTION)]);
    let pixels = gpu.premultiplied(&export(split, |_| Vec::new()), view);
    assert_eq!(at(&pixels, [14, 24]), over(TINT, SECTION));
    assert_eq!(at(&pixels, [50, 24]), over(TINT, PAGE));
    assert_eq!(at(&pixels, [5, 24]), [0; 4]);

    // What the root has drawn covers the section, also below isolated groups.
    let card = [200, 100, 50, 255];
    let dl = export(page(Some(PAGE), &[(EVERYWHERE, SECTION)]), |b| {
        let path = rect_path(b, [32.0, 0.0, 64.0, 48.0]);
        b.push_cmd(fill(path, card)).unwrap();
        nested_groups(b)
    });
    let pixels = gpu.premultiplied(&dl, view);
    assert_eq!(at(&pixels, [14, 24]), over(TINT, SECTION));
    assert_eq!(at(&pixels, [50, 24]), over(TINT, card));
    assert_eq!(at(&pixels, [58, 24]), card);

    // A translucent page stays translucent, and only without one the holes are closed.
    let veil = ColorRgba::new(1.0, 1.0, 1.0, 0.4);
    let mut below = page(None, &[]);
    below.background = Some(veil);
    let pixels = gpu.premultiplied(&export(below, |_| Vec::new()), view);
    assert_eq!(at(&pixels, [32, 24]), over(TINT, [102; 4]));
}

#[test]
fn no_colour_beside_a_clip_of_the_export_gets_into_the_glass() {
    let Some(mut gpu) = Gpu::open("no_colour_beside_a_clip") else {
        return;
    };
    // A phone with round corners on a light board, and a header of glass over all of it.
    let phone = |is_isolated: bool| {
        list(|b| {
            b.set_underlay(page(Some(PAGE), &[]));
            let board = rect_path(b, EVERYWHERE);
            b.push_cmd(fill(board, PAGE)).unwrap();
            let body = round_path(b);
            b.push_cmd(clip(body)).unwrap();
            if is_isolated {
                b.push_cmd(isolated()).unwrap();
            }
            b.push_cmd(fill(body, SECTION)).unwrap();
            for cmd in glass(board) {
                b.push_cmd(cmd).unwrap();
            }
            if is_isolated {
                b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
            }
            b.push_cmd(PaintCmd::PopClip).unwrap();
        })
    };
    let view = view(Canvas::Double, FigmaRounding::Export);
    for is_isolated in [false, true] {
        let pixels = gpu.premultiplied(&phone(is_isolated), view);
        for inside in [[5, 24], [10, 10], [20, 5], [54, 10], [32, 24], [58, 30]] {
            let shown = at(&pixels, inside);
            assert_eq!(shown, over(TINT, SECTION), "{inside:?}, {is_isolated}");
        }
        assert_eq!(at(&pixels, [2, 2]), PAGE);
    }
}

#[test]
fn a_clipping_ancestor_cuts_the_canvas_but_not_what_the_glass_reads() {
    let Some(mut gpu) = Gpu::open("a_clipping_ancestor") else {
        return;
    };
    let view = view(Canvas::Double, FigmaRounding::Export);
    // The outer section ends in the middle of the glass and cuts the inner one there.
    let budget = RequestMemoryBudget::default();
    let mut below = DisplayListBuilder::new([0.0; 4], Some(unit(PAGE)), budget).unwrap();
    let outer = rect_path(&mut below, [-20.0, -20.0, 32.0, 90.0]);
    let inner = rect_path(&mut below, EVERYWHERE);
    for cmd in [clip(outer), fill(inner, SECTION), PaintCmd::PopClip] {
        below.push_cmd(cmd).unwrap();
    }
    let pixels = gpu.premultiplied(&export(below.finish(), |_| Vec::new()), view);
    assert_eq!(at(&pixels, [14, 24]), over(TINT, SECTION));
    assert_eq!(at(&pixels, [50, 24]), over(TINT, PAGE));
}

/// A wide glass over all of `below`, cut along the diagonal of the frame.
fn half_glass(below: DisplayList) -> DisplayList {
    list(|b| {
        b.set_underlay(below);
        let mut half = PathBuilder::new();
        half.move_to(0.0, 0.0);
        half.line_to(64.0, 48.0);
        half.line_to(0.0, 48.0);
        half.close();
        let half = b.push_tiny_skia_path(&half.finish().unwrap()).unwrap();
        let path = rect_path(b, [0.0, 0.0, 64.0, 48.0]);
        let [mut blur, tint] = glass(path);
        if let PaintCmd::BackgroundBlur { spec, .. } = &mut blur {
            spec.radius = 40.0;
        }
        for cmd in [clip(half), blur, tint, PaintCmd::PopClip] {
            b.push_cmd(cmd).unwrap();
        }
    })
}

/// The pixels that lie whole on the visible side of [`half_glass`].
fn on_the_glass(pixels: Vec<[u8; 4]>) -> impl Iterator<Item = [u8; 4]> {
    (0_u32..).zip(pixels).filter_map(|(index, pixel)| {
        let [x, y] = [index % SIZE[0], index / SIZE[0]];
        (3 * (x + 1) < 4 * y).then_some(pixel)
    })
}

#[test]
fn a_clip_leaves_no_transparency_in_a_glass_over_an_opaque_page() {
    let Some(mut gpu) = Gpu::open("a_clip_leaves_no_transparency_in_a_glass") else {
        return;
    };
    // The hole beside the diagonal is too deep for the fill, and the blur reads far into it.
    let dl = half_glass(page(Some(PAGE), &[]));
    let actual = gpu.premultiplied(&dl, view(Canvas::Double, MODES[0]));
    let expected = over([0, 0, 0, TINT[3]], PAGE);
    for pixel in on_the_glass(actual) {
        let is_close = pixel.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1);
        // Beside its box a glass reads what is drawn there, and the page is not.
        assert!(pixel[3] >= 253 && is_close, "{pixel:?}");
    }
}

#[test]
fn a_glass_over_a_translucent_backdrop_stays_translucent() {
    let Some(mut gpu) = Gpu::open("a_glass_over_a_translucent_backdrop") else {
        return;
    };
    let view = view(Canvas::Double, MODES[0]);
    let highest = over([0, 0, 0, TINT[3]], [123, 123, 123, 128])[3];
    let thin = half_glass(page(Some([245, 245, 245, 128]), &[]));
    let (thin, _) = gpu.premultiplied_with_diagnostics(&thin, view);
    assert!(on_the_glass(thin).all(|pixel| pixel[3] <= highest));
    // Without a page only what the fill makes of a far section gives the glass a backdrop.
    let none = half_glass(page(None, &[([-400.0, -400.0, -380.0, -380.0], SECTION)]));
    let none = gpu.premultiplied(&none, view);
    assert!(on_the_glass(none).all(|pixel| pixel == [0, 0, 0, TINT[3]]));
}

const BLUR: f32 = 9.0;
/// Whole pixels, so that every texel lies inside or outside.
const PANE: [f32; 4] = [12.0, 10.0, 52.0, 38.0];
const WHITE: [u8; 4] = [255; 4];
const BLACK: [u8; 4] = [0, 0, 0, 255];

/// A black bar two pixels inside the left edge of a glass on white, and `beside` up to that edge.
fn barred_glass(beside: [u8; 4], cut: Option<[f32; 4]>, is_rect: bool) -> DisplayList {
    list(|b| {
        b.set_underlay(page(Some(PAGE), &[]));
        let [left, _, right, _] = PANE;
        for (bounds, ink) in [
            (EVERYWHERE, WHITE),
            ([left + 2.0, -20.0, left + 6.0, 90.0], BLACK),
            ([-20.0, -20.0, left, 90.0], beside),
            ([right, -20.0, 90.0, 90.0], beside),
        ] {
            let path = rect_path(b, bounds);
            b.push_cmd(fill(path, ink)).unwrap();
        }
        let path = rect_path(b, PANE);
        let [mut blur, _] = glass(path);
        if let PaintCmd::BackgroundBlur { spec, .. } = &mut blur {
            (spec.radius, spec.is_rect) = (BLUR, is_rect);
        }
        let cut = cut.map(|cut| clip(rect_path(b, cut)));
        let closing = cut.is_some().then_some(PaintCmd::PopClip);
        for cmd in cut.into_iter().chain([blur]).chain(closing) {
            b.push_cmd(cmd).unwrap();
        }
    })
}

#[test]
fn a_glass_leaves_out_what_is_cut_off_and_weighs_the_rest_anew() {
    let Some(mut gpu) = Gpu::open("a_glass_leaves_out_what_is_cut_off") else {
        return;
    };
    let view = view(Canvas::Double, MODES[0]);
    let mut row = |list: DisplayList| {
        let pixels = gpu.premultiplied(&list, view);
        let start = (24 * SIZE[0]) as usize;
        pixels[start..start + SIZE[0] as usize].to_vec()
    };
    let [left, _, right, _] = PANE.map(|v| v as usize);
    let own_edge = row(barred_glass(WHITE, None, true));
    // The clip ends within the bar, and the frame of the glass does not.
    let clipped = row(barred_glass(WHITE, Some([15.0, 0.0, 64.0, 48.0]), true));
    // From the first pixel that the glass sees, by the reference model of Figma's lattice.
    let own_reference = [
        146_u8, 139, 140, 143, 152, 166, 182, 195, 206, 218, 229, 239, 247, 253, 255, 255,
    ];
    let clipped_reference = [
        126, 149, 166, 185, 199, 211, 222, 231, 240, 247, 253, 255, 255, 255, 255, 255,
    ];
    for (what, row, first, reference) in [
        ("own edge", &own_edge, left, own_reference),
        ("clip", &clipped, 15, clipped_reference),
    ] {
        for (at, ([r, g, b, a], expected)) in row[first..].iter().zip(reference).enumerate() {
            let is_close = g.abs_diff(expected) <= 2;
            let is_grey = r == g && g == b && *a == 255;
            assert!(is_close && is_grey, "{what}, {at}: {g} for {expected}");
        }
    }
    // What touches the glass from outside does not show in it.
    for beside in [BLACK, [255, 0, 0, 255]] {
        let row = row(barred_glass(beside, None, true));
        assert_eq!(row[left..right], own_edge[left..right], "beside {beside:?}");
    }
}

/// Read from the glasses of Figma's `BL3-glass` that are faded, masked or no rectangle, whose cells have two samples along each axis.
#[test]
fn a_glass_that_is_no_rectangle_keeps_whole_cells() {
    let Some(mut gpu) = Gpu::open("a_glass_that_is_no_rectangle_keeps_whole_cells") else {
        return;
    };
    let view = view(Canvas::Double, MODES[0]);
    let mut row = |beside| {
        let pixels = gpu.premultiplied(&barred_glass(beside, None, false), view);
        let start = (24 * SIZE[0]) as usize;
        pixels[start + PANE[0] as usize..start + PANE[2] as usize].to_vec()
    };
    let found = row(WHITE);
    // By the reference model of Figma's lattice; with each texel cut on its own the first ones are 126, 126, 127, 132, 141.
    for (at, expected) in [129_u8, 122, 124, 129, 139, 153, 170, 185]
        .into_iter()
        .enumerate()
    {
        let [r, g, b, a] = found[at];
        let is_close = g.abs_diff(expected) <= 1;
        assert!(
            is_close && r == g && g == b && a == 255,
            "{at}: {g} for {expected}"
        );
    }
    for beside in [BLACK, [255, 0, 0, 255]] {
        assert_eq!(row(beside), found, "beside {beside:?}");
    }
}
