//! Minimal byte-range patching of `.akd` source text with round-trip proof.

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BindingField, CODE_PLATFORMS, InstanceOverride, NodeKind, NodeRecord,
    OverrideValue, Paint, PaintKind, ParseMode, SizingMode, VariableMode, effective_binding,
    normalize_f32,
};
use crate::lang::lexer::comment_spans as comment_spans_of;
use crate::lang::parser::syntax::parse_with_syntax;
use crate::limits::DesignLimits;

use super::comments::{comments_equal, edits_touch_comment};
use super::op::{
    EditOp, EditRefusal, FillValue, OverrideEdit, SourcePatch, TextChange, apply_raw_edits,
    check_override_fills, check_solid_fill_paint, compose_changes, fill_value_to_kind,
    override_edit_to_value, override_matches, validate_fill_value, validate_finite,
    validate_non_negative_finite, validate_opacity, validate_override_edit, validate_token_value,
    verify_changes_reconstruct,
};
use super::plan::plan_op;

const MAX_EDIT_OPS: usize = 1024;

/// Applies `ops` to `source` by rewriting only the edited value byte ranges.
///
/// Every edit is re-parsed and checked against [`apply_to_document`] applied to the
/// previous document; comments are verified byte for byte in source order.
///
/// # Errors
/// Returns [`DesignError::LimitExceeded`] when `ops` exceeds 1,024 entries,
/// [`DesignError::Parse`] when `source` cannot be parsed, or [`DesignError::Internal`]
/// if a generated patch fails to re-parse to the expected document or alters comments.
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
    let mut comment_spans = comment_spans_of(&text, file, limits)?;

    for (op_idx, op) in ops.iter().enumerate() {
        let mut expected = module.document.clone();
        if let Err(reason) = apply_to_document(&mut expected, op) {
            return Ok(SourcePatch::Refused { op: op_idx, reason });
        }

        let plan = match plan_op(&text, file, &module.document, &syntax, op, limits) {
            Ok(plan) => plan,
            Err(reason) => return Ok(SourcePatch::Refused { op: op_idx, reason }),
        };

        if edits_touch_comment(&text, &plan.raw_edits, &comment_spans) {
            return Ok(SourcePatch::Refused {
                op: op_idx,
                reason: EditRefusal::CommentInsideValue,
            });
        }

        if plan.header_fill_binding
            && let EditOp::SetFill {
                node: node_id,
                index: 0,
                value: FillValue::Token(token),
            } = op
            && let Some(node) = expected.nodes.get_mut(node_id)
            && node
                .fills
                .iter()
                .position(|p| matches!(p.kind, PaintKind::Solid { .. }))
                == Some(0)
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
            if let Some(reason) = moved_mode_refusal(&new_module.document, &expected, op) {
                return Ok(SourcePatch::Refused { op: op_idx, reason });
            }
            return Err(DesignError::Internal(format!(
                "source patch proof failed for op {op_idx}: re-parsed document differs from expected"
            )));
        }

        let new_comment_spans = comment_spans_of(&new_text, file, limits)?;
        if !comments_equal(&text, &comment_spans, &new_text, &new_comment_spans) {
            return Err(DesignError::Internal(format!(
                "source patch proof failed for op {op_idx}: comments changed or vanished"
            )));
        }

        compose_changes(&mut changes, &plan.raw_edits);
        text = new_text;
        module = new_module;
        syntax = new_syntax;
        comment_spans = new_comment_spans;
    }

    verify_changes_reconstruct(source, &text, &changes).map_err(|msg| {
        DesignError::Internal(format!(
            "source patch text-change verification failed: {msg}"
        ))
    })?;

    Ok(SourcePatch::Patched { text, changes })
}

/// A mode is listed where the source names it first, so a value for it on an earlier token can move it.
fn moved_mode_refusal(
    found: &AkDesignDocument,
    expected: &AkDesignDocument,
    op: &EditOp,
) -> Option<EditRefusal> {
    let EditOp::SetToken {
        collection,
        mode: Some(mode),
        ..
    } = op
    else {
        return None;
    };
    let modes = &expected.collections.get(collection)?.modes;
    let mut reordered = found.clone();
    let own = &mut reordered.collections.get_mut(collection)?.modes;
    own.sort_by_key(|own| modes.iter().position(|mode| mode.name == own.name));
    (reordered == *expected).then(|| {
        EditRefusal::InvalidValue(format!(
            "a value for the mode `{mode}` here would move it before modes that later tokens name first"
        ))
    })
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
            // The shorthand for the first fill colours the first solid one, wherever that stands.
            let first_solid = rec
                .fills
                .iter()
                .position(|paint| matches!(paint.kind, PaintKind::Solid { .. }));
            if *index > 0
                && first_solid == Some(*index)
                && let Some(token) =
                    effective_binding(&rec.variable_bindings.fields, BindingField::Fill(0))
            {
                return Err(EditRefusal::BoundToToken {
                    token: token.to_owned(),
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
            rec.state_opacity(normalize_f32(*opacity));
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
            let is_attribute = matches!(effective_mode, "description" | "scopes")
                || CODE_PLATFORMS
                    .iter()
                    .any(|(word, _)| *word == effective_mode);
            if is_attribute && !col.modes.iter().any(|m| m.name == effective_mode) {
                return Err(EditRefusal::InvalidValue(format!(
                    "mode name `{effective_mode}` collides with the token attribute of that name"
                )));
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

pub(super) fn has_linear_transform(rec: &NodeRecord) -> bool {
    let t = rec.transform;
    normalize_f32(t.m00) != 1.0
        || normalize_f32(t.m01) != 0.0
        || normalize_f32(t.m10) != 0.0
        || normalize_f32(t.m11) != 1.0
}

pub(super) fn check_bound_field(rec: &NodeRecord, field: BindingField) -> Result<(), EditRefusal> {
    if let Some(tok) = effective_binding(&rec.variable_bindings.fields, field) {
        return Err(EditRefusal::BoundToToken {
            token: tok.to_owned(),
        });
    }
    Ok(())
}
