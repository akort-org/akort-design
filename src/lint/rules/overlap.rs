use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

use serde::{Deserialize, Serialize};

use crate::ir::{
    AkDesignDocument, LayoutBox, LintIssue, LintSeverity, NodeId, NodeKind, OccurrenceId,
    OverlapReport, ProjectSourceIndex, ResolvedView,
};
use crate::limits::DesignLimits;

use super::{
    LintConfig, RULE_NO_OVERLAPPING_SIBLINGS, RULE_NO_PARENT_OVERFLOW, make_issue, node_location,
};

/// Sibling overlap and parent-overflow findings produced by [`detect_overlaps`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct OverlapAnalysis {
    /// Detected sibling overlaps and unclipped parent overflows.
    pub reports: Vec<OverlapReport>,
    /// Number of pairwise intersection checks executed.
    pub checks_performed: usize,
    /// `true` if analysis stopped early because `max_overlap_checks` or `max_overlap_reports` was reached.
    pub truncated: bool,
}

#[derive(Clone)]
struct SiblingInterval<'a> {
    occ_id: &'a OccurrenceId,
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    in_scope: bool,
}

#[derive(Debug, Clone, Copy)]
struct SweepExpiry {
    max_x: f32,
    idx: usize,
}

impl PartialEq for SweepExpiry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for SweepExpiry {}

impl PartialOrd for SweepExpiry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SweepExpiry {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .max_x
            .total_cmp(&self.max_x)
            .then_with(|| other.idx.cmp(&self.idx))
    }
}

fn child_bounds_for_parent(
    parent_bx: LayoutBox,
    child_bx: LayoutBox,
) -> (f32, f32, f32, f32, f32, f32, f32, f32) {
    // Compare child's layout box against parent's own layout frame (never `render_bounds`,
    // which already unions overflowing children when `clips_content == false`).
    (
        parent_bx.x,
        parent_bx.y,
        parent_bx.x + parent_bx.width,
        parent_bx.y + parent_bx.height,
        child_bx.x,
        child_bx.y,
        child_bx.x + child_bx.width,
        child_bx.y + child_bx.height,
    )
}

fn occ_in_scope(occ_id: &OccurrenceId, keys: &BTreeSet<String>) -> bool {
    keys.contains(occ_id.as_str())
}

/// Detects overlapping siblings and unclipped parent overflows across all occurrences in `resolved` under default limits.
pub fn detect_overlaps(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    config: &LintConfig,
) -> OverlapAnalysis {
    detect_overlaps_scoped(doc, resolved, config, None)
}

/// Same as [`detect_overlaps`], restricting checks to occurrences listed in `scope_keys` when `Some`.
pub fn detect_overlaps_scoped(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    config: &LintConfig,
    scope_keys: Option<&BTreeSet<String>>,
) -> OverlapAnalysis {
    detect_overlaps_scoped_with_limits(doc, resolved, config, scope_keys, &DesignLimits::default())
}

/// Runs sweep-line sibling overlap and parent overflow detection bounded by `config` and `limits` clamped to hard ceilings.
pub fn detect_overlaps_scoped_with_limits(
    _doc: &AkDesignDocument,
    resolved: &ResolvedView,
    config: &LintConfig,
    scope_keys: Option<&BTreeSet<String>>,
    limits: &DesignLimits,
) -> OverlapAnalysis {
    let mut analysis = OverlapAnalysis::default();
    let enabled_sibling = config.is_rule_enabled(RULE_NO_OVERLAPPING_SIBLINGS);
    let enabled_overflow = config.is_rule_enabled(RULE_NO_PARENT_OVERFLOW);
    if !enabled_sibling && !enabled_overflow {
        return analysis;
    }

    let clamped = limits.clamped_to_hard_ceilings();
    let max_checks = config.max_overlap_checks.min(clamped.max_overlap_checks);
    let max_reports = config.max_overlap_reports.min(clamped.max_overlap_reports);
    let eps = config.overlap_epsilon.max(0.0);
    let overflow_tol = config.overflow_tolerance.max(0.0);

    let mut children_by_parent: BTreeMap<&OccurrenceId, Vec<&OccurrenceId>> = BTreeMap::new();
    for (occ_id, inst) in &resolved.instances {
        if let Some(parent_occ) = &inst.parent {
            children_by_parent
                .entry(parent_occ)
                .or_default()
                .push(occ_id);
        }
    }

    for (parent_occ, child_occs) in children_by_parent {
        let Some(parent_inst) = resolved.instances.get(parent_occ) else {
            continue;
        };
        if matches!(
            parent_inst.effective_node.kind,
            NodeKind::Document | NodeKind::Canvas
        ) {
            continue;
        }
        let parent_in_scope = scope_keys.is_none_or(|keys| occ_in_scope(parent_occ, keys));
        if let Some(keys) = scope_keys
            && !parent_in_scope
            && !child_occs
                .iter()
                .any(|child_occ| occ_in_scope(child_occ, keys))
        {
            continue;
        }
        let parent_bx = resolved.layout.get(parent_occ).copied();
        let check_overflow = enabled_overflow && !parent_inst.effective_node.clips_content;
        if !check_overflow && !enabled_sibling {
            continue;
        }

        let mut intervals: Vec<SiblingInterval<'_>> = if enabled_sibling {
            Vec::with_capacity(child_occs.len())
        } else {
            Vec::new()
        };
        for child_occ in child_occs {
            let Some(child_inst) = resolved.instances.get(child_occ) else {
                continue;
            };
            let child = &child_inst.effective_node;
            // A slice lies over the layers that it marks.
            if !child.visible || child.is_artboard || child.kind == NodeKind::Slice {
                continue;
            }
            let Some(bx) = resolved.layout.get(child_occ).copied() else {
                continue;
            };
            if !bx.x.is_finite()
                || !bx.y.is_finite()
                || !bx.width.is_finite()
                || !bx.height.is_finite()
                || bx.width <= 0.0
                || bx.height <= 0.0
            {
                continue;
            }
            let child_in_scope =
                parent_in_scope || scope_keys.is_none_or(|keys| occ_in_scope(child_occ, keys));

            if check_overflow
                && child_in_scope
                && let Some(pbx) = parent_bx
                && pbx.width > 0.0
                && pbx.height > 0.0
            {
                if analysis.checks_performed >= max_checks {
                    analysis.truncated = true;
                    return analysis;
                }
                analysis.checks_performed += 1;

                let (p_min_x, p_min_y, p_max_x, p_max_y, c_min_x, c_min_y, c_max_x, c_max_y) =
                    child_bounds_for_parent(pbx, bx);
                let overflows = c_min_x < p_min_x - overflow_tol
                    || c_min_y < p_min_y - overflow_tol
                    || c_max_x > p_max_x + overflow_tol
                    || c_max_y > p_max_y + overflow_tol;
                if overflows {
                    if analysis.reports.len() >= max_reports {
                        analysis.truncated = true;
                        return analysis;
                    }
                    let ix = (c_max_x.min(p_max_x) - c_min_x.max(p_min_x)).max(0.0);
                    let iy = (c_max_y.min(p_max_y) - c_min_y.max(p_min_y)).max(0.0);
                    let child_area = (c_max_x - c_min_x).max(0.0) * (c_max_y - c_min_y).max(0.0);
                    let overflow_area = (child_area - ix * iy).max(0.0);
                    let mut report = OverlapReport {
                        a: parent_occ.clone(),
                        b: child_occ.clone(),
                        intersection_area: overflow_area,
                        kind: "parent-overflow".to_owned(),
                    };
                    report.normalize();
                    analysis.reports.push(report);
                }
            }

            if enabled_sibling {
                intervals.push(SiblingInterval {
                    occ_id: child_occ,
                    min_x: bx.x,
                    min_y: bx.y,
                    max_x: bx.x + bx.width,
                    max_y: bx.y + bx.height,
                    in_scope: child_in_scope,
                });
            }
        }

        if !enabled_sibling {
            continue;
        }

        // Sweep sorted siblings with a min-heap expiry queue so only in-scope pairs are visited.
        intervals.sort_by(|a, b| {
            a.min_x
                .total_cmp(&b.min_x)
                .then_with(|| a.occ_id.cmp(b.occ_id))
        });

        let mut active_scoped: BTreeSet<usize> = BTreeSet::new();
        let mut active_other: BTreeSet<usize> = BTreeSet::new();
        let mut expirations: BinaryHeap<SweepExpiry> = BinaryHeap::new();

        let check_pair =
            |analysis: &mut OverlapAnalysis, prev_idx: usize, cur_idx: usize| -> bool {
                if analysis.checks_performed >= max_checks {
                    analysis.truncated = true;
                    return false;
                }
                analysis.checks_performed += 1;

                let prev = &intervals[prev_idx];
                let cur = &intervals[cur_idx];
                let ix = prev.max_x.min(cur.max_x) - prev.min_x.max(cur.min_x);
                let iy = prev.max_y.min(cur.max_y) - prev.min_y.max(cur.min_y);
                if ix > eps && iy > eps {
                    if analysis.reports.len() >= max_reports {
                        analysis.truncated = true;
                        return false;
                    }
                    let (a, b) = if prev.occ_id <= cur.occ_id {
                        (prev.occ_id.clone(), cur.occ_id.clone())
                    } else {
                        (cur.occ_id.clone(), prev.occ_id.clone())
                    };
                    let mut report = OverlapReport {
                        a,
                        b,
                        intersection_area: ix * iy,
                        kind: "sibling-overlap".to_owned(),
                    };
                    report.normalize();
                    analysis.reports.push(report);
                }
                true
            };

        for (cur_idx, cur) in intervals.iter().enumerate() {
            while let Some(top) = expirations.peek().copied() {
                if top.max_x > cur.min_x + eps {
                    break;
                }
                expirations.pop();
                if intervals[top.idx].in_scope {
                    active_scoped.remove(&top.idx);
                } else {
                    active_other.remove(&top.idx);
                }
            }

            if cur.in_scope {
                let mut scoped_it = active_scoped.iter().copied().peekable();
                let mut other_it = active_other.iter().copied().peekable();
                loop {
                    let prev_idx = match (scoped_it.peek().copied(), other_it.peek().copied()) {
                        (Some(s), Some(o)) if s < o => scoped_it.next(),
                        (Some(_), Some(_)) => other_it.next(),
                        (Some(_), None) => scoped_it.next(),
                        (None, Some(_)) => other_it.next(),
                        (None, None) => None,
                    };
                    let Some(prev_idx) = prev_idx else {
                        break;
                    };
                    if !check_pair(&mut analysis, prev_idx, cur_idx) {
                        return analysis;
                    }
                }
            } else {
                for &prev_idx in &active_scoped {
                    if !check_pair(&mut analysis, prev_idx, cur_idx) {
                        return analysis;
                    }
                }
            }

            if cur.in_scope {
                active_scoped.insert(cur_idx);
            } else {
                active_other.insert(cur_idx);
            }
            expirations.push(SweepExpiry {
                max_x: cur.max_x,
                idx: cur_idx,
            });
        }
    }

    analysis
}

/// The authored parent, then the two authored nodes in order.
type AuthoredPair<'a> = [Option<&'a NodeId>; 3];

/// The sibling overlaps of every authored pair.
fn sibling_pairs<'a>(
    resolved: &'a ResolvedView,
    overlaps: &'a OverlapAnalysis,
) -> BTreeMap<AuthoredPair<'a>, Vec<&'a OverlapReport>> {
    let mut pairs: BTreeMap<AuthoredPair<'a>, Vec<&'a OverlapReport>> = BTreeMap::new();
    let reports = overlaps.reports.iter();
    for report in reports.filter(|report| report.kind == "sibling-overlap") {
        let a = resolved.instances.get(&report.a);
        let source = |occ| resolved.instances.get(occ).map(|inst| &inst.source_node_id);
        let mut nodes = [source(&report.a), source(&report.b)];
        nodes.sort_unstable();
        let parent = a
            .and_then(|inst| inst.parent.as_ref())
            .and_then(|occ| resolved.instances.get(occ))
            .map(|parent| match &parent.effective_node.component_id {
                // The children of an instance are written in its component.
                Some(component) if parent.effective_node.kind == NodeKind::Instance => component,
                _ => &parent.source_node_id,
            });
        pairs
            .entry([parent, nodes[0], nodes[1]])
            .or_default()
            .push(report);
    }
    pairs
}

fn pair_message(reports: &[&OverlapReport]) -> String {
    let areas = reports.iter().map(|report| report.intersection_area);
    let largest = areas.clone().fold(0.0_f32, f32::max);
    let smallest = areas.fold(f32::INFINITY, f32::min);
    let up_to = if largest - smallest > 0.05 {
        "up to "
    } else {
        ""
    };
    format!(
        "Siblings `{}` and `{}` overlap by {up_to}{largest:.1}px²",
        reports[0].a, reports[0].b
    )
}

/// One issue per overlap; those of one authored pair are equal, so that the report merges and counts them.
pub(super) fn sibling_overlap_issues(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    config: &LintConfig,
    overlaps: &OverlapAnalysis,
) -> Vec<LintIssue> {
    let mut issues = Vec::with_capacity(overlaps.reports.len());
    for reports in sibling_pairs(resolved, overlaps).values() {
        let node = resolved.instances.get(&reports[0].a);
        let issue = make_issue(
            RULE_NO_OVERLAPPING_SIBLINGS,
            config.effective_severity(LintSeverity::Warning),
            node.map(|inst| &inst.source_node_id),
            doc,
            source_index,
            pair_message(reports),
            Some("Adjust positions or enable auto-layout spacing to separate siblings".to_owned()),
        );
        issues.extend(std::iter::repeat_n(issue, reports.len()));
    }
    issues
}

/// The overlapping pairs under one authored parent, for reports that summarize them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlapGroup {
    /// Name of the authored parent.
    pub parent: String,
    /// File of the authored parent.
    pub file: Option<String>,
    /// Line of the authored parent.
    pub line: Option<u32>,
    /// Number of authored children that overlap a sibling.
    pub children: usize,
    /// Positions of the issues of the pairs in [`crate::lint::LintReport::issues`].
    pub issues: Vec<usize>,
}

/// Groups the overlap issues by authored parent; `index` finds the issue of a pair by its message without a count.
pub(crate) fn overlap_groups(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    overlaps: &OverlapAnalysis,
    index: &BTreeMap<&str, usize>,
) -> Vec<OverlapGroup> {
    let mut parents: BTreeMap<&NodeId, (BTreeSet<Option<&NodeId>>, Vec<usize>)> = BTreeMap::new();
    for ([parent, a, b], reports) in sibling_pairs(resolved, overlaps) {
        if let Some(parent) = parent
            && let Some(&issue) = index.get(pair_message(&reports).as_str())
        {
            let (children, issues) = parents.entry(parent).or_default();
            children.extend([a, b]);
            issues.push(issue);
        }
    }
    let group = |(id, (children, mut issues)): (&NodeId, (BTreeSet<_>, Vec<usize>))| {
        issues.sort_unstable();
        let (file, line) = node_location(doc, id, source_index);
        let name = doc.nodes.get(id).map(|node| node.name.clone());
        OverlapGroup {
            parent: name.unwrap_or_else(|| id.as_str().to_owned()),
            file,
            line,
            children: children.len(),
            issues,
        }
    };
    parents.into_iter().map(group).collect()
}
