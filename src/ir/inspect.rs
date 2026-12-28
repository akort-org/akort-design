//! What a recorded picture says about the nodes it draws, as typed data for inspection.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::ir::{
    BlendMode, ColorRgba, CornerRadii, ImageScaleMode, LetterSpacing, LineHeight, NodeId, NodeKind,
    OccurrenceId, SourceSpan, StrokeAlign, StrokeCap, StrokeJoin, TextAlign, TextAlignVertical,
    Transform2D,
};

/// One node as it was drawn, with all bindings, styles and overrides resolved.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct NodeDetails {
    pub name: String,
    pub kind: NodeKind,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub clips_content: bool,
    pub corner_radii: CornerRadii,
    pub corner_smoothing: f32,
    pub fills: Vec<PaintDetails>,
    pub strokes: Vec<StrokeDetails>,
    pub effects: Vec<EffectDetails>,
    pub typography: Option<TypographyDetails>,
    /// From a field to its token; paints are `fills[0]` and `strokes[0]`.
    pub tokens: BTreeMap<String, String>,
    /// From a slot to its shared style.
    pub styles: BTreeMap<String, String>,
    /// Of an instance.
    pub component: Option<ComponentRef>,
    pub source: Option<SourceSpan>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PaintDetails {
    pub visible: bool,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub kind: PaintKindDetails,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum PaintKindDetails {
    Solid {
        color: ColorRgba,
        token: Option<String>,
    },
    Gradient {
        shape: GradientShape,
        stops: Vec<StopDetails>,
        transform: Transform2D,
    },
    Image {
        asset: String,
        scale_mode: ImageScaleMode,
    },
    Video {
        poster: Option<String>,
    },
    Pattern,
    Custom {
        name: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum GradientShape {
    Linear,
    Radial,
    Angular,
    Diamond,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StopDetails {
    pub position: f32,
    pub color: ColorRgba,
    pub token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StrokeDetails {
    pub paint: PaintDetails,
    pub weight: f32,
    pub align: StrokeAlign,
    pub cap: StrokeCap,
    pub join: StrokeJoin,
    pub dash_pattern: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EffectDetails {
    pub visible: bool,
    pub blend_mode: BlendMode,
    pub kind: EffectKindDetails,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum EffectKindDetails {
    DropShadow {
        color: ColorRgba,
        offset: [f32; 2],
        radius: f32,
        spread: f32,
    },
    InnerShadow {
        color: ColorRgba,
        offset: [f32; 2],
        radius: f32,
        spread: f32,
    },
    LayerBlur {
        radius: f32,
    },
    BackgroundBlur {
        radius: f32,
    },
    Other {
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypographyDetails {
    pub text: String,
    pub family: String,
    pub style: String,
    pub weight: u16,
    pub italic: bool,
    pub size: f32,
    pub line_height: LineHeight,
    pub letter_spacing: LetterSpacing,
    pub align: TextAlign,
    pub align_vertical: TextAlignVertical,
    pub color: Option<ColorRgba>,
    pub run_count: usize,
}

/// The component that an instance shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ComponentRef {
    pub id: NodeId,
    pub name: String,
}

/// What lies around the target of a picture: its page, or an ancestor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NodeCrumb {
    pub node_id: NodeId,
    /// `None` for a page.
    pub occurrence_id: Option<OccurrenceId>,
    pub name: String,
    pub kind: NodeKind,
}

fn sum(parts: impl IntoIterator<Item = usize>) -> usize {
    parts.into_iter().fold(0, usize::saturating_add)
}

fn slots<T>(items: &Vec<T>) -> usize {
    items.capacity().saturating_mul(size_of::<T>())
}

fn text(value: Option<&String>) -> usize {
    value.map_or(0, String::capacity)
}

/// An upper bound: every node of a B-tree but the root holds 5 to 11 entries.
fn map_bytes(map: &BTreeMap<String, String>) -> usize {
    const NODE: usize = 11 * size_of::<(String, String)>() + 14 * size_of::<usize>();
    let nodes = if map.is_empty() { 0 } else { map.len() / 5 + 1 };
    let texts = map
        .iter()
        .map(|(key, value)| key.capacity() + value.capacity());
    sum(texts).saturating_add(nodes.saturating_mul(NODE))
}

impl PaintDetails {
    fn heap_bytes(&self) -> usize {
        match &self.kind {
            PaintKindDetails::Solid { token, .. } => text(token.as_ref()),
            PaintKindDetails::Gradient { stops, .. } => {
                let tokens = stops.iter().map(|stop| text(stop.token.as_ref()));
                sum(tokens).saturating_add(slots(stops))
            }
            PaintKindDetails::Image { asset, .. } => asset.capacity(),
            PaintKindDetails::Video { poster } => text(poster.as_ref()),
            PaintKindDetails::Pattern => 0,
            PaintKindDetails::Custom { name } => name.capacity(),
        }
    }
}

impl StrokeDetails {
    fn heap_bytes(&self) -> usize {
        self.paint.heap_bytes() + slots(&self.dash_pattern)
    }
}

impl EffectDetails {
    fn heap_bytes(&self) -> usize {
        match &self.kind {
            EffectKindDetails::Other { name } => name.capacity(),
            EffectKindDetails::DropShadow { .. }
            | EffectKindDetails::InnerShadow { .. }
            | EffectKindDetails::LayerBlur { .. }
            | EffectKindDetails::BackgroundBlur { .. } => 0,
        }
    }
}

impl NodeDetails {
    /// Heap memory behind the record, without the record itself.
    pub(crate) fn heap_bytes(&self) -> usize {
        let typography = self.typography.as_ref();
        let component = self.component.as_ref();
        sum([
            self.name.capacity(),
            slots(&self.fills),
            sum(self.fills.iter().map(PaintDetails::heap_bytes)),
            slots(&self.strokes),
            sum(self.strokes.iter().map(StrokeDetails::heap_bytes)),
            slots(&self.effects),
            sum(self.effects.iter().map(EffectDetails::heap_bytes)),
            typography.map_or(0, |t| {
                t.text.capacity() + t.family.capacity() + t.style.capacity()
            }),
            map_bytes(&self.tokens),
            map_bytes(&self.styles),
            component.map_or(0, |c| c.id.capacity() + c.name.capacity()),
            self.source.as_ref().map_or(0, |span| span.file.capacity()),
        ])
    }
}
