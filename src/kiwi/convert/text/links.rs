//! `hyperlink`, on a text, on a row of `styleOverrideTable` and on an override.

use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, LINK_TARGET_MISSING, LinkOverride, LinkTarget, NodeId, NodeRecord, TextLink,
    WireGuid, link_target_missing, missing_link_targets,
};
use crate::kiwi::convert::component_props::parse_wire_guid_str;
use crate::kiwi::convert::utf::{guid_from_kiwi, guid_to_kiwi};
use crate::kiwi::schema_table::KiwiValue;

pub(in crate::kiwi::convert) const FIELD: &str = "hyperlink";
pub(in crate::kiwi::convert) const UNREADABLE: &str = "TextLinkIgnored";
pub(in crate::kiwi::convert) const UNREADABLE_MESSAGE: &str = "a text links to a page of a published site; the original data is kept for export, but the language has no word for it";

/// The link that `nc` states; a stated one without a target is no link. A node is named by its GUID until
/// [`name_targets`] knows its id.
pub(in crate::kiwi::convert) fn from_wire(nc: &KiwiValue) -> Option<LinkOverride> {
    let link = nc.field(FIELD)?;
    let url = link.field("url").and_then(KiwiValue::as_str);
    let guid = link.field("guid").and_then(guid_from_kiwi);
    let target = match (url.filter(|url| !url.is_empty()), guid) {
        (Some(url), _) => LinkTarget::Url(url.to_owned()),
        (None, Some(guid)) => LinkTarget::Node(NodeId::new(guid.to_string())),
        (None, None) => return Some(LinkOverride::None),
    };
    let new_tab = link.field("openInNewTab").and_then(KiwiValue::as_bool);
    Some(LinkOverride::To(TextLink {
        target,
        new_tab: new_tab.unwrap_or(false),
    }))
}

/// Whether the link of `nc` has a target that [`from_wire`] leaves out.
pub(in crate::kiwi::convert) fn says_more(nc: &KiwiValue) -> bool {
    let link = nc.field(FIELD);
    link.is_some_and(|link| link.field("cmsTarget").is_some())
}

/// The wire form of `link`; an empty one takes a link away.
pub(in crate::kiwi::convert) fn to_wire(link: Option<&TextLink>) -> DesignResult<KiwiValue> {
    let mut fields = BTreeMap::new();
    if let Some(link) = link {
        let (key, value) = match &link.target {
            LinkTarget::Url(url) => ("url", KiwiValue::String(url.clone())),
            LinkTarget::Node(id) => {
                let guid = parse_wire_guid_str(id.as_str()).ok_or_else(|| {
                    DesignError::NotFound(format!(
                        "a text links to `{id}`, which is no node or page of this document"
                    ))
                })?;
                ("guid", guid_to_kiwi(guid))
            }
        };
        fields.insert(key.to_owned(), value);
        if link.new_tab {
            fields.insert("openInNewTab".to_owned(), KiwiValue::Bool(true));
        }
    }
    Ok(KiwiValue::Object(fields))
}

/// Names the targets of all links in `doc` by their ids, and reports each one that the file does not have.
pub(in crate::kiwi::convert) fn name_targets(
    doc: &mut AkDesignDocument,
    nodes: &BTreeMap<WireGuid, NodeId>,
    pages: &BTreeMap<WireGuid, NodeId>,
    mut report: impl FnMut(&str, &str, Option<&str>),
) {
    for node in doc.nodes.values_mut() {
        for target in node.link_nodes_mut() {
            let guid = parse_wire_guid_str(target.as_str());
            let id = guid.and_then(|guid| nodes.get(&guid).or_else(|| pages.get(&guid)));
            if let Some(id) = id {
                target.clone_from(id);
            }
        }
    }
    for (target, node) in missing_link_targets(doc) {
        let message = link_target_missing(target);
        report(LINK_TARGET_MISSING, &message, Some(node.as_str()));
    }
}

/// `node` with the GUIDs of the nodes and pages that its links lead to; `None` if it has no such link.
pub(in crate::kiwi::convert) fn with_guids(
    node: &NodeRecord,
    nodes: &BTreeMap<NodeId, WireGuid>,
    pages: &BTreeMap<NodeId, WireGuid>,
) -> Option<NodeRecord> {
    node.link_nodes().next()?;
    let mut own = node.clone();
    for target in own.link_nodes_mut() {
        if let Some(guid) = nodes.get(target).or_else(|| pages.get(target)) {
            *target = NodeId::new(guid.to_string());
        }
    }
    Some(own)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_round_trip_and_an_empty_one_is_none() {
        let read =
            |link: KiwiValue| from_wire(&KiwiValue::Object([(FIELD.to_owned(), link)].into()));
        let link = |target, new_tab| TextLink { target, new_tab };
        let node = LinkTarget::Node(NodeId::new("7:12"));
        for link in [
            link(LinkTarget::Url("https://a.b/?c=\"d\"".to_owned()), false),
            link(LinkTarget::Url("mailto:x".to_owned()), true),
            link(node, false),
        ] {
            let wire = to_wire(Some(&link)).expect("wire");
            assert_eq!(read(wire), Some(LinkOverride::To(link)));
        }
        assert_eq!(read(to_wire(None).expect("wire")), Some(LinkOverride::None));
        assert_eq!(from_wire(&KiwiValue::Object(BTreeMap::new())), None);
        let unknown = link(LinkTarget::Node(NodeId::new("intro")), false);
        assert!(to_wire(Some(&unknown)).is_err());
    }
}
