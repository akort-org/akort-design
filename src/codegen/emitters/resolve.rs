use crate::ir::{
    AkDesignDocument, BindingField, ColorRgba, CornerRadii, NodeRecord, OccurrenceId, Padding,
    Paint, PaintKind, ResolvedView, SharedStyle, TextPaintSource, TextStyle, TokenAlpha,
    VariableValue, binding_covers_field, normalize_f32, split_ref, text_paint_source,
};

use super::{EmitCtx, TargetFramework, lookup_token_in_map};

const FILL_KEYS: &[&str] = &["fill", "fills", "background", "bg"];
const TRANSPARENT: ColorRgba = ColorRgba {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.0,
};

fn find_binding_with_key<'a>(node: &'a NodeRecord, keys: &[&str]) -> Option<(&'a str, &'a str)> {
    for key in keys {
        if let Some((k, v)) = node.variable_bindings.fields.get_key_value(*key) {
            return Some((k.as_str(), v.as_str()));
        }
    }
    None
}

fn find_doc_style<'a>(doc: &'a AkDesignDocument, style_ref: &str) -> Option<&'a SharedStyle> {
    doc.styles
        .get(style_ref)
        .or_else(|| doc.styles.values().find(|s| s.name == style_ref))
}

fn is_stroke_style_key(key: &str) -> bool {
    matches!(key, "stroke" | "strokes" | "border")
}

fn color_spec_from_paints(paints: &[Paint], style_slot: Option<&str>) -> Option<ColorSpec> {
    let first_visible = paints.iter().find(|p| p.visible)?;
    match &first_visible.kind {
        PaintKind::Solid {
            token_ref: Some(tok),
            ..
        } => Some(ColorSpec::Token {
            token: tok.clone(),
            prop_keys: Vec::new(),
            style_slot: style_slot.map(str::to_owned),
        }),
        PaintKind::Solid { color, .. } => Some(ColorSpec::Hex(*color)),
        _ => None,
    }
}

fn resolve_style_paint_color(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    preferred_keys: &[&str],
    allow_other_non_stroke: bool,
) -> Option<ColorSpec> {
    if let Some(styles) = resolved.bindings.resolved_styles.get(occ_id) {
        for key in preferred_keys {
            if let Some(snap) = styles.get(*key)
                && let Some(spec) = color_spec_from_paints(&snap.paints, Some(*key))
            {
                return Some(spec);
            }
        }
        if allow_other_non_stroke {
            for (key, snap) in styles {
                if !preferred_keys.contains(&key.as_str())
                    && !is_stroke_style_key(key)
                    && !snap.paints.is_empty()
                    && let Some(spec) = color_spec_from_paints(&snap.paints, Some(key.as_str()))
                {
                    return Some(spec);
                }
            }
        }
    }
    for key in preferred_keys {
        if let Some(style_ref) = node.style_refs.get(*key)
            && let Some(style) = find_doc_style(doc, style_ref)
            && let Some(spec) = color_spec_from_paints(&style.paints, Some(*key))
        {
            return Some(spec);
        }
    }
    if allow_other_non_stroke {
        for (key, style_ref) in &node.style_refs {
            if !preferred_keys.contains(&key.as_str())
                && !is_stroke_style_key(key)
                && let Some(style) = find_doc_style(doc, style_ref)
                && !style.paints.is_empty()
                && let Some(spec) = color_spec_from_paints(&style.paints, Some(key.as_str()))
            {
                return Some(spec);
            }
        }
    }
    None
}

fn resolve_style_text_style<'a>(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
) -> Option<(String, &'a TextStyle)> {
    const PREFERRED: &[&str] = &["text", "text_style", "typography"];
    if let Some(styles) = resolved.bindings.resolved_styles.get(occ_id) {
        for key in PREFERRED {
            if let Some((slot, snap)) = styles.get_key_value(*key)
                && let Some(ts) = snap.text_style.as_ref()
            {
                return Some((slot.clone(), ts));
            }
        }
        for (slot, snap) in styles {
            if !PREFERRED.contains(&slot.as_str())
                && let Some(ts) = snap.text_style.as_ref()
            {
                return Some((slot.clone(), ts));
            }
        }
    }
    for key in PREFERRED {
        if let Some((slot, style_ref)) = node.style_refs.get_key_value(*key)
            && let Some(style) = find_doc_style(doc, style_ref)
            && let Some(ts) = style.text_style.as_ref()
        {
            return Some((slot.clone(), ts));
        }
    }
    for (slot, style_ref) in &node.style_refs {
        if !PREFERRED.contains(&slot.as_str())
            && let Some(style) = find_doc_style(doc, style_ref)
            && let Some(ts) = style.text_style.as_ref()
        {
            return Some((slot.clone(), ts));
        }
    }
    None
}

pub(super) enum ColorSpec {
    Token {
        token: String,
        prop_keys: Vec<String>,
        style_slot: Option<String>,
    },
    Hex(ColorRgba),
}

pub(super) fn resolve_fill_color(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> Option<ColorSpec> {
    if let Some((vis_idx, first_visible)) = node.fills.iter().enumerate().find(|(_, f)| f.visible) {
        return resolve_fill_at(occ_id, node, resolved, vis_idx, first_visible, true);
    }
    if node.fills.is_empty() {
        if let Some((key, tok)) = find_binding_with_key(node, FILL_KEYS) {
            return Some(ColorSpec::Token {
                token: tok.to_owned(),
                prop_keys: vec![key.to_owned()],
                style_slot: None,
            });
        }
        return resolve_style_paint_color(occ_id, node, doc, resolved, FILL_KEYS, true);
    }
    None
}

fn resolve_fill_at(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    resolved: &ResolvedView,
    vis_idx: usize,
    paint: &Paint,
    use_fill_alias: bool,
) -> Option<ColorSpec> {
    let canonical = format!("fills[{vis_idx}].color");
    let idx_keys = [
        canonical.clone(),
        format!("fills.{vis_idx}.color"),
        format!("fills[{vis_idx}]"),
        format!("fills.{vis_idx}"),
    ];
    for key in &idx_keys {
        if let Some(tok) = node.variable_bindings.fields.get(key) {
            let mut prop_keys = vec![key.clone()];
            if key != &canonical {
                prop_keys.push(canonical);
            }
            return Some(ColorSpec::Token {
                token: tok.clone(),
                prop_keys,
                style_slot: None,
            });
        }
    }
    if let PaintKind::Solid {
        token_ref: Some(tok),
        ..
    } = &paint.kind
    {
        return Some(ColorSpec::Token {
            token: tok.clone(),
            prop_keys: vec![canonical, format!("fills.{vis_idx}.color")],
            style_slot: None,
        });
    }
    if use_fill_alias && let Some((key, tok)) = find_binding_with_key(node, FILL_KEYS) {
        let mut prop_keys = vec![key.to_owned()];
        if key != canonical.as_str() {
            prop_keys.push(canonical);
        }
        return Some(ColorSpec::Token {
            token: tok.to_owned(),
            prop_keys,
            style_slot: None,
        });
    }
    if let PaintKind::Solid { color, .. } = &paint.kind {
        if let Some(node_vals) = resolved.bindings.node_values.get(occ_id)
            && let Some(VariableValue::Color(ov)) = node_vals
                .get(&canonical)
                .or_else(|| node_vals.get(&format!("fills.{vis_idx}.color")))
        {
            return Some(ColorSpec::Hex(*ov));
        }
        return Some(ColorSpec::Hex(*color));
    }
    None
}

pub(super) fn resolve_text_color(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> Option<ColorSpec> {
    match text_paint_source(doc, node) {
        TextPaintSource::Fills(paints) => match top_visible_solid(paints) {
            Some((idx, paint)) => {
                let use_alias = is_first_solid(paints, idx);
                resolve_fill_at(occ_id, node, resolved, idx, paint, use_alias)
            }
            None => unpainted_text_color(node, paints),
        },
        TextPaintSource::FillStyle { paints, .. } => match top_visible_solid(paints) {
            Some((idx, paint)) => {
                if is_first_solid(paints, idx)
                    && let Some((key, token)) = find_binding_with_key(node, FILL_KEYS)
                {
                    return Some(token_spec(token, &[key]));
                }
                match &paint.kind {
                    PaintKind::Solid {
                        token_ref: Some(token),
                        ..
                    } => Some(token_spec(token, &[])),
                    PaintKind::Solid { color, .. } => Some(ColorSpec::Hex(*color)),
                    _ => None,
                }
            }
            None => unpainted_text_color(node, paints),
        },
        TextPaintSource::FillToken(token) => {
            let key = bound_key(node, BindingField::Fill(0), token);
            Some(token_spec(token, &[key, "fills[0].color"]))
        }
        TextPaintSource::ColorToken(token) | TextPaintSource::ColorWithToken { token, .. } => {
            let key = bound_key(node, BindingField::TextColor, token);
            Some(token_spec(
                token,
                &[key, "text.color", "text.default_style.color"],
            ))
        }
        TextPaintSource::StyleRef(_)
        | TextPaintSource::Color(_)
        | TextPaintSource::NoFill
        | TextPaintSource::DefaultBlack => {
            // Occurrence snapshots may carry a style the document no longer lists.
            if let Some((slot, style)) = resolve_style_text_style(occ_id, node, doc, resolved) {
                if let Some(token) = &style.color_token {
                    return Some(ColorSpec::Token {
                        token: token.clone(),
                        prop_keys: vec!["text.color".to_owned()],
                        style_slot: Some(slot),
                    });
                }
                if let Some(color) = style.color {
                    return Some(ColorSpec::Hex(color));
                }
            }
            node.text
                .as_ref()
                .and_then(|text| text.default_style.color)
                .map(ColorSpec::Hex)
                .or_else(|| resolve_fill_color(occ_id, node, doc, resolved))
        }
    }
}

/// `bind fill` recolours the first solid only.
fn is_first_solid(paints: &[Paint], idx: usize) -> bool {
    paints
        .iter()
        .position(|paint| matches!(paint.kind, PaintKind::Solid { .. }))
        == Some(idx)
}

fn top_visible_solid(paints: &[Paint]) -> Option<(usize, &Paint)> {
    paints.iter().enumerate().rev().find(|(_, paint)| {
        paint.visible && paint.opacity > 0.0 && matches!(paint.kind, PaintKind::Solid { .. })
    })
}

/// Hidden fills keep the text invisible; a gradient or image fill has no single-colour form, so
/// the text's own colour is the closest approximation.
fn unpainted_text_color(node: &NodeRecord, paints: &[Paint]) -> Option<ColorSpec> {
    if !paints.iter().any(|p| p.visible && p.opacity > 0.0) {
        return Some(ColorSpec::Hex(TRANSPARENT));
    }
    node.text
        .as_ref()
        .and_then(|text| text.default_style.color)
        .map(ColorSpec::Hex)
}

/// Stored key that binds `field` to `token`, or `""` when the token is not a binding.
fn bound_key<'a>(node: &'a NodeRecord, field: BindingField, token: &str) -> &'a str {
    node.variable_bindings
        .fields
        .iter()
        .rfind(|(key, bound)| bound.as_str() == token && binding_covers_field(key, field))
        .map_or("", |(key, _)| key.as_str())
}

fn token_spec(token: &str, keys: &[&str]) -> ColorSpec {
    let mut prop_keys: Vec<String> = Vec::with_capacity(keys.len());
    for key in keys {
        if !key.is_empty() && !prop_keys.iter().any(|seen| seen == key) {
            prop_keys.push((*key).to_owned());
        }
    }
    ColorSpec::Token {
        token: token.to_owned(),
        prop_keys,
        style_slot: None,
    }
}

pub(super) fn resolve_font_size_token(node: &NodeRecord) -> Option<(&str, &str)> {
    find_binding_with_key(
        node,
        &[
            "font_size",
            "fontSize",
            "text.font_size",
            "text.default_style.font_size",
            "text_size",
            "textSize",
        ],
    )
}

pub(super) fn resolve_stroke(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> Option<(f32, ColorSpec)> {
    if let Some((vis_idx, first_visible)) = node
        .strokes
        .iter()
        .enumerate()
        .find(|(_, s)| s.paint.visible)
    {
        let weight = normalize_f32(first_visible.weight);
        let canonical = format!("strokes[{vis_idx}].color");
        let idx_keys = [
            canonical.clone(),
            format!("strokes.{vis_idx}.color"),
            format!("strokes[{vis_idx}].paint.color"),
            format!("strokes.{vis_idx}.paint.color"),
            format!("strokes[{vis_idx}]"),
            format!("strokes.{vis_idx}"),
        ];
        for key in &idx_keys {
            if let Some(tok) = node.variable_bindings.fields.get(key) {
                let mut prop_keys = vec![key.clone()];
                if key != &canonical {
                    prop_keys.push(canonical);
                }
                return Some((
                    weight,
                    ColorSpec::Token {
                        token: tok.clone(),
                        prop_keys,
                        style_slot: None,
                    },
                ));
            }
        }
        if let PaintKind::Solid {
            token_ref: Some(tok),
            ..
        } = &first_visible.paint.kind
        {
            return Some((
                weight,
                ColorSpec::Token {
                    token: tok.clone(),
                    prop_keys: vec![canonical, format!("strokes.{vis_idx}.color")],
                    style_slot: None,
                },
            ));
        }
        if let Some((key, tok)) =
            find_binding_with_key(node, &["stroke", "strokes", "border_color", "borderColor"])
        {
            let mut prop_keys = vec![key.to_owned()];
            if key != canonical.as_str() {
                prop_keys.push(canonical);
            }
            return Some((
                weight,
                ColorSpec::Token {
                    token: tok.to_owned(),
                    prop_keys,
                    style_slot: None,
                },
            ));
        }
        if let Some(spec) = resolve_style_paint_color(
            occ_id,
            node,
            doc,
            resolved,
            &["stroke", "strokes", "border"],
            false,
        ) {
            return Some((weight, spec));
        }
        if let PaintKind::Solid { color, .. } = &first_visible.paint.kind {
            if let Some(node_vals) = resolved.bindings.node_values.get(occ_id)
                && let Some(VariableValue::Color(ov)) = node_vals
                    .get(&canonical)
                    .or_else(|| node_vals.get(&format!("strokes.{vis_idx}.color")))
                    .or_else(|| node_vals.get(&format!("strokes[{vis_idx}].paint.color")))
                    .or_else(|| node_vals.get(&format!("strokes.{vis_idx}.paint.color")))
            {
                return Some((weight, ColorSpec::Hex(*ov)));
            }
            return Some((weight, ColorSpec::Hex(*color)));
        }
        return None;
    }
    if node.strokes.is_empty()
        && let Some(spec) = resolve_style_paint_color(
            occ_id,
            node,
            doc,
            resolved,
            &["stroke", "strokes", "border"],
            false,
        )
    {
        let weight = normalize_f32(
            node.stroke_weights
                .map(|w| w.top)
                .filter(|w| *w > 0.0)
                .unwrap_or(1.0),
        );
        return Some((weight, spec));
    }
    None
}

pub(super) fn resolve_radius_token(node: &NodeRecord) -> Option<(&str, &str)> {
    find_binding_with_key(
        node,
        &["corner_radius", "cornerRadius", "radius", "rounded"],
    )
}

pub(super) fn resolve_gap_token(node: &NodeRecord) -> Option<(&str, &str)> {
    find_binding_with_key(node, &["gap", "spacing", "item_spacing", "itemSpacing"])
}

pub(super) fn resolve_padding_token(node: &NodeRecord) -> Option<(&str, &str)> {
    find_binding_with_key(node, &["padding"])
}

pub(super) fn resolve_width_token(node: &NodeRecord) -> Option<(&str, &str)> {
    find_binding_with_key(node, &["width"])
}

pub(super) fn resolve_height_token(node: &NodeRecord) -> Option<(&str, &str)> {
    find_binding_with_key(node, &["height"])
}

pub(super) fn is_uniform_radii(radii: CornerRadii) -> bool {
    (radii.top_left - radii.top_right).abs() < 1e-4
        && (radii.top_left - radii.bottom_right).abs() < 1e-4
        && (radii.top_left - radii.bottom_left).abs() < 1e-4
}

pub(super) fn has_any_radius(radii: CornerRadii) -> bool {
    radii.top_left > 0.0
        || radii.top_right > 0.0
        || radii.bottom_right > 0.0
        || radii.bottom_left > 0.0
}

pub(super) fn is_uniform_padding(p: Padding) -> bool {
    (p.top - p.right).abs() < 1e-4
        && (p.top - p.bottom).abs() < 1e-4
        && (p.top - p.left).abs() < 1e-4
}

pub(super) fn is_axis_padding(p: Padding) -> bool {
    (p.top - p.bottom).abs() < 1e-4 && (p.left - p.right).abs() < 1e-4
}

pub(super) fn has_any_padding(p: Padding) -> bool {
    p.top > 0.0 || p.right > 0.0 || p.bottom > 0.0 || p.left > 0.0
}

fn color_is_translucent(c: ColorRgba) -> bool {
    ((c.a.clamp(0.0, 1.0) * 255.0).round() as u8) < u8::MAX
}

fn gpui_color(raw: &str, is_translucent: bool) -> String {
    let constructor = if is_translucent { "rgba" } else { "rgb" };
    format!("gpui::{constructor}({raw})")
}

fn format_faded_token(ctx: &EmitCtx<'_>, token: &str, alpha: TokenAlpha) -> String {
    let raw = ctx.format_token(token);
    let factor = alpha.factor();
    match ctx.framework {
        TargetFramework::Gpui => {
            let own = lookup_token_in_map(&ctx.occurrence_token_values, token)
                .or_else(|| lookup_token_in_map(&ctx.resolved.tokens.values, token));
            let is_translucent =
                matches!(own, Some(VariableValue::Color(c)) if color_is_translucent(*c));
            let color = gpui_color(&raw, is_translucent);
            format!("gpui::Hsla::from({color}).opacity({factor:?})")
        }
        // Tailwind takes a bare modifier for whole percentages only.
        TargetFramework::ReactTailwind => match alpha.percent_text() {
            percent if percent.contains('.') => format!("[{raw}]/[{percent}%]"),
            percent => format!("[{raw}]/{percent}"),
        },
        TargetFramework::SwiftUi => format!("{raw}.opacity({factor:?})"),
        TargetFramework::KotlinCompose => {
            format!("{raw}.copy(alpha = {raw}.alpha * {factor:?}f)")
        }
    }
}

/// The colour as an expression of the framework; for Tailwind, the part of a class after `bg-` or `text-`.
pub(super) fn format_color_spec(
    ctx: &mut EmitCtx<'_>,
    occ_id: &OccurrenceId,
    spec: &ColorSpec,
) -> String {
    match spec {
        ColorSpec::Token {
            token,
            prop_keys,
            style_slot,
        } => {
            let key_refs: Vec<&str> = prop_keys.iter().map(String::as_str).collect();
            let (token, alpha) = match split_ref(token) {
                Ok(parts) => parts,
                Err(error) => {
                    ctx.diagnostics.push(error.to_string());
                    return format_unbound_color(ctx.framework, TRANSPARENT);
                }
            };
            if let Some(alpha) = alpha {
                ctx.record_faded_token(occ_id, &key_refs, style_slot.as_deref(), token, alpha);
                return format_faded_token(ctx, token, alpha);
            }
            let raw = ctx.format_token_and_record(occ_id, &key_refs, style_slot.as_deref(), token);
            if ctx.framework == TargetFramework::Gpui {
                let resolved_val = ctx
                    .lookup_occurrence_value(occ_id, &key_refs, style_slot.as_deref(), token)
                    .or_else(|| lookup_token_in_map(&ctx.resolved.tokens.values, token));
                let is_translucent = matches!(
                    resolved_val,
                    Some(VariableValue::Color(c)) if color_is_translucent(*c)
                );
                gpui_color(&raw, is_translucent)
            } else if ctx.framework == TargetFramework::ReactTailwind {
                format!("[{raw}]")
            } else {
                raw
            }
        }
        ColorSpec::Hex(color) => format_unbound_color(ctx.framework, *color),
    }
}

fn format_unbound_color(framework: TargetFramework, c: ColorRgba) -> String {
    let to_u8 = |v: f32| -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 };
    let r = to_u8(c.r);
    let g = to_u8(c.g);
    let b = to_u8(c.b);
    let a = to_u8(c.a);
    match framework {
        TargetFramework::Gpui => {
            if a == u8::MAX {
                format!("rgb(0x{r:02x}{g:02x}{b:02x})")
            } else {
                format!("rgba(0x{r:02x}{g:02x}{b:02x}{a:02x})")
            }
        }
        TargetFramework::ReactTailwind => format!("[{}]", c.to_hex_string()),
        TargetFramework::SwiftUi => format!("Color(hex: \"{}\")", c.to_hex_string()),
        TargetFramework::KotlinCompose => format!("Color(0x{a:02x}{r:02x}{g:02x}{b:02x})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{NodeKind, TextData};

    #[test]
    fn text_color_follows_the_painted_source() {
        let blue = ColorRgba::new(0.0, 0.0, 1.0, 1.0);
        let fill = Paint {
            kind: PaintKind::Solid {
                color: blue,
                token_ref: None,
            },
            ..Paint::default()
        };
        let mut text = TextData::default();
        text.default_style.color_token = Some("theme.fg".to_owned());
        let mut node = NodeRecord {
            kind: NodeKind::Text,
            text: Some(text),
            fills: vec![fill],
            ..NodeRecord::default()
        };
        let doc = AkDesignDocument::default();
        let resolved = ResolvedView::default();
        let occ = OccurrenceId::new("label");
        let resolve = |node: &NodeRecord| resolve_text_color(&occ, node, &doc, &resolved);

        assert!(matches!(resolve(&node), Some(ColorSpec::Hex(c)) if c == blue));
        node.fills[0].visible = false;
        assert!(matches!(resolve(&node), Some(ColorSpec::Hex(c)) if c == TRANSPARENT));
        node.fills.clear();
        assert!(matches!(
            resolve(&node),
            Some(ColorSpec::Token { token, .. }) if token == "theme.fg"
        ));
    }
}
