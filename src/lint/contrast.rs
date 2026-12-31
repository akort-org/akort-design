use std::borrow::Cow;
use std::collections::BTreeSet;

use crate::ir::{
    AkDesignDocument, ColorRgba, NodeId, NodeKind, NodeRecord, OccurrenceId, PageMeta, Paint,
    PaintKind, ResolvedView, TextPaintSource, TextRun, TextStyle, VariableValue,
    node_text_paint_source, split_ref,
};
use crate::layout::{materialize_node_bindings, resolve_occurrence_node};

mod area;
mod compose;
mod ink;
mod look;
mod rule;
mod scene;
mod shape;

pub(crate) use rule::{ContrastByOccurrence, ContrastRule, contrast_issues};

pub const WCAG_NORMAL_THRESHOLD: f64 = 4.5;
pub const WCAG_LARGE_THRESHOLD: f64 = 3.0;
/// WCAG 2.1 large text threshold: 18pt = 24.0px at 96dpi.
pub const WCAG_LARGE_FONT_SIZE: f32 = 24.0;
/// WCAG 2.1 large bold text threshold: 14pt = 18.6667px at 96dpi (`font_weight >= 700`).
pub const WCAG_LARGE_BOLD_FONT_SIZE: f32 = 14.0 * 96.0 / 72.0;
pub const WCAG_LARGE_BOLD_WEIGHT: u16 = 700;

const OPAQUE_WHITE: ColorRgba = ColorRgba {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 1.0,
};

pub fn is_large_text(font_size: f32, weight: u16) -> bool {
    font_size >= WCAG_LARGE_FONT_SIZE
        || (font_size >= WCAG_LARGE_BOLD_FONT_SIZE && weight >= WCAG_LARGE_BOLD_WEIGHT)
}

pub fn required_contrast_ratio(font_size: f32, weight: u16) -> f64 {
    if is_large_text(font_size, weight) {
        WCAG_LARGE_THRESHOLD
    } else {
        WCAG_NORMAL_THRESHOLD
    }
}

pub fn srgb_channel_to_linear(channel: f64) -> f64 {
    let c = channel.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub fn relative_luminance(color: ColorRgba) -> f64 {
    0.2126 * srgb_channel_to_linear(f64::from(color.r))
        + 0.7152 * srgb_channel_to_linear(f64::from(color.g))
        + 0.0722 * srgb_channel_to_linear(f64::from(color.b))
}

pub fn composite_over(fg: ColorRgba, bg: ColorRgba) -> ColorRgba {
    let fa = f64::from(fg.a).clamp(0.0, 1.0);
    let ba = f64::from(bg.a).clamp(0.0, 1.0);
    let out_a = fa + ba * (1.0 - fa);
    if out_a <= 0.0 {
        return ColorRgba::new(0.0, 0.0, 0.0, 0.0);
    }
    let inv = 1.0 - fa;
    let r = (f64::from(fg.r) * fa + f64::from(bg.r) * ba * inv) / out_a;
    let g = (f64::from(fg.g) * fa + f64::from(bg.g) * ba * inv) / out_a;
    let b = (f64::from(fg.b) * fa + f64::from(bg.b) * ba * inv) / out_a;
    ColorRgba::new(r as f32, g as f32, b as f32, out_a as f32)
}

pub fn contrast_ratio(fg: ColorRgba, bg: ColorRgba) -> f64 {
    let effective_bg = if bg.a < 1.0 {
        composite_over(bg, OPAQUE_WHITE)
    } else {
        bg
    };
    let effective_fg = if fg.a < 1.0 {
        composite_over(fg, effective_bg)
    } else {
        fg
    };
    let l_fg = relative_luminance(effective_fg);
    let l_bg = relative_luminance(effective_bg);
    let (lighter, darker) = if l_fg >= l_bg {
        (l_fg, l_bg)
    } else {
        (l_bg, l_fg)
    };
    (lighter + 0.05) / (darker + 0.05)
}

pub(crate) fn solid_paint_color(
    paint: &Paint,
    resolved: Option<&ResolvedView>,
) -> Option<ColorRgba> {
    if !paint.visible {
        return None;
    }
    let paint_opacity = paint.opacity.clamp(0.0, 1.0);
    if paint_opacity <= 0.0 {
        return None;
    }
    match &paint.kind {
        PaintKind::Solid { color, token_ref } => {
            let base = token_ref
                .as_deref()
                .and_then(|tok| resolved.and_then(|rv| lookup_token_color(rv, tok)))
                .unwrap_or(*color);
            Some(ColorRgba::new(
                base.r,
                base.g,
                base.b,
                base.a.clamp(0.0, 1.0) * paint_opacity,
            ))
        }
        PaintKind::GradientLinear { .. }
        | PaintKind::GradientRadial { .. }
        | PaintKind::GradientAngular { .. }
        | PaintKind::GradientDiamond { .. }
        | PaintKind::Image { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video { .. }
        | PaintKind::Custom { .. } => None,
    }
}

/// The colour of the token with the alpha of the reference.
fn lookup_token_color(resolved: &ResolvedView, token_ref: &str) -> Option<ColorRgba> {
    let (trimmed, alpha) = split_ref(token_ref.trim()).ok()?;
    let stripped = trimmed
        .strip_prefix('$')
        .or_else(|| trimmed.strip_prefix('@'))
        .unwrap_or(trimmed)
        .trim();
    let normalized = if let Some((col, rest)) = stripped.split_once('/')
        && !col.contains('.')
    {
        format!("{col}.{rest}")
    } else {
        stripped.to_owned()
    };
    let val = resolved
        .tokens
        .values
        .get(trimmed)
        .or_else(|| resolved.tokens.values.get(stripped))
        .or_else(|| resolved.tokens.values.get(&normalized))?;
    match val {
        VariableValue::Color(color) => Some(alpha.map_or(*color, |alpha| alpha.apply(*color))),
        VariableValue::Float(_)
        | VariableValue::String(_)
        | VariableValue::Boolean(_)
        | VariableValue::Alias { .. } => None,
    }
}

fn lookup_binding_color(
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    keys: &[&str],
) -> Option<ColorRgba> {
    let node_bindings = resolved.bindings.node_values.get(occ_id)?;
    for key in keys {
        if let Some(VariableValue::Color(color)) = node_bindings.get(*key) {
            return Some(*color);
        }
    }
    None
}

fn composite_style_fill_layer(resolved: &ResolvedView, occ_id: &OccurrenceId) -> Option<ColorRgba> {
    let styles = resolved.bindings.resolved_styles.get(occ_id)?;
    let mut layer = ColorRgba::new(0.0, 0.0, 0.0, 0.0);
    let mut has_fill = false;
    let ordered = styles
        .get("fill")
        .or_else(|| styles.get("fills"))
        .into_iter()
        .chain(
            styles
                .iter()
                .filter(|(k, _)| k.as_str() != "fill" && k.as_str() != "fills")
                .map(|(_, v)| v),
        );
    for snap in ordered {
        for paint in &snap.paints {
            if let Some(c) = solid_paint_color(paint, Some(resolved)) {
                layer = if has_fill {
                    composite_over(c, layer)
                } else {
                    c
                };
                has_fill = true;
            }
        }
        if has_fill {
            break;
        }
    }
    has_fill.then_some(layer)
}

fn resolve_fill_layer_color(
    occ_id: &OccurrenceId,
    idx: usize,
    fill: &Paint,
    resolved: &ResolvedView,
) -> Option<ColorRgba> {
    if !fill.visible {
        return None;
    }
    let paint_opacity = fill.opacity.clamp(0.0, 1.0);
    if paint_opacity <= 0.0 {
        return None;
    }
    let bracket_key = format!("fills[{idx}].color");
    let dot_key = format!("fills.{idx}.color");
    let bound = if idx == 0 {
        lookup_binding_color(
            resolved,
            occ_id,
            &[
                bracket_key.as_str(),
                dot_key.as_str(),
                "background",
                "bg",
                "fill",
            ],
        )
    } else {
        lookup_binding_color(resolved, occ_id, &[bracket_key.as_str(), dot_key.as_str()])
    };
    if let Some(c) = bound {
        return Some(ColorRgba::new(
            c.r,
            c.g,
            c.b,
            c.a.clamp(0.0, 1.0) * paint_opacity,
        ));
    }
    solid_paint_color(fill, Some(resolved))
}

fn resolve_node_fill_stack(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    resolved: &ResolvedView,
) -> Option<ColorRgba> {
    let mut layer = ColorRgba::new(0.0, 0.0, 0.0, 0.0);
    let mut has_fill = false;
    for (idx, fill) in node.fills.iter().enumerate() {
        if let Some(c) = resolve_fill_layer_color(occ_id, idx, fill, resolved) {
            layer = if has_fill {
                composite_over(c, layer)
            } else {
                c
            };
            has_fill = true;
        }
    }
    if !has_fill && let Some(style_layer) = composite_style_fill_layer(resolved, occ_id) {
        layer = style_layer;
        has_fill = true;
    }
    if !has_fill
        && let Some(bound) = lookup_binding_color(
            resolved,
            occ_id,
            &[
                "background",
                "bg",
                "fill",
                "fills[0].color",
                "fills.0.color",
            ],
        )
    {
        layer = bound;
        has_fill = true;
    }
    has_fill.then_some(layer)
}

fn scale_alpha(color: ColorRgba, factor: f32) -> ColorRgba {
    ColorRgba::new(
        color.r,
        color.g,
        color.b,
        (color.a.clamp(0.0, 1.0) * factor).clamp(0.0, 1.0),
    )
}

/// `None` when no page states a background, so what lies behind the root is unknown.
fn page_backdrop(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    root_source_id: &NodeId,
) -> Option<ColorRgba> {
    let background = |page: &PageMeta| {
        let token = page.background_token.as_deref();
        token
            .and_then(|token| lookup_token_color(resolved, token))
            .or(page.background)
    };
    let own = doc
        .pages
        .iter()
        .filter(|page| page.id == *root_source_id || page.root_children.contains(root_source_id))
        .find_map(background);
    let only = || match doc.pages.as_slice() {
        [page] => background(page),
        _ => None,
    };
    own.or_else(only).map(|bg| {
        if bg.a < 1.0 {
            composite_over(bg, OPAQUE_WHITE)
        } else {
            bg
        }
    })
}

fn parent_step<'a>(
    cur_occ: &OccurrenceId,
    cur_source: &NodeId,
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
) -> Option<(OccurrenceId, &'a NodeId, &'a NodeRecord)> {
    if let Some(inst) = resolved.instances.get(cur_occ)
        && let Some(parent_occ) = &inst.parent
        && let Some(parent_inst) = resolved.instances.get(parent_occ)
    {
        return Some((
            parent_occ.clone(),
            &parent_inst.source_node_id,
            &parent_inst.effective_node,
        ));
    }
    let parent_id = doc.nodes.get(cur_source)?.parent.as_ref()?;
    let parent_occ = OccurrenceId::new(parent_id.as_str());
    if let Some(parent_inst) = resolved.instances.get(&parent_occ) {
        return Some((
            parent_occ,
            &parent_inst.source_node_id,
            &parent_inst.effective_node,
        ));
    }
    let parent_node = doc.nodes.get(parent_id)?;
    Some((parent_occ, parent_id, parent_node))
}

fn collect_ancestors_and_backdrop<'a>(
    occ_id: &OccurrenceId,
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
) -> (Vec<(OccurrenceId, &'a NodeRecord)>, Option<ColorRgba>) {
    let mut visited = BTreeSet::new();
    visited.insert(occ_id.clone());

    let mut cur_occ = occ_id.clone();
    let mut cur_source: &NodeId = match resolved.instances.get(occ_id) {
        Some(inst) => &inst.source_node_id,
        None => {
            return (
                Vec::new(),
                page_backdrop(doc, resolved, &NodeId::new(occ_id.as_str())),
            );
        }
    };

    let mut ancestors: Vec<(OccurrenceId, &NodeRecord)> = Vec::new();
    let mut root_source = cur_source;
    while let Some((parent_occ, parent_source, parent_node)) =
        parent_step(&cur_occ, cur_source, doc, resolved)
    {
        if !visited.insert(parent_occ.clone()) {
            break;
        }
        ancestors.push((parent_occ.clone(), parent_node));
        root_source = parent_source;
        cur_occ = parent_occ;
        cur_source = parent_source;
    }

    (ancestors, page_backdrop(doc, resolved, root_source))
}

/// `node` as the renderers draw it, with the tokens and shared styles of its occurrence applied.
fn drawn_node<'a>(
    occ_id: &OccurrenceId,
    node: &'a NodeRecord,
    resolved: &ResolvedView,
) -> Cow<'a, NodeRecord> {
    let inst = resolved.instances.get(occ_id);
    materialize_node_bindings(node, occ_id, inst.map(|own| &own.source_node_id), resolved)
}

#[cfg(test)]
thread_local! {
    static DRAWN_OPACITY_EVALS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The opacity that a layer is drawn with, zero for a hidden one.
fn drawn_opacity(occ_id: &OccurrenceId, node: &NodeRecord, resolved: &ResolvedView) -> f32 {
    #[cfg(test)]
    DRAWN_OPACITY_EVALS.with(|count| count.set(count.get() + 1));
    let drawn = drawn_node(occ_id, node, resolved);
    if drawn.visible {
        drawn.opacity.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

pub fn has_visible_ancestor_chain(
    occ_id: &OccurrenceId,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> bool {
    let (ancestors, _) = collect_ancestors_and_backdrop(occ_id, doc, resolved);
    ancestors
        .iter()
        .all(|(occ, node)| drawn_opacity(occ, node, resolved) > 0.0)
}

/// Text of a component definition that paints nothing behind it: only an instance knows its backdrop.
fn is_unknown_backdrop(
    ancestors: &[(OccurrenceId, &NodeRecord)],
    page_bg: Option<ColorRgba>,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> bool {
    let outermost = ancestors
        .iter()
        .rev()
        .find(|(_, node)| !matches!(node.kind, NodeKind::Document | NodeKind::Canvas));
    page_bg.is_none()
        && outermost.is_some_and(|(_, node)| {
            matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet)
        })
        && !ancestors
            .iter()
            .any(|(occ, node)| paints_backdrop(occ, node, doc, resolved))
}

/// Whether the renderers draw any fill of this node without building its child list.
fn paints_backdrop(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> bool {
    let Some(drawn) = resolve_occurrence_node(doc, resolved, occ_id, &node.id) else {
        return true;
    };
    let token_alpha = |token: &Option<String>| {
        let color = token
            .as_deref()
            .and_then(|t| lookup_token_color(resolved, t));
        color.map_or(0.0, |color| color.a)
    };
    // The renderers draw the asset of an image node that states no fills.
    let is_bare_image =
        drawn.kind == NodeKind::Image && drawn.fills.is_empty() && drawn.image_asset.is_some();
    is_bare_image
        || drawn.fills.iter().any(|paint| {
            let inked = match &paint.kind {
                PaintKind::Solid { color, token_ref } => {
                    color.a > 0.0 || token_alpha(token_ref) > 0.0
                }
                kind if !kind.stops().is_empty() => kind
                    .stops()
                    .iter()
                    .any(|stop| stop.color.a > 0.0 || token_alpha(&stop.token_ref) > 0.0),
                _ => true,
            };
            paint.visible && paint.opacity > 0.0 && inked
        })
}

/// The colour of a text and of its background as its ancestors alone give them; the lint also sees the layers beside them.
pub fn resolve_effective_text_pair(
    occ_id: &OccurrenceId,
    text_fg: ColorRgba,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> (ColorRgba, ColorRgba) {
    let (ancestors, page_bg) = collect_ancestors_and_backdrop(occ_id, doc, resolved);
    let page_bg = page_bg.unwrap_or(OPAQUE_WHITE);
    let mut fg_layer = text_fg;
    let mut bg_layer = ColorRgba::new(0.0, 0.0, 0.0, 0.0);

    // Composite innermost-to-outermost to match isolated group opacity rendering.
    for (anc_occ, anc_node) in &ancestors {
        let op = drawn_opacity(anc_occ, anc_node, resolved);
        if let Some(fill) = resolve_node_fill_stack(anc_occ, anc_node, resolved) {
            fg_layer = composite_over(fg_layer, fill);
            bg_layer = composite_over(bg_layer, fill);
        }
        fg_layer = scale_alpha(fg_layer, op);
        bg_layer = scale_alpha(bg_layer, op);
    }

    (
        composite_over(fg_layer, page_bg),
        composite_over(bg_layer, page_bg),
    )
}

/// The background that the ancestors alone give; the lint also sees the layers beside them.
pub fn resolve_effective_background(
    occ_id: &OccurrenceId,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> ColorRgba {
    let (ancestors, page_bg) = collect_ancestors_and_backdrop(occ_id, doc, resolved);
    let page_bg = page_bg.unwrap_or(OPAQUE_WHITE);
    let mut bg_layer = ColorRgba::new(0.0, 0.0, 0.0, 0.0);

    for (anc_occ, anc_node) in &ancestors {
        let op = drawn_opacity(anc_occ, anc_node, resolved);
        if let Some(fill) = resolve_node_fill_stack(anc_occ, anc_node, resolved) {
            bg_layer = composite_over(bg_layer, fill);
        }
        bg_layer = scale_alpha(bg_layer, op);
    }

    composite_over(bg_layer, page_bg)
}

/// Text node as the renderers paint it, with occurrence bindings and shared styles applied.
struct PaintedText<'a> {
    node: Cow<'a, NodeRecord>,
    resolved: &'a ResolvedView,
}

impl<'a> PaintedText<'a> {
    fn new(occ_id: &OccurrenceId, node: &'a NodeRecord, resolved: &'a ResolvedView) -> Self {
        Self {
            node: drawn_node(occ_id, node, resolved),
            resolved,
        }
    }

    /// Materialized colours already hold their mode-specific token value; only a node without
    /// bindings still needs the global token table.
    fn token_view(&self) -> Option<&'a ResolvedView> {
        matches!(self.node, Cow::Borrowed(_)).then_some(self.resolved)
    }

    fn style_color(&self, style: &TextStyle) -> Option<ColorRgba> {
        self.color_with_token(style.color, style.color_token.as_deref())
    }

    fn color_with_token(&self, color: Option<ColorRgba>, token: Option<&str>) -> Option<ColorRgba> {
        let lookup = |view: &ResolvedView| token.and_then(|token| lookup_token_color(view, token));
        self.token_view()
            .and_then(lookup)
            .or(color)
            .or_else(|| lookup(self.resolved))
    }

    /// `None` when the node paint is hidden or its visible colour is not a solid.
    fn node_color(&self) -> Option<ColorRgba> {
        match node_text_paint_source(&self.node) {
            TextPaintSource::Fills(paints) | TextPaintSource::FillStyle { paints, .. } => {
                flatten_solid_fills(paints, self.token_view())
            }
            TextPaintSource::Color(color) => Some(color),
            TextPaintSource::ColorWithToken { color, token } => {
                self.color_with_token(Some(color), Some(token))
            }
            // The renderers paint an unresolved token black, like text without any paint.
            TextPaintSource::FillToken(token) | TextPaintSource::ColorToken(token) => {
                Some(self.color_with_token(None, Some(token)).unwrap_or_default())
            }
            TextPaintSource::NoFill => None,
            TextPaintSource::StyleRef(_) | TextPaintSource::DefaultBlack => {
                Some(ColorRgba::default())
            }
        }
    }

    /// A span whose colour equals the default style inherits the node paint.
    fn run_color(&self, run_idx: usize, run: &TextRun) -> Option<ColorRgba> {
        let text = self.node.text.as_ref();
        let run_style = text
            .and_then(|text| text.runs.get(run_idx))
            .map_or(&run.style, |run| &run.style);
        let default_color = text.and_then(|text| self.style_color(&text.default_style));
        self.style_color(run_style)
            .filter(|own| default_color != Some(*own))
            .or_else(|| self.node_color())
    }

    fn with_node_opacity(&self, color: ColorRgba) -> Option<ColorRgba> {
        let opacity = self.node.opacity.clamp(0.0, 1.0);
        (opacity > 0.0).then(|| scale_alpha(color, opacity))
    }
}

/// Why a text with a visible paint has no single colour, such as a gradient; `None` where it has one or shows nothing.
fn unknown_text_paint(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    resolved: &ResolvedView,
) -> Option<&'static str> {
    let painted = PaintedText::new(occ_id, node, resolved);
    let TextPaintSource::Fills(paints) = node_text_paint_source(&painted.node) else {
        return None;
    };
    if painted.node.opacity <= 0.0 || painted.node_color().is_some() {
        return None;
    }
    let mut shown = paints.iter().rev().filter(|p| p.visible && p.opacity > 0.0);
    shown.find_map(|paint| match &paint.kind {
        PaintKind::Solid { .. } => None,
        kind => Some(look::unknown_paint(kind).unwrap_or("gradient")),
    })
}

/// Composites visible fills bottom to top; a non-solid layer makes the result unknown until an
/// opaque solid covers it.
fn flatten_solid_fills(paints: &[Paint], token_view: Option<&ResolvedView>) -> Option<ColorRgba> {
    let mut layer = Some(ColorRgba::new(0.0, 0.0, 0.0, 0.0));
    let mut has_visible = false;
    for paint in paints
        .iter()
        .filter(|paint| paint.visible && paint.opacity > 0.0)
    {
        has_visible = true;
        layer = solid_paint_color(paint, token_view).and_then(|color| match layer {
            Some(below) => Some(composite_over(color, below)),
            None => (color.a >= 1.0).then_some(color),
        });
    }
    layer.filter(|_| has_visible)
}

pub fn resolve_text_foreground(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    resolved: &ResolvedView,
) -> Option<ColorRgba> {
    let painted = PaintedText::new(occ_id, node, resolved);
    painted.with_node_opacity(painted.node_color()?)
}

pub fn resolve_run_foreground(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    run_idx: usize,
    run: &TextRun,
    resolved: &ResolvedView,
) -> Option<ColorRgba> {
    let painted = PaintedText::new(occ_id, node, resolved);
    painted.with_node_opacity(painted.run_color(run_idx, run)?)
}

#[cfg(test)]
mod tests;
