use std::sync::Arc;

use super::GpuWorkTracker;
use super::device::{GpuContext, PoolTextureFormat, TextureKey, TexturePool};
use super::flatten::{FlattenedPath, FrameFlattenTracker, WindingRoute, flatten_path};
use super::images::GpuImageCache;
use super::pack::{ByteWriter, PAINT_KIND_SOLID, PaintUniform, PosVertex, Stop};
use super::pipelines::GpuPipelines;
use super::readback::{
    ensure_healthy, gpu_or_skip, readback_texture_rgba_blocking, wait_for_submission,
};
use super::replay_state::*;
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    CapabilityDiagnostic, ImageFilters, StrokeAlign, StrokeCap, StrokeJoin, Transform2D,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{PathData, PathFillRule, PathVerb, StrokeSpec};
use crate::raster::transform2d_to_skia;
use crate::traits::AssetLookup;

pub(super) const MIB: usize = 1024 * 1024;
pub(super) const SIZE: [u32; 2] = [37, 6];
const SAMPLES: u64 = 4 * 37 * 6;
pub(super) const BLACK: wgpu::Color = wgpu::Color::TRANSPARENT;

struct NoAssets;

impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

pub(super) struct Rig {
    pub(super) ctx: GpuContext,
    pipes: GpuPipelines,
    pub(super) pool: TexturePool,
    images: GpuImageCache,
    pub(super) budget: RequestMemoryBudget,
    diagnostics: Vec<CapabilityDiagnostic>,
}

impl Rig {
    pub(super) fn new(test: &str, host_bytes: usize) -> Option<Self> {
        let ctx = gpu_or_skip(test)?;
        Some(Self {
            pipes: GpuPipelines::new(&ctx.device),
            pool: TexturePool::new(&ctx),
            images: GpuImageCache::new(&ctx),
            budget: RequestMemoryBudget::new(host_bytes),
            diagnostics: Vec::new(),
            ctx,
        })
    }

    pub(super) fn session(&mut self) -> GpuReplaySession<'_> {
        GpuReplaySession::new(GpuReplayInputs {
            ctx: &self.ctx,
            pipes: &self.pipes,
            vram: self.ctx.vram_budget(),
            pool: &mut self.pool,
            images: &mut self.images,
            assets: &NoAssets,
            budget: &self.budget,
            diagnostics: &mut self.diagnostics,
            viewport_ts: ts([2.0, 0.0, 3.0, 0.0, 2.0, 4.0]),
            eff_scale: 2.0,
            target_size: SIZE,
        })
        .unwrap()
    }

    pub(super) fn charged(&self) -> (usize, u64) {
        (
            self.budget.current_bytes(),
            self.ctx.vram_budget().current_bytes(),
        )
    }
}

fn ts([m00, m01, m02, m10, m11, m12]: [f32; 6]) -> Transform2D {
    Transform2D {
        m00,
        m01,
        m02,
        m10,
        m11,
        m12,
    }
}

fn polygon(points: &[[f32; 2]]) -> PathData {
    let mut verbs = vec![PathVerb::LineTo; points.len()];
    verbs[0] = PathVerb::MoveTo;
    verbs.push(PathVerb::Close);
    PathData {
        verbs,
        points: points.to_vec(),
        bounds: [0.0, 0.0, 20.0, 20.0],
    }
}

fn flat(path: &PathData, size: [u32; 2]) -> Arc<FlattenedPath> {
    let budget = RequestMemoryBudget::new(MIB);
    let mut frame = FrameFlattenTracker::default();
    let identity = Transform2D::identity();
    let rule = PathFillRule::NonZero;
    Arc::new(flatten_path(path, rule, &identity, size, &budget, &mut frame).unwrap())
}

fn triangle() -> PathData {
    polygon(&[[1.0, 1.0], [9.0, 1.0], [1.0, 5.0]])
}

pub(super) fn paint(opacity: f32) -> PaintUniform {
    PaintUniform {
        color: [1.0; 4],
        inv_ts: Transform2D::identity(),
        paint_ts: Transform2D::identity(),
        node_size: [1.0; 2],
        opacity,
        paint_kind: PAINT_KIND_SOLID,
        stop_start: 0,
        stop_count: 0,
        flags: 0,
        image_size: [1.0; 2],
        viewport_size: [1.0; 2],
        filters: ImageFilters::default(),
    }
}

fn work(session: &GpuReplaySession<'_>) -> (u64, u64) {
    (session.work.draw_calls(), session.work.texel_ops())
}

/// Open clips, marked clips, and where the marks hold.
fn clip_state(session: &GpuReplaySession<'_>) -> (usize, usize, Option<FrameArea>) {
    let frame = session.current_frame().unwrap();
    (frame.clip_stack.len(), frame.marks.clips, frame.marks.area)
}

fn area([x0, y0, x1, y1]: [u32; 4]) -> FrameArea {
    FrameArea {
        min: [x0, y0],
        max: [x1, y1],
    }
}

fn whole_frame(session: &GpuReplaySession<'_>) -> Option<FrameArea> {
    session.visible_area([i64::MIN; 2], [i64::MAX; 2]).unwrap()
}

fn assert_internal<T>(result: DesignResult<T>) {
    assert!(matches!(result, Err(DesignError::Internal(_))));
}

#[test]
fn rebuilding_512_clips_at_2560x1600_is_rejected_before_any_charge() {
    let size = [2560, 1600];
    let empty = flat(&PathData::empty(), size);
    let full = [FrameArea::full(size)];
    let clips = std::iter::repeat_n((&*empty, &full[..]), 512);
    let cost = clip_sync_cost(&full, clips, size);
    assert_eq!(cost, GpuCost::new(513, 8_404_992_000));
    let mut tracker = GpuWorkTracker::default();
    match tracker.charge(cost.draws, cost.texels) {
        Err(DesignError::LimitExceeded { limit, actual, .. }) => {
            assert_eq!((limit, actual), ("MAX_GPU_TEXEL_OPS", 8_404_992_000));
        }
        other => panic!("expected LimitExceeded, got {other:?}"),
    }
    assert_eq!(tracker, GpuWorkTracker::default());
}

#[test]
fn clip_sync_adds_each_fan_and_the_optional_clear() {
    let shape = flat(&triangle(), SIZE);
    let ops = shape.estimated_msaa_sample_ops;
    assert!(ops > 0);
    let cost = |rebuild, area: FrameArea| {
        let boxes = [area];
        let clears = if rebuild { &boxes[..] } else { &[] };
        clip_sync_cost(clears, [(&*shape, &boxes[..]); 2], SIZE)
    };
    let full = FrameArea::full(SIZE);
    assert_eq!(cost(false, full), GpuCost::new(4, 2 * SAMPLES + 2 * ops));
    assert_eq!(cost(true, full), GpuCost::new(5, 3 * SAMPLES + 2 * ops));
    // Two pixels are 8 samples, and the scissor lets one triangle and one cover write each once.
    let pair = area([1, 1, 3, 2]);
    assert_eq!(cost(true, pair), GpuCost::new(5, 3 * 8 + 2 * 2 * 8));
    // Beside the fan only the marks themselves are left.
    let beside = area([20, 1, 22, 2]);
    assert_eq!(cost(false, beside), GpuCost::new(4, 2 * 8));
}

#[test]
fn only_the_inside_of_one_convex_contour_certainly_fills_an_area() {
    let square = |min: f32, max: f32| [[min, min], [max, min], [max, max], [min, max]];
    let fills = |path: &PathData, bounds| fills_area(&flat(path, [20, 20]), area(bounds));
    let mut backwards = square(2.0, 10.0);
    backwards.reverse();
    for contour in [square(2.0, 10.0), backwards] {
        let path = polygon(&contour);
        assert!(fills(&path, [2, 2, 10, 10]) && fills(&path, [3, 9, 4, 10]));
        assert!(!fills(&path, [1, 2, 10, 10]) && !fills(&path, [2, 2, 10, 11]));
    }
    assert!(!fills(&polygon(&square(2.25, 10.0)), [2, 3, 5, 5]));
    assert!(fills(&triangle(), [1, 1, 5, 3]) && !fills(&triangle(), [1, 1, 5, 4]));

    // The outline passes through its first point again, so the fan holds only two of its triangles.
    let bow = [
        [4.0, 4.0],
        [8.0, 4.0],
        [8.0, 8.0],
        [4.0, 4.0],
        [4.0, 8.0],
        [0.0, 8.0],
    ];
    assert!(!fills(&polygon(&bow), [4, 5, 5, 6]));
    let concave = [
        [0.0, 0.0],
        [9.0, 0.0],
        [9.0, 3.0],
        [3.0, 3.0],
        [3.0, 9.0],
        [0.0, 9.0],
    ];
    assert!(!fills(&polygon(&concave), [0, 0, 9, 9]) && !fills(&polygon(&concave), [4, 4, 8, 8]));
    // Two equal contours cancel under the even-odd rule.
    let mut twice = polygon(&square(2.0, 10.0));
    twice.verbs = twice.verbs.repeat(2);
    twice.points = twice.points.repeat(2);
    assert!(!fills(&twice, [3, 3, 5, 5]) && !fills(&PathData::empty(), [3, 3, 5, 5]));
}

#[test]
fn high_winding_overhead_matches_each_route_and_saturates() {
    let overhead = |route, triangles| high_winding_overhead(route, triangles, SIZE);
    let chunked = WindingRoute::HighWindingRg16FloatChunked;
    assert_eq!(overhead(WindingRoute::Stencil8, 5000), GpuCost::default());
    assert_eq!(
        overhead(WindingRoute::HighWindingR16Float, 2048),
        GpuCost::new(0, SAMPLES)
    );
    assert_eq!(overhead(chunked, 2049), GpuCost::new(5, 10 * SAMPLES));
    assert_eq!(overhead(chunked, 3072), GpuCost::new(5, 10 * SAMPLES));
    assert_eq!(overhead(chunked, 3073), GpuCost::new(7, 13 * SAMPLES));

    let huge = high_winding_overhead(chunked, usize::MAX, [u32::MAX; 2]);
    assert_eq!(huge.texels, u64::MAX);
    let mut unbounded = GpuWorkTracker::with_caps(u64::MAX, u64::MAX - 1);
    assert!(unbounded.charge(huge.draws, huge.texels).is_err());
}

#[test]
fn canvas_transform_is_bit_identical_to_the_cpu_formula() {
    let viewport = ts([1.7, 0.0, 3.3, 0.0, 1.7, -4.1]);
    let scene = ts([0.9, -0.3, 10.7, 0.4, 1.1, 20.9]);
    let cpu = transform2d_to_skia(viewport).pre_concat(transform2d_to_skia(scene));
    let bits = |t: tiny_skia::Transform| [t.sx, t.ky, t.kx, t.sy, t.tx, t.ty].map(f32::to_bits);
    for (origin, expected) in [
        ([0, 0], cpu),
        ([5, 0], cpu.post_translate(-5.0, -0.0)),
        ([7, -3], cpu.post_translate(-7.0, 3.0)),
    ] {
        let actual = canvas_transform(viewport, scene, origin);
        assert_eq!(bits(transform2d_to_skia(actual)), bits(expected));
    }
}

#[test]
fn stroke_scale_uses_the_larger_axis_and_never_shrinks() {
    let scale = |m00, m11| stroke_res_scale(ts([m00, 0.0, 9.0, 0.0, m11, 9.0]));
    assert_eq!([scale(2.0, 3.0), scale(0.5, 0.25)], [3.0, 1.0]);
}

#[test]
fn gpu_frame_clear_resolves_to_exact_bytes() {
    let Some(mut rig) = Rig::new("gpu_frame_clear_resolves", MIB) else {
        return;
    };
    let mut session = rig.session();
    let bytes = [64_u8, 32, 16, 128];
    let [r, g, b, a] = bytes.map(|byte| f64::from(byte) / 255.0);
    session
        .push_target_frame(SIZE, [5, -6], wgpu::Color { r, g, b, a })
        .unwrap();
    assert_eq!(work(&session), (1, SAMPLES));
    let canvas = session.canvas_ts(ts([1.0, 0.0, 10.0, 0.0, 1.0, 20.0]));
    assert_eq!(canvas.unwrap(), ts([2.0, 0.0, 18.0, 0.0, 2.0, 50.0]));
    let all = FrameArea::full(SIZE);
    session.frame_pass(all).unwrap();
    session.resolve_current_frame().unwrap();
    assert_eq!(work(&session), (2, 2 * SAMPLES));
    let frame = session.pop_target_frame().unwrap();
    session.finish().unwrap();

    let (pixels, _res) = readback_texture_rgba_blocking(
        &rig.ctx,
        rig.ctx.vram_budget(),
        &rig.budget,
        frame.resolved().unwrap().0.texture(),
        SIZE[0],
        SIZE[1],
        false,
    )
    .unwrap();
    assert_eq!(pixels, bytes.repeat(37 * 6));
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn a_frame_gets_its_resolved_texture_with_the_first_resolve() {
    const PIXELS: u64 = 37 * 6;
    let Some(mut rig) = Rig::new("a_frame_gets_its_resolved_texture", MIB) else {
        return;
    };
    let mut session = rig.session();
    let before = session.vram.current_bytes();
    let charged = |session: &GpuReplaySession<'_>| session.vram.current_bytes() - before;
    let white = wgpu::Color::WHITE;
    session.push_target_frame(SIZE, [0, 0], white).unwrap();
    assert!(session.current_frame().unwrap().resolved().is_err());
    assert_eq!(charged(&session), PIXELS * (4 * 4 + 4 * 8));
    session.resolve_current_frame().unwrap();
    session.resolve_current_frame().unwrap();
    let textures = PIXELS * (4 * 4 + 4 * 8);
    let uploads = charged(&session) - textures - PIXELS * 4;
    assert_eq!(uploads % UPLOAD_CHUNK_BYTES, 0);
    let first = session.pop_target_frame().unwrap().into_resolved().unwrap();
    let stale = first.texture().clone();
    drop(first);

    // The second frame gets the texture of the first back and must not keep its pixels.
    session.push_target_frame(SIZE, [0, 0], white).unwrap();
    let (min, max) = ([2, 1], [9, 4]);
    session.resolve_frame_area(FrameArea { min, max }).unwrap();
    let second = session.pop_target_frame().unwrap().into_resolved().unwrap();
    assert_eq!(*second.texture(), stale);
    session.finish().unwrap();
    let (ctx, budget, [width, height]) = (&rig.ctx, &rig.budget, SIZE);
    let (vram, texture) = (ctx.vram_budget(), second.texture());
    let read = readback_texture_rgba_blocking(ctx, vram, budget, texture, width, height, false);
    let pixels = read.unwrap().0;
    for (index, pixel) in (0..).zip(pixels.as_chunks::<4>().0) {
        let at: [u32; 2] = [index % width, index / width];
        let inside = (0..2).all(|axis| (min[axis]..max[axis]).contains(&at[axis]));
        assert_eq!(*pixel, if inside { [255; 4] } else { [0; 4] }, "{at:?}");
    }
    ensure_healthy(ctx).unwrap();
}

#[test]
fn gpu_clip_boxes_nest_as_a_scissor_and_widen_again() {
    let Some(mut rig) = Rig::new("gpu_clip_boxes_nest_as_a_scissor", MIB) else {
        return;
    };
    let mut session = rig.session();
    session.push_target_frame(SIZE, [0, 0], BLACK).unwrap();
    assert_eq!(whole_frame(&session), Some(FrameArea::full(SIZE)));
    let rect = |[x0, y0, x1, y1]: [f32; 4]| {
        flat(&polygon(&[[x0, y0], [x1, y0], [x1, y1], [x0, y1]]), SIZE)
    };
    // Fractional edges keep the pixels they share, and a box may reach outside the frame.
    let before = work(&session);
    session
        .push_clip(rect([2.5, -3.0, 30.0, 4.25]), false)
        .unwrap();
    assert_eq!(whole_frame(&session), Some(area([2, 0, 30, 5])));
    session.push_clip(rect([5.0, 1.0, 9.0, 3.0]), true).unwrap();
    assert_eq!(whole_frame(&session), Some(area([2, 0, 30, 5])), "inverted");
    session
        .push_clip(rect([20.0, 2.0, 40.0, 9.0]), false)
        .unwrap();
    assert_eq!(whole_frame(&session), Some(area([20, 2, 30, 5])));
    assert_eq!(session.visible_area([0, 0], [20, 6]).unwrap(), None);
    session
        .push_clip(flat(&PathData::empty(), SIZE), false)
        .unwrap();
    assert_eq!(whole_frame(&session), None);
    for expected in [[20, 2, 30, 5], [2, 0, 30, 5], [2, 0, 30, 5], [0, 0, 37, 6]] {
        session.pop_clip().unwrap();
        assert_eq!(whole_frame(&session), Some(area(expected)));
    }
    assert_eq!(work(&session), before, "boxes must not draw");
    session.flush_and_wait().unwrap();
}

#[test]
fn gpu_clip_marks_are_lazy_charged_once_and_rebuilt_after_a_marked_pop() {
    let Some(mut rig) = Rig::new("gpu_clip_marks_are_lazy", MIB) else {
        return;
    };
    let mut session = rig.session();
    assert_internal(session.push_clip(flat(&triangle(), SIZE), false));
    session.push_target_frame(SIZE, [0, 0], BLACK).unwrap();
    let shape = flat(&triangle(), SIZE);
    let ops = shape.estimated_msaa_sample_ops;
    let full = Some(FrameArea::full(SIZE));
    let mut expected = work(&session);
    session.push_clip(Arc::clone(&shape), false).unwrap();
    let empty = flat(&PathData::empty(), SIZE);
    session.push_clip(empty, true).unwrap();
    assert_eq!(clip_state(&session), (2, 0, full));

    // The triangle fills its corner and the empty inverted clip rejects nothing.
    let corner = area([1, 1, 3, 2]);
    assert!(!session.sync_clips(corner).unwrap());
    assert_eq!(
        (work(&session), clip_state(&session)),
        (expected, (2, 0, full))
    );

    let shown = area([1, 1, 9, 5]);
    let samples = 4 * 8 * 4;
    assert_eq!(whole_frame(&session), Some(shown));
    assert!(session.sync_clips(shown).unwrap());
    let fan = ops.min(2 * samples);
    expected = (expected.0 + 2, expected.1 + samples + fan);
    let marked = (expected, (2, 2, Some(shown)));
    assert_eq!((work(&session), clip_state(&session)), marked);
    // Cut areas inside the marked one reuse the marks, and uncut ones need no depth test.
    assert!(session.sync_clips(area([5, 2, 9, 5])).unwrap());
    assert!(!session.sync_clips(corner).unwrap());
    assert_eq!((work(&session), clip_state(&session)), marked);

    // A further clip is added to the marks, which then hold only where it was marked.
    session.push_clip(Arc::clone(&shape), false).unwrap();
    let part = area([5, 2, 9, 5]);
    assert!(session.sync_clips(part).unwrap());
    expected = (expected.0 + 2, expected.1 + 48 + ops.min(2 * 48));
    assert_eq!(
        (work(&session), clip_state(&session)),
        (expected, (3, 3, Some(part)))
    );
    session.push_clip(Arc::clone(&shape), false).unwrap();
    session.pop_clip().unwrap();
    assert_eq!(clip_state(&session), (3, 3, Some(part)), "never marked");
    session.pop_clip().unwrap();
    session.pop_clip().unwrap();
    assert_eq!(clip_state(&session), (1, 0, None));

    session.work = GpuWorkTracker::with_caps(100, expected.1);
    session.work.charge(expected.0, expected.1).unwrap();
    assert!(session.sync_clips(shown).is_err());
    assert_eq!(
        (work(&session), clip_state(&session)),
        (expected, (1, 0, None))
    );
    session.work = GpuWorkTracker::default();
    assert!(session.sync_clips(shown).unwrap());
    assert_eq!(work(&session), (3, 2 * samples + fan), "cleared first");
    assert_eq!(clip_state(&session), (1, 1, Some(shown)));

    session.push_target_frame(SIZE, [0, 0], BLACK).unwrap();
    assert_eq!(
        clip_state(&session),
        (0, 0, full),
        "frames start without clips"
    );
    assert_internal(session.pop_clip());
    session.pop_target_frame().unwrap();
    assert_eq!(clip_state(&session), (1, 1, Some(shown)));
    assert_internal(session.pop_target_frame());
    session.pop_clip().unwrap();
    let before = work(&session);
    assert!(!session.sync_clips(FrameArea::full(SIZE)).unwrap());
    assert_eq!(
        (work(&session), clip_state(&session)),
        (before, (0, 0, None))
    );
    session.flush_and_wait().unwrap();
    assert_internal(session.finish());
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn gpu_backdrop_winding_and_draw_charges() {
    let Some(mut rig) = Rig::new("gpu_backdrop_winding_and_draw_charges", MIB) else {
        return;
    };
    let mut session = rig.session();
    let part = area([2, 1, 7, 4]);
    assert_internal(session.copy_backdrop_msaa(part));
    session.push_target_frame(SIZE, [0, 0], BLACK).unwrap();
    let backdrop = session.copy_backdrop_msaa(part).unwrap();
    // One draw that loads each sample of the 5x3 pixels, whatever the size of the frame.
    let copied = SAMPLES + 4 * 5 * 3;
    assert_eq!(work(&session), (2, copied));
    assert_eq!(backdrop.key().sample_count, 4);
    let single = session.acquire_high_winding_r16f().unwrap();
    assert_eq!(single.key().format, PoolTextureFormat::R16Float);
    let pair = session.acquire_high_winding_rg16f_pair().unwrap();
    assert_ne!(pair[0].texture(), pair[1].texture());

    let identity = Transform2D::identity();
    let mut flatten = |path: &PathData| session.flatten(path, PathFillRule::NonZero, &identity);
    let (shape, empty) = (
        flatten(&triangle()).unwrap(),
        flatten(&PathData::empty()).unwrap(),
    );
    session.charge_flattened_draw(&empty, 9).unwrap();
    assert_eq!(work(&session), (2, copied));
    session.charge_flattened_draw(&shape, 2).unwrap();
    let texels = copied + shape.estimated_msaa_sample_ops;
    assert_eq!(work(&session), (5, texels));
    session.charge_post_pass(10, 3, 7).unwrap();
    assert_eq!(work(&session), (6, texels + 210));
    let oversized = session.charge_post_pass(u32::MAX, u32::MAX, u32::MAX);
    assert!(matches!(oversized, Err(DesignError::LimitExceeded { .. })));
    session.flush_and_wait().unwrap();
}

#[test]
fn gpu_uploads_are_aligned_share_chunks_and_report_non_finite_values() {
    let Some(mut rig) = Rig::new("gpu_uploads_are_aligned", MIB) else {
        return;
    };
    let limits = rig.ctx.limits.clone();
    let mut session = rig.session();
    let vertices = [PosVertex { pos: [1.0, 2.0] }; 3];
    let first = session.upload_vertices(&vertices).unwrap();
    let second = session.upload_vertices(&vertices).unwrap();
    assert!(Arc::ptr_eq(&first.buffer, &second.buffer));
    assert_eq!((first.size, second.offset), (24, 24));
    assert_eq!(second.first_element(PosVertex::SIZE).unwrap(), 3);
    assert_eq!(second.buffer_slice().size(), 24);

    let mut writer = ByteWriter::new(session.budget).unwrap();
    writer.write_vec4_f32([1.0; 4]).unwrap();
    let small = session.upload_buffer_budgeted(writer, UploadKind::Uniform);
    assert_eq!(small.unwrap().offset, 0);
    let uniform = session.upload_paint_uniform(&paint(1.0)).unwrap();
    assert!(session.diagnostics.is_empty());
    assert_eq!(
        (uniform.dynamic_offset().unwrap(), uniform.size),
        (256, 256)
    );

    let stop = Stop {
        color: [1.0; 4],
        pos: 0.5,
    };
    session.upload_stops(&[stop]).unwrap();
    let stops = session.upload_stops(&[stop; 3]).unwrap();
    let alignment = u64::from(limits.min_storage_buffer_offset_alignment);
    assert!(stops.offset > 0 && stops.offset.is_multiple_of(alignment));
    let index = stops.first_element(Stop::SIZE).unwrap();
    assert_eq!(u64::from(index) * Stop::SIZE as u64, stops.offset);

    let large = vec![PosVertex { pos: [0.0; 2] }; 40_000];
    let large = session.upload_vertices(&large).unwrap();
    assert!(!Arc::ptr_eq(&large.buffer, &first.buffer));
    let third = session.upload_vertices(&vertices).unwrap();
    assert!(Arc::ptr_eq(&third.buffer, &first.buffer));

    assert!(session.upload_vertices(&[]).is_err());
    let oversized = usize::try_from(limits.max_uniform_buffer_binding_size).unwrap() + 4;
    let mut writer = ByteWriter::new(session.budget).unwrap();
    writer.write_u32(1).unwrap();
    writer.pad_to(oversized).unwrap();
    assert!(matches!(
        session.upload_buffer_budgeted(writer, UploadKind::Uniform),
        Err(DesignError::LimitExceeded { .. })
    ));
    for _ in 0..2 {
        session.upload_paint_uniform(&paint(f32::NAN)).unwrap();
    }
    let codes: Vec<_> = session.diagnostics.iter().map(|d| &d.code).collect();
    assert_eq!(codes, ["GpuNonFiniteUniform"]);
    session.finish().unwrap();
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn gpu_charges_last_until_retirement_and_follow_held_slices() {
    let Some(mut rig) = Rig::new("gpu_charges_last_until_retirement", MIB) else {
        return;
    };
    let (budget, vram) = (rig.budget.clone(), rig.ctx.vram_budget().clone());
    let charged = || (budget.current_bytes(), vram.current_bytes());
    let mut session = rig.session();
    let held = session.upload_paint_uniform(&paint(1.0)).unwrap();
    assert_eq!(charged(), (256, UPLOAD_CHUNK_BYTES));
    session.flush_and_wait().unwrap();
    assert_eq!(charged(), (0, UPLOAD_CHUNK_BYTES));
    drop(held);
    assert_eq!(charged().1, UPLOAD_CHUNK_BYTES, "may be recorded again");
    session.flush_and_wait().unwrap();
    assert_eq!(charged(), (0, 0));

    let image = session
        .images
        .svg_icon(
            session.ctx,
            session.budget,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"/>"#,
            [8.0, 8.0],
            (8, 8),
            session.diagnostics,
        )
        .unwrap();
    session.retain_image(Arc::clone(&image));
    session.retain_image(image);
    *session.images = GpuImageCache::new(session.ctx);
    assert!(charged().1 >= 256);
    session.flush_and_wait().unwrap();
    assert_eq!(charged(), (0, 0));

    session.upload_paint_uniform(&paint(1.0)).unwrap();
    session.push_target_frame(SIZE, [0, 0], BLACK).unwrap();
    drop(session);
    wait_for_submission(&rig.ctx, None).unwrap();
    rig.pool.trim();
    assert_eq!(rig.charged(), (0, 0), "an aborted session releases all");
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn gpu_host_pressure_flushes_and_impossible_uploads_keep_the_first_error() {
    let Some(mut rig) = Rig::new("gpu_host_pressure_flushes", 4096) else {
        return;
    };
    let mut session = rig.session();
    for _ in 0..200 {
        session.upload_paint_uniform(&paint(1.0)).unwrap();
    }
    let vertices = vec![PosVertex { pos: [0.0; 2] }; 1024];
    session.upload_paint_uniform(&paint(1.0)).unwrap();
    match session.upload_vertices(&vertices) {
        Err(DesignError::LimitExceeded { limit, actual, max }) => {
            assert_eq!((limit, max), ("MAX_PEAK_REQUEST_BYTES", 4096));
            assert!(actual > 8192, "the retry with released memory needs less");
        }
        other => panic!("expected LimitExceeded, got {other:?}"),
    }
    session.finish().unwrap();
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn gpu_vram_pressure_reclaims_idle_textures_then_cached_images() {
    let Some(mut rig) = Rig::new("gpu_vram_pressure_reclaims", MIB) else {
        return;
    };
    let (budget, vram) = (rig.budget.clone(), rig.ctx.vram_budget().clone());
    let key = |width| TextureKey {
        width,
        height: 8,
        format: PoolTextureFormat::Rgba8Unorm,
        sample_count: 1,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
    };
    let mut session = rig.session();
    session.push_target_frame(SIZE, [0, 0], BLACK).unwrap();
    drop(session.pop_target_frame().unwrap());
    session.upload_paint_uniform(&paint(1.0)).unwrap();
    let idle = vram.current_bytes();
    let rest = vram.try_reserve(vram.limit_bytes() - idle).unwrap();
    let held = session.acquire_texture(key(8)).unwrap();
    assert_eq!(session.pool.idle_count(), 2, "retired uploads made room");
    assert_eq!(budget.current_bytes(), 0, "submitted before evicting");
    drop(rest);

    let icon = r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"/>"#;
    let image = session.images.svg_icon(
        session.ctx,
        session.budget,
        icon,
        [8.0, 8.0],
        (8, 8),
        session.diagnostics,
    );
    session.retain_image(image.unwrap());
    session.flush_and_wait().unwrap();
    session.pool.trim();
    let rest = vram
        .try_reserve(vram.limit_bytes() - vram.current_bytes())
        .unwrap();
    let other = session.acquire_texture(key(4)).unwrap();
    assert!(session.images.is_empty(), "the cache was the last resort");
    assert!(matches!(
        session.acquire_texture(key(1024)),
        Err(DesignError::LimitExceeded {
            limit: "MAX_GPU_VRAM_BYTES",
            ..
        })
    ));
    drop((held, other, rest));
    session.finish().unwrap();
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn gpu_session_caches_strokes_by_command_and_scale() {
    let Some(mut rig) = Rig::new("gpu_session_caches_strokes", MIB) else {
        return;
    };
    let mut spec = StrokeSpec {
        weight: 1.0,
        align: StrokeAlign::Inside,
        cap: StrokeCap::None,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        dash_pattern: Vec::new(),
        dash_offset: 0.0,
        dashed_rrect: None,
        open_shape: false,
        svg_hairline_compat: false,
    };
    let base = triangle();
    let budget = rig.budget.clone();
    let mut session = rig.session();
    let mut expand = |idx, spec: &StrokeSpec, scale| {
        session
            .expanded_stroke(idx, &base, [20.0; 2], spec, scale)
            .unwrap()
    };
    let first = expand(0, &spec, 1.0).unwrap();
    assert_eq!(first.align_clip_inverted, Some(false));
    assert!(!first.stroke_path.is_empty() && budget.current_bytes() > 0);
    assert!(Arc::ptr_eq(&first, &expand(0, &spec, 1.0).unwrap()));
    assert!(!Arc::ptr_eq(&first, &expand(0, &spec, 2.0).unwrap()));
    assert!(!Arc::ptr_eq(&first, &expand(1, &spec, 1.0).unwrap()));
    spec.weight = 0.0;
    assert!(expand(2, &spec, 1.0).is_none());
    drop((first, session));
    assert_eq!(budget.current_bytes(), 0);
}
