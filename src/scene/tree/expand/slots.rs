//! What is drawn in place of the layers a component has in its slots.
//!
//! Authored documents fill a slot by name with children of the instance. A `.fig` instance names a frame kept
//! elsewhere in the file, whose children replace those of the slot layer; the slot layer itself stays.
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, NodeId, NodeRecord, OccurrenceId, OverrideValue,
    VisualField,
};

use super::super::properties::own_property;
use super::super::query::{ScopedOverride, slot_anchor_override_info};
use super::{ExpandCtx, ExpandScope, StepAction};

const SLOT_CONTENT_REF: &str = "SLOT_CONTENT_ID";

pub(super) struct SlotFillFrame {
    fills: Rc<BTreeMap<String, Vec<NodeId>>>,
    slot_name: String,
    next_idx: usize,
    fill_scope: ExpandScope,
    pub(super) popped_comp: Option<NodeId>,
    pub(super) collected: Vec<OccurrenceId>,
}

pub(super) fn build_slot_anchors(container_node: &NodeRecord) -> Vec<(&str, &str, usize)> {
    let mut slot_anchors: Vec<(&str, &str, usize)> = container_node
        .instance_overrides
        .iter()
        .enumerate()
        .filter_map(|(orig_idx, ov)| {
            slot_anchor_override_info(&ov.target_path, &ov.value)
                .map(|(slot_name, order_key)| (slot_name, order_key, orig_idx))
        })
        .collect();
    slot_anchors.sort_by(|a, b| {
        a.1.is_empty()
            .cmp(&b.1.is_empty())
            .then_with(|| a.1.cmp(b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    slot_anchors
}

/// The scope in which the nodes that fill a slot below `inner` were written: that of the instance around it.
fn call_site_scope(inner: &ExpandScope) -> ExpandScope {
    ExpandScope {
        parent_occ: inner.parent_occ.clone(),
        rel_prefix: Rc::clone(&inner.outer_rel_prefix),
        source_rel_prefix: Rc::clone(&inner.outer_source_rel_prefix),
        overrides: Rc::clone(&inner.outer_overrides),
        instance_depth: inner.instance_depth,
        tree_depth: inner.tree_depth,
        origin_component: inner.outer_origin_component.clone(),
        slot_fills: None,
        consumed_idx: 0,
        outer_overrides: Rc::clone(&inner.outer_overrides),
        outer_origin_component: inner.outer_origin_component.clone(),
        outer_rel_prefix: Rc::clone(&inner.outer_rel_prefix),
        outer_source_rel_prefix: Rc::clone(&inner.outer_source_rel_prefix),
    }
}

pub(super) fn try_fill_slot(
    slot_name: &str,
    child_scope: &ExpandScope,
    replaced_slots_here: &mut BTreeSet<String>,
    consumed_slots_stack: &mut [BTreeSet<String>],
    component_stack: &mut Vec<NodeId>,
) -> (bool, Option<SlotFillFrame>) {
    let Some(fills_rc) = &child_scope.slot_fills else {
        return (false, None);
    };
    let Some(filled_ids) = fills_rc.get(slot_name) else {
        return (false, None);
    };
    let should_fill = replaced_slots_here.insert(slot_name.to_owned())
        && consumed_slots_stack[child_scope.consumed_idx].insert(slot_name.to_owned())
        && !filled_ids.is_empty();
    if !should_fill {
        return (true, None);
    }
    // Restore call-site component stack while expanding call-site slot fill nodes.
    let popped_comp = component_stack.pop();
    (
        true,
        Some(SlotFillFrame {
            fills: Rc::clone(fills_rc),
            slot_name: slot_name.to_owned(),
            next_idx: 0,
            fill_scope: call_site_scope(child_scope),
            popped_comp,
            collected: Vec::with_capacity(filled_ids.len()),
        }),
    )
}

pub(super) fn step_slot_fill(frame: &mut SlotFillFrame) -> StepAction {
    let Some(fill_child_id) = frame
        .fills
        .get(&frame.slot_name)
        .and_then(|ids| ids.get(frame.next_idx))
    else {
        return StepAction::FinishSlotFill;
    };
    frame.next_idx += 1;
    StepAction::ExpandNode {
        node_id: fill_child_id.clone(),
        scope: frame.fill_scope.clone(),
    }
}

/// Slot content being expanded, with the cycle checks of the layers around it.
///
/// The content was written outside the component, so it may use that component again.
pub(super) struct OpenSlotContent {
    content: NodeId,
    components: Vec<NodeId>,
    nodes: BTreeSet<NodeId>,
}

/// The id of the frame that the last matching override puts into the slot layer `node`.
fn stated_content<'a>(node: &NodeRecord, overrides: &'a [ScopedOverride]) -> Option<&'a str> {
    let def = node.component_prop_refs.get(SLOT_CONTENT_REF)?;
    let mut content = None;
    for ov in overrides {
        if own_property(&ov.target_path) != Some(def.as_str()) {
            continue;
        }
        ov.mark_used();
        let OverrideValue::Layer(layer) = &ov.value else {
            continue;
        };
        let mut fields = layer.visual.iter().flat_map(|visual| visual.fields());
        let stated = fields.find_map(|field| match field {
            VisualField::SlotContent(id) => Some(&**id),
            _ => None,
        });
        content = stated.or(content);
    }
    content
}

impl<'a> ExpandCtx<'a> {
    /// The frame whose children replace those of the slot layer `node`, if an instance around it gives one.
    pub(super) fn slot_content(
        &mut self,
        node: &NodeRecord,
        overrides: &[ScopedOverride],
    ) -> Option<&'a NodeRecord> {
        let doc: &'a AkDesignDocument = self.doc;
        let id = stated_content(node, overrides)?;
        let content = doc.nodes.get(&NodeId::new(id));
        if content.is_none() {
            self.diagnostics.push(CapabilityDiagnostic {
                code: "SlotContentMissing".to_owned(),
                node_id: Some(node.id.as_str().to_owned()),
                message: format!(
                    "slot `{}` is filled with missing node `{id}`, so it shows the content of its component",
                    node.id
                ),
            });
        }
        content
    }

    /// Starts the children of `content`, which stand below the slot layer that `inner` is the scope of.
    pub(super) fn open_slot_content(
        &mut self,
        content: &NodeId,
        inner: &ExpandScope,
    ) -> DesignResult<(ExpandScope, OpenSlotContent)> {
        if !self.open_contents.insert(content.clone()) {
            return Err(DesignError::Validation(format!(
                "slot content `{content}` contains itself"
            )));
        }
        let open = OpenSlotContent {
            content: content.clone(),
            components: std::mem::take(&mut self.component_stack),
            nodes: std::mem::take(&mut self.node_stack),
        };
        Ok((call_site_scope(inner), open))
    }

    pub(super) fn close_slot_content(&mut self, open: OpenSlotContent) {
        self.open_contents.remove(&open.content);
        self.component_stack = open.components;
        self.node_stack = open.nodes;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{InstanceOverride, LayerOverride, LayerVisualOverride, NodeKind, PageMeta};
    use crate::limits::DesignLimits;
    use crate::scene::tree::expand::expand_scene_with_limits_and_diagnostics;

    fn node(id: &str, kind: NodeKind, children: &[&str]) -> NodeRecord {
        NodeRecord {
            id: NodeId::new(id),
            kind,
            children: children.iter().map(|child| NodeId::new(*child)).collect(),
            ..NodeRecord::default()
        }
    }

    fn slot(id: &str, children: &[&str]) -> NodeRecord {
        let link = (SLOT_CONTENT_REF.to_owned(), "1:9".to_owned());
        NodeRecord {
            component_prop_refs: BTreeMap::from([link]),
            ..node(id, NodeKind::Frame, children)
        }
    }

    /// An instance of `component` that fills the slot at `path` with each of `contents` in turn.
    fn instance(id: &str, component: &str, path: &str, contents: &[&str]) -> NodeRecord {
        let fill = |content: &&str| InstanceOverride {
            target_path: format!("{path}@prop:1:9"),
            value: OverrideValue::Layer(Box::new(LayerOverride {
                visual: Some(Box::new(LayerVisualOverride::new(vec![
                    VisualField::SlotContent((*content).into()),
                ]))),
                ..LayerOverride::default()
            })),
        };
        NodeRecord {
            component_id: Some(NodeId::new(component)),
            instance_overrides: contents.iter().map(fill).collect(),
            ..node(id, NodeKind::Instance, &[])
        }
    }

    /// Expands `root` next to component `card`, whose slot `slot` shows `own` unless it is filled.
    fn expand(
        root: NodeRecord,
        others: Vec<NodeRecord>,
    ) -> DesignResult<(Vec<String>, Vec<String>)> {
        let page = PageMeta {
            id: NodeId::new("page"),
            background_token: None,
            root_children: vec![root.id.clone()],
            ..PageMeta::default()
        };
        let mut nodes = vec![
            node("card", NodeKind::Component, &["slot", "tail"]),
            slot("slot", &["own"]),
            node("own", NodeKind::Rectangle, &[]),
            node("tail", NodeKind::Rectangle, &[]),
            slot("fill", &["pill"]),
            node("pill", NodeKind::Rectangle, &[]),
            root,
        ];
        nodes.extend(others);
        let doc = AkDesignDocument {
            nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
            pages: vec![page.clone()],
            ..AkDesignDocument::default()
        };
        let limits = DesignLimits::default();
        let (shown, diagnostics) =
            expand_scene_with_limits_and_diagnostics(&doc, &page.id, &limits)?;
        let shown = shown.keys().map(|occ| occ.as_str().to_owned()).collect();
        Ok((shown, diagnostics.into_iter().map(|d| d.code).collect()))
    }

    #[test]
    fn content_replaces_the_children_but_not_the_slot() {
        let filled = expand(instance("i", "card", "", &["fill"]), vec![]).unwrap();
        let shown = ["i", "i/slot", "i/slot/pill", "i/tail"].map(str::to_owned);
        assert_eq!(filled, (shown.to_vec(), vec![]));
        let last = expand(instance("i", "card", "", &["gone", "fill"]), vec![]).unwrap();
        assert_eq!(last, filled);
        let (own, _) = expand(instance("i", "card", "", &[]), vec![]).unwrap();
        assert_eq!(own, ["i", "i/slot", "i/slot/own", "i/tail"]);
    }

    #[test]
    fn missing_content_is_reported_and_keeps_the_own_children() {
        let (shown, codes) = expand(instance("i", "card", "", &["gone"]), vec![]).unwrap();
        assert!(shown.contains(&"i/slot/own".to_owned()));
        assert_eq!(codes, ["SlotContentMissing"]);
    }

    #[test]
    fn an_outer_instance_fills_the_slot_of_a_nested_one() {
        let others = vec![
            node("panel", NodeKind::Component, &["inner"]),
            instance("inner", "card", "", &[]),
        ];
        let (shown, _) = expand(instance("i", "panel", "inner/", &["fill"]), others).unwrap();
        assert!(shown.contains(&"i/inner/slot/pill".to_owned()), "{shown:?}");
    }

    #[test]
    fn content_may_use_the_component_it_fills() {
        let others = vec![
            node("nest", NodeKind::Frame, &["again"]),
            instance("again", "card", "", &["fill"]),
        ];
        let (shown, codes) = expand(instance("i", "card", "", &["nest"]), others).unwrap();
        let inner = ["i/slot/again/slot/pill", "i/slot/again/tail", "i/tail"];
        assert!(
            inner.iter().all(|occ| shown.iter().any(|s| s == occ)),
            "{shown:?}"
        );
        assert!(codes.is_empty());
    }

    #[test]
    fn content_that_contains_itself_is_an_error() {
        let others = vec![
            node("loop", NodeKind::Frame, &["again"]),
            instance("again", "card", "", &["loop"]),
        ];
        let error = expand(instance("i", "card", "", &["loop"]), others).unwrap_err();
        assert!(error.to_string().contains("contains itself"), "{error}");
    }
}
