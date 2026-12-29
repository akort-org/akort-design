mod backdrop;
mod builder;
mod charge;
pub(crate) mod codec;
mod commands;
mod constant_paint;
mod copy;
mod details;
mod direct_images;
mod effect_source;
#[cfg(test)]
mod effect_source_tests;
mod fading_fills;
mod inline_image;
pub mod live;
mod noise;
#[cfg(test)]
mod origin_tests;
pub mod path_data;
mod progressive;
mod provenance;
pub(crate) mod record_boolean;
pub(crate) mod record_ctx;
mod record_entry;
pub(crate) mod record_fills;
pub(crate) mod record_icons;
pub(crate) mod record_pattern;
pub(crate) mod record_scene;
mod record_silhouette;
pub(crate) mod record_strokes;
pub(crate) mod record_text;
mod rounded_rects;

pub(in crate::raster) use backdrop::{Backdrop, Cut, Reach};
pub use builder::DisplayListBuilder;
pub use commands::{
    BgBlurSpec, BooleanExpr, GlassSpec, PackedGradientStop, PaintCmd, ResolvedPaint, StopRange,
    StrokeSpec,
};
pub(crate) use constant_paint::straight_color;
pub(crate) use copy::{Isolated, Probe, ProbeOutcome};
pub use effect_source::EffectSource;
pub(in crate::raster) use fading_fills::FadingFill;
pub use inline_image::InlineImage;
pub use noise::{NoiseSpec, TextureSpec};
pub use path_data::{
    BooleanId, PathData, PathFillRule, PathId, PathVerb, inset_fill_path_for_opaque_inside_stroke,
};
pub use progressive::ProgressiveBlurSpec;
pub use provenance::{
    ClipKind, ClipOwner, ClipScope, ClipScopeId, NodeProvenance, NodesLost, ProvenanceId,
};
pub(crate) use provenance::{MAX_FRAME_METADATA_BYTES, NodeNotes};
pub(crate) use record_ctx::{RecordContext, RecordInputs};
use record_entry::move_page_bounds;
#[cfg(test)]
use record_entry::whole_pixel_origin;
pub(crate) use record_entry::{
    record_node_display_list, record_node_frame, record_page_display_list, record_page_frame,
};
pub(crate) use record_strokes::{
    ExpandedStroke, StrokeAlignClip, build_skia_stroke_from_spec, expand_stroke_path_for_scale,
};
pub use record_text::GlyphRun;
pub use rounded_rects::RoundedOutline;

use crate::ir::{CapabilityDiagnostic, ColorRgba};
use crate::limits::ReservationHandle;
#[cfg(test)]
use crate::{
    error::{DesignError, DesignResult},
    ir::{BlendMode, BooleanOp, CornerRadii, StrokeAlign, StrokeCap, StrokeJoin, Transform2D},
    limits::RequestMemoryBudget,
};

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
    /// Scene-space anchor of each `BOOLEAN_OPERATION` so operands keep sub-ULP offsets relative to the Boolean.
    boolean_anchors: Vec<(BooleanId, [f32; 2])>,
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
    /// Whether recording it asked for an installed emoji font.
    uses_emoji_fonts: bool,
    nodes: provenance::ListNodes,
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

    pub fn boolean_anchor(&self, id: BooleanId) -> Option<[f32; 2]> {
        let at = self
            .boolean_anchors
            .binary_search_by_key(&id.0, |(bid, _)| bid.0)
            .ok()?;
        Some(self.boolean_anchors[at].1)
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

#[cfg(test)]
mod tests;
