//! Byte-range planners for each [`EditOp`] against a parsed [`ModuleSyntax`].

use std::ops::Range;

use crate::ir::{
    AkDesignDocument, BindingField, NodeId, NodeKind, NodeRecord, OverrideValue, Paint, PaintKind,
    binding_covers_field, effective_binding, normalize_f32,
};
use crate::lang::formatter::{escape_str, fmt_f32};
use crate::lang::lexer::{TokenKind, lex_with_limits};
use crate::lang::parser::syntax::{AttrSyntax, ModuleSyntax, NodeSyntax};
use crate::limits::DesignLimits;

use super::op::{
    EditOp, EditRefusal, FillValue, OverrideEdit, TextChange, check_override_fills,
    format_fill_value, format_override_edit, override_matches,
};
use super::paint::{find_block_paint, plan_solid_paint};
use super::place::{create_body, insert_first_in_body, insert_last_in_body, keep_tokens_apart};
use super::plan_token::plan_token;
use super::source_patch::{check_bound_field, has_linear_transform};

pub(super) struct OpPlan {
    pub(super) raw_edits: Vec<TextChange>,
    pub(super) header_fill_binding: bool,
}

pub(super) fn plain_plan(raw_edits: Vec<TextChange>) -> OpPlan {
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
    let mut plan = plan_edits(source, file, doc, syntax, op, limits)?;
    keep_tokens_apart(source, &mut plan.raw_edits);
    Ok(plan)
}

fn plan_edits(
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
        EditOp::SetText { node, content } => {
            check_list_lines(source, file, node, content, syntax, limits)?;
            plan_header_attr(
                node,
                "content",
                BindingField::TextContent,
                format!("\"{}\"", escape_str(content)),
                doc,
                syntax,
            )
        }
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

/// `list=[...]` may not speak of more lines than the text has.
fn check_list_lines(
    source: &str,
    file: Option<&str>,
    node: &NodeId,
    content: &str,
    syntax: &ModuleSyntax,
    limits: &DesignLimits,
) -> Result<(), EditRefusal> {
    let ns = syntax.nodes.get(node).ok_or(EditRefusal::NodeNotFound)?;
    let lists = ns.attrs.iter().rev().filter(|attr| attr.key == "list");
    let mut values = lists.map(|attr| &source[attr.value.clone()]);
    let Some(list) = values.find(|value| value.starts_with('[')) else {
        return Ok(());
    };
    let tokens = lex_with_limits(list, file, limits)
        .map_err(|err| EditRefusal::InvalidValue(err.to_string()))?;
    let entries = tokens
        .iter()
        .filter(|token| matches!(token.kind, TokenKind::Ident(_)))
        .count();
    let lines = content.split('\n').count();
    if entries > lines {
        return Err(EditRefusal::InvalidValue(format!(
            "`list` of the node speaks of {entries} lines, but the new text has {lines}"
        )));
    }
    Ok(())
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

    if index < rec.fills.len() {
        let fill = ns.fills.get(index).ok_or(EditRefusal::NoSolidFill)?;
        let in_header = fill.paint.start < ns.header_end;
        let mut header_fill_binding = false;
        if in_header && matches!(value, FillValue::Token(_)) {
            if index != 0 {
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
                let edits = plan_move_header_fill_to_body(
                    source,
                    file,
                    ns,
                    index,
                    &format_fill_value(value),
                    limits,
                )?;
                return Ok(plain_plan(edits));
            }
            if let Some(token) = header_fill_token_after(ns, rec, index) {
                return Err(EditRefusal::BoundToToken { token });
            }
            header_fill_binding = true;
        }
        return Ok(OpPlan {
            raw_edits: plan_solid_paint(source, file, &fill.paint, value, limits)?,
            header_fill_binding,
        });
    }

    if rec.fills.is_empty() && index == 0 {
        if let Some(tok) = effective_binding(&rec.variable_bindings.fields, BindingField::Fill(0)) {
            return Err(EditRefusal::BoundToToken {
                token: tok.to_owned(),
            });
        }
        let formatted = format_fill_value(value);
        let mut none_attrs: Vec<&AttrSyntax> = ns
            .attrs
            .iter()
            .filter(|attr| attr.key == "fill" && &source[attr.value.clone()] == "none")
            .collect();
        let raw_edits = match none_attrs.pop() {
            Some(last) => {
                let mut edits = vec![TextChange {
                    range: last.value.clone(),
                    inserted: formatted,
                }];
                for attr in none_attrs {
                    edits.push(remove_header_attr(source, file, ns, &attr.value, limits)?);
                }
                edits
            }
            None => vec![TextChange {
                range: ns.header_end..ns.header_end,
                inserted: format!(" fill={formatted}"),
            }],
        };
        return Ok(OpPlan {
            raw_edits,
            header_fill_binding: matches!(value, FillValue::Token(_)),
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
    let header_fills = ns
        .fills
        .iter()
        .take_while(|fs| fs.paint.start < ns.header_end);
    for (i, _) in header_fills.enumerate().skip(after_index + 1) {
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

/// Moves the last header fill to the front of the node body so `$token` does not trigger the header's implicit fill-0 binding.
fn plan_move_header_fill_to_body(
    source: &str,
    file: Option<&str>,
    ns: &NodeSyntax,
    index: usize,
    formatted: &str,
    limits: &DesignLimits,
) -> Result<Vec<TextChange>, EditRefusal> {
    let last_header_fill = ns
        .fills
        .iter()
        .rposition(|fill| fill.paint.start < ns.header_end);
    if last_header_fill != Some(index) {
        return Err(EditRefusal::InvalidValue(
            "cannot bind a non-last header fill to a token without binding fill 0 or reordering fills"
                .to_owned(),
        ));
    }
    let removal = remove_header_attr(source, file, ns, &ns.fills[index].paint, limits)?;
    let line = format!("fill {formatted}");
    let insertion = match &ns.body {
        Some(body) => insert_first_in_body(source, ns, body, &line),
        None => create_body(source, ns, &line),
    };
    Ok(vec![removal, insertion])
}

/// Removes `key=value` from a header together with the blanks before it.
fn remove_header_attr(
    source: &str,
    file: Option<&str>,
    ns: &NodeSyntax,
    value: &Range<usize>,
    limits: &DesignLimits,
) -> Result<TextChange, EditRefusal> {
    let key = find_attr_key_span(source, file, ns.span.start, value, limits)
        .ok_or_else(|| EditRefusal::InvalidValue("cannot locate header attribute".to_owned()))?;
    let before = source[ns.span.start..key.start].trim_end_matches([' ', '\t']);
    Ok(TextChange {
        range: ns.span.start + before.len()..value.end,
        inserted: String::new(),
    })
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
        let range = ov_syn.value.clone().ok_or_else(|| {
            EditRefusal::InvalidValue("override value range unavailable".to_owned())
        })?;
        if let (Some(OverrideValue::Fills(paints)), OverrideEdit::Fill(fv)) =
            (rec.instance_overrides.get(idx).map(|ov| &ov.value), value)
        {
            check_override_fills(paints, fv)?;
            let paint = if ov_syn.key.is_none() {
                find_block_paint(source, file, &range, limits)?
            } else {
                (!paints.is_empty()).then(|| range.clone())
            };
            if let Some(paint) = paint {
                return Ok(plain_plan(plan_solid_paint(
                    source, file, &paint, fv, limits,
                )?));
            }
            if ov_syn.key.is_none() {
                let at = range.end - 1;
                let gap = if source[..at].ends_with(char::is_whitespace) {
                    ""
                } else {
                    " "
                };
                return Ok(plain_plan(vec![TextChange {
                    range: at..at,
                    inserted: format!("{gap}fill {formatted_value} "),
                }]));
            }
        }
        return Ok(plain_plan(vec![TextChange {
            range,
            inserted: formatted_value,
        }]));
    }

    let line = format!(
        "override \"{}\" {key}={formatted_value}",
        escape_str(target_path)
    );
    let edit = match &ns.body {
        Some(body) => insert_last_in_body(source, ns, body, &line),
        None => create_body(source, ns, &line),
    };
    Ok(plain_plan(vec![edit]))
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
