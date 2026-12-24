use tiny_skia::{PathBuilder, Pixmap, Rect, Transform};

use super::layer_bounds::LayerBounds;
use super::readback::ensure_healthy;
use super::replay::tests::{MIB, NoAssets, Rig, clip, fill, list, list_of};
use super::replay::{GpuReplayTarget, render_display_list_to_rgba_blocking};
use crate::error::DesignError;
use crate::ir::{
    BlendMode, BooleanOp, CapabilityDiagnostic, ColorRgba, CornerRadii, FigmaRounding,
    ImageScaleMode, MaskKind, StrokeAlign, StrokeCap, StrokeJoin, Transform2D,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend};
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, BooleanId, DisplayList, DisplayListBuilder, EffectSource, PaintCmd,
    PathData, PathFillRule, PathId, ResolvedPaint, StrokeSpec, expand_stroke_path_for_scale,
};
use crate::raster::paint::color_to_skia;

const RULE: PathFillRule = PathFillRule::NonZero;
const POP: PaintCmd = PaintCmd::PopIsolatedLayer;
const INK: ColorRgba = ColorRgba {
    r: 0.9,
    g: 0.3,
    b: 0.1,
    a: 0.8,
};
type Hint = Option<[f32; 4]>;
/// Puts commands into a layer with this blur radius, if it can have one.
type Wrapper = fn(Option<f32>, Vec<PaintCmd>) -> Vec<PaintCmd>;

const IDENTITY: Transform2D = ts([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);

const fn ts([m00, m01, m02, m10, m11, m12]: [f32; 6]) -> Transform2D {
    Transform2D {
        m00,
        m01,
        m02,
        m10,
        m11,
        m12,
    }
}

fn isolated(opacity: f32, blend_mode: BlendMode, blur: Option<f32>, bounds_hint: Hint) -> PaintCmd {
    PaintCmd::PushIsolatedLayer {
        opacity,
        blend_mode,
        layer_blur_radius: blur,
        bg_blurs: Vec::new(),
        bounds_hint,
    }
}

fn plain(blur: Option<f32>) -> PaintCmd {
    isolated(1.0, BlendMode::Normal, blur, None)
}

fn pass_through(blur: Option<f32>) -> PaintCmd {
    PaintCmd::PushPassThroughLayer {
        opacity: 0.7,
        layer_blur_radius: blur,
        max_bg_blur_radius: 0.0,
        roi_scene_bounds: None,
    }
}

fn mask(kind: MaskKind) -> PaintCmd {
    PaintCmd::PushMaskGroup {
        kind,
        vector_mask: None,
    }
}

fn fill_with(id: u32, transform: Transform2D, color: ColorRgba, opacity: f32) -> PaintCmd {
    PaintCmd::FillPath {
        path: PathId(id),
        fill_rule: RULE,
        transform,
        node_size: [16.0, 12.0],
        paint: ResolvedPaint::Solid(color),
        blend_mode: BlendMode::Normal,
        opacity,
    }
}

fn path_source(id: u32) -> EffectSource {
    EffectSource::Path {
        path: PathId(id),
        fill_rule: RULE,
        transform: IDENTITY,
    }
}

fn drop_shadow(source: EffectSource, offset: [f32; 2], radius: f32, spread: f32) -> PaintCmd {
    PaintCmd::DropShadow {
        source,
        color: INK,
        offset,
        radius,
        spread,
        show_behind_node: false,
        blend_mode: BlendMode::Normal,
    }
}

fn blur_spec(id: u32, transform: Transform2D, radius: f32) -> BgBlurSpec {
    BgBlurSpec {
        path: PathId(id),
        fill_rule: RULE,
        transform,
        radius,
    }
}

fn stroke_spec(weight: f32, align: StrokeAlign, cap: StrokeCap, join: StrokeJoin) -> StrokeSpec {
    StrokeSpec {
        weight,
        align,
        cap,
        join,
        miter_limit: 4.0,
        dash_pattern: Vec::new(),
        dash_offset: 0.0,
        dashed_rrect: None,
        open_shape: false,
        svg_hairline_compat: false,
    }
}

fn stroke(id: u32, node_size: [f32; 2], stroke: StrokeSpec) -> PaintCmd {
    PaintCmd::StrokePath {
        path: PathId(id),
        fill_rule: RULE,
        transform: IDENTITY,
        node_size,
        stroke,
        paint: ResolvedPaint::Solid(INK),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    }
}

fn push_rect(b: &mut DisplayListBuilder, [x, y, w, h]: [f32; 4]) {
    let rect = Rect::from_xywh(x, y, w, h).unwrap();
    b.push_tiny_skia_path(&PathBuilder::from_rect(rect))
        .unwrap();
}

/// Straight-alpha pixels of a render that must report nothing.
fn render(rig: &mut Rig, dl: &DisplayList, target: GpuReplayTarget) -> Vec<u8> {
    let mut found: Vec<CapabilityDiagnostic> = Vec::new();
    let rendered = render_display_list_to_rgba_blocking(rig.resources(), dl, target, &mut found);
    let (pixels, _res) = rendered.unwrap();
    assert!(found.is_empty(), "{found:?}");
    pixels
}

/// Above an effective scale of 2 nothing is supersampled.
const PLAIN_SCALE: f32 = 3.0;

mod pass {
    use super::*;

    /// `PathId(0)` to `(2)`; `(3)` is empty and `(9)` is missing.
    const RECTS: [[f32; 4]; 3] = [
        [10.0, 10.0, 4.0, 4.0],
        [100.0, 50.0, 10.0, 10.0],
        [0.0, 0.0, 20.0, 20.0],
    ];

    fn scene(commands: Vec<PaintCmd>) -> DisplayList {
        list(|b| {
            for rect in RECTS {
                push_rect(b, rect);
            }
            b.push_path(PathData::empty()).unwrap();
            let leaf = |path, transform| BooleanExpr::Leaf {
                path: PathId(path),
                fill_rule: RULE,
                transform,
            };
            let moved = ts([1.0, 0.0, 30.0, 0.0, 1.0, 40.0]);
            for op in [BooleanOp::Union, BooleanOp::Subtract] {
                let children = vec![leaf(0, IDENTITY), leaf(0, moved)];
                b.push_boolean(BooleanExpr::Combine { op, children })
                    .unwrap();
            }
            for cmd in commands {
                b.push_cmd(cmd).unwrap();
            }
        })
    }

    fn derive_at(dl: &DisplayList, viewport: Transform2D, eff_scale: f32) -> LayerBounds {
        let budget = RequestMemoryBudget::new(MIB);
        LayerBounds::derive(dl, viewport, eff_scale, [200, 160], &budget).unwrap()
    }

    /// Bounds of a single isolated layer around `commands`.
    fn around(commands: Vec<PaintCmd>, viewport: Transform2D, eff_scale: f32) -> Hint {
        let mut all = vec![plain(None)];
        all.extend(commands);
        all.push(POP);
        derive_at(&scene(all), viewport, eff_scale).get(0)
    }

    fn assert_near(actual: Hint, expected: [f32; 4]) {
        let bounds = actual.unwrap();
        let near = bounds
            .iter()
            .zip(expected)
            .all(|(a, b)| (a - b).abs() < 0.01);
        assert!(near, "{bounds:?} is not {expected:?}");
    }

    #[test]
    fn a_layer_is_the_union_of_what_it_draws() {
        let moved = ts([1.0, 0.0, 100.0, 0.0, 1.0, -5.0]);
        let fills = vec![fill(PathId(0)), fill_with(0, moved, INK, 1.0)];
        assert_near(around(fills, IDENTITY, 1.0), [10.0, 5.0, 114.0, 14.0]);

        let rotated = ts([0.6, -0.8, 40.0, 0.8, 0.6, 20.0]);
        let fills = vec![fill_with(2, rotated, INK, 1.0)];
        assert_near(around(fills, IDENTITY, 1.0), [24.0, 20.0, 52.0, 48.0]);

        // Clips count neither as ink nor as a limit.
        let clipped = vec![clip(PathId(1)), fill(PathId(0)), PaintCmd::PopClip];
        assert_near(around(clipped, IDENTITY, 1.0), [10.0, 10.0, 14.0, 14.0]);

        for id in [0, 1] {
            let boolean = PaintCmd::FillBoolean {
                bool_id: BooleanId(id),
                transform: IDENTITY,
                node_size: [44.0, 54.0],
                paint: ResolvedPaint::Solid(INK),
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            };
            let bounds = around(vec![boolean], IDENTITY, 1.0);
            assert_near(bounds, [10.0, 10.0, 44.0, 54.0]);
        }
    }

    #[test]
    fn nested_layers_fold_into_their_parents_with_their_blur() {
        // Radius 4 is a sigma of 2 px, which reaches 6 px, and the layer keeps 2 px more.
        let dl = scene(vec![
            plain(None),
            fill(PathId(0)),
            plain(Some(4.0)),
            fill(PathId(1)),
            POP,
            POP,
        ]);
        let bounds = derive_at(&dl, IDENTITY, 1.0);
        assert_near(bounds.get(2), [100.0, 50.0, 110.0, 60.0]);
        assert_near(bounds.get(0), [10.0, 10.0, 118.0, 68.0]);
        assert_eq!(bounds.get(1), None);

        let blurred = vec![
            pass_through(Some(4.0)),
            fill(PathId(1)),
            PaintCmd::PopPassThroughLayer,
        ];
        let bounds = around(blurred, IDENTITY, 1.0);
        assert_near(bounds, [92.0, 42.0, 118.0, 68.0]);

        let masked = vec![
            mask(MaskKind::Alpha),
            fill(PathId(0)),
            PaintCmd::BeginMaskContent,
            fill(PathId(1)),
            PaintCmd::PopMaskGroup,
        ];
        let bounds = around(masked, IDENTITY, 1.0);
        assert_near(bounds, [10.0, 10.0, 110.0, 60.0]);
    }

    #[test]
    fn shadows_reach_by_offset_spread_and_blur_in_target_pixels() {
        let shadow = || vec![drop_shadow(path_source(1), [20.0, -10.0], 4.0, 3.0)];
        // 6 px of blur, 3 of spread and 3 of padding around the source and its shadow.
        let bounds = around(shadow(), IDENTITY, 1.0);
        assert_near(bounds, [88.0, 28.0, 142.0, 72.0]);
        let double = ts([2.0, 0.0, 0.0, 0.0, 2.0, 0.0]);
        let bounds = around(shadow(), double, 2.0);
        assert_near(bounds, [89.5, 29.5, 140.5, 70.5]);
        // The offset does not turn with the viewport, so it does turn in the scene.
        let quarter_turn = ts([0.0, -1.0, 0.0, 1.0, 0.0, 0.0]);
        let bounds = around(shadow(), quarter_turn, 1.0);
        assert_near(bounds, [78.0, 18.0, 122.0, 72.0]);
    }

    #[test]
    fn reach_adds_up_along_what_effects_read() {
        let glass = || PaintCmd::BackgroundBlur {
            spec: blur_spec(1, IDENTITY, 4.0),
            opacity: 1.0,
        };
        let reach = |commands: Vec<PaintCmd>| {
            let dl = scene(commands);
            let bounds = derive_at(&dl, IDENTITY, 1.0);
            (0..dl.commands.len())
                .filter_map(|command| bounds.reach(command))
                .collect::<Vec<_>>()
        };
        let pop_pass = || PaintCmd::PopPassThroughLayer;
        // Sigma 2 reaches 6 px, and the fill behind glass has sigma 4 and reaches 12 px more.
        assert_eq!(reach(vec![plain(None), fill(PathId(0)), POP]), [0]);
        assert_eq!(reach(vec![plain(Some(4.0)), glass(), glass(), POP]), [42]);
        // Shadows read only their shape: 21 px of offset and 4 of spread, each rounded up, and 6 of blur.
        let shadow = || drop_shadow(path_source(1), [20.0, -10.0], 4.0, 3.0);
        assert_eq!(reach(vec![plain(None), shadow(), shadow(), POP]), [31]);
        // A pass-through layer starts as its parent's pixels, and an isolated one starts empty.
        let nested = vec![
            pass_through(None),
            glass(),
            pass_through(Some(4.0)),
            glass(),
            pop_pass(),
            pop_pass(),
        ];
        assert_eq!(reach(nested), [42, 24]);
        let nested = vec![
            pass_through(None),
            glass(),
            plain(Some(4.0)),
            POP,
            pop_pass(),
        ];
        assert_eq!(reach(nested), [18, 6]);
        let masked = vec![
            mask(MaskKind::Alpha),
            shadow(),
            PaintCmd::BeginMaskContent,
            glass(),
            PaintCmd::PopMaskGroup,
        ];
        assert_eq!(reach(masked), [49]);
        let endless = drop_shadow(path_source(1), [f32::INFINITY, 0.0], 0.0, 0.0);
        assert!(reach(vec![plain(None), endless, POP])[0] >= 200);
        assert!(reach(vec![plain(None), fill(PathId(0))]).is_empty());
    }

    #[test]
    fn unknown_bounds_spread_to_enclosing_layers_only() {
        let far = |x| fill_with(0, ts([1.0, 0.0, x, 0.0, 1.0, 0.0]), INK, 1.0);
        let shadow = drop_shadow(path_source(0), [f32::NAN, 0.0], 1.0, 0.0);
        for unknown in [
            fill(PathId(9)),
            far(f32::NAN),
            far(f32::INFINITY),
            shadow,
            stroke(
                0,
                [4.0; 2],
                stroke_spec(
                    f32::INFINITY,
                    StrokeAlign::Center,
                    StrokeCap::None,
                    StrokeJoin::Round,
                ),
            ),
        ] {
            let name = format!("{unknown:?}");
            let dl = scene(vec![
                plain(None),
                plain(None),
                unknown,
                POP,
                plain(None),
                fill(PathId(0)),
                POP,
                POP,
            ]);
            let bounds = derive_at(&dl, IDENTITY, 1.0);
            assert_eq!((bounds.get(0), bounds.get(1)), (None, None), "{name}");
            assert_near(bounds.get(4), [10.0, 10.0, 14.0, 14.0]);
        }
        let singular = ts([1.0, 1.0, 0.0, 1.0, 1.0, 0.0]);
        for viewport in [singular, ts([f32::NAN, 0.0, 0.0, 0.0, 1.0, 0.0])] {
            assert_eq!(around(vec![fill(PathId(0))], viewport, 1.0), None);
        }
    }

    #[test]
    fn empty_layers_are_a_point_and_do_not_widen_their_parent() {
        let nothing = Some([0.0; 4]);
        assert_eq!(around(Vec::new(), IDENTITY, 1.0), nothing);
        assert_eq!(around(vec![fill(PathId(3))], IDENTITY, 1.0), nothing);
        let nested = vec![plain(Some(9.0)), POP, fill(PathId(1))];
        assert_near(around(nested, IDENTITY, 1.0), [100.0, 50.0, 110.0, 60.0]);
    }

    #[test]
    fn hinted_and_background_blurred_layers_get_no_entry() {
        let hinted = isolated(1.0, BlendMode::Normal, None, Some([0.0, 0.0, 5.0, 5.0]));
        let mut blurred = plain(None);
        if let PaintCmd::PushIsolatedLayer { bg_blurs, .. } = &mut blurred {
            bg_blurs.push(blur_spec(1, IDENTITY, 4.0));
        }
        let dl = scene(vec![
            plain(None),
            hinted,
            fill(PathId(0)),
            POP,
            blurred,
            POP,
            POP,
        ]);
        let bounds = derive_at(&dl, IDENTITY, 1.0);
        assert_eq!((bounds.get(1), bounds.get(4)), (None, None));
        // The blurred backdrop is read 8 px around the path.
        assert_near(bounds.get(0), [8.0, 8.0, 118.0, 68.0]);
    }

    #[test]
    fn malformed_lists_get_no_bounds_at_all() {
        let layer = || vec![plain(None), fill(PathId(0)), POP];
        let tails = [
            vec![plain(None)],
            vec![POP],
            vec![plain(None), PaintCmd::PopPassThroughLayer],
            vec![plain(None), PaintCmd::PopClip, POP],
            vec![plain(None), clip(PathId(0)), POP],
            vec![mask(MaskKind::Alpha), PaintCmd::PopMaskGroup],
            vec![PaintCmd::BeginMaskContent],
        ];
        assert!(derive_at(&scene(layer()), IDENTITY, 1.0).get(0).is_some());
        for tail in tails {
            let mut commands = layer();
            commands.extend(tail);
            let dl = scene(commands);
            let bounds = derive_at(&dl, IDENTITY, 1.0);
            assert_eq!(bounds.get(0), None, "{:?}", dl.commands);
        }
    }

    #[test]
    fn the_table_stays_charged_until_it_is_dropped() {
        let dl = scene(vec![plain(None), fill(PathId(0)), POP]);
        let budget = RequestMemoryBudget::new(MIB);
        let derive = |budget| LayerBounds::derive(&dl, IDENTITY, 1.0, [200, 160], budget);
        let bounds = derive(&budget).unwrap();
        let held = budget.current_bytes();
        assert!(held > 0 && held < budget.peak_bytes());
        drop(bounds);
        assert_eq!(budget.current_bytes(), 0);
        let limited = derive(&RequestMemoryBudget::new(8));
        assert!(matches!(limited, Err(DesignError::LimitExceeded { .. })));
    }

    #[test]
    fn stroke_bounds_contain_every_expanded_outline() {
        let mut wedge = PathBuilder::new();
        wedge.move_to(10.0, 10.0);
        wedge.line_to(40.0, 12.0);
        wedge.line_to(10.0, 14.0);
        let mut curve = PathBuilder::new();
        curve.move_to(5.0, 5.0);
        curve.cubic_to(40.0, 0.0, 0.0, 30.0, 35.0, 25.0);
        let shapes =
            [wedge, curve].map(|path| PathData::from_tiny_skia_path(&path.finish().unwrap()));
        let (budget, node_size) = (RequestMemoryBudget::new(8 * MIB), [40.0, 20.0]);
        let (mut farthest, mut checked) = (0.0_f32, 0);
        for shape in shapes {
            for align in [
                StrokeAlign::Inside,
                StrokeAlign::Center,
                StrokeAlign::Outside,
            ] {
                for cap in [
                    StrokeCap::None,
                    StrokeCap::Round,
                    StrokeCap::Square,
                    StrokeCap::LineArrow,
                    StrokeCap::TriangleArrow,
                ] {
                    for join in [StrokeJoin::Miter, StrokeJoin::Bevel, StrokeJoin::Round] {
                        for (weight, dashed) in [(0.4, false), (3.0, false), (3.0, true)] {
                            let mut spec = stroke_spec(weight, align, cap, join);
                            spec.miter_limit = 20.0;
                            if dashed {
                                spec.dash_pattern = vec![4.0, 2.0];
                                spec.dashed_rrect = Some((CornerRadii::uniform(4.0), 0.5));
                            }
                            let expanded = expand_stroke_path_for_scale(
                                &shape, node_size, &spec, 1.0, &budget,
                            );
                            let expanded = expanded.unwrap().unwrap();
                            let dl = list(|b| {
                                b.push_path(shape.clone()).unwrap();
                                let stroked = stroke(0, node_size, spec.clone());
                                for cmd in [plain(None), stroked, POP] {
                                    b.push_cmd(cmd).unwrap();
                                }
                            });
                            let derived = derive_at(&dl, IDENTITY, 1.0).get(0).unwrap();
                            for outline in [
                                Some(&expanded.stroke_path),
                                expanded.arrow_caps_path.as_ref(),
                            ]
                            .into_iter()
                            .flatten()
                            {
                                let [x0, y0, x1, y1] = outline.bounds;
                                let inside = derived[0] <= x0
                                    && derived[1] <= y0
                                    && derived[2] >= x1
                                    && derived[3] >= y1;
                                assert!(inside, "{derived:?} cuts {:?}: {spec:?}", outline.bounds);
                                farthest = farthest.max(x1);
                                checked += 1;
                            }
                        }
                    }
                }
            }
        }
        // The wedge's miter spike proves that the outlines leave their paths by far more than a weight.
        assert!(checked >= 270 && farthest > 60.0, "{checked}, {farthest}");
    }

    #[test]
    fn implicit_origin_without_leading_move_to_is_included_in_bounds() {
        use crate::raster::display_list::PathVerb;

        let points = vec![[100.0, 100.0], [120.0, 100.0], [120.0, 120.0]];
        let path = PathData {
            verbs: vec![
                PathVerb::LineTo,
                PathVerb::LineTo,
                PathVerb::LineTo,
                PathVerb::Close,
            ],
            bounds: PathData::compute_bounds(&points),
            points,
        };
        assert_eq!(path.bounds, [100.0, 100.0, 120.0, 120.0]);
        let dl = list(|b| {
            let id = b.push_path(path).unwrap();
            b.push_cmd(plain(None)).unwrap();
            b.push_cmd(fill(id)).unwrap();
            b.push_cmd(POP).unwrap();
        });
        let bounds = derive_at(&dl, IDENTITY, 1.0)
            .get(0)
            .expect("derived bounds for implicit-origin path");
        assert!(
            bounds[0] <= 0.0 && bounds[1] <= 0.0 && bounds[2] >= 120.0 && bounds[3] >= 120.0,
            "implicit origin (0, 0) was clipped: {bounds:?}"
        );
    }
}

/// Pixel-aligned 8x8 nodes, each in an isolated layer of its own.
fn small_layers(count: u16, opacity: f32, blend_mode: BlendMode, ink: ColorRgba) -> DisplayList {
    list(|b| {
        push_rect(b, [0.0, 0.0, 8.0, 8.0]);
        for index in 0..count {
            let (x, y) = (index % 20 * 70 + 4, index / 20 * 55 + 6);
            let place = ts([1.0, 0.0, f32::from(x), 0.0, 1.0, f32::from(y)]);
            for cmd in [
                isolated(opacity, blend_mode, None, None),
                fill_with(0, place, ink, 1.0),
                POP,
            ] {
                b.push_cmd(cmd).unwrap();
            }
        }
    })
}

#[test]
fn many_small_isolated_layers_fit_the_work_cap_and_match_the_cpu() {
    const SIZE: [u32; 2] = [1440, 900];
    let Some(mut rig) = Rig::new("many_small_isolated_layers_fit_the_work_cap") else {
        return;
    };
    rig.budget = RequestMemoryBudget::new(64 * MIB);
    // Every product of these colors is far from a rounding tie, so both rasterizers must agree.
    let background = ColorRgba::new(0.4, 0.4, 0.4, 1.0);
    let target = GpuReplayTarget {
        viewport_ts: IDENTITY,
        eff_scale: PLAIN_SCALE,
        target_size: SIZE,
        background: Some(background),
        rounding: FigmaRounding::DEFAULT,
    };
    let faded = (0.5, BlendMode::Normal, ColorRgba::new(1.0, 0.0, 1.0, 0.4));
    let multiplied = (1.0, BlendMode::Multiply, ColorRgba::new(0.6, 1.0, 0.0, 1.0));
    for (opacity, blend_mode, ink) in [faded, multiplied] {
        let dl = small_layers(100, opacity, blend_mode, ink);
        let actual = render(&mut rig, &dl, target);

        let mut expected = Pixmap::new(SIZE[0], SIZE[1]).unwrap();
        expected.fill(color_to_skia(background, 1.0));
        let blank = expected.data().to_vec();
        let params = CpuReplayParams {
            viewport_ts: Transform::identity(),
            eff_scale: PLAIN_SCALE,
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        };
        CpuTinySkiaBackend::new(&NoAssets, RequestMemoryBudget::new(256 * MIB))
            .replay_into_pixmap(&dl, &mut expected, params, &mut Vec::new())
            .unwrap();
        // The background is opaque, so premultiplied and straight pixels are the same bytes.
        assert!(actual == expected.data(), "{blend_mode:?} differs");
        let changed = actual
            .as_chunks::<4>()
            .0
            .iter()
            .zip(blank.as_chunks::<4>().0);
        let changed = changed.filter(|(pixel, below)| pixel != below).count();
        assert_eq!(changed, 100 * 8 * 8, "{blend_mode:?}");

        // Work grows with the count, so 100 layers stay below about a third of the cap.
        let threefold = small_layers(300, opacity, blend_mode, ink);
        render(&mut rig, &threefold, target);
    }
    ensure_healthy(&rig.ctx).unwrap();
}

/// Larger than any canvas below.
const EVERYWHERE: Hint = Some([-1000.0, -1000.0, 1000.0, 1000.0]);
/// `[x, y, w, h]` of `PathId(0)`, the node.
const NODE: [f32; 4] = [30.0, 20.0, 16.0, 12.0];
/// Turns `PathId(2)` onto whole scene units, partly below and beside the node.
const TURN: Transform2D = ts([0.6, -0.8, 40.0, 0.8, 0.6, 20.0]);

fn effect_scene(commands: Vec<PaintCmd>) -> DisplayList {
    list(|b| {
        for rect in [NODE, [34.0, 24.0, 4.0, 4.0], [0.0, 0.0, 20.0, 20.0]] {
            push_rect(b, rect);
        }
        let mut line = PathBuilder::new();
        line.move_to(26.0, 34.0);
        line.line_to(50.0, 34.0);
        b.push_tiny_skia_path(&line.finish().unwrap()).unwrap();
        let children = [0, 1].map(|path| BooleanExpr::Leaf {
            path: PathId(path),
            fill_rule: RULE,
            transform: IDENTITY,
        });
        b.push_boolean(BooleanExpr::Combine {
            op: BooleanOp::Subtract,
            children: children.to_vec(),
        })
        .unwrap();
        for cmd in commands {
            b.push_cmd(cmd).unwrap();
        }
    })
}

/// Contents of an isolated layer with its own blur radius; inner isolated layers carry `hint`.
fn effect_scenes(hint: Hint) -> Vec<(&'static str, Option<f32>, Vec<PaintCmd>)> {
    let node = || fill_with(0, IDENTITY, INK, 1.0);
    let small = || fill_with(1, IDENTITY, INK, 1.0);
    let turned = || fill_with(2, TURN, INK, 1.0);
    let boolean = EffectSource::Boolean(BooleanId(0));
    let shadow = || drop_shadow(path_source(0), [5.0, 4.0], 4.0, 2.0);
    let corners = stroke_spec(
        3.0,
        StrokeAlign::Outside,
        StrokeCap::None,
        StrokeJoin::Miter,
    );
    let mut arrow = stroke_spec(
        2.0,
        StrokeAlign::Center,
        StrokeCap::TriangleArrow,
        StrokeJoin::Miter,
    );
    arrow.open_shape = true;
    let mut over_blur = isolated(0.7, BlendMode::Normal, None, None);
    if let PaintCmd::PushIsolatedLayer { bg_blurs, .. } = &mut over_blur {
        bg_blurs.push(blur_spec(2, TURN, 4.0));
    }
    let boolean_stroke = PaintCmd::StrokeBoolean {
        bool_id: BooleanId(0),
        transform: IDENTITY,
        node_size: [16.0, 12.0],
        weight: 2.0,
        align: StrokeAlign::Outside,
        paint: ResolvedPaint::Solid(INK),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    };
    let icon = PaintCmd::DrawSvgIcon {
        tinted_svg: concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4">"#,
            r##"<rect x="-9" y="1" width="99" height="2" fill="#123456"/></svg>"##
        )
        .to_owned(),
        transform: ts([1.0, 0.0, 44.0, 0.0, 1.0, 30.0]),
        svg_size: [4.0, 4.0],
        node_size: [10.0, 10.0],
    };
    let background_blur = PaintCmd::BackgroundBlur {
        spec: blur_spec(2, TURN, 4.0),
        opacity: 1.0,
    };
    let inner_shadow = PaintCmd::InnerShadow {
        source: boolean,
        color: INK,
        offset: [2.0, 1.0],
        radius: 3.0,
        spread: 1.0,
        blend_mode: BlendMode::Multiply,
    };
    let blurred_child = isolated(0.8, BlendMode::Normal, Some(5.0), hint);
    let multiplied_child = isolated(0.8, BlendMode::Multiply, None, hint);
    vec![
        ("drop shadow", None, vec![shadow(), node()]),
        (
            "Boolean shadows",
            None,
            vec![
                drop_shadow(boolean, [-6.0, -5.0], 3.0, -1.0),
                node(),
                inner_shadow,
            ],
        ),
        ("layer blur", Some(6.0), vec![node()]),
        ("miter stroke", None, vec![stroke(0, [16.0, 12.0], corners)]),
        ("arrow stroke", None, vec![stroke(3, [24.0, 1.0], arrow)]),
        ("Boolean stroke", None, vec![boolean_stroke]),
        ("rotated child", None, vec![node(), turned()]),
        ("icon", None, vec![node(), icon]),
        (
            "nested blurred layer",
            None,
            vec![small(), blurred_child, node(), POP],
        ),
        (
            "nested multiplied layer",
            Some(3.0),
            vec![turned(), multiplied_child, node(), POP],
        ),
        ("background blur", None, vec![node(), background_blur]),
        (
            "layer over a background blur",
            None,
            vec![node(), over_blur, small(), POP],
        ),
        (
            "blurred pass-through",
            None,
            vec![
                small(),
                pass_through(Some(5.0)),
                node(),
                PaintCmd::PopPassThroughLayer,
            ],
        ),
        (
            "luminance mask",
            None,
            vec![
                mask(MaskKind::Luminance),
                shadow(),
                PaintCmd::BeginMaskContent,
                turned(),
                PaintCmd::PopMaskGroup,
            ],
        ),
    ]
}

#[test]
fn derived_bounds_change_no_pixel_of_a_full_canvas_layer() {
    const SIZE: [u32; 2] = [240, 180];
    let Some(mut rig) = Rig::new("derived_bounds_change_no_pixel") else {
        return;
    };
    let wrapped = |hint: Hint| {
        effect_scenes(hint)
            .into_iter()
            .map(move |(name, blur, content)| {
                let mut commands = vec![isolated(0.5, BlendMode::Normal, blur, hint)];
                commands.extend(content);
                commands.push(POP);
                (name, effect_scene(commands))
            })
    };
    for ((name, derived), (_, full)) in wrapped(None).zip(wrapped(EVERYWHERE)) {
        // Fully visible, cut by two canvas edges, and with only effects left on the canvas.
        for (view, [x, y]) in [[0.0, 0.0], [-100.0, -70.0], [-145.0, -60.0]]
            .into_iter()
            .enumerate()
        {
            let viewport_ts = ts([PLAIN_SCALE, 0.0, x, 0.0, PLAIN_SCALE, y]);
            let target = GpuReplayTarget {
                viewport_ts,
                eff_scale: PLAIN_SCALE,
                target_size: SIZE,
                background: None,
                rounding: FigmaRounding::DEFAULT,
            };
            let actual = render(&mut rig, &derived, target);
            let expected = render(&mut rig, &full, target);
            assert!(actual == expected, "{name} differs in view {view}");
            if view > 0 {
                continue;
            }

            let budget = RequestMemoryBudget::new(MIB);
            let bounds =
                LayerBounds::derive(&derived, viewport_ts, PLAIN_SCALE, SIZE, &budget).unwrap();
            let [x0, y0, x1, y1] = bounds.get(0).unwrap();
            let area = (x1 - x0) * (y1 - y0);
            assert!(area < 80.0 * 60.0 * 0.6, "{name} is not cropped: {area}");

            let [left, top, width, height] = NODE.map(|v| (v * PLAIN_SCALE) as usize);
            let in_node =
                |x, y| (left..left + width).contains(&x) && (top..top + height).contains(&y);
            let row = SIZE[0] as usize;
            let ink = actual
                .as_chunks::<4>()
                .0
                .iter()
                .enumerate()
                .any(|(index, pixel)| pixel[3] > 0 && !in_node(index % row, index / row));
            assert!(ink, "{name} draws nothing outside its node");
        }
    }
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn layers_cropped_to_a_clip_show_the_pixels_of_whole_ones() {
    const SIZE: [u32; 2] = [240, 180];
    /// Half-open pixels that the clip leaves.
    const SHOWN: [usize; 4] = [96, 66, 141, 105];
    let Some(mut rig) = Rig::new("layers_cropped_to_a_clip") else {
        return;
    };
    let target = GpuReplayTarget {
        viewport_ts: ts([PLAIN_SCALE, 0.0, 0.0, 0.0, PLAIN_SCALE, 0.0]),
        eff_scale: PLAIN_SCALE,
        target_size: SIZE,
        background: None,
        rounding: FigmaRounding::DEFAULT,
    };
    let wrappers: [Wrapper; 4] = [
        |blur, content| [vec![plain(blur)], content, vec![POP]].concat(),
        |blur, content| {
            let pop = vec![PaintCmd::PopPassThroughLayer];
            [vec![pass_through(blur)], content, pop].concat()
        },
        |_, content| {
            let source = fill_with(2, TURN, INK, 1.0);
            let push = vec![mask(MaskKind::Alpha), source, PaintCmd::BeginMaskContent];
            [push, content, vec![PaintCmd::PopMaskGroup]].concat()
        },
        |_, content| {
            let push = vec![mask(MaskKind::Luminance)];
            let shown = fill_with(2, TURN, INK, 1.0);
            let rest = vec![PaintCmd::BeginMaskContent, shown, PaintCmd::PopMaskGroup];
            [push, content, rest].concat()
        },
    ];
    for (kind, wrap) in wrappers.into_iter().enumerate() {
        for (name, blur, content) in effect_scenes(None) {
            let below = fill_with(2, TURN, ColorRgba::new(0.2, 0.5, 0.9, 1.0), 1.0);
            let layer = wrap(blur, content);
            let whole = effect_scene([vec![below.clone()], layer.clone()].concat());
            let [x0, y0, x1, y1] = SHOWN.map(|v| v as f32 / PLAIN_SCALE);
            // Nothing is cropped to a clip that hides its outline instead of what lies outside.
            let windowed = |is_inverted: bool| {
                list(|b| {
                    for path in &whole.paths {
                        b.push_path(path.clone()).unwrap();
                    }
                    for boolean in &whole.booleans {
                        b.push_boolean(boolean.clone()).unwrap();
                    }
                    let window = PathId(whole.paths.len() as u32);
                    let mut window_clip = clip(window);
                    if let PaintCmd::PushClip {
                        fill_rule,
                        inverted,
                        ..
                    } = &mut window_clip
                        && is_inverted
                    {
                        let mut around = PathBuilder::new();
                        around.push_rect(Rect::from_ltrb(-50.0, -50.0, 300.0, 300.0).unwrap());
                        around.push_rect(Rect::from_ltrb(x0, y0, x1, y1).unwrap());
                        b.push_tiny_skia_path(&around.finish().unwrap()).unwrap();
                        (*fill_rule, *inverted) = (PathFillRule::EvenOdd, true);
                    } else {
                        push_rect(b, [x0, y0, x1 - x0, y1 - y0]);
                    }
                    b.push_cmd(below.clone()).unwrap();
                    b.push_cmd(window_clip).unwrap();
                    for cmd in &layer {
                        b.push_cmd(cmd.clone()).unwrap();
                    }
                    b.push_cmd(PaintCmd::PopClip).unwrap();
                })
            };
            let uncropped = render(&mut rig, &windowed(true), target);
            let expected = render(&mut rig, &whole, target);
            let actual = render(&mut rig, &windowed(false), target);
            let pixels = |bytes: &[u8]| -> Vec<[u8; 4]> {
                let row = SIZE[0] as usize;
                let rows = SHOWN[1]..SHOWN[3];
                let shown = rows.flat_map(|y| (SHOWN[0]..SHOWN[2]).map(move |x| y * row + x));
                shown.map(|at| bytes.as_chunks::<4>().0[at]).collect()
            };
            let (expected, actual) = (pixels(&expected), pixels(&actual));
            assert!(
                actual == pixels(&uncropped),
                "{name} in wrapper {kind} is cropped"
            );
            // A background blur reads only what the clip leaves.
            let is_glass = name.contains("background blur");
            assert!(
                is_glass || actual == expected,
                "{name} in wrapper {kind} differs"
            );
            assert!(expected.iter().any(|pixel| *pixel != expected[0]), "{name}");
        }
    }
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn off_canvas_and_empty_layers_are_skipped_without_a_trace() {
    let Some(mut rig) = Rig::new("off_canvas_and_empty_layers_are_skipped") else {
        return;
    };
    let target = GpuReplayTarget {
        viewport_ts: IDENTITY,
        eff_scale: PLAIN_SCALE,
        target_size: [24, 16],
        background: None,
        rounding: FigmaRounding::DEFAULT,
    };
    let away = ts([1.0, 0.0, 500.0, 0.0, 1.0, 0.0]);
    let layers = list_of(vec![
        plain(None),
        fill_with(0, away, INK, 1.0),
        POP,
        plain(Some(4.0)),
        POP,
        fill(PathId(0)),
    ]);
    let actual = render(&mut rig, &layers, target);
    let alone = list_of(vec![fill(PathId(0))]);
    assert_eq!(actual, render(&mut rig, &alone, target));
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn an_off_canvas_layer_still_reports_its_missing_image() {
    let Some(mut rig) = Rig::new("an_off_canvas_layer_still_reports_its_missing_image") else {
        return;
    };
    let mut image = fill(PathId(0));
    if let PaintCmd::FillPath { paint, .. } = &mut image {
        *paint = ResolvedPaint::Image {
            asset_hash: "missing".to_owned(),
            node_id: "photo".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
            is_video_poster: false,
        };
    }
    let dl = list(|b| {
        push_rect(b, [500.0, 500.0, 8.0, 8.0]);
        for cmd in [plain(None), image, POP] {
            b.push_cmd(cmd).unwrap();
        }
    });
    let target = GpuReplayTarget {
        viewport_ts: IDENTITY,
        eff_scale: PLAIN_SCALE,
        target_size: [64, 64],
        background: None,
        rounding: FigmaRounding::DEFAULT,
    };
    let mut found = Vec::new();
    render_display_list_to_rgba_blocking(rig.resources(), &dl, target, &mut found).unwrap();
    let codes: Vec<_> = found.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(codes, ["MissingImageAsset"]);
}
