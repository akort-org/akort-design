//! Conflicts for pages and nodes that both sides moved to different files.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{DiffValue, NodeId};
use crate::vcs::scoped::{display_scoped_id, node_file_before};

use super::conflict_values::MergeState;
use super::index::MergeDocIndex;

/// Pushes one `path` conflict per file that both sides renamed differently, and one `file` conflict per single entity moved to different files.
pub(super) fn report_divergent_file_moves(
    sides: [&MergeDocIndex<'_>; 3],
    canon_to_orig: [&BTreeMap<NodeId, NodeId>; 3],
    state: &mut MergeState,
) {
    let file = |side: usize, id: &NodeId| {
        let original = canon_to_orig[side].get(id).unwrap_or(id);
        node_file_before(sides[side].doc, id, original)
    };
    let diverged = |ids: [&NodeId; 3]| -> Option<[String; 3]> {
        let (b, o, t) = (file(0, ids[0])?, file(1, ids[1])?, file(2, ids[2])?);
        (b != o && b != t && o != t).then(|| [b.into_owned(), o.into_owned(), t.into_owned()])
    };

    let mut moves: BTreeMap<[String; 3], Vec<String>> = BTreeMap::new();
    let [ours_pages, theirs_pages] = [1, 2].map(|side| {
        sides[side]
            .doc
            .pages
            .iter()
            .map(|p| &p.id)
            .collect::<BTreeSet<_>>()
    });
    for page in &sides[0].doc.pages {
        let id = &page.id;
        if ours_pages.contains(id)
            && theirs_pages.contains(id)
            && let Some(files) = diverged([id; 3])
        {
            let label = format!("page:{}", display_scoped_id(id.as_str()));
            moves.entry(files).or_default().push(label);
        }
    }
    for (key, base) in &sides[0].by_key {
        if let (Some(ours), Some(theirs)) = (sides[1].by_key.get(key), sides[2].by_key.get(key))
            && let Some(files) = diverged([&base.id, &ours.id, &theirs.id])
        {
            moves.entry(files).or_default().push(key.to_string());
        }
    }
    if moves.is_empty() {
        return;
    }

    let mut files_left: BTreeSet<String> = BTreeSet::new();
    for side in [1, 2] {
        let doc = sides[side].doc;
        for id in doc.nodes.keys().chain(doc.pages.iter().map(|p| &p.id)) {
            files_left.extend(file(side, id).map(|f| f.into_owned()));
        }
    }
    for (files, labels) in moves {
        let is_rename = !files_left.contains(&files[0]);
        let (targets, property) = if is_rename {
            (vec![format!("file:{}", files[0])], "path")
        } else {
            (labels, "file")
        };
        let [base, ours, theirs] = files.map(DiffValue::String);
        for target in targets {
            state.push_conflict(target, property, base.clone(), ours.clone(), theirs.clone());
        }
    }
}
