//! Turns the loaded modules of a project back into source text.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{
    AkDesignDocument, NodeId, NodeKind, OccurrenceId, ParseMode, ParsedModule, scoped_id,
};
use crate::lang::formatter::{Formatted, format_checked};
use crate::limits::DesignLimits;
use crate::linker::{LoadedModule, ProjectGraph, link_project_with_limits, sha256_hex};
use crate::scene::expand_subtree_with_limits;

/// Formats all modules of `graph`, which were loaded from their files under `mode`, with their comments.
///
/// # Errors
/// Returns [`DesignError::Merge`] if a file no longer has the digest it was loaded with, what
/// [`crate::lang::AkDesignFormatter::format_source`] returns, and [`DesignError::Validation`] if
/// something would be drawn in another order.
pub(super) fn format_modules(
    fs: &dyn WorkspaceFs,
    graph: &ProjectGraph,
    mode: ParseMode,
    limits: &DesignLimits,
) -> DesignResult<BTreeMap<String, String>> {
    let mut texts = BTreeMap::new();
    let mut printed = graph.clone();
    let mut regrouped: BTreeMap<&str, BTreeSet<NodeId>> = BTreeMap::new();
    for (rel_path, loaded) in &graph.modules {
        let own = format_loaded(fs, loaded, mode, limits, &BTreeSet::new())?;
        let changed = regrouped_instances(&loaded.parsed, &own.module);
        if !changed.is_empty() {
            regrouped.insert(rel_path, changed);
        }
        texts.insert(rel_path.clone(), own.text);
        state_printed(&mut printed, rel_path, own.module);
    }
    for (rel_path, changed) in regrouped {
        let moved = drawn_otherwise(graph, &printed, rel_path, &changed, limits)?;
        let Some(first) = moved.first() else {
            continue;
        };
        let loaded = &graph.modules[rel_path];
        let own = format_loaded(fs, loaded, mode, limits, &moved)?;
        if !regrouped_instances(&loaded.parsed, &own.module).is_disjoint(&moved) {
            let line = loaded.parsed.spans.get(first).map_or(1, |span| span.line);
            return Err(DesignError::Validation(format!(
                "{rel_path}:{line}: cannot format this file, the children of `{first}` would be drawn in another order; nothing was written"
            )));
        }
        texts.insert(rel_path.to_owned(), own.text);
    }
    Ok(texts)
}

fn format_loaded(
    fs: &dyn WorkspaceFs,
    loaded: &LoadedModule,
    mode: ParseMode,
    limits: &DesignLimits,
    as_written: &BTreeSet<NodeId>,
) -> DesignResult<Formatted> {
    let source = read_unchanged(fs, &loaded.rel_path, &loaded.sha256, limits)?;
    format_checked(&source, &loaded.parsed, mode, limits, as_written)
}

/// Reads the source of a module that was loaded with the digest `sha256`.
///
/// # Errors
/// Returns [`DesignError::Merge`] if the file has another digest now, and read errors.
pub(super) fn read_unchanged(
    fs: &dyn WorkspaceFs,
    rel_path: &str,
    sha256: &str,
    limits: &DesignLimits,
) -> DesignResult<String> {
    let source = fs.read_to_string(rel_path, limits.max_source_bytes)?;
    if sha256_hex(source.as_bytes()) != sha256 {
        return Err(DesignError::Merge(format!(
            "file `{rel_path}` changed after it was loaded; nothing was written"
        )));
    }
    Ok(source)
}

fn state_printed(graph: &mut ProjectGraph, rel_path: &str, module: ParsedModule) {
    if let Some(loaded) = graph.modules.get_mut(rel_path) {
        loaded.parsed.document = module.document;
        loaded.parsed.slots = module.slots;
        loaded.parsed.slot_fills = module.slot_fills;
    }
}

/// The instances whose slot children stand in other blocks or in another order than before.
fn regrouped_instances(old: &ParsedModule, new: &ParsedModule) -> BTreeSet<NodeId> {
    let is_same = |id: &NodeId| {
        old.slot_fills.get(id) == new.slot_fills.get(id)
            && old.document.nodes.get(id).map(|node| &node.children)
                == new.document.nodes.get(id).map(|node| &node.children)
    };
    let nodes = old.document.nodes.values();
    nodes
        .filter(|node| node.kind == NodeKind::Instance && !is_same(&node.id))
        .map(|node| node.id.clone())
        .collect()
}

/// Which of the instances `changed` in `rel_path` the linked project draws in another order.
fn drawn_otherwise(
    old: &ProjectGraph,
    new: &ProjectGraph,
    rel_path: &str,
    changed: &BTreeSet<NodeId>,
    limits: &DesignLimits,
) -> DesignResult<BTreeSet<NodeId>> {
    let link = |graph: &ProjectGraph| {
        let mut graph = graph.clone();
        rel_path.clone_into(&mut graph.entrypoint);
        link_project_with_limits(graph, limits).map(|linked| linked.document)
    };
    // What does not link is not drawn, so it has no order that could change.
    let Ok(old) = link(old) else {
        return Ok(BTreeSet::new());
    };
    let new = link(new)?;
    // An id that other files use too has another name in the linked document.
    let linked_id = |id: &NodeId| {
        let scoped = scoped_id(id.as_str(), rel_path);
        let is_linked = old.nodes.contains_key(&scoped);
        if is_linked { scoped } else { id.clone() }
    };
    let changed_there: BTreeSet<NodeId> = changed.iter().map(linked_id).collect();
    let mut moved = BTreeSet::new();
    for own in changed {
        let id = &linked_id(own);
        let Ok(before) = drawn_order(&old, id, &changed_there, limits) else {
            continue;
        };
        if before != drawn_order(&new, id, &changed_there, limits)? {
            moved.insert(own.clone());
        }
    }
    Ok(moved)
}

/// What the instance `id` draws from below to above, without what the other ones in `changed` draw.
fn drawn_order(
    doc: &AkDesignDocument,
    id: &NodeId,
    changed: &BTreeSet<NodeId>,
    limits: &DesignLimits,
) -> DesignResult<Vec<NodeId>> {
    let drawn = expand_subtree_with_limits(doc, id, limits)?;
    let mut order = Vec::new();
    let mut open: Vec<&OccurrenceId> = drawn
        .values()
        .filter(|own| own.parent.is_none())
        .map(|own| &own.occurrence_id)
        .collect();
    while let Some(own) = open.pop().and_then(|own| drawn.get(own)) {
        let source = &own.source_node_id;
        order.push(source.clone());
        if source == id || !changed.contains(source) {
            open.extend(own.children.iter().rev());
        }
    }
    Ok(order)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::fs::JailedFs;

    #[test]
    fn a_source_that_changed_after_loading_is_refused() {
        let dir = TempDir::new().unwrap();
        let fs = JailedFs::new(dir.path()).unwrap();
        let read = |sha256: &str| read_unchanged(&fs, "a.akd", sha256, &DesignLimits::default());
        let loaded = "// one\n";
        std::fs::write(dir.path().join("a.akd"), loaded).unwrap();
        let sha256 = sha256_hex(loaded.as_bytes());
        assert_eq!(read(&sha256).unwrap(), loaded);

        std::fs::write(dir.path().join("a.akd"), "// two\n").unwrap();
        let err = read(&sha256).unwrap_err();
        assert!(matches!(&err, DesignError::Merge(_)), "{err}");
        assert!(err.to_string().contains("a.akd"), "{err}");
    }
}
