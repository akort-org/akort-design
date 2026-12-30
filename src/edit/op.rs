//! Typed edit operations, validation, formatting, and source-patch result types.

use std::fmt;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::ir::{
    BlendMode, ColorRgba, NodeId, OverrideValue, Paint, PaintKind, VariableType, VariableValue,
    authored_ref, normalize_f32, split_ref,
};
use crate::lang::formatter::token_refs::color_ref_text;
use crate::lang::formatter::{escape_str, fmt_f32, format_color};

/// A single typed edit to an `.akd` document or source file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EditOp {
    MoveNode {
        node: NodeId,
        x: f32,
        y: f32,
    },
    ResizeNode {
        node: NodeId,
        width: f32,
        height: f32,
    },
    SetFill {
        node: NodeId,
        index: usize,
        value: FillValue,
    },
    SetOpacity {
        node: NodeId,
        opacity: f32,
    },
    SetText {
        node: NodeId,
        content: String,
    },
    SetOverride {
        instance: NodeId,
        target_path: String,
        value: OverrideEdit,
    },
    /// `mode: None` is the default mode.
    SetToken {
        collection: String,
        name: String,
        mode: Option<String>,
        value: VariableValue,
    },
}

/// Replacement value for a solid fill paint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FillValue {
    Color(ColorRgba),
    Token(String),
}

/// Replacement value for an inline instance override directive.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OverrideEdit {
    Text(String),
    Fill(FillValue),
    Visible(bool),
    Opacity(f32),
    Component(NodeId),
}

/// Reason an edit operation cannot be applied safely without guessing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EditRefusal {
    NodeNotFound,
    TokenNotFound,
    InvalidValue(String),
    PlacedByMatrix,
    SizedByLayout,
    NoSolidFill,
    TextHasSpans,
    /// The value names a token; edit that.
    BoundToToken {
        token: String,
    },
    /// Several modules declare the token.
    SeveralDeclarations {
        files: Vec<String>,
    },
    /// The project does not link with the change. All edits of a call are linked together, so it is reported for the first one, whichever caused it.
    BreaksProject(String),
    /// A bare node id matches several files; pass its `path#id` address or scoped id.
    AmbiguousNode {
        node: String,
        addresses: Vec<String>,
    },
    /// A comment stands inside the value that would be replaced.
    CommentInsideValue,
}

impl fmt::Display for EditRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NodeNotFound => f.write_str("node not found"),
            Self::TokenNotFound => f.write_str("token not found"),
            Self::InvalidValue(msg) => write!(f, "invalid value: {msg}"),
            Self::PlacedByMatrix => {
                f.write_str("node is placed by an explicit matrix or transform")
            }
            Self::SizedByLayout => f.write_str("node size is controlled by layout (fill or hug)"),
            Self::NoSolidFill => f.write_str("fill is absent or not a plain solid color"),
            Self::TextHasSpans => f.write_str("text node has styled spans"),
            Self::BoundToToken { token } => {
                write!(f, "value is bound to token `{}`", authored_ref(token))
            }
            Self::SeveralDeclarations { files } => {
                write!(f, "token has several declarations: {}", files.join(", "))
            }
            Self::BreaksProject(msg) => write!(f, "edit breaks project linking: {msg}"),
            Self::AmbiguousNode { node, addresses } => f.write_str(
                &crate::ir::scoped_id::ambiguous_node_message(node, addresses),
            ),
            Self::CommentInsideValue => f.write_str("a comment stands inside the value to replace"),
        }
    }
}

/// Byte replacement range in the original source text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextChange {
    pub range: Range<usize>,
    pub inserted: String,
}

/// Result of attempting to patch `.akd` source text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourcePatch {
    Patched {
        text: String,
        changes: Vec<TextChange>,
    },
    Refused {
        op: usize,
        reason: EditRefusal,
    },
}

pub(super) fn validate_finite(v: f32, label: &str) -> Result<(), EditRefusal> {
    v.is_finite()
        .then_some(())
        .ok_or_else(|| EditRefusal::InvalidValue(format!("{label} must be finite")))
}

pub(super) fn validate_non_negative_finite(v: f32, label: &str) -> Result<(), EditRefusal> {
    validate_finite(v, label)?;
    (v >= 0.0)
        .then_some(())
        .ok_or_else(|| EditRefusal::InvalidValue(format!("{label} must be non-negative")))
}

pub(super) fn validate_opacity(v: f32) -> Result<(), EditRefusal> {
    validate_finite(v, "opacity")?;
    (0.0..=1.0)
        .contains(&v)
        .then_some(())
        .ok_or_else(|| EditRefusal::InvalidValue("opacity must be between 0 and 1".to_owned()))
}

pub(super) fn validate_color(c: ColorRgba) -> Result<(), EditRefusal> {
    validate_finite(c.r, "color.r")?;
    validate_finite(c.g, "color.g")?;
    validate_finite(c.b, "color.b")?;
    validate_finite(c.a, "color.a")
}

pub(super) fn validate_fill_value(value: &FillValue) -> Result<(), EditRefusal> {
    match value {
        FillValue::Color(c) => validate_color(*c),
        FillValue::Token(tok) if color_ref_text(tok).is_some() => Ok(()),
        FillValue::Token(tok) => Err(EditRefusal::InvalidValue(format!(
            "invalid token reference `{}`",
            authored_ref(tok)
        ))),
    }
}

pub(super) fn validate_override_edit(value: &OverrideEdit) -> Result<(), EditRefusal> {
    match value {
        OverrideEdit::Text(_) | OverrideEdit::Visible(_) => Ok(()),
        OverrideEdit::Fill(fv) => validate_fill_value(fv),
        OverrideEdit::Opacity(o) => validate_opacity(*o),
        OverrideEdit::Component(id) if !id.as_str().is_empty() => Ok(()),
        OverrideEdit::Component(_) => Err(EditRefusal::InvalidValue(
            "component id must not be empty".to_owned(),
        )),
    }
}

pub(super) fn validate_token_value(
    var_type: VariableType,
    value: &VariableValue,
) -> Result<(), EditRefusal> {
    match value {
        VariableValue::Alias { collection, name } => {
            if collection.is_empty() || name.is_empty() {
                return Err(EditRefusal::InvalidValue(
                    "alias collection and name must not be empty".to_owned(),
                ));
            }
            let (_, alpha) =
                split_ref(name).map_err(|error| EditRefusal::InvalidValue(error.to_string()))?;
            if alpha.is_some() && var_type != VariableType::Color {
                return Err(EditRefusal::InvalidValue(format!(
                    "unexpected alpha in `{}`; `/alpha` works only on colours",
                    authored_ref(name)
                )));
            }
            Ok(())
        }
        VariableValue::Color(c) if var_type == VariableType::Color => validate_color(*c),
        VariableValue::Float(v) if var_type == VariableType::Float => {
            validate_finite(*v, "token value")
        }
        VariableValue::String(_) if var_type == VariableType::String => Ok(()),
        VariableValue::Boolean(_) if var_type == VariableType::Boolean => Ok(()),
        _ => Err(EditRefusal::InvalidValue(
            "token value type does not match declaration".to_owned(),
        )),
    }
}

pub(super) fn check_solid_fill_paint(
    paint: &Paint,
    value: &FillValue,
) -> Result<Option<String>, EditRefusal> {
    match &paint.kind {
        PaintKind::Solid { token_ref, .. } => {
            if let Some(tok) = token_ref
                && matches!(value, FillValue::Color(_))
            {
                return Err(EditRefusal::BoundToToken { token: tok.clone() });
            }
            Ok(token_ref.clone())
        }
        _ => Err(EditRefusal::NoSolidFill),
    }
}

pub(super) fn check_override_fills(paints: &[Paint], value: &FillValue) -> Result<(), EditRefusal> {
    if paints.is_empty() {
        return Ok(());
    }
    if paints.len() != 1 {
        return Err(EditRefusal::NoSolidFill);
    }
    let paint = &paints[0];
    if !paint.visible
        || normalize_f32(paint.opacity) != 1.0
        || paint.blend_mode != BlendMode::Normal
    {
        return Err(EditRefusal::NoSolidFill);
    }
    let _ = check_solid_fill_paint(paint, value)?;
    Ok(())
}

pub(super) fn fill_value_to_kind(value: &FillValue) -> PaintKind {
    match value {
        FillValue::Color(c) => PaintKind::Solid {
            color: ColorRgba::new(c.r, c.g, c.b, c.a),
            token_ref: None,
        },
        FillValue::Token(tok) => PaintKind::Solid {
            color: ColorRgba::default(),
            token_ref: Some(tok.clone()),
        },
    }
}

pub(super) fn override_matches(existing: &OverrideValue, edit: &OverrideEdit) -> bool {
    matches!(
        (existing, edit),
        (OverrideValue::Text(_), OverrideEdit::Text(_))
            | (OverrideValue::Fills(_), OverrideEdit::Fill(_))
            | (OverrideValue::Visible(_), OverrideEdit::Visible(_))
            | (OverrideValue::Opacity(_), OverrideEdit::Opacity(_))
            | (OverrideValue::ComponentSwap(_), OverrideEdit::Component(_))
    )
}

pub(super) fn override_edit_to_value(edit: &OverrideEdit) -> OverrideValue {
    match edit {
        OverrideEdit::Text(s) => OverrideValue::Text(s.clone()),
        OverrideEdit::Fill(fv) => OverrideValue::Fills(vec![Paint {
            kind: fill_value_to_kind(fv),
            ..Paint::default()
        }]),
        OverrideEdit::Visible(b) => OverrideValue::Visible(*b),
        OverrideEdit::Opacity(o) => OverrideValue::Opacity(normalize_f32(*o)),
        OverrideEdit::Component(id) => OverrideValue::ComponentSwap(id.clone()),
    }
}

pub(super) fn format_fill_value(value: &FillValue) -> String {
    match value {
        FillValue::Color(c) => format_color(*c),
        FillValue::Token(tok) => authored_ref(tok),
    }
}

pub(super) fn format_override_edit(edit: &OverrideEdit) -> (&'static str, String) {
    match edit {
        OverrideEdit::Text(s) => ("text", format!("\"{}\"", escape_str(s))),
        OverrideEdit::Fill(fv) => ("fill", format_fill_value(fv)),
        OverrideEdit::Visible(b) => ("visible", if *b { "true" } else { "false" }.to_owned()),
        OverrideEdit::Opacity(o) => ("opacity", fmt_f32(*o)),
        OverrideEdit::Component(id) => ("component", format!("\"{}\"", escape_str(id.as_str()))),
    }
}

pub(super) fn format_variable_value(value: &VariableValue, current_collection: &str) -> String {
    match value {
        VariableValue::Color(c) => format_color(*c),
        VariableValue::Float(v) => fmt_f32(*v),
        VariableValue::String(s) => format!("\"{}\"", escape_str(s)),
        VariableValue::Boolean(b) => if *b { "true" } else { "false" }.to_owned(),
        VariableValue::Alias { collection, name } => {
            if collection == current_collection
                && let Some(reference) = color_ref_text(name)
            {
                reference
            } else {
                format!(
                    "alias(\"{}\", \"{}\")",
                    escape_str(collection),
                    escape_str(name)
                )
            }
        }
    }
}

pub(super) fn format_ident_or_string(s: &str) -> String {
    let bytes = s.as_bytes();
    let bare = !bytes.is_empty()
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-' || *b == b'.');
    if bare {
        s.to_owned()
    } else {
        format!("\"{}\"", escape_str(s))
    }
}

pub(super) fn apply_raw_edits(
    text: &str,
    raw_edits: &[TextChange],
) -> Result<String, &'static str> {
    let mut sorted: Vec<&TextChange> = raw_edits.iter().collect();
    sorted.sort_by(|a, b| {
        a.range
            .start
            .cmp(&b.range.start)
            .then(a.range.end.cmp(&b.range.end))
    });
    for pair in sorted.windows(2) {
        if pair[0].range.end > pair[1].range.start {
            return Err("overlapping edit ranges");
        }
    }
    let mut out = text.to_owned();
    for edit in sorted.into_iter().rev() {
        if edit.range.start > edit.range.end
            || edit.range.end > out.len()
            || !out.is_char_boundary(edit.range.start)
            || !out.is_char_boundary(edit.range.end)
        {
            return Err("edit range out of bounds or not on UTF-8 boundary");
        }
        out.replace_range(edit.range.clone(), &edit.inserted);
    }
    Ok(out)
}

pub(super) fn verify_changes_reconstruct(
    source: &str,
    text: &str,
    changes: &[TextChange],
) -> Result<(), &'static str> {
    for ch in changes {
        if ch.range.start > ch.range.end
            || ch.range.end > source.len()
            || !source.is_char_boundary(ch.range.start)
            || !source.is_char_boundary(ch.range.end)
        {
            return Err("change range out of bounds or not on UTF-8 boundary");
        }
    }
    for pair in changes.windows(2) {
        if pair[0].range.end > pair[1].range.start {
            return Err("changes are not sorted and non-overlapping");
        }
    }
    let mut rebuilt = source.to_owned();
    for ch in changes.iter().rev() {
        rebuilt.replace_range(ch.range.clone(), &ch.inserted);
    }
    if rebuilt != text {
        return Err("applying changes to source does not reproduce patched text");
    }
    Ok(())
}

pub(super) fn compose_changes(changes: &mut Vec<TextChange>, raw_edits: &[TextChange]) {
    let mut sorted: Vec<&TextChange> = raw_edits.iter().collect();
    sorted.sort_by(|a, b| {
        a.range
            .start
            .cmp(&b.range.start)
            .then(a.range.end.cmp(&b.range.end))
    });
    // Apply in descending text-offset order so earlier offsets stay valid for the same step.
    for edit in sorted.into_iter().rev() {
        compose_one_change(changes, edit);
    }
}

fn compose_one_change(changes: &mut Vec<TextChange>, edit: &TextChange) {
    let (t_start, t_end) = (edit.range.start, edit.range.end);
    let mut delta: isize = 0;
    let mut next: Vec<TextChange> = Vec::with_capacity(changes.len() + 1);
    let mut merged: Option<(usize, usize, String, bool)> = None;
    let mut flushed = false;

    for existing in changes.drain(..) {
        let (orig_start, orig_end) = (existing.range.start, existing.range.end);
        let txt_start = (orig_start as isize + delta) as usize;
        let txt_end = txt_start + existing.inserted.len();
        let step_delta = existing.inserted.len() as isize - (orig_end - orig_start) as isize;

        if txt_end < t_start {
            next.push(existing);
            delta += step_delta;
            continue;
        }
        if txt_start > t_end {
            if !flushed {
                let change = flush_change(merged.take(), t_start, t_end, delta, &edit.inserted);
                if !(change.range.is_empty() && change.inserted.is_empty()) {
                    next.push(change);
                }
                flushed = true;
            }
            next.push(existing);
            delta += step_delta;
            continue;
        }
        let (ms, mut mins) = match merged.take() {
            Some((ms, _, mins, _)) => (ms, mins),
            None => {
                let mut buf = String::new();
                let start = if t_start < txt_start {
                    (t_start as isize - delta) as usize
                } else {
                    buf.push_str(&existing.inserted[..t_start - txt_start]);
                    orig_start
                };
                buf.push_str(&edit.inserted);
                (start, buf)
            }
        };
        let end_inside = t_end <= txt_end;
        if end_inside {
            mins.push_str(&existing.inserted[t_end - txt_start..]);
        }
        merged = Some((ms, orig_end, mins, end_inside));
        delta += step_delta;
    }

    if !flushed {
        let change = flush_change(merged, t_start, t_end, delta, &edit.inserted);
        if !(change.range.is_empty() && change.inserted.is_empty()) {
            next.push(change);
        }
    }
    *changes = next;
}

fn flush_change(
    merged: Option<(usize, usize, String, bool)>,
    t_start: usize,
    t_end: usize,
    delta: isize,
    inserted: &str,
) -> TextChange {
    match merged {
        Some((ms, me, mins, true)) => TextChange {
            range: ms..me,
            inserted: mins,
        },
        Some((ms, _, mins, false)) => TextChange {
            range: ms..((t_end as isize - delta) as usize),
            inserted: mins,
        },
        None => TextChange {
            range: ((t_start as isize - delta) as usize)..((t_end as isize - delta) as usize),
            inserted: inserted.to_owned(),
        },
    }
}
