pub mod path_data;
pub(crate) mod record_boolean;
pub(crate) mod record_ctx;
pub(crate) mod record_icons;
pub(crate) mod record_scene;
pub(crate) mod record_strokes;
pub(crate) mod record_text;

pub use path_data::{
    BooleanId, PathData, PathFillRule, PathId, PathVerb,
    inset_fill_path_data_for_opaque_inside_stroke, inset_fill_path_for_opaque_inside_stroke,
};
pub(crate) use record_ctx::{RecordContext, RecordInputs};
pub(crate) use record_strokes::{ExpandedStroke, StrokeAlignClip, expand_stroke_path_for_scale};

use std::mem::size_of;

use tiny_skia::Path;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BlendMode, BooleanOp, CapabilityDiagnostic, ColorRgba, CornerRadii, ImageFilters,
    ImageScaleMode, MaskKind, NodeId, OccurrenceId, StrokeAlign, StrokeCap, StrokeJoin,
    Transform2D,
};
use crate::limits::{MemoryReservation, RequestMemoryBudget, ReservationHandle};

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
    pub dash_offset: f32,
    pub dashed_rrect: Option<(CornerRadii, f32)>,
    pub open_shape: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedPaint {
    Solid(ColorRgba),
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
        filters: Option<ImageFilters>,
        is_video_poster: bool,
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
    Boolean(BooleanId),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BgBlurSpec {
    pub path: PathId,
    pub fill_rule: PathFillRule,
    pub transform: Transform2D,
    pub radius: f32,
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
        layer_blur_radius: Option<f32>,
        max_bg_blur_radius: f32,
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
    DropShadow {
        source: EffectSource,
        color: ColorRgba,
        offset: [f32; 2],
        radius: f32,
        spread: f32,
        show_behind_node: bool,
        blend_mode: BlendMode,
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
}

#[derive(Debug)]
pub struct DisplayList {
    pub crop_bounds: [f32; 4],
    pub background: Option<ColorRgba>,
    pub paths: Vec<PathData>,
    pub gradient_stops: Vec<PackedGradientStop>,
    pub booleans: Vec<BooleanExpr>,
    pub commands: Vec<PaintCmd>,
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

    pub fn reserved_bytes(&self) -> usize {
        self.budget_guard.reserved_bytes()
    }
}

#[derive(Debug)]
pub struct DisplayListBuilder {
    crop_bounds: [f32; 4],
    background: Option<ColorRgba>,
    paths: Vec<PathData>,
    gradient_stops: Vec<PackedGradientStop>,
    booleans: Vec<BooleanExpr>,
    commands: Vec<PaintCmd>,
    diagnostics: Vec<CapabilityDiagnostic>,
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
            background,
            paths: Vec::new(),
            gradient_stops: Vec::new(),
            booleans: Vec::new(),
            commands: Vec::new(),
            diagnostics: Vec::new(),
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

    pub fn diagnostics(&self) -> &[CapabilityDiagnostic] {
        &self.diagnostics
    }

    pub fn push_path(&mut self, path: PathData) -> DesignResult<PathId> {
        let raw_id = u32::try_from(self.paths.len()).map_err(|_| DesignError::LimitExceeded {
            limit: "DISPLAY_LIST_MAX_PATHS",
            actual: self.paths.len() as u64,
            max: u64::from(u32::MAX),
        })?;
        let bytes = size_of::<PathData>()
            .checked_add(path.estimated_bytes())
            .ok_or_else(|| self.budget_overflow_err())?;
        self.try_charge(bytes)?;
        self.paths.push(path);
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
        let bytes = stops
            .len()
            .checked_mul(size_of::<PackedGradientStop>())
            .ok_or_else(|| self.budget_overflow_err())?;
        self.try_charge(bytes)?;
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
        let bytes = boolean_expr_bytes(&expr).ok_or_else(|| self.budget_overflow_err())?;
        self.try_charge(bytes)?;
        self.booleans.push(expr);
        Ok(BooleanId(raw_id))
    }

    pub fn push_cmd(&mut self, cmd: PaintCmd) -> DesignResult<usize> {
        let bytes = paint_cmd_bytes(&cmd).ok_or_else(|| self.budget_overflow_err())?;
        self.try_charge(bytes)?;
        let idx = self.commands.len();
        self.commands.push(cmd);
        Ok(idx)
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
        if self.diagnostics.iter().any(|existing| {
            existing.code == diag.code
                && existing.node_id == diag.node_id
                && existing.message == diag.message
        }) {
            return Ok(());
        }
        let bytes = size_of::<CapabilityDiagnostic>()
            .checked_add(diag.code.len())
            .and_then(|n| n.checked_add(diag.message.len()))
            .and_then(|n| n.checked_add(diag.node_id.as_deref().map_or(0, str::len)))
            .ok_or_else(|| self.budget_overflow_err())?;
        self.try_charge(bytes)?;
        self.diagnostics.push(diag);
        Ok(())
    }

    pub fn finish(self) -> DisplayList {
        DisplayList {
            crop_bounds: self.crop_bounds,
            background: self.background,
            paths: self.paths,
            gradient_stops: self.gradient_stops,
            booleans: self.booleans,
            commands: self.commands,
            diagnostics: self.diagnostics,
            budget_guard: ReservationHandle::from_reservation(self.reservation),
        }
    }

    fn try_charge(&mut self, bytes: usize) -> DesignResult<()> {
        if bytes == 0 {
            return Ok(());
        }
        let next = self
            .reservation
            .bytes()
            .checked_add(bytes)
            .ok_or_else(|| self.budget_overflow_err())?;
        self.reservation.resize(next)
    }

    fn budget_overflow_err(&self) -> DesignError {
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: self.budget.limit_bytes() as u64,
        }
    }
}

fn boolean_expr_bytes(expr: &BooleanExpr) -> Option<usize> {
    let mut total = 0_usize;
    let mut stack = vec![expr];
    while let Some(node) = stack.pop() {
        total = total.checked_add(size_of::<BooleanExpr>())?;
        if let BooleanExpr::Combine { children, .. } = node {
            for child in children {
                stack.push(child);
            }
        }
    }
    Some(total)
}

fn resolved_paint_heap_bytes(paint: &ResolvedPaint) -> Option<usize> {
    match paint {
        ResolvedPaint::Image {
            asset_hash,
            node_id,
            ..
        } => asset_hash.len().checked_add(node_id.len()),
        ResolvedPaint::Solid(_)
        | ResolvedPaint::LinearGradient { .. }
        | ResolvedPaint::RadialGradient { .. }
        | ResolvedPaint::AngularGradient { .. }
        | ResolvedPaint::DiamondGradient { .. } => Some(0),
    }
}

fn paint_cmd_bytes(cmd: &PaintCmd) -> Option<usize> {
    let extra = match cmd {
        PaintCmd::FillPath { paint, .. }
        | PaintCmd::FillBoolean { paint, .. }
        | PaintCmd::StrokeBoolean { paint, .. } => resolved_paint_heap_bytes(paint)?,
        PaintCmd::StrokePath { stroke, paint, .. } => stroke
            .dash_pattern
            .len()
            .checked_mul(size_of::<f32>())?
            .checked_add(resolved_paint_heap_bytes(paint)?)?,
        PaintCmd::PushIsolatedLayer { bg_blurs, .. } => {
            bg_blurs.len().checked_mul(size_of::<BgBlurSpec>())?
        }
        PaintCmd::DrawSvgIcon { tinted_svg, .. } => tinted_svg.len(),
        PaintCmd::BeginSubtree { .. }
        | PaintCmd::EndSubtree
        | PaintCmd::PushClip { .. }
        | PaintCmd::PopClip
        | PaintCmd::PopIsolatedLayer
        | PaintCmd::PushPassThroughLayer { .. }
        | PaintCmd::PopPassThroughLayer
        | PaintCmd::PushMaskGroup { .. }
        | PaintCmd::BeginMaskContent
        | PaintCmd::PopMaskGroup
        | PaintCmd::BackgroundBlur { .. }
        | PaintCmd::DropShadow { .. }
        | PaintCmd::InnerShadow { .. } => 0,
    };
    size_of::<PaintCmd>().checked_add(extra)
}

pub(crate) fn record_node_display_list(
    inputs: RecordInputs<'_>,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
    root_world_ts: Transform2D,
    parent_origin: Option<(f32, f32)>,
    crop_bounds: [f32; 4],
    background: Option<ColorRgba>,
) -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)> {
    let mut ctx = RecordContext::new(inputs, crop_bounds, background)?;
    record_scene::record_node_subtree(
        &mut ctx,
        occ_id,
        source_id,
        Transform2D::identity(),
        parent_origin,
        Some(root_world_ts),
    )?;
    Ok(ctx.finish_with_diagnostics())
}

pub(crate) fn record_page_display_list(
    inputs: RecordInputs<'_>,
    roots: &[(OccurrenceId, NodeId)],
    crop_bounds: [f32; 4],
    background: Option<ColorRgba>,
) -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)> {
    let mut ctx = RecordContext::new(inputs, crop_bounds, background)?;
    record_scene::record_children_with_masks(&mut ctx, roots, Transform2D::identity(), None)?;
    Ok(ctx.finish_with_diagnostics())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::{PathBuilder, Rect};

    #[test]
    fn builder_stores_paths_stops_booleans_commands_and_releases_budget() {
        let budget = RequestMemoryBudget::new(1024 * 1024);
        let mut builder = DisplayListBuilder::new(
            [0.0, 0.0, 200.0, 100.0],
            Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            budget.clone(),
        )
        .unwrap();
        assert_eq!(builder.budget().limit_bytes(), 1024 * 1024);
        assert_eq!(builder.reserved_bytes(), 0);

        let rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 40.0, 20.0).unwrap());
        let p0 = builder.push_tiny_skia_path(&rect).unwrap();
        let p1 = builder
            .push_path(PathData::from_tiny_skia_path(&rect))
            .unwrap();
        assert_eq!(p0, PathId(0));
        assert_eq!(p1, PathId(1));

        let range = builder
            .push_stops(vec![
                PackedGradientStop {
                    position: 1.5,
                    color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
                },
                PackedGradientStop {
                    position: f32::NAN,
                    color: ColorRgba::new(0.0, 0.0, 1.0, 1.0),
                },
                PackedGradientStop {
                    position: -0.25,
                    color: ColorRgba::new(0.0, 1.0, 0.0, 1.0),
                },
                PackedGradientStop {
                    position: 0.4,
                    color: ColorRgba::new(0.5, 0.5, 0.5, 1.0),
                },
            ])
            .unwrap();
        assert_eq!(range, StopRange { start: 0, len: 4 });

        let bool_expr = BooleanExpr::Combine {
            op: BooleanOp::Subtract,
            children: vec![
                BooleanExpr::Leaf {
                    path: p0,
                    fill_rule: PathFillRule::NonZero,
                    transform: Transform2D::identity(),
                },
                BooleanExpr::Leaf {
                    path: p1,
                    fill_rule: PathFillRule::EvenOdd,
                    transform: Transform2D::identity(),
                },
            ],
        };
        let bool_id = builder.push_boolean(bool_expr.clone()).unwrap();
        assert_eq!(bool_id, BooleanId(0));

        let begin = builder.begin_subtree(Some([0.0, 0.0, 40.0, 20.0])).unwrap();
        assert_eq!(begin, 0);
        builder
            .push_cmd(PaintCmd::StrokePath {
                path: p0,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                node_size: [40.0, 20.0],
                stroke: StrokeSpec {
                    weight: 2.0,
                    align: StrokeAlign::Center,
                    cap: StrokeCap::Round,
                    join: StrokeJoin::Miter,
                    miter_limit: 4.0,
                    dash_pattern: vec![4.0, 2.0],
                    dash_offset: 1.0,
                    dashed_rrect: Some((CornerRadii::uniform(4.0), 0.6)),
                    open_shape: false,
                },
                paint: ResolvedPaint::LinearGradient {
                    stops: range,
                    transform: Transform2D::identity(),
                },
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            })
            .unwrap();
        builder
            .push_cmd(PaintCmd::FillBoolean {
                bool_id,
                transform: Transform2D::identity(),
                node_size: [40.0, 20.0],
                paint: ResolvedPaint::Solid(ColorRgba::new(0.2, 0.4, 0.6, 1.0)),
                blend_mode: BlendMode::Normal,
                opacity: 0.9,
            })
            .unwrap();
        builder.end_subtree(begin).unwrap();

        let diag = CapabilityDiagnostic {
            code: "test.warn".to_owned(),
            node_id: Some("n1".to_owned()),
            message: "sample".to_owned(),
        };
        builder.push_diagnostic_dedup(diag.clone()).unwrap();
        let reserved_before_dup = builder.reserved_bytes();
        builder.push_diagnostic_dedup(diag).unwrap();
        assert_eq!(builder.reserved_bytes(), reserved_before_dup);

        let reserved = builder.reserved_bytes();
        assert!(reserved > 0);
        assert_eq!(budget.current_bytes(), reserved);

        let dl = builder.finish();
        assert_eq!(dl.reserved_bytes(), reserved);
        assert_eq!(dl.diagnostics.len(), 1);
        assert!(dl.path(p0).is_some());
        assert!(dl.path(PathId(99)).is_none());
        assert_eq!(dl.boolean(bool_id), Some(&bool_expr));
        assert!(dl.boolean(BooleanId(99)).is_none());
        assert_eq!(
            dl.stops(range)
                .iter()
                .map(|s| s.position)
                .collect::<Vec<_>>(),
            vec![0.0, 0.0, 0.4, 1.0]
        );
        assert_eq!(
            dl.commands.first(),
            Some(&PaintCmd::BeginSubtree {
                cull_bounds: Some([0.0, 0.0, 40.0, 20.0]),
                end_index: 3,
            })
        );
        assert_eq!(dl.commands.get(3), Some(&PaintCmd::EndSubtree));

        drop(dl);
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn end_subtree_rejects_invalid_index() {
        let mut builder =
            DisplayListBuilder::new([0.0; 4], None, RequestMemoryBudget::new(64 * 1024)).unwrap();
        assert!(builder.end_subtree(0).is_err());
        let idx = builder.push_cmd(PaintCmd::PopClip).unwrap();
        assert!(builder.end_subtree(idx).is_err());
    }

    #[test]
    fn builder_enforces_budget_limit() {
        let budget = RequestMemoryBudget::new(size_of::<PathData>());
        let mut builder = DisplayListBuilder::new([0.0; 4], None, budget.clone()).unwrap();
        let err = builder
            .push_path(PathData {
                verbs: vec![PathVerb::MoveTo],
                points: vec![[1.0, 2.0]],
                bounds: [1.0, 2.0, 1.0, 2.0],
            })
            .unwrap_err();
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            }
        ));
        assert_eq!(builder.paths.len(), 0);
        assert_eq!(builder.reserved_bytes(), 0);
        drop(builder);
        assert_eq!(budget.current_bytes(), 0);
    }
}
