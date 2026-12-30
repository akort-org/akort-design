use std::borrow::Cow;
use std::collections::BTreeSet;

use crate::ir::{
    AkDesignDocument, ColorRgba, NodeId, NodeKind, NodeRecord, OccurrenceId, PageMeta, Paint,
    PaintKind, ResolvedView, TextPaintSource, TextRun, TextStyle, VariableValue,
    node_text_paint_source, split_ref,
};
use crate::layout::{materialize_node_bindings, resolve_occurrence};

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

pub fn has_visible_ancestor_chain(
    occ_id: &OccurrenceId,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> bool {
    let (ancestors, _) = collect_ancestors_and_backdrop(occ_id, doc, resolved);
    ancestors
        .iter()
        .all(|(_, anc_node)| anc_node.visible && anc_node.opacity > 0.0)
}

/// Text of a component definition that paints nothing behind it: only an instance knows its backdrop.
pub(crate) fn has_unknown_backdrop(
    occ_id: &OccurrenceId,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> bool {
    let (ancestors, page_bg) = collect_ancestors_and_backdrop(occ_id, doc, resolved);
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

/// Whether the renderers draw any fill of this node. Unlike `resolve_node_fill_stack` this counts
/// every kind of paint and takes the opacity they use, where a bound colour's alpha replaces it.
fn paints_backdrop(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> bool {
    let Some(drawn) = resolve_occurrence(doc, resolved, occ_id, &node.id) else {
        return true;
    };
    let token_alpha = |token: &Option<String>| {
        let color = token
            .as_deref()
            .and_then(|t| lookup_token_color(resolved, t));
        color.map_or(0.0, |color| color.a)
    };
    // The renderers draw the asset of an image node that states no fills.
    let is_bare_image = drawn.node.kind == NodeKind::Image
        && drawn.node.fills.is_empty()
        && drawn.node.image_asset.is_some();
    is_bare_image
        || drawn.node.fills.iter().any(|paint| {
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
        let op = if anc_node.visible {
            anc_node.opacity.clamp(0.0, 1.0)
        } else {
            0.0
        };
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

pub fn resolve_effective_background(
    occ_id: &OccurrenceId,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> ColorRgba {
    let (ancestors, page_bg) = collect_ancestors_and_backdrop(occ_id, doc, resolved);
    let page_bg = page_bg.unwrap_or(OPAQUE_WHITE);
    let mut bg_layer = ColorRgba::new(0.0, 0.0, 0.0, 0.0);

    for (anc_occ, anc_node) in &ancestors {
        let op = if anc_node.visible {
            anc_node.opacity.clamp(0.0, 1.0)
        } else {
            0.0
        };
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
        let source_id = resolved
            .instances
            .get(occ_id)
            .map(|inst| &inst.source_node_id);
        Self {
            node: materialize_node_bindings(node, occ_id, source_id, resolved),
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
mod tests {
    use super::*;
    use crate::ir::{
        BlendMode, ExpandedInstance, FontSpec, LintSeverity, PageMeta, TextData, TextStyle,
    };
    use crate::lint::rules::LintConfig;
    use crate::lint::{RULE_WCAG_CONTRAST, lint_view};

    fn make_doc_with_white_page() -> (AkDesignDocument, ResolvedView) {
        let mut doc = AkDesignDocument {
            name: "contrast-test".to_owned(),
            version: 1,
            pages: vec![PageMeta {
                id: NodeId::new("page-1"),
                name: "Main".to_owned(),
                background: Some(OPAQUE_WHITE),
                background_token: None,
                root_children: Vec::new(),
            }],
            ..AkDesignDocument::default()
        };
        let mut resolved = ResolvedView::default();
        let page = NodeRecord {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            kind: NodeKind::Canvas,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut resolved, page, None);
        (doc, resolved)
    }

    fn insert_node(
        doc: &mut AkDesignDocument,
        resolved: &mut ResolvedView,
        node: NodeRecord,
        parent: Option<&str>,
    ) {
        let id = node.id.clone();
        let occ = OccurrenceId::new(id.as_str());
        let mut stored = node;
        stored.parent = parent.map(NodeId::new);
        if let Some(pid) = parent {
            doc.nodes
                .get_mut(&NodeId::new(pid))
                .expect("parent in doc")
                .children
                .push(id.clone());
            resolved
                .instances
                .get_mut(&OccurrenceId::new(pid))
                .expect("parent in resolved")
                .children
                .push(occ.clone());
        }
        let inst = ExpandedInstance {
            occurrence_id: occ.clone(),
            source_node_id: id.clone(),
            component_id: stored.component_id.clone(),
            parent: parent.map(OccurrenceId::new),
            children: Vec::new(),
            effective_node: stored.clone(),
        };
        doc.nodes.insert(id, stored);
        resolved.instances.insert(occ, inst);
    }

    fn make_text(id: &str, color: ColorRgba) -> NodeRecord {
        NodeRecord {
            id: NodeId::new(id),
            name: id.to_owned(),
            kind: NodeKind::Text,
            width: 120.0,
            height: 24.0,
            text: Some(TextData {
                content: "Hello".to_owned(),
                default_style: TextStyle {
                    font: FontSpec {
                        family: "Inter".to_owned(),
                        style: "Regular".to_owned(),
                        weight: 400,
                        italic: false,
                    },
                    font_size: 14.0,
                    color: Some(color),
                    ..TextStyle::default()
                },
                ..TextData::default()
            }),
            ..NodeRecord::default()
        }
    }

    fn solid_paint(color: ColorRgba) -> Paint {
        Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color,
                token_ref: None,
            },
        }
    }

    #[test]
    fn foreground_follows_the_painted_source() {
        let black = ColorRgba::new(0.0, 0.0, 0.0, 1.0);
        let grey = ColorRgba::new(0.9, 0.9, 0.9, 1.0);
        let occ = OccurrenceId::new("t");
        let resolved = ResolvedView::default();
        let run = |color| TextRun {
            start: 0,
            end: 5,
            style: TextStyle {
                color: Some(color),
                ..TextStyle::default()
            },
        };

        let mut node = make_text("t", black);
        node.fills = vec![solid_paint(grey)];
        assert_eq!(resolve_text_foreground(&occ, &node, &resolved), Some(grey));
        let inherited = resolve_run_foreground(&occ, &node, 0, &run(black), &resolved);
        assert_eq!(inherited, Some(grey));
        let own = resolve_run_foreground(&occ, &node, 0, &run(OPAQUE_WHITE), &resolved);
        assert_eq!(own, Some(OPAQUE_WHITE));

        node.fills[0].visible = false;
        assert_eq!(resolve_text_foreground(&occ, &node, &resolved), None);
        node.fills.clear();
        assert_eq!(resolve_text_foreground(&occ, &node, &resolved), Some(black));
    }

    #[test]
    fn fillless_low_opacity_group_dims_text_and_fails_wcag() {
        let (mut doc, mut resolved) = make_doc_with_white_page();
        let group = NodeRecord {
            id: NodeId::new("faded-group"),
            name: "FadedGroup".to_owned(),
            kind: NodeKind::Group,
            opacity: 0.1,
            width: 200.0,
            height: 60.0,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut resolved, group, Some("page-1"));
        let text = make_text("faded-text", ColorRgba::new(0.0, 0.0, 0.0, 1.0));
        insert_node(&mut doc, &mut resolved, text, Some("faded-group"));

        let occ = OccurrenceId::new("faded-text");
        let node = &resolved.instances.get(&occ).expect("text").effective_node;
        let fg = resolve_text_foreground(&occ, node, &resolved).expect("fg");
        let (eff_fg, eff_bg) = resolve_effective_text_pair(&occ, fg, &doc, &resolved);
        assert!((eff_fg.r - 0.9).abs() < 1e-3 && (eff_fg.a - 1.0).abs() < 1e-4);
        assert!((eff_bg.r - 1.0).abs() < 1e-4 && (eff_bg.a - 1.0).abs() < 1e-4);
        let ratio = contrast_ratio(eff_fg, eff_bg);
        assert!(ratio < WCAG_NORMAL_THRESHOLD, "expected < 4.5, got {ratio}");

        let report = lint_view(&doc, &resolved, None, &LintConfig::default());
        assert!(report.issues.iter().any(|i| {
            i.rule == RULE_WCAG_CONTRAST
                && i.severity == LintSeverity::Error
                && i.node_id.as_deref() == Some("faded-text")
        }));
    }

    #[test]
    fn filled_low_opacity_group_composites_before_group_alpha() {
        let (mut doc, mut resolved) = make_doc_with_white_page();
        let panel = NodeRecord {
            id: NodeId::new("faded-panel"),
            name: "FadedPanel".to_owned(),
            kind: NodeKind::Frame,
            opacity: 0.1,
            fills: vec![solid_paint(ColorRgba::new(0.0, 0.0, 0.0, 1.0))],
            width: 200.0,
            height: 60.0,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut resolved, panel, Some("page-1"));
        let text = make_text("white-on-faded", ColorRgba::new(1.0, 1.0, 1.0, 1.0));
        insert_node(&mut doc, &mut resolved, text, Some("faded-panel"));

        let occ = OccurrenceId::new("white-on-faded");
        let node = &resolved.instances.get(&occ).expect("text").effective_node;
        let fg = resolve_text_foreground(&occ, node, &resolved).expect("fg");
        let (eff_fg, eff_bg) = resolve_effective_text_pair(&occ, fg, &doc, &resolved);
        assert!((eff_fg.r - 1.0).abs() < 1e-4 && (eff_fg.a - 1.0).abs() < 1e-4);
        assert!((eff_bg.r - 0.9).abs() < 1e-3 && (eff_bg.a - 1.0).abs() < 1e-4);
        let ratio = contrast_ratio(eff_fg, eff_bg);
        assert!(ratio < WCAG_NORMAL_THRESHOLD, "expected < 4.5, got {ratio}");

        let report = lint_view(&doc, &resolved, None, &LintConfig::default());
        assert!(report.issues.iter().any(|i| {
            i.rule == RULE_WCAG_CONTRAST
                && i.severity == LintSeverity::Error
                && i.node_id.as_deref() == Some("white-on-faded")
        }));
    }

    #[test]
    fn opaque_fillless_group_preserves_full_contrast() {
        let (mut doc, mut resolved) = make_doc_with_white_page();
        let group = NodeRecord {
            id: NodeId::new("opaque-group"),
            name: "OpaqueGroup".to_owned(),
            kind: NodeKind::Group,
            opacity: 1.0,
            width: 200.0,
            height: 60.0,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut resolved, group, Some("page-1"));
        let text = make_text("crisp-text", ColorRgba::new(0.0, 0.0, 0.0, 1.0));
        insert_node(&mut doc, &mut resolved, text, Some("opaque-group"));

        let occ = OccurrenceId::new("crisp-text");
        let node = &resolved.instances.get(&occ).expect("text").effective_node;
        let fg = resolve_text_foreground(&occ, node, &resolved).expect("fg");
        let (eff_fg, eff_bg) = resolve_effective_text_pair(&occ, fg, &doc, &resolved);
        let ratio = contrast_ratio(eff_fg, eff_bg);
        assert!((ratio - 21.0).abs() < 1e-3, "expected 21.0, got {ratio}");

        let report = lint_view(&doc, &resolved, None, &LintConfig::default());
        assert!(!report.issues.iter().any(|i| {
            i.rule == RULE_WCAG_CONTRAST && i.node_id.as_deref() == Some("crisp-text")
        }));
    }

    #[test]
    fn nested_fillless_groups_and_hidden_ancestors() {
        let (mut doc, mut resolved) = make_doc_with_white_page();
        let outer = NodeRecord {
            id: NodeId::new("outer"),
            name: "Outer".to_owned(),
            kind: NodeKind::Group,
            opacity: 0.5,
            width: 200.0,
            height: 60.0,
            ..NodeRecord::default()
        };
        let inner = NodeRecord {
            id: NodeId::new("inner"),
            name: "Inner".to_owned(),
            kind: NodeKind::Group,
            opacity: 0.5,
            width: 200.0,
            height: 60.0,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut resolved, outer, Some("page-1"));
        insert_node(&mut doc, &mut resolved, inner, Some("outer"));
        insert_node(
            &mut doc,
            &mut resolved,
            make_text("nested-text", ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
            Some("inner"),
        );

        let occ = OccurrenceId::new("nested-text");
        let node = &resolved.instances.get(&occ).expect("text").effective_node;
        let fg = resolve_text_foreground(&occ, node, &resolved).expect("fg");
        let (eff_fg, eff_bg) = resolve_effective_text_pair(&occ, fg, &doc, &resolved);
        assert!((eff_fg.r - 0.75).abs() < 1e-3);
        assert!(contrast_ratio(eff_fg, eff_bg) < WCAG_NORMAL_THRESHOLD);

        let hidden = NodeRecord {
            id: NodeId::new("hidden-group"),
            name: "HiddenGroup".to_owned(),
            kind: NodeKind::Group,
            visible: false,
            opacity: 1.0,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut resolved, hidden, Some("page-1"));
        insert_node(
            &mut doc,
            &mut resolved,
            make_text("hidden-child", ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
            Some("hidden-group"),
        );
        let report = lint_view(&doc, &resolved, None, &LintConfig::default());
        assert!(!report.issues.iter().any(|i| {
            i.rule == RULE_WCAG_CONTRAST && i.node_id.as_deref() == Some("hidden-child")
        }));
    }
}
