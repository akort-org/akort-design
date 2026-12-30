//! Repeats too small for `no-duplicate-subtree`: identical siblings, and one inline paint on many nodes.

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};

use super::merkle::{feed_bool, feed_paint_structure, feed_str, feed_u64};
use crate::ir::{
    AkDesignDocument, LintIssue, LintSeverity, NodeId, NodeKind, NodeRecord, OccurrenceId, Paint,
    ProjectSourceIndex, ResolvedView, normalize_f32,
};
use crate::lang::formatter::node_kind_slug;
use crate::lint::rules::{
    DEFAULT_MIN_REPEATED_PAINTS, DEFAULT_MIN_REPEATED_SIBLINGS, LintConfig, RULE_REPEATED_PAINT,
    RULE_REPEATED_SIBLINGS, make_issue, node_location,
};
use crate::scene::tree::{is_fill_style_key, is_stroke_style_key};

/// Both rules read what the author wrote, so an expanded instance never counts.
pub(super) struct Repeats<'a> {
    pub(super) doc: &'a AkDesignDocument,
    pub(super) source_index: Option<&'a ProjectSourceIndex>,
    pub(super) config: &'a LintConfig,
    /// Nodes that the linted scope shows; `None` is the whole document.
    pub(super) shown: Option<&'a BTreeSet<String>>,
}

impl<'a> Repeats<'a> {
    pub(super) fn siblings(
        &self,
        resolved: &ResolvedView,
        covered: &BTreeSet<OccurrenceId>,
    ) -> Vec<LintIssue> {
        if !self.config.is_rule_enabled(RULE_REPEATED_SIBLINGS) {
            return Vec::new();
        }
        let own = self.config.min_repeated_siblings;
        let least = own.unwrap_or(DEFAULT_MIN_REPEATED_SIBLINGS).max(2);
        let covered: BTreeSet<&NodeId> = covered
            .iter()
            .filter_map(|occ| resolved.instances.get(occ))
            .map(|inst| &inst.source_node_id)
            .collect();

        let mut hashes = SubtreeHashes::new(self.doc);
        let mut issues = Vec::new();
        for (label, children) in self.parents() {
            for group in identical_siblings(&mut hashes, children, least) {
                if !self.shows(&group) || group.iter().all(|node| covered.contains(&node.id)) {
                    continue;
                }
                let first = group[0];
                let count = group.len();
                let kind = node_kind_slug(first.kind);
                issues.push(self.issue(
                    RULE_REPEATED_SIBLINGS,
                    first,
                    format!("{count} identical `{kind}` siblings under `{label}`: extract a component"),
                    format!(
                        "Make one `{kind}` a `component` and place it {count} times with `instance`; for tiles that keep their size when `{label}` is resized, use one `fill pattern \"node-id\"` instead"
                    ),
                ));
            }
        }
        issues
    }

    /// Every list of siblings with what to call its parent. A page is no node, but it has children too.
    fn parents(&self) -> impl Iterator<Item = (&'a str, &'a [NodeId])> {
        let pages = self.doc.pages.iter();
        let nodes = self.doc.nodes.values().filter(|node| {
            !matches!(
                node.kind,
                NodeKind::Document | NodeKind::Canvas | NodeKind::BooleanOperation
            )
        });
        pages
            .map(|page| (&page.id, page.name.as_str(), page.root_children.as_slice()))
            .chain(nodes.map(|node| (&node.id, node.name.as_str(), node.children.as_slice())))
            .map(|(id, name, children)| {
                let name = name.trim();
                let label = if name.is_empty() { id.as_str() } else { name };
                (label, children)
            })
    }

    pub(super) fn paints(&self) -> Vec<LintIssue> {
        if !self.config.is_rule_enabled(RULE_REPEATED_PAINT) {
            return Vec::new();
        }
        let own = self.config.min_repeated_paints;
        let least = own.unwrap_or(DEFAULT_MIN_REPEATED_PAINTS).max(2);
        let mut issues = Vec::new();
        for slot in [PaintSlot::Fill, PaintSlot::Stroke] {
            let mut groups: BTreeMap<String, Vec<&NodeRecord>> = BTreeMap::new();
            for node in self.doc.nodes.values() {
                if let Some(key) = self.own_paint_key(node, slot) {
                    groups.entry(key).or_default().push(node);
                }
            }
            let groups = groups.into_values();
            for group in groups.filter(|group| group.len() >= least && self.shows(group)) {
                issues.extend(self.paint_issue(slot, &group));
            }
        }
        issues
    }

    /// The key of a paint list worth a style that `node` states itself.
    fn own_paint_key(&self, node: &NodeRecord, slot: PaintSlot) -> Option<String> {
        let paints = slot.paints(node);
        let is_worth_a_style = paints.len() >= 2 || has_gradient(&paints);
        if !is_worth_a_style || slot.has_style(node) {
            return None;
        }
        let key = paint_key(&paints);
        if node.kind == NodeKind::Instance {
            // An import may store the paints of the component on its instance.
            let component = self.doc.nodes.get(node.component_id.as_ref()?)?;
            if paint_key(&slot.paints(component)) == key {
                return None;
            }
        }
        Some(key)
    }

    fn paint_issue(&self, slot: PaintSlot, group: &[&NodeRecord]) -> Option<LintIssue> {
        let first = group.iter().copied().min_by_key(|node| {
            let (file, line) = node_location(self.doc, &node.id, self.source_index);
            (file.is_none(), file, line.is_none(), line, &node.id)
        })?;
        let paints = slot.paints(first);
        let slot = slot.word();
        let (what, example) = if has_gradient(&paints) {
            (format!("gradient {slot}"), "fill linear(...)")
        } else {
            (
                format!("{}-paint {slot}", paints.len()),
                "fill ... fill ...",
            )
        };
        Some(self.issue(
            RULE_REPEATED_PAINT,
            first,
            format!(
                "same inline {what} repeated on {} nodes: extract a shared @style",
                group.len()
            ),
            format!(
                "Write the paint once as `styles {{ paint \"name\" {{ {example} }} }}`, then use `{slot}=@name` on each node"
            ),
        ))
    }

    fn shows(&self, group: &[&NodeRecord]) -> bool {
        self.shown
            .is_none_or(|shown| group.iter().any(|node| shown.contains(node.id.as_str())))
    }

    fn issue(&self, rule: &str, at: &NodeRecord, message: String, hint: String) -> LintIssue {
        make_issue(
            rule,
            self.config.effective_severity(LintSeverity::Warning),
            Some(&at.id),
            self.doc,
            self.source_index,
            message,
            Some(hint),
        )
    }
}

fn can_repeat(node: &NodeRecord) -> bool {
    node.visible
        && !node.is_artboard
        && !matches!(
            node.kind,
            NodeKind::Instance
                | NodeKind::Component
                | NodeKind::ComponentSet
                | NodeKind::Text
                | NodeKind::TextPath
                | NodeKind::Section
                | NodeKind::Canvas
                | NodeKind::Document
        )
}

/// Groups of at least `least` siblings that differ only in who and where they are, each in child order.
fn identical_siblings<'a>(
    hashes: &mut SubtreeHashes<'a>,
    children: &'a [NodeId],
    least: usize,
) -> Vec<Vec<&'a NodeRecord>> {
    if children.len() < least {
        return Vec::new();
    }
    // Hashing is the costly part, so only siblings alike at first sight get there.
    let mut alike: BTreeMap<_, Vec<&NodeRecord>> = BTreeMap::new();
    let nodes = children.iter().filter_map(|id| hashes.doc.nodes.get(id));
    for node in nodes.filter(|node| can_repeat(node)) {
        let key = (
            node.kind as u32,
            normalize_f32(node.width).to_bits(),
            normalize_f32(node.height).to_bits(),
            node.children.len(),
            node.fills.len(),
            node.strokes.len(),
        );
        alike.entry(key).or_default().push(node);
    }
    let mut groups: BTreeMap<String, Vec<&NodeRecord>> = BTreeMap::new();
    for node in alike
        .into_values()
        .filter(|own| own.len() >= least)
        .flatten()
    {
        if let Some(hash) = hashes.of_sibling(node) {
            groups.entry(hash).or_default().push(node);
        }
    }
    groups.retain(|_, group| group.len() >= least);
    groups.into_values().collect()
}

/// Exact hashes of authored subtrees; `hash_node_merkle` leaves out what an override can change.
struct SubtreeHashes<'a> {
    doc: &'a AkDesignDocument,
    /// By node below a sibling, so that nested repeats hash each node once; `None` is an incomplete subtree.
    below: BTreeMap<&'a NodeId, Option<String>>,
}

impl<'a> SubtreeHashes<'a> {
    fn new(doc: &'a AkDesignDocument) -> Self {
        Self {
            doc,
            below: BTreeMap::new(),
        }
    }

    fn of_sibling(&mut self, node: &'a NodeRecord) -> Option<String> {
        let mut own = node.clone();
        for placement in std::iter::once(&mut own.transform).chain(&mut own.matrix) {
            placement.m02 = 0.0;
            placement.m12 = 0.0;
        }
        if let Some(cell) = &mut own.grid_placement {
            cell.row = None;
            cell.col = None;
        }
        self.hash(node, own)
    }

    fn of_descendant(&mut self, id: &'a NodeId) -> Option<String> {
        if let Some(known) = self.below.get(id) {
            return known.clone();
        }
        // A cycle finds this and counts as incomplete.
        self.below.insert(id, None);
        let node = self.doc.nodes.get(id)?;
        let hash = self.hash(node, node.clone());
        self.below.insert(id, hash.clone());
        hash
    }

    /// Hashes the whole record, so that a field added later counts too.
    fn hash(&mut self, node: &'a NodeRecord, mut own: NodeRecord) -> Option<String> {
        own.id = NodeId::default();
        own.name = String::new();
        own.source_id = None;
        own.wire_guid = None;
        own.parent = None;
        own.order_key = String::new();
        own.children = Vec::new();
        forget_blob_numbers(&mut own);
        own.normalize();

        let mut h = Sha256::new();
        feed_str(&mut h, &format!("{own:?}"));
        feed_u64(&mut h, node.children.len() as u64);
        for child in &node.children {
            feed_str(&mut h, &self.of_descendant(child)?);
        }
        Some(hex::encode(h.finalize()))
    }
}

/// Two equal outlines of a `.fig` may be stored under two numbers; the paths say what they are.
fn forget_blob_numbers(node: &mut NodeRecord) {
    let Some(vector) = &mut node.vector else {
        return;
    };
    if !vector.path_commands.is_empty() {
        vector.network_blob_index = None;
    }
    if vector.fill_geometry_blobs.len() == vector.path_commands.len() {
        vector.fill_geometry_blobs.clear();
    }
    if vector.stroke_geometry_blobs.len() == vector.baked_stroke_paths.len() {
        vector.stroke_geometry_blobs.clear();
    }
}

#[derive(Debug, Clone, Copy)]
enum PaintSlot {
    Fill,
    Stroke,
}

impl PaintSlot {
    fn word(self) -> &'static str {
        match self {
            Self::Fill => "fill",
            Self::Stroke => "stroke",
        }
    }

    fn paints(self, node: &NodeRecord) -> Vec<&Paint> {
        match self {
            Self::Fill => node.fills.iter().collect(),
            Self::Stroke => node.strokes.iter().map(|stroke| &stroke.paint).collect(),
        }
    }

    fn has_style(self, node: &NodeRecord) -> bool {
        let is_own_key = match self {
            Self::Fill => is_fill_style_key,
            Self::Stroke => is_stroke_style_key,
        };
        node.style_refs.keys().any(|key| is_own_key(key))
    }
}

fn has_gradient(paints: &[&Paint]) -> bool {
    paints
        .iter()
        .any(|paint| paint.kind.interpolation().is_some())
}

fn paint_key(paints: &[&Paint]) -> String {
    let mut h = Sha256::new();
    for paint in paints {
        feed_bool(&mut h, true);
        feed_paint_structure(&mut h, paint, false);
    }
    hex::encode(h.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{ExportPreset, GridPlacement, StrokeLook, Transform2D, VectorData};

    fn hash_of(change: impl FnOnce(&mut NodeRecord)) -> String {
        let mut node = NodeRecord {
            kind: NodeKind::Vector,
            width: 8.0,
            height: 8.0,
            ..NodeRecord::default()
        };
        change(&mut node);
        let doc = AkDesignDocument::default();
        SubtreeHashes::new(&doc)
            .of_sibling(&node.clone())
            .expect("complete")
    }

    #[test]
    fn who_and_where_a_sibling_is_does_not_count() {
        let plain = hash_of(|_| {});
        let moved = hash_of(|node| {
            node.id = NodeId::new("other");
            node.name = "Other".to_owned();
            node.order_key = "b".to_owned();
            node.parent = Some(NodeId::new("p"));
            node.transform.m02 = 40.0;
            node.transform.m12 = -0.0;
        });
        assert_eq!(plain, moved);

        let placed = |x: f32, col: u32| {
            hash_of(move |node| {
                node.matrix = Some(Transform2D {
                    m02: x,
                    ..Transform2D::identity()
                });
                node.grid_placement = Some(GridPlacement {
                    col: Some(col),
                    ..GridPlacement::default()
                });
            })
        };
        assert_eq!(placed(1.0, 1), placed(9.0, 3));
    }

    #[test]
    fn everything_else_counts() {
        let vector = |change: fn(&mut VectorData)| {
            hash_of(move |node| change(node.vector.insert(VectorData::default())))
        };
        let all = [
            hash_of(|_| {}),
            hash_of(|node| node.transform.m01 = 0.5),
            hash_of(|node| node.icon_name = Some("star".to_owned())),
            hash_of(|node| node.locked = true),
            hash_of(|node| node.export_presets = vec![ExportPreset::new("PNG")]),
            hash_of(|node| {
                node.stroke_look = Some(Box::new(StrokeLook {
                    stroke_seed: Some(1),
                    ..StrokeLook::default()
                }));
            }),
            vector(|_| {}),
            vector(|own| own.path_winding_rules = vec!["EVENODD".to_owned()]),
            vector(|own| own.baked_stroke_paths = vec!["M 0 0".to_owned()]),
            vector(|own| own.fill_geometry_blobs = vec![1]),
            vector(|own| own.fill_geometry_blobs = vec![2]),
        ];
        assert_eq!(all.iter().collect::<BTreeSet<_>>().len(), all.len());
    }

    #[test]
    fn an_outline_in_words_counts_and_its_stored_number_does_not() {
        let stored = |number: u32, path: &str| {
            let vector = VectorData {
                path_commands: vec![path.to_owned()],
                fill_geometry_blobs: vec![number],
                network_blob_index: Some(number + 1),
                ..VectorData::default()
            };
            hash_of(move |node| node.vector = Some(vector))
        };
        assert_eq!(stored(1, "M 0 0"), stored(5, "M 0 0"));
        assert_ne!(stored(1, "M 0 0"), stored(1, "M 1 0"));
    }

    #[test]
    fn a_cycle_or_a_missing_child_is_never_identical() {
        let node = |id: &str, child: &str| NodeRecord {
            id: NodeId::new(id),
            children: vec![NodeId::new(child)],
            ..NodeRecord::default()
        };
        let mut doc = AkDesignDocument::default();
        for own in [node("a", "b"), node("b", "a"), node("c", "gone")] {
            doc.nodes.insert(own.id.clone(), own);
        }
        let mut hashes = SubtreeHashes::new(&doc);
        for own in doc.nodes.values() {
            assert_eq!(hashes.of_sibling(own), None);
        }
    }
}
