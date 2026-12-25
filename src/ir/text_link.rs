//! Where a text or a part of it leads when it is clicked. A link changes nothing in the picture.

use serde::{Deserialize, Serialize};

use crate::ir::NodeId;
use crate::ir::node::{NodeRecord, OverrideValue};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LinkTarget {
    /// Kept as it is written, and never opened.
    Url(String),
    /// A node or a page of the document; the GUID of one that the document does not have.
    Node(NodeId),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TextLink {
    pub target: LinkTarget,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new_tab: bool,
}

/// What an instance says about the link of a text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkOverride {
    None,
    To(TextLink),
}

impl LinkOverride {
    pub fn link(&self) -> Option<&TextLink> {
        match self {
            Self::None => None,
            Self::To(link) => Some(link),
        }
    }
}

impl TextLink {
    pub fn heap_bytes(&self) -> usize {
        match &self.target {
            LinkTarget::Url(url) => url.capacity(),
            LinkTarget::Node(id) => id.0.capacity(),
        }
    }

    fn node_mut(&mut self) -> Option<&mut NodeId> {
        match &mut self.target {
            LinkTarget::Url(_) => None,
            LinkTarget::Node(id) => Some(id),
        }
    }
}

impl NodeRecord {
    /// The nodes and pages that the links of this node lead to: its text, the parts of it and its overrides.
    pub fn link_nodes_mut(&mut self) -> impl Iterator<Item = &mut NodeId> {
        let text = self.text.iter_mut().flat_map(|text| {
            let runs = text.runs.iter_mut().map(|run| &mut run.style);
            std::iter::once(&mut text.default_style).chain(runs)
        });
        let text = text.filter_map(|style| style.link.as_mut());
        let overrides = self.instance_overrides.iter_mut();
        let overrides = overrides.filter_map(|own| match &mut own.value {
            OverrideValue::Layer(layer) => match &mut layer.link {
                Some(LinkOverride::To(link)) => Some(link),
                Some(LinkOverride::None) | None => None,
            },
            _ => None,
        });
        text.chain(overrides).filter_map(TextLink::node_mut)
    }

    /// Like [`NodeRecord::link_nodes_mut`], to look at only.
    pub fn link_nodes(&self) -> impl Iterator<Item = &NodeId> {
        let text = self.text.iter().flat_map(|text| {
            let runs = text.runs.iter().map(|run| &run.style);
            std::iter::once(&text.default_style).chain(runs)
        });
        let text = text.filter_map(|style| style.link.as_ref());
        let overrides = self.instance_overrides.iter();
        let overrides = overrides.filter_map(|own| match &own.value {
            OverrideValue::Layer(layer) => layer.link.as_ref()?.link(),
            _ => None,
        });
        text.chain(overrides).filter_map(|link| match &link.target {
            LinkTarget::Url(_) => None,
            LinkTarget::Node(id) => Some(id),
        })
    }
}

/// The node or page ids that links of `doc` lead to and that `doc` does not have, each with the first node that names it.
pub fn missing_link_targets(
    doc: &crate::ir::AkDesignDocument,
) -> std::collections::BTreeMap<&NodeId, &NodeId> {
    let mut missing = std::collections::BTreeMap::new();
    for node in doc.nodes.values() {
        for id in node.link_nodes() {
            if !doc.nodes.contains_key(id) && !doc.pages.iter().any(|page| page.id == *id) {
                missing.entry(id).or_insert(&node.id);
            }
        }
    }
    missing
}

pub const LINK_TARGET_MISSING: &str = "LinkTargetMissing";

/// The message for a link target that the document does not have.
pub fn link_target_missing(target: &NodeId) -> String {
    format!(
        "a text links to `{target}`, which is neither a node nor a page of this document; the id is kept"
    )
}
