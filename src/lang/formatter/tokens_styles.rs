use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::ir::{
    CodeConnectEntry, CodeConnectLabel, DecorationLength, DecorationStyle, FontSpec, LeadingTrim,
    LetterSpacing, LineHeight, LinkTarget, NodeKind, NodeRecord, NumberSemantic, SharedStyle,
    SharedStyleKind, TextAlign, TextAlignVertical, TextAutoResize, TextCase, TextData,
    TextDecoration, TextLink, TextStyle, VariableCollection, VariableDef, VariableType,
    VariableValue, normalize_f32,
};

use super::attrs::{format_effect_directive, format_fill_directive, inline_solid_paint};
use super::documentation::{format_documentation, format_usage};
use super::guides::format_layout_guide;
use super::token_refs::color_ref_text;
use super::{
    escape_str, fmt_f32, fmt_list, fmt_text_align, fmt_text_align_vertical, fmt_text_auto_resize,
    fmt_text_case, fmt_text_decoration, format_color, is_valid_ref_name, push_indent,
    write_ident_or_string,
};

fn variable_type_kw(var: &VariableDef) -> &'static str {
    match var.var_type {
        VariableType::Color => "color",
        VariableType::Float => match var.semantic {
            Some(NumberSemantic::Space) => "space",
            Some(NumberSemantic::Radius) => "radius",
            Some(NumberSemantic::Size) => "size",
            None => "float",
        },
        VariableType::String => "string",
        VariableType::Boolean => "bool",
    }
}

fn format_theme_override_mode<'a>(
    out: &mut String,
    col: &'a VariableCollection,
    mode_name: &str,
    indent: usize,
    [emitted_descriptions, emitted_usages]: &mut [BTreeSet<&'a str>; 2],
) {
    push_indent(out, indent);
    let _ = write!(out, "theme-override \"{}\" mode=", escape_str(&col.name));
    write_ident_or_string(out, mode_name);
    out.push_str(" {\n");
    for var in col.variables.values() {
        let Some(val) = var.values_by_mode.get(mode_name) else {
            continue;
        };
        push_indent(out, indent + 1);
        let type_kw = variable_type_kw(var);
        let _ = write!(out, "{type_kw} ");
        write_ident_or_string(out, &var.name);
        out.push_str(" = ");
        format_variable_value(out, val, &col.name);
        if let Some(desc) = &var.description
            && emitted_descriptions.insert(var.name.as_str())
        {
            let _ = write!(out, " description=\"{}\"", escape_str(desc));
        }
        if emitted_usages.insert(var.name.as_str()) {
            format_usage(out, var.usage.as_deref());
        }
        out.push('\n');
    }
    push_indent(out, indent);
    out.push_str("}\n");
}

pub(super) fn format_theme_collection(out: &mut String, col: &VariableCollection, indent: usize) {
    let has_valueless = col.variables.values().any(|v| v.values_by_mode.is_empty());
    let default_is_first =
        col.default_mode.is_empty() || col.modes.first().is_none_or(|m| m.name == col.default_mode);
    let has_any_mode = !col.modes.is_empty() || !col.default_mode.is_empty();

    if !has_valueless && default_is_first && has_any_mode {
        let mut mode_names: Vec<&str> = Vec::new();
        for m in &col.modes {
            if !mode_names.contains(&m.name.as_str()) {
                mode_names.push(m.name.as_str());
            }
        }
        for var in col.variables.values() {
            for mode_name in var.values_by_mode.keys() {
                if !mode_names.contains(&mode_name.as_str()) {
                    mode_names.push(mode_name.as_str());
                }
            }
        }
        if mode_names.is_empty() && !col.default_mode.is_empty() {
            mode_names.push(col.default_mode.as_str());
        }

        let mut emitted = [BTreeSet::new(), BTreeSet::new()];
        for (idx, mode_name) in mode_names.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            format_theme_override_mode(out, col, mode_name, indent, &mut emitted);
        }
        return;
    }

    let last_mode = col.modes.last().map(|m| m.name.as_str());
    let can_split_last = col.modes.len() >= 2
        && last_mode.is_some_and(|lm| lm != col.default_mode)
        && col.variables.values().all(|v| {
            v.values_by_mode
                .keys()
                .all(|k| col.modes.iter().any(|m| m.name == *k))
        });

    if let Some(override_mode) = last_mode.filter(|_| can_split_last) {
        format_collection_with_filter(out, col, indent, Some(override_mode));
        out.push('\n');
        let emitted: BTreeSet<&str> = col
            .variables
            .values()
            .filter(|v| {
                v.values_by_mode.is_empty()
                    || v.values_by_mode.keys().any(|m| m.as_str() != override_mode)
            })
            .map(|v| v.name.as_str())
            .collect();
        let mut emitted = [emitted.clone(), emitted];
        format_theme_override_mode(out, col, override_mode, indent, &mut emitted);
    } else {
        format_collection(out, col, indent);
        out.push('\n');
        let marker_mode = last_mode
            .or_else(|| (!col.default_mode.is_empty()).then_some(col.default_mode.as_str()))
            .unwrap_or("default");
        push_indent(out, indent);
        let _ = write!(out, "theme-override \"{}\" mode=", escape_str(&col.name));
        write_ident_or_string(out, marker_mode);
        out.push_str(" {\n");
        push_indent(out, indent);
        out.push_str("}\n");
    }
}

pub(super) fn format_collection(out: &mut String, col: &VariableCollection, indent: usize) {
    format_collection_with_filter(out, col, indent, None);
}

fn format_collection_with_filter(
    out: &mut String,
    col: &VariableCollection,
    indent: usize,
    excluded_mode: Option<&str>,
) {
    push_indent(out, indent);
    let _ = write!(out, "tokens \"{}\"", escape_str(&col.name));
    let visible_modes: Vec<&str> = col
        .modes
        .iter()
        .map(|m| m.name.as_str())
        .filter(|name| Some(*name) != excluded_mode)
        .collect();
    if !visible_modes.is_empty() {
        out.push_str(" modes=[");
        for (i, mode_name) in visible_modes.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            write_ident_or_string(out, mode_name);
        }
        out.push(']');
        if !col.default_mode.is_empty() && visible_modes[0] != col.default_mode {
            out.push_str(" default=");
            write_ident_or_string(out, &col.default_mode);
        }
    }
    out.push_str(" {\n");

    let default_mode = if !col.default_mode.is_empty() {
        col.default_mode.as_str()
    } else if let Some(first) = visible_modes.first() {
        *first
    } else {
        "default"
    };

    for var in col.variables.values() {
        if let Some(excluded) = excluded_mode
            && !var.values_by_mode.is_empty()
            && var.values_by_mode.keys().all(|m| m.as_str() == excluded)
        {
            continue;
        }
        push_indent(out, indent + 1);
        let type_kw = variable_type_kw(var);
        let _ = write!(out, "{type_kw} ");
        write_ident_or_string(out, &var.name);
        if Some(default_mode) != excluded_mode
            && let Some(val) = var.values_by_mode.get(default_mode)
        {
            out.push_str(" = ");
            format_variable_value(out, val, &col.name);
        }
        for (mode_name, val) in &var.values_by_mode {
            if mode_name == default_mode || Some(mode_name.as_str()) == excluded_mode {
                continue;
            }
            out.push(' ');
            write_ident_or_string(out, mode_name);
            out.push('=');
            format_variable_value(out, val, &col.name);
        }
        if let Some(desc) = &var.description {
            let _ = write!(out, " description=\"{}\"", escape_str(desc));
        }
        format_usage(out, var.usage.as_deref());
        out.push('\n');
    }

    push_indent(out, indent);
    out.push_str("}\n");
}

fn format_variable_value(out: &mut String, val: &VariableValue, current_collection: &str) {
    match val {
        VariableValue::Color(c) => out.push_str(&format_color(*c)),
        VariableValue::Float(v) => out.push_str(&fmt_f32(*v)),
        VariableValue::String(s) => {
            let _ = write!(out, "\"{}\"", escape_str(s));
        }
        VariableValue::Boolean(b) => out.push_str(if *b { "true" } else { "false" }),
        VariableValue::Alias { collection, name } => {
            if collection == current_collection
                && let Some(reference) = color_ref_text(name)
            {
                out.push_str(&reference);
            } else {
                let _ = write!(
                    out,
                    "alias(\"{}\", \"{}\")",
                    escape_str(collection),
                    escape_str(name)
                );
            }
        }
    }
}

pub(super) fn format_styles(
    out: &mut String,
    styles: &BTreeMap<String, SharedStyle>,
    indent: usize,
) {
    push_indent(out, indent);
    out.push_str("styles {\n");
    for style in styles.values() {
        push_indent(out, indent + 1);
        match style.kind {
            SharedStyleKind::Paint => {
                let _ = write!(out, "paint \"{}\"", escape_str(&style.name));
                format_documentation(out, style.documentation.as_deref());
                if style.paints.len() == 1
                    && let Some(inline) = inline_solid_paint(&style.paints[0])
                {
                    let _ = writeln!(out, " fill={inline}");
                } else if style.paints.is_empty() {
                    out.push('\n');
                } else {
                    out.push_str(" {\n");
                    for paint in &style.paints {
                        format_fill_directive(out, paint, indent + 2);
                    }
                    push_indent(out, indent + 1);
                    out.push_str("}\n");
                }
            }
            SharedStyleKind::Text => {
                let _ = write!(out, "text \"{}\"", escape_str(&style.name));
                if let Some(ts) = &style.text_style {
                    format_text_style_attrs(out, ts, true, true);
                }
                format_documentation(out, style.documentation.as_deref());
                out.push('\n');
            }
            SharedStyleKind::Effect => {
                let _ = write!(out, "effect \"{}\"", escape_str(&style.name));
                format_documentation(out, style.documentation.as_deref());
                if style.effects.is_empty() {
                    out.push('\n');
                } else {
                    out.push_str(" {\n");
                    for effect in &style.effects {
                        format_effect_directive(out, effect, indent + 2);
                    }
                    push_indent(out, indent + 1);
                    out.push_str("}\n");
                }
            }
            SharedStyleKind::Grid => {
                let _ = write!(out, "grid \"{}\"", escape_str(&style.name));
                format_documentation(out, style.documentation.as_deref());
                if style.guides.is_empty() {
                    out.push('\n');
                } else {
                    out.push_str(" {\n");
                    for guide in &style.guides {
                        format_layout_guide(out, guide, indent + 2);
                    }
                    push_indent(out, indent + 1);
                    out.push_str("}\n");
                }
            }
        }
    }
    push_indent(out, indent);
    out.push_str("}\n");
}

pub(super) fn format_code_connect(out: &mut String, entry: &CodeConnectEntry, indent: usize) {
    push_indent(out, indent);
    let label = match &entry.label {
        CodeConnectLabel::Gpui => "GPUI",
        CodeConnectLabel::React => "React",
        CodeConnectLabel::SwiftUi => "SwiftUI",
        CodeConnectLabel::KotlinCompose => "KotlinCompose",
        CodeConnectLabel::Custom(s) => s.as_str(),
    };
    let _ = write!(
        out,
        "code-connect \"{}\" source=\"{}\" component=\"{}\" label=\"{}\"",
        escape_str(&entry.node_id),
        escape_str(&entry.source),
        escape_str(&entry.component_name),
        escape_str(label)
    );
    if entry.prop_map.is_empty() {
        out.push('\n');
    } else {
        out.push_str(" {\n");
        for (k, v) in &entry.prop_map {
            push_indent(out, indent + 1);
            let _ = writeln!(out, "prop \"{}\" = \"{}\"", escape_str(k), escape_str(v));
        }
        push_indent(out, indent);
        out.push_str("}\n");
    }
}

pub(super) fn format_text_attrs<'a>(
    out: &mut String,
    text: &TextData,
    node: &'a NodeRecord,
    emitted_bindings: &mut BTreeSet<&'a str>,
) {
    let ts = &text.default_style;
    let bind_text_color = ts.color.is_none()
        && ts.color_token.as_deref().is_some_and(|tok| {
            color_ref_text(tok).is_some()
                && node
                    .variable_bindings
                    .fields
                    .get("text.color")
                    .map(String::as_str)
                    == Some(tok)
        });
    format_text_style_attrs(out, ts, false, bind_text_color);
    if bind_text_color {
        emitted_bindings.insert("text.color");
    }
    if matches!(node.kind, NodeKind::Text | NodeKind::TextPath)
        && normalize_f32(ts.font_size) == 14.0
        && let Some(tok) = node.variable_bindings.fields.get("font_size")
        && is_valid_ref_name(tok)
    {
        let _ = write!(out, " size=${tok}");
        emitted_bindings.insert("font_size");
    }
    if text.align != TextAlign::Left {
        let _ = write!(out, " align={}", fmt_text_align(text.align));
    }
    if text.align_vertical != TextAlignVertical::Top {
        let _ = write!(
            out,
            " align-v={}",
            fmt_text_align_vertical(text.align_vertical)
        );
    }
    if text.auto_resize != TextAutoResize::None {
        let _ = write!(
            out,
            " auto-resize={}",
            fmt_text_auto_resize(text.auto_resize)
        );
    }
    if normalize_f32(text.paragraph_spacing) != 0.0 {
        let _ = write!(
            out,
            " paragraph-spacing={}",
            fmt_f32(text.paragraph_spacing)
        );
    }
    if text.hanging_punctuation {
        out.push_str(" hanging-punctuation=true");
    }
    if normalize_f32(text.paragraph_indent) != 0.0 {
        let _ = write!(out, " paragraph-indent={}", fmt_f32(text.paragraph_indent));
    }
    if !text.list.is_empty() {
        let lines = text.content.split('\n').count();
        let _ = write!(out, " list={}", fmt_list(&text.list, lines));
    }
    if let Some(ml) = text.max_lines {
        let _ = write!(out, " max-lines={ml}");
    }
}

/// The words for `link`, in front of which nothing else speaks of a link.
pub(super) fn format_link(out: &mut String, link: &TextLink) {
    let _ = match &link.target {
        LinkTarget::Url(url) => write!(out, " link=\"{}\"", escape_str(url)),
        LinkTarget::Node(id) => write!(out, " link-to=\"{}\"", escape_str(id.as_str())),
    };
    if link.new_tab {
        out.push_str(" link-new-tab=true");
    }
}

pub(super) fn format_text_style_attrs(
    out: &mut String,
    ts: &TextStyle,
    emit_defaults: bool,
    allow_color_token_shorthand: bool,
) {
    let def_font = FontSpec::default();
    let _ = write!(out, " font=\"{}\"", escape_str(&ts.font.family));
    if ts.font.style != def_font.style {
        let _ = write!(out, " font-style=\"{}\"", escape_str(&ts.font.style));
    }
    if emit_defaults || ts.font.weight != def_font.weight {
        let _ = write!(out, " weight={}", ts.font.weight);
    }
    if ts.font.italic {
        out.push_str(" italic=true");
    }
    if !ts.font_axes.is_empty() {
        out.push_str(" axes={");
        for (i, (tag, value)) in ts.font_axes.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            write_ident_or_string(out, tag);
            let _ = write!(out, "={}", fmt_f32(*value));
        }
        out.push('}');
    }
    if emit_defaults || normalize_f32(ts.font_size) != 14.0 {
        let _ = write!(out, " size={}", fmt_f32(ts.font_size));
    }
    match ts.line_height {
        LineHeight::Auto => {}
        LineHeight::Pixels(px) => {
            let _ = write!(out, " line-height={}px", fmt_f32(px));
        }
        LineHeight::Percent(pct) => {
            let _ = write!(out, " line-height={}%", fmt_f32(pct));
        }
    }
    match ts.letter_spacing {
        LetterSpacing::Pixels(px) if normalize_f32(px) == 0.0 => {}
        LetterSpacing::Pixels(px) => {
            let _ = write!(out, " letter-spacing={}", fmt_f32(px));
        }
        LetterSpacing::Percent(pct) => {
            let _ = write!(out, " letter-spacing={}%", fmt_f32(pct));
        }
    }
    if let Some(c) = ts.color {
        let _ = write!(out, " color={}", format_color(c));
    }
    if let Some(tok) = &ts.color_token {
        let reference = color_ref_text(tok);
        let reference = reference.unwrap_or_else(|| format!("\"{}\"", escape_str(tok)));
        let is_short =
            !reference.starts_with('"') && ts.color.is_none() && allow_color_token_shorthand;
        let key = if is_short { "color" } else { "color-token" };
        let _ = write!(out, " {key}={reference}");
    }
    if ts.text_case != TextCase::Original {
        let _ = write!(out, " case={}", fmt_text_case(ts.text_case));
    }
    if ts.decoration != TextDecoration::None {
        let _ = write!(out, " decoration={}", fmt_text_decoration(ts.decoration));
    }
    let look = ts.decoration_look;
    match look.style {
        DecorationStyle::Solid => {}
        DecorationStyle::Dotted => out.push_str(" decoration-style=dotted"),
        DecorationStyle::Wavy => out.push_str(" decoration-style=wavy"),
    }
    for (key, length) in [
        ("decoration-thickness", look.thickness),
        ("underline-offset", look.offset),
    ] {
        let _ = match length {
            None => Ok(()),
            Some(DecorationLength::Pixels(v)) => write!(out, " {key}={}", fmt_f32(v)),
            Some(DecorationLength::Percent(v)) => write!(out, " {key}={}%", fmt_f32(v)),
        };
    }
    if let Some(color) = look.color {
        let _ = write!(out, " decoration-color={}", format_color(color));
    }
    if let Some(skips) = look.skip_ink {
        let _ = write!(out, " skip-ink={skips}");
    }
    if ts.leading_trim == LeadingTrim::CapHeight {
        out.push_str(" leading-trim=cap-height");
    }
    if let Some(link) = &ts.link {
        format_link(out, link);
    }
    if !ts.opentype_features.is_empty() {
        out.push_str(" opentype={");
        for (i, (tag, val)) in ts.opentype_features.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            write_ident_or_string(out, tag);
            let _ = write!(out, "={val}");
        }
        out.push('}');
    }
}
