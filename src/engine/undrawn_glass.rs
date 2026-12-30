//! Finds glass on layers whose kind draws none: the layer or the instance that states it is named once.

use std::collections::BTreeSet;

use crate::ir::{
    AkDesignDocument, Effect, ExpandedInstance, IgnoredInput, IgnoredKind, InstanceOverride,
    NodeId, NodeKind, NodeRecord, OccurrenceId, OverrideValue, ResolvedView, VisualField,
    has_visible_glass,
};
use crate::layout::{matching_overrides, resolve_occurrence};

use super::cache::find_style;

/// Collects findings, each of which is an author and, for an instance, the path of its override.
struct Reporter<'a, 'o> {
    doc: &'a AkDesignDocument,
    out: &'o mut IgnoredInput<'a>,
    reported: BTreeSet<(&'a NodeId, Option<&'a str>)>,
}

/// Reports glass that is kept but not drawn, on the layers that `view` shows.
///
/// With `is_whole` the layers that no page shows outside of an instance are judged too, by what they state themselves.
pub(super) fn report_undrawn_glass<'a>(
    doc: &'a AkDesignDocument,
    view: Option<&ResolvedView>,
    is_whole: bool,
    out: &mut IgnoredInput<'a>,
) {
    let mut reporter = Reporter {
        doc,
        out,
        reported: BTreeSet::new(),
    };
    if let Some(view) = view {
        reporter.shown(view);
    }
    if !is_whole {
        return;
    }
    let mut judged = None;
    for node in doc.nodes.values().filter(|node| may_state_glass(doc, node)) {
        let judged = judged.get_or_insert_with(|| view.map(outside_instances).unwrap_or_default());
        if !judged.contains(&node.id) {
            reporter.stated(node);
        }
    }
}

/// The layers that the view shows as they are, and not only as part of an instance.
fn outside_instances(view: &ResolvedView) -> BTreeSet<&NodeId> {
    let is_outside = |layer: &&ExpandedInstance| {
        let above = |layer: &ExpandedInstance| view.instances.get(layer.parent.as_ref()?);
        let mut around = std::iter::successors(above(layer), |layer| above(layer));
        !around.any(|layer| layer.effective_node.kind == NodeKind::Instance)
    };
    let layers = view.instances.values().filter(is_outside);
    layers.map(|layer| &layer.source_node_id).collect()
}

impl<'a> Reporter<'a, '_> {
    fn shown(&mut self, view: &ResolvedView) {
        let doc = self.doc;
        let has_glass_style = doc.styles.values().any(|s| has_visible_glass(&s.effects));
        for (occ_id, layer) in &view.instances {
            let own = &layer.effective_node;
            if own.kind.draws_glass() || !(has_glass_style || has_visible_glass(&own.effects)) {
                continue;
            }
            let drawn = resolve_occurrence(doc, view, occ_id, &layer.source_node_id);
            if !drawn.is_some_and(|drawn| has_visible_glass(&drawn.node.effects))
                || !is_shown(doc, view, occ_id)
            {
                continue;
            }
            // The outermost override wins, so it is the one that put the glass there.
            let overrides = matching_overrides(view, occ_id, |ov| states_glass(doc, ov));
            let by_override = overrides.last().and_then(|(inst, ov)| {
                let inst = doc.nodes.get(&inst.id)?;
                let stated = inst.instance_overrides.iter();
                let mut stated = stated.filter(|own| own.target_path == ov.target_path);
                Some((inst, Some(stated.next()?.target_path.as_str())))
            });
            let stated = doc.nodes.get(&layer.source_node_id);
            if let Some((author, path)) = by_override.or(stated.map(|node| (node, None))) {
                self.report(author, path, own.kind);
            }
        }
    }

    /// Judges a layer by the document alone.
    fn stated(&mut self, node: &'a NodeRecord) {
        let doc = self.doc;
        // The tree is validated, so the walk ends.
        let mut around =
            std::iter::successors(Some(node), |node| doc.nodes.get(node.parent.as_ref()?));
        if !around.all(is_visible) {
            return;
        }
        if !node.kind.draws_glass() {
            self.report(node, None, node.kind);
            return;
        }
        for ov in &node.instance_overrides {
            if !states_glass(doc, ov) {
                continue;
            }
            let target = override_target(doc, &ov.target_path);
            if let Some(target) = target.filter(|t| !t.kind.draws_glass() && is_visible(t)) {
                self.report(node, Some(&ov.target_path), target.kind);
            }
        }
    }

    fn report(&mut self, author: &'a NodeRecord, override_path: Option<&'a str>, kind: NodeKind) {
        if !self.reported.insert((&author.id, override_path)) {
            return;
        }
        self.out.on_node(IgnoredKind::GlassNotDrawn, author, || {
            let what = if kind == NodeKind::Icon { "icon" } else { "text" };
            let origin = override_path.map_or_else(String::new, |path| format!("override `{path}`: "));
            format!(
                "{origin}`glass` is kept for the .fig file but not drawn on {what}; put it on a frame or shape behind the {what} instead"
            )
        });
    }
}

/// Whether a layer without an outline, or an override of an instance, states glass.
fn may_state_glass(doc: &AkDesignDocument, node: &NodeRecord) -> bool {
    if !node.kind.draws_glass() {
        return has_visible_glass(stated_effects(doc, node));
    }
    let mut overrides = node.instance_overrides.iter();
    node.kind == NodeKind::Instance && overrides.any(|ov| states_glass(doc, ov))
}

/// Whether the layer and everything around it are visible, with their bindings applied.
fn is_shown(doc: &AkDesignDocument, view: &ResolvedView, occ_id: &OccurrenceId) -> bool {
    let layers = std::iter::successors(view.instances.get_key_value(occ_id), |(_, layer)| {
        view.instances.get_key_value(layer.parent.as_ref()?)
    });
    let mut layers = layers.take(view.instances.len());
    layers.all(|(id, layer)| {
        resolve_occurrence(doc, view, id, &layer.source_node_id)
            .is_some_and(|layer| is_visible(&layer.node))
    })
}

fn is_visible(node: &NodeRecord) -> bool {
    node.visible && node.opacity > 0.0
}

/// The effects of the style of a node, which win over its own.
fn stated_effects<'a>(doc: &'a AkDesignDocument, node: &'a NodeRecord) -> &'a [Effect] {
    let styles = node.style_refs.values();
    let mut styles = styles.filter_map(|name| find_style(doc, name));
    let styled = styles.find(|(_, style)| !style.effects.is_empty());
    styled.map_or(&node.effects, |(_, style)| &style.effects)
}

fn states_glass(doc: &AkDesignDocument, ov: &InstanceOverride) -> bool {
    let OverrideValue::Layer(layer) = &ov.value else {
        return false;
    };
    let mut fields = layer.visual.iter().flat_map(|visual| visual.fields());
    fields.any(|field| match field {
        VisualField::Effects(effects) => has_visible_glass(effects),
        VisualField::EffectStyle(Some(name)) => {
            find_style(doc, name).is_some_and(|(_, style)| has_visible_glass(&style.effects))
        }
        _ => false,
    })
}

fn override_target<'a>(doc: &'a AkDesignDocument, path: &str) -> Option<&'a NodeRecord> {
    let last = path.rsplit('/').next()?;
    doc.nodes.get(&NodeId::new(last)).or_else(|| {
        let mut nodes = doc.nodes.values();
        nodes.find(|node| {
            node.source_id
                .as_ref()
                .is_some_and(|id| id.as_str() == last)
        })
    })
}

#[cfg(test)]
#[path = "undrawn_glass_tests.rs"]
mod tests;
