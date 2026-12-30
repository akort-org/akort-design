//! Whether a text still is the one that the glyphs in the file were made for.

use crate::ir::{
    AkDesignDocument, DerivedTextGlyph, NodeId, NodeKind, NodeRecord, OccurrenceId, ResolvedView,
    TextData, TextStyle, VariableValue,
};

fn lookup_raw_text_node<'a>(
    doc: &'a AkDesignDocument,
    source_id: &NodeId,
    node: &NodeRecord,
) -> Option<&'a NodeRecord> {
    doc.nodes
        .get(source_id)
        .or_else(|| doc.nodes.get(&node.id))
        .or_else(|| {
            if crate::ir::split_scoped_id(node.id.as_str()).is_some() {
                return None;
            }
            let src = node.source_id.as_ref()?;
            match doc.find_node(src.as_str()) {
                crate::ir::FoundNode::One(id) => doc.nodes.get(&id),
                _ => None,
            }
        })
}

fn baseline_text_style_from_doc<'a>(
    doc: &'a AkDesignDocument,
    raw_node: &NodeRecord,
) -> Option<&'a TextStyle> {
    let find_in_doc = |style_ref: &str| -> Option<&'a TextStyle> {
        let style = doc
            .styles
            .get(style_ref)
            .or_else(|| doc.styles.values().find(|s| s.name == style_ref))?;
        style.text_style.as_ref()
    };
    ["text", "text_style", "textStyle", "style"]
        .into_iter()
        .find_map(|k| raw_node.style_refs.get(k).and_then(|r| find_in_doc(r)))
        .or_else(|| raw_node.style_refs.values().find_map(|r| find_in_doc(r)))
}

fn apply_text_style_overlay(base: &TextStyle, ts: &TextStyle) -> TextStyle {
    let mut out = base.clone();
    if !ts.font.family.is_empty() {
        out.font = ts.font.clone();
        out.font_axes = ts.font_axes.clone();
    }
    if ts.font_size.is_finite() && ts.font_size > 0.0 {
        out.font_size = ts.font_size;
    }
    out.line_height = ts.line_height;
    out.letter_spacing = ts.letter_spacing;
    out.text_case = ts.text_case;
    out.decoration = ts.decoration;
    out.decoration_look = ts.decoration_look;
    out.leading_trim = ts.leading_trim;
    if !ts.opentype_features.is_empty() {
        out.opentype_features = ts.opentype_features.clone();
    }
    out
}

fn expected_baseline_text_style(
    doc: &AkDesignDocument,
    raw_node: &NodeRecord,
) -> Option<TextStyle> {
    let raw_text = raw_node.text.as_ref()?;
    Some(match baseline_text_style_from_doc(doc, raw_node) {
        Some(doc_ts) => apply_text_style_overlay(&raw_text.default_style, doc_ts),
        None => raw_text.default_style.clone(),
    })
}

fn text_shaping_style_matches(a: &TextStyle, b: &TextStyle) -> bool {
    a.font.family.eq_ignore_ascii_case(&b.font.family)
        && a.font.style.eq_ignore_ascii_case(&b.font.style)
        && a.font.weight == b.font.weight
        && a.font.italic == b.font.italic
        && a.font_axes == b.font_axes
        && (a.font_size - b.font_size).abs() <= 1e-3
        && a.line_height == b.line_height
        && a.letter_spacing == b.letter_spacing
        && a.text_case == b.text_case
        && a.decoration == b.decoration
        && a.decoration_look == b.decoration_look
        && a.leading_trim == b.leading_trim
        && a.opentype_features == b.opentype_features
}

pub(super) fn content_differs_from_source(
    doc: &AkDesignDocument,
    source_id: &NodeId,
    node: &NodeRecord,
) -> bool {
    lookup_raw_text_node(doc, source_id, node).is_some_and(|raw| {
        let (raw, shown) = (raw.text.as_ref(), node.text.as_ref());
        raw.map(|text| &text.content) != shown.map(|text| &text.content)
    })
}

pub(super) fn preserved_text_matches_baseline(
    doc: &AkDesignDocument,
    source_id: &NodeId,
    node: &NodeRecord,
    glyphs: &[DerivedTextGlyph],
) -> bool {
    let baseline_differs = lookup_raw_text_node(doc, source_id, node).is_some_and(|raw| {
        match (node.text.as_ref(), raw.text.as_ref()) {
            (Some(cur), Some(orig)) => text_layout_inputs_differ(doc, raw, cur, orig),
            (cur, orig) => cur.is_some() != orig.is_some(),
        }
    });
    let font_size_differs = node.kind == NodeKind::Text
        && node.text.as_ref().is_some_and(|cur| {
            cur.runs.is_empty()
                && glyphs.first().is_some_and(|g| {
                    g.font_size.is_finite()
                        && g.font_size > 0.0
                        && (g.font_size - cur.default_style.font_size).abs() > 1e-2
                })
        });
    !baseline_differs && !font_size_differs
}

fn text_layout_inputs_differ(
    doc: &AkDesignDocument,
    raw: &NodeRecord,
    cur: &TextData,
    orig: &TextData,
) -> bool {
    cur.content != orig.content
        || cur.align != orig.align
        || cur.align_vertical != orig.align_vertical
        || cur.auto_resize != orig.auto_resize
        || (cur.paragraph_spacing - orig.paragraph_spacing).abs() > 1e-3
        || cur.hanging_punctuation != orig.hanging_punctuation
        || (cur.paragraph_indent - orig.paragraph_indent).abs() > 1e-3
        || cur.list != orig.list
        || cur.max_lines != orig.max_lines
        || (!text_shaping_style_matches(&cur.default_style, &orig.default_style)
            && !expected_baseline_text_style(doc, raw)
                .is_some_and(|exp| text_shaping_style_matches(&cur.default_style, &exp)))
        || cur.runs.len() != orig.runs.len()
        || cur.runs.iter().zip(orig.runs.iter()).any(|(cr, or)| {
            cr.start != or.start
                || cr.end != or.end
                || !text_shaping_style_matches(&cr.style, &or.style)
        })
}

fn has_text_altering_binding_for_key(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    raw_node: Option<&NodeRecord>,
    key: &OccurrenceId,
) -> bool {
    let raw_text = raw_node.and_then(|n| n.text.as_ref());
    let expected = || raw_node.and_then(|n| expected_baseline_text_style(doc, n));
    let value_alters = |prop: &str, val: &VariableValue| match prop {
        "text" | "text.content" | "characters" => {
            !matches!(val, VariableValue::String(s) if raw_text.is_some_and(|t| t.content == *s))
        }
        "text.font_size" | "font_size" | "fontSize" => {
            !matches!(val, VariableValue::Float(v) if v.is_finite()
                && expected().is_some_and(|s| (s.font_size - *v).abs() <= 1e-3))
        }
        _ => false,
    };
    let style_alters = |style: &TextStyle| match (raw_text, expected()) {
        (Some(text), Some(expected)) => {
            let materialized = apply_text_style_overlay(&text.default_style, style);
            !text_shaping_style_matches(&materialized, &expected)
        }
        _ => true,
    };
    let bindings = &resolved.bindings;
    bindings.node_values.get(key).is_some_and(|props| {
        props
            .iter()
            .any(|(prop, val)| value_alters(prop.as_str(), val))
    }) || bindings.resolved_styles.get(key).is_some_and(|styles| {
        styles
            .values()
            .any(|snap| snap.text_style.as_ref().is_some_and(style_alters))
    })
}

pub(super) fn has_text_altering_binding(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
    node: &NodeRecord,
) -> bool {
    if resolved.bindings.node_values.is_empty() && resolved.bindings.resolved_styles.is_empty() {
        return false;
    }
    let raw_node = lookup_raw_text_node(doc, source_id, node);
    let check = |k: &OccurrenceId| has_text_altering_binding_for_key(doc, resolved, raw_node, k);
    let prefix = occ_id.as_str().rsplit_once('/').map(|(prefix, _)| prefix);
    let own_ids = [
        Some(node.id.as_str()),
        Some(source_id.as_str()),
        node.source_id.as_ref().map(|src| src.as_str()),
    ];
    check(occ_id)
        || own_ids.into_iter().flatten().any(|id| {
            check(&OccurrenceId::new(id))
                || prefix.is_some_and(|p| check(&OccurrenceId::new(format!("{p}/{id}"))))
        })
}
