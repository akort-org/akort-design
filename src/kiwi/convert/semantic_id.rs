//! Parsing, emission, and collision disambiguation for `AKORT_SEMANTIC_ID_KEY` values.

use std::collections::BTreeSet;

use crate::ir::{NodeId, NodeRecord, SourceId, WireGuid, scoped_id, split_scoped_id};
use crate::kiwi::schema_table::KiwiValue;

use super::AKORT_SEMANTIC_ID_KEY;
use super::utf::{plugin_data_from_nc, read_akort_plugin};

pub(super) const INVALID_SEMANTIC_ID: &str = "InvalidSemanticId";
pub(super) const INVALID_SEMANTIC_ID_MESSAGE: &str =
    "a node has an invalid semantic_id plugin value, so the import used its wire GUID instead";

/// Parsed `AKORT_SEMANTIC_ID_KEY` value: a unique `NodeId` (bare or file-scoped) and its local `SourceId`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct SemanticId {
    node_id: NodeId,
    source_id: SourceId,
}

impl SemanticId {
    /// Parses a bare `SourceId` or canonical file-scoped `NodeId` (`local@encoded_path`).
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        if let Ok(source_id) = SourceId::new(raw) {
            return Some(Self {
                node_id: NodeId::from(source_id.clone()),
                source_id,
            });
        }
        let (local, rel_path) = split_scoped_id(raw)?;
        let source_id = SourceId::new(local.as_ref()).ok()?;
        let canonical = scoped_id(source_id.as_str(), &rel_path);
        (canonical.as_str() == raw).then_some(Self {
            node_id: canonical,
            source_id,
        })
    }

    pub(crate) fn parse_source_id(raw: &str) -> Option<SourceId> {
        Self::parse(raw).map(|sid| sid.source_id)
    }

    pub(crate) fn from_source_id(source_id: SourceId) -> Self {
        Self {
            node_id: NodeId::from(source_id.clone()),
            source_id,
        }
    }

    pub(crate) fn node_id(&self) -> &NodeId {
        &self.node_id
    }

    #[cfg(test)]
    pub(crate) fn source_id(&self) -> &SourceId {
        &self.source_id
    }

    pub(crate) fn as_str(&self) -> &str {
        self.node_id.as_str()
    }

    pub(crate) fn into_parts(self) -> (NodeId, SourceId) {
        (self.node_id, self.source_id)
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.node_id.0.capacity() + self.source_id.capacity()
    }
}

/// Plugin value to write under `AKORT_SEMANTIC_ID_KEY`: scoped `NodeId` for scoped nodes, else `source_id`.
pub(crate) fn desired_semantic_id_plugin(node: &NodeRecord) -> Option<&str> {
    if split_scoped_id(node.id.as_str()).is_some() {
        Some(node.id.as_str())
    } else {
        node.source_id.as_ref().map(SourceId::as_str)
    }
}

/// Whether an existing `AKORT_SEMANTIC_ID_KEY` plugin value already matches `node`.
pub(crate) fn semantic_id_plugin_unchanged(node: &NodeRecord, existing: &str) -> bool {
    match desired_semantic_id_plugin(node) {
        Some(desired) => existing == desired,
        None => SemanticId::parse(existing).is_none(),
    }
}

/// Whether `raw_nc`'s stored `AKORT_SEMANTIC_ID_KEY` matches `node` (absent plugin stays untouched for native `.fig` nodes).
pub(super) fn raw_semantic_id_matches(node: &NodeRecord, raw_nc: &KiwiValue) -> bool {
    let plugins = plugin_data_from_nc(raw_nc);
    match read_akort_plugin(&plugins, AKORT_SEMANTIC_ID_KEY) {
        Some(existing) => semantic_id_plugin_unchanged(node, existing),
        None => true,
    }
}

pub(crate) fn disambiguate_source_id(
    base: &SourceId,
    guid: WireGuid,
    used_node_ids: &BTreeSet<NodeId>,
) -> SourceId {
    let stem = format!("{}-g{}-{}", base.as_str(), guid.session_id, guid.local_id);
    let mut candidate = SourceId::new_unchecked(stem.clone());
    let mut suffix = 2_u32;
    while used_node_ids.contains(&NodeId::from(candidate.clone())) {
        candidate = SourceId::new_unchecked(format!("{stem}-{suffix}"));
        suffix = suffix.saturating_add(1);
    }
    candidate
}

/// Assigns a unique `SemanticId` for `guid`, falling back to `-g<session>-<local>` on duplicate `NodeId`.
pub(crate) fn assign_semantic_id(
    raw: &SemanticId,
    guid: WireGuid,
    used_node_ids: &mut BTreeSet<NodeId>,
) -> SemanticId {
    if used_node_ids.insert(raw.node_id.clone()) {
        return raw.clone();
    }
    let disambiguated = disambiguate_source_id(&raw.source_id, guid, used_node_ids);
    let assigned = SemanticId::from_source_id(disambiguated);
    used_node_ids.insert(assigned.node_id.clone());
    assigned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_bare_and_canonical_scoped_ids_and_rejects_malformed() {
        let bare = SemanticId::parse("header").expect("bare");
        assert_eq!(bare.node_id(), &NodeId::new("header"));
        assert_eq!(bare.source_id().as_str(), "header");

        let scoped = SemanticId::parse("header@screens:home.akd").expect("scoped");
        assert_eq!(scoped.node_id(), &NodeId::new("header@screens:home.akd"));
        assert_eq!(scoped.source_id().as_str(), "header");

        let special = scoped_id("title.v2", "screens/a:b%c@d#e.akd");
        let parsed = SemanticId::parse(special.as_str()).expect("special scoped");
        assert_eq!(parsed.node_id(), &special);
        assert_eq!(parsed.source_id().as_str(), "title.v2");

        for bad in [
            "",
            "12:34",
            "Header",
            "header@",
            "@screens:home.akd",
            "a@b@c",
            "header@screens/home.akd",
            "header@screens#home.akd",
            "header@screens:%ZZ.akd",
            "header@screens:home%2eakd",
            "123@screens:home.akd",
            "Header@screens:home.akd",
        ] {
            assert_eq!(SemanticId::parse(bad), None, "unexpected parse for `{bad}`");
        }
    }

    #[test]
    fn assign_keeps_distinct_scopes_and_bare_coexistence_and_disambiguates_duplicates() {
        let mut used = BTreeSet::new();
        let bare = SemanticId::parse("header").unwrap();
        let home = SemanticId::parse("header@screens:home.akd").unwrap();
        let settings = SemanticId::parse("header@screens:settings.akd").unwrap();

        let a = assign_semantic_id(&home, WireGuid::new(1, 10), &mut used);
        let b = assign_semantic_id(&settings, WireGuid::new(1, 11), &mut used);
        let c = assign_semantic_id(&bare, WireGuid::new(1, 12), &mut used);
        assert_eq!(a, home);
        assert_eq!(b, settings);
        assert_eq!(c, bare);

        let dup_scoped = assign_semantic_id(&home, WireGuid::new(1, 13), &mut used);
        assert_eq!(dup_scoped.node_id(), &NodeId::new("header-g1-13"));
        assert_eq!(dup_scoped.source_id().as_str(), "header-g1-13");

        let dup_bare = assign_semantic_id(&bare, WireGuid::new(1, 14), &mut used);
        assert_eq!(dup_bare.node_id(), &NodeId::new("header-g1-14"));
        assert_eq!(dup_bare.source_id().as_str(), "header-g1-14");
    }

    #[test]
    fn desired_plugin_value_uses_scoped_node_id_and_preserves_non_scoped_behavior() {
        let scoped_node = NodeRecord {
            id: scoped_id("header", "screens/home.akd"),
            source_id: Some(SourceId::new("header").unwrap()),
            ..NodeRecord::default()
        };
        assert_eq!(
            desired_semantic_id_plugin(&scoped_node),
            Some("header@screens:home.akd")
        );
        assert!(semantic_id_plugin_unchanged(
            &scoped_node,
            "header@screens:home.akd"
        ));
        assert!(!semantic_id_plugin_unchanged(&scoped_node, "header"));

        let bare_node = NodeRecord {
            id: NodeId::new("rect-a"),
            source_id: Some(SourceId::new("dup.card").unwrap()),
            ..NodeRecord::default()
        };
        assert_eq!(desired_semantic_id_plugin(&bare_node), Some("dup.card"));
        assert!(semantic_id_plugin_unchanged(&bare_node, "dup.card"));
        assert!(!semantic_id_plugin_unchanged(
            &bare_node,
            "dup.card@screens:home.akd"
        ));

        let native_node = NodeRecord {
            id: NodeId::new("12:34"),
            source_id: None,
            ..NodeRecord::default()
        };
        assert_eq!(desired_semantic_id_plugin(&native_node), None);
        assert!(semantic_id_plugin_unchanged(
            &native_node,
            "foreign invalid"
        ));
        assert!(!semantic_id_plugin_unchanged(
            &native_node,
            "header@screens:home.akd"
        ));
    }
}
