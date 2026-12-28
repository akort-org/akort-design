//! Minimal byte-range patching of `.akdesign` source text with round-trip proof.

use std::ops::Range;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BindingField, InstanceOverride, NodeId, NodeKind, NodeRecord, OverrideValue,
    Paint, PaintKind, ParseMode, SizingMode, VariableMode, binding_covers_field, effective_binding,
    normalize_f32,
};
use crate::lang::formatter::{escape_str, fmt_f32};
use crate::lang::lexer::{TokenKind, lex_with_limits};
use crate::lang::parser::syntax::{
    AttrSyntax, ModuleSyntax, NodeSyntax, TokenSyntax, parse_with_syntax,
};
use crate::limits::DesignLimits;

use super::op::{
    EditOp, EditRefusal, FillValue, OverrideEdit, SourcePatch, TextChange, apply_raw_edits,
    check_override_fills, check_solid_fill_paint, compose_changes, fill_value_to_kind,
    format_fill_value, format_ident_or_string, format_override_edit, format_variable_value,
    override_edit_to_value, override_matches, validate_fill_value, validate_finite,
    validate_non_negative_finite, validate_opacity, validate_override_edit, validate_token_value,
};

const MAX_EDIT_OPS: usize = 1024;

struct OpPlan {
    raw_edits: Vec<TextChange>,
    header_fill_binding: Option<(NodeId, String)>,
}

/// Applies `ops` to `source` by rewriting only the edited value byte ranges.
///
/// Every edit is re-parsed and checked against [`apply_to_document`] applied to the
/// previous document; if the re-parsed document diverges, an error is returned with no text.
///
/// # Errors
/// Returns [`DesignError::LimitExceeded`] when `ops` exceeds 1,024 entries,
/// [`DesignError::Parse`] when `source` cannot be parsed, or [`DesignError::Internal`]
/// if a generated patch fails to re-parse to the expected document.
pub fn patch_source(
    source: &str,
    file: Option<&str>,
    ops: &[EditOp],
    limits: &DesignLimits,
) -> DesignResult<SourcePatch> {
    if ops.len() > MAX_EDIT_OPS {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_EDIT_OPS",
            actual: ops.len() as u64,
            max: MAX_EDIT_OPS as u64,
        });
    }

    let (mut module, mut syntax) =
        parse_with_syntax(source, file, ParseMode::LosslessImport, limits)?;
    let mut text = source.to_owned();
    let mut changes: Vec<TextChange> = Vec::new();

    for (op_idx, op) in ops.iter().enumerate() {
        let mut expected = module.document.clone();
        if let Err(reason) = apply_to_document(&mut expected, op) {
            return Ok(SourcePatch::Refused { op: op_idx, reason });
        }

        let plan = match plan_op(&text, file, &module.document, &syntax, op, limits) {
            Ok(plan) => plan,
            Err(reason) => return Ok(SourcePatch::Refused { op: op_idx, reason }),
        };

        if let Some((node_id, token)) = &plan.header_fill_binding
            && let Some(node) = expected.nodes.get_mut(node_id)
        {
            node.variable_bindings
                .fields
                .insert("fill".to_owned(), token.clone());
        }
        expected.normalize();

        let new_text = apply_raw_edits(&text, &plan.raw_edits).map_err(|msg| {
            DesignError::Internal(format!("invalid edit range for op {op_idx}: {msg}"))
        })?;
        let (new_module, new_syntax) =
            parse_with_syntax(&new_text, file, ParseMode::LosslessImport, limits).map_err(
                |err| {
                    DesignError::Internal(format!(
                        "source patch for op {op_idx} failed to re-parse: {err}"
                    ))
                },
            )?;

        if new_module.document != expected {
            return Err(DesignError::Internal(format!(
                "source patch proof failed for op {op_idx}: re-parsed document differs from expected"
            )));
        }

        compose_changes(&mut changes, &plan.raw_edits);
        text = new_text;
        module = new_module;
        syntax = new_syntax;
    }

    Ok(SourcePatch::Patched { text, changes })
}

/// Applies `op` directly to a parsed [`AkDesignDocument`].
///
/// # Errors
/// Returns [`EditRefusal`] when the target is missing, the value is invalid,
/// or applying the edit would be unsafe or ambiguous.
pub fn apply_to_document(doc: &mut AkDesignDocument, op: &EditOp) -> Result<(), EditRefusal> {
    match op {
        EditOp::MoveNode { node, x, y } => {
            validate_finite(*x, "x")?;
            validate_finite(*y, "y")?;
            let rec = doc.nodes.get_mut(node).ok_or(EditRefusal::NodeNotFound)?;
            if rec.matrix.is_some() || has_linear_transform(rec) {
                return Err(EditRefusal::PlacedByMatrix);
            }
            rec.transform.m02 = normalize_f32(*x);
            rec.transform.m12 = normalize_f32(*y);
        }
        EditOp::ResizeNode {
            node,
            width,
            height,
        } => {
            validate_non_negative_finite(*width, "width")?;
            validate_non_negative_finite(*height, "height")?;
            let rec = doc.nodes.get_mut(node).ok_or(EditRefusal::NodeNotFound)?;
            check_bound_field(rec, BindingField::Width)?;
            check_bound_field(rec, BindingField::Height)?;
            if rec.layout_sizing_h != SizingMode::Fixed || rec.layout_sizing_v != SizingMode::Fixed
            {
                return Err(EditRefusal::SizedByLayout);
            }
            rec.width = normalize_f32(*width);
            rec.height = normalize_f32(*height);
        }
        EditOp::SetFill { node, index, value } => {
            validate_fill_value(value)?;
            let rec = doc.nodes.get_mut(node).ok_or(EditRefusal::NodeNotFound)?;
            if let Some(tok) =
                effective_binding(&rec.variable_bindings.fields, BindingField::Fill(*index))
                && (matches!(value, FillValue::Color(_)) || *index >= rec.fills.len())
            {
                return Err(EditRefusal::BoundToToken {
                    token: tok.to_owned(),
                });
            }
            if *index < rec.fills.len() {
                let old_tok = check_solid_fill_paint(&rec.fills[*index], value)?;
                rec.fills[*index].kind = fill_value_to_kind(value);
                if let (0, FillValue::Token(new_tok), Some(old)) = (*index, value, old_tok)
                    && rec.variable_bindings.fields.get("fill").map(String::as_str)
                        == Some(old.as_str())
                {
                    rec.variable_bindings
                        .fields
                        .insert("fill".to_owned(), new_tok.clone());
                }
            } else if rec.fills.is_empty() && *index == 0 {
                if let Some(text) = &mut rec.text {
                    text.no_fill = false;
                }
                rec.fills.push(Paint {
                    kind: fill_value_to_kind(value),
                    ..Paint::default()
                });
            } else {
                return Err(EditRefusal::NoSolidFill);
            }
        }
        EditOp::SetOpacity { node, opacity } => {
            validate_opacity(*opacity)?;
            let rec = doc.nodes.get_mut(node).ok_or(EditRefusal::NodeNotFound)?;
            check_bound_field(rec, BindingField::Opacity)?;
            rec.opacity = normalize_f32(*opacity);
        }
        EditOp::SetText { node, content } => {
            let rec = doc.nodes.get_mut(node).ok_or(EditRefusal::NodeNotFound)?;
            if rec.text.is_none() {
                return Err(EditRefusal::InvalidValue(
                    "node is not a text node".to_owned(),
                ));
            }
            check_bound_field(rec, BindingField::TextContent)?;
            let text = rec.text.as_mut().ok_or(EditRefusal::NodeNotFound)?;
            if !text.runs.is_empty() {
                return Err(EditRefusal::TextHasSpans);
            }
            text.content.clone_from(content);
        }
        EditOp::SetOverride {
            instance,
            target_path,
            value,
        } => {
            validate_override_edit(value)?;
            let rec = doc
                .nodes
                .get_mut(instance)
                .ok_or(EditRefusal::NodeNotFound)?;
            if rec.kind != NodeKind::Instance {
                return Err(EditRefusal::InvalidValue(
                    "node is not an instance".to_owned(),
                ));
            }
            let new_val = override_edit_to_value(value);
            if let Some(pos) = rec.instance_overrides.iter().rposition(|ov| {
                ov.target_path == *target_path && override_matches(&ov.value, value)
            }) {
                if let (OverrideValue::Fills(paints), OverrideEdit::Fill(fv)) =
                    (&rec.instance_overrides[pos].value, value)
                {
                    check_override_fills(paints, fv)?;
                }
                rec.instance_overrides[pos].value = new_val;
            } else {
                rec.instance_overrides.push(InstanceOverride {
                    target_path: target_path.clone(),
                    value: new_val,
                });
            }
        }
        EditOp::SetToken {
            collection,
            name,
            mode,
            value,
        } => {
            let col = doc
                .collections
                .get_mut(collection)
                .ok_or(EditRefusal::TokenNotFound)?;
            let var = col
                .variables
                .get_mut(name)
                .ok_or(EditRefusal::TokenNotFound)?;
            let effective_mode = mode.as_deref().unwrap_or(col.default_mode.as_str());
            if effective_mode.is_empty() {
                return Err(EditRefusal::TokenNotFound);
            }
            validate_token_value(var.var_type, value)?;
            if effective_mode == "description" && !col.modes.iter().any(|m| m.name == "description")
            {
                return Err(EditRefusal::InvalidValue(
                    "mode name `description` collides with token description attribute".to_owned(),
                ));
            }
            let mut normalized = value.clone();
            normalized.normalize();
            var.values_by_mode
                .insert(effective_mode.to_owned(), normalized);
            if !col.modes.iter().any(|m| m.name == effective_mode) {
                col.modes.push(VariableMode {
                    id: effective_mode.to_owned(),
                    name: effective_mode.to_owned(),
                });
            }
        }
    }
    Ok(())
}

fn plain_plan(raw_edits: Vec<TextChange>) -> OpPlan {
    OpPlan {
        raw_edits,
        header_fill_binding: None,
    }
}

fn plan_op(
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
        EditOp::SetFill { node, index, value } => plan_fill(node, *index, value, doc, syntax),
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
        } => plan_override(source, instance, target_path, value, doc, syntax),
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

    if let Some((size_idx, size_attr)) = last_size
        && last_w.is_none_or(|(wi, _)| size_idx > wi)
        && last_h.is_none_or(|(hi, _)| size_idx > hi)
    {
        if normalize_f32(width) == normalize_f32(height) {
            edits.push(TextChange {
                range: size_attr.value.clone(),
                inserted: w_fmt,
            });
        } else {
            let key_start =
                find_attr_key_start(source, file, ns.span.start, &size_attr.value, limits)
                    .ok_or_else(|| {
                        EditRefusal::InvalidValue("cannot locate `size=` key".to_owned())
                    })?;
            edits.push(TextChange {
                range: key_start..size_attr.value.end,
                inserted: format!("w={w_fmt} h={h_fmt}"),
            });
        }
        return Ok(plain_plan(edits));
    }

    for (found, key, val) in [(last_w, "w", w_fmt), (last_h, "h", h_fmt)] {
        if let Some((_, attr)) = found {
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

fn plan_fill(
    node_id: &NodeId,
    index: usize,
    value: &FillValue,
    doc: &AkDesignDocument,
    syntax: &ModuleSyntax,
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
        let header_fill_binding = (range.start < ns.header_end)
            .then(|| last_header_fill_token_after(ns, rec, index, value))
            .flatten()
            .map(|tok| (node_id.clone(), tok));
        return Ok(OpPlan {
            raw_edits: vec![TextChange {
                range,
                inserted: formatted,
            }],
            header_fill_binding,
        });
    }

    if rec.fills.is_empty() && index == 0 {
        if let Some(tok) = effective_binding(&rec.variable_bindings.fields, BindingField::Fill(0)) {
            return Err(EditRefusal::BoundToToken {
                token: tok.to_owned(),
            });
        }
        let header_fill_binding = match value {
            FillValue::Token(tok) => Some((node_id.clone(), tok.clone())),
            FillValue::Color(_) => None,
        };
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

fn last_header_fill_token_after(
    ns: &NodeSyntax,
    rec: &NodeRecord,
    edited_index: usize,
    value: &FillValue,
) -> Option<String> {
    let mut last_tok: Option<String> = None;
    for (i, fs) in ns.fills.iter().enumerate() {
        let Some(r) = &fs.color else {
            continue;
        };
        if r.start >= ns.header_end {
            break;
        }
        if i == edited_index {
            if let FillValue::Token(tok) = value {
                last_tok = Some(tok.clone());
            }
        } else if let Some(Paint {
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

fn plan_override(
    source: &str,
    instance_id: &NodeId,
    target_path: &str,
    value: &OverrideEdit,
    doc: &AkDesignDocument,
    syntax: &ModuleSyntax,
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

fn find_attr_key_start(
    source: &str,
    file: Option<&str>,
    search_start: usize,
    value_range: &Range<usize>,
    limits: &DesignLimits,
) -> Option<usize> {
    let slice = source.get(search_start..value_range.end)?;
    let tokens = lex_with_limits(slice, file, limits).ok()?;
    let val_rel_start = value_range.start.checked_sub(search_start)?;
    let val_pos = tokens.iter().position(|t| t.start_byte == val_rel_start)?;
    if val_pos < 2 {
        return None;
    }
    let (key_tok, eq_tok) = (&tokens[val_pos - 2], &tokens[val_pos - 1]);
    (eq_tok.kind == TokenKind::Eq && matches!(key_tok.kind, TokenKind::Ident(_)))
        .then_some(search_start + key_tok.start_byte)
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

fn has_linear_transform(rec: &NodeRecord) -> bool {
    let t = rec.transform;
    normalize_f32(t.m00) != 1.0
        || normalize_f32(t.m01) != 0.0
        || normalize_f32(t.m10) != 0.0
        || normalize_f32(t.m11) != 1.0
}

fn check_bound_field(rec: &NodeRecord, field: BindingField) -> Result<(), EditRefusal> {
    if let Some(tok) = effective_binding(&rec.variable_bindings.fields, field) {
        return Err(EditRefusal::BoundToToken {
            token: tok.to_owned(),
        });
    }
    Ok(())
}
