//! A frame that is drawn in slices has the bytes of the same frame drawn whole; every scene lies across all of the cuts.

use akort_design::ir::{
    BlendMode, BooleanOp, FigmaRounding, ImageScaleMode, MaskKind, StrokeAlign, StrokeCap,
    StrokeJoin, Transform2D,
};
use akort_design::raster::RequestMemoryBudget;
use akort_design::raster::display_list::{
    BgBlurSpec, BooleanExpr, DisplayList, DisplayListBuilder, EffectSource, InlineImage,
    PackedGradientStop, PaintCmd, PathFillRule, PathId, ResolvedPaint, StopRange, StrokeSpec,
};
use akort_design::raster::gpu::ForcedSlices;
use tiny_skia::{PathBuilder, Rect};

use super::harness::{Canvas, Gpu, PHOTO, View, assert_exact, fill, list, rect_path, unit};

/// Two tiles across and five down on the canvas, the last ones not whole.
const SIZE: [u32; 2] = [420, 1210];
/// Columns and rows.
const GRIDS: [[u32; 2]; 4] = [[1, 2], [1, 5], [2, 1], [2, 3]];
/// Where scenes lie, in output pixels: across each cut of 256 pixels.
const PLACES: [[f32; 2]; 5] = [
    [150.3, 180.6],
    [161.7, 437.1],
    [139.9, 690.4],
    [170.5, 948.8],
    [320.2, 1100.3],
];
const NODE: [f32; 2] = [190.4, 150.8];
const INK: [u8; 4] = [231, 89, 26, 178];
const RULE: PathFillRule = PathFillRule::NonZero;

const VIEW: View = View {
    size: SIZE,
    canvas: Canvas::Double,
    background: None,
    rounding: FigmaRounding::DEFAULT,
};

fn at([x, y]: [f32; 2]) -> Transform2D {
    Transform2D {
        m02: x,
        m12: y,
        ..Transform2D::identity()
    }
}

/// What a scene may use, in the space of its node.
struct Shapes {
    /// Radians by which some of the nodes are turned.
    turn: f32,
    round: PathId,
    square: PathId,
    bars: PathId,
    letter: PathId,
    stops: StopRange,
}

impl Shapes {
    /// Turned around the middle of its node.
    fn turned(&self, [x, y]: [f32; 2]) -> Transform2D {
        let (sin, cos) = self.turn.sin_cos();
        let [mx, my] = NODE.map(|side| side / 2.0);
        Transform2D {
            m00: cos,
            m01: -sin,
            m02: x + mx - cos * mx + sin * my,
            m10: sin,
            m11: cos,
            m12: y + my - sin * mx - cos * my,
        }
    }
}

fn shapes(b: &mut DisplayListBuilder, turn: f32) -> Shapes {
    let [width, height] = NODE;
    let mut push = |path: PathBuilder| b.push_tiny_skia_path(&path.finish().unwrap()).unwrap();
    let mut round = PathBuilder::new();
    round.push_oval(Rect::from_xywh(0.0, 0.0, width, height).unwrap());
    let round = push(round);
    let mut bars = PathBuilder::new();
    for (y, h) in [(11.3, 21.9), (47.1, 13.4), (83.6, 40.2)] {
        bars.push_rect(Rect::from_xywh(-20.0, y, width + 40.0, h).unwrap());
    }
    let bars = push(bars);
    // Curves in both directions around a counter, as in a glyph.
    let mut letter = PathBuilder::new();
    for (grow, down) in [(0.0, 1.0_f32), (22.0, -1.0)] {
        let [x0, x1] = [20.0 + grow, 165.0 - grow];
        let [y0, y1] = if down > 0.0 {
            [5.0, 140.0]
        } else {
            [118.0, 27.0]
        };
        letter.move_to(x0, y0);
        letter.quad_to(x1, y0, x1, (y0 + y1) / 2.0);
        letter.cubic_to(x1, y1, x0 + 30.0, y1, x0, y1);
        letter.close();
    }
    let letter = push(letter);
    let stops = [
        (0.0, [255, 25, 0, 255]),
        (0.3, [0, 204, 255, 153]),
        (0.7, [255, 255, 77, 255]),
        (1.0, [40, 0, 90, 230]),
    ];
    let stops = stops.map(|(position, color)| PackedGradientStop {
        position,
        color: unit(color),
    });
    Shapes {
        turn,
        round,
        square: rect_path(b, [0.0, 0.0, width, height]),
        bars,
        letter,
        stops: b.push_stops(stops.to_vec()).unwrap(),
    }
}

fn paint(path: PathId, transform: Transform2D, paint: ResolvedPaint) -> PaintCmd {
    PaintCmd::FillPath {
        path,
        fill_rule: RULE,
        transform,
        node_size: NODE,
        paint,
        blend_mode: BlendMode::Normal,
        opacity: 0.93,
    }
}

fn solid(ink: [u8; 4]) -> ResolvedPaint {
    ResolvedPaint::Solid(unit(ink))
}

fn photo(scale_mode: ImageScaleMode, scaling_factor: f32) -> ResolvedPaint {
    ResolvedPaint::Image {
        asset_hash: PHOTO.to_owned(),
        node_id: PHOTO.to_owned(),
        scale_mode,
        image_transform: None,
        scaling_factor,
        filters: None,
        is_video_poster: false,
    }
}

fn stroke(path: PathId, transform: Transform2D, align: StrokeAlign, dash: &[f32]) -> PaintCmd {
    PaintCmd::StrokePath {
        path,
        fill_rule: RULE,
        transform,
        node_size: NODE,
        stroke: StrokeSpec {
            weight: 7.3,
            align,
            cap: StrokeCap::None,
            join: StrokeJoin::Miter,
            miter_limit: 4.0,
            dash_pattern: dash.to_vec(),
            dash_offset: 0.0,
            dashed_rrect: None,
            open_shape: false,
            svg_hairline_compat: false,
        },
        paint: solid(INK),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    }
}

fn isolated(opacity: f32, blend_mode: BlendMode, blur: Option<f32>) -> PaintCmd {
    PaintCmd::PushIsolatedLayer {
        opacity,
        blend_mode,
        layer_blur_radius: blur,
        bg_blurs: Vec::new(),
        bounds_hint: None,
    }
}

fn over_glass(
    path: PathId,
    transform: Transform2D,
    radius: f32,
    blend_mode: BlendMode,
) -> PaintCmd {
    PaintCmd::PushIsolatedLayer {
        opacity: 0.8,
        blend_mode,
        layer_blur_radius: None,
        bg_blurs: vec![blur_spec(path, transform, radius)],
        bounds_hint: None,
    }
}

fn pass_through(opacity: f32, blur: Option<f32>) -> PaintCmd {
    PaintCmd::PushPassThroughLayer {
        opacity,
        layer_blur_radius: blur,
        max_bg_blur_radius: 0.0,
        roi_scene_bounds: None,
    }
}

fn mask(kind: MaskKind, vector: Option<(PathId, Transform2D)>) -> PaintCmd {
    PaintCmd::PushMaskGroup {
        kind,
        vector_mask: vector.map(|(path, transform)| (path, RULE, transform)),
    }
}

fn clip(path: PathId, transform: Transform2D, inverted: bool) -> PaintCmd {
    PaintCmd::PushClip {
        path,
        fill_rule: RULE,
        transform,
        inverted,
    }
}

fn blur_spec(path: PathId, transform: Transform2D, radius: f32) -> BgBlurSpec {
    BgBlurSpec {
        path,
        fill_rule: RULE,
        transform,
        radius,
    }
}

fn glass(path: PathId, transform: Transform2D, radius: f32) -> PaintCmd {
    PaintCmd::BackgroundBlur {
        spec: blur_spec(path, transform, radius),
        opacity: 0.9,
    }
}

fn drop_shadow(source: EffectSource, radius: f32, spread: f32, behind: bool) -> PaintCmd {
    PaintCmd::DropShadow {
        source,
        color: unit([30, 60, 150, 200]),
        offset: [-13.3, 21.9],
        radius,
        spread,
        show_behind_node: behind,
        blend_mode: BlendMode::Normal,
    }
}

fn inner_shadow(source: EffectSource, radius: f32, spread: f32, blend_mode: BlendMode) -> PaintCmd {
    PaintCmd::InnerShadow {
        source,
        color: unit([30, 60, 150, 200]),
        offset: [17.7, 11.1],
        radius,
        spread,
        blend_mode,
    }
}

const POP: PaintCmd = PaintCmd::PopIsolatedLayer;
const POP_THROUGH: PaintCmd = PaintCmd::PopPassThroughLayer;
const POP_CLIP: PaintCmd = PaintCmd::PopClip;

type Scene = fn(&mut DisplayListBuilder, &Shapes, [f32; 2]) -> Vec<PaintCmd>;

/// Everything without a blur; `[f32; 2]` is the place of the node.
const FLAT: &[(&str, Scene)] = &[
    ("fills", |_, s, p| {
        vec![
            paint(s.round, s.turned(p), solid(INK)),
            paint(s.square, at(p), solid(INK)),
        ]
    }),
    ("strokes", |_, s, p| {
        vec![
            stroke(s.round, s.turned(p), StrokeAlign::Center, &[]),
            stroke(s.round, at(p), StrokeAlign::Outside, &[17.3, 9.1]),
            stroke(s.square, at(p), StrokeAlign::Inside, &[]),
        ]
    }),
    ("clips", |_, s, p| {
        vec![
            clip(s.round, s.turned(p), false),
            clip(s.letter, at(p), true),
            paint(s.bars, at(p), solid(INK)),
            POP_CLIP,
            POP_CLIP,
        ]
    }),
    ("masks", |_, s, p| {
        let gradient = ResolvedPaint::LinearGradient {
            stops: s.stops,
            transform: Transform2D::identity(),
        };
        let group = |kind, vector, source: Vec<PaintCmd>| {
            let content = [
                PaintCmd::BeginMaskContent,
                paint(s.bars, s.turned(p), solid(INK)),
                PaintCmd::PopMaskGroup,
            ];
            [vec![mask(kind, vector)], source, content.to_vec()].concat()
        };
        let source = || vec![paint(s.round, at(p), gradient.clone())];
        [
            group(MaskKind::Vector, Some((s.letter, at(p))), Vec::new()),
            group(MaskKind::Alpha, None, source()),
            group(MaskKind::Luminance, None, source()),
        ]
        .concat()
    }),
    ("Booleans", |b, s, p| {
        let expr = boolean(s, s.turned(p), at(p));
        let bool_id = b.push_boolean(expr).unwrap();
        let stroke = |align| PaintCmd::StrokeBoolean {
            bool_id,
            transform: at(p),
            node_size: NODE,
            weight: 5.0,
            align,
            paint: solid([20, 90, 40, 200]),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        };
        let filled = PaintCmd::FillBoolean {
            bool_id,
            transform: at(p),
            node_size: NODE,
            paint: solid(INK),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        };
        let [inside, outside, center] = [
            StrokeAlign::Inside,
            StrokeAlign::Outside,
            StrokeAlign::Center,
        ]
        .map(stroke);
        vec![filled, inside, outside, center]
    }),
    ("icons", |_, _, p| {
        let icon = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><path d="M1 2 L23 5 L12 22 Z" fill="#c03060"/></svg>"##;
        vec![PaintCmd::DrawSvgIcon {
            tinted_svg: icon.to_owned(),
            transform: at(p),
            svg_size: [24.0; 2],
            node_size: NODE,
        }]
    }),
    ("text", |_, s, p| {
        // Outlines of small glyphs beside and below each other, as text is recorded.
        let glyph = |index: u16| {
            let (column, row) = (f32::from(index % 12), f32::from(index / 12));
            let transform = Transform2D {
                m00: 0.093,
                m11: 0.093,
                ..at([p[0] + column * 15.37, p[1] + row * 17.21])
            };
            paint(s.letter, transform, solid([20, 20, 30, 255]))
        };
        (0..108).map(glyph).collect()
    }),
    ("gradients", |_, s, p| {
        let transform = Transform2D {
            m00: 1.37,
            m01: 0.61,
            m02: -0.44,
            m10: -0.52,
            m11: 1.21,
            m12: 0.19,
        };
        let stops = s.stops;
        vec![
            paint(
                s.square,
                at(p),
                ResolvedPaint::LinearGradient { stops, transform },
            ),
            paint(
                s.round,
                s.turned(p),
                ResolvedPaint::RadialGradient { stops, transform },
            ),
            paint(
                s.bars,
                at(p),
                ResolvedPaint::AngularGradient { stops, transform },
            ),
            paint(
                s.letter,
                at(p),
                ResolvedPaint::DiamondGradient { stops, transform },
            ),
        ]
    }),
    ("images", |_, s, p| {
        let checkers = (0..64_u8).flat_map(|i| [i * 4, 255 - i * 3, (i % 8) * 31, 255]);
        let inline = PaintCmd::DrawInlineImage {
            image: InlineImage::new(8, 8, checkers.collect()).unwrap(),
            transform: at([p[0] + 60.0, p[1] + 20.0]),
            node_size: NODE,
            blend_mode: BlendMode::Normal,
            opacity: 0.6,
        };
        vec![
            paint(s.square, at(p), photo(ImageScaleMode::Fill, 1.0)),
            paint(s.round, s.turned(p), photo(ImageScaleMode::Fit, 1.0)),
            inline,
        ]
    }),
    ("tiled images", |_, s, p| {
        vec![
            paint(s.square, at(p), photo(ImageScaleMode::Tile, 0.37)),
            paint(s.round, s.turned(p), photo(ImageScaleMode::Tile, 1.21)),
        ]
    }),
    ("layers", |_, s, p| {
        vec![
            isolated(0.6, BlendMode::Normal, None),
            paint(s.round, at(p), photo(ImageScaleMode::Fill, 1.0)),
            isolated(0.8, BlendMode::Multiply, None),
            paint(s.bars, s.turned(p), solid(INK)),
            POP,
            POP,
            pass_through(0.5, None),
            paint(s.letter, at(p), solid(INK)),
            isolated(1.0, BlendMode::Luminosity, None),
            paint(s.bars, at(p), solid(INK)),
            POP,
            POP_THROUGH,
            clip(s.round, at(p), false),
            isolated(0.7, BlendMode::Screen, None),
            paint(s.square, s.turned(p), solid(INK)),
            POP,
            POP_CLIP,
        ]
    }),
    ("closed-form shadows", |_, s, p| {
        let source = round_rect(s, at(p));
        vec![
            drop_shadow(source, 37.0, 6.0, false),
            paint(s.square, at(p), solid(INK)),
            inner_shadow(source, 29.0, 4.0, BlendMode::Normal),
        ]
    }),
    ("hard shadows", |_, s, p| {
        let source = outline(s.round, s.turned(p));
        vec![
            drop_shadow(source, 0.0, 9.0, false),
            inner_shadow(source, 0.0, 5.0, BlendMode::Normal),
            inner_shadow(source, 0.0, 0.0, BlendMode::Normal),
        ]
    }),
];

fn boolean(s: &Shapes, turned: Transform2D, upright: Transform2D) -> BooleanExpr {
    let leaf = |path, transform| BooleanExpr::Leaf {
        path,
        fill_rule: RULE,
        transform,
    };
    BooleanExpr::Combine {
        op: BooleanOp::Subtract,
        children: vec![leaf(s.round, turned), leaf(s.bars, upright)],
    }
}

fn outline(path: PathId, transform: Transform2D) -> EffectSource {
    EffectSource::Path {
        path,
        fill_rule: RULE,
        transform,
    }
}

fn round_rect(s: &Shapes, transform: Transform2D) -> EffectSource {
    EffectSource::RoundRect {
        path: s.square,
        rect: [0.0, 0.0, NODE[0], NODE[1]],
        radius: 18.0,
        fill_rule: RULE,
        transform,
    }
}

/// Everything whose kernel looks across a cut, with radii that are always blurred exactly and with large ones.
const BLURRED: &[(&str, Scene)] = &[
    ("raster drop shadows", |_, s, p| {
        vec![
            drop_shadow(outline(s.round, s.turned(p)), 11.0, 7.0, false),
            drop_shadow(outline(s.letter, at(p)), 60.0, -3.0, true),
        ]
    }),
    ("raster inner shadows", |_, s, p| {
        let round = outline(s.round, s.turned(p));
        vec![
            inner_shadow(round, 11.0, 7.0, BlendMode::Normal),
            inner_shadow(round, 48.0, -6.0, BlendMode::Multiply),
        ]
    }),
    ("shadows of Booleans", |b, s, p| {
        let expr = boolean(s, s.turned(p), at(p));
        let source = EffectSource::Boolean(b.push_boolean(expr).unwrap());
        vec![
            drop_shadow(source, 9.0, 5.0, false),
            inner_shadow(source, 13.0, 2.0, BlendMode::Normal),
        ]
    }),
    ("layer blur", |_, s, p| {
        vec![
            isolated(0.9, BlendMode::Normal, Some(7.0)),
            paint(s.bars, s.turned(p), solid(INK)),
            isolated(0.8, BlendMode::Multiply, Some(40.0)),
            paint(s.round, at(p), solid(INK)),
            POP,
            POP,
        ]
    }),
    ("pass-through blur", |_, s, p| {
        vec![
            pass_through(0.8, Some(12.0)),
            paint(s.bars, s.turned(p), solid(INK)),
            POP_THROUGH,
        ]
    }),
    ("background blur", |_, s, p| {
        vec![
            glass(s.round, s.turned(p), 13.0),
            paint(s.round, s.turned(p), solid([255, 255, 255, 60])),
        ]
    }),
    ("large background blur", |_, s, p| {
        vec![glass(s.square, at(p), 55.0)]
    }),
    ("chained background blurs", |_, s, p| {
        let beside = [p[0] - 30.0, p[1] + 37.0];
        vec![
            glass(s.round, at(p), 9.0),
            paint(s.bars, s.turned(p), solid(INK)),
            glass(s.square, at(beside), 17.0),
            glass(s.letter, s.turned(p), 6.0),
        ]
    }),
    ("background blurs in groups", |_, s, p| {
        vec![
            clip(s.round, at(p), false),
            isolated(0.9, BlendMode::Normal, None),
            paint(s.bars, s.turned(p), solid(INK)),
            pass_through(0.7, None),
            glass(s.square, at(p), 11.0),
            POP_THROUGH,
            isolated(1.0, BlendMode::Normal, Some(5.0)),
            glass(s.letter, at(p), 8.0),
            POP,
            POP,
            POP_CLIP,
        ]
    }),
    ("layers over background blurs", |_, s, p| {
        vec![
            over_glass(s.round, s.turned(p), 10.0, BlendMode::Normal),
            paint(s.bars, at(p), solid(INK)),
            POP,
            over_glass(s.letter, at(p), 7.0, BlendMode::Multiply),
            paint(s.bars, s.turned(p), solid(INK)),
            POP,
        ]
    }),
];

/// Blocks of many colours with edges on no grid, which every effect can be seen on.
fn page(b: &mut DisplayListBuilder, gaps: bool) {
    let step = if gaps { 53.0 } else { 47.0 };
    for index in 0..243_u16 {
        let (column, row) = (f32::from(index % 9), f32::from(index / 9));
        let (x, y) = (column * step - 3.3, row * step - 7.7);
        let block = rect_path(b, [x, y, x + 47.0, y + 47.0]);
        let channel = |factor: u16| (index.wrapping_mul(factor) % 200 + 40) as u8;
        let ink = [channel(83), channel(151), channel(37), 255];
        b.push_cmd(fill(block, ink)).unwrap();
    }
}

fn scene_list(gpu: &Gpu, scene: Scene, underlay: Option<DisplayList>) -> DisplayList {
    // llvmpipe misjudges samples right on long oblique edges, in whole canvases too, and a blur spreads each over many pixels.
    let turn = if gpu.is_software() { 0.0 } else { 0.44 };
    list(|b| {
        // Behind an export the page shows through the gaps.
        let gaps = underlay.is_some();
        if let Some(underlay) = underlay {
            b.set_underlay(underlay);
        }
        let shapes = shapes(b, turn);
        page(b, gaps);
        for place in PLACES {
            for cmd in scene(b, &shapes, place) {
                b.push_cmd(cmd).unwrap();
            }
        }
    })
}

/// The page, a section that ends inside of the export and a translucent one over both.
fn canvas_behind() -> DisplayList {
    let budget = RequestMemoryBudget::default();
    let page = Some(unit([245, 245, 245, 255]));
    let mut below = DisplayListBuilder::new([0.0; 4], page, budget).unwrap();
    // Beside it the second column sees one flat colour, where the whole frame sees two.
    let section = rect_path(&mut below, [-50.0, -50.0, 208.3, 900.6]);
    let veil = rect_path(&mut below, [100.0, 300.0, 700.0, 2000.0]);
    for cmd in [
        fill(section, [30, 30, 30, 255]),
        fill(veil, [90, 20, 200, 99]),
    ] {
        below.push_cmd(cmd).unwrap();
    }
    below.finish()
}

/// Every frame that is cut into one of `grids` equals the whole one and reports the same kinds of approximation.
fn assert_equal_bytes(
    gpu: &mut Gpu,
    what: &str,
    dl: &DisplayList,
    grids: &[[u32; 2]],
    codes: &[&str],
) {
    let mut draw = |grid: [u32; 2]| {
        gpu.force_slices(ForcedSlices::Grid(grid));
        let before = gpu.submitted();
        let (pixels, found) = gpu.premultiplied_with_diagnostics(dl, VIEW);
        let found = found.iter().map(|d| d.code.as_str());
        // That one only says that the slices are forced.
        let mut found: Vec<_> = found.filter(|code| *code != "GpuTestSlices").collect();
        found.dedup();
        assert_eq!(found, codes, "{what} in {grid:?}");
        // Every slice is submitted on its own.
        assert!(gpu.submitted() - before >= u64::from(grid[0] * grid[1]));
        pixels
    };
    let whole = draw([1, 1]);
    for &grid in grids {
        assert_exact(&format!("{what} in {grid:?}"), VIEW, &draw(grid), &whole);
    }
}

#[test]
fn content_without_blurs_has_the_same_bytes_in_slices() {
    let Some(mut gpu) = Gpu::open("content_without_blurs_has_the_same_bytes_in_slices") else {
        return;
    };
    for (name, scene) in FLAT {
        let dl = scene_list(&gpu, *scene, None);
        assert_equal_bytes(&mut gpu, name, &dl, &GRIDS, &[]);
    }
}

#[test]
fn blurs_have_the_same_bytes_in_slices() {
    let Some(mut gpu) = Gpu::open("blurs_have_the_same_bytes_in_slices") else {
        return;
    };
    for (name, scene) in BLURRED {
        let dl = scene_list(&gpu, *scene, None);
        assert_equal_bytes(&mut gpu, name, &dl, &GRIDS, &[]);
    }
}

#[test]
fn the_canvas_behind_an_export_has_the_same_bytes_in_slices() {
    let Some(mut gpu) = Gpu::open("the_canvas_behind_an_export_has_the_same_bytes") else {
        return;
    };
    for (name, scene) in BLURRED
        .iter()
        .filter(|(name, _)| name.contains("background"))
    {
        let dl = scene_list(&gpu, *scene, Some(canvas_behind()));
        assert_equal_bytes(&mut gpu, &format!("{name} over a page"), &dl, &GRIDS, &[]);
    }
}

#[test]
fn approximated_blurs_have_the_same_bytes_in_slices() {
    let Some(mut gpu) = Gpu::open("approximated_blurs_have_the_same_bytes_in_slices") else {
        return;
    };
    let turn = if gpu.is_software() { 0.0 } else { 0.1 };
    // The whole canvas and more, so that no blur below fits beside the two that use up the work cap.
    let everything = Transform2D {
        m00: 2.6,
        m11: 9.3,
        ..at([-30.0, -70.0])
    };
    type Blurred = fn(&Shapes, Transform2D) -> Vec<PaintCmd>;
    // Which blurs are approximated is the same as in the whole frame only while the rows that slices blur again fit the cap too.
    let rows: &[[u32; 2]] = &[[1, 2]];
    let any: &[[u32; 2]] = &[[1, 2], [2, 1], [2, 3]];
    let blurred: [(&str, f32, &[[u32; 2]], Blurred); 4] = [
        ("layer", -30.0, any, |s, all| {
            vec![
                isolated(0.9, BlendMode::Normal, Some(200.0)),
                paint(s.bars, all, solid(INK)),
                POP,
            ]
        }),
        // A glass has every slice compute more of the layers below it, and larger slices leave less to large blurs, so those two are narrower. One that is always exact uses up the rest of the cap.
        ("glass", 209.0, rows, |s, all| {
            vec![
                isolated(0.3, BlendMode::Normal, Some(24.0)),
                paint(s.square, all, solid(INK)),
                POP,
                glass(s.round, all, 130.0),
            ]
        }),
        ("drop shadow", -30.0, any, |s, all| {
            vec![drop_shadow(outline(s.letter, all), 200.0, 6.0, true)]
        }),
        ("inner shadow", -30.0, any, |s, all| {
            let source = outline(s.round, all);
            vec![inner_shadow(source, 90.0, 11.0, BlendMode::Normal)]
        }),
    ];
    for (name, left, grids, commands) in blurred {
        let dl = list(|b| {
            let shapes = shapes(b, turn);
            page(b, false);
            let layer_ts = Transform2D {
                m02: left,
                ..everything
            };
            for _ in 0..2 {
                let layer = isolated(0.3, BlendMode::Normal, Some(90.0));
                let ink = paint(shapes.square, layer_ts, solid(INK));
                for cmd in [layer, ink, POP] {
                    b.push_cmd(cmd).unwrap();
                }
            }
            for cmd in commands(&shapes, everything) {
                b.push_cmd(cmd).unwrap();
            }
        });
        let codes = ["GpuBlurApproximation"];
        assert_equal_bytes(&mut gpu, name, &dl, grids, &codes);
    }
}
