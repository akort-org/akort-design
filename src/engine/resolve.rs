//! Turns a document into a [`ResolvedView`]: instances, bindings, layout and transforms.
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::scoped_id::{FoundNode, OccSegment, node_address, parse_occurrence_path};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, IgnoredInput, NodeId, PageMeta, RenderFacts,
    ResolvedBindings, ResolvedView, ThemeOverlay, ViewportSpec, absent_token, split_ref,
};
use crate::layout::stored::{StoredLayoutInput, resolve_stored};
use crate::layout::taffy_adapter::{compute_layout_of_roots, compute_world_transforms_of_roots};
use crate::limits::DesignLimits;
use crate::scene::tree::{OverrideUses, expand_page_roots};
use crate::scene::validate_tree_with_limits;
use crate::split_io::node_uses_tokens_or_styles;
use crate::text_icons::CosmicTextShaper;
use crate::variables::resolve::{
    page_background, report_ignored_values, resolve_view_bindings_with_diagnostics,
};

use super::cache::{is_container, stale_stored_text_nodes, with_requested_roots};
use super::undrawn_glass::report_undrawn_glass;
use super::unscaled_boolean::report_unscaled_booleans;
use crate::ir::extend_diagnostics_dedup;

/// The page roots to resolve; a page without an entry is left out, `None` stands for all its roots.
type PageRoots = BTreeMap<NodeId, Option<BTreeSet<NodeId>>>;

/// Resolves the whole document without a workspace, so wasm can share it.
pub(crate) fn resolve_document_view(
    doc: &AkDesignDocument,
    overlay: Option<&ThemeOverlay>,
    viewport: Option<&ViewportSpec>,
    shaper: &CosmicTextShaper,
    limits: &DesignLimits,
) -> DesignResult<ResolvedView> {
    resolve_scoped_view(doc, overlay, viewport, shaper, limits, None)
}

/// Resolves only the page roots that contain `targets`, or everything without targets.
///
/// The result is the matching part of the whole view, so a target looks the same whatever else is asked for.
/// Tree validation still covers the document, while limits, errors and diagnostics of other roots do not apply.
pub(crate) fn resolve_scoped_view(
    doc: &AkDesignDocument,
    overlay: Option<&ThemeOverlay>,
    viewport: Option<&ViewportSpec>,
    shaper: &CosmicTextShaper,
    limits: &DesignLimits,
    targets: Option<&[&str]>,
) -> DesignResult<ResolvedView> {
    let limits = limits.clamped_to_hard_ceilings();
    validate_tree_with_limits(doc, &limits)?;

    let computed_for = reason_to_compute(overlay, viewport);
    let requested = match (figma_render_facts(doc), computed_for) {
        // The file itself says where the layers of its hidden masters are.
        (Some(_), None) => BTreeSet::new(),
        _ => unplaced_roots_of_targets(doc, targets.unwrap_or_default()),
    };
    let doc = with_requested_roots(doc, requested);
    let doc = doc.as_ref();
    let scope = targets.and_then(|targets| roots_of_targets(doc, targets, viewport.is_some()));
    let pages: Vec<(&NodeId, Option<&BTreeSet<NodeId>>)> = doc
        .pages
        .iter()
        .filter_map(|page| match &scope {
            None => Some((&page.id, None)),
            Some(scope) => scope.get(&page.id).map(|roots| (&page.id, roots.as_ref())),
        })
        .collect();

    let mut instances = BTreeMap::new();
    let mut diagnostics = Vec::new();
    if let Some(preserved) = doc.preserved.as_ref() {
        extend_diagnostics_dedup(
            &mut diagnostics,
            preserved.import_diagnostics().to_capability_diagnostics(),
        );
    }
    let mut uses = OverrideUses::of(doc);
    for &(page_id, roots) in &pages {
        let (expanded, page_diags) = expand_page_roots(doc, page_id, roots, &limits, &mut uses)?;
        instances.extend(expanded);
        extend_diagnostics_dedup(&mut diagnostics, page_diags);
    }

    let (tokens, mut bindings, binding_diags) =
        resolve_view_bindings_with_diagnostics(doc, &instances, overlay)?;
    let shown_pages = doc.pages.iter();
    for page in shown_pages.filter(|page| pages.iter().any(|(id, _)| **id == page.id)) {
        page_background(doc, &tokens, page)?;
        diagnostics.extend(absent_background(doc, page));
    }
    extend_diagnostics_dedup(&mut diagnostics, binding_diags);
    if let Some(scope) = &scope
        && bindings_are_empty(&bindings)
    {
        bindings = first_bindings_outside(doc, scope, overlay, &limits)?;
    }

    let mut resolved = ResolvedView {
        active_modes: tokens.active_modes.clone(),
        viewport: viewport.cloned(),
        tokens,
        bindings,
        instances,
        layout: BTreeMap::new(),
        world_transforms: BTreeMap::new(),
        stored_geometry: BTreeSet::new(),
        diagnostics,
    };
    let ignored = ignored_input(doc, &resolved, scope.is_none(), overlay, uses, &limits);
    extend_diagnostics_dedup(&mut resolved.diagnostics, ignored);

    let stale = stale_stored_text_nodes(doc);
    let facts = figma_render_facts(doc);
    if let (Some(facts), None) = (facts, computed_for) {
        let input = StoredLayoutInput {
            doc,
            facts,
            shaper,
            stale: &stale,
            limits: &limits,
        };
        let stored = resolve_stored(&input, &pages, &mut resolved)?;
        resolved.layout = stored.layout;
        resolved.world_transforms = stored.world_transforms;
        resolved.stored_geometry = stored.stored_geometry;
        extend_diagnostics_dedup(&mut resolved.diagnostics, stored.diagnostics);
    } else {
        if let (Some(_), Some(reason)) = (facts, computed_for) {
            resolved.diagnostics.push(CapabilityDiagnostic {
                code: "StoredLayoutNotUsed".to_owned(),
                node_id: None,
                message: format!(
                    "{reason} can change every size, so the layout was computed instead of taken from the file"
                ),
            });
        }
        for &(page_id, roots) in &pages {
            let layout =
                compute_layout_of_roots(doc, page_id, roots, &resolved, shaper, &limits, &stale)?;
            let transforms = compute_world_transforms_of_roots(
                doc, page_id, roots, &resolved, &layout, &limits,
            )?;
            resolved.layout.extend(layout);
            resolved.world_transforms.extend(transforms);
        }
        if !IgnoredInput::is_reported_by_compile(doc) {
            let mut found = IgnoredInput::new(doc);
            report_unscaled_booleans(doc, &resolved, &mut found);
            extend_diagnostics_dedup(&mut resolved.diagnostics, found.into_diagnostics());
        }
    }

    resolved.normalize();
    Ok(resolved)
}

/// Says that `page` shows its stored background, because the file lacks the variable behind it.
fn absent_background(doc: &AkDesignDocument, page: &PageMeta) -> Option<CapabilityDiagnostic> {
    let (base, _) = split_ref(page.background_token.as_deref()?).ok()?;
    let id = absent_token(doc, base)?;
    Some(CapabilityDiagnostic {
        code: "UnresolvedVariableBinding".to_owned(),
        node_id: Some(page.id.as_str().to_owned()),
        message: format!(
            "the variable `{id}` is missing from the document, so the page keeps its stored background"
        ),
    })
}

/// What `doc` states and no renderer applies, for the layers in `view` or, if it is whole, for all of them.
fn ignored_input<'a>(
    doc: &'a AkDesignDocument,
    view: &ResolvedView,
    is_whole_view: bool,
    overlay: Option<&ThemeOverlay>,
    uses: OverrideUses<'a>,
    limits: &DesignLimits,
) -> Vec<CapabilityDiagnostic> {
    if IgnoredInput::is_reported_by_compile(doc) {
        return Vec::new();
    }
    let mut found = IgnoredInput::new(doc);
    uses.report(doc, limits, is_whole_view, &mut found);
    report_undrawn_glass(doc, Some(view), is_whole_view, overlay, limits, &mut found);
    if is_whole_view {
        report_ignored_values(doc, doc.nodes.values(), doc.styles.iter(), &mut found);
        return found.into_diagnostics();
    }
    let layers = view.instances.values();
    let ids: BTreeSet<&NodeId> = layers
        .flat_map(|inst| [Some(&inst.source_node_id), inst.component_id.as_ref()])
        .flatten()
        .collect();
    let nodes = || ids.iter().filter_map(|id| doc.nodes.get(*id));
    let used: BTreeSet<&String> = nodes().flat_map(|node| node.style_refs.values()).collect();
    let styles = doc.styles.iter();
    let styles = styles.filter(|(key, style)| used.contains(key) || used.contains(&style.name));
    report_ignored_values(doc, nodes(), styles, &mut found);
    found.into_diagnostics()
}

/// What an unedited import states and no renderer applies; its overrides take a view to judge.
pub(super) fn ignored_values(
    doc: &AkDesignDocument,
    overlay: Option<&ThemeOverlay>,
    limits: &DesignLimits,
) -> Vec<CapabilityDiagnostic> {
    let mut found = IgnoredInput::new(doc);
    report_ignored_values(doc, doc.nodes.values(), doc.styles.iter(), &mut found);
    report_undrawn_glass(doc, None, true, overlay, limits, &mut found);
    found.into_diagnostics()
}

/// The geometry a render-only import kept, unless Akort itself compiled a file with instances.
///
/// It stores nothing for the layers of an instance, so for such a file the layout engine is the only authority.
fn figma_render_facts(doc: &AkDesignDocument) -> Option<&RenderFacts> {
    let message = doc.preserved.as_deref()?.wire_store.render_only.as_ref()?;
    if message.is_compiled_from_akdesign() {
        return None;
    }
    let facts = message.render_facts();
    (!facts.is_empty() && !facts.instances.are_all_bare()).then_some(facts)
}

/// What makes the sizes stored in a file unusable for this view.
fn reason_to_compute(
    overlay: Option<&ThemeOverlay>,
    viewport: Option<&ViewportSpec>,
) -> Option<&'static str> {
    let has_overlay =
        overlay.is_some_and(|o| !o.active_modes.is_empty() || !o.token_overrides.is_empty());
    match (viewport, has_overlay) {
        (Some(_), true) => Some("a viewport and a theme overlay"),
        (Some(_), false) => Some("a viewport"),
        (None, true) => Some("a theme overlay"),
        (None, false) => None,
    }
}

/// `None` when a target is not known to sit under a page root; only the whole view can answer for it.
fn roots_of_targets(
    doc: &AkDesignDocument,
    targets: &[&str],
    has_viewport: bool,
) -> Option<PageRoots> {
    let mut scope = PageRoots::new();
    for target in targets {
        if let FoundNode::One(id) = doc.find_node(target)
            && doc.pages.iter().any(|page| page.id == id)
        {
            scope.insert(id, None);
            continue;
        }
        for (page, root) in roots_of_target(doc, target)? {
            // Which roots a viewport resizes depends on every root of the page.
            if has_viewport {
                scope.insert(page.clone(), None);
            } else if let Some(roots) = scope
                .entry(page.clone())
                .or_insert_with(|| Some(BTreeSet::new()))
            {
                roots.insert(root.clone());
            }
        }
    }
    Some(scope)
}

/// Resolves a target with `find_node` and occurrence-path parsing; ambiguous or unknown targets return `None`.
fn roots_of_target<'a>(
    doc: &'a AkDesignDocument,
    target: &str,
) -> Option<Vec<(&'a NodeId, &'a NodeId)>> {
    let root_of_node = |id: &NodeId| -> Option<(&'a NodeId, &'a NodeId)> {
        let node = doc.nodes.get(id)?;
        let ancestors =
            std::iter::successors(Some(node), |node| doc.nodes.get(node.parent.as_ref()?));
        // The tree is validated, so the walk ends; the outermost page root wins.
        ancestors
            .filter_map(|node| page_of_root(doc, &node.id))
            .last()
    };

    Some(vec![root_of_node(&node_of_target(doc, target)?)?])
}

/// The node that `target` names, or for a path into an instance the node at its start.
fn node_of_target(doc: &AkDesignDocument, target: &str) -> Option<NodeId> {
    match doc.find_node(target) {
        FoundNode::One(id) => return Some(id),
        FoundNode::Many(_) => return None,
        FoundNode::None => {}
    }

    let segments = parse_occurrence_path(doc, target)?;
    let first_raw: Cow<'_, str> = match *segments.first()? {
        OccSegment::Address { file, local } => Cow::Owned(node_address(file, local)),
        OccSegment::Plain(seg) => Cow::Borrowed(seg),
    };
    match doc.find_node(&first_raw) {
        FoundNode::One(id) => Some(id),
        FoundNode::Many(_) | FoundNode::None => None,
    }
}

/// The outermost layers around the targets that lie on no page, such as an imported master.
fn unplaced_roots_of_targets(doc: &AkDesignDocument, targets: &[&str]) -> BTreeSet<NodeId> {
    let root_of = |target: &&str| -> Option<NodeId> {
        let node = doc.nodes.get(&node_of_target(doc, target)?)?;
        let around = std::iter::successors(Some(node), |node| doc.nodes.get(node.parent.as_ref()?));
        let mut root = None;
        for layer in around.take_while(|layer| !is_container(layer.kind)) {
            if page_of_root(doc, &layer.id).is_some() {
                return None;
            }
            root = Some(&layer.id);
        }
        root.cloned()
    };
    targets.iter().filter_map(root_of).collect()
}

fn page_of_root<'a>(doc: &'a AkDesignDocument, id: &NodeId) -> Option<(&'a NodeId, &'a NodeId)> {
    doc.pages.iter().find_map(|page| {
        let root = page.root_children.iter().find(|root| *root == id)?;
        Some((&page.id, root))
    })
}

fn bindings_are_empty(bindings: &ResolvedBindings) -> bool {
    bindings.node_values.is_empty()
        && bindings.resolved_styles.is_empty()
        && bindings.authored_sizes.is_empty()
}

/// Layout and recording ask whether the document binds anything at all, so a scope that binds nothing
/// takes along the entries of the first root elsewhere that does.
fn first_bindings_outside(
    doc: &AkDesignDocument,
    scope: &PageRoots,
    overlay: Option<&ThemeOverlay>,
    limits: &DesignLimits,
) -> DesignResult<ResolvedBindings> {
    if !doc.nodes.values().any(node_uses_tokens_or_styles) {
        return Ok(ResolvedBindings::default());
    }
    for page in &doc.pages {
        let in_scope = scope.get(&page.id);
        for root in &page.root_children {
            let known = match in_scope {
                Some(None) => true,
                Some(Some(roots)) => roots.contains(root),
                None => false,
            };
            if known {
                continue;
            }
            // An invalid root elsewhere has no whole view to agree with and must not fail this one.
            let roots = BTreeSet::from([root.clone()]);
            let Ok((instances, _)) = expand_page_roots(
                doc,
                &page.id,
                Some(&roots),
                limits,
                &mut OverrideUses::default(),
            ) else {
                continue;
            };
            let Ok((_, bindings, _)) =
                resolve_view_bindings_with_diagnostics(doc, &instances, overlay)
            else {
                continue;
            };
            if !bindings_are_empty(&bindings) {
                return Ok(bindings);
            }
        }
    }
    Ok(ResolvedBindings::default())
}

#[cfg(test)]
#[path = "resolve_tests.rs"]
mod tests;
