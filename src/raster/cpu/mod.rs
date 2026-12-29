mod compositing;
mod effects;
mod glyph_runs;
mod images;
mod pattern;
mod replay;
mod row_cull;
mod svg_images;

pub(crate) use effects::TextureSourceMemo;
#[cfg(feature = "gpu")]
pub(crate) use effects::{aligned_texture_source_box, texture_export_disp_mat};
#[cfg(feature = "gpu")]
pub(crate) use images::ImagePaint;
pub(crate) use images::ImageVariant;
#[cfg(all(test, feature = "gpu"))]
pub(crate) use images::test_assets;
#[cfg(feature = "gpu")]
pub(crate) use images::{DecodedAsset, PlacedImage};

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ops::Range;
use std::sync::Arc;

use tiny_skia::{Mask, Pixmap, Transform};

use crate::error::DesignResult;
use crate::ir::{
    BlurLook, CapabilityDiagnostic, FigmaRounding, Transform2D, extend_diagnostics_dedup,
};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::coverage::Passes;
use crate::raster::display_list::{
    BooleanId, DisplayList, PathData, PathFillRule, StrokeAlignClip,
};
use crate::raster::exact::gradient::GradientTable;
use crate::raster::exact::image_levels::ImageSampling;
use crate::raster::outline::CanvasTransform;
use crate::raster::transform2d_to_skia;
use crate::raster::transforms::skia_to_transform2d;
use crate::traits::AssetLookup;

use effects::CanvasFrame;
use row_cull::VisibleRows;

#[derive(Debug, Clone, Copy)]
pub(crate) struct CpuReplayParams {
    pub(crate) viewport_ts: Transform,
    pub(crate) eff_scale: f32,
    pub(crate) passes: Passes,
    pub(crate) band_cull_active: bool,
    pub(crate) band_cull_pad_px: f32,
}

/// Coverage captured at `BeginMaskContent` during a prefix replay, relative to the root target.
pub(crate) struct CapturedMask {
    pub(crate) mask: Mask,
    pub(crate) origin: (i32, i32),
    pub(crate) _res: MemoryReservation,
}

/// Scene-to-pixel mapping of the surface being drawn; ROI offsets are post-translated.
#[derive(Debug, Clone, Copy)]
struct ReplayView {
    viewport_ts: Transform,
    roi_offset: (f32, f32),
    frame: CanvasFrame,
    /// Where the origin of the scene lies on the page; `None` in a picture of its own.
    page_origin: Option<[f32; 2]>,
}

impl ReplayView {
    /// The root surface of a list.
    fn new(viewport_ts: Transform, dl: &DisplayList) -> Self {
        let roi_offset = (0.0, 0.0);
        Self {
            viewport_ts,
            roi_offset,
            frame: CanvasFrame::new(viewport_ts, roi_offset, dl.crop_bounds),
            page_origin: dl.page_origin,
        }
    }

    /// The viewport of the whole canvas, without the shift of a band.
    fn canvas_viewport(&self) -> Transform2D {
        skia_to_transform2d(self.frame.viewport(self.viewport_ts))
    }

    /// Where a shape lies on the canvas, on the same grid for every band and layer.
    fn place(&self, scene_ts: Transform2D) -> CanvasTransform {
        let viewport = self.canvas_viewport();
        let canvas_ts = CanvasTransform::new(viewport, scene_ts, self.frame.texel());
        canvas_ts.on_page(viewport, self.page_origin)
    }

    fn canvas_ts(&self, scene_ts: Transform2D) -> Transform {
        let ts = self.viewport_ts.pre_concat(transform2d_to_skia(scene_ts));
        let (ox, oy) = self.roi_offset;
        if ox == 0.0 && oy == 0.0 {
            ts
        } else {
            ts.post_translate(-ox, -oy)
        }
    }

    fn shifted(&self, dx: i32, dy: i32) -> Self {
        let (ox, oy) = self.roi_offset;
        Self {
            roi_offset: (ox + dx as f32, oy + dy as f32),
            frame: self.frame.shifted(dx, dy),
            ..*self
        }
    }
}

struct CachedStroke {
    stroke_path: PathData,
    fill_rule: PathFillRule,
    align_clip: StrokeAlignClip,
    arrow_caps_path: Option<PathData>,
    _res: MemoryReservation,
}

/// Unclipped coverage; `bounds` is None when the mask is fully transparent.
struct BooleanCoverage {
    mask: Mask,
    bounds: Option<(i32, i32, i32, i32)>,
    _res: MemoryReservation,
}

struct BooleanCacheEntry {
    id: BooleanId,
    view: ReplayView,
    size: (u32, u32),
    coverage: Option<Arc<BooleanCoverage>>,
}

pub(crate) struct CpuTinySkiaBackend<'a> {
    assets: &'a dyn AssetLookup,
    budget: RequestMemoryBudget,
    eff_scale: f32,
    passes: Passes,
    pub(crate) supersample: u32,
    /// Full 2x canvas size during windowed hit-test replay (`None` for ordinary rendering).
    pub(crate) hit_full_canvas: Option<[u32; 2]>,
    pub(super) rounding: FigmaRounding,
    pub(super) look: BlurLook,
    pub(super) sampling: ImageSampling,
    gradient_tables: HashMap<[u8; 32], (Arc<GradientTable>, MemoryReservation)>,
    visible_rows: Option<VisibleRows>,
    decoded_images: BTreeMap<ImageVariant, images::DecodedAsset>,
    decoded_image_lru: VecDeque<ImageVariant>,
    decoded_images_total_bytes: usize,
    stroke_cache: HashMap<(usize, u32), Option<Arc<CachedStroke>>>,
    stroke_cache_bytes: usize,
    texture_depth: usize,
    boolean_cache: Option<BooleanCacheEntry>,
    diagnostics: Vec<CapabilityDiagnostic>,
    last_pass: Option<(usize, usize, u32)>,
}

impl<'a> CpuTinySkiaBackend<'a> {
    pub(crate) fn new(assets: &'a dyn AssetLookup, budget: RequestMemoryBudget) -> Self {
        Self {
            assets,
            budget,
            eff_scale: 1.0,
            passes: Passes::Mean,
            supersample: 1,
            hit_full_canvas: None,
            rounding: FigmaRounding::DEFAULT,
            look: BlurLook::DEFAULT,
            sampling: ImageSampling::Nearest,
            gradient_tables: HashMap::new(),
            visible_rows: None,
            decoded_images: BTreeMap::new(),
            decoded_image_lru: VecDeque::new(),
            decoded_images_total_bytes: 0,
            stroke_cache: HashMap::new(),
            stroke_cache_bytes: 0,
            texture_depth: 0,
            boolean_cache: None,
            diagnostics: Vec::new(),
            last_pass: None,
        }
    }

    pub(crate) fn clear_stroke_cache(&mut self) {
        self.stroke_cache.clear();
        self.stroke_cache_bytes = 0;
    }

    pub(crate) fn replay_into_pixmap(
        &mut self,
        display_list: &DisplayList,
        target: &mut Pixmap,
        params: CpuReplayParams,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
    ) -> DesignResult<()> {
        let mut memo = TextureSourceMemo::new(display_list);
        self.replay_into_pixmap_with_memo(display_list, target, params, diagnostics, &mut memo)
    }

    pub(crate) fn replay_into_pixmap_with_memo<'d>(
        &mut self,
        display_list: &'d DisplayList,
        target: &mut Pixmap,
        params: CpuReplayParams,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
        memo: &mut TextureSourceMemo<'d>,
    ) -> DesignResult<()> {
        self.visible_rows = None;
        self.replay_pass(display_list, target, params, diagnostics, memo)
    }

    /// Only `kept_rows` of `target` are exact afterwards; other rows may miss whole commands.
    #[cfg(test)]
    pub(crate) fn replay_band_into_pixmap(
        &mut self,
        display_list: &DisplayList,
        target: &mut Pixmap,
        params: CpuReplayParams,
        kept_rows: Range<u32>,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
    ) -> DesignResult<()> {
        let mut memo = TextureSourceMemo::new(display_list);
        self.replay_band_into_pixmap_with_memo(
            display_list,
            target,
            params,
            kept_rows,
            diagnostics,
            &mut memo,
        )
    }

    /// Band replay sharing a caller-scoped [`TextureSourceMemo`] across the passes of one band.
    pub(crate) fn replay_band_into_pixmap_with_memo<'d>(
        &mut self,
        display_list: &'d DisplayList,
        target: &mut Pixmap,
        params: CpuReplayParams,
        kept_rows: Range<u32>,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
        memo: &mut TextureSourceMemo<'d>,
    ) -> DesignResult<()> {
        self.set_band_visible_rows(display_list, params, kept_rows);
        self.replay_pass(display_list, target, params, diagnostics, memo)
    }

    /// Replays `0..prefix_end` over a window without row culling and captures mask coverage at `BeginMaskContent`.
    pub(crate) fn replay_mask_prefix_window_with_memo<'d>(
        &mut self,
        display_list: &'d DisplayList,
        target: &mut Pixmap,
        params: CpuReplayParams,
        prefix_end: usize,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
        memo: &mut TextureSourceMemo<'d>,
    ) -> DesignResult<Option<CapturedMask>> {
        self.visible_rows = None;
        self.run_pass(display_list, params, diagnostics, |backend| {
            backend.replay_mask_prefix(display_list, prefix_end, target, params, memo)
        })
    }

    /// Replays `0..prefix_end` over a band and captures mask coverage at `BeginMaskContent`.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn replay_mask_prefix_band_with_memo<'d>(
        &mut self,
        display_list: &'d DisplayList,
        target: &mut Pixmap,
        params: CpuReplayParams,
        kept_rows: Range<u32>,
        prefix_end: usize,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
        memo: &mut TextureSourceMemo<'d>,
    ) -> DesignResult<Option<CapturedMask>> {
        self.set_band_visible_rows(display_list, params, kept_rows);
        self.run_pass(display_list, params, diagnostics, |backend| {
            backend.replay_mask_prefix(display_list, prefix_end, target, params, memo)
        })
    }

    fn set_band_visible_rows(
        &mut self,
        display_list: &DisplayList,
        params: CpuReplayParams,
        kept_rows: Range<u32>,
    ) {
        let vp = Transform2D {
            m00: params.viewport_ts.sx,
            m01: params.viewport_ts.kx,
            m02: params.viewport_ts.tx,
            m10: params.viewport_ts.ky,
            m11: params.viewport_ts.sy,
            m12: params.viewport_ts.ty,
        };
        self.visible_rows = Some(VisibleRows::for_band(
            display_list,
            kept_rows,
            vp,
            params.eff_scale,
            self.look.kernel,
        ));
    }

    fn replay_pass<'d>(
        &mut self,
        display_list: &'d DisplayList,
        target: &mut Pixmap,
        params: CpuReplayParams,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
        memo: &mut TextureSourceMemo<'d>,
    ) -> DesignResult<()> {
        self.run_pass(display_list, params, diagnostics, |backend| {
            backend.replay_commands(display_list, target, params, memo)
        })
    }

    fn run_pass<T>(
        &mut self,
        display_list: &DisplayList,
        params: CpuReplayParams,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
        run: impl FnOnce(&mut Self) -> DesignResult<T>,
    ) -> DesignResult<T> {
        self.eff_scale = params.eff_scale;
        self.passes = params.passes;
        self.boolean_cache = None;
        let identity = (
            display_list.commands.as_ptr() as usize,
            display_list.commands.len(),
            params.eff_scale.to_bits(),
        );
        if self.last_pass.replace(identity) != Some(identity) {
            self.clear_stroke_cache();
        }
        let result = run(self);
        self.boolean_cache = None;
        extend_diagnostics_dedup(diagnostics, self.diagnostics.drain(..));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::DesignError;
    use crate::ir::{
        BlendMode, BooleanOp, ColorRgba, MaskKind, StrokeAlign, StrokeCap, StrokeJoin,
    };
    use crate::raster::display_list::{
        BooleanExpr, DisplayListBuilder, PaintCmd, PathData, PathFillRule, PathId, PathVerb,
        ResolvedPaint, StrokeSpec,
    };
    use tiny_skia::{PathBuilder, Rect};

    const RED: ResolvedPaint = ResolvedPaint::Solid(ColorRgba {
        r: 1.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    });

    struct NoAssets;
    impl AssetLookup for NoAssets {
        fn get_asset(&self, _: &str) -> Option<&[u8]> {
            None
        }
    }

    fn list(build: impl FnOnce(&mut DisplayListBuilder)) -> (DisplayList, RequestMemoryBudget) {
        let budget = RequestMemoryBudget::new(8 * 1024 * 1024);
        let mut b = DisplayListBuilder::new([0.0, 0.0, 20.0, 20.0], None, budget.clone()).unwrap();
        build(&mut b);
        (b.finish(), budget)
    }

    fn rect(b: &mut DisplayListBuilder, x: f32, y: f32, w: f32, h: f32) -> PathId {
        let path = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h).unwrap());
        b.push_tiny_skia_path(&path).unwrap()
    }

    fn cmd(b: &mut DisplayListBuilder, c: PaintCmd) {
        b.push_cmd(c).unwrap();
    }

    fn fill(b: &mut DisplayListBuilder, path: PathId) {
        let c = PaintCmd::FillPath {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            node_size: [20.0, 20.0],
            paint: RED,
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        };
        cmd(b, c);
    }

    fn push_clip(b: &mut DisplayListBuilder, path: PathId) {
        let c = PaintCmd::PushClip {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            inverted: false,
        };
        cmd(b, c);
    }

    fn replay(
        backend: &mut CpuTinySkiaBackend<'_>,
        dl: &DisplayList,
        scale: u16,
        band_cull_active: bool,
    ) -> DesignResult<Pixmap> {
        let mut target = Pixmap::new(20 * u32::from(scale), 20 * u32::from(scale)).unwrap();
        let eff_scale = f32::from(scale);
        let params = CpuReplayParams {
            viewport_ts: Transform::from_scale(eff_scale, eff_scale),
            passes: Passes::Mean,
            eff_scale,
            band_cull_active,
            band_cull_pad_px: 0.0,
        };
        let mut diagnostics = Vec::new();
        backend.replay_into_pixmap(dl, &mut target, params, &mut diagnostics)?;
        assert!(diagnostics.is_empty());
        Ok(target)
    }

    fn render(dl: &DisplayList, budget: &RequestMemoryBudget, cull: bool) -> Pixmap {
        let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget.clone());
        replay(&mut backend, dl, 1, cull).unwrap()
    }

    fn rgba(pixmap: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let px = pixmap.pixel(x, y).unwrap();
        [px.red(), px.green(), px.blue(), px.alpha()]
    }

    fn stroked_circle() -> (DisplayList, RequestMemoryBudget) {
        list(|b| {
            let circle = PathBuilder::from_circle(10.0, 10.0, 7.3).unwrap();
            let path = b.push_tiny_skia_path(&circle).unwrap();
            let c = PaintCmd::StrokePath {
                path,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                node_size: [20.0, 20.0],
                stroke: StrokeSpec {
                    weight: 1.5,
                    align: StrokeAlign::Inside,
                    cap: StrokeCap::None,
                    join: StrokeJoin::Miter,
                    miter_limit: 4.0,
                    dash_pattern: Vec::new(),
                    dash_offset: 0.0,
                    ring: None,
                    open_shape: false,
                    svg_hairline_compat: false,
                },
                paint: RED,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            };
            cmd(b, c);
        })
    }

    #[test]
    fn solid_fill_is_limited_to_its_clip() {
        let (dl, budget) = list(|b| {
            let left = rect(b, 0.0, 0.0, 10.0, 20.0);
            let all = rect(b, 0.0, 0.0, 20.0, 20.0);
            let corner = rect(b, 16.0, 16.0, 4.0, 4.0);
            push_clip(b, left);
            fill(b, all);
            cmd(b, PaintCmd::PopClip);
            fill(b, corner);
        });
        let out = render(&dl, &budget, false);
        assert_eq!(rgba(&out, 5, 5), [255, 0, 0, 255]);
        assert_eq!(rgba(&out, 15, 5), [0; 4]);
        assert_eq!(rgba(&out, 18, 18), [255, 0, 0, 255]);
    }

    #[test]
    fn band_cull_skips_offscreen_subtrees_only_without_an_active_clip() {
        // The path is on-canvas while its cull bounds are not, so a skip is visible.
        for (clipped, cull, alpha) in [(false, true, 0), (false, false, 255), (true, true, 255)] {
            let (dl, budget) = list(|b| {
                let all = rect(b, 0.0, 0.0, 20.0, 20.0);
                if clipped {
                    push_clip(b, all);
                }
                let begin = b.begin_subtree(Some([0.0, 5000.0, 20.0, 5020.0])).unwrap();
                fill(b, all);
                b.end_subtree(begin).unwrap();
                if clipped {
                    cmd(b, PaintCmd::PopClip);
                }
            });
            assert_eq!(rgba(&render(&dl, &budget, cull), 10, 10)[3], alpha);
        }
    }

    #[test]
    fn empty_vector_mask_hides_its_group() {
        let (dl, budget) = list(|b| {
            let empty = b.push_path(PathData::empty()).unwrap();
            let all = rect(b, 0.0, 0.0, 20.0, 20.0);
            let c = PaintCmd::PushMaskGroup {
                kind: MaskKind::Vector,
                vector_mask: Some((empty, PathFillRule::NonZero, Transform2D::identity())),
            };
            cmd(b, c);
            cmd(b, PaintCmd::BeginMaskContent);
            fill(b, all);
            cmd(b, PaintCmd::PopMaskGroup);
        });
        assert!(render(&dl, &budget, false).data().iter().all(|&v| v == 0));
    }

    #[test]
    fn boolean_subtract_leaves_a_hole() {
        let (dl, budget) = list(|b| {
            let outer = rect(b, 2.0, 2.0, 16.0, 16.0);
            let inner = rect(b, 7.0, 7.0, 6.0, 6.0);
            let leaf = |path| BooleanExpr::Leaf {
                path,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
            };
            let expr = BooleanExpr::Combine {
                op: BooleanOp::Subtract,
                children: vec![leaf(outer), leaf(inner)],
            };
            let bool_id = b.push_boolean(expr).unwrap();
            let c = PaintCmd::FillBoolean {
                bool_id,
                transform: Transform2D::identity(),
                node_size: [20.0, 20.0],
                paint: RED,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            };
            cmd(b, c);
        });
        let out = render(&dl, &budget, false);
        assert_eq!(rgba(&out, 4, 10), [255, 0, 0, 255]);
        assert_eq!(rgba(&out, 10, 10), [0; 4]);
    }

    #[test]
    fn stroke_cache_never_leaks_between_scales() {
        let (dl, budget) = stroked_circle();
        let mut shared = CpuTinySkiaBackend::new(&NoAssets, budget.clone());
        replay(&mut shared, &dl, 2, true).unwrap();
        assert_eq!(shared.stroke_cache.len(), 1);
        let after_2x = replay(&mut shared, &dl, 1, true).unwrap();
        let cached = replay(&mut shared, &dl, 1, true).unwrap();
        assert_eq!(shared.stroke_cache.len(), 1);
        let fresh = render(&dl, &budget, true);
        assert_ne!(rgba(&fresh, 3, 10), [0; 4]);
        assert_eq!(after_2x.data(), fresh.data());
        assert_eq!(cached.data(), fresh.data());
    }

    #[test]
    fn unbalanced_pop_clip_is_an_internal_error() {
        let (dl, budget) = list(|b| cmd(b, PaintCmd::PopClip));
        let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget);
        let result = replay(&mut backend, &dl, 1, false);
        assert!(matches!(result, Err(DesignError::Internal(_))));
    }

    #[test]
    fn dropping_the_backend_releases_everything_it_reserved() {
        let (dl, budget) = stroked_circle();
        let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget.clone());
        replay(&mut backend, &dl, 1, true).unwrap();
        assert!(budget.current_bytes() > dl.reserved_bytes());
        drop(backend);
        assert_eq!(budget.current_bytes(), dl.reserved_bytes());
    }

    #[test]
    fn dashed_svg_hairline_enforces_request_memory_budget() {
        let budget = RequestMemoryBudget::new(655_360);
        let mut builder =
            DisplayListBuilder::new([0.0, 0.0, 16.0, 16.0], None, budget.clone()).expect("builder");
        let path = builder
            .push_path(PathData {
                verbs: vec![PathVerb::MoveTo, PathVerb::LineTo],
                points: vec![[0.0, 8.0], [50_000.0, 8.0]],
                bounds: [0.0, 8.0, 50_000.0, 8.0],
            })
            .expect("path");
        builder
            .push_cmd(PaintCmd::StrokePath {
                path,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                node_size: [16.0, 16.0],
                stroke: StrokeSpec {
                    weight: 0.5,
                    align: StrokeAlign::Center,
                    cap: StrokeCap::None,
                    join: StrokeJoin::Miter,
                    miter_limit: 4.0,
                    dash_pattern: vec![0.5, 0.5],
                    dash_offset: 0.0,
                    ring: None,
                    open_shape: false,
                    svg_hairline_compat: true,
                },
                paint: RED,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            })
            .expect("stroke cmd");
        let dl = builder.finish();
        let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget);
        let result = replay(&mut backend, &dl, 1, false);
        assert!(matches!(result, Err(DesignError::LimitExceeded { .. })));
    }

    #[test]
    fn dashed_svg_hairline_in_dash_gap_is_noop_and_keeps_siblings() {
        let (dl, budget) = list(|b| {
            let gap_line = b
                .push_path(PathData {
                    verbs: vec![PathVerb::MoveTo, PathVerb::LineTo],
                    points: vec![[1.0, 4.0], [5.0, 4.0]],
                    bounds: [1.0, 4.0, 5.0, 4.0],
                })
                .expect("gap_line");
            cmd(
                b,
                PaintCmd::StrokePath {
                    path: gap_line,
                    fill_rule: PathFillRule::NonZero,
                    transform: Transform2D::identity(),
                    node_size: [20.0, 20.0],
                    stroke: StrokeSpec {
                        weight: 0.5,
                        align: StrokeAlign::Center,
                        cap: StrokeCap::None,
                        join: StrokeJoin::Miter,
                        miter_limit: 4.0,
                        dash_pattern: vec![2.0, 20.0],
                        dash_offset: 5.0,
                        ring: None,
                        open_shape: false,
                        svg_hairline_compat: true,
                    },
                    paint: RED,
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                },
            );
            let neighbor = rect(b, 10.0, 10.0, 6.0, 6.0);
            fill(b, neighbor);
        });
        let out = render(&dl, &budget, false);
        assert_eq!(rgba(&out, 3, 4), [0; 4]);
        assert_eq!(rgba(&out, 13, 13), [255, 0, 0, 255]);
    }

    #[test]
    fn dashed_svg_hairline_downscaled_cubic_lies_where_tiny_skia_draws_it() {
        let mut pb = PathBuilder::new();
        pb.move_to(4.0, 8.0);
        pb.cubic_to(24.0, 68.0, 56.0, 4.0, 76.0, 72.0);
        let curve = pb.finish().expect("cubic path");

        let downscale = Transform2D {
            m00: 0.25,
            m01: 0.0,
            m02: 0.0,
            m10: 0.0,
            m11: 0.25,
            m12: 0.0,
        };
        let (dl, budget) = list(|b| {
            let path = b.push_tiny_skia_path(&curve).expect("curve");
            cmd(
                b,
                PaintCmd::StrokePath {
                    path,
                    fill_rule: PathFillRule::NonZero,
                    transform: downscale,
                    node_size: [80.0, 80.0],
                    stroke: StrokeSpec {
                        weight: 2.0,
                        align: StrokeAlign::Center,
                        cap: StrokeCap::None,
                        join: StrokeJoin::Miter,
                        miter_limit: 4.0,
                        dash_pattern: vec![6.0, 4.0],
                        dash_offset: 0.0,
                        ring: None,
                        open_shape: false,
                        svg_hairline_compat: true,
                    },
                    paint: RED,
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                },
            );
        });
        let replayed = render(&dl, &budget, false);

        let mut direct = Pixmap::new(20, 20).expect("direct pixmap");
        let mut paint = tiny_skia::Paint::default();
        paint.set_color_rgba8(255, 0, 0, 255);
        paint.anti_alias = true;
        let stroke = tiny_skia::Stroke {
            width: 2.0,
            miter_limit: 4.0,
            line_cap: tiny_skia::LineCap::Butt,
            line_join: tiny_skia::LineJoin::Miter,
            dash: tiny_skia::StrokeDash::new(vec![6.0, 4.0], 0.0),
        };
        direct.stroke_path(
            &curve,
            &paint,
            &stroke,
            Transform::from_scale(0.25, 0.25),
            None,
        );
        // Four samples of a pixel against the exact area.
        let pairs = replayed.data().iter().zip(direct.data());
        let largest = pairs.map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(largest <= 72, "off by {largest}");
    }

    #[test]
    fn dashed_svg_hairline_exceeding_tiny_skia_dash_cap_returns_limit_exceeded() {
        let budget = RequestMemoryBudget::new(512 * 1024 * 1024);
        let mut b = DisplayListBuilder::new([0.0, 0.0, 20.0, 20.0], None, budget.clone()).unwrap();
        let long_line = b
            .push_path(PathData {
                verbs: vec![PathVerb::MoveTo, PathVerb::LineTo],
                points: vec![[0.0, 8.0], [2_200_000.0, 8.0]],
                bounds: [0.0, 8.0, 2_200_000.0, 8.0],
            })
            .expect("long_line");
        cmd(
            &mut b,
            PaintCmd::StrokePath {
                path: long_line,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                node_size: [20.0, 20.0],
                stroke: StrokeSpec {
                    weight: 0.5,
                    align: StrokeAlign::Center,
                    cap: StrokeCap::None,
                    join: StrokeJoin::Miter,
                    miter_limit: 4.0,
                    // 2 on/off pairs per 4px period -> 550k repeats <= 1M, but 1.1M dashes > 1M cap.
                    dash_pattern: vec![1.0, 1.0, 1.0, 1.0],
                    dash_offset: 0.0,
                    ring: None,
                    open_shape: false,
                    svg_hairline_compat: true,
                },
                paint: RED,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            },
        );
        let dl = b.finish();
        let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget);
        let result = replay(&mut backend, &dl, 1, false);
        assert!(matches!(
            result,
            Err(DesignError::LimitExceeded {
                limit: "stroke_dash_segments",
                ..
            })
        ));
    }

    #[test]
    fn dashed_svg_hairline_coordinate_distance_overflow_returns_limit_exceeded_under_default_budget()
     {
        let budget = RequestMemoryBudget::new(64 * 1024 * 1024);
        let mut b = DisplayListBuilder::new([0.0, 0.0, 20.0, 20.0], None, budget.clone()).unwrap();
        let huge_line = b
            .push_path(PathData {
                verbs: vec![PathVerb::MoveTo, PathVerb::LineTo],
                points: vec![[0.0, 8.0], [1.0e20, 8.0]],
                bounds: [0.0, 8.0, 1.0e20, 8.0],
            })
            .expect("huge_line");
        cmd(
            &mut b,
            PaintCmd::StrokePath {
                path: huge_line,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                node_size: [20.0, 20.0],
                stroke: StrokeSpec {
                    weight: 0.5,
                    align: StrokeAlign::Center,
                    cap: StrokeCap::None,
                    join: StrokeJoin::Miter,
                    miter_limit: 4.0,
                    dash_pattern: vec![1.0e20, 1.0e20],
                    dash_offset: 0.0,
                    ring: None,
                    open_shape: false,
                    svg_hairline_compat: true,
                },
                paint: RED,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            },
        );
        let dl = b.finish();
        let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget);
        let result = replay(&mut backend, &dl, 1, false);
        assert!(matches!(
            result,
            Err(DesignError::LimitExceeded {
                limit: "stroke_dash_overflow",
                ..
            })
        ));
    }

    #[test]
    fn dashed_svg_hairline_f32_dash_count_overflow_returns_limit_exceeded_under_default_budget() {
        let budget = RequestMemoryBudget::new(64 * 1024 * 1024);
        let mut b = DisplayListBuilder::new([0.0, 0.0, 20.0, 20.0], None, budget.clone()).unwrap();
        let normal_line = b
            .push_path(PathData {
                verbs: vec![PathVerb::MoveTo, PathVerb::LineTo],
                points: vec![[0.0, 8.0], [1000.0, 8.0]],
                bounds: [0.0, 8.0, 1000.0, 8.0],
            })
            .expect("normal_line");
        cmd(
            &mut b,
            PaintCmd::StrokePath {
                path: normal_line,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                node_size: [20.0, 20.0],
                stroke: StrokeSpec {
                    weight: 0.5,
                    align: StrokeAlign::Center,
                    cap: StrokeCap::None,
                    join: StrokeJoin::Miter,
                    miter_limit: 4.0,
                    // Safe coordinates, tiny f32 period -> f32 dash_count overflows to +inf.
                    dash_pattern: vec![1.0e-37, 1.0e-37],
                    dash_offset: 0.0,
                    ring: None,
                    open_shape: false,
                    svg_hairline_compat: true,
                },
                paint: RED,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            },
        );
        let dl = b.finish();
        let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget);
        let result = replay(&mut backend, &dl, 1, false);
        assert!(matches!(
            result,
            Err(DesignError::LimitExceeded {
                limit: "stroke_dash_overflow",
                ..
            })
        ));
    }

    #[test]
    fn dashed_svg_hairline_f32_rounding_crossing_tiny_skia_cap_returns_limit_exceeded() {
        // F230: M0 8 H16777216 followed by (V9.125 V8) x 200_000 with dasharray [8.75, 8.75].
        // f64 upper estimate is ~984,412 dashes (< 1M), while tiny-skia's f32 contour accumulator
        // rounds each 1.125 step at 2^24 up to 2.0, measuring ~1,004,412 dashes (> 1M cap).
        let budget = RequestMemoryBudget::new(512 * 1024 * 1024);
        let mut b = DisplayListBuilder::new([0.0, 0.0, 20.0, 20.0], None, budget.clone()).unwrap();
        let repeats = 200_000_usize;
        let mut verbs = Vec::with_capacity(2 + repeats * 2);
        let mut points = Vec::with_capacity(2 + repeats * 2);
        verbs.push(PathVerb::MoveTo);
        points.push([0.0, 8.0]);
        verbs.push(PathVerb::LineTo);
        points.push([16_777_216.0, 8.0]);
        for _ in 0..repeats {
            verbs.push(PathVerb::LineTo);
            points.push([16_777_216.0, 9.125]);
            verbs.push(PathVerb::LineTo);
            points.push([16_777_216.0, 8.0]);
        }
        let path = b
            .push_path(PathData {
                verbs,
                points,
                bounds: [0.0, 8.0, 16_777_216.0, 9.125],
            })
            .expect("path");
        cmd(
            &mut b,
            PaintCmd::StrokePath {
                path,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                node_size: [20.0, 20.0],
                stroke: StrokeSpec {
                    weight: 0.5,
                    align: StrokeAlign::Center,
                    cap: StrokeCap::None,
                    join: StrokeJoin::Miter,
                    miter_limit: 4.0,
                    dash_pattern: vec![8.75, 8.75],
                    dash_offset: 0.0,
                    ring: None,
                    open_shape: false,
                    svg_hairline_compat: true,
                },
                paint: RED,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            },
        );
        let dl = b.finish();
        let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget);
        let result = replay(&mut backend, &dl, 1, false);
        assert!(matches!(
            result,
            Err(DesignError::LimitExceeded {
                limit: "stroke_dash_expansion",
                ..
            })
        ));
    }

    #[test]
    fn dashed_svg_hairline_subpixel_quadratic_in_dash_gap_is_noop_and_keeps_siblings() {
        let (dl, budget) = list(|b| {
            // M4 4 Q4.3 4.3 4 4: control polygon > 0.5px tolerance, flattened length == 0.
            let subpixel_quad = b
                .push_path(PathData {
                    verbs: vec![PathVerb::MoveTo, PathVerb::QuadTo],
                    points: vec![[4.0, 4.0], [4.3, 4.3], [4.0, 4.0]],
                    bounds: [4.0, 4.0, 4.3, 4.3],
                })
                .expect("subpixel_quad");
            cmd(
                b,
                PaintCmd::StrokePath {
                    path: subpixel_quad,
                    fill_rule: PathFillRule::NonZero,
                    transform: Transform2D::identity(),
                    node_size: [20.0, 20.0],
                    stroke: StrokeSpec {
                        weight: 0.5,
                        align: StrokeAlign::Center,
                        cap: StrokeCap::None,
                        join: StrokeJoin::Miter,
                        miter_limit: 4.0,
                        dash_pattern: vec![2.0, 20.0],
                        dash_offset: 5.0,
                        ring: None,
                        open_shape: false,
                        svg_hairline_compat: true,
                    },
                    paint: RED,
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                },
            );
            let neighbor = rect(b, 10.0, 10.0, 4.0, 4.0);
            fill(b, neighbor);
        });
        let out = render(&dl, &budget, false);
        assert_eq!(rgba(&out, 4, 4), [0; 4]);
        assert_eq!(rgba(&out, 11, 11), [255, 0, 0, 255]);
    }
}
