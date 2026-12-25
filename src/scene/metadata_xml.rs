use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;

use quick_xml::Writer;
use quick_xml::events::{BytesEnd, BytesStart, Event};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ExpandedInstance, LayoutBox, NodeId, NodeKind, NodeRecord, OccurrenceId,
    PageMeta, SourceId, normalize_f32,
};
use crate::limits::DesignLimits;
use crate::scene::tree::expand_subtree_with_limits;

fn node_kind_tag(kind: NodeKind) -> &'static str {
    match kind {
        NodeKind::Document => "document",
        NodeKind::Canvas => "page",
        NodeKind::Section => "section",
        NodeKind::Frame => "frame",
        NodeKind::Group => "group",
        NodeKind::Rectangle | NodeKind::RoundedRectangle => "rect",
        NodeKind::Ellipse => "ellipse",
        NodeKind::Line => "line",
        NodeKind::Polygon => "polygon",
        NodeKind::Star => "star",
        NodeKind::Vector => "vector",
        NodeKind::BooleanOperation => "boolean",
        NodeKind::Text => "text",
        NodeKind::Component => "component",
        NodeKind::ComponentSet => "component-set",
        NodeKind::Instance => "instance",
        NodeKind::Icon => "icon",
        NodeKind::Image => "image",
        NodeKind::TextPath => "text-path",
        NodeKind::Slice => "slice",
    }
}

fn format_coord(value: f32) -> String {
    let v = normalize_f32(value);
    if !v.is_finite() {
        return "0".to_owned();
    }
    if v.fract() == 0.0 && v.abs() < 1e12 {
        format!("{v:.0}")
    } else {
        let s = format!("{v:.4}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if trimmed == "-0" || trimmed.is_empty() {
            "0".to_owned()
        } else {
            trimmed.to_owned()
        }
    }
}

fn is_valid_xml_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    )
}

fn sanitize_xml_attr(s: &str) -> Cow<'_, str> {
    if s.chars().all(is_valid_xml_char) {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(s.chars().filter(|&ch| is_valid_xml_char(ch)).collect())
    }
}

fn prefix_and_subseq_score(ancestor_segments: &[&str], cand_segments: &[&str]) -> (usize, usize) {
    let prefix_len = ancestor_segments
        .iter()
        .zip(cand_segments.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut subseq_len = 0usize;
    let mut anc_idx = 0usize;
    for cand in cand_segments {
        if anc_idx < ancestor_segments.len() && ancestor_segments[anc_idx] == *cand {
            subseq_len += 1;
            anc_idx += 1;
        }
    }
    (prefix_len, subseq_len)
}

fn build_suffix_index(
    layout: &BTreeMap<OccurrenceId, LayoutBox>,
) -> BTreeMap<&str, Vec<&OccurrenceId>> {
    let mut index: BTreeMap<&str, Vec<&OccurrenceId>> = BTreeMap::new();
    for occ in layout.keys() {
        if let Some((parent_path, tail)) = occ.as_str().rsplit_once('/')
            && !parent_path.is_empty()
            && !tail.is_empty()
        {
            index.entry(tail).or_default().push(occ);
        }
    }
    index
}

fn find_best_suffix_occ<'a>(
    target_id: &str,
    ancestor_segments: &[&str],
    suffix_index: &BTreeMap<&str, Vec<&'a OccurrenceId>>,
) -> Option<&'a OccurrenceId> {
    let candidates = suffix_index.get(target_id)?;
    let mut best: Option<((usize, usize), &'a OccurrenceId)> = None;
    for &occ in candidates {
        let Some((parent_path, _)) = occ.as_str().rsplit_once('/') else {
            continue;
        };
        if parent_path.is_empty() {
            continue;
        }
        let cand_segments: Vec<&str> = parent_path.split('/').collect();
        let score = prefix_and_subseq_score(ancestor_segments, &cand_segments);
        let replace = match best {
            None => true,
            Some((best_score, _)) => score > best_score,
        };
        if replace {
            best = Some((score, occ));
        }
    }
    best.map(|(_, occ)| occ)
}

fn resolve_initial_parent_occ(
    doc: &AkDesignDocument,
    root_id: &NodeId,
    layout: &BTreeMap<OccurrenceId, LayoutBox>,
    suffix_index: &BTreeMap<&str, Vec<&OccurrenceId>>,
    max_ast_depth: usize,
) -> DesignResult<Option<OccurrenceId>> {
    let mut chain: Vec<&NodeId> = Vec::new();
    let mut seen: BTreeSet<&NodeId> = BTreeSet::new();
    seen.insert(root_id);

    let mut current = doc.nodes.get(root_id).and_then(|n| n.parent.as_ref());
    while let Some(parent_id) = current {
        if !doc.nodes.contains_key(parent_id) {
            break;
        }
        if !seen.insert(parent_id) {
            return Err(DesignError::Validation(format!(
                "cycle detected while resolving occurrence path for `{root_id}` at `{parent_id}`"
            )));
        }
        if chain.len() + 1 > max_ast_depth {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: (chain.len() + 1) as u64,
                max: max_ast_depth as u64,
            });
        }
        chain.push(parent_id);
        current = doc.nodes.get(parent_id).and_then(|n| n.parent.as_ref());
    }

    let ancestors_top_down: Vec<&str> = chain.into_iter().rev().map(NodeId::as_str).collect();
    let mut direct_parent_occ: Option<OccurrenceId> = None;
    for ancestor in &ancestors_top_down {
        direct_parent_occ = Some(match direct_parent_occ {
            Some(parent) => parent.child(ancestor),
            None => OccurrenceId::new(*ancestor),
        });
    }

    let direct_occ = match &direct_parent_occ {
        Some(parent) => parent.child(root_id.as_str()),
        None => OccurrenceId::new(root_id.as_str()),
    };
    if layout.contains_key(&direct_occ) {
        return Ok(direct_parent_occ);
    }

    if let Some(matched_occ) =
        find_best_suffix_occ(root_id.as_str(), &ancestors_top_down, suffix_index)
        && let Some((parent_path, _)) = matched_occ.as_str().rsplit_once('/')
        && !parent_path.is_empty()
    {
        return Ok(Some(OccurrenceId::new(parent_path)));
    }

    Ok(direct_parent_occ)
}

fn resolve_geometry(
    node: &NodeRecord,
    occ_id: &OccurrenceId,
    layout: &BTreeMap<OccurrenceId, LayoutBox>,
    suffix_index: &BTreeMap<&str, Vec<&OccurrenceId>>,
    allow_suffix_fallback: bool,
) -> (f32, f32, f32, f32) {
    if let Some(bx) = layout.get(occ_id) {
        return (bx.x, bx.y, bx.width, bx.height);
    }
    if allow_suffix_fallback {
        let ancestor_segments: Vec<&str> = match occ_id.as_str().rsplit_once('/') {
            Some((parent_path, _)) if !parent_path.is_empty() => parent_path.split('/').collect(),
            _ => Vec::new(),
        };
        if let Some(matched_occ) =
            find_best_suffix_occ(node.id.as_str(), &ancestor_segments, suffix_index)
            && let Some(bx) = layout.get(matched_occ)
        {
            return (bx.x, bx.y, bx.width, bx.height);
        }
        if let Some(bx) = layout.get(&OccurrenceId::new(node.id.as_str())) {
            return (bx.x, bx.y, bx.width, bx.height);
        }
    }
    (
        node.transform.m02,
        node.transform.m12,
        node.width,
        node.height,
    )
}

struct XmlEmitCtx<'a> {
    writer: Writer<Cursor<Vec<u8>>>,
    doc: &'a AkDesignDocument,
    layout: &'a BTreeMap<OccurrenceId, LayoutBox>,
    suffix_index: BTreeMap<&'a str, Vec<&'a OccurrenceId>>,
    max_depth: Option<u32>,
    limits: DesignLimits,
    active: BTreeSet<NodeId>,
}

impl<'a> XmlEmitCtx<'a> {
    fn new(
        doc: &'a AkDesignDocument,
        layout: &'a BTreeMap<OccurrenceId, LayoutBox>,
        max_depth: Option<u32>,
        limits: &DesignLimits,
    ) -> Self {
        Self {
            writer: Writer::new_with_indent(Cursor::new(Vec::new()), b' ', 2),
            doc,
            layout,
            suffix_index: build_suffix_index(layout),
            max_depth,
            limits: limits.clamped_to_hard_ceilings(),
            active: BTreeSet::new(),
        }
    }

    fn write_node_start(
        &mut self,
        node: &NodeRecord,
        display_id: &str,
        geom: (f32, f32, f32, f32),
        is_empty: bool,
    ) -> DesignResult<&'static str> {
        let (x, y, w, h) = geom;
        let attr_id = sanitize_xml_attr(display_id);
        let attr_name = sanitize_xml_attr(&node.name);
        let x_str = format_coord(x);
        let y_str = format_coord(y);
        let w_str = format_coord(w);
        let h_str = format_coord(h);

        let tag = node_kind_tag(node.kind);
        let mut elem = BytesStart::new(tag);
        elem.push_attribute(("id", attr_id.as_ref()));
        elem.push_attribute(("name", attr_name.as_ref()));
        elem.push_attribute(("x", x_str.as_str()));
        elem.push_attribute(("y", y_str.as_str()));
        elem.push_attribute(("width", w_str.as_str()));
        elem.push_attribute(("height", h_str.as_str()));
        if !node.visible {
            elem.push_attribute(("visible", "false"));
        }
        let event = if is_empty {
            Event::Empty(elem)
        } else {
            Event::Start(elem)
        };
        self.writer
            .write_event(event)
            .map_err(|err| DesignError::Internal(format!("xml write error: {err}")))?;
        Ok(tag)
    }

    fn write_expanded_node(
        &mut self,
        expanded: &BTreeMap<OccurrenceId, ExpandedInstance>,
        exp_occ: &OccurrenceId,
        parent_occ: Option<&OccurrenceId>,
        depth: u32,
        is_expanded_descendant: bool,
    ) -> DesignResult<()> {
        if depth as usize > self.limits.max_ast_depth {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: u64::from(depth),
                max: self.limits.max_ast_depth as u64,
            });
        }
        let entry = expanded.get(exp_occ).ok_or_else(|| {
            DesignError::NotFound(format!("expanded occurrence `{exp_occ}` not found"))
        })?;
        let full_occ = match parent_occ {
            Some(parent) => parent.child(exp_occ.as_str()),
            None => exp_occ.clone(),
        };
        let node = &entry.effective_node;
        let display_id = if is_expanded_descendant {
            full_occ.as_str()
        } else {
            node.source_id
                .as_ref()
                .map(SourceId::as_str)
                .unwrap_or_else(|| node.id.as_str())
        };
        let geom = resolve_geometry(
            node,
            &full_occ,
            self.layout,
            &self.suffix_index,
            !is_expanded_descendant,
        );

        let can_descend = self.max_depth.is_none_or(|limit| depth < limit);
        if !can_descend || entry.children.is_empty() {
            self.write_node_start(node, display_id, geom, true)?;
        } else {
            let tag = self.write_node_start(node, display_id, geom, false)?;
            for child_occ in &entry.children {
                self.write_expanded_node(
                    expanded,
                    child_occ,
                    parent_occ,
                    depth.saturating_add(1),
                    true,
                )?;
            }
            self.writer
                .write_event(Event::End(BytesEnd::new(tag)))
                .map_err(|err| DesignError::Internal(format!("xml write error: {err}")))?;
        }
        Ok(())
    }

    fn write_node(
        &mut self,
        node_id: &NodeId,
        parent_occ: Option<&OccurrenceId>,
        depth: u32,
    ) -> DesignResult<()> {
        if depth as usize > self.limits.max_ast_depth {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: u64::from(depth),
                max: self.limits.max_ast_depth as u64,
            });
        }
        if !self.active.insert(node_id.clone()) {
            return Err(DesignError::Validation(format!(
                "cycle detected while emitting metadata XML at node `{node_id}`"
            )));
        }
        let Some(node) = self.doc.nodes.get(node_id) else {
            self.active.remove(node_id);
            return Err(DesignError::NotFound(format!("node `{node_id}` not found")));
        };

        if node.kind == NodeKind::Instance && node.component_id.is_some() {
            let res =
                expand_subtree_with_limits(self.doc, node_id, &self.limits).and_then(|expanded| {
                    let root_exp_occ = OccurrenceId::new(node.id.as_str());
                    self.write_expanded_node(&expanded, &root_exp_occ, parent_occ, depth, false)
                });
            self.active.remove(node_id);
            return res;
        }

        let display_id = node
            .source_id
            .as_ref()
            .map(SourceId::as_str)
            .unwrap_or_else(|| node.id.as_str());
        let occ_id = match parent_occ {
            Some(parent) => parent.child(node.id.as_str()),
            None => OccurrenceId::new(node.id.as_str()),
        };
        let geom = resolve_geometry(node, &occ_id, self.layout, &self.suffix_index, true);

        let can_descend = self.max_depth.is_none_or(|limit| depth < limit);
        let res = if !can_descend || node.children.is_empty() {
            self.write_node_start(node, display_id, geom, true)
                .map(|_| ())
        } else {
            self.write_node_start(node, display_id, geom, false)
                .and_then(|tag| {
                    for child_id in &node.children {
                        self.write_node(child_id, Some(&occ_id), depth.saturating_add(1))?;
                    }
                    self.writer
                        .write_event(Event::End(BytesEnd::new(tag)))
                        .map_err(|err| DesignError::Internal(format!("xml write error: {err}")))
                })
        };

        self.active.remove(node_id);
        res
    }

    fn write_page(&mut self, page: &PageMeta, depth: u32) -> DesignResult<()> {
        let attr_id = sanitize_xml_attr(page.id.as_str());
        let attr_name = sanitize_xml_attr(&page.name);
        let mut elem = BytesStart::new("page");
        elem.push_attribute(("id", attr_id.as_ref()));
        elem.push_attribute(("name", attr_name.as_ref()));

        let can_descend = self.max_depth.is_none_or(|limit| depth < limit);
        if !can_descend || page.root_children.is_empty() {
            self.writer
                .write_event(Event::Empty(elem))
                .map_err(|err| DesignError::Internal(format!("xml write error: {err}")))?;
        } else {
            self.writer
                .write_event(Event::Start(elem))
                .map_err(|err| DesignError::Internal(format!("xml write error: {err}")))?;
            for child_id in &page.root_children {
                self.write_node(child_id, None, depth.saturating_add(1))?;
            }
            self.writer
                .write_event(Event::End(BytesEnd::new("page")))
                .map_err(|err| DesignError::Internal(format!("xml write error: {err}")))?;
        }
        Ok(())
    }

    fn finish(self) -> DesignResult<String> {
        let bytes = self.writer.into_inner().into_inner();
        String::from_utf8(bytes)
            .map_err(|err| DesignError::Internal(format!("xml utf8 error: {err}")))
    }
}

/// Emits Figma-compatible lightweight XML outline for `get_metadata`.
///
/// When `root_node` is `Some(id)`, emits the subtree rooted at that node or page (depth 0).
/// When `root_node` is `None`, emits `<document>` wrapping each `<page>` and its root children.
pub fn emit_metadata_xml(
    doc: &AkDesignDocument,
    layout: &BTreeMap<OccurrenceId, LayoutBox>,
    root_node: Option<&NodeId>,
    max_depth: Option<u32>,
) -> DesignResult<String> {
    emit_metadata_xml_with_limits(doc, layout, root_node, max_depth, &DesignLimits::default())
}

pub fn emit_metadata_xml_with_limits(
    doc: &AkDesignDocument,
    layout: &BTreeMap<OccurrenceId, LayoutBox>,
    root_node: Option<&NodeId>,
    max_depth: Option<u32>,
    limits: &DesignLimits,
) -> DesignResult<String> {
    let mut ctx = XmlEmitCtx::new(doc, layout, max_depth, limits);

    if let Some(root_id) = root_node {
        if doc.nodes.contains_key(root_id) {
            let parent_occ = resolve_initial_parent_occ(
                doc,
                root_id,
                ctx.layout,
                &ctx.suffix_index,
                ctx.limits.max_ast_depth,
            )?;
            ctx.write_node(root_id, parent_occ.as_ref(), 0)?;
        } else if let Some(page) = doc.pages.iter().find(|p| &p.id == root_id) {
            ctx.write_page(page, 0)?;
        } else {
            return Err(DesignError::NotFound(format!(
                "root node or page `{root_id}` not found"
            )));
        }
    } else {
        let doc_name = sanitize_xml_attr(&doc.name);
        let mut doc_elem = BytesStart::new("document");
        doc_elem.push_attribute(("name", doc_name.as_ref()));
        let can_descend = max_depth.is_none_or(|limit| limit > 0);
        if !can_descend || doc.pages.is_empty() {
            ctx.writer
                .write_event(Event::Empty(doc_elem))
                .map_err(|err| DesignError::Internal(format!("xml write error: {err}")))?;
        } else {
            ctx.writer
                .write_event(Event::Start(doc_elem))
                .map_err(|err| DesignError::Internal(format!("xml write error: {err}")))?;
            for page in &doc.pages {
                ctx.write_page(page, 1)?;
            }
            ctx.writer
                .write_event(Event::End(BytesEnd::new("document")))
                .map_err(|err| DesignError::Internal(format!("xml write error: {err}")))?;
        }
    }

    ctx.finish()
}
