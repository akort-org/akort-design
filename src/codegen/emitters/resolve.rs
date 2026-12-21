use crate::ir::{
    AkDesignDocument, ColorRgba, CornerRadii, NodeRecord, OccurrenceId, Padding, Paint, PaintKind,
    ResolvedView, SharedStyle, TextStyle, VariableValue, normalize_f32,
};

use super::{EmitCtx, TargetFramework, lookup_token_in_map};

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
        } = &first_visible.kind
        {
            return Some(ColorSpec::Token {
                token: tok.clone(),
                prop_keys: vec![canonical, format!("fills.{vis_idx}.color")],
                style_slot: None,
            });
        }
        if let Some((key, tok)) =
            find_binding_with_key(node, &["fill", "fills", "background", "bg"])
        {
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
        if let PaintKind::Solid { color, .. } = &first_visible.kind {
            if let Some(node_vals) = resolved.bindings.node_values.get(occ_id)
                && let Some(VariableValue::Color(ov)) = node_vals
                    .get(&canonical)
                    .or_else(|| node_vals.get(&format!("fills.{vis_idx}.color")))
            {
                return Some(ColorSpec::Hex(*ov));
            }
            return Some(ColorSpec::Hex(*color));
        }
        return None;
    }
    if node.fills.is_empty() {
        if let Some((key, tok)) =
            find_binding_with_key(node, &["fill", "fills", "background", "bg"])
        {
            return Some(ColorSpec::Token {
                token: tok.to_owned(),
                prop_keys: vec![key.to_owned()],
                style_slot: None,
            });
        }
        return resolve_style_paint_color(
            occ_id,
            node,
            doc,
            resolved,
            &["fill", "fills", "background", "bg"],
            true,
        );
    }
    None
}

pub(super) fn resolve_text_color(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> Option<ColorSpec> {
    if let Some(text) = &node.text
        && let Some(tok) = &text.default_style.color_token
    {
        return Some(ColorSpec::Token {
            token: tok.clone(),
            prop_keys: vec![
                "text.color".to_owned(),
                "text.default_style.color".to_owned(),
            ],
            style_slot: None,
        });
    }
    if let Some((key, tok)) = find_binding_with_key(
        node,
        &[
            "text.color",
            "text.default_style.color",
            "text_color",
            "textColor",
            "color",
        ],
    ) {
        let mut prop_keys = vec![key.to_owned()];
        if key != "text.color" {
            prop_keys.push("text.color".to_owned());
        }
        return Some(ColorSpec::Token {
            token: tok.to_owned(),
            prop_keys,
            style_slot: None,
        });
    }
    let style_ts = resolve_style_text_style(occ_id, node, doc, resolved);
    if let Some((slot, ts)) = &style_ts
        && let Some(tok) = &ts.color_token
    {
        return Some(ColorSpec::Token {
            token: tok.clone(),
            prop_keys: vec!["text.color".to_owned()],
            style_slot: Some(slot.clone()),
        });
    }
    if let Some(text) = &node.text
        && let Some(color) = text.default_style.color
    {
        return Some(ColorSpec::Hex(color));
    }
    if let Some((_, ts)) = style_ts
        && let Some(color) = ts.color
    {
        return Some(ColorSpec::Hex(color));
    }
    resolve_fill_color(occ_id, node, doc, resolved)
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
            let raw = ctx.format_token_and_record(occ_id, &key_refs, style_slot.as_deref(), token);
            if ctx.framework == TargetFramework::Gpui {
                let resolved_val = ctx
                    .lookup_occurrence_value(occ_id, &key_refs, style_slot.as_deref(), token)
                    .or_else(|| lookup_token_in_map(&ctx.resolved.tokens.values, token));
                let is_translucent = matches!(
                    resolved_val,
                    Some(VariableValue::Color(c)) if color_is_translucent(*c)
                );
                if is_translucent {
                    format!("gpui::rgba({raw})")
                } else {
                    format!("gpui::rgb({raw})")
                }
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
        TargetFramework::ReactTailwind => c.to_hex_string(),
        TargetFramework::SwiftUi => format!("Color(hex: \"{}\")", c.to_hex_string()),
        TargetFramework::KotlinCompose => format!("Color(0x{a:02x}{r:02x}{g:02x}{b:02x})"),
    }
}
