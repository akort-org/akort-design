//! Finds glass on layers whose kind draws none: the layer or the instance that states it is named once.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignError;
use crate::ir::{
    AkDesignDocument, Effect, IgnoredInput, IgnoredKind, InstanceOverride, NodeId, NodeKind,
    NodeRecord, OccurrenceId, OverrideValue, ResolvedView, ThemeOverlay, VisualField,
    has_visible_glass,
};
use crate::layout::{matching_overrides, resolve_occurrence};
use crate::limits::DesignLimits;
use crate::scene::tree::expand_subtree_with_limits;
use crate::variables::resolve::resolve_view_bindings_with_diagnostics;

use super::cache::find_style;

/// Collects findings, each of which is an author and, for an instance, the path of its override.
struct Reporter<'a, 'o> {
    doc: &'a AkDesignDocument,
    out: &'o mut IgnoredInput<'a>,
    reported: BTreeSet<(&'a NodeId, Option<&'a str>)>,
}

/// Reports glass that is kept but not drawn, on the layers that `view` shows.
///
/// With `is_whole` the roots that `view` leaves out, or all of them without a view, are expanded and judged too.
pub(super) fn report_undrawn_glass<'a>(
    doc: &'a AkDesignDocument,
    view: Option<&ResolvedView>,
    is_whole: bool,
    overlay: Option<&ThemeOverlay>,
    limits: &DesignLimits,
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
    let roots = roots_to_expand(doc, view);
    let mut instances = BTreeMap::new();
    for root in &roots {
        match expand_subtree_with_limits(doc, &root.id, limits) {
            Ok(expanded) => instances.extend(expanded),
            Err(error) => reporter.not_checked(root, &error),
        }
    }
    if instances.is_empty() {
        return;
    }
    match resolve_view_bindings_with_diagnostics(doc, &instances, overlay) {
        Ok((tokens, bindings, _)) => reporter.shown(&ResolvedView {
            tokens,
            bindings,
            instances,
            ..ResolvedView::default()
        }),
        Err(error) => {
            for root in roots {
                reporter.not_checked(root, &error);
            }
        }
    }
}

/// The outermost layers that `view` leaves out and that can show glass on a layer without an outline.
fn roots_to_expand<'a>(
    doc: &'a AkDesignDocument,
    view: Option<&ResolvedView>,
) -> Vec<&'a NodeRecord> {
    let stating: Vec<&NodeRecord> = doc
        .nodes
        .values()
        .filter(|node| may_state_glass(doc, node))
        .collect();
    if stating.is_empty() {
        return Vec::new();
    }
    // The tree is validated, so the walk ends.
    let root_of = |node| {
        let above = |node: &&'a NodeRecord| doc.nodes.get(node.parent.as_ref()?);
        std::iter::successors(Some(node), above).last()
    };
    let mut ids: BTreeSet<&NodeId> = stating
        .into_iter()
        .filter_map(root_of)
        .map(|root| &root.id)
        .collect();
    match view {
        Some(view) => {
            let layers = view.instances.values();
            for layer in layers.filter(|layer| layer.parent.is_none()) {
                ids.remove(&layer.source_node_id);
            }
        }
        // Any instance may show the glass that a component states.
        None => ids.extend(doc.pages.iter().flat_map(|page| &page.root_children)),
    }
    ids.into_iter().filter_map(|id| doc.nodes.get(id)).collect()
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

    fn not_checked(&mut self, root: &'a NodeRecord, error: &DesignError) {
        self.out.on_node(IgnoredKind::GlassNotChecked, root, || {
            format!("the glass effects in this layer could not be checked: {error}")
        });
    }

    fn report(&mut self, author: &'a NodeRecord, override_path: Option<&'a str>, kind: NodeKind) {
        if !self.reported.insert((&author.id, override_path)) {
            return;
        }
        self.out.on_node(IgnoredKind::GlassNotDrawn, author, || {
            let what = match kind {
                NodeKind::Icon => "icon",
                NodeKind::Line => "line",
                _ => "text",
            };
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
pub(super) fn is_shown(doc: &AkDesignDocument, view: &ResolvedView, occ_id: &OccurrenceId) -> bool {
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

#[cfg(test)]
#[path = "undrawn_glass_tests.rs"]
mod tests;
