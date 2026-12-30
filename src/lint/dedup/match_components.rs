use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    AkDesignDocument, LintIssue, LintSeverity, NodeId, NodeKind, NodeRecord, OccurrenceId,
    ProjectSourceIndex, ResolvedView,
};
use crate::lint::LintScope;
use crate::lint::rules::{
    LintConfig, RULE_NO_DUPLICATE_SUBTREE, RULE_PREFER_EXISTING_COMPONENT, make_issue,
    node_location,
};
use crate::source_path::{LEGACY_SOURCE_EXT, SOURCE_EXT, strip_source_ext};

use super::SubtreeArena;
use super::eligibility::{OverrideEligibility, check_arena_eligibility};

pub fn is_valid_kebab_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_lowercase() {
        return false;
    }
    let mut prev_hyphen = false;
    for &b in &bytes[1..] {
        if b == b'-' {
            if prev_hyphen {
                return false;
            }
            prev_hyphen = true;
        } else if b.is_ascii_lowercase() || b.is_ascii_digit() {
            prev_hyphen = false;
        } else {
            return false;
        }
    }
    !prev_hyphen
}

pub fn to_kebab_case(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut prev_hyphen = false;

    for (i, &ch) in chars.iter().enumerate() {
        if ch.is_ascii_alphanumeric() {
            let is_upper = ch.is_ascii_uppercase();
            let prev_is_lower_or_digit =
                i > 0 && (chars[i - 1].is_ascii_lowercase() || chars[i - 1].is_ascii_digit());
            let next_is_lower = chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
            let prev_is_upper = i > 0 && chars[i - 1].is_ascii_uppercase();

            if is_upper
                && !out.is_empty()
                && !prev_hyphen
                && (prev_is_lower_or_digit || (prev_is_upper && next_is_lower))
            {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
            prev_hyphen = false;
        } else if !out.is_empty() && !prev_hyphen {
            out.push('-');
            prev_hyphen = true;
        }
    }

    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "extracted-component".to_owned()
    } else if !out.as_bytes()[0].is_ascii_lowercase() {
        format!("component-{out}")
    } else {
        out
    }
}

fn component_qualified_name(
    comp_id: &NodeId,
    comp_node: &NodeRecord,
    source_index: Option<&ProjectSourceIndex>,
) -> String {
    let comp_name = if comp_node.name.trim().is_empty() {
        comp_id.as_str()
    } else {
        comp_node.name.trim()
    };
    let raw_module = source_index
        .and_then(|idx| {
            idx.component_files
                .get(comp_name)
                .or_else(|| idx.component_files.get(comp_id.as_str()))
                .map(String::as_str)
                .or_else(|| idx.node_to_file.get(comp_id).map(|s| s.file.as_str()))
        })
        .unwrap_or("components");
    let without_prefix = raw_module.strip_prefix("./").unwrap_or(raw_module);
    let cleaned = strip_source_ext(without_prefix).unwrap_or(without_prefix);
    let module = if cleaned.is_empty() {
        "components"
    } else {
        cleaned
    };
    format!("{module}::{comp_name}")
}

fn candidate_file_key<'a>(
    source_id: &NodeId,
    doc: &'a AkDesignDocument,
    source_index: Option<&'a ProjectSourceIndex>,
) -> &'a str {
    if let Some(span) = source_index.and_then(|idx| idx.node_to_file.get(source_id)) {
        return span.file.as_str();
    }
    if let Some(span) = doc
        .provenance
        .as_ref()
        .and_then(|prov| prov.node_sources.get(source_id))
    {
        return span.file.as_str();
    }
    "<single-file>"
}

struct CandidateRoot<'a> {
    arena_idx: usize,
    node_idx: usize,
    occ_id: &'a OccurrenceId,
    source_id: &'a NodeId,
    node_count: usize,
    merkle_hash: String,
    skeleton_hash: String,
    file_key: &'a str,
}

fn pick_extract_target_path(kebab: &str, source_index: Option<&ProjectSourceIndex>) -> String {
    let mut existing: BTreeSet<&str> = BTreeSet::new();
    if let Some(idx) = source_index {
        for f in &idx.all_files {
            existing.insert(f.strip_prefix("./").unwrap_or(f.as_str()));
        }
        for f in idx.component_files.values() {
            existing.insert(f.strip_prefix("./").unwrap_or(f.as_str()));
        }
    }
    let is_free = |stem: &str| {
        let taken = |ext| existing.contains(format!("{stem}{ext}").as_str());
        !taken(SOURCE_EXT) && !taken(LEGACY_SOURCE_EXT)
    };
    let base = format!("components/{kebab}");
    if is_free(&base) {
        return format!("{base}{SOURCE_EXT}");
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{base}-{suffix}");
        if is_free(&candidate) {
            return format!("{candidate}{SOURCE_EXT}");
        }
        suffix += 1;
    }
}

/// The findings, and every occurrence inside a subtree that they already name.
pub(super) fn run_lint_duplicates(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    config: &LintConfig,
    max_nodes: usize,
    scope: Option<&LintScope>,
) -> (Vec<LintIssue>, BTreeSet<OccurrenceId>) {
    let in_scope = |copy: &CandidateRoot<'_>| {
        scope.is_none_or(|scope| scope.covers(copy.occ_id, copy.source_id.as_str()))
    };
    let run_prefer = config.is_rule_enabled(RULE_PREFER_EXISTING_COMPONENT);
    let run_dup = config.is_rule_enabled(RULE_NO_DUPLICATE_SUBTREE);
    if !run_prefer && !run_dup {
        return (Vec::new(), BTreeSet::new());
    }

    let min_nodes = config.min_duplicate_nodes.max(1);
    let mut issues = Vec::new();

    let mut components: Vec<(&NodeId, SubtreeArena<'_>)> = Vec::new();
    for (node_id, node) in &doc.nodes {
        if node.kind == NodeKind::Component
            && let Some(arena) = SubtreeArena::from_doc_root_with_budget(doc, node_id, max_nodes)
            && arena.nodes[0].complete
            && arena.nodes[0].subtree_size >= min_nodes
        {
            components.push((node_id, arena));
        }
    }
    components.sort_by(|a, b| {
        b.1.nodes[0]
            .subtree_size
            .cmp(&a.1.nodes[0].subtree_size)
            .then_with(|| a.0.cmp(b.0))
    });

    let mut comp_by_merkle: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut comp_by_skeleton: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, (_, arena)) in components.iter().enumerate() {
        comp_by_merkle
            .entry(arena.nodes[0].merkle_hash.clone())
            .or_default()
            .push(idx);
        comp_by_skeleton
            .entry(arena.nodes[0].skeleton_hash.clone())
            .or_default()
            .push(idx);
    }

    // Build one bottom-up SubtreeArena per top-level resolved root to avoid per-candidate re-hashing.
    let mut top_roots: Vec<&OccurrenceId> = resolved
        .instances
        .iter()
        .filter_map(|(occ_id, inst)| {
            let is_top_level = match &inst.parent {
                None => true,
                Some(parent_occ) => !resolved.instances.contains_key(parent_occ),
            };
            is_top_level.then_some(occ_id)
        })
        .collect();
    top_roots.sort();

    let mut resolved_arenas: Vec<SubtreeArena<'_>> = Vec::with_capacity(top_roots.len());
    for root in top_roots {
        if let Some(arena) =
            SubtreeArena::from_resolved_root_with_budget(doc, resolved, root, max_nodes)
        {
            resolved_arenas.push(arena);
        }
    }

    let mut candidates: Vec<CandidateRoot<'_>> = Vec::new();
    for (arena_idx, arena) in resolved_arenas.iter().enumerate() {
        if arena.nodes.is_empty() {
            continue;
        }
        let mut stack = vec![(0usize, false)];
        while let Some((node_idx, inside_excluded)) = stack.pop() {
            let entry = &arena.nodes[node_idx];
            let kind = entry.node.kind;
            // Never treat Instance or Component definition internals as hand-rolled candidates.
            let exclude_here = inside_excluded
                || matches!(
                    kind,
                    NodeKind::Instance | NodeKind::Component | NodeKind::ComponentSet
                );
            // Artboard roots and incomplete/truncated subtrees are never suggested as candidates.
            if !exclude_here
                && entry.complete
                && !matches!(kind, NodeKind::Document | NodeKind::Canvas)
                && !entry.node.is_artboard
                && entry.subtree_size >= min_nodes
                && let (Some(occ_id), Some(source_id)) = (entry.occ_id, entry.source_id)
            {
                candidates.push(CandidateRoot {
                    arena_idx,
                    node_idx,
                    occ_id,
                    source_id,
                    node_count: entry.subtree_size,
                    merkle_hash: entry.merkle_hash.clone(),
                    skeleton_hash: entry.skeleton_hash.clone(),
                    file_key: candidate_file_key(source_id, doc, source_index),
                });
            }
            for &child_idx in entry.children.iter().rev() {
                stack.push((child_idx, exclude_here));
            }
        }
    }
    candidates.sort_by(|a, b| {
        b.node_count
            .cmp(&a.node_count)
            .then_with(|| a.occ_id.cmp(b.occ_id))
    });

    let mut covered: BTreeSet<OccurrenceId> = BTreeSet::new();

    if run_prefer && !components.is_empty() {
        for cand in &candidates {
            if covered.contains(cand.occ_id) {
                continue;
            }
            let cand_arena = &resolved_arenas[cand.arena_idx];
            let cand_root_node = cand_arena.nodes[cand.node_idx].node;
            let mut matched_eligible = false;
            if let Some(comp_indices) = comp_by_merkle.get(&cand.merkle_hash) {
                let mut first_ineligible: Option<(String, String)> = None;
                for &comp_idx in comp_indices {
                    let (comp_id, comp_arena) = &components[comp_idx];
                    let qualified =
                        component_qualified_name(comp_id, comp_arena.nodes[0].node, source_index);
                    match check_arena_eligibility(comp_arena, 0, cand_arena, cand.node_idx) {
                        OverrideEligibility::Eligible { overrides } => {
                            let ov_note = if overrides.is_empty() {
                                String::new()
                            } else {
                                format!(" with {} override(s)", overrides.len())
                            };
                            issues.extend(in_scope(cand).then(|| make_issue(
                                RULE_PREFER_EXISTING_COMPONENT,
                                LintSeverity::Error,
                                Some(cand.source_id),
                                doc,
                                source_index,
                                format!(
                                    "Subtree `{}` ({} nodes) duplicates existing component `{qualified}`",
                                    cand_root_node.name, cand.node_count
                                ),
                                Some(format!(
                                    "Replace with `instance` of `{qualified}`{ov_note}"
                                )),
                            )));
                            cand_arena.collect_descendants(cand.node_idx, &mut covered);
                            matched_eligible = true;
                            break;
                        }
                        OverrideEligibility::Ineligible { reason } => {
                            if first_ineligible.is_none() {
                                first_ineligible = Some((qualified, reason));
                            }
                        }
                    }
                }
                if !matched_eligible && let Some((qualified, reason)) = first_ineligible {
                    issues.extend(in_scope(cand).then(|| make_issue(
                        RULE_PREFER_EXISTING_COMPONENT,
                        LintSeverity::Info,
                        Some(cand.source_id),
                        doc,
                        source_index,
                        format!(
                            "Subtree `{}` has similar structure to `{qualified}` but cannot be replaced with an instance ({reason})",
                            cand_root_node.name
                        ),
                        Some("Refactor shared parts manually or extend the component contract".to_owned()),
                    )));
                }
            }

            if !matched_eligible
                && !covered.contains(cand.occ_id)
                && !comp_by_merkle.contains_key(&cand.merkle_hash)
                && let Some(comp_indices) = comp_by_skeleton.get(&cand.skeleton_hash)
                && let Some(&comp_idx) = comp_indices.first()
            {
                let (comp_id, comp_arena) = &components[comp_idx];
                let qualified =
                    component_qualified_name(comp_id, comp_arena.nodes[0].node, source_index);
                if let OverrideEligibility::Ineligible { reason } =
                    check_arena_eligibility(comp_arena, 0, cand_arena, cand.node_idx)
                {
                    issues.extend(in_scope(cand).then(|| make_issue(
                        RULE_PREFER_EXISTING_COMPONENT,
                        LintSeverity::Info,
                        Some(cand.source_id),
                        doc,
                        source_index,
                        format!(
                            "Subtree `{}` matches the skeleton of `{qualified}` but has non-overridable differences ({reason})",
                            cand_root_node.name
                        ),
                        Some("Review whether shared styling can be aligned manually".to_owned()),
                    )));
                }
            }
        }
    }

    if run_dup {
        let mut by_merkle: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (idx, cand) in candidates.iter().enumerate() {
            if !covered.contains(cand.occ_id) {
                by_merkle
                    .entry(cand.merkle_hash.as_str())
                    .or_default()
                    .push(idx);
            }
        }

        let mut groups: Vec<(&str, Vec<usize>)> = by_merkle.into_iter().collect();
        groups.sort_by(|a, b| {
            let size_a = candidates[a.1[0]].node_count;
            let size_b = candidates[b.1[0]].node_count;
            size_b.cmp(&size_a).then_with(|| a.0.cmp(b.0))
        });

        for (_, member_indices) in groups {
            let active: Vec<usize> = member_indices
                .into_iter()
                .filter(|&i| !covered.contains(candidates[i].occ_id))
                .collect();
            if active.len() < 2 {
                continue;
            }
            let distinct_files: BTreeSet<&str> =
                active.iter().map(|&i| candidates[i].file_key).collect();
            let is_cross_file = distinct_files.len() >= 2;
            let is_intra_clone = active.len() >= 3;
            if !is_cross_file && !is_intra_clone {
                continue;
            }

            let tmpl = &candidates[active[0]];
            let tmpl_arena = &resolved_arenas[tmpl.arena_idx];
            let tmpl_node = tmpl_arena.nodes[tmpl.node_idx].node;
            let mut ineligibility: Option<String> = None;
            for &member_idx in &active[1..] {
                let member = &candidates[member_idx];
                let member_arena = &resolved_arenas[member.arena_idx];
                if let OverrideEligibility::Ineligible { reason } = check_arena_eligibility(
                    tmpl_arena,
                    tmpl.node_idx,
                    member_arena,
                    member.node_idx,
                ) {
                    ineligibility = Some(reason);
                    break;
                }
            }

            let scope_label = if is_cross_file {
                format!("across {} files", distinct_files.len())
            } else {
                "in the same file".to_owned()
            };
            let raw_name = if tmpl_node.name.trim().is_empty() {
                tmpl.source_id.as_str()
            } else {
                tmpl_node.name.trim()
            };
            let kebab = to_kebab_case(raw_name);
            debug_assert!(is_valid_kebab_name(&kebab));

            let (severity, fix_hint) = match ineligibility {
                None => {
                    let target_path = pick_extract_target_path(&kebab, source_index);
                    (
                        LintSeverity::Error,
                        format!(
                            "akort-design extract {} --to {target_path}",
                            tmpl.source_id.as_str()
                        ),
                    )
                }
                Some(reason) => (
                    LintSeverity::Info,
                    format!(
                        "Refactor duplicated subtrees manually (not override-eligible: {reason})"
                    ),
                ),
            };

            let locations: Vec<String> = active
                .iter()
                .map(|&member_idx| {
                    let member = &candidates[member_idx];
                    match node_location(doc, member.source_id, source_index) {
                        (Some(file), Some(line)) => format!("{file}:{line}"),
                        (Some(file), None) => file,
                        (None, _) => member.source_id.as_str().to_owned(),
                    }
                })
                .collect();

            let any_in_scope = active.iter().any(|&member| in_scope(&candidates[member]));
            issues.extend(any_in_scope.then(|| {
                make_issue(
                    RULE_NO_DUPLICATE_SUBTREE,
                    severity,
                    Some(tmpl.source_id),
                    doc,
                    source_index,
                    format!(
                        "Duplicate {}-node subtree `{}` appears {} times {scope_label} at [{}]",
                        tmpl.node_count,
                        tmpl_node.name,
                        active.len(),
                        locations.join(", ")
                    ),
                    Some(fix_hint),
                )
            }));

            for &member_idx in &active {
                let member = &candidates[member_idx];
                resolved_arenas[member.arena_idx]
                    .collect_descendants(member.node_idx, &mut covered);
            }
        }
    }

    (issues, covered)
}
