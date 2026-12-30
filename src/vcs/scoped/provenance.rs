//! 3-way merge of project provenance across normalized ids.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{NodeId, ProjectProvenance, SourceSpan};

fn remap_provenance(
    prov: &ProjectProvenance,
    remap: &BTreeMap<NodeId, NodeId>,
    surviving_ids: &BTreeSet<NodeId>,
) -> ProjectProvenance {
    let mut node_sources = BTreeMap::new();
    for (id, span) in &prov.node_sources {
        let mapped = remap.get(id).cloned().unwrap_or_else(|| id.clone());
        if surviving_ids.contains(&mapped) {
            node_sources.insert(mapped, span.clone());
        }
    }
    ProjectProvenance {
        root_manifest: prov.root_manifest.clone(),
        module_files: prov.module_files.clone(),
        node_sources,
    }
}

/// 3-way merges `provenance` across remapped surviving ids so a rename/move on one side wins over same-file span edits on the other.
pub(crate) fn merge_provenance(
    base: &Option<ProjectProvenance>,
    ours: &Option<ProjectProvenance>,
    theirs: &Option<ProjectProvenance>,
    base_remap: &BTreeMap<NodeId, NodeId>,
    ours_remap: &BTreeMap<NodeId, NodeId>,
    theirs_remap: &BTreeMap<NodeId, NodeId>,
    surviving_ids: &BTreeSet<NodeId>,
) -> Option<ProjectProvenance> {
    let b = base
        .as_ref()
        .map(|p| remap_provenance(p, base_remap, surviving_ids));
    let o = ours
        .as_ref()
        .map(|p| remap_provenance(p, ours_remap, surviving_ids));
    let t = theirs
        .as_ref()
        .map(|p| remap_provenance(p, theirs_remap, surviving_ids));

    match (o, t) {
        (None, None) => None,
        (Some(o), None) => Some(o),
        (None, Some(t)) => Some(t),
        (Some(o), Some(t)) => {
            if o == t || b.as_ref() == Some(&t) {
                return Some(o);
            }
            if b.as_ref() == Some(&o) {
                return Some(t);
            }
            let b_manifest = b.as_ref().and_then(|p| p.root_manifest.as_ref());
            let root_manifest =
                if o.root_manifest == t.root_manifest || t.root_manifest.as_ref() == b_manifest {
                    o.root_manifest
                } else if o.root_manifest.as_ref() == b_manifest {
                    t.root_manifest
                } else {
                    o.root_manifest.or(t.root_manifest)
                };

            let mut module_keys: BTreeSet<&String> =
                o.module_files.keys().chain(t.module_files.keys()).collect();
            if let Some(bp) = &b {
                module_keys.extend(bp.module_files.keys());
            }
            let mut module_files = BTreeMap::new();
            for key in module_keys {
                let bv = b.as_ref().and_then(|p| p.module_files.get(key));
                let ov = o.module_files.get(key);
                let tv = t.module_files.get(key);
                let chosen = if ov == tv || tv == bv {
                    ov
                } else if ov == bv {
                    tv
                } else {
                    ov.or(tv)
                };
                if let Some(v) = chosen {
                    module_files.insert(key.clone(), v.clone());
                }
            }

            let mut source_keys: BTreeSet<&NodeId> =
                o.node_sources.keys().chain(t.node_sources.keys()).collect();
            if let Some(bp) = &b {
                source_keys.extend(bp.node_sources.keys());
            }
            let mut node_sources: BTreeMap<NodeId, SourceSpan> = BTreeMap::new();
            for key in source_keys {
                let bv = b.as_ref().and_then(|p| p.node_sources.get(key));
                let ov = o.node_sources.get(key);
                let tv = t.node_sources.get(key);
                let chosen = if ov == tv || tv == bv {
                    ov
                } else if ov == bv {
                    tv
                } else if let (Some(bs), Some(os), Some(ts)) = (bv, ov, tv) {
                    if os.file == bs.file && ts.file != bs.file {
                        Some(ts)
                    } else {
                        Some(os)
                    }
                } else {
                    ov.or(tv)
                };
                if let Some(span) = chosen {
                    node_sources.insert(key.clone(), span.clone());
                }
            }

            Some(ProjectProvenance {
                root_manifest,
                module_files,
                node_sources,
            })
        }
    }
}
