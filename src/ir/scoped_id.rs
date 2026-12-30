//! File-scoped node identifiers, `path#id` addresses, and document node lookup.

use std::borrow::Cow;
use std::collections::BTreeSet;

use crate::ir::{AkDesignDocument, NodeId};

/// Result of looking up a node or page in an [`AkDesignDocument`] by local id, scoped id, or address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FoundNode {
    None,
    One(NodeId),
    Many(Vec<String>),
}

/// Builds the internal file-scoped [`NodeId`] (`local@encoded_path`) for a colliding node id.
pub fn scoped_id(local: &str, rel_path: &str) -> NodeId {
    let encoded_local = encode_local(local);
    let encoded_path = encode_path(rel_path);
    NodeId::new(format!("{encoded_local}@{encoded_path}"))
}

/// Splits a file-scoped id back into `(local, rel_path)`, or `None` if `id` is not scoped.
pub fn split_scoped_id(id: &str) -> Option<(Cow<'_, str>, String)> {
    let (raw_local, raw_path) = id.split_once('@')?;
    if raw_local.is_empty() || raw_path.is_empty() {
        return None;
    }
    if has_forbidden_raw(raw_local) || has_forbidden_raw(raw_path) {
        return None;
    }
    let local = decode_local(raw_local)?;
    let rel_path = decode_path(raw_path)?;
    Some((local, rel_path))
}

/// Formats the human-facing node address `rel_path#local`.
pub fn node_address(rel_path: &str, local: &str) -> String {
    format!("{rel_path}#{local}")
}

/// Splits a `rel_path#local` node address into `(rel_path, local)`.
pub fn split_address(raw: &str) -> Option<(&str, &str)> {
    let (rel_path, local) = raw.rsplit_once('#')?;
    (!rel_path.is_empty() && !local.is_empty()).then_some((rel_path, local))
}

/// Returns the local id of `id`, stripping any file scope if present.
pub fn local_id(id: &NodeId) -> Cow<'_, str> {
    match split_scoped_id(id.as_str()) {
        Some((local, _)) => local,
        None => Cow::Borrowed(id.as_str()),
    }
}

impl AkDesignDocument {
    /// Finds a page or node by bare local id, scoped id, or `path#id` address.
    pub fn find_node(&self, raw: &str) -> FoundNode {
        if raw.is_empty() {
            return FoundNode::None;
        }
        if let Some((want_path, want_local)) = split_address(raw) {
            return self.find_by_address(want_path, want_local);
        }
        if split_scoped_id(raw).is_some() {
            let key = NodeId::new(raw);
            return if self.has_id(&key) {
                FoundNode::One(key)
            } else {
                FoundNode::None
            };
        }
        self.find_by_local(raw)
    }

    fn has_id(&self, id: &NodeId) -> bool {
        self.nodes.contains_key(id) || self.pages.iter().any(|page| page.id == *id)
    }

    fn node_file<'a>(&'a self, id: &'a NodeId) -> Option<Cow<'a, str>> {
        if let Some(file) = self
            .provenance
            .as_ref()
            .and_then(|prov| prov.node_sources.get(id))
            .map(|span| span.file.as_str())
            .filter(|file| !file.is_empty())
        {
            return Some(Cow::Borrowed(file));
        }
        split_scoped_id(id.as_str()).map(|(_, path)| Cow::Owned(path))
    }

    fn find_by_address(&self, want_path: &str, want_local: &str) -> FoundNode {
        let mut matched: BTreeSet<NodeId> = BTreeSet::new();
        for candidate in [NodeId::new(want_local), scoped_id(want_local, want_path)] {
            if self.has_id(&candidate) && self.node_file(&candidate).as_deref() == Some(want_path) {
                matched.insert(candidate);
            }
        }
        for page in &self.pages {
            if local_id(&page.id) == want_local
                && self.node_file(&page.id).as_deref() == Some(want_path)
            {
                matched.insert(page.id.clone());
            }
        }
        self.finish_lookup(matched)
    }

    fn find_by_local(&self, local: &str) -> FoundNode {
        let mut matched: BTreeSet<NodeId> = BTreeSet::new();
        let bare = NodeId::new(local);
        if self.nodes.contains_key(&bare) {
            matched.insert(bare);
        }
        let scoped_prefix = format!("{}@", encode_local(local));
        for key in self
            .nodes
            .range(NodeId::new(scoped_prefix.clone())..)
            .map(|(k, _)| k)
        {
            if !key.as_str().starts_with(&scoped_prefix) {
                break;
            }
            if split_scoped_id(key.as_str()).is_some_and(|(found, _)| found == local) {
                matched.insert(key.clone());
            }
        }
        for page in &self.pages {
            if local_id(&page.id) == local {
                matched.insert(page.id.clone());
            }
        }
        self.finish_lookup(matched)
    }

    fn finish_lookup(&self, matched: BTreeSet<NodeId>) -> FoundNode {
        match matched.len() {
            0 => FoundNode::None,
            1 => match matched.into_iter().next() {
                Some(id) => FoundNode::One(id),
                None => FoundNode::None,
            },
            _ => {
                let mut addresses: Vec<String> = matched
                    .iter()
                    .map(|id| match self.node_file(id) {
                        Some(file) => node_address(&file, &local_id(id)),
                        None => id.as_str().to_owned(),
                    })
                    .collect();
                addresses.sort();
                FoundNode::Many(addresses)
            }
        }
    }
}

fn has_forbidden_raw(s: &str) -> bool {
    s.bytes().any(|b| matches!(b, b'@' | b'/' | b'#'))
}

fn encode_local(local: &str) -> Cow<'_, str> {
    if !local
        .bytes()
        .any(|b| matches!(b, b'%' | b'@' | b'/' | b'#'))
    {
        return Cow::Borrowed(local);
    }
    let mut out = String::with_capacity(local.len() + 6);
    for ch in local.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '@' => out.push_str("%40"),
            '/' => out.push_str("%2F"),
            '#' => out.push_str("%23"),
            other => out.push(other),
        }
    }
    Cow::Owned(out)
}

fn decode_local(raw: &str) -> Option<Cow<'_, str>> {
    if !raw.as_bytes().contains(&b'%') {
        return Some(Cow::Borrowed(raw));
    }
    percent_decode(raw, false).map(Cow::Owned)
}

fn encode_path(rel_path: &str) -> String {
    let mut out = String::with_capacity(rel_path.len() + 6);
    for ch in rel_path.chars() {
        match ch {
            '/' => out.push(':'),
            '%' => out.push_str("%25"),
            ':' => out.push_str("%3A"),
            '@' => out.push_str("%40"),
            '#' => out.push_str("%23"),
            other => out.push(other),
        }
    }
    out
}

fn decode_path(raw: &str) -> Option<String> {
    percent_decode(raw, true)
}

fn percent_decode(raw: &str, colon_to_slash: bool) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        match bytes[idx] {
            b':' if colon_to_slash => {
                out.push(b'/');
                idx += 1;
            }
            b'%' => {
                let hi = hex_nibble(*bytes.get(idx + 1)?)?;
                let lo = hex_nibble(*bytes.get(idx + 2)?)?;
                out.push((hi << 4) | lo);
                idx += 3;
            }
            other => {
                out.push(other);
                idx += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::ir::{NodeRecord, PageMeta, ProjectProvenance, SourceSpan};

    #[test]
    fn scoped_id_encoding_round_trips_special_chars_and_nested_paths() {
        let cases = [
            ("header", "screens/home.akd", "header@screens:home.akd"),
            (
                "title",
                "screens/auth/v2/login.akd",
                "title@screens:auth:v2:login.akd",
            ),
            (
                "item",
                "screens/a:b%c@d#e.akd",
                "item@screens:a%3Ab%25c%40d%23e.akd",
            ),
            (
                "100%25",
                "screens/100%25:v@2.akd",
                "100%2525@screens:100%2525%3Av%402.akd",
            ),
            (
                "a/b%c@d#e",
                "components/card.akd",
                "a%2Fb%25c%40d%23e@components:card.akd",
            ),
        ];
        for (local, path, expected) in cases {
            let scoped = scoped_id(local, path);
            assert_eq!(scoped.as_str(), expected);
            assert!(!scoped.as_str().contains('/'));
            assert!(!scoped.as_str().contains('#'));
            let (dec_local, dec_path) = split_scoped_id(scoped.as_str()).expect("split scoped");
            assert_eq!(dec_local.as_ref(), local);
            assert_eq!(dec_path, path);
            assert_eq!(local_id(&scoped).as_ref(), local);
        }
    }

    #[test]
    fn split_scoped_id_rejects_non_scoped_and_malformed_inputs() {
        for bad in [
            "",
            "header",
            "12:34",
            "@prop:1:2",
            "header@",
            "@screens:home.akd",
            "a@b@c",
            "a/b@screens:home.akd",
            "a#b@screens:home.akd",
            "a@screens/home.akd",
            "a@screens#home.akd",
            "a%ZZ@screens:home.akd",
            "a@screens:home%2",
        ] {
            assert_eq!(split_scoped_id(bad), None, "unexpected match for `{bad}`");
        }
        assert_eq!(local_id(&NodeId::new("header")).as_ref(), "header");
    }

    #[test]
    fn address_round_trips() {
        let addr = node_address("screens/home.akd", "header");
        assert_eq!(addr, "screens/home.akd#header");
        assert_eq!(split_address(&addr), Some(("screens/home.akd", "header")));
        assert_eq!(split_address("header"), None);
        assert_eq!(split_address("#header"), None);
        assert_eq!(split_address("screens/home.akd#"), None);
    }

    #[test]
    fn find_node_covers_unique_ambiguous_scoped_address_pages_and_unknown() {
        let home_header = scoped_id("header", "screens/home.akd");
        let settings_header = scoped_id("header", "screens/settings.akd");
        let preserved_title = NodeId::new("title");
        let other_title = scoped_id("title", "screens/settings.akd");
        let unique = NodeId::new("footer");
        let page_id = NodeId::new("page.main");

        let mut nodes = BTreeMap::new();
        for id in [
            &home_header,
            &settings_header,
            &preserved_title,
            &other_title,
            &unique,
        ] {
            nodes.insert(
                id.clone(),
                NodeRecord {
                    id: id.clone(),
                    ..NodeRecord::default()
                },
            );
        }

        let mut node_sources = BTreeMap::new();
        node_sources.insert(
            home_header.clone(),
            SourceSpan::file_only("screens/home.akd"),
        );
        node_sources.insert(
            settings_header.clone(),
            SourceSpan::file_only("screens/settings.akd"),
        );
        node_sources.insert(
            preserved_title.clone(),
            SourceSpan::file_only("screens/home.akd"),
        );
        node_sources.insert(
            other_title.clone(),
            SourceSpan::file_only("screens/settings.akd"),
        );
        node_sources.insert(unique.clone(), SourceSpan::file_only("screens/home.akd"));
        node_sources.insert(page_id.clone(), SourceSpan::file_only("pages/main.akd"));

        let doc = AkDesignDocument {
            pages: vec![PageMeta {
                id: page_id.clone(),
                name: "Main".to_owned(),
                ..PageMeta::default()
            }],
            nodes,
            provenance: Some(ProjectProvenance {
                node_sources,
                ..ProjectProvenance::default()
            }),
            ..AkDesignDocument::default()
        };

        assert_eq!(doc.find_node("footer"), FoundNode::One(unique.clone()));
        assert_eq!(
            doc.find_node("screens/home.akd#footer"),
            FoundNode::One(unique)
        );
        assert_eq!(doc.find_node("page.main"), FoundNode::One(page_id.clone()));
        assert_eq!(
            doc.find_node("pages/main.akd#page.main"),
            FoundNode::One(page_id)
        );
        assert_eq!(
            doc.find_node("header"),
            FoundNode::Many(vec![
                "screens/home.akd#header".to_owned(),
                "screens/settings.akd#header".to_owned(),
            ])
        );
        assert_eq!(
            doc.find_node("title"),
            FoundNode::Many(vec![
                "screens/home.akd#title".to_owned(),
                "screens/settings.akd#title".to_owned(),
            ])
        );
        assert_eq!(
            doc.find_node(home_header.as_str()),
            FoundNode::One(home_header.clone())
        );
        assert_eq!(
            doc.find_node("screens/home.akd#header"),
            FoundNode::One(home_header)
        );
        assert_eq!(
            doc.find_node("screens/home.akd#title"),
            FoundNode::One(preserved_title)
        );
        assert_eq!(
            doc.find_node("screens/settings.akd#title"),
            FoundNode::One(other_title)
        );
        assert_eq!(doc.find_node("missing"), FoundNode::None);
        assert_eq!(doc.find_node("screens/other.akd#header"), FoundNode::None);
    }
}
