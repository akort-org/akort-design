//! What one layer paints by itself, as the renderers draw it.

use std::rc::Rc;

use crate::ir::{
    BlendMode, ColorRgba, EffectKind, GradientInterpolation, MaskKind, NodeKind, NodeRecord, Paint,
    PaintKind, ProgressiveBlur, ResolvedView, Stroke, StrokeAlign, Transform2D,
};
use crate::layout::ResolvedOccurrence;
use crate::raster::corner_radii::{clamp_corner_radii, radii_arr};

use super::compose::{Group, Item, Source};
use super::ink::InkArea;
use super::scene::Place;
use super::shape::{Convex, Edges, Shape, world_edges};
use super::{lookup_token_color, resolve_run_foreground, resolve_text_foreground, scale_alpha};

/// A stroke or an overlap thinner than this does not change how a text reads.
pub(super) const SLIVER: f32 = 2.0;
/// Colours that a gradient takes between two stops, besides the stops.
const STEPS_BETWEEN_STOPS: u8 = 4;
const MAX_GRADIENT_COLORS: usize = 48;

const BLEND_MODE: &str = "blend mode";
const EFFECT: &str = "effect";
const LAYER_BLUR: &str = "layer blur";

/// A layer without its children.
#[derive(Debug, Clone)]
pub(super) struct Look {
    pub is_visible: bool,
    pub opacity: f32,
    pub spoiled: Option<&'static str>,
    /// The outline that cuts the children.
    pub clip: Option<Shape>,
    pub draws_children: bool,
    pub under_children: Vec<Item>,
    pub over_children: Vec<Item>,
    /// What the layer leaves of its next siblings if it is a mask; `None` where that is no plain outline.
    pub mask: Option<Shape>,
}

/// The outline of a node in its own space and on the page.
enum Body {
    Convex {
        world: Transform2D,
        size: [f32; 2],
        radii: Option<[f32; 4]>,
    },
    Vague(Edges),
}

impl Body {
    fn of(node: &NodeRecord, place: &Place) -> Self {
        let (world, [w, h]) = (place.world, place.size);
        let size = [w, h];
        match node.kind {
            NodeKind::Frame
            | NodeKind::Section
            | NodeKind::Rectangle
            | NodeKind::RoundedRectangle
            | NodeKind::Component
            | NodeKind::ComponentSet
            | NodeKind::Instance
            | NodeKind::Image => Self::Convex {
                world,
                size,
                radii: Some(radii_arr(clamp_corner_radii(w, h, node.corner_radii))),
            },
            NodeKind::Ellipse if node.ellipse_arc.is_none() => Self::Convex {
                world,
                size,
                radii: None,
            },
            _ => Self::Vague(world_edges(world, [0.0, 0.0, w, h])),
        }
    }

    /// The outline with its sides moved inwards by `[top, right, bottom, left]`.
    fn inset(&self, [top, right, bottom, left]: [f32; 4]) -> Option<Convex> {
        let Self::Convex { world, size, radii } = self else {
            return None;
        };
        let local = [left, top, size[0] - right, size[1] - bottom];
        match radii {
            Some(radii) => {
                let least = top.min(right).min(bottom).min(left).max(0.0);
                Convex::rounded(*world, local, radii.map(|r| (r - least).max(0.0)))
            }
            None => Convex::ellipse(*world, local),
        }
    }

    /// `None` for a collapsed box.
    fn shape(&self) -> Option<Shape> {
        match self {
            Self::Convex { .. } => self.inset([0.0; 4]).map(Shape::Convex),
            Self::Vague(edges) => Some(Shape::Vague(*edges)),
        }
    }

    /// The edges on the page with the sides moved outwards by `[top, right, bottom, left]`.
    fn outset(&self, [top, right, bottom, left]: [f32; 4]) -> Edges {
        match self {
            Self::Convex { world, size, .. } => {
                world_edges(*world, [-left, -top, size[0] + right, size[1] + bottom])
            }
            Self::Vague([x0, y0, x1, y1]) => [x0 - left, y0 - top, x1 + right, y1 + bottom],
        }
    }
}

pub(super) const fn is_plain(mode: BlendMode) -> bool {
    matches!(mode, BlendMode::Normal | BlendMode::PassThrough)
}

/// Why the colour of a paint is not known; `None` for a solid and for a gradient whose colours can be listed.
pub(super) const fn unknown_paint(kind: &PaintKind) -> Option<&'static str> {
    match kind {
        PaintKind::Image { .. } => Some("image"),
        PaintKind::Video { .. } => Some("video"),
        PaintKind::Pattern { .. } => Some("pattern"),
        PaintKind::Custom { .. } => Some("custom paint"),
        _ => None,
    }
}

fn blend_reason(mode: BlendMode) -> Option<&'static str> {
    (!is_plain(mode)).then_some(BLEND_MODE)
}

/// The colours of a paint, `None` where it draws nothing. `tokens` is set for a node whose token colours are not filled in.
fn paint_source(paint: &Paint, tokens: Option<&ResolvedView>) -> Option<Source> {
    if !paint.visible || paint.opacity <= 0.0 {
        return None;
    }
    if let Some(reason) = unknown_paint(&paint.kind) {
        return Some(Source::Unknown(reason));
    }
    let resolved = |color: ColorRgba, token: &Option<String>| {
        let bound = tokens
            .zip(token.as_deref())
            .and_then(|(view, token)| lookup_token_color(view, token));
        scale_alpha(bound.unwrap_or(color), paint.opacity)
    };
    let colors: Vec<ColorRgba> = if let PaintKind::Solid { color, token_ref } = &paint.kind {
        vec![resolved(*color, token_ref)]
    } else {
        let mut stops: Vec<(f32, ColorRgba)> = paint
            .kind
            .stops()
            .iter()
            .map(|stop| (stop.position, resolved(stop.color, &stop.token_ref)))
            .collect();
        stops.sort_by(|a, b| a.0.total_cmp(&b.0));
        let is_uniform = stops.windows(2).all(|pair| pair[0].1 == pair[1].1);
        let is_direct = paint
            .kind
            .interpolation()
            .is_none_or(|mix| mix == GradientInterpolation::default());
        if stops.iter().all(|stop| stop.1.a <= 0.0) {
            return None;
        }
        if is_uniform {
            vec![stops[0].1]
        } else if is_direct && stops.len() * usize::from(STEPS_BETWEEN_STOPS) <= MAX_GRADIENT_COLORS
        {
            gradient_colors(&stops)
        } else {
            return Some(Source::Unknown("gradient"));
        }
    };
    if colors.iter().all(|color| color.a <= 0.0) {
        return None;
    }
    Some(
        blend_reason(paint.blend_mode)
            .map_or_else(|| Source::Colors(colors.into()), Source::Unknown),
    )
}

fn gradient_colors(stops: &[(f32, ColorRgba)]) -> Vec<ColorRgba> {
    let mut colors: Vec<ColorRgba> = stops.last().map(|stop| stop.1).into_iter().collect();
    for pair in stops.windows(2) {
        let (from, to) = (pair[0].1, pair[1].1);
        colors.extend((0..STEPS_BETWEEN_STOPS).map(|step| {
            let part = f32::from(step) / f32::from(STEPS_BETWEEN_STOPS);
            let mix = |a: f32, b: f32| a + (b - a) * part;
            ColorRgba::new(
                mix(from.r, to.r),
                mix(from.g, to.g),
                mix(from.b, to.b),
                mix(from.a, to.a),
            )
        }));
    }
    colors
}

fn covered_by(cover: Shape, layer: usize, items: Vec<Item>) -> Item {
    Item::Group(Group {
        layer,
        opacity: 1.0,
        spoiled: None,
        cover,
        items,
    })
}

/// How far a stroke reaches out of and into the outline, by side.
fn stroke_reach(node: &NodeRecord, stroke: &Stroke) -> [[f32; 4]; 2] {
    let sides = node
        .stroke_weights
        .as_ref()
        .map_or([stroke.weight; 4], |s| [s.top, s.right, s.bottom, s.left]);
    let part = match stroke.align {
        StrokeAlign::Inside if node.kind != NodeKind::Line => 0.0,
        StrokeAlign::Inside | StrokeAlign::Center => 0.5,
        StrokeAlign::Outside => 1.0,
    };
    [
        sides.map(|w| w.max(0.0) * part),
        sides.map(|w| w.max(0.0) * (1.0 - part)),
    ]
}

/// What the effects of a layer do to the colours around it.
#[derive(Default)]
struct Effects {
    behind: Option<&'static str>,
    in_front: Option<&'static str>,
    spoiled: Option<&'static str>,
}

impl Effects {
    fn of(node: &NodeRecord) -> Self {
        let mut out = Self::default();
        for effect in node.effects.iter().filter(|effect| effect.visible) {
            match &effect.kind {
                EffectKind::BackgroundBlur { radius } if *radius > 0.0 => {
                    out.behind = Some("background blur");
                }
                EffectKind::LayerBlur { radius } if *radius > 0.0 => {
                    out.spoiled = Some(LAYER_BLUR);
                }
                EffectKind::Exotic { kind, .. } if kind == "GLASS" => out.behind = Some("glass"),
                kind @ EffectKind::Exotic { .. } => match ProgressiveBlur::of(kind) {
                    Some(blur) if blur.is_background => out.behind = Some("background blur"),
                    Some(_) => out.spoiled = Some(LAYER_BLUR),
                    None => out.in_front = Some(EFFECT),
                },
                _ => {}
            }
        }
        out
    }
}

impl Look {
    /// A layer whose node is missing, which makes every color it touches unknown.
    pub(super) fn unresolved(layer: usize) -> Self {
        let source = Source::Unknown("layer that does not resolve");
        Self {
            is_visible: true,
            opacity: 1.0,
            spoiled: None,
            clip: None,
            draws_children: true,
            under_children: vec![Item::Paint { source, layer }],
            over_children: Vec::new(),
            mask: None,
        }
    }

    /// `tokens` as in [`paint_source`].
    pub(super) fn of(
        occ: &ResolvedOccurrence<'_>,
        layer: usize,
        place: &Place,
        resolved: &ResolvedView,
        tokens: Option<&ResolvedView>,
    ) -> Self {
        let node = occ.node.as_ref();
        let effects = Effects::of(node);
        let mut look = Self {
            is_visible: node.visible && node.opacity > 0.0 && node.kind != NodeKind::Slice,
            opacity: node.opacity.clamp(0.0, 1.0),
            spoiled: blend_reason(node.blend_mode).or(effects.spoiled),
            clip: None,
            draws_children: node.kind != NodeKind::BooleanOperation,
            under_children: Vec::new(),
            over_children: Vec::new(),
            mask: None,
        };
        let body = Body::of(node, place);
        let Some(shape) = body.shape().filter(|_| look.is_visible) else {
            return look;
        };
        look.clip = node.clips_content.then(|| shape.clone());
        if matches!(node.kind, NodeKind::Text | NodeKind::TextPath) {
            look.paint_text(occ, layer, place, resolved);
            return look;
        }
        if matches!(
            node.kind,
            NodeKind::Document | NodeKind::Canvas | NodeKind::Group
        ) {
            return look;
        }

        let mut fills: Vec<Item> = Vec::new();
        if let Some(reason) = effects.behind {
            let source = Source::Unknown(reason);
            fills.push(Item::Paint { source, layer });
        }
        let sources = node
            .fills
            .iter()
            .filter_map(|fill| paint_source(fill, tokens));
        fills.extend(sources.map(|source| Item::Paint { source, layer }));
        let is_bare_image =
            node.kind == NodeKind::Image && node.fills.is_empty() && node.image_asset.is_some();
        let unknown = if is_bare_image {
            Some("image")
        } else if node.kind == NodeKind::Icon && fills.is_empty() {
            Some("icon")
        } else {
            None
        };
        if let Some(source) = unknown.map(Source::Unknown) {
            fills.push(Item::Paint { source, layer });
        }
        look.mask = plain_mask(node, &fills, &shape);
        if !fills.is_empty() {
            look.cast_shadows(node, layer, &body);
        }
        if let Some(reason) = effects.in_front {
            let source = Source::Unknown(reason);
            fills.push(Item::Paint { source, layer });
        }
        if !fills.is_empty() {
            look.under_children.push(covered_by(shape, layer, fills));
        }
        look.stroke(node, layer, &body, tokens);
        look
    }

    /// The look with its fills behind all of the content and without its edges, for a view without layout.
    pub(super) fn filling_everything(&self) -> Self {
        let fills = self.under_children.iter().filter_map(|item| match item {
            Item::Group(group) if !matches!(group.cover, Shape::Ring { .. }) => {
                Some(Item::Group(Group {
                    cover: Shape::Everywhere,
                    ..group.clone()
                }))
            }
            _ => None,
        });
        Self {
            under_children: fills.collect(),
            over_children: Vec::new(),
            ..self.clone()
        }
    }

    fn cast_shadows(&mut self, node: &NodeRecord, layer: usize, body: &Body) {
        for effect in node.effects.iter().filter(|effect| effect.visible) {
            let soft = |color: ColorRgba| Source::Colors([color, scale_alpha(color, 0.5)].into());
            let blend = blend_reason(effect.blend_mode).map(Source::Unknown);
            match effect.kind {
                EffectKind::DropShadow {
                    color,
                    offset_x,
                    offset_y,
                    radius,
                    spread,
                    show_shadow_behind_node,
                } if color.a > 0.0 => {
                    let reach = radius + spread;
                    let grown = [
                        reach - offset_y,
                        reach + offset_x,
                        reach + offset_y,
                        reach - offset_x,
                    ];
                    let open = body.inset([0.0; 4]).filter(|_| !show_shadow_behind_node);
                    let outer = body.outset(grown);
                    let source = blend.unwrap_or_else(|| soft(color));
                    let paint = Item::Paint { source, layer };
                    let cover = Shape::Ring { outer, open };
                    self.under_children
                        .push(covered_by(cover, layer, vec![paint]));
                }
                EffectKind::InnerShadow {
                    color,
                    offset_x,
                    offset_y,
                    radius,
                    spread,
                } if color.a > 0.0 => {
                    let reach = radius + spread;
                    let open = body.inset([
                        (reach + offset_y).max(0.0),
                        (reach - offset_x).max(0.0),
                        (reach - offset_y).max(0.0),
                        (reach + offset_x).max(0.0),
                    ]);
                    let outer = body.outset([0.0; 4]);
                    let source = blend.unwrap_or_else(|| soft(color));
                    let paint = Item::Paint { source, layer };
                    let cover = Shape::Ring { outer, open };
                    self.over_children
                        .push(covered_by(cover, layer, vec![paint]));
                }
                _ => {}
            }
        }
    }

    fn stroke(
        &mut self,
        node: &NodeRecord,
        layer: usize,
        body: &Body,
        tokens: Option<&ResolvedView>,
    ) {
        for stroke in &node.strokes {
            let [out, into] = stroke_reach(node, stroke);
            let is_thin = (0..4).all(|side| out[side] + into[side] < SLIVER);
            let Some(source) = paint_source(&stroke.paint, tokens).filter(|_| !is_thin) else {
                continue;
            };
            let outer = body.outset(out);
            let open = body.inset(into);
            let cover = Shape::Ring { outer, open };
            let paint = Item::Paint { source, layer };
            self.over_children
                .push(covered_by(cover, layer, vec![paint]));
        }
    }

    /// Letters leave most of their area open, so each colour only may be there.
    fn paint_text(
        &mut self,
        occ: &ResolvedOccurrence<'_>,
        layer: usize,
        place: &Place,
        resolved: &ResolvedView,
    ) {
        let node = occ.node.as_ref();
        let Some(text) = node.text.as_ref().filter(|t| !t.content.trim().is_empty()) else {
            return;
        };
        let runs = text.runs.iter().enumerate();
        // The opacity of the node is applied to the whole layer.
        let opaque = NodeRecord {
            opacity: 1.0,
            ..node.clone()
        };
        let mut colors: Vec<ColorRgba> = runs
            .filter_map(|(at, run)| resolve_run_foreground(&occ.occ_id, &opaque, at, run, resolved))
            .chain(resolve_text_foreground(&occ.occ_id, &opaque, resolved))
            .collect();
        colors.dedup();
        let source = if colors.is_empty() {
            let mut fills = node.fills.iter().filter(|p| p.visible && p.opacity > 0.0);
            let Some(paint) = fills.next_back() else {
                return;
            };
            Source::Unknown(unknown_paint(&paint.kind).unwrap_or("gradient"))
        } else {
            Source::Colors(colors.into())
        };
        let area = InkArea::of(text, place.size, None);
        let cover = Shape::Vague(world_edges(place.world, area.outer));
        let paint = Item::Paint { source, layer };
        self.under_children
            .push(covered_by(cover, layer, vec![paint]));
    }
}

/// The outline a mask cuts with, if one opaque colour or the outline alone decides.
fn plain_mask(node: &NodeRecord, fills: &[Item], shape: &Shape) -> Option<Shape> {
    if !node.is_mask || node.effects.iter().any(|effect| effect.visible) {
        return None;
    }
    let is_plain = match node.mask_kind.unwrap_or(MaskKind::Alpha) {
        MaskKind::Vector => node.strokes.is_empty() && !fills.is_empty(),
        MaskKind::Alpha => {
            let is_opaque = |item: &Item| {
                matches!(item, Item::Paint { source: Source::Colors(colors), .. }
                    if colors.iter().all(|color| color.a >= 1.0))
            };
            node.opacity >= 1.0 && node.children.is_empty() && fills.iter().any(is_opaque)
        }
        MaskKind::Luminance => false,
    };
    is_plain.then(|| shape.clone())
}

/// The colours of the judged text as one item.
pub(super) fn ink_item(colors: &[ColorRgba]) -> Item {
    Item::Ink(Rc::from(colors))
}
