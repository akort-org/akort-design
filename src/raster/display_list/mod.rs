mod backdrop;
mod charge;
mod constant_paint;
mod direct_images;
#[cfg(test)]
mod effect_source_tests;
mod fading_fills;
mod inline_image;
mod noise;
#[cfg(test)]
mod origin_tests;
pub mod path_data;
mod progressive;
pub(crate) mod record_boolean;
pub(crate) mod record_ctx;
pub(crate) mod record_fills;
pub(crate) mod record_icons;
pub(crate) mod record_pattern;
pub(crate) mod record_scene;
mod record_silhouette;
pub(crate) mod record_strokes;
pub(crate) mod record_text;
mod rounded_rects;

pub(in crate::raster) use backdrop::{Backdrop, Cut, Reach};
pub(crate) use constant_paint::straight_color;
pub(in crate::raster) use fading_fills::FadingFill;
pub use inline_image::InlineImage;
pub use noise::{NoiseSpec, TextureSpec};
pub use path_data::{
    BooleanId, PathData, PathFillRule, PathId, PathVerb, inset_fill_path_for_opaque_inside_stroke,
};
pub use progressive::ProgressiveBlurSpec;
pub(crate) use record_ctx::{RecordContext, RecordInputs};
pub(crate) use record_strokes::{
    ExpandedStroke, StrokeAlignClip, build_skia_stroke_from_spec, expand_stroke_path_for_scale,
};
pub use record_text::GlyphRun;
pub use rounded_rects::RoundedOutline;

use std::sync::Arc;

use tiny_skia::Path;

use self::charge::{
    push_charged, release_freed, reserve_charged, roll_back, shrink_arena, slot_bytes,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BlendMode, BooleanOp, CapabilityDiagnostic, ColorRgba, CornerRadii, DiagnosticIndex,
    ExportPreset, ExportValue, ImageFilters, ImageScaleMode, MaskKind, NodeId, NodeKind,
    OccurrenceId, StrokeAlign, StrokeCap, StrokeJoin, Transform2D,
};
use crate::limits::{MemoryReservation, RequestMemoryBudget, ReservationHandle};
use crate::raster::exact::glass::GlassParams;
use crate::raster::exact::image_levels::QuarterTurns;
use crate::raster::pattern_picture::PatternCell;
use crate::raster::transforms::StandaloneTarget;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PackedGradientStop {
    pub position: f32,
    pub color: ColorRgba,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopRange {
    pub start: u32,
    pub len: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StrokeSpec {
    pub weight: f32,
    pub align: StrokeAlign,
    pub cap: StrokeCap,
    pub join: StrokeJoin,
    pub miter_limit: f32,
    pub dash_pattern: Vec<f32>,
    /// Of icons only; the dashes of a layer fit its sides.
    pub dash_offset: f32,
    /// The round box whose undashed stroke is an exact ring: its radii and their smoothing.
    pub ring: Option<(CornerRadii, f32)>,
    pub open_shape: bool,
    /// An icon's stroke: a thin one is a hairline, and its dashes run on unscaled as SVG asks.
    pub svg_hairline_compat: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedPaint {
    Solid(ColorRgba),
    /// Constant gradients and the flat paint below them in one: premultiplied, and not stored in between.
    Constant([f32; 4]),
    LinearGradient {
        stops: StopRange,
        transform: Transform2D,
    },
    RadialGradient {
        stops: StopRange,
        transform: Transform2D,
    },
    AngularGradient {
        stops: StopRange,
        transform: Transform2D,
    },
    DiamondGradient {
        stops: StopRange,
        transform: Transform2D,
    },
    Image {
        asset_hash: String,
        node_id: String,
        scale_mode: ImageScaleMode,
        image_transform: Option<Transform2D>,
        scaling_factor: f32,
        /// Of the image, before it is placed.
        turns: QuarterTurns,
        filters: Option<ImageFilters>,
        is_video_poster: bool,
        /// Whether nothing lies between the image and the canvas: no layer, mask or round clip, and no clip that cuts it; nor does it blend with it. Filled in once a list is complete.
        is_direct: bool,
    },
    /// Repeats a cell from this point of the node on, both ways. The cell is charged on its own.
    Pattern {
        cell: Arc<PatternCell>,
        start: [f64; 2],
    },
}

/// Frozen F1 contract: leaves carry scene-space `world_ts`, combines fold left-to-right, and mask/shadow evaluation is unclipped.
#[derive(Debug, Clone, PartialEq)]
pub enum BooleanExpr {
    Leaf {
        path: PathId,
        fill_rule: PathFillRule,
        transform: Transform2D,
    },
    Combine {
        op: BooleanOp,
        children: Vec<BooleanExpr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EffectSource {
    Path {
        path: PathId,
        fill_rule: PathFillRule,
        transform: Transform2D,
    },
    /// A rectangle with four equal corners, whose shadow has a closed form.
    ///
    /// `rect` and `radius` cast it and already hold the command's `spread`, which then only sizes regions.
    RoundRect {
        /// The node's own outline without spread, which hides a drop shadow and clips an inner one.
        path: PathId,
        /// `[x0, y0, x1, y1]` in the space of `path`, not rounded; without area where the spread leaves nothing.
        rect: [f32; 4],
        /// Limited by `clamp_corner_radii` before the spread; 0 for square corners.
        radius: f32,
        /// Whether the node is an ellipse, whose inner shadow Figma dithers otherwise than that of a rectangle of this form.
        is_circle: bool,
        fill_rule: PathFillRule,
        transform: Transform2D,
    },
    Boolean(BooleanId),
    /// A round shape whose spread is a shape of its own, because growing coverage would square its corners.
    ///
    /// `spread_path` already holds the command's `spread`, which then only sizes regions.
    SpreadPath {
        path: PathId,
        spread_path: PathId,
        fill_rule: PathFillRule,
        transform: Transform2D,
    },
}

impl EffectSource {
    /// What casts the shadow, and what the node itself covers.
    #[cfg(feature = "gpu")]
    pub(crate) fn cast_and_own(self) -> (Self, Self) {
        let Self::SpreadPath {
            path,
            spread_path,
            fill_rule,
            transform,
        } = self
        else {
            return (self, self);
        };
        let of = |path| Self::Path {
            path,
            fill_rule,
            transform,
        };
        (of(spread_path), of(path))
    }

    /// The part of `spread` that the casting shape does not hold: with hard edges its coverage still has to grow by it, and a blurred shadow is drawn without it, which is reported.
    pub(crate) fn kernel_spread(self, spread: f32) -> f32 {
        match self {
            Self::Path { .. } | Self::RoundRect { .. } | Self::Boolean(_) => spread,
            Self::SpreadPath { .. } => 0.0,
        }
    }
}

/// Blurs the canvas behind the path, and reads no pixel outside its box or the open clips of the list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BgBlurSpec {
    pub path: PathId,
    pub fill_rule: PathFillRule,
    pub transform: Transform2D,
    pub radius: f32,
    /// Whether the path is a rectangle, rounded or not, with upright sides on the canvas.
    pub is_rect: bool,
    /// Whether one of the open clips has round corners.
    pub is_in_round_clip: bool,
    /// What the blur shows in, if that is not the path, which then is only its box.
    pub cut: Option<EffectSource>,
    /// The box in the scene that what lies behind has to touch to count, if that is not the box of the path.
    pub ink: Option<[f32; 4]>,
}

/// Figma's `GLASS` effect: frosted backdrop refraction, dispersion, and specular bevel lighting inside the path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassSpec {
    pub path: PathId,
    pub fill_rule: PathFillRule,
    pub transform: Transform2D,
    pub params: GlassParams,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PaintCmd {
    BeginSubtree {
        cull_bounds: Option<[f32; 4]>,
        end_index: u32,
    },
    EndSubtree,
    FillPath {
        path: PathId,
        fill_rule: PathFillRule,
        transform: Transform2D,
        node_size: [f32; 2],
        paint: ResolvedPaint,
        blend_mode: BlendMode,
        opacity: f32,
    },
    StrokePath {
        path: PathId,
        fill_rule: PathFillRule,
        transform: Transform2D,
        node_size: [f32; 2],
        stroke: StrokeSpec,
        paint: ResolvedPaint,
        blend_mode: BlendMode,
        opacity: f32,
    },
    PushClip {
        path: PathId,
        fill_rule: PathFillRule,
        transform: Transform2D,
        inverted: bool,
    },
    PopClip,
    PushIsolatedLayer {
        opacity: f32,
        blend_mode: BlendMode,
        layer_blur_radius: Option<f32>,
        bg_blurs: Vec<BgBlurSpec>,
        bounds_hint: Option<[f32; 4]>,
    },
    PopIsolatedLayer,
    PushPassThroughLayer {
        opacity: f32,
        roi_scene_bounds: Option<[f32; 4]>,
    },
    PopPassThroughLayer,
    PushMaskGroup {
        kind: MaskKind,
        vector_mask: Option<(PathId, PathFillRule, Transform2D)>,
    },
    BeginMaskContent,
    PopMaskGroup,
    BackgroundBlur {
        spec: BgBlurSpec,
        opacity: f32,
    },
    Glass {
        spec: GlassSpec,
        opacity: f32,
    },
    ApplyNoise {
        spec: NoiseSpec,
    },
    DropShadow {
        source: EffectSource,
        color: ColorRgba,
        offset: [f32; 2],
        radius: f32,
        spread: f32,
        show_behind_node: bool,
        blend_mode: BlendMode,
        /// Whether Figma casts it from a picture, as of several draws, which gets the colour later.
        is_layered: bool,
    },
    InnerShadow {
        source: EffectSource,
        color: ColorRgba,
        offset: [f32; 2],
        radius: f32,
        spread: f32,
        blend_mode: BlendMode,
    },
    FillBoolean {
        bool_id: BooleanId,
        transform: Transform2D,
        node_size: [f32; 2],
        paint: ResolvedPaint,
        blend_mode: BlendMode,
        opacity: f32,
    },
    StrokeBoolean {
        bool_id: BooleanId,
        transform: Transform2D,
        node_size: [f32; 2],
        weight: f32,
        align: StrokeAlign,
        paint: ResolvedPaint,
        blend_mode: BlendMode,
        opacity: f32,
    },
    DrawSvgIcon {
        tinted_svg: String,
        transform: Transform2D,
        svg_size: [f32; 2],
        node_size: [f32; 2],
    },
    /// Stretches `image` over the local rect from the origin to `node_size`.
    DrawInlineImage {
        image: InlineImage,
        transform: Transform2D,
        node_size: [f32; 2],
        blend_mode: BlendMode,
        opacity: f32,
    },
}

#[derive(Debug)]
pub struct DisplayList {
    pub crop_bounds: [f32; 4],
    /// Where the origin of the scene lies on the page; `None` if the list is a picture of its own.
    pub page_origin: Option<[f32; 2]>,
    pub background: Option<ColorRgba>,
    /// The page behind an exported node with a background blur, which only such blurs see.
    ///
    /// Its `background` is the colour of the page, also a clear one; `None` where the document states none.
    pub underlay: Option<Box<DisplayList>>,
    /// Whether the export presets of the root ask for `useBicubicSampler`, which only Figma's Export button follows.
    pub is_bicubic: bool,
    pub paths: Vec<PathData>,
    pub gradient_stops: Vec<PackedGradientStop>,
    pub booleans: Vec<BooleanExpr>,
    pub commands: Vec<PaintCmd>,
    glyph_runs: Vec<GlyphRun>,
    rounded_rects: Vec<(PathId, RoundedOutline)>,
    /// In the order of the paths.
    fading_fills: Vec<(PathId, FadingFill)>,
    /// Progressive layer blurs keyed by `PushIsolatedLayer` command index.
    progressive_layer_blurs: Vec<(u32, ProgressiveBlurSpec)>,
    /// Progressive background blurs keyed by `(command_index, bg_blur_slot)`.
    progressive_bg_blurs: Vec<((u32, u32), ProgressiveBlurSpec)>,
    /// `TEXTURE` (`GRAIN`) layers keyed by `PushIsolatedLayer` command index.
    texture_layers: Vec<(u32, TextureSpec)>,
    pub diagnostics: Vec<CapabilityDiagnostic>,
    pub budget_guard: ReservationHandle,
}

impl DisplayList {
    pub fn path(&self, id: PathId) -> Option<&PathData> {
        usize::try_from(id.0)
            .ok()
            .and_then(|idx| self.paths.get(idx))
    }

    pub fn stops(&self, range: StopRange) -> &[PackedGradientStop] {
        let Ok(start) = usize::try_from(range.start) else {
            return &[];
        };
        let Ok(len) = usize::try_from(range.len) else {
            return &[];
        };
        let Some(end) = start.checked_add(len) else {
            return &[];
        };
        self.gradient_stops.get(start..end).unwrap_or(&[])
    }

    pub fn boolean(&self, id: BooleanId) -> Option<&BooleanExpr> {
        usize::try_from(id.0)
            .ok()
            .and_then(|idx| self.booleans.get(idx))
    }

    pub fn progressive_layer_blur(&self, cmd: usize) -> Option<ProgressiveBlurSpec> {
        let key = u32::try_from(cmd).ok()?;
        let at = self
            .progressive_layer_blurs
            .binary_search_by_key(&key, |(idx, _)| *idx)
            .ok()?;
        Some(self.progressive_layer_blurs[at].1)
    }

    pub fn progressive_bg_blur(&self, cmd: usize, slot: usize) -> Option<ProgressiveBlurSpec> {
        let key = (u32::try_from(cmd).ok()?, u32::try_from(slot).ok()?);
        let at = self
            .progressive_bg_blurs
            .binary_search_by_key(&key, |(k, _)| *k)
            .ok()?;
        Some(self.progressive_bg_blurs[at].1)
    }

    pub fn texture_layer(&self, cmd: usize) -> Option<TextureSpec> {
        let key = u32::try_from(cmd).ok()?;
        let at = self
            .texture_layers
            .binary_search_by_key(&key, |(idx, _)| *idx)
            .ok()?;
        Some(self.texture_layers[at].1)
    }

    pub fn has_progressive_bg_blurs(&self) -> bool {
        !self.progressive_bg_blurs.is_empty()
    }

    pub fn has_progressive_blurs(&self) -> bool {
        !self.progressive_layer_blurs.is_empty() || !self.progressive_bg_blurs.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn clear_progressive_for_test(&mut self) {
        self.progressive_layer_blurs.clear();
        self.progressive_bg_blurs.clear();
    }

    pub fn reserved_bytes(&self) -> usize {
        self.budget_guard.reserved_bytes()
    }
}

#[derive(Debug)]
pub struct DisplayListBuilder {
    crop_bounds: [f32; 4],
    page_origin: Option<[f32; 2]>,
    background: Option<ColorRgba>,
    underlay: Option<Box<DisplayList>>,
    is_bicubic: bool,
    paths: Vec<PathData>,
    gradient_stops: Vec<PackedGradientStop>,
    booleans: Vec<BooleanExpr>,
    commands: Vec<PaintCmd>,
    glyph_runs: Vec<GlyphRun>,
    /// Glyphs of the text being recorded that several fills cover.
    fill_stack: Option<record_text::FillStack>,
    rounded_rects: Vec<(PathId, RoundedOutline)>,
    fading_fills: Vec<(PathId, FadingFill)>,
    progressive_layer_blurs: Vec<(u32, ProgressiveBlurSpec)>,
    progressive_bg_blurs: Vec<((u32, u32), ProgressiveBlurSpec)>,
    texture_layers: Vec<(u32, TextureSpec)>,
    diagnostics: Vec<CapabilityDiagnostic>,
    known_diagnostics: DiagnosticIndex,
    open_clips: usize,
    saved_open_clips: Vec<usize>,
    budget: RequestMemoryBudget,
    reservation: MemoryReservation,
}

impl DisplayListBuilder {
    pub fn new(
        crop_bounds: [f32; 4],
        background: Option<ColorRgba>,
        budget: RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let reservation = budget.try_reserve(0)?;
        Ok(Self {
            crop_bounds,
            page_origin: None,
            background,
            underlay: None,
            is_bicubic: false,
            paths: Vec::new(),
            gradient_stops: Vec::new(),
            booleans: Vec::new(),
            commands: Vec::new(),
            glyph_runs: Vec::new(),
            fill_stack: None,
            rounded_rects: Vec::new(),
            fading_fills: Vec::new(),
            progressive_layer_blurs: Vec::new(),
            progressive_bg_blurs: Vec::new(),
            texture_layers: Vec::new(),
            diagnostics: Vec::new(),
            known_diagnostics: DiagnosticIndex::default(),
            open_clips: 0,
            saved_open_clips: Vec::new(),
            budget,
            reservation,
        })
    }

    pub fn budget(&self) -> &RequestMemoryBudget {
        &self.budget
    }

    pub fn reserved_bytes(&self) -> usize {
        self.reservation.bytes()
    }

    pub fn path(&self, id: PathId) -> Option<&PathData> {
        usize::try_from(id.0)
            .ok()
            .and_then(|idx| self.paths.get(idx))
    }

    pub(crate) fn boolean(&self, id: BooleanId) -> Option<&BooleanExpr> {
        usize::try_from(id.0)
            .ok()
            .and_then(|idx| self.booleans.get(idx))
    }

    pub fn diagnostics(&self) -> &[CapabilityDiagnostic] {
        &self.diagnostics
    }

    /// Must describe the same scene space; its bytes stay charged to its own reservation.
    pub fn set_underlay(&mut self, underlay: DisplayList) {
        self.underlay = Some(Box::new(underlay));
    }

    pub fn push_path(&mut self, path: PathData) -> DesignResult<PathId> {
        let raw_id = u32::try_from(self.paths.len()).map_err(|_| DesignError::LimitExceeded {
            limit: "DISPLAY_LIST_MAX_PATHS",
            actual: self.paths.len() as u64,
            max: u64::from(u32::MAX),
        })?;
        push_charged(&mut self.paths, path, &self.budget, &mut self.reservation)?;
        Ok(PathId(raw_id))
    }

    pub fn push_tiny_skia_path(&mut self, path: &Path) -> DesignResult<PathId> {
        self.push_path(PathData::from_tiny_skia_path(path))
    }

    pub fn push_stops(&mut self, mut stops: Vec<PackedGradientStop>) -> DesignResult<StopRange> {
        let start =
            u32::try_from(self.gradient_stops.len()).map_err(|_| DesignError::LimitExceeded {
                limit: "DISPLAY_LIST_MAX_GRADIENT_STOPS",
                actual: self.gradient_stops.len() as u64,
                max: u64::from(u32::MAX),
            })?;
        let len = u32::try_from(stops.len()).map_err(|_| DesignError::LimitExceeded {
            limit: "DISPLAY_LIST_MAX_GRADIENT_STOPS",
            actual: stops.len() as u64,
            max: u64::from(u32::MAX),
        })?;
        let total_len = self
            .gradient_stops
            .len()
            .checked_add(stops.len())
            .ok_or_else(|| DesignError::LimitExceeded {
                limit: "DISPLAY_LIST_MAX_GRADIENT_STOPS",
                actual: u64::MAX,
                max: u64::from(u32::MAX),
            })?;
        let _ = u32::try_from(total_len).map_err(|_| DesignError::LimitExceeded {
            limit: "DISPLAY_LIST_MAX_GRADIENT_STOPS",
            actual: total_len as u64,
            max: u64::from(u32::MAX),
        })?;
        reserve_charged(
            &mut self.gradient_stops,
            stops.len(),
            0,
            &self.budget,
            &mut self.reservation,
        )?;
        for stop in &mut stops {
            stop.position = if stop.position.is_finite() {
                stop.position.clamp(0.0, 1.0)
            } else {
                0.0
            };
        }
        stops.sort_by(|a, b| a.position.total_cmp(&b.position));
        self.gradient_stops.extend(stops);
        Ok(StopRange { start, len })
    }

    pub fn push_boolean(&mut self, expr: BooleanExpr) -> DesignResult<BooleanId> {
        let raw_id =
            u32::try_from(self.booleans.len()).map_err(|_| DesignError::LimitExceeded {
                limit: "DISPLAY_LIST_MAX_BOOLEANS",
                actual: self.booleans.len() as u64,
                max: u64::from(u32::MAX),
            })?;
        push_charged(
            &mut self.booleans,
            expr,
            &self.budget,
            &mut self.reservation,
        )?;
        Ok(BooleanId(raw_id))
    }

    pub fn push_cmd(&mut self, cmd: PaintCmd) -> DesignResult<usize> {
        let idx = self.commands.len();
        let saved_cap = self.saved_open_clips.capacity();
        let saved_bytes = self.reservation.bytes();
        if opens_surface(&cmd) {
            reserve_charged(
                &mut self.saved_open_clips,
                1,
                0,
                &self.budget,
                &mut self.reservation,
            )?;
        }
        if let Err(err) = push_charged(&mut self.commands, cmd, &self.budget, &mut self.reservation)
        {
            roll_back(
                &mut self.saved_open_clips,
                saved_cap,
                saved_bytes,
                &mut self.reservation,
            )?;
            return Err(err);
        }
        self.track_open_clips();
        Ok(idx)
    }

    /// Names what casts the shadow at `idx`, which was recorded before it was known.
    fn set_shadow_source(&mut self, idx: usize, new: EffectSource) -> DesignResult<()> {
        match self.commands.get_mut(idx) {
            Some(PaintCmd::DropShadow { source, .. } | PaintCmd::InnerShadow { source, .. }) => {
                *source = new;
                Ok(())
            }
            _ => Err(DesignError::Internal(format!(
                "command index {idx} is not a shadow"
            ))),
        }
    }

    fn set_shadow_spread(&mut self, idx: usize, new: f32) -> DesignResult<()> {
        match self.commands.get_mut(idx) {
            Some(PaintCmd::DropShadow { spread, .. } | PaintCmd::InnerShadow { spread, .. }) => {
                *spread = new;
                Ok(())
            }
            _ => Err(DesignError::Internal(format!(
                "command index {idx} is not a shadow"
            ))),
        }
    }

    /// Says that a picture casts the shadow at `idx`.
    fn mark_layered_shadow(&mut self, idx: usize) {
        if let Some(PaintCmd::DropShadow { is_layered, .. }) = self.commands.get_mut(idx) {
            *is_layered = true;
        }
    }

    /// Like [`Self::set_shadow_source`], for a drop shadow whose outlines may hold its spread and whose node may be cut out by a clip.
    fn set_drop_shadow(
        &mut self,
        idx: usize,
        new: EffectSource,
        new_spread: f32,
        is_cut_by_clip: bool,
    ) -> DesignResult<()> {
        let Some(PaintCmd::DropShadow {
            source,
            spread,
            show_behind_node,
            ..
        }) = self.commands.get_mut(idx)
        else {
            return Err(DesignError::Internal(format!(
                "command index {idx} is not a drop shadow"
            )));
        };
        (*source, *spread) = (new, new_spread);
        *show_behind_node |= is_cut_by_clip;
        Ok(())
    }

    /// Marks the `PushIsolatedLayer` at `cmd` as using a progressive layer blur.
    pub(crate) fn mark_progressive_layer_blur(
        &mut self,
        cmd: usize,
        spec: ProgressiveBlurSpec,
    ) -> DesignResult<()> {
        let key = u32::try_from(cmd).map_err(|_| DesignError::LimitExceeded {
            limit: "DISPLAY_LIST_MAX_COMMANDS",
            actual: cmd as u64,
            max: u64::from(u32::MAX),
        })?;
        push_charged(
            &mut self.progressive_layer_blurs,
            (key, spec),
            &self.budget,
            &mut self.reservation,
        )
    }

    /// Marks background blur `(cmd, slot)` as progressive.
    #[allow(dead_code)]
    pub(crate) fn mark_progressive_bg_blur(
        &mut self,
        cmd: usize,
        slot: usize,
        spec: ProgressiveBlurSpec,
    ) -> DesignResult<()> {
        let key = (
            u32::try_from(cmd).map_err(|_| DesignError::LimitExceeded {
                limit: "DISPLAY_LIST_MAX_COMMANDS",
                actual: cmd as u64,
                max: u64::from(u32::MAX),
            })?,
            u32::try_from(slot).map_err(|_| DesignError::LimitExceeded {
                limit: "DISPLAY_LIST_MAX_COMMANDS",
                actual: slot as u64,
                max: u64::from(u32::MAX),
            })?,
        );
        push_charged(
            &mut self.progressive_bg_blurs,
            (key, spec),
            &self.budget,
            &mut self.reservation,
        )
    }

    pub(crate) fn progressive_bg_blur(
        &self,
        cmd: usize,
        slot: usize,
    ) -> Option<ProgressiveBlurSpec> {
        let key = (u32::try_from(cmd).ok()?, u32::try_from(slot).ok()?);
        let at = self
            .progressive_bg_blurs
            .binary_search_by_key(&key, |&(k, _)| k)
            .ok()?;
        Some(self.progressive_bg_blurs[at].1)
    }

    /// Marks the `PushIsolatedLayer` at `cmd` as using a `TEXTURE` (`GRAIN`) displacement.
    pub fn mark_texture_layer(&mut self, cmd: usize, spec: TextureSpec) -> DesignResult<()> {
        let key = u32::try_from(cmd).map_err(|_| DesignError::LimitExceeded {
            limit: "DISPLAY_LIST_MAX_COMMANDS",
            actual: cmd as u64,
            max: u64::from(u32::MAX),
        })?;
        push_charged(
            &mut self.texture_layers,
            (key, spec),
            &self.budget,
            &mut self.reservation,
        )
    }

    /// `TEXTURE` (`GRAIN`) specification attached to `cmd`, if any.
    pub(crate) fn texture_layer(&self, cmd: usize) -> Option<TextureSpec> {
        let key = u32::try_from(cmd).ok()?;
        let at = self
            .texture_layers
            .binary_search_by_key(&key, |(idx, _)| *idx)
            .ok()?;
        Some(self.texture_layers[at].1)
    }

    /// Mirrors `SurfaceStack::has_active_clip`: is a clip open on the current surface?
    pub(crate) fn has_active_clip(&self) -> bool {
        self.open_clips > 0
    }

    fn track_open_clips(&mut self) {
        match self.commands.last() {
            Some(PaintCmd::PushClip { .. }) => {
                self.open_clips = self.open_clips.saturating_add(1);
            }
            Some(PaintCmd::PopClip) => self.open_clips = self.open_clips.saturating_sub(1),
            Some(PaintCmd::BeginMaskContent) => self.open_clips = 0,
            Some(
                PaintCmd::PopIsolatedLayer | PaintCmd::PopPassThroughLayer | PaintCmd::PopMaskGroup,
            ) => self.open_clips = self.saved_open_clips.pop().unwrap_or(0),
            Some(cmd) if opens_surface(cmd) => {
                self.saved_open_clips.push(self.open_clips);
                self.open_clips = 0;
            }
            _ => {}
        }
    }

    pub fn begin_subtree(&mut self, cull_bounds: Option<[f32; 4]>) -> DesignResult<usize> {
        self.push_cmd(PaintCmd::BeginSubtree {
            cull_bounds,
            end_index: 0,
        })
    }

    pub fn end_subtree(&mut self, begin_index: usize) -> DesignResult<()> {
        let valid = matches!(
            self.commands.get(begin_index),
            Some(PaintCmd::BeginSubtree { .. })
        );
        if !valid {
            return Err(DesignError::Internal(format!(
                "end_subtree: command index {begin_index} is not a BeginSubtree"
            )));
        }
        let next_idx = self.commands.len();
        let end_u32 = u32::try_from(next_idx).map_err(|_| DesignError::LimitExceeded {
            limit: "DISPLAY_LIST_MAX_COMMANDS",
            actual: next_idx as u64,
            max: u64::from(u32::MAX),
        })?;
        self.push_cmd(PaintCmd::EndSubtree)?;
        if let Some(PaintCmd::BeginSubtree { end_index, .. }) = self.commands.get_mut(begin_index) {
            *end_index = end_u32;
        }
        Ok(())
    }

    pub fn push_diagnostic_dedup(&mut self, diag: CapabilityDiagnostic) -> DesignResult<()> {
        if !self.known_diagnostics.insert(&self.diagnostics, &diag) {
            return Ok(());
        }
        let count = self.diagnostics.len();
        let [held, needed] = [count, count + 1].map(DiagnosticIndex::heap_bytes);
        let grown = self.reservation.bytes().saturating_add(needed - held);
        self.reservation.resize(grown)?;
        push_charged(
            &mut self.diagnostics,
            diag,
            &self.budget,
            &mut self.reservation,
        )
    }

    pub fn finish(mut self) -> DisplayList {
        debug_assert!(self.glyph_runs_fit(), "a glyph run lost its commands");
        debug_assert!(self.rounded_rects_fit(), "a rounded rect lost its path");
        let scratch = std::mem::take(&mut self.saved_open_clips);
        let scratch_bytes = slot_bytes::<usize>(scratch.capacity());
        drop(scratch);
        let index_bytes = DiagnosticIndex::heap_bytes(self.diagnostics.len());
        self.known_diagnostics = DiagnosticIndex::default();
        let freed = [
            scratch_bytes,
            index_bytes.checked_sub(DiagnosticIndex::heap_bytes(0)),
            shrink_arena(&mut self.paths),
            shrink_arena(&mut self.gradient_stops),
            shrink_arena(&mut self.booleans),
            shrink_arena(&mut self.commands),
            shrink_arena(&mut self.glyph_runs),
            shrink_arena(&mut self.rounded_rects),
            shrink_arena(&mut self.fading_fills),
            shrink_arena(&mut self.progressive_layer_blurs),
            shrink_arena(&mut self.progressive_bg_blurs),
            shrink_arena(&mut self.texture_layers),
            shrink_arena(&mut self.diagnostics),
        ];
        // Unreachable for a shrink; on failure the larger reservation stays, which is the safe side.
        if let Err(err) = release_freed(&freed, &self.budget, &mut self.reservation) {
            self.diagnostics.push(CapabilityDiagnostic {
                code: "DisplayListReservationNotReleased".to_owned(),
                node_id: None,
                message: format!("display list kept its growth reservation: {err}"),
            });
        }
        DisplayList {
            crop_bounds: self.crop_bounds,
            page_origin: self.page_origin,
            background: self.background,
            underlay: self.underlay,
            is_bicubic: self.is_bicubic,
            paths: self.paths,
            gradient_stops: self.gradient_stops,
            booleans: self.booleans,
            commands: self.commands,
            glyph_runs: self.glyph_runs,
            rounded_rects: self.rounded_rects,
            fading_fills: self.fading_fills,
            progressive_layer_blurs: self.progressive_layer_blurs,
            progressive_bg_blurs: self.progressive_bg_blurs,
            texture_layers: self.texture_layers,
            diagnostics: self.diagnostics,
            budget_guard: ReservationHandle::from_reservation(self.reservation),
        }
    }
}

fn opens_surface(cmd: &PaintCmd) -> bool {
    matches!(
        cmd,
        PaintCmd::PushIsolatedLayer { .. }
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PushMaskGroup { .. }
    )
}

/// The whole pixels of the crop origin. What is left keeps its fraction and sign, so the pixel grid stays put.
fn whole_pixel_origin([x, y, ..]: [f32; 4]) -> [f32; 2] {
    // `+ 0.0` turns a negative zero into a positive one.
    [x, y].map(|v| if v.is_finite() { v.trunc() + 0.0 } else { 0.0 })
}

/// Moves the bounds that were computed in page space to a scene with its origin at `[x, y]`.
fn move_page_bounds(commands: &mut [PaintCmd], [x, y]: [f32; 2]) {
    for cmd in commands {
        if let PaintCmd::BeginSubtree {
            cull_bounds: Some(bounds),
            ..
        }
        | PaintCmd::PushPassThroughLayer {
            roi_scene_bounds: Some(bounds),
            ..
        } = cmd
        {
            let [x0, y0, x1, y1] = *bounds;
            *bounds = [x0 - x, y0 - y, x1 - x, y1 - y];
        }
    }
}

/// Whether the first PNG preset samples images bicubically, which is also what Figma does without a preset.
fn asks_for_bicubic(presets: &[ExportPreset]) -> bool {
    let png = presets.iter().find(|preset| preset.format == "PNG");
    let option = png.and_then(|preset| preset.options.get("useBicubicSampler"));
    !matches!(option, Some(ExportValue::Bool(false)))
}

/// Records relative to the whole-pixel crop origin, because far out on a page `f32` cannot hold the exact
/// position of a glyph. Replay with the `crop_bounds` of the list, not with those passed in.
pub(crate) fn record_node_display_list(
    inputs: RecordInputs<'_>,
    target: &StandaloneTarget<'_>,
    background: Option<ColorRgba>,
    export_scale: Option<f32>,
) -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)> {
    let mut crop_bounds: [f32; 4] = target.crop_bounds.into();
    let mut root_world_ts = target.root_world_ts;
    let origin = whole_pixel_origin(crop_bounds);
    crop_bounds[0] -= origin[0];
    crop_bounds[1] -= origin[1];
    root_world_ts.m02 -= origin[0];
    root_world_ts.m12 -= origin[1];
    let mut ctx = RecordContext::new(inputs, crop_bounds, background)?;
    ctx.set_scene_origin(origin);
    ctx.builder.is_bicubic = asks_for_bicubic(&target.occ.node.export_presets);
    record_scene::record_node_subtree(
        &mut ctx,
        &target.occ.occ_id,
        &target.occ.source_id,
        Transform2D::identity(),
        target.parent_origin,
        Some(root_world_ts),
    )?;
    let node = &target.occ.node;
    if node.kind == NodeKind::Slice {
        let message = "a slice draws nothing itself; an export of it in Figma shows the part of the page below it, which is not drawn here";
        ctx.emit_diag("SliceNotDrawn", node.id.as_str(), message.to_owned())?;
    }
    move_page_bounds(&mut ctx.builder.commands, origin);
    if let Some(underlay) = record_scene::record_underlay(&mut ctx, target, origin, export_scale)? {
        ctx.builder.set_underlay(underlay);
    }
    Ok(ctx.finish_with_diagnostics())
}

/// Records in page space: the crop of a page starts at its outermost node, so no single origin is near all.
pub(crate) fn record_page_display_list(
    inputs: RecordInputs<'_>,
    roots: &[(OccurrenceId, NodeId)],
    crop_bounds: [f32; 4],
    background: Option<ColorRgba>,
) -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)> {
    let mut ctx = RecordContext::new(inputs, crop_bounds, background)?;
    ctx.builder.is_bicubic = true;
    ctx.builder.page_origin = Some([0.0; 2]);
    record_scene::record_children_with_masks(&mut ctx, roots, Transform2D::identity(), None)?;
    Ok(ctx.finish_with_diagnostics())
}

#[cfg(test)]
mod tests;
