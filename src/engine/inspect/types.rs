//! Public request and report types for [`crate::engine::DesignEngine::inspect_at`].

use std::num::NonZeroUsize;

use serde::{Deserialize, Serialize};

use crate::engine::{ListCacheStatus, RenderRequest};
use crate::ir::{
    BlendMode, CapabilityDiagnostic, CompiledFigArtifact, ComponentRef, NodeDetails, NodeId,
    NodeKind, OccurrenceId, ResolvedRenderBackend, Transform2D,
};
use crate::raster::display_list::ClipKind;

const DEFAULT_PAD_PX: u32 = 24;

fn default_pad_px() -> u32 {
    DEFAULT_PAD_PX
}

/// How many covering nodes [`crate::engine::DesignEngine::inspect_at`] returns from front to back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InspectDepth {
    /// Every node covering the point, from front to back.
    All,
    /// At most the given number of frontmost covering nodes.
    Front(NonZeroUsize),
}

impl Default for InspectDepth {
    fn default() -> Self {
        Self::Front(NonZeroUsize::MIN)
    }
}

/// Parameters for [`crate::engine::DesignEngine::inspect_at`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectRequest {
    /// Horizontal position in units of the target, from the upper left corner of its picture.
    pub x: f32,
    /// Vertical position in units of the target, from the upper left corner of its picture.
    pub y: f32,
    /// How many covering nodes to return from front to back (defaults to `Front(1)`).
    #[serde(default)]
    pub depth: InspectDepth,
    /// Pixels around the point included in [`InspectReport::context`] (defaults to `24`).
    #[serde(default = "default_pad_px")]
    pub pad_px: u32,
    /// Render parameters shared with [`crate::engine::DesignEngine::render`].
    #[serde(default)]
    pub render: RenderRequest,
}

impl Default for InspectRequest {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            depth: InspectDepth::default(),
            pad_px: DEFAULT_PAD_PX,
            render: RenderRequest::default(),
        }
    }
}

/// Complete report returned by [`crate::engine::DesignEngine::inspect_at`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InspectReport {
    /// Workspace-relative file path passed to [`crate::engine::DesignEngine::inspect_at`].
    pub file: String,
    /// Optional target node or page ID passed to [`crate::engine::DesignEngine::inspect_at`].
    pub node_id: Option<String>,
    /// Requested point `[x, y]` in units of the target.
    pub point: [f32; 2],
    /// Output pixel `[px, py]` sampled in the rendered picture.
    pub pixel: [u32; 2],
    /// Full rendered picture dimensions `[width, height]` in pixels.
    pub picture_size: [u32; 2],
    /// Effective scale applied after `max_edge` clamping.
    pub scale_applied: f32,
    /// Composited pixel color at [`Self::pixel`], straight RGBA8 (not premultiplied).
    pub rgba: [u8; 4],
    /// Nodes covering [`Self::pixel`], ordered from front to back.
    pub hits: Vec<InspectHit>,
    /// `true` if additional covering nodes exist behind [`Self::hits`].
    pub has_more: bool,
    /// Cropped PNG around [`Self::pixel`] from the composited picture.
    pub context: InspectPicture,
    /// Concrete backend that drew the composited picture.
    pub backend_used: ResolvedRenderBackend,
    /// Compiled or source `.fig` artifact metadata associated with the render.
    pub artifact: CompiledFigArtifact,
    /// What the display-list cache did for the underlying render.
    pub list_cache: ListCacheStatus,
    /// Deduplicated render, cache, and inspection diagnostics.
    pub diagnostics: Vec<CapabilityDiagnostic>,
}

/// One covering node reported in [`InspectReport::hits`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InspectHit {
    /// Source node ID of this hit.
    pub node_id: NodeId,
    /// Expanded scene occurrence ID of this hit.
    pub occurrence_id: OccurrenceId,
    /// Resolved properties, paints, strokes, effects, typography, tokens, styles, component, and source span.
    #[serde(flatten)]
    pub details: NodeDetails,
    /// Bounding box on the page, `[x0, y0, x1, y1]`.
    pub world_bounds: [f32; 4],
    /// Un-transformed local box `[0, 0, width, height]`.
    pub local_bounds: [f32; 4],
    /// Affine transform from [`Self::local_bounds`] to page space.
    pub world_transform: Transform2D,
    /// Product of this node's opacity and all ancestor opacities inside the picture.
    pub effective_opacity: f32,
    /// Enclosing clips and masks applied to this node, from outermost to innermost.
    pub clips: Vec<InspectClip>,
    /// Nearest enclosing component instance around this node, or the node itself if it is an instance.
    pub instance: Option<InstanceOrigin>,
    /// Ancestor chain from the page inwards, including ancestors outside a standalone target.
    pub ancestors: Vec<InspectAncestor>,
    /// Isolated element picture cut to its non-transparent box, or `None` if invisible, past 64 pictures, or an inlined child.
    pub element: Option<InspectPicture>,
}

/// One clip or mask scope restricting an [`InspectHit`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectClip {
    /// Whether this scope is a normal clip, inverted clip, or mask.
    pub kind: ClipKind,
    /// Occurrence ID of the clipping node or the masking layer, when recorded.
    pub owner: Option<OccurrenceId>,
}

/// Enclosing component instance identity for an [`InspectHit`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstanceOrigin {
    /// Occurrence ID of the instance node.
    pub occurrence_id: OccurrenceId,
    /// Component definition referenced by the instance, when available in the recorded picture.
    pub component: Option<ComponentRef>,
}

/// One ancestor entry in [`InspectHit::ancestors`], ordered from the page inwards.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InspectAncestor {
    /// Source node or page ID of the ancestor.
    pub node_id: NodeId,
    /// Expanded occurrence ID (`None` for the page).
    pub occurrence_id: Option<OccurrenceId>,
    /// Display name of the ancestor node or page.
    pub name: String,
    /// Kind of the ancestor node (`NodeKind::Canvas` for a page).
    pub kind: NodeKind,
    /// Ancestor opacity when recorded inside the picture (`None` outside the target or for the page).
    pub opacity: Option<f32>,
    /// Ancestor blend mode when recorded inside the picture (`None` outside the target or for the page).
    pub blend_mode: Option<BlendMode>,
}

/// A cropped deterministic PNG image returned inside [`InspectReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectPicture {
    /// Upper-left pixel coordinate `[x, y]` of this crop within the full rendered picture.
    pub origin_px: [u32; 2],
    /// Crop dimensions `[width, height]` in pixels.
    pub size: [u32; 2],
    /// Deterministic RGBA8 PNG bytes; omitted from JSON serialization.
    #[serde(skip)]
    pub png_bytes: Vec<u8>,
}
