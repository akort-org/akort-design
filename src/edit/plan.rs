//! Byte-range planners for each [`EditOp`] against a parsed [`ModuleSyntax`].

use std::ops::Range;

use crate::ir::{
    AkDesignDocument, BindingField, NodeId, NodeKind, NodeRecord, OverrideValue, Paint, PaintKind,
    binding_covers_field, effective_binding, normalize_f32,
};
use crate::lang::formatter::{escape_str, fmt_f32};
use crate::lang::lexer::{Token, TokenKind, lex_with_limits};
use crate::lang::parser::syntax::{AttrSyntax, ModuleSyntax, NodeSyntax, TokenSyntax};
use crate::limits::DesignLimits;

use super::op::{
    EditOp, EditRefusal, FillValue, OverrideEdit, TextChange, check_override_fills,
    format_fill_value, format_ident_or_string, format_override_edit, format_variable_value,
    override_matches, validate_token_value,
};
use super::source_patch::{check_bound_field, has_linear_transform};

pub(super) struct OpPlan {
    pub(super) raw_edits: Vec<TextChange>,
    pub(super) header_fill_binding: bool,
}

fn plain_plan(raw_edits: Vec<TextChange>) -> OpPlan {
    OpPlan {
        raw_edits,
        header_fill_binding: false,
    }
}

pub(super) fn plan_op(
    source: &str,
    file: Option<&str>,
    doc: &AkDesignDocument,
    syntax: &ModuleSyntax,
    op: &EditOp,
    limits: &DesignLimits,
) -> Result<OpPlan, EditRefusal> {
    match op {
        EditOp::MoveNode { node, x, y } => plan_move(node, *x, *y, doc, syntax),
        EditOp::ResizeNode {
            node,
            width,
            height,
        } => plan_resize(source, file, node, *width, *height, doc, syntax, limits),
        EditOp::SetFill { node, index, value } => {
            plan_fill(source, file, node, *index, value, doc, syntax, limits)
        }
        EditOp::SetOpacity { node, opacity } => plan_header_attr(
            node,
            "opacity",
            BindingField::Opacity,
            fmt_f32(*opacity),
            doc,
            syntax,
        ),
        EditOp::SetText { node, content } => plan_header_attr(
            node,
            "content",
            BindingField::TextContent,
            format!("\"{}\"", escape_str(content)),
            doc,
            syntax,
        ),
        EditOp::SetOverride {
            instance,
            target_path,
            value,
        } => plan_override(
            source,
            file,
            instance,
            target_path,
            value,
            doc,
            syntax,
            limits,
        ),
        EditOp::SetToken {
            collection,
            name,
            mode,
            value,
        } => plan_token(
            source,
            file,
            collection,
            name,
            mode.as_deref(),
            value,
            doc,
            syntax,
            limits,
        ),
    }
}

fn plan_header_attr(
    node_id: &NodeId,
    key: &str,
    binding: BindingField,
    formatted: String,
    doc: &AkDesignDocument,
    syntax: &ModuleSyntax,
) -> Result<OpPlan, EditRefusal> {
    let rec = doc.nodes.get(node_id).ok_or(EditRefusal::NodeNotFound)?;
    let ns = syntax.nodes.get(node_id).ok_or(EditRefusal::NodeNotFound)?;
    check_bound_field(rec, binding)?;
    let edit = match find_last_attr(ns, key) {
        Some(attr) => TextChange {
            range: attr.value.clone(),
            inserted: formatted,
        },
        None => TextChange {
            range: ns.header_end..ns.header_end,
            inserted: format!(" {key}={formatted}"),
        },
    };
    Ok(plain_plan(vec![edit]))
}

fn plan_move(
    node_id: &NodeId,
    x: f32,
    y: f32,
    doc: &AkDesignDocument,
    syntax: &ModuleSyntax,
) -> Result<OpPlan, EditRefusal> {
    let rec = doc.nodes.get(node_id).ok_or(EditRefusal::NodeNotFound)?;
    let ns = syntax.nodes.get(node_id).ok_or(EditRefusal::NodeNotFound)?;
    if rec.matrix.is_some()
        || has_linear_transform(rec)
        || ns
            .attrs
            .iter()
            .any(|a| a.key == "transform" || a.key == "matrix")
    {
        return Err(EditRefusal::PlacedByMatrix);
    }

    let mut edits = Vec::new();
    let mut inserts = String::new();
    for (key, val) in [("x", x), ("y", y)] {
        let formatted = fmt_f32(val);
        if let Some(attr) = find_last_attr(ns, key) {
            edits.push(TextChange {
                range: attr.value.clone(),
                inserted: formatted,
            });
        } else {
            inserts.push_str(&format!(" {key}={formatted}"));
        }
    }
    if !inserts.is_empty() {
        edits.push(TextChange {
            range: ns.header_end..ns.header_end,
            inserted: inserts,
        });
    }
    Ok(plain_plan(edits))
}

#[allow(clippy::too_many_arguments)]
fn plan_resize(
    source: &str,
    file: Option<&str>,
    node_id: &NodeId,
    width: f32,
    height: f32,
    doc: &AkDesignDocument,
    syntax: &ModuleSyntax,
    limits: &DesignLimits,
) -> Result<OpPlan, EditRefusal> {
    let rec = doc.nodes.get(node_id).ok_or(EditRefusal::NodeNotFound)?;
    let ns = syntax.nodes.get(node_id).ok_or(EditRefusal::NodeNotFound)?;
    let is_text = matches!(rec.kind, NodeKind::Text | NodeKind::TextPath);
    let last_w = ns
        .attrs
        .iter()
        .enumerate()
        .rev()
        .find(|(_, a)| matches!(a.key.as_str(), "w" | "width"));
    let last_h = ns
        .attrs
        .iter()
        .enumerate()
        .rev()
        .find(|(_, a)| matches!(a.key.as_str(), "h" | "height"));
    let last_size = (!is_text)
        .then(|| {
            ns.attrs
                .iter()
                .enumerate()
                .rev()
                .find(|(_, a)| a.key == "size")
        })
        .flatten();

    let (w_fmt, h_fmt) = (fmt_f32(width), fmt_f32(height));
    let mut edits = Vec::new();
    let mut inserts = String::new();

    let size_controls_w = last_size.is_some_and(|(si, _)| last_w.is_none_or(|(wi, _)| si > wi));
    let size_controls_h = last_size.is_some_and(|(si, _)| last_h.is_none_or(|(hi, _)| si > hi));

    if size_controls_w && size_controls_h {
        let (_, size_attr) = last_size.ok_or(EditRefusal::NodeNotFound)?;
        if normalize_f32(width) == normalize_f32(height) {
            edits.push(TextChange {
                range: size_attr.value.clone(),
                inserted: w_fmt,
            });
        } else {
            let key_span =
                find_attr_key_span(source, file, ns.span.start, &size_attr.value, limits)
                    .ok_or_else(|| {
                        EditRefusal::InvalidValue("cannot locate `size=` key".to_owned())
                    })?;
            edits.push(TextChange {
                range: key_span,
                inserted: "w".to_owned(),
            });
            edits.push(TextChange {
                range: size_attr.value.clone(),
                inserted: format!("{w_fmt} h={h_fmt}"),
            });
        }
        return Ok(plain_plan(edits));
    }

    let eff_w = if size_controls_w {
        last_size.map(|(_, a)| a)
    } else {
        last_w.map(|(_, a)| a)
    };
    let eff_h = if size_controls_h {
        last_size.map(|(_, a)| a)
    } else {
        last_h.map(|(_, a)| a)
    };

    for (found, key, val) in [(eff_w, "w", w_fmt), (eff_h, "h", h_fmt)] {
        if let Some(attr) = found {
            edits.push(TextChange {
                range: attr.value.clone(),
                inserted: val,
            });
        } else {
            inserts.push_str(&format!(" {key}={val}"));
        }
    }
    if !inserts.is_empty() {
        edits.push(TextChange {
            range: ns.header_end..ns.header_end,
            inserted: inserts,
        });
    }
    Ok(plain_plan(edits))
}

#[allow(clippy::too_many_arguments)]
fn plan_fill(
    source: &str,
    file: Option<&str>,
    node_id: &NodeId,
    index: usize,
    value: &FillValue,
    doc: &AkDesignDocument,
    syntax: &ModuleSyntax,
    limits: &DesignLimits,
) -> Result<OpPlan, EditRefusal> {
    let rec = doc.nodes.get(node_id).ok_or(EditRefusal::NodeNotFound)?;
    let ns = syntax.nodes.get(node_id).ok_or(EditRefusal::NodeNotFound)?;
    if let Some(tok) = effective_binding(&rec.variable_bindings.fields, BindingField::Fill(index))
        && has_bind_directive_covering(ns, BindingField::Fill(index))
    {
        return Err(EditRefusal::BoundToToken {
            token: tok.to_owned(),
        });
    }

    let formatted = format_fill_value(value);
    if index < rec.fills.len() {
        let fill_syn = ns.fills.get(index).ok_or(EditRefusal::NoSolidFill)?;
        let Some(range) = fill_syn.color.clone() else {
            if fill_syn.is_token {
                let token = match &rec.fills[index].kind {
                    PaintKind::Solid {
                        token_ref: Some(tok),
                        ..
                    } => tok.clone(),
                    _ => {
                        effective_binding(&rec.variable_bindings.fields, BindingField::Fill(index))
                            .unwrap_or_default()
                            .to_owned()
                    }
                };
                return Err(EditRefusal::BoundToToken { token });
            }
            return Err(EditRefusal::NoSolidFill);
        };

        let in_header = range.start < ns.header_end;
        if in_header && matches!(value, FillValue::Token(_)) {
            let first_solid = rec
                .fills
                .iter()
                .position(|p| matches!(p.kind, PaintKind::Solid { .. }));
            let later_header_token = header_fill_token_after(ns, rec, index);
            if index == 0 && first_solid == Some(0) {
                if let Some(tok) = later_header_token {
                    return Err(EditRefusal::BoundToToken { token: tok });
                }
                return Ok(OpPlan {
                    raw_edits: vec![TextChange {
                        range,
                        inserted: formatted,
                    }],
                    header_fill_binding: true,
                });
            }
            if matches!(
                rec.fills[index].kind,
                PaintKind::Solid {
                    token_ref: Some(_),
                    ..
                }
            ) {
                return Err(EditRefusal::InvalidValue(
                    "header fill token also binds the first fill".to_owned(),
                ));
            }
            return plan_move_header_fill_to_body(
                source, file, ns, index, &range, &formatted, limits,
            );
        }

        return Ok(plain_plan(vec![TextChange {
            range,
            inserted: formatted,
        }]));
    }

    if rec.fills.is_empty() && index == 0 {
        if let Some(tok) = effective_binding(&rec.variable_bindings.fields, BindingField::Fill(0)) {
            return Err(EditRefusal::BoundToToken {
                token: tok.to_owned(),
            });
        }
        let header_fill_binding = matches!(value, FillValue::Token(_));
        let edit = if rec.text.as_ref().is_some_and(|t| t.no_fill)
            && let Some(attr) = find_last_attr(ns, "fill")
        {
            TextChange {
                range: attr.value.clone(),
                inserted: formatted,
            }
        } else {
            TextChange {
                range: ns.header_end..ns.header_end,
                inserted: format!(" fill={formatted}"),
            }
        };
        return Ok(OpPlan {
            raw_edits: vec![edit],
            header_fill_binding,
        });
    }

    Err(EditRefusal::NoSolidFill)
}

fn has_bind_directive_covering(ns: &NodeSyntax, field: BindingField) -> bool {
    ns.attrs.iter().any(|attr| {
        attr.key
            .strip_prefix("bind:")
            .is_some_and(|raw| binding_covers_field(raw, field))
    })
}

fn header_fill_token_after(
    ns: &NodeSyntax,
    rec: &NodeRecord,
    after_index: usize,
) -> Option<String> {
    let mut last_tok: Option<String> = None;
    for (i, fs) in ns.fills.iter().enumerate().skip(after_index + 1) {
        let Some(r) = &fs.color else {
            continue;
        };
        if r.start >= ns.header_end {
            break;
        }
        if let Some(Paint {
            kind:
                PaintKind::Solid {
                    token_ref: Some(tok),
                    ..
                },
            ..
        }) = rec.fills.get(i)
        {
            last_tok = Some(tok.clone());
        }
    }
    last_tok
}

/// Moves the last header fill into the first line of the node body so `$token` does not trigger the header's implicit fill-0 binding.
fn plan_move_header_fill_to_body(
    source: &str,
    file: Option<&str>,
    ns: &NodeSyntax,
    index: usize,
    value_range: &Range<usize>,
    formatted: &str,
    limits: &DesignLimits,
) -> Result<OpPlan, EditRefusal> {
    let last_header_fill = ns
        .fills
        .iter()
        .enumerate()
        .rev()
        .find(|(_, fs)| fs.color.as_ref().is_some_and(|r| r.start < ns.header_end))
        .map(|(i, _)| i);
    if last_header_fill != Some(index) {
        return Err(EditRefusal::InvalidValue(
            "cannot bind a non-last header fill to a token without binding fill 0 or reordering fills"
                .to_owned(),
        ));
    }

    let key_span = find_attr_key_span(source, file, ns.span.start, value_range, limits)
        .ok_or_else(|| {
            EditRefusal::InvalidValue("cannot locate header fill attribute".to_owned())
        })?;
    let bytes = source.as_bytes();
    let mut remove_start = key_span.start;
    while remove_start > ns.span.start && matches!(bytes[remove_start - 1], b' ' | b'\t') {
        remove_start -= 1;
    }

    let nl = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let base_indent = line_indent_at(source, ns.span.start);
    let child_indent = format!("{base_indent}  ");

    if let Some(body) = &ns.body {
        let after_brace = body.start + 1;
        let insert = if source[after_brace..].starts_with("\r\n") {
            let at = after_brace + 2;
            TextChange {
                range: at..at,
                inserted: format!("{child_indent}fill {formatted}{nl}"),
            }
        } else if source[after_brace..].starts_with('\n') {
            let at = after_brace + 1;
            TextChange {
                range: at..at,
                inserted: format!("{child_indent}fill {formatted}{nl}"),
            }
        } else {
            TextChange {
                range: after_brace..after_brace,
                inserted: format!(" fill {formatted}"),
            }
        };
        return Ok(plain_plan(vec![
            TextChange {
                range: remove_start..value_range.end,
                inserted: String::new(),
            },
            insert,
        ]));
    }

    let body_block = format!(" {{{nl}{child_indent}fill {formatted}{nl}{base_indent}}}");
    if value_range.end == ns.header_end {
        return Ok(plain_plan(vec![TextChange {
            range: remove_start..value_range.end,
            inserted: body_block,
        }]));
    }
    Ok(plain_plan(vec![
        TextChange {
            range: remove_start..value_range.end,
            inserted: String::new(),
        },
        TextChange {
            range: ns.header_end..ns.header_end,
            inserted: body_block,
        },
    ]))
}

#[allow(clippy::too_many_arguments)]
fn plan_override(
    source: &str,
    file: Option<&str>,
    instance_id: &NodeId,
    target_path: &str,
    value: &OverrideEdit,
    doc: &AkDesignDocument,
    syntax: &ModuleSyntax,
    limits: &DesignLimits,
) -> Result<OpPlan, EditRefusal> {
    let rec = doc
        .nodes
        .get(instance_id)
        .ok_or(EditRefusal::NodeNotFound)?;
    let ns = syntax
        .nodes
        .get(instance_id)
        .ok_or(EditRefusal::NodeNotFound)?;
    let (key, formatted_value) = format_override_edit(value);

    if let Some((idx, ov_syn)) = ns.overrides.iter().enumerate().rev().find(|(i, ov_syn)| {
        ov_syn.target_path == target_path
            && rec
                .instance_overrides
                .get(*i)
                .is_some_and(|ov| override_matches(&ov.value, value))
            && (ov_syn.key.as_deref() == Some(key)
                || (ov_syn.key.is_none() && matches!(value, OverrideEdit::Fill(_))))
    }) {
        if let (Some(OverrideValue::Fills(paints)), OverrideEdit::Fill(fv)) =
            (rec.instance_overrides.get(idx).map(|ov| &ov.value), value)
        {
            check_override_fills(paints, fv)?;
        }
        let range = ov_syn.value.clone().ok_or_else(|| {
            EditRefusal::InvalidValue("override value range unavailable".to_owned())
        })?;
        if ov_syn.key.is_none()
            && let Some(narrow) =
                narrow_fill_override_block(source, file, &range, &formatted_value, limits)
        {
            return Ok(plain_plan(vec![narrow]));
        }
        let inserted = if ov_syn.key.is_none() {
            format!("{key}={formatted_value}")
        } else {
            formatted_value
        };
        return Ok(plain_plan(vec![TextChange { range, inserted }]));
    }

    let nl = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let base_indent = line_indent_at(source, ns.span.start);
    let child_indent = format!("{base_indent}  ");
    let line = format!(
        "override \"{}\" {key}={formatted_value}",
        escape_str(target_path)
    );

    let edit = if let Some(body) = &ns.body {
        let close_pos = body.end.saturating_sub(1);
        let line_start = source[..close_pos].rfind('\n').map_or(0, |pos| pos + 1);
        if source[line_start..close_pos]
            .bytes()
            .all(|b| b == b' ' || b == b'\t')
        {
            TextChange {
                range: line_start..line_start,
                inserted: format!("{child_indent}{line}{nl}"),
            }
        } else {
            TextChange {
                range: close_pos..close_pos,
                inserted: format!("{nl}{child_indent}{line}{nl}{base_indent}"),
            }
        }
    } else {
        TextChange {
            range: ns.header_end..ns.header_end,
            inserted: format!(" {{{nl}{child_indent}{line}{nl}{base_indent}}}"),
        }
    };
    Ok(plain_plan(vec![edit]))
}

/// Narrows an `override "target" { ... }` fill block edit to the inner color/token value so surrounding trivia and comments stay intact.
fn narrow_fill_override_block(
    source: &str,
    file: Option<&str>,
    block_range: &Range<usize>,
    formatted_value: &str,
    limits: &DesignLimits,
) -> Option<TextChange> {
    let slice = source.get(block_range.clone())?;
    let tokens = lex_with_limits(slice, file, limits).ok()?;
    if tokens.len() < 3
        || tokens.first()?.kind != TokenKind::LBrace
        || tokens.get(tokens.len() - 2)?.kind != TokenKind::RBrace
    {
        return None;
    }
    let rbrace_idx = tokens.len() - 2;
    if rbrace_idx == 1 {
        let insert_at = block_range.start + tokens[rbrace_idx].start_byte;
        let prev_is_ws = source
            .as_bytes()
            .get(insert_at.saturating_sub(1))
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'));
        let inserted = if prev_is_ws {
            format!("fill {formatted_value} ")
        } else {
            format!(" fill {formatted_value} ")
        };
        return Some(TextChange {
            range: insert_at..insert_at,
            inserted,
        });
    }
    if !matches!(&tokens[1].kind, TokenKind::Ident(k) if k == "fill") {
        return None;
    }

    let (head_color, solid_end, mut idx) = match scan_paint_value(&tokens, 2, rbrace_idx) {
        Some((span, next)) => (Some(span), None, next),
        None if matches!(&tokens.get(2)?.kind, TokenKind::Ident(s) if s == "solid") => {
            (None, Some(tokens[2].end_byte), 3)
        }
        None => return None,
    };

    let mut color_attr: Option<Range<usize>> = None;
    let mut color_attr_count = 0usize;
    while idx < rbrace_idx {
        let TokenKind::Ident(attr_key) = &tokens[idx].kind else {
            return None;
        };
        if tokens.get(idx + 1).map(|t| &t.kind) != Some(&TokenKind::Eq) {
            return None;
        }
        let val_idx = idx + 2;
        if val_idx >= rbrace_idx {
            return None;
        }
        let (val_span, next) = scan_attr_value(&tokens, val_idx, rbrace_idx)?;
        if attr_key == "color" {
            color_attr = Some(val_span);
            color_attr_count += 1;
        }
        idx = next;
    }

    if let Some(rel) = head_color {
        if color_attr_count > 0 {
            return None;
        }
        return Some(TextChange {
            range: (block_range.start + rel.start)..(block_range.start + rel.end),
            inserted: formatted_value.to_owned(),
        });
    }
    if color_attr_count == 1
        && let Some(rel) = color_attr
    {
        return Some(TextChange {
            range: (block_range.start + rel.start)..(block_range.start + rel.end),
            inserted: formatted_value.to_owned(),
        });
    }
    if color_attr_count == 0
        && let Some(end) = solid_end
    {
        let at = block_range.start + end;
        return Some(TextChange {
            range: at..at,
            inserted: format!(" color={formatted_value}"),
        });
    }
    None
}

fn scan_paint_value(tokens: &[Token], start: usize, limit: usize) -> Option<(Range<usize>, usize)> {
    let tok = tokens.get(start)?;
    match &tok.kind {
        TokenKind::HexColor(_) | TokenKind::TokenRef(_) => {
            Some((tok.start_byte..tok.end_byte, start + 1))
        }
        TokenKind::Ident(name)
            if (name == "rgb" || name == "rgba")
                && tokens.get(start + 1).map(|t| &t.kind) == Some(&TokenKind::LParen) =>
        {
            let mut j = start + 2;
            while j < limit && tokens[j].kind != TokenKind::RParen {
                j += 1;
            }
            if j >= limit {
                return None;
            }
            Some((tok.start_byte..tokens[j].end_byte, j + 1))
        }
        _ => None,
    }
}

fn scan_attr_value(tokens: &[Token], start: usize, limit: usize) -> Option<(Range<usize>, usize)> {
    if let Some(found) = scan_paint_value(tokens, start, limit) {
        return Some(found);
    }
    let tok = tokens.get(start)?;
    match &tok.kind {
        TokenKind::Ident(_) | TokenKind::StringLit(_) | TokenKind::Number(_) => {
            if tokens.get(start + 1).map(|t| &t.kind) == Some(&TokenKind::Percent) {
                Some((tok.start_byte..tokens[start + 1].end_byte, start + 2))
            } else {
                Some((tok.start_byte..tok.end_byte, start + 1))
            }
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn plan_token(
    source: &str,
    file: Option<&str>,
    collection: &str,
    name: &str,
    mode: Option<&str>,
    value: &crate::ir::VariableValue,
    doc: &AkDesignDocument,
    syntax: &ModuleSyntax,
    limits: &DesignLimits,
) -> Result<OpPlan, EditRefusal> {
    let col = doc
        .collections
        .get(collection)
        .ok_or(EditRefusal::TokenNotFound)?;
    let var = col.variables.get(name).ok_or(EditRefusal::TokenNotFound)?;
    let effective_mode = mode.unwrap_or(col.default_mode.as_str());
    let is_default_mode = effective_mode == col.default_mode;
    validate_token_value(var.var_type, value)?;

    let entries: Vec<&TokenSyntax> = syntax
        .tokens
        .iter()
        .filter(|t| t.collection == collection && t.name == name)
        .collect();
    if entries.is_empty() {
        return Err(EditRefusal::TokenNotFound);
    }

    let formatted = format_variable_value(value, collection);
    let file_label = file.unwrap_or_default().to_owned();
    let matching_existing: Vec<Range<usize>> = entries
        .iter()
        .filter_map(|t| {
            t.modes
                .get(effective_mode)
                .cloned()
                .or_else(|| is_default_mode.then(|| t.default.clone()).flatten())
        })
        .collect();

    if matching_existing.len() > 1 {
        return Err(EditRefusal::SeveralDeclarations {
            files: vec![file_label; matching_existing.len()],
        });
    }
    if let Some(range) = matching_existing.into_iter().next() {
        return Ok(plain_plan(vec![TextChange {
            range,
            inserted: formatted,
        }]));
    }

    let theme_blocks = scan_theme_override_blocks(source, file, limits);
    let declarations: Vec<&TokenSyntax> = entries
        .iter()
        .copied()
        .filter(|t| {
            t.default.is_some() || !theme_blocks.iter().any(|(range, _)| range.contains(&t.end))
        })
        .collect();
    if declarations.is_empty() {
        return Err(EditRefusal::InvalidValue(
            "cannot add a new mode to a theme-override entry".to_owned(),
        ));
    }
    if declarations.len() > 1 {
        return Err(EditRefusal::SeveralDeclarations {
            files: vec![file_label; declarations.len()],
        });
    }
    let decl = declarations[0];
    if !col.modes.iter().any(|m| m.name == effective_mode)
        && theme_blocks
            .iter()
            .any(|(range, target)| range.start >= decl.end && target.as_deref() == Some(collection))
    {
        return Err(EditRefusal::InvalidValue(
            "cannot add a new mode before a later theme-override block for this collection"
                .to_owned(),
        ));
    }
    let mode_key = format_ident_or_string(effective_mode);
    Ok(plain_plan(vec![TextChange {
        range: decl.end..decl.end,
        inserted: format!(" {mode_key}={formatted}"),
    }]))
}

fn scan_theme_override_blocks(
    source: &str,
    file: Option<&str>,
    limits: &DesignLimits,
) -> Vec<(Range<usize>, Option<String>)> {
    let Ok(tokens) = lex_with_limits(source, file, limits) else {
        return Vec::new();
    };
    let mut blocks = Vec::new();
    let mut stack: Vec<Option<(usize, Option<String>)>> = Vec::new();
    let mut pending: Option<Option<String>> = None;
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = &tokens[i];
        match &tok.kind {
            TokenKind::Ident(s) if stack.len() <= 1 && (s == "theme-override" || s == "theme") => {
                let mut j = i + 1;
                let mut target = match tokens.get(j).map(|t| &t.kind) {
                    Some(TokenKind::Ident(n) | TokenKind::StringLit(n)) => {
                        j += 1;
                        Some(n.clone())
                    }
                    _ => None,
                };
                while let Some(t) = tokens.get(j) {
                    if matches!(t.kind, TokenKind::LBrace | TokenKind::Eof) {
                        break;
                    }
                    if matches!(&t.kind, TokenKind::Ident(k) if k == "base" || k == "collection")
                        && matches!(tokens.get(j + 1).map(|t| &t.kind), Some(TokenKind::Eq))
                        && let Some(TokenKind::Ident(n) | TokenKind::StringLit(n)) =
                            tokens.get(j + 2).map(|t| &t.kind)
                    {
                        target = Some(n.clone());
                        j += 3;
                        continue;
                    }
                    j += 1;
                }
                pending = Some(target);
                i = j;
                continue;
            }
            TokenKind::Ident(s)
                if stack.len() <= 1
                    && matches!(
                        s.as_str(),
                        "design"
                            | "tokens"
                            | "styles"
                            | "code-connect"
                            | "page"
                            | "internal-components"
                    ) =>
            {
                pending = None;
            }
            TokenKind::LBrace => {
                stack.push(pending.take().map(|target| (tok.start_byte, target)));
            }
            TokenKind::RBrace => {
                if let Some(Some((start, target))) = stack.pop() {
                    blocks.push((start..tok.end_byte, target));
                }
                pending = None;
            }
            _ => {}
        }
        i += 1;
    }
    blocks
}

fn find_last_attr<'a>(ns: &'a NodeSyntax, key: &str) -> Option<&'a AttrSyntax> {
    ns.attrs.iter().rev().find(|a| a.key == key)
}

fn find_attr_key_span(
    source: &str,
    file: Option<&str>,
    search_start: usize,
    value_range: &Range<usize>,
    limits: &DesignLimits,
) -> Option<Range<usize>> {
    let slice = source.get(search_start..value_range.end)?;
    let tokens = lex_with_limits(slice, file, limits).ok()?;
    let val_rel_start = value_range.start.checked_sub(search_start)?;
    let val_pos = tokens.iter().position(|t| t.start_byte == val_rel_start)?;
    if val_pos < 2 {
        return None;
    }
    let (key_tok, eq_tok) = (&tokens[val_pos - 2], &tokens[val_pos - 1]);
    (eq_tok.kind == TokenKind::Eq && matches!(key_tok.kind, TokenKind::Ident(_)))
        .then_some((search_start + key_tok.start_byte)..(search_start + key_tok.end_byte))
}

fn line_indent_at(source: &str, byte_pos: usize) -> &str {
    let line_start = source[..byte_pos].rfind('\n').map_or(0, |pos| pos + 1);
    let prefix = &source[line_start..byte_pos];
    let len = prefix
        .bytes()
        .take_while(|b| *b == b' ' || *b == b'\t')
        .count();
    &prefix[..len]
}
