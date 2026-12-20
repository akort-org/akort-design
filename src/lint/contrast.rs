use std::collections::BTreeSet;

use crate::ir::{
    AkDesignDocument, ColorRgba, NodeId, NodeRecord, OccurrenceId, Paint, PaintKind, ResolvedView,
    VariableValue,
};

pub const WCAG_NORMAL_THRESHOLD: f64 = 4.5;
pub const WCAG_LARGE_THRESHOLD: f64 = 3.0;
pub const WCAG_LARGE_FONT_SIZE: f32 = 18.0;
pub const WCAG_LARGE_BOLD_FONT_SIZE: f32 = 14.0;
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
    match resolved.tokens.values.get(token_name)? {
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
    for fill in &node.fills {
        if let Some(c) = solid_paint_color(fill, Some(resolved)) {
            layer = if has_fill {
                composite_over(c, layer)
            } else {
                c
            };
            has_fill = true;
        }
    }
    if !has_fill
        && let Some(bound) =
            lookup_binding_color(resolved, occ_id, &["background", "fill", "fills.0.color"])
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

pub fn resolve_text_foreground(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    resolved: &ResolvedView,
) -> Option<ColorRgba> {
    let node_opacity = node.opacity.clamp(0.0, 1.0);
    if node_opacity <= 0.0 {
        return None;
    }

    let base_color = node
        .text
        .as_ref()
        .and_then(|text| {
            text.default_style
                .color_token
                .as_deref()
                .and_then(|tok| lookup_token_color(resolved, tok))
                .or(text.default_style.color)
        })
        .or_else(|| {
            lookup_binding_color(
                resolved,
                occ_id,
                &["text.color", "color", "fills.0.color", "fill"],
            )
        })
        .or_else(|| {
            node.fills
                .iter()
                .rev()
                .find_map(|fill| solid_paint_color(fill, Some(resolved)))
        })?;

    Some(ColorRgba::new(
        base_color.r,
        base_color.g,
        base_color.b,
        base_color.a.clamp(0.0, 1.0) * node_opacity,
    ))
}
