use tiny_skia::{PathBuilder, Rect};

use super::super::WASM_VRAM_BUDGET_BYTES;
use super::super::replay::GpuReplayTarget;
use super::super::replay::tests::{MIB, clip, fill, list};
use super::canvas::overlap;
use super::*;
use crate::ir::{BlendMode, BlurKernel, BlurLook, ColorRgba, FigmaRounding, MaskKind, Transform2D};
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, BooleanId, DisplayList, EffectSource, PaintCmd, PathFillRule, PathId,
    ResolvedPaint,
};
use crate::raster::effects::lattice_blur_px;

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
const POP_THROUGH: PaintCmd = PaintCmd::PopPassThroughLayer;
/// Bytes per texel of a frame, whose draws may all read its backdrop, and of the canvas behind a background blur.
const FRAME: u64 = 4 * 4 + 4 * 8 + 4 * 4;
const BACKDROP: u64 = 3 * 4 * 4;
/// Coverage of a shape: 4x samples, their depth-stencil, their average and two more masks.
const MASK: u64 = 4 + 4 * 8 + 3;
/// Texels that every reach keeps for regions rounded outwards,.
const EDGE: u32 = 2;

/// Texels that a glass whose radius is `sigma` at scale 1, and so twice that on the canvas, reads around those it shows.
fn glass_reach(sigma: f32) -> u32 {
    lattice_blur_px(BlurKernel::Tent, sigma, 2.0).ceil() as u32 + EDGE
}

fn canvas(output: [u32; 2]) -> Canvas {
    let target = GpuReplayTarget {
        viewport_ts: IDENTITY,
        eff_scale: 1.0,
        target_size: output,
        background: None,
        rounding: FigmaRounding::DEFAULT,
        look: BlurLook::DEFAULT,
    };
    Canvas::of(&target, 2, None)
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

/// The frames of a list on one canvas.
struct Cutter {
    frames: Frames,
    budget: RequestMemoryBudget,
}

impl Cutter {
    fn new(dl: &DisplayList, canvas: &Canvas) -> Self {
        let budget = RequestMemoryBudget::new(MIB);
        let frames = Frames::derive(dl, canvas, &budget).unwrap();
        Self { frames, budget }
    }

    fn slicer(&self) -> Slicer<'_> {
        Slicer {
            frames: &self.frames,
            budget: &self.budget,
        }
    }

    fn needs(&self, core: FrameArea) -> Needs {
        Needs::of(&self.frames, core, &self.budget).unwrap()
    }

    fn first(&self, max_texture_side: u32, bytes: u64) -> Option<SlicePlan> {
        let limits = SliceLimits {
            max_texture_side,
            bytes,
        };
        self.slicer().first(limits).unwrap()
    }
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

fn blurred(radius: f32) -> PaintCmd {
    layer(BlendMode::Normal, Some(radius), None)
}

fn pass_through() -> PaintCmd {
    PaintCmd::PushPassThroughLayer {
        opacity: 0.5,
        roi_scene_bounds: None,
    }
}

fn mask() -> PaintCmd {
    PaintCmd::PushMaskGroup {
        kind: MaskKind::Alpha,
        vector_mask: None,
    }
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
        is_layered: false,
    }
}

const OUTLINE: EffectSource = EffectSource::Path {
    path: PathId(0),
    fill_rule: RULE,
    transform: IDENTITY,
};

fn spec(radius: f32) -> BgBlurSpec {
    BgBlurSpec {
        path: PathId(0),
        fill_rule: RULE,
        transform: IDENTITY,
        radius,
        is_rect: true,
        is_in_round_clip: false,
        clip_shadow: None,
        cut: None,
        ink: None,
    }
}

fn glass(radius: f32) -> PaintCmd {
    PaintCmd::BackgroundBlur {
        spec: spec(radius),
        opacity: 1.0,
    }
}

/// Rows of a canvas that is 200 texels wide.
fn rows(y0: u32, y1: u32) -> FrameArea {
    FrameArea {
        min: [0, y0],
        max: [200, y1],
    }
}

/// Every texel of the canvas belongs to one core, and every root holds what its core needs.
fn assert_covers(cutter: &Cutter, plan: &SlicePlan, max_texture_side: u32) {
    let size = cutter.frames.canvas.max;
    let longest = max_texture_side.min(8192);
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
        let needed = cutter.needs(slice.core).root;
        for axis in 0..2 {
            let (origin, end) = (slice.origin[axis], slice.origin[axis] + plan.root[axis]);
            let [low, high] = [slice.core.min[axis], slice.core.max[axis]];
            assert!(low % 512 == 0 && (high % 512 == 0 || high == size[axis]));
            assert!(origin % 2 == 0 && end <= size[axis], "{plan:?}");
            assert!(needed.min[axis] <= low && high <= needed.max[axis]);
            assert!(origin <= needed.min[axis] && needed.max[axis] <= end);
        }
    }
}

#[test]
fn slices_meet_on_tiles_and_hold_all_they_need_within_the_longest_side() {
    for output in [
        [4096, 4096],
        [8192, 60],
        [60, 8192],
        [1201, 4097],
        [256, 257],
    ] {
        let canvas = canvas(output);
        let [width, height] = output.map(|side| side as f32);
        for commands in [vec![], vec![glass(8.0)], vec![glass(100.0)]] {
            let large = commands.last() == Some(&glass(100.0));
            let dl = scene([0.0, 0.0, width, height], commands);
            let cutter = Cutter::new(&dl, &canvas);
            let whole = cutter.slicer().whole_bytes().unwrap();
            for max_texture_side in [2048, 8192, 16_384] {
                for part in [1, 2, 5, 9] {
                    let Some(plan) = cutter.first(max_texture_side, whole / part) else {
                        // Small canvases have too few tiles, and wide blurs fill every slice.
                        assert!(part > 1 || large, "{output:?} {part}");
                        continue;
                    };
                    assert!(plan.bytes.unwrap() <= whole / part);
                    assert_covers(&cutter, &plan, max_texture_side);
                }
            }
        }
    }
}

#[test]
fn the_test_hook_takes_only_a_number_of_bytes() {
    let parse = |value: &str| ForcedSlices::parse(value.as_ref());
    assert_eq!(parse("1073741824").unwrap(), ForcedSlices::Bytes(1 << 30));
    for value in ["", "0", "-1", "1 GiB", "1e9", "99999999999999999999"] {
        assert!(
            matches!(parse(value), Err(DesignError::InvalidParams(_))),
            "{value:?}"
        );
    }
}

#[test]
fn rows_are_cut_before_columns() {
    let canvas = canvas([2048, 2048]);
    let cutter = Cutter::new(&list(|_| ()), &canvas);
    let grid = |max_texture_side, bytes| {
        let plan = cutter.first(max_texture_side, bytes)?;
        let columns = plan.slices.iter().filter(|slice| slice.core.min[1] == 0);
        let columns = columns.count();
        Some([columns, plan.slices.len() / columns])
    };
    let whole = cutter.slicer().whole_bytes().unwrap();
    assert_eq!(whole, 4096 * 4096 * (FRAME + 1));
    assert!(bare_frame_bytes(canvas.size) < whole);
    assert_eq!(grid(8192, whole), Some([1, 1]));
    assert_eq!(grid(8192, whole - 1), Some([1, 2]));
    assert_eq!(grid(8192, whole / 3), Some([1, 4]));
    // Rows of one tile are still too large.
    assert_eq!(grid(8192, whole / 9), Some([2, 8]));
    assert_eq!(grid(2048, u64::MAX), Some([2, 2]));
    // More than 64 slices are never tried.
    assert_eq!(grid(8192, whole / 70), None);
}

#[test]
fn a_cut_avoids_what_it_would_have_to_draw_twice() {
    let cores = |plan: SlicePlan| -> Vec<[u32; 2]> {
        let cores = plan.slices.iter().map(|slice| slice.core);
        cores.map(|core| [core.min[1], core.max[1]]).collect()
    };
    let canvas = canvas([100, 1024]);
    let cut = |y: f32, h: f32, radius: f32| {
        let dl = scene([0.0, y, 100.0, h], vec![glass(radius)]);
        let cutter = Cutter::new(&dl, &canvas);
        let limits = SliceLimits {
            max_texture_side: 8192,
            bytes: u64::MAX,
        };
        let plan = cutter.slicer().forced([1, 2], limits).unwrap().unwrap();
        assert_covers(&cutter, &plan, 8192);
        (plan.root[1], cores(plan))
    };
    let halves = vec![[0, 1024], [1024, 2048]];
    // The glass ends at the cut in the middle or lies far from it.
    assert_eq!(cut(100.0, 300.0, 20.0), (1024, halves.clone()));
    // Across that cut, a glass that is not large costs less than slices of 512 and 1536 texels.
    let reach = glass_reach(20.0);
    assert_eq!(cut(400.0, 200.0, 20.0), (1024 + reach, halves));
}

#[test]
fn of_two_equal_cuts_the_one_beside_a_glass_wins() {
    // Five tiles, which leave slices of two and three wherever the middle is cut.
    let canvas = canvas([100, 1280]);
    for (y, cut) in [(480.0, 1536), (736.0, 1024)] {
        let dl = scene([0.0, y, 100.0, 64.0], vec![glass(10.0)]);
        let cutter = Cutter::new(&dl, &canvas);
        let limits = SliceLimits {
            max_texture_side: 8192,
            bytes: u64::MAX,
        };
        let plan = cutter.slicer().forced([1, 2], limits).unwrap().unwrap();
        assert_eq!((plan.root[1], plan.slices[1].core.min[1]), (1536, cut));
    }
}

#[test]
fn only_what_effects_read_of_the_canvas_widens_a_root() {
    let canvas = canvas([100, 2000]);
    let root = |commands| {
        let dl = scene([0.0, 200.0, 100.0, 600.0], commands);
        let root = Cutter::new(&dl, &canvas).needs(rows(1024, 2048)).root;
        1024 - root.min[1]
    };
    assert_eq!(root(vec![fill(PathId(0)), multiplied()]), 0);
    // Shadows and isolated layers are computed beside the root, whatever they read of themselves.
    assert_eq!(root(vec![shadow(OUTLINE, BlendMode::Normal)]), 0);
    assert_eq!(root(vec![blurred(10.0), fill(PathId(0)), POP]), 0);
    // Every glass sees the one before it.
    let first = glass_reach(10.0);
    assert_eq!(root(vec![glass(10.0)]), first);
    assert_eq!(
        root(vec![glass(10.0), glass(4.0)]),
        first + glass_reach(4.0)
    );
    assert_eq!(root(vec![glass(60.0)]), glass_reach(60.0));
    // Inside a layer, too, which is drawn from pictures of its own if it is blurred.
    assert_eq!(root(vec![plain_or_full(None), glass(10.0), POP]), first);
    let within = vec![plain_or_full(Some(4.0)), glass(10.0), POP];
    assert_eq!(root(within), first);
    // A blur ends with its box, which begins at row 400 with a texel of slack.
    assert_eq!(root(vec![glass(100.0); 9]), 1024 - 399);
}

/// An isolated layer over everything.
fn plain_or_full(blur: Option<f32>) -> PaintCmd {
    layer(
        BlendMode::Normal,
        blur,
        Some([-500.0, -500.0, 5000.0, 5000.0]),
    )
}

#[test]
fn a_glass_that_lies_apart_from_a_core_costs_it_nothing() {
    let canvas = canvas([100, 2000]);
    let dl = scene([0.0, 700.0, 100.0, 100.0], vec![glass(10.0)]);
    let cutter = Cutter::new(&dl, &canvas);
    for core in [rows(0, 1024), rows(2048, 4000)] {
        assert_eq!(cutter.needs(core).root, core);
    }
    // Where it does not begin in the core, only the part near the core is read.
    let core = rows(1024, 1536);
    let read = glass_reach(10.0);
    assert_eq!(cutter.needs(core).root, rows(1024, 1536 + read));
}

#[test]
fn a_layer_keeps_what_its_window_needs_and_is_skipped_where_another_shows_it() {
    let canvas = canvas([100, 2000]);
    let dl = scene(
        [0.0, 600.0, 100.0, 100.0],
        vec![
            layer(
                BlendMode::Normal,
                Some(10.0),
                Some([0.0, 400.0, 100.0, 800.0]),
            ),
            fill(PathId(0)),
            POP,
            clip(PathId(0)),
            layer(BlendMode::Normal, None, Some([0.0, 0.0, 100.0, 100.0])),
            POP,
            PaintCmd::PopClip,
            fill(PathId(0)),
        ],
    );
    let cutter = Cutter::new(&dl, &canvas);
    let near = cutter.needs(rows(1024, 1200));
    let shown = Need::Layer(rows(1024, 1200));
    assert_eq!(
        near.at(0),
        Some(shown),
        "the blur draws all it reads itself"
    );
    assert_eq!(near.at(2), Some(Need::Below(rows(1024, 1200))));
    let far = cutter.needs(rows(2048, 4000));
    assert_eq!(far.at(0), Some(Need::Skip));
    // A clip hides this one from every window.
    for needs in [near, far] {
        assert_eq!(needs.at(4), Some(Need::Skip));
        assert_eq!([needs.at(1), needs.at(3), needs.at(7)], [None; 3]);
    }
}

#[test]
fn lists_that_do_not_nest_are_never_cropped() {
    let canvas = canvas([100, 2000]);
    for broken in [
        vec![POP, POP],
        vec![PaintCmd::PopClip, plain_layer(), POP],
        vec![plain_layer()],
        vec![plain_layer(), clip(PathId(0)), POP, PaintCmd::PopClip],
    ] {
        let dl = scene([0.0, 0.0, 100.0, 50.0], broken);
        let needs = Cutter::new(&dl, &canvas).needs(rows(1024, 2048));
        assert_eq!(needs.root, rows(1024, 2048));
        assert!((0..dl.commands.len()).all(|command| needs.at(command).is_none()));
    }
}

#[test]
fn layers_that_are_open_together_count_together() {
    let (canvas, area) = (canvas([100, 50]), 200 * 100);
    let peak = |commands| {
        let dl = scene([0.0, 0.0, 100.0, 50.0], commands);
        let whole = Cutter::new(&dl, &canvas).slicer().whole_bytes().unwrap();
        assert!(whole_frame_bound(&dl, canvas.size) >= whole);
        whole - output_bytes(area)
    };
    let fill = || fill(PathId(0));
    assert_eq!(peak(vec![fill()]), area * FRAME);
    assert_eq!(peak(vec![multiplied()]), area * FRAME);
    let nested = vec![plain_layer(), plain_layer(), fill(), POP, POP];
    assert_eq!(peak(nested), area * 3 * FRAME);
    let one_by_one = vec![plain_layer(), fill(), POP, plain_layer(), fill(), POP];
    assert_eq!(peak(one_by_one), area * 2 * FRAME);
    let blended = layer(BlendMode::Multiply, None, Some([0.0, 0.0, 50.0, 50.0]));
    let blended = peak(vec![blended, fill(), POP]);
    let half = 2 + 100 + 1;
    assert_eq!(blended, area * FRAME + half * 100 * FRAME);
    let masked = vec![
        mask(),
        fill(),
        PaintCmd::BeginMaskContent,
        fill(),
        PaintCmd::PopMaskGroup,
    ];
    assert_eq!(peak(masked), area * 2 * FRAME);
    let through = vec![pass_through(), fill(), POP_THROUGH];
    assert_eq!(peak(through), area * 2 * FRAME);
}

#[test]
fn masks_of_shadows_and_booleans_count_where_they_are_drawn() {
    let canvas = canvas([100, 1000]);
    let bytes = |command, core| {
        let dl = list(|b| {
            let rect = Rect::from_xywh(0.0, 300.0, 100.0, 100.0).unwrap();
            let path = b
                .push_tiny_skia_path(&PathBuilder::from_rect(rect))
                .unwrap();
            let leaf = BooleanExpr::Leaf {
                path,
                fill_rule: RULE,
                transform: IDENTITY,
            };
            b.push_boolean(leaf).unwrap();
            b.push_cmd(command).unwrap();
        });
        let needs = Cutter::new(&dl, &canvas).needs(core);
        assert_eq!(needs.root, core);
        needs.bytes(core.size()) - 200 * FRAME * u64::from(core.max[1] - core.min[1])
    };
    let boolean = || PaintCmd::FillBoolean {
        bool_id: BooleanId(0),
        transform: IDENTITY,
        node_size: [100.0; 2],
        paint: ResolvedPaint::Solid(ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    };
    // The shape spans 600..800, with four texels that boxes are rounded by and one for a stroke.
    assert_eq!(bytes(boolean(), rows(0, 2000)), 200 * 210 * MASK);
    assert_eq!(bytes(boolean(), rows(0, 700)), 200 * 105 * MASK);
    assert_eq!(bytes(boolean(), rows(900, 1000)), 0);
    let cast = |blur| {
        let mut cast = shadow(OUTLINE, BlendMode::Multiply);
        if let PaintCmd::DropShadow { radius, .. } = &mut cast {
            *radius = blur;
        }
        cast
    };
    // From the node to the shadow, which is moved by 20 and spread by 6, with seven texels for rounding on both sides.
    assert_eq!(
        bytes(cast(0.0), rows(0, 2000)),
        200 * (200 + 20 + 6 + 2 * 7) * MASK
    );
    assert_eq!(bytes(cast(0.0), rows(1200, 1300)), 0);
    // A blurred one takes no mask of its own.
    assert_eq!(bytes(cast(8.0), rows(0, 2000)), 0);
}

#[test]
fn the_canvas_behind_a_background_blur_counts_too() {
    let canvas = canvas([100, 1000]);
    let dl = |commands| scene([0.0, 300.0, 100.0, 100.0], commands);
    let peak = |commands, core| {
        let needs = Cutter::new(&dl(commands), &canvas).needs(core);
        needs.bytes([200, core.max[1] - core.min[1]])
    };
    let all = rows(0, 2000);
    let (root, blur) = (200 * 2000 * FRAME, 200 * 202 * BACKDROP);
    assert_eq!(peak(vec![glass(10.0)], all), root + blur);
    // Only one of them is open at a time, but both need the layer around them.
    let in_layer = vec![plain_or_full(None), glass(10.0), glass(10.0), POP];
    assert_eq!(peak(in_layer, all), root + 200 * 2000 * FRAME + blur);
    // A window that ends in the glass opens only the part it reads.
    let read = 100 + 1 + glass_reach(10.0);
    let part = 200 * u64::from(read) * BACKDROP;
    assert_eq!(
        peak(vec![glass(10.0)], rows(0, 700)),
        200 * 700 * FRAME + part
    );
    // A layer over blurs is as large as the frame below it, which holds more than the core.
    let over = PaintCmd::PushIsolatedLayer {
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: None,
        bg_blurs: vec![spec(10.0)],
        bounds_hint: None,
    };
    let needs = Cutter::new(&dl(vec![over, fill(PathId(0)), POP]), &canvas).needs(rows(0, 700));
    let window = 700 + glass_reach(10.0);
    assert_eq!(needs.root, rows(0, window));
    let window = 200 * u64::from(window);
    // The blur is drawn over a copy of the frame below, beside the pixels of the layer.
    let glasses = part + part / BACKDROP * FRAME + 200 * 700 * 4;
    assert_eq!(
        needs.bytes(needs.root.max),
        window * FRAME + (window * FRAME).max(glasses)
    );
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
    let cutter = Cutter::new(&scene([0.0, 600.0, 100.0, 100.0], commands), &canvas);
    let layer_rows = |y0, y1| {
        let bytes = cutter.needs(rows(y0, y1)).bytes([200, y1 - y0]);
        (bytes - 200 * FRAME * u64::from(y1 - y0)) / (200 * FRAME)
    };
    // The clip spans 1200..1400 and gets a texel of slack at both ends.
    assert_eq!(layer_rows(1100, 1500), 202);
    assert_eq!(layer_rows(1500, 1900), 0);
    assert_eq!(layer_rows(0, 400), 103);
}

#[test]
fn frames_of_the_wasm_canvas_are_cut_only_when_they_need_more_than_its_budget() {
    let slices = |output: [u32; 2], commands| {
        let [width, height] = output.map(|side| side as f32);
        let dl = scene([0.0, 0.0, width, height], commands);
        let cutter = Cutter::new(&dl, &canvas(output));
        let plan = cutter.first(8192, WASM_VRAM_BUDGET_BYTES).unwrap();
        assert_covers(&cutter, &plan, 8192);
        drop(cutter.frames);
        assert_eq!(cutter.budget.current_bytes(), 0);
        plan.slices.len()
    };
    let fill = || fill(PathId(0));
    assert_eq!(slices([1200, 850], vec![fill()]), 1);
    assert_eq!(slices([1440, 870], vec![fill()]), 2);
    let full = layer(BlendMode::Normal, None, Some([0.0, 0.0, 1200.0, 900.0]));
    assert_eq!(slices([1200, 900], vec![full, fill(), POP]), 3);
    // The masks of a hard shadow need memory beside every slice.
    let mut hard = shadow(OUTLINE, BlendMode::Normal);
    if let PaintCmd::DropShadow { radius, .. } = &mut hard {
        *radius = 0.0;
    }
    assert_eq!(slices([1440, 870], vec![hard, multiplied()]), 3);
}

#[test]
fn glass_charges_one_tile_only_where_touched_and_expands_root_only_in_blurred_layer() {
    use crate::raster::display_list::GlassSpec;
    use crate::raster::exact::glass::GlassParams;

    let canvas = canvas([200, 200]);
    let spec = GlassSpec {
        path: PathId(0),
        fill_rule: RULE,
        transform: IDENTITY,
        params: GlassParams {
            size: [80.0, 80.0],
            corner_radii: [16.0; 4],
            depth: 20.0,
            refraction: 0.8,
            dispersion: 0.5,
            light: 0.0,
            angle_deg: 0.0,
            frost: 4.0,
            bevel: 0.0,
            reflection: 0.0,
        },
        is_rounded_box: true,
    };
    let reach = canvas.glass_reach(&spec);
    assert!(reach > 40, "expected reach > 40 canvas texels, got {reach}");

    // Redrawn glass: slice root stays at core, untouched slices pay 0, touched slices pay one tile.
    let redrawn = scene(
        [60.0, 60.0, 80.0, 80.0],
        vec![PaintCmd::Glass { spec, opacity: 1.0 }],
    );
    let cutter = Cutter::new(&redrawn, &canvas);
    let core = FrameArea {
        min: [0, 0],
        max: [200, 400],
    };
    let touched = cutter.needs(core);
    assert_eq!(touched.root, core);
    let untouched = cutter.needs(FrameArea {
        min: [0, 0],
        max: [100, 400],
    });
    assert!(touched.bytes([200, 400]) > untouched.bytes([200, 400]));
    let plain = scene([60.0, 60.0, 80.0, 80.0], vec![fill(PathId(0))]);
    assert!(whole_frame_bound(&redrawn, canvas.size) > whole_frame_bound(&plain, canvas.size));

    // Blurred-layer glass (canvas fallback): expands root by reach.
    let fallback = scene(
        [60.0, 60.0, 80.0, 80.0],
        vec![blurred(4.0), PaintCmd::Glass { spec, opacity: 1.0 }, POP],
    );
    let cutter = Cutter::new(&fallback, &canvas);
    let needs = cutter.needs(core);
    assert!(
        needs.root.max[0] >= 200 + reach.min(80),
        "fallback root {:?} should extend right by reach {reach}",
        needs.root
    );
}

#[test]
fn glass_planning_is_linear_for_5k_and_10k_off_canvas_glasses() {
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    use super::frames::GLASS_PLAN_SCAN_VISITS;
    use crate::raster::display_list::{DisplayListBuilder, GlassSpec, PathData};
    use crate::raster::exact::glass::GlassParams;

    let canvas = canvas([200, 200]);
    let spec = GlassSpec {
        path: PathId(0),
        fill_rule: RULE,
        transform: Transform2D {
            m02: 10_000.0,
            m12: 10_000.0,
            ..IDENTITY
        },
        params: GlassParams {
            size: [80.0, 80.0],
            corner_radii: [16.0; 4],
            depth: 20.0,
            refraction: 0.8,
            dispersion: 0.5,
            light: 0.0,
            angle_deg: 0.0,
            frost: 4.0,
            bevel: 0.0,
            reflection: 0.0,
        },
        is_rounded_box: true,
    };

    let measure = |n: usize| {
        let budget = RequestMemoryBudget::default();
        let mut builder =
            DisplayListBuilder::new([0.0, 0.0, 200.0, 200.0], None, budget.clone()).unwrap();
        let path = builder
            .push_path(PathData::rect([0.0, 0.0, 80.0, 80.0]))
            .unwrap();
        let glass_spec = GlassSpec { path, ..spec };
        for _ in 0..n {
            builder
                .push_cmd(PaintCmd::Glass {
                    spec: glass_spec,
                    opacity: 1.0,
                })
                .unwrap();
        }
        let dl = builder.finish();
        GLASS_PLAN_SCAN_VISITS.store(0, Ordering::Relaxed);
        let t0 = Instant::now();
        let bound = whole_frame_bound(&dl, canvas.size);
        let frames = Frames::derive(&dl, &canvas, &budget).unwrap();
        let elapsed = t0.elapsed();
        let visits = GLASS_PLAN_SCAN_VISITS.load(Ordering::Relaxed);
        assert!(bound > 0 && frames.steps.len() == n);
        (visits, elapsed)
    };

    let (visits_5k, time_5k) = measure(5_000);
    let (visits_10k, time_10k) = measure(10_000);
    eprintln!(
        "glass planning: 5k -> visits={visits_5k} ({:?}), 10k -> visits={visits_10k} ({:?})",
        time_5k, time_10k
    );
    assert!(
        visits_5k <= 50_000,
        "expected O(N) visits at 5k glasses, got {visits_5k}"
    );
    assert!(
        visits_10k <= 100_000,
        "expected O(N) visits at 10k glasses, got {visits_10k}"
    );
    assert!(
        visits_10k <= visits_5k * 3,
        "visits scaled super-linearly: 5k={visits_5k}, 10k={visits_10k}"
    );
}

#[test]
fn command_boxes_and_layer_bounds_widen_for_far_page_origin() {
    let budget = RequestMemoryBudget::new(MIB);
    let mut dl = scene([0.0, 0.0, 1.0, 4.0], vec![fill(PathId(0))]);
    dl.commands[0] = PaintCmd::FillPath {
        path: PathId(0),
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D {
            m02: 4.5,
            ..Transform2D::identity()
        },
        node_size: [1.0, 4.0],
        paint: ResolvedPaint::Solid(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    };
    dl.page_origin = Some([100_000_000.0, 0.0]);
    let target = GpuReplayTarget {
        viewport_ts: Transform2D {
            m00: 3.0,
            m11: 3.0,
            ..Transform2D::identity()
        },
        eff_scale: 3.0,
        target_size: [40, 16],
        background: None,
        rounding: FigmaRounding::Export,
        look: BlurLook::DEFAULT,
    };
    let canvas = Canvas::of(&target, 2, dl.page_origin);
    let frames = Frames::derive(&dl, &canvas, &budget).unwrap();
    let area = frames.boxes.around(0..1).unwrap();
    // Unrounded right edge is (4.5 + 1.0) * 6 = 33 texels; PageStart shifts it to 54 texels.
    assert!(
        area.max[0] >= 54,
        "CommandBoxes missed PageStart-shifted texel 54: {area:?}"
    );
}

#[test]
fn toucher_keeps_adjacent_bar_outside_sliver_at_page_origin() {
    use crate::raster::layer_bounds::Toucher;

    let mut dl = scene([400.0, 406.0, 10.0, 150.0], vec![fill(PathId(0))]);
    dl.page_origin = Some([5408.0, 5720.0]);
    let viewport = Transform2D {
        m00: 2.0,
        m11: 2.0,
        ..Transform2D::identity()
    };
    let sliver = 1.0 / 1024.0;
    let mut toucher = Toucher::new(
        &dl,
        viewport,
        (2.0, BlurLook::DEFAULT.kernel),
        [3072, 1536],
        [
            410.0 + sliver,
            426.0 + sliver,
            540.0 - sliver,
            526.0 - sliver,
        ],
    );
    assert!(
        !toucher.touches(&dl.commands[0]),
        "Toucher must not pull adjacent exterior bar across SLIVER"
    );
}

#[test]
fn stacked_clipped_texture_layers_charge_all_simultaneously_open_scratch_frames() {
    use crate::raster::display_list::{DisplayListBuilder, PathData, TextureSpec};

    let build = |nested: bool, count: usize, box_rect: [f32; 4]| {
        let budget = RequestMemoryBudget::default();
        let mut b = DisplayListBuilder::new([0.0, 0.0, 512.0, 512.0], None, budget).unwrap();
        let rect = b.push_path(PathData::rect(box_rect)).unwrap();
        let spec = TextureSpec {
            transform: IDENTITY,
            node_size: [box_rect[2] - box_rect[0], box_rect[3] - box_rect[1]],
            noise_size: [8.0, 8.0],
            radius: 4.0,
            clip_to_shape: true,
            seed: 0,
        };
        if nested {
            for _ in 0..count {
                let push = b
                    .push_cmd(layer(BlendMode::Normal, None, Some(box_rect)))
                    .unwrap();
                b.mark_texture_layer(push, spec).unwrap();
            }
            b.push_cmd(fill(rect)).unwrap();
            for _ in 0..count {
                b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
            }
        } else {
            for _ in 0..count {
                let push = b
                    .push_cmd(layer(BlendMode::Normal, None, Some(box_rect)))
                    .unwrap();
                b.mark_texture_layer(push, spec).unwrap();
                b.push_cmd(fill(rect)).unwrap();
                b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
            }
        }
        b.finish()
    };

    // 512x512 output -> 1024x1024 2x supersampled canvas (1 Mi texels).
    let canvas = canvas([512, 512]);
    let stacked = build(true, 12, [16.0, 16.0, 496.0, 496.0]);
    let sequential = build(false, 12, [16.0, 16.0, 496.0, 496.0]);
    let bound_stacked = whole_frame_bound(&stacked, canvas.size);
    let bound_seq = whole_frame_bound(&sequential, canvas.size);
    let whole_planned = Cutter::new(&stacked, &canvas)
        .slicer()
        .whole_bytes()
        .unwrap();

    // 12 stacked clipped texture layers keep 1 root + 12 layers + 12 src frames open at once (>= 25 * 48 B/texel).
    let actual_vram_floor = 25 * 48 * 1024 * 1024_u64;
    assert!(
        bound_stacked >= actual_vram_floor,
        "whole_frame_bound ({bound_stacked}) must cover 12 simultaneously-open texture frames (>= {actual_vram_floor})"
    );
    assert!(
        bound_stacked >= whole_planned,
        "whole_frame_bound ({bound_stacked}) must bound Slicer::whole_bytes ({whole_planned}) for 12 stacked textures"
    );
    assert!(
        bound_seq < actual_vram_floor / 2,
        "12 sequential texture layers should only count 1 open scratch frame at a time, got {bound_seq}"
    );
}
