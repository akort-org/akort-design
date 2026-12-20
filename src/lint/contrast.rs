use std::collections::BTreeSet;

use crate::ir::{
    AkDesignDocument, ColorRgba, NodeId, NodeRecord, OccurrenceId, Paint, PaintKind, ResolvedView,
    TextRun, VariableValue,
};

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

fn lookup_token_color(resolved: &ResolvedView, token_name: &str) -> Option<ColorRgba> {
    let trimmed = token_name.trim();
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
        VariableValue::Color(color) => Some(*color),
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

fn lookup_style_text_color(resolved: &ResolvedView, occ_id: &OccurrenceId) -> Option<ColorRgba> {
    let styles = resolved.bindings.resolved_styles.get(occ_id)?;
    for preferred in ["text", "text_style"] {
        if let Some(snap) = styles.get(preferred)
            && let Some(color) = snap.text_style.as_ref().and_then(|ts| ts.color)
        {
            return Some(color);
        }
    }
    for snap in styles.values() {
        if let Some(color) = snap.text_style.as_ref().and_then(|ts| ts.color) {
            return Some(color);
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

fn composite_node_layer(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    backdrop: ColorRgba,
    resolved: &ResolvedView,
) -> ColorRgba {
    if !node.visible {
        return backdrop;
    }
    let node_opacity = node.opacity.clamp(0.0, 1.0);
    if node_opacity <= 0.0 {
        return backdrop;
    }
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
    if !has_fill {
        return backdrop;
    }
    // Apply node opacity to the flattened fill stack to match group opacity compositing.
    let grouped = ColorRgba::new(
        layer.r,
        layer.g,
        layer.b,
        layer.a.clamp(0.0, 1.0) * node_opacity,
    );
    composite_over(grouped, backdrop)
}

fn page_backdrop(doc: &AkDesignDocument, root_source_id: &NodeId) -> ColorRgba {
    for page in &doc.pages {
        if (page.id == *root_source_id || page.root_children.iter().any(|id| id == root_source_id))
            && let Some(bg) = page.background
        {
            return if bg.a < 1.0 {
                composite_over(bg, OPAQUE_WHITE)
            } else {
                bg
            };
        }
    }
    if doc.pages.len() == 1
        && let Some(bg) = doc.pages[0].background
    {
        return if bg.a < 1.0 {
            composite_over(bg, OPAQUE_WHITE)
        } else {
            bg
        };
    }
    OPAQUE_WHITE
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

pub fn resolve_effective_background(
    occ_id: &OccurrenceId,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> ColorRgba {
    let mut visited = BTreeSet::new();
    visited.insert(occ_id.clone());

    let mut cur_occ = occ_id.clone();
    let mut cur_source: &NodeId = match resolved.instances.get(occ_id) {
        Some(inst) => &inst.source_node_id,
        None => {
            return page_backdrop(doc, &NodeId::new(occ_id.as_str()));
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

    let mut bg = page_backdrop(doc, root_source);
    for (anc_occ, anc_node) in ancestors.into_iter().rev() {
        bg = composite_node_layer(&anc_occ, anc_node, bg, resolved);
    }
    bg
}

fn resolve_text_foreground_base(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    resolved: &ResolvedView,
) -> Option<ColorRgba> {
    lookup_binding_color(
        resolved,
        occ_id,
        &[
            "text.color",
            "text.default_style.color",
            "color",
            "fills[0].color",
            "fills.0.color",
            "fill",
        ],
    )
    .or_else(|| lookup_style_text_color(resolved, occ_id))
    .or_else(|| {
        node.text.as_ref().and_then(|text| {
            text.default_style
                .color_token
                .as_deref()
                .and_then(|tok| lookup_token_color(resolved, tok))
                .or(text.default_style.color)
        })
    })
    .or_else(|| {
        node.fills
            .iter()
            .enumerate()
            .rev()
            .find_map(|(idx, fill)| resolve_fill_layer_color(occ_id, idx, fill, resolved))
    })
}

pub fn resolve_text_foreground(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    resolved: &ResolvedView,
) -> Option<ColorRgba> {
    let node_opacity = node.opacity.clamp(0.0, 1.0);
    if node_opacity <= 0.0 {
        return None;
    }

    let base_color = resolve_text_foreground_base(occ_id, node, resolved)?;
    Some(ColorRgba::new(
        base_color.r,
        base_color.g,
        base_color.b,
        base_color.a.clamp(0.0, 1.0) * node_opacity,
    ))
}

pub fn resolve_run_foreground(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    run_idx: usize,
    run: &TextRun,
    resolved: &ResolvedView,
) -> Option<ColorRgba> {
    let node_opacity = node.opacity.clamp(0.0, 1.0);
    if node_opacity <= 0.0 {
        return None;
    }

    let bracket_key = format!("text.runs[{run_idx}].color");
    let dot_key = format!("text.runs.{run_idx}.color");
    let base_color =
        lookup_binding_color(resolved, occ_id, &[bracket_key.as_str(), dot_key.as_str()])
            .or_else(|| {
                run.style
                    .color_token
                    .as_deref()
                    .and_then(|tok| lookup_token_color(resolved, tok))
            })
            .or(run.style.color)
            .or_else(|| resolve_text_foreground_base(occ_id, node, resolved))?;

    Some(ColorRgba::new(
        base_color.r,
        base_color.g,
        base_color.b,
        base_color.a.clamp(0.0, 1.0) * node_opacity,
    ))
}
