//! A whole 2x frame never needs more memory at a time than its plan says, whatever it draws.

use tiny_skia::{PathBuilder, Rect};

use super::super::readback::wait_for_submission;
use super::super::replay::tests::{MIB, Rig, list};
use super::super::replay::{GpuReplayTarget, render_display_list_to_texture};
use super::super::replay_upload::UPLOAD_CHUNK_BYTES;
use super::*;
use crate::ir::{BlendMode, BlurLook, BooleanOp, ColorRgba, FigmaRounding, MaskKind, Transform2D};
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, BooleanId, DisplayListBuilder, EffectSource, GlassSpec, PaintCmd,
    PathFillRule, PathId, ResolvedPaint,
};
use crate::raster::exact::glass::GlassParams;

const OUTPUT: [u32; 2] = [700, 500];
const RULE: PathFillRule = PathFillRule::NonZero;
/// A slanted outline over the whole frame.
const SHAPE: PathId = PathId(0);
const POP: PaintCmd = PaintCmd::PopIsolatedLayer;

fn fill(blend_mode: BlendMode) -> PaintCmd {
    PaintCmd::FillPath {
        path: SHAPE,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [1.0; 2],
        paint: ResolvedPaint::Solid(ColorRgba::new(0.2, 0.5, 0.7, 0.6)),
        blend_mode,
        opacity: 1.0,
    }
}

fn spec() -> BgBlurSpec {
    BgBlurSpec {
        path: SHAPE,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        radius: 5.0,
        is_rect: true,
        is_in_round_clip: false,
        clip_shadow: None,
        cut: None,
        ink: None,
    }
}

fn glass() -> PaintCmd {
    PaintCmd::BackgroundBlur {
        spec: spec(),
        opacity: 0.9,
    }
}

fn glass_effect() -> PaintCmd {
    PaintCmd::Glass {
        spec: GlassSpec {
            path: SHAPE,
            fill_rule: RULE,
            transform: Transform2D::identity(),
            params: GlassParams {
                size: OUTPUT.map(|side| side as f32),
                corner_radii: [24.0; 4],
                depth: 20.0,
                refraction: 0.8,
                dispersion: 0.5,
                light: 0.6,
                angle_deg: 45.0,
                frost: 4.0,
                bevel: 0.0,
                reflection: 0.0,
            },
            is_rounded_box: true,
        },
        opacity: 1.0,
    }
}

fn layer(blend_mode: BlendMode, blur: Option<f32>, bg_blurs: Vec<BgBlurSpec>) -> PaintCmd {
    PaintCmd::PushIsolatedLayer {
        opacity: 0.7,
        blend_mode,
        layer_blur_radius: blur,
        bg_blurs,
        bounds_hint: None,
    }
}

fn plain() -> PaintCmd {
    layer(BlendMode::Normal, None, Vec::new())
}

/// Without a spread, so that its blur comes from the lattice.
fn lattice_shadow(source: EffectSource) -> PaintCmd {
    PaintCmd::DropShadow {
        source,
        color: ColorRgba::new(0.0, 0.0, 0.0, 0.5),
        offset: [3.0, 4.0],
        radius: 6.0,
        spread: 0.0,
        show_behind_node: false,
        blend_mode: BlendMode::Multiply,
        is_layered: false,
    }
}

fn shadow(source: EffectSource, is_inner: bool) -> PaintCmd {
    let (color, blend_mode) = (ColorRgba::new(0.0, 0.0, 0.0, 0.5), BlendMode::Multiply);
    if is_inner {
        PaintCmd::InnerShadow {
            source,
            color,
            offset: [3.0, 4.0],
            radius: 0.0,
            spread: 2.0,
            blend_mode,
        }
    } else {
        PaintCmd::DropShadow {
            source,
            color,
            offset: [3.0, 4.0],
            radius: 0.0,
            spread: 2.0,
            show_behind_node: false,
            blend_mode,
            is_layered: false,
        }
    }
}

const OUTLINE: EffectSource = EffectSource::Path {
    path: SHAPE,
    fill_rule: RULE,
    transform: Transform2D {
        m00: 1.0,
        m01: 0.0,
        m02: 0.0,
        m10: 0.0,
        m11: 1.0,
        m12: 0.0,
    },
};
const BOOLEAN: BooleanId = BooleanId(0);

fn boolean() -> PaintCmd {
    PaintCmd::FillBoolean {
        bool_id: BOOLEAN,
        transform: Transform2D::identity(),
        node_size: OUTPUT.map(|side| side as f32),
        paint: ResolvedPaint::Solid(ColorRgba::new(0.8, 0.1, 0.1, 0.8)),
        blend_mode: BlendMode::Screen,
        opacity: 1.0,
    }
}

fn masked(kind: MaskKind, content: Vec<PaintCmd>) -> Vec<PaintCmd> {
    let source = vec![
        PaintCmd::PushMaskGroup {
            kind,
            vector_mask: None,
        },
        fill(BlendMode::Multiply),
        PaintCmd::BeginMaskContent,
    ];
    [source, content, vec![PaintCmd::PopMaskGroup]].concat()
}

fn within(open: PaintCmd, content: Vec<PaintCmd>, close: PaintCmd) -> Vec<PaintCmd> {
    [vec![open], content, vec![close]].concat()
}

fn pass_through() -> PaintCmd {
    PaintCmd::PushPassThroughLayer {
        opacity: 0.6,
        roi_scene_bounds: None,
    }
}

const POP_THROUGH: PaintCmd = PaintCmd::PopPassThroughLayer;

fn scenes() -> Vec<(&'static str, Vec<PaintCmd>)> {
    let blends = || fill(BlendMode::Multiply);
    let glasses = |blend_mode, blur, count| {
        let open = layer(blend_mode, blur, vec![spec(); count]);
        within(open, vec![blends()], POP)
    };
    vec![
        ("fills", vec![blends(), blends()]),
        ("drop shadow", vec![blends(), shadow(OUTLINE, false)]),
        ("lattice", vec![blends(), lattice_shadow(OUTLINE)]),
        (
            "lattice of a Boolean",
            vec![blends(), lattice_shadow(EffectSource::Boolean(BOOLEAN))],
        ),
        ("inner shadow", vec![blends(), shadow(OUTLINE, true)]),
        (
            "shadow of a Boolean",
            vec![blends(), shadow(EffectSource::Boolean(BOOLEAN), true)],
        ),
        ("Boolean", vec![blends(), boolean()]),
        (
            "shadow in a layer",
            within(plain(), vec![blends(), shadow(OUTLINE, false)], POP),
        ),
        (
            "blurred layers",
            within(
                layer(BlendMode::Screen, Some(6.0), Vec::new()),
                within(
                    layer(BlendMode::Normal, Some(4.0), Vec::new()),
                    vec![blends()],
                    POP,
                ),
                POP,
            ),
        ),
        (
            "pass-through layers",
            within(
                pass_through(),
                within(pass_through(), vec![blends()], POP_THROUGH),
                POP_THROUGH,
            ),
        ),
        (
            "masks",
            masked(
                MaskKind::Alpha,
                masked(MaskKind::Luminance, vec![blends(), boolean()]),
            ),
        ),
        ("background blur", vec![blends(), glass()]),
        ("glass effect", vec![blends(), glass_effect()]),
        (
            "glass effect in blurred layer",
            within(
                layer(BlendMode::Normal, Some(4.0), Vec::new()),
                vec![blends(), glass_effect()],
                POP,
            ),
        ),
        (
            "background blur in layers",
            within(
                plain(),
                within(pass_through(), vec![blends(), glass()], POP_THROUGH),
                POP,
            ),
        ),
        ("layer over glass", glasses(BlendMode::Normal, None, 1)),
        (
            "blurred layer over two glasses",
            glasses(BlendMode::Normal, Some(7.0), 2),
        ),
        (
            "blending layer over glass",
            glasses(BlendMode::Multiply, None, 2),
        ),
        (
            "layer over glass in a mask",
            masked(MaskKind::Alpha, glasses(BlendMode::Normal, None, 2)),
        ),
    ]
}

/// The page behind the export, with an ancestor whose fills blend with each other only.
fn page() -> DisplayList {
    list(|b| {
        push_shape(b);
        for cmd in within(plain(), vec![fill(BlendMode::Multiply)], POP) {
            b.push_cmd(cmd).unwrap();
        }
    })
}

fn push_shape(b: &mut DisplayListBuilder) {
    let [width, height] = OUTPUT.map(|side| side as f32);
    let mut path = PathBuilder::new();
    path.push_oval(Rect::from_ltrb(-90.0, -70.0, width + 90.0, height + 70.0).unwrap());
    b.push_tiny_skia_path(&path.finish().unwrap()).unwrap();
}

#[test]
fn a_whole_frame_stays_within_the_memory_of_its_plan() {
    let Some(mut rig) = Rig::new("a_whole_frame_stays_within_the_memory_of_its_plan") else {
        return;
    };
    let target = GpuReplayTarget {
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size: OUTPUT,
        background: None,
        rounding: FigmaRounding::DEFAULT,
        look: BlurLook::DEFAULT,
    };
    for has_page in [false, true] {
        for (name, commands) in scenes() {
            let dl = list(|b| {
                if has_page {
                    b.set_underlay(page());
                }
                push_shape(b);
                let leaf = |x| BooleanExpr::Leaf {
                    path: SHAPE,
                    fill_rule: RULE,
                    transform: Transform2D {
                        m02: x,
                        ..Transform2D::identity()
                    },
                };
                b.push_boolean(BooleanExpr::Combine {
                    op: BooleanOp::Intersect,
                    children: vec![leaf(20.0), leaf(-20.0)],
                })
                .unwrap();
                for cmd in commands {
                    b.push_cmd(cmd).unwrap();
                }
            });
            let budget = RequestMemoryBudget::new(8 * MIB);
            let mut planner = SlicePlanner::new(&dl, &target, &budget, 8192, u64::MAX);
            let planned = planner.slicer().unwrap().whole_bytes().unwrap();
            assert!(
                planned <= whole_frame_bound(&dl, planner.canvas.size),
                "{name}"
            );
            // Uploads of each kind, and masks that one texel in a hundred outgrows by rounding.
            let left = planned + planned / 100 + 6 * UPLOAD_CHUNK_BYTES;
            rig.resources().pool.trim();
            let vram = rig.ctx.vram_budget().clone();
            assert_eq!(vram.current_bytes(), 0, "{name}");
            let pin = vram.try_reserve(vram.limit_bytes() - left).unwrap();
            let mut found = Vec::new();
            let drawn = render_display_list_to_texture(rig.resources(), &dl, target, &mut found);
            drawn.unwrap();
            assert!(found.is_empty(), "{name}, page {has_page}: {found:?}");
            wait_for_submission(&rig.ctx, None).unwrap();
            drop(pin);
        }
    }
}

#[test]
fn high_winding_nonzero_outline_glass_stays_within_plan_memory() {
    let Some(mut rig) = Rig::new("high_winding_nonzero_outline_glass_stays_within_plan_memory")
    else {
        return;
    };
    let size = [256, 256];
    let target = GpuReplayTarget {
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size: size,
        background: None,
        rounding: FigmaRounding::DEFAULT,
        look: BlurLook::DEFAULT,
    };
    let dl = list(|b| {
        let bg = b
            .push_tiny_skia_path(&PathBuilder::from_rect(
                Rect::from_xywh(0.0, 0.0, 256.0, 256.0).unwrap(),
            ))
            .unwrap();
        let mut pb = PathBuilder::new();
        // 1,050 overlapping contours -> 2,100 fan triangles (> 2048) -> HighWindingRg16FloatChunked (72 B/texel).
        for _ in 0..1050 {
            pb.push_rect(Rect::from_xywh(96.0, 96.0, 64.0, 64.0).unwrap());
        }
        let high_winding = b.push_tiny_skia_path(&pb.finish().unwrap()).unwrap();
        b.push_cmd(PaintCmd::FillPath {
            path: bg,
            fill_rule: RULE,
            transform: Transform2D::identity(),
            node_size: [256.0, 256.0],
            paint: ResolvedPaint::Solid(ColorRgba::new(0.2, 0.5, 0.7, 1.0)),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
        b.push_cmd(PaintCmd::Glass {
            spec: GlassSpec {
                path: high_winding,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                params: GlassParams {
                    size: [64.0, 64.0],
                    corner_radii: [0.0; 4],
                    depth: 20.0,
                    refraction: 0.8,
                    dispersion: 0.0,
                    light: 0.5,
                    angle_deg: 45.0,
                    frost: 2.0,
                    bevel: 0.0,
                    reflection: 0.0,
                },
                is_rounded_box: false,
            },
            opacity: 1.0,
        })
        .unwrap();
    });
    let budget = RequestMemoryBudget::new(8 * MIB);
    let mut planner = SlicePlanner::new(&dl, &target, &budget, 8192, u64::MAX);
    let planned = planner.slicer().unwrap().whole_bytes().unwrap();
    assert!(planned <= whole_frame_bound(&dl, planner.canvas.size));
    // Verify the tile plan actually reserved the 72 B/texel chunked mask peak (> 48 B/texel EvenOdd baseline).
    let eo_dl = list(|b| {
        let bg = b
            .push_tiny_skia_path(&PathBuilder::from_rect(
                Rect::from_xywh(0.0, 0.0, 256.0, 256.0).unwrap(),
            ))
            .unwrap();
        let mut pb = PathBuilder::new();
        for _ in 0..1050 {
            pb.push_rect(Rect::from_xywh(96.0, 96.0, 64.0, 64.0).unwrap());
        }
        let p = b.push_tiny_skia_path(&pb.finish().unwrap()).unwrap();
        b.push_cmd(PaintCmd::FillPath {
            path: bg,
            fill_rule: RULE,
            transform: Transform2D::identity(),
            node_size: [256.0, 256.0],
            paint: ResolvedPaint::Solid(ColorRgba::new(0.2, 0.5, 0.7, 1.0)),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
        b.push_cmd(PaintCmd::Glass {
            spec: GlassSpec {
                path: p,
                fill_rule: PathFillRule::EvenOdd,
                transform: Transform2D::identity(),
                params: GlassParams {
                    size: [64.0, 64.0],
                    corner_radii: [0.0; 4],
                    depth: 20.0,
                    refraction: 0.8,
                    dispersion: 0.0,
                    light: 0.5,
                    angle_deg: 45.0,
                    frost: 2.0,
                    bevel: 0.0,
                    reflection: 0.0,
                },
                is_rounded_box: false,
            },
            opacity: 1.0,
        })
        .unwrap();
    });
    let mut eo_planner = SlicePlanner::new(&eo_dl, &target, &budget, 8192, u64::MAX);
    let eo_planned = eo_planner.slicer().unwrap().whole_bytes().unwrap();
    assert!(
        planned > eo_planned,
        "NonZero high-winding plan ({planned}) must exceed EvenOdd plan ({eo_planned}) by chunked winding bytes"
    );
    let left = planned + planned / 100 + 6 * UPLOAD_CHUNK_BYTES;
    rig.resources().pool.trim();
    let vram = rig.ctx.vram_budget().clone();
    assert_eq!(vram.current_bytes(), 0);
    let pin = vram.try_reserve(vram.limit_bytes() - left).unwrap();
    let mut found = Vec::new();
    render_display_list_to_texture(rig.resources(), &dl, target, &mut found).unwrap();
    assert!(found.is_empty(), "diagnostics: {found:?}");
    wait_for_submission(&rig.ctx, None).unwrap();
    drop(pin);
}
