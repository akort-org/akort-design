//! Finds booleans whose shapes keep their size while the layer around them is resized.

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use crate::ir::{
    AkDesignDocument, ConstraintAxis, Constraints, IgnoredInput, IgnoredKind, LayoutBox, NodeId,
    NodeKind, NodeRecord, OccurrenceId, ResolvedView,
};
use crate::layout::{
    ResolvedOccurrence, is_resized, operands_scale, resolve_occurrence, resolve_occurrence_node,
    scale_operand, unresized_size,
};

use super::cache::is_auto_layout;

/// How far the edges of a boolean may lie from those of its frame when it fills the frame.
const FILL_TOLERANCE: f32 = 0.5;

/// What is wrong with one boolean or operand, over all the instances that show it.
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
    /// The resized boolean around this turned layer, which would have to skew it.
    skewed_in: Option<String>,
}

/// Reports authored booleans in `view`, whose layout has to be computed already; imported ones stay quiet.
pub(super) fn report_unscaled_booleans<'a>(
    doc: &'a AkDesignDocument,
    view: &ResolvedView,
    out: &mut IgnoredInput<'a>,
) {
    let mut reporter = Reporter {
        doc,
        view,
        parents: HashMap::new(),
        findings: BTreeMap::new(),
    };
    for (occ_id, layer) in &view.instances {
        if layer.effective_node.kind == NodeKind::BooleanOperation {
            reporter.judge(occ_id, &layer.source_node_id);
        }
    }
    for (id, finding) in reporter.findings {
        if let Some(source) = doc.nodes.get(&id).filter(|node| !out.is_imported(node)) {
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
        if let Some(boolean) = &self.skewed_in {
            parts.push(format!(
                "`{name}` is turned in boolean `{boolean}`, which is resized unevenly; that would skew it, so its shape is only approximated; resize the boolean by one factor, or draw the shape as a vector without a rotation"
            ));
        }
        parts.join("; ")
    }
}

/// What a boolean has to know about a layer above it, resolved once for all its children.
struct Parent<'v> {
    is_shown: bool,
    kind: NodeKind,
    is_auto_layout: bool,
    is_absolute: bool,
    offset: [f32; 2],
    name: String,
    size: [f32; 2],
    resized: [bool; 2],
    above: Option<&'v OccurrenceId>,
}

/// The layer whose size the constraints of a boolean refer to.
struct Frame<'v> {
    layer: Rc<Parent<'v>>,
    /// Where the boolean lies in it.
    offset: [f32; 2],
    is_grouped: bool,
}

struct Reporter<'v> {
    doc: &'v AkDesignDocument,
    view: &'v ResolvedView,
    parents: HashMap<&'v OccurrenceId, Option<Rc<Parent<'v>>>>,
    findings: BTreeMap<NodeId, Finding>,
}

/// What the shapes inside a boolean say, by axis.
#[derive(Default)]
struct Operands {
    stating: [Option<String>; 2],
}

impl<'v> Reporter<'v> {
    fn judge(&mut self, occ_id: &'v OccurrenceId, source_id: &NodeId) {
        let (doc, view) = (self.doc, self.view);
        let above = view
            .instances
            .get(occ_id)
            .and_then(|own| own.parent.as_ref());
        let is_shown = above.is_none_or(|id| self.parent(id).is_none_or(|own| own.is_shown));
        if !is_shown || self.is_in_boolean(above) {
            return;
        }
        let Some(boolean) = resolve_occurrence(doc, view, occ_id, source_id) else {
            return;
        };
        let node = boolean.node.as_ref();
        let Some(laid_out) = view.layout.get(occ_id).filter(|_| is_visible(node)) else {
            return;
        };
        let laid_out = [laid_out.width, laid_out.height];
        let scale = operands_scale(doc, view, occ_id, node, laid_out, None);
        let operands = self.walk(&boolean, scale);
        let Some(frame) = self.frame_around(above, node) else {
            return;
        };
        let constraints = axes_of(node.constraints);
        let size = [node.width, node.height];
        let mut found = Finding::default();
        for (axis, stating) in operands.stating.into_iter().enumerate() {
            if !frame.layer.resized[axis] || scale[axis] != 1.0 {
                continue;
            }
            let fills = constraints[axis] == ConstraintAxis::Min
                && frame.offset[axis].abs() <= FILL_TOLERANCE
                && (size[axis] - frame.layer.size[axis]).abs() <= FILL_TOLERANCE;
            if fills || stating.is_some() {
                found.axes[axis] = true;
                found.stating = found.stating.take().or(stating);
            }
        }
        if found.axes == [false; 2] {
            return;
        }
        let known = self.findings.entry(boolean.source_id).or_default();
        known.axes = [0, 1].map(|axis| known.axes[axis] || found.axes[axis]);
        if known.resized.is_empty() {
            known.resized.clone_from(&frame.layer.name);
        }
        known.is_grouped |= frame.is_grouped;
        known.stating = known.stating.take().or(found.stating);
    }

    /// Visits every shape inside the outermost `boolean` once and notes the ones that cannot scale with it.
    fn walk(&mut self, boolean: &ResolvedOccurrence<'_>, scale: [f32; 2]) -> Operands {
        let (doc, view) = (self.doc, self.view);
        let mut found = Operands::default();
        let owner = (boolean.source_id.clone(), boolean.node.name.clone());
        let mut stack = vec![(boolean.children.clone(), scale, Rc::new(owner))];
        while let Some((children, scale, owner)) = stack.pop() {
            for (occ_id, source_id) in children {
                let Some(operand) = resolve_occurrence(doc, view, &occ_id, &source_id) else {
                    continue;
                };
                let node = operand.node.as_ref();
                if !is_visible(node) {
                    continue;
                }
                for (stating, axis) in found.stating.iter_mut().zip(axes_of(node.constraints)) {
                    if stating.is_none()
                        && matches!(axis, ConstraintAxis::Scale | ConstraintAxis::Stretch)
                    {
                        *stating = Some(source_id.as_str().to_owned());
                    }
                }
                let own = scale_operand(node, scale);
                if matches!(node.kind, NodeKind::Text | NodeKind::TextPath) {
                    let text = node.text.as_ref();
                    let is_blank = text.is_none_or(|text| text.content.trim().is_empty());
                    if scale != [1.0; 2] && !is_blank {
                        let known = self.findings.entry(owner.0.clone()).or_default();
                        known
                            .text
                            .get_or_insert_with(|| source_id.as_str().to_owned());
                    }
                    continue;
                }
                if own.is_skewed {
                    let known = self.findings.entry(source_id.clone()).or_default();
                    known.skewed_in.get_or_insert_with(|| owner.1.clone());
                }
                let owner = match node.kind {
                    NodeKind::BooleanOperation => Rc::new((source_id.clone(), node.name.clone())),
                    NodeKind::Group => Rc::clone(&owner),
                    _ => continue,
                };
                let Some(laid_out) = view.layout.get(&occ_id) else {
                    continue;
                };
                let laid_out = [laid_out.width, laid_out.height];
                let inner = operands_scale(doc, view, &occ_id, node, laid_out, Some(own.scale));
                stack.push((operand.children, inner, owner));
            }
        }
        found
    }

    fn parent(&mut self, occ_id: &'v OccurrenceId) -> Option<Rc<Parent<'v>>> {
        if let Some(known) = self.parents.get(occ_id) {
            return known.clone();
        }
        // Also ends the walk in a malformed view that loops.
        self.parents.insert(occ_id, None);
        let (doc, view) = (self.doc, self.view);
        let layer = view.instances.get(occ_id)?;
        let node = resolve_occurrence_node(doc, view, occ_id, &layer.source_node_id)?;
        let above = layer.parent.as_ref();
        let is_above_shown = above.is_none_or(|id| self.parent(id).is_none_or(|own| own.is_shown));
        let size: [f32; 2] = unresized_size(doc, view, occ_id, &node).into();
        let laid_out = view.layout.get(occ_id);
        let parent = Rc::new(Parent {
            is_shown: is_above_shown && is_visible(&node),
            kind: node.kind,
            is_auto_layout: is_auto_layout(&node),
            is_absolute: node.layout_positioning_absolute,
            offset: [node.transform.m02, node.transform.m12],
            name: name_of(occ_id, &node),
            size,
            resized: laid_out.map_or([false; 2], |laid_out| resized_axes(size, laid_out)),
            above,
        });
        self.parents.insert(occ_id, Some(Rc::clone(&parent)));
        Some(parent)
    }

    /// Whether the layer `above`, or one around the groups that start there, is a boolean.
    fn is_in_boolean(&mut self, mut above: Option<&'v OccurrenceId>) -> bool {
        while let Some(parent) = above.and_then(|id| self.parent(id)) {
            match parent.kind {
                NodeKind::BooleanOperation => return true,
                NodeKind::Group => above = parent.above,
                _ => return false,
            }
        }
        false
    }

    /// `None` in the flow of an auto layout, where constraints do not count.
    fn frame_around(
        &mut self,
        mut above: Option<&'v OccurrenceId>,
        boolean: &NodeRecord,
    ) -> Option<Frame<'v>> {
        let mut offset = [boolean.transform.m02, boolean.transform.m12];
        let mut is_absolute = boolean.layout_positioning_absolute;
        let mut is_grouped = false;
        loop {
            let layer = self.parent(above?)?;
            if layer.kind != NodeKind::Group {
                let is_flow = layer.is_auto_layout && !is_absolute;
                return (!is_flow).then_some(Frame {
                    layer,
                    offset,
                    is_grouped,
                });
            }
            offset = [0, 1].map(|axis| offset[axis] + layer.offset[axis]);
            is_absolute = layer.is_absolute;
            is_grouped = true;
            above = layer.above;
        }
    }
}

fn is_visible(node: &NodeRecord) -> bool {
    node.visible && node.opacity > 0.0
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

#[cfg(test)]
#[path = "unscaled_boolean_tests.rs"]
mod tests;
