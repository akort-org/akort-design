use tiny_skia::{PathBuilder, Rect};

use super::super::WASM_VRAM_BUDGET_BYTES;
use super::super::replay::GpuReplayTarget;
use super::super::replay::tests::{MIB, clip, fill, list};
use super::canvas::overlap;
use super::*;
use crate::ir::{BlendMode, ColorRgba, FigmaRounding, MaskKind, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{BgBlurSpec, EffectSource, PathFillRule, PathId};

const RULE: PathFillRule = PathFillRule::NonZero;
const IDENTITY: Transform2D = Transform2D {
    m00: 1.0,
    m01: 0.0,
    m02: 0.0,
    m10: 0.0,
    m11: 1.0,
    m12: 0.0,
};
const POP: PaintCmd = PaintCmd::PopIsolatedLayer;
/// Bytes per texel of a frame without a copy of its samples, and of that copy.
const FRAME: u64 = 4 * 4 + 4 * 8;
const COPY: u64 = 4 * 4;

fn canvas(output: [u32; 2]) -> Canvas {
    let target = GpuReplayTarget {
        viewport_ts: IDENTITY,
        eff_scale: 1.0,
        target_size: output,
        background: None,
        rounding: FigmaRounding::DEFAULT,
    };
    Canvas::of(&target, 2)
}

/// `PathId(0)` covers this box, in output pixels.
fn scene([x, y, w, h]: [f32; 4], commands: Vec<PaintCmd>) -> DisplayList {
    list(|b| {
        let rect = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h).unwrap());
        b.push_tiny_skia_path(&rect).unwrap();
        for cmd in commands {
            b.push_cmd(cmd).unwrap();
        }
    })
}

fn loads(dl: &DisplayList, canvas: &Canvas) -> FrameLoads {
    FrameLoads::derive(dl, canvas, &RequestMemoryBudget::new(MIB)).unwrap()
}

fn layer(blend_mode: BlendMode, blur: Option<f32>, hint: Option<[f32; 4]>) -> PaintCmd {
    PaintCmd::PushIsolatedLayer {
        opacity: 0.5,
        blend_mode,
        layer_blur_radius: blur,
        bg_blurs: Vec::new(),
        bounds_hint: hint,
    }
}

fn plain_layer() -> PaintCmd {
    layer(BlendMode::Normal, None, Some([0.0, 0.0, 100.0, 50.0]))
}

fn multiplied() -> PaintCmd {
    let mut cmd = fill(PathId(0));
    if let PaintCmd::FillPath { blend_mode, .. } = &mut cmd {
        *blend_mode = BlendMode::Multiply;
    }
    cmd
}

fn shadow(source: EffectSource, blend_mode: BlendMode) -> PaintCmd {
    PaintCmd::DropShadow {
        source,
        color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
        offset: [0.0, 10.0],
        radius: 8.0,
        spread: 3.0,
        show_behind_node: true,
        blend_mode,
    }
}

fn glass(radius: f32) -> PaintCmd {
    let spec = BgBlurSpec {
        path: PathId(0),
        fill_rule: RULE,
        transform: IDENTITY,
        radius,
    };
    PaintCmd::BackgroundBlur { spec, opacity: 1.0 }
}

/// Every texel of the canvas belongs to one core, and every root holds its core with the padding around it.
fn assert_covers(plan: &SlicePlan, size: [u32; 2], limits: SliceLimits) {
    let longest = limits.max_texture_side.min(8192);
    assert!(plan.root.iter().all(|side| *side <= longest), "{plan:?}");
    let area: u64 = plan.slices.iter().map(|slice| texels(slice.core)).sum();
    assert_eq!(area, texels(FrameArea::full(size)), "{plan:?}");
    for (index, slice) in plan.slices.iter().enumerate() {
        let others = &plan.slices[index + 1..];
        assert!(
            others
                .iter()
                .all(|other| overlap(slice.core, other.core).is_empty())
        );
        for axis in 0..2 {
            let (origin, end) = (slice.origin[axis], slice.origin[axis] + plan.root[axis]);
            let [low, high] = [slice.core.min[axis], slice.core.max[axis]];
            assert!(low % 512 == 0 && (high % 512 == 0 || high == size[axis]));
            assert!(origin % 2 == 0 && end <= size[axis], "{plan:?}");
            assert!(origin <= low.saturating_sub(limits.padding), "{plan:?}");
            assert!(end >= (high + limits.padding).min(size[axis]), "{plan:?}");
        }
    }
}

#[test]
fn slices_meet_on_tiles_and_keep_their_padding_within_the_longest_side() {
    let empty = list(|_| ());
    for output in [
        [4096, 4096],
        [8192, 60],
        [60, 8192],
        [1201, 4097],
        [256, 257],
    ] {
        let canvas = canvas(output);
        let loads = loads(&empty, &canvas);
        let whole = SlicePlan::whole(canvas.size).bytes(canvas.size, &loads);
        for padding in [0, 1, 74, 513] {
            for max_texture_side in [2048, 8192, 16_384] {
                for part in [1, 2, 5, 9] {
                    let limits = SliceLimits {
                        max_texture_side,
                        padding,
                        bytes: whole / part,
                    };
                    let Some(plan) = plan_slices(canvas.size, limits, &loads) else {
                        // Small canvases have too few tiles, and wide padding fills every slice.
                        assert!(part > 1 || padding > 74, "{output:?} {limits:?}");
                        continue;
                    };
                    assert!(plan.bytes(canvas.size, &loads) <= limits.bytes);
                    assert_covers(&plan, canvas.size, limits);
                }
            }
        }
    }
}

#[test]
fn rows_are_cut_before_columns() {
    let canvas = canvas([2048, 2048]);
    let loads = loads(&list(|_| ()), &canvas);
    let grid = |max_texture_side, bytes| {
        let limits = SliceLimits {
            max_texture_side,
            padding: 0,
            bytes,
        };
        let plan = plan_slices(canvas.size, limits, &loads)?;
        let columns = plan.slices.iter().filter(|slice| slice.core.min[1] == 0);
        let columns = columns.count();
        Some([columns, plan.slices.len() / columns])
    };
    let whole = bare_frame_bytes(canvas.size);
    assert_eq!(grid(8192, whole), Some([1, 1]));
    assert_eq!(grid(8192, whole - 1), Some([1, 2]));
    assert_eq!(grid(8192, whole / 3), Some([1, 4]));
    // Rows of one tile are still too large.
    assert_eq!(grid(8192, whole / 9), Some([2, 8]));
    assert_eq!(grid(2048, u64::MAX), Some([2, 2]));
    // 65 tiles or more are never tried.
    assert_eq!(grid(8192, whole / 70), None);
}

#[test]
fn layers_that_are_open_together_count_together() {
    let (canvas, area) = (canvas([100, 50]), 200 * 100);
    let peak = |commands| {
        let dl = scene([0.0, 0.0, 100.0, 50.0], commands);
        let loads = loads(&dl, &canvas);
        let peak = loads.peak(FrameArea::full(canvas.size));
        assert!(whole_frame_bound(&dl, canvas.size) >= peak + output_bytes(area));
        peak
    };
    let fill = || fill(PathId(0));
    assert_eq!(peak(vec![fill()]), area * FRAME);
    assert_eq!(peak(vec![multiplied()]), area * (FRAME + COPY));
    let nested = vec![plain_layer(), plain_layer(), fill(), POP, POP];
    assert_eq!(peak(nested), area * 3 * FRAME);
    let one_by_one = vec![plain_layer(), fill(), POP, plain_layer(), fill(), POP];
    assert_eq!(peak(one_by_one), area * 2 * FRAME);
    // The copy belongs to the frame that is read, not to the layer that blends with it.
    let blended = layer(BlendMode::Multiply, None, Some([0.0, 0.0, 50.0, 50.0]));
    let blended = peak(vec![blended, fill(), POP]);
    let half = 2 + 100 + 1;
    assert_eq!(blended, area * (FRAME + COPY) + half * 100 * FRAME);
    let mask = PaintCmd::PushMaskGroup {
        kind: MaskKind::Alpha,
        vector_mask: None,
    };
    let masked = vec![
        mask,
        fill(),
        PaintCmd::BeginMaskContent,
        fill(),
        PaintCmd::PopMaskGroup,
    ];
    assert_eq!(peak(masked), area * 2 * FRAME);
    // The replay rejects these lists, which must not stop the plan.
    for broken in [vec![POP, POP], vec![PaintCmd::PopClip, plain_layer()]] {
        assert!(peak(broken) >= area * FRAME);
    }
}

#[test]
fn a_layer_counts_only_where_the_window_and_the_open_clips_show_it() {
    let canvas = canvas([100, 1000]);
    let commands = vec![
        clip(PathId(0)),
        layer(BlendMode::Normal, None, Some([0.0, 0.0, 100.0, 1000.0])),
        fill(PathId(0)),
        POP,
        PaintCmd::PopClip,
        plain_layer(),
        POP,
    ];
    let loads = loads(&scene([0.0, 600.0, 100.0, 100.0], commands), &canvas);
    let window = |y0, y1| FrameArea {
        min: [0, y0],
        max: [200, y1],
    };
    let frames = |y0, y1| loads.peak(window(y0, y1)) as f64 / (200.0 * 400.0 * FRAME as f64);
    // The clip spans 1200..1400 and gets a texel of slack at both ends.
    assert!(
        (frames(1100, 1500) - 1.505).abs() < 1e-9,
        "{}",
        frames(1100, 1500)
    );
    assert_eq!(frames(1500, 1900), 1.0);
    assert!((frames(0, 400) - 1.2575).abs() < 1e-9, "{}", frames(0, 400));
}

#[test]
fn frames_of_the_wasm_canvas_are_cut_only_when_they_need_more_than_its_budget() {
    let budget = RequestMemoryBudget::new(MIB);
    let slices = |output: [u32; 2], commands| {
        let [width, height] = output.map(|side| side as f32);
        let dl = scene([0.0, 0.0, width, height], commands);
        let canvas = canvas(output);
        let limits = SliceLimits {
            max_texture_side: 8192,
            padding: safe_padding(&dl, &canvas),
            bytes: WASM_VRAM_BUDGET_BYTES,
        };
        let loads = FrameLoads::derive(&dl, &canvas, &budget).unwrap();
        let plan = plan_slices(canvas.size, limits, &loads).unwrap();
        assert_covers(&plan, canvas.size, limits);
        plan.slices.len()
    };
    let fill = || fill(PathId(0));
    assert_eq!(slices([1440, 870], vec![fill()]), 1);
    assert_eq!(slices([1440, 870], vec![fill(), multiplied()]), 2);
    let full = layer(BlendMode::Normal, None, Some([0.0, 0.0, 1200.0, 900.0]));
    assert_eq!(slices([1200, 900], vec![full, fill(), POP]), 2);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn padding_adds_up_raster_effects_and_leaves_out_closed_forms() {
    let canvas = canvas([4000, 4000]);
    let padding = |commands| safe_padding(&scene([0.0, 0.0, 40.0, 40.0], commands), &canvas);
    let path = EffectSource::Path {
        path: PathId(0),
        fill_rule: RULE,
        transform: IDENTITY,
    };
    let rect = |transform| EffectSource::RoundRect {
        path: PathId(0),
        rect: [0.0, 0.0, 40.0, 40.0],
        radius: 4.0,
        fill_rule: RULE,
        transform,
    };
    assert_eq!(padding(vec![fill(PathId(0)), multiplied()]), 0);
    assert_eq!(padding(vec![shadow(rect(IDENTITY), BlendMode::Normal)]), 0);
    // At 2x the radius is the sigma: an offset of 21 texels, a spread of 7, a blur of 24 and 2 for rounding.
    let raster = 21 + 7 + 24 + 2;
    let turned = Transform2D {
        m00: 0.0,
        m01: 1.0,
        m10: 1.0,
        m11: 0.5,
        ..IDENTITY
    };
    for cmd in [
        shadow(path, BlendMode::Normal),
        shadow(rect(IDENTITY), BlendMode::Multiply),
        shadow(rect(turned), BlendMode::Normal),
    ] {
        assert_eq!(padding(vec![cmd.clone()]), raster, "{cmd:?}");
        assert_eq!(padding(vec![cmd.clone(), cmd]), raster);
    }
    // Every glass sees the one before it, and fills holes with a blur of radius 8 first.
    assert_eq!(padding(vec![glass(10.0)]), 30 + 24 + 2);
    assert_eq!(
        padding(vec![glass(10.0), glass(4.0)]),
        30 + 24 + 12 + 24 + 2
    );
    let blurred = || layer(BlendMode::Normal, Some(10.0), None);
    assert_eq!(padding(vec![blurred(), POP, blurred(), POP]), 30 + 2);
    assert_eq!(padding(vec![blurred(), blurred(), POP, POP]), 60 + 2);
    let large = layer(BlendMode::Normal, Some(100.0), None);
    assert_eq!(padding(vec![large, POP]), 256 + 64 + 2);
    // No padding is wider than the canvas.
    assert_eq!(padding(vec![glass(100.0); 40]), 8000);
}

#[test]
fn large_blurs_are_chosen_in_order_by_their_work_in_all_slices() {
    let canvas = canvas([500, 1000]);
    let large = || {
        layer(
            BlendMode::Normal,
            Some(30.0),
            Some([0.0, 0.0, 500.0, 1000.0]),
        )
    };
    let source = EffectSource::Path {
        path: PathId(0),
        fill_rule: RULE,
        transform: IDENTITY,
    };
    let mut inner = shadow(source, BlendMode::Normal);
    if let PaintCmd::DropShadow { radius, .. } = &mut inner {
        *radius = 30.0;
    }
    // A layer over the whole canvas, a shadow around a small box, a blur that is always exact and a second layer.
    let commands = vec![large(), POP, inner, glass(24.0), large(), POP];
    let loads = loads(&scene([200.0, 100.0, 40.0, 40.0], commands), &canvas);
    let halves = SlicePlan::grid(
        &Cut::every(1024, canvas.size[0], 0),
        &Cut::every(1024, canvas.size[1], 0),
    );
    assert_eq!(halves.slices.len(), 2);
    let taps = 2 * 90 + 1;
    let both = 2 * 1000 * 2 * 1024 * taps;
    let whole = 2 * 1000 * 2000 * taps;
    // The box grows by the blur, the offset and the spread, each rounded up, and by one for its own rounding.
    let side = 80 + 2 * (90 + 21 + 7 + 1);
    let cast = 2 * side * side * taps;
    assert!(both > whole);
    for (plan, usable, expected) in [
        (&SlicePlan::whole(canvas.size), whole + cast, &[5][..]),
        (&SlicePlan::whole(canvas.size), 2 * whole + cast, &[]),
        (&halves, whole, &[1, 5]),
        (&halves, both + cast, &[5]),
        (&halves, cast, &[1, 5]),
        (&halves, cast - 1, &[1, 2, 5]),
        (&halves, 2 * both + cast, &[]),
    ] {
        assert_eq!(loads.pyramids(plan, usable), expected, "{usable}");
    }
}
