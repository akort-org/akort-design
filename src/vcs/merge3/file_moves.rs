//! Conflicts for pages and nodes that both sides moved to different files.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{DiffValue, NodeId, local_id};
use crate::vcs::scoped::{display_scoped_id, node_file_before};

use super::conflict_values::MergeState;
use super::index::MergeDocIndex;

/// Pushes one `path` conflict per file that both sides renamed differently, and one `file` conflict per single entity moved to different files.
pub(super) fn report_divergent_file_moves<'a>(
    sides: [&'a MergeDocIndex<'a>; 3],
    canon_to_orig: [&'a BTreeMap<NodeId, NodeId>; 3],
    state: &mut MergeState,
) {
    let file = |side: usize, id: &'a NodeId| {
        let original = canon_to_orig[side].get(id).unwrap_or(id);
        node_file_before(sides[side].doc, id, original)
    };
    let diverged = |ids: [&'a NodeId; 3]| -> Option<[String; 3]> {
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
    let undecided = undecided_renames(sides, &file);
    if moves.is_empty() && undecided.is_empty() {
        return;
    }

    let files_left: BTreeSet<String> = [1, 2]
        .into_iter()
        .flat_map(|side| entity_ids(sides[side]).filter_map(move |id| file(side, id)))
        .map(Cow::into_owned)
        .collect();
    let mut reported: BTreeSet<String> = BTreeSet::new();
    for (files, labels) in moves {
        let is_rename = !files_left.contains(&files[0]);
        let (targets, property) = if is_rename {
            reported.insert(files[0].clone());
            (vec![format!("file:{}", files[0])], "path")
        } else {
            (labels, "file")
        };
        let [base, ours, theirs] = files.map(DiffValue::String);
        for target in targets {
            state.push_conflict(target, property, base.clone(), ours.clone(), theirs.clone());
        }
    }
    for ((from, renaming_side), (to, others)) in undecided {
        if files_left.contains(&from) || !reported.insert(from.clone()) {
            continue;
        }
        let others = others.into_iter().collect::<Vec<_>>().join(" or ");
        let (ours, theirs) = if renaming_side == 1 {
            (to, others)
        } else {
            (others, to)
        };
        state.push_conflict(
            format!("file:{from}"),
            "path",
            DiffValue::String(from),
            DiffValue::String(ours),
            DiffValue::String(theirs),
        );
    }
}

fn entity_ids<'a>(idx: &MergeDocIndex<'a>) -> impl Iterator<Item = &'a NodeId> + use<'a> {
    let doc = idx.doc;
    doc.nodes.keys().chain(doc.pages.iter().map(|p| &p.id))
}

/// Maps a base file and the side that renamed it to its new path and the several new files of the other side that may be the same file.
fn undecided_renames<'a>(
    sides: [&'a MergeDocIndex<'a>; 3],
    file: &impl Fn(usize, &'a NodeId) -> Option<Cow<'a, str>>,
) -> BTreeMap<(String, usize), (String, BTreeSet<String>)> {
    let ids = sides.map(|idx| entity_ids(idx).collect::<BTreeSet<_>>());
    let mut found: BTreeMap<(String, usize), (String, BTreeSet<String>)> = BTreeMap::new();
    let mut lost: Vec<(usize, Cow<'_, str>, String, String)> = Vec::new();
    for (side, other) in [(1, 2), (2, 1)] {
        for &id in ids[0].intersection(&ids[side]) {
            if !ids[other].contains(id)
                && let (Some(from), Some(to)) = (file(0, id), file(side, id))
                && from != to
            {
                lost.push((other, local_id(id), from.into_owned(), to.into_owned()));
            }
        }
    }
    if lost.is_empty() {
        return found;
    }
    let base_files: BTreeSet<Cow<'_, str>> = ids[0].iter().filter_map(|&id| file(0, id)).collect();
    let mut added: BTreeMap<(usize, Cow<'_, str>), BTreeSet<String>> = BTreeMap::new();
    for side in [1, 2] {
        for &id in &ids[side] {
            if let Some(path) = file(side, id).filter(|path| !base_files.contains(path)) {
                let holders = added.entry((side, local_id(id))).or_default();
                holders.insert(path.into_owned());
            }
        }
    }
    for (other, local, from, to) in lost {
        if let Some(files) = added.get(&(other, local)) {
            let entry = found.entry((from, 3 - other));
            let (_, others) = entry.or_insert_with(|| (to, BTreeSet::new()));
            others.extend(files.iter().cloned());
        }
    }
    found
}
