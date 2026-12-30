//! File-scoped node identifiers, `path#id` addresses, and document node lookup.

use std::borrow::Cow;
use std::collections::BTreeSet;

use crate::ir::{AkDesignDocument, NodeId, NodeRecord, OccurrenceId, ResolvedView, SourceId};

/// Result of looking up a node or page in an [`AkDesignDocument`] by local id, scoped id, or address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FoundNode {
    None,
    One(NodeId),
    Many(Vec<String>),
}

/// One segment of a user-typed occurrence path such as `screens/home.akd#form.save/title`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OccSegment<'a> {
    Address { file: &'a str, local: &'a str },
    Plain(&'a str),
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

/// Formats the standard ambiguity error message listing every candidate address.
pub fn ambiguous_node_message(raw: &str, addresses: &[String]) -> String {
    let list = addresses
        .iter()
        .map(|addr| format!("`{addr}`"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("node `{raw}` is ambiguous: {list}")
}

/// Formats a file-scoped node id as `rel_path#local` for human-readable output, leaving other ids as-is.
pub fn human_node_id(raw: &str) -> Cow<'_, str> {
    match split_scoped_id(raw) {
        Some((local, path)) => Cow::Owned(node_address(&path, &local)),
        None => Cow::Borrowed(raw),
    }
}

/// Returns `node.source_id` only for non-scoped nodes, keeping scoped ids distinct across files.
pub fn unscoped_source_segment(node: &NodeRecord) -> &str {
    if split_scoped_id(node.id.as_str()).is_some() {
        node.id.as_str()
    } else {
        node.source_id
            .as_ref()
            .map_or(node.id.as_str(), SourceId::as_str)
    }
}

/// Splits a multi-segment occurrence path, honoring `rel_path#local` addresses that contain `/`.
pub fn parse_occurrence_path<'a>(
    doc: &AkDesignDocument,
    raw: &'a str,
) -> Option<Vec<OccSegment<'a>>> {
    if raw.is_empty() || !raw.contains('/') {
        return None;
    }
    let mut segments = Vec::new();
    let mut rest = raw;
    while !rest.is_empty() {
        if let Some((prefix_plain, file, local, next_rest)) = split_address_segment(doc, rest) {
            for plain in prefix_plain {
                if plain.is_empty() {
                    return None;
                }
                segments.push(OccSegment::Plain(plain));
            }
            if local.is_empty() {
                return None;
            }
            segments.push(OccSegment::Address { file, local });
            rest = next_rest;
            continue;
        }
        match rest.split_once('/') {
            Some((seg, next_rest)) => {
                if seg.is_empty() || next_rest.is_empty() {
                    return None;
                }
                segments.push(OccSegment::Plain(seg));
                rest = next_rest;
            }
            None => {
                segments.push(OccSegment::Plain(rest));
                break;
            }
        }
    }
    (segments.len() >= 2).then_some(segments)
}

/// Resolves an occurrence path against `resolved`, allowing local, scoped, or `path#id` segments.
pub fn resolve_occurrence_path(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    raw: &str,
) -> FoundNode {
    if raw.is_empty() {
        return FoundNode::None;
    }
    let Some(segments) = parse_occurrence_path(doc, raw) else {
        let occ = OccurrenceId::new(raw);
        if resolved.instances.contains_key(&occ) || resolved.layout.contains_key(&occ) {
            return FoundNode::One(NodeId::new(raw));
        }
        return FoundNode::None;
    };

    let mut full_matches: BTreeSet<OccurrenceId> = BTreeSet::new();
    let mut suffix_matches: BTreeSet<OccurrenceId> = BTreeSet::new();
    for occ in resolved.instances.keys().chain(resolved.layout.keys()) {
        let occ_segs: Vec<&str> = occ.as_str().split('/').collect();
        if occ_segs.len() == segments.len()
            && occ_segs
                .iter()
                .zip(segments.iter())
                .all(|(occ_seg, seg)| segment_matches(doc, occ_seg, *seg))
        {
            full_matches.insert(occ.clone());
        } else if occ_segs.len() > segments.len() {
            let tail = &occ_segs[occ_segs.len() - segments.len()..];
            if tail
                .iter()
                .zip(segments.iter())
                .all(|(occ_seg, seg)| segment_matches(doc, occ_seg, *seg))
            {
                suffix_matches.insert(occ.clone());
            }
        }
    }

    let matched = if !full_matches.is_empty() {
        if full_matches.len() == 1
            && !suffix_matches.is_empty()
            && let Some(full_occ) = full_matches.iter().next()
        {
            let full_tail: Vec<&str> = full_occ.as_str().split('/').collect();
            let colliding_suffix: Vec<OccurrenceId> = suffix_matches
                .into_iter()
                .filter(|occ| {
                    let parts: Vec<&str> = occ.as_str().split('/').collect();
                    let tail = &parts[parts.len() - segments.len()..];
                    tail != full_tail.as_slice()
                })
                .collect();
            if !colliding_suffix.is_empty() {
                full_matches.extend(colliding_suffix);
            }
        }
        full_matches
    } else {
        suffix_matches
    };

    match matched.len() {
        0 => FoundNode::None,
        1 => match matched.into_iter().next() {
            Some(occ) => FoundNode::One(NodeId::new(occ.as_str())),
            None => FoundNode::None,
        },
        _ => {
            let mut addresses: Vec<String> = matched
                .iter()
                .map(|occ| format_occurrence_address(doc, occ))
                .collect();
            addresses.sort();
            addresses.dedup();
            FoundNode::Many(addresses)
        }
    }
}

/// Resolves a node, page, or occurrence path in `doc` / `resolved` without picking a first match.
pub fn resolve_target_in_doc_or_view(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    raw: &str,
) -> FoundNode {
    match doc.find_node(raw) {
        FoundNode::One(id) => FoundNode::One(id),
        FoundNode::Many(addrs) => FoundNode::Many(addrs),
        FoundNode::None => resolve_occurrence_path(doc, resolved, raw),
    }
}

fn split_address_segment<'a>(
    doc: &AkDesignDocument,
    rest: &'a str,
) -> Option<(Vec<&'a str>, &'a str, &'a str, &'a str)> {
    let hash_pos = rest.find('#')?;
    let before = &rest[..hash_pos];
    let after = &rest[hash_pos + 1..];
    if before.is_empty() || after.is_empty() {
        return None;
    }
    let (local, next_rest) = match after.split_once('/') {
        Some((loc, rem)) => {
            if rem.is_empty() {
                return None;
            }
            (loc, rem)
        }
        None => (after, ""),
    };
    if is_known_or_source_file(doc, before) {
        return Some((Vec::new(), before, local, next_rest));
    }
    for (slash_idx, _) in before.match_indices('/') {
        let candidate = &before[slash_idx + 1..];
        if is_known_or_source_file(doc, candidate) {
            let prefix_plain: Vec<&str> = before[..slash_idx].split('/').collect();
            return Some((prefix_plain, candidate, local, next_rest));
        }
    }
    None
}

fn is_known_or_source_file(doc: &AkDesignDocument, path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let lower_ext = path.rsplit_once('.').map(|(_, ext)| ext);
    if lower_ext.is_some_and(|ext| {
        ext.eq_ignore_ascii_case("akd")
            || ext.eq_ignore_ascii_case("akdesign")
            || ext.eq_ignore_ascii_case("fig")
    }) {
        return true;
    }
    if let Some(prov) = doc.provenance.as_ref()
        && prov.node_sources.values().any(|span| span.file == path)
    {
        return true;
    }
    doc.nodes
        .keys()
        .chain(doc.pages.iter().map(|p| &p.id))
        .any(|id| split_scoped_id(id.as_str()).is_some_and(|(_, p)| p == path))
}

fn split_dup_suffix(seg: &str) -> (&str, Option<&str>) {
    if let Some((base, suffix)) = seg.rsplit_once('#')
        && !base.is_empty()
        && !suffix.is_empty()
        && suffix.bytes().all(|b| b.is_ascii_digit())
    {
        return (base, Some(suffix));
    }
    (seg, None)
}

fn segment_matches(doc: &AkDesignDocument, occ_seg: &str, want: OccSegment<'_>) -> bool {
    let (occ_base, occ_dup) = split_dup_suffix(occ_seg);
    let occ_node_id = NodeId::new(occ_base);
    match want {
        OccSegment::Address { file, local } => {
            if occ_dup.is_some() {
                return false;
            }
            doc.node_file(&occ_node_id).as_deref() == Some(file)
                && (local_id(&occ_node_id) == local
                    || doc
                        .nodes
                        .get(&occ_node_id)
                        .and_then(|n| n.source_id.as_ref())
                        .is_some_and(|s| s.as_str() == local))
        }
        OccSegment::Plain(raw_seg) => {
            let (raw_base, raw_dup) = split_dup_suffix(raw_seg);
            if raw_dup != occ_dup {
                return false;
            }
            if split_scoped_id(raw_base).is_some() {
                return occ_base == raw_base;
            }
            occ_base == raw_base
                || local_id(&occ_node_id) == raw_base
                || doc
                    .nodes
                    .get(&occ_node_id)
                    .and_then(|n| n.source_id.as_ref())
                    .is_some_and(|s| s.as_str() == raw_base)
        }
    }
}

fn format_occurrence_address(doc: &AkDesignDocument, occ: &OccurrenceId) -> String {
    occ.as_str()
        .split('/')
        .enumerate()
        .map(|(idx, seg)| {
            let (base, dup) = split_dup_suffix(seg);
            let node_id = NodeId::new(base);
            let formatted = if let Some((local, path)) = split_scoped_id(base) {
                node_address(&path, &local)
            } else if idx == 0
                && let Some(file) = doc.node_file(&node_id)
            {
                node_address(&file, base)
            } else {
                base.to_owned()
            };
            match dup {
                Some(suffix) => format!("{formatted}#{suffix}"),
                None => formatted,
            }
        })
        .collect::<Vec<_>>()
        .join("/")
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

    /// Returns the workspace-relative source file of `id` from provenance or its scoped id.
    pub fn node_file<'a>(&'a self, id: &'a NodeId) -> Option<Cow<'a, str>> {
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
        for (id, node) in &self.nodes {
            if node
                .source_id
                .as_ref()
                .is_some_and(|sid| sid.as_str() == want_local)
                && self.node_file(id).as_deref() == Some(want_path)
            {
                matched.insert(id.clone());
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
        for (id, node) in &self.nodes {
            if node
                .source_id
                .as_ref()
                .is_some_and(|sid| sid.as_str() == local)
            {
                matched.insert(id.clone());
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

    #[test]
    fn find_node_source_id_fallback_handles_unique_and_ambiguous() {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            NodeId::new("12:34"),
            NodeRecord {
                id: NodeId::new("12:34"),
                source_id: Some(SourceId::new("card.solo").expect("sid")),
                ..NodeRecord::default()
            },
        );
        nodes.insert(
            NodeId::new("12:35"),
            NodeRecord {
                id: NodeId::new("12:35"),
                source_id: Some(SourceId::new("dup.node").expect("sid")),
                ..NodeRecord::default()
            },
        );
        nodes.insert(
            NodeId::new("12:36"),
            NodeRecord {
                id: NodeId::new("12:36"),
                source_id: Some(SourceId::new("dup.node").expect("sid")),
                ..NodeRecord::default()
            },
        );
        let doc = AkDesignDocument {
            nodes,
            ..AkDesignDocument::default()
        };
        assert_eq!(
            doc.find_node("card.solo"),
            FoundNode::One(NodeId::new("12:34"))
        );
        assert_eq!(
            doc.find_node("dup.node"),
            FoundNode::Many(vec!["12:35".to_owned(), "12:36".to_owned()])
        );
        assert_eq!(
            ambiguous_node_message(
                "header",
                &[
                    "screens/home.akd#header".to_owned(),
                    "screens/settings.akd#header".to_owned()
                ]
            ),
            "node `header` is ambiguous: `screens/home.akd#header`, `screens/settings.akd#header`"
        );
        assert_eq!(
            human_node_id("header@screens:home.akd").as_ref(),
            "screens/home.akd#header"
        );
        assert_eq!(human_node_id("footer").as_ref(), "footer");
    }

    #[test]
    fn occurrence_paths_resolve_unique_ambiguous_and_address_prefixed() {
        let home_save = scoped_id("form.save", "screens/home.akd");
        let settings_save = scoped_id("form.save", "screens/settings.akd");
        let card_title = scoped_id("title", "components/card.akd");
        let solo_card = NodeId::new("solo.card");

        let mut nodes = BTreeMap::new();
        for id in [&home_save, &settings_save, &card_title, &solo_card] {
            nodes.insert(
                id.clone(),
                NodeRecord {
                    id: id.clone(),
                    ..NodeRecord::default()
                },
            );
        }
        let doc = AkDesignDocument {
            nodes,
            ..AkDesignDocument::default()
        };

        let occ_home = OccurrenceId::new(format!("home/{home_save}/{card_title}"));
        let occ_settings = OccurrenceId::new(format!("settings/{settings_save}/{card_title}"));
        let occ_solo = OccurrenceId::new(format!("home/{solo_card}/{card_title}"));
        let occ_dup = OccurrenceId::new("home/item#2");

        let mut resolved = ResolvedView::default();
        for (occ, src) in [
            (&occ_home, &card_title),
            (&occ_settings, &card_title),
            (&occ_solo, &card_title),
            (&occ_dup, &solo_card),
        ] {
            resolved.instances.insert(
                occ.clone(),
                crate::ir::ExpandedInstance {
                    occurrence_id: occ.clone(),
                    source_node_id: src.clone(),
                    component_id: None,
                    parent: None,
                    children: Vec::new(),
                    effective_node: NodeRecord::default(),
                },
            );
        }

        assert_eq!(
            resolve_occurrence_path(&doc, &resolved, "solo.card/title"),
            FoundNode::One(NodeId::new(occ_solo.as_str()))
        );
        assert_eq!(
            resolve_occurrence_path(&doc, &resolved, "screens/home.akd#form.save/title"),
            FoundNode::One(NodeId::new(occ_home.as_str()))
        );
        assert_eq!(
            resolve_occurrence_path(&doc, &resolved, "screens/settings.akd#form.save/title"),
            FoundNode::One(NodeId::new(occ_settings.as_str()))
        );
        assert_eq!(
            resolve_occurrence_path(&doc, &resolved, "home/item#2"),
            FoundNode::One(NodeId::new("home/item#2"))
        );
        assert!(matches!(
            resolve_occurrence_path(&doc, &resolved, "form.save/title"),
            FoundNode::Many(ref addrs) if addrs.len() == 2
        ));
    }
}
