//! Finds booleans whose shapes keep their size while the layer around them is resized.

use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, ConstraintAxis, Constraints, IgnoredInput, IgnoredKind, LayoutBox, NodeId,
    NodeKind, NodeRecord, OccurrenceId, ResolvedView,
};
use crate::layout::{ResolvedOccurrence, is_resized, resolve_occurrence, unresized_size};

use super::cache::is_auto_layout;
use super::undrawn_glass::is_shown;

/// How far the edges of a boolean may lie from those of its frame when it fills the frame.
const FILL_TOLERANCE: f32 = 0.5;

/// What is wrong with one boolean, over all the instances that show it.
#[derive(Default)]
struct Finding {
    /// Horizontal and vertical.
    axes: [bool; 2],
    resized: String,
    is_grouped: bool,
    /// A shape inside that states `scale` or `stretch`.
    stating: Option<String>,
    /// A text inside that keeps its font size in a resized boolean.
    text: Option<String>,
}

/// Reports authored booleans in `view`, whose layout has to be computed already; imported ones stay quiet.
pub(super) fn report_unscaled_booleans<'a>(
    doc: &'a AkDesignDocument,
    view: &ResolvedView,
    out: &mut IgnoredInput<'a>,
) {
    let mut findings: BTreeMap<&NodeId, Finding> = BTreeMap::new();
    for (occ_id, layer) in &view.instances {
        if layer.effective_node.kind != NodeKind::BooleanOperation {
            continue;
        }
        let Some(source) = doc.nodes.get(&layer.source_node_id) else {
            continue;
        };
        if out.is_imported(source) || !is_shown(doc, view, occ_id) {
            continue;
        }
        let Some(boolean) = resolve_occurrence(doc, view, occ_id, &layer.source_node_id) else {
            continue;
        };
        if let Some(found) = judge(doc, view, &boolean) {
            let known = findings.entry(&source.id).or_default();
            known.axes = [0, 1].map(|axis| known.axes[axis] || found.axes[axis]);
            if known.resized.is_empty() {
                known.resized = found.resized;
            }
            known.is_grouped |= found.is_grouped;
            known.stating = known.stating.take().or(found.stating);
            known.text = known.text.take().or(found.text);
        }
    }
    for (id, finding) in findings {
        if let Some(source) = doc.nodes.get(id) {
            out.on_node(IgnoredKind::BooleanNotScaled, source, || {
                finding.message(source)
            });
        }
    }
}

impl Finding {
    fn message(&self, boolean: &NodeRecord) -> String {
        let name = &boolean.name;
        let mut parts = Vec::new();
        let (side, fix) = match self.axes {
            [true, true] => ("size", "constraints=[scale, scale]"),
            [true, false] => ("width", "constraints-h=scale"),
            [false, true] => ("height", "constraints-v=scale"),
            [false, false] => ("", ""),
        };
        if !side.is_empty() {
            let why = self.stating.as_ref().map_or_else(String::new, |id| {
                format!("; the constraints of `{id}` inside it have no effect")
            });
            let group = if self.is_grouped {
                " and to every other layer of its group"
            } else {
                ""
            };
            parts.push(format!(
                "boolean `{name}` keeps its {side} while `{}` is resized, so its shapes do not scale{why}; add `{fix}` to the boolean{group} to scale it",
                self.resized
            ));
        }
        if let Some(text) = &self.text {
            parts.push(format!(
                "boolean `{name}` is resized, but its text `{text}` keeps its font size; use a vector instead to scale it"
            ));
        }
        parts.join("; ")
    }
}

fn judge(
    doc: &AkDesignDocument,
    view: &ResolvedView,
    boolean: &ResolvedOccurrence<'_>,
) -> Option<Finding> {
    let node = boolean.node.as_ref();
    let laid_out = view.layout.get(&boolean.occ_id)?;
    let own = (laid_out.width, laid_out.height);
    let size: [f32; 2] = unresized_size(doc, view, &boolean.occ_id, node, own).into();
    let scaled = resized_axes(size, laid_out);
    let mut finding = Finding::default();
    if scaled != [false; 2] {
        finding.text = find_operand(doc, view, boolean, &|operand| {
            matches!(operand.kind, NodeKind::Text | NodeKind::TextPath)
                && operand
                    .text
                    .as_ref()
                    .is_some_and(|text| !text.content.trim().is_empty())
        });
    }
    if let Some(frame) = Frame::around(doc, view, boolean) {
        let constraints = axes_of(node.constraints);
        for axis in [0, 1] {
            if !frame.resized[axis] || scaled[axis] {
                continue;
            }
            let stating = find_operand(doc, view, boolean, &|operand| {
                let stated = axes_of(operand.constraints)[axis];
                matches!(stated, ConstraintAxis::Scale | ConstraintAxis::Stretch)
            });
            let fills = constraints[axis] == ConstraintAxis::Min
                && frame.offset[axis].abs() <= FILL_TOLERANCE
                && (size[axis] - frame.size[axis]).abs() <= FILL_TOLERANCE;
            if fills || stating.is_some() {
                finding.axes[axis] = true;
                finding.stating = finding.stating.take().or(stating);
            }
        }
        if finding.axes != [false; 2] {
            finding.resized = frame.name;
            finding.is_grouped = frame.is_grouped;
        }
    }
    (finding.axes != [false; 2] || finding.text.is_some()).then_some(finding)
}

/// The layer whose size the constraints of a boolean refer to.
struct Frame {
    name: String,
    size: [f32; 2],
    resized: [bool; 2],
    /// Where the boolean lies in it.
    offset: [f32; 2],
    is_grouped: bool,
}

impl Frame {
    /// `None` inside another boolean, which scales its parts itself, and in the flow of an auto layout.
    fn around(
        doc: &AkDesignDocument,
        view: &ResolvedView,
        boolean: &ResolvedOccurrence<'_>,
    ) -> Option<Self> {
        let mut offset = [boolean.node.transform.m02, boolean.node.transform.m12];
        let mut is_absolute = boolean.node.layout_positioning_absolute;
        let mut is_grouped = false;
        let mut below = &boolean.occ_id;
        // The scene is a finite tree; the bound only guards against a malformed view.
        for _ in 0..view.instances.len() {
            let parent_id = view.instances.get(below)?.parent.as_ref()?;
            let layer = view.instances.get(parent_id)?;
            let parent = resolve_occurrence(doc, view, parent_id, &layer.source_node_id)?.node;
            match parent.kind {
                NodeKind::BooleanOperation => return None,
                NodeKind::Group => {
                    offset[0] += parent.transform.m02;
                    offset[1] += parent.transform.m12;
                    is_absolute = parent.layout_positioning_absolute;
                    is_grouped = true;
                    below = parent_id;
                }
                _ if is_auto_layout(&parent) && !is_absolute => return None,
                _ => {
                    let laid_out = view.layout.get(parent_id)?;
                    let own = (laid_out.width, laid_out.height);
                    let size: [f32; 2] = unresized_size(doc, view, parent_id, &parent, own).into();
                    return Some(Self {
                        name: name_of(parent_id, &parent),
                        size,
                        resized: resized_axes(size, laid_out),
                        offset,
                        is_grouped,
                    });
                }
            }
        }
        None
    }
}

fn name_of(occ_id: &OccurrenceId, node: &NodeRecord) -> String {
    if node.name.is_empty() {
        occ_id.as_str().to_owned()
    } else {
        node.name.clone()
    }
}

fn axes_of(constraints: Constraints) -> [ConstraintAxis; 2] {
    [constraints.horizontal, constraints.vertical]
}

fn resized_axes([w, h]: [f32; 2], laid_out: &LayoutBox) -> [bool; 2] {
    [
        is_resized(w, laid_out.width),
        is_resized(h, laid_out.height),
    ]
}

/// The first visible shape inside `boolean`, at any depth, for which `matches` holds.
fn find_operand(
    doc: &AkDesignDocument,
    view: &ResolvedView,
    boolean: &ResolvedOccurrence<'_>,
    matches: &dyn Fn(&NodeRecord) -> bool,
) -> Option<String> {
    let mut stack: Vec<_> = boolean.children.iter().rev().cloned().collect();
    while let Some((occ_id, source_id)) = stack.pop() {
        let Some(operand) = resolve_occurrence(doc, view, &occ_id, &source_id) else {
            continue;
        };
        if !operand.node.visible {
            continue;
        }
        if matches(&operand.node) {
            return Some(source_id.as_str().to_owned());
        }
        if matches!(
            operand.node.kind,
            NodeKind::BooleanOperation | NodeKind::Group
        ) {
            stack.extend(operand.children.into_iter().rev());
        }
    }
    None
}

#[cfg(test)]
#[path = "unscaled_boolean_tests.rs"]
mod tests;
