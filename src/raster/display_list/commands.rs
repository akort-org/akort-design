use std::sync::Arc;

use super::{BooleanId, InlineImage, NoiseSpec, PathFillRule, PathId};
use crate::ir::{
    BlendMode, BooleanOp, ColorRgba, CornerRadii, ImageFilters, ImageScaleMode, MaskKind,
    StrokeAlign, StrokeCap, StrokeJoin, Transform2D,
};
use crate::raster::exact::glass::GlassParams;
use crate::raster::exact::image_levels::QuarterTurns;
use crate::raster::pattern_picture::PatternCell;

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
