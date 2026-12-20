use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;

use quick_xml::Writer;
use quick_xml::events::{BytesEnd, BytesStart, Event};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, LayoutBox, NodeId, NodeKind, NodeRecord, OccurrenceId, PageMeta, SourceId,
    normalize_f32,
};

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

fn resolve_geometry(
    node: &NodeRecord,
    occ_id: &OccurrenceId,
    layout: &BTreeMap<OccurrenceId, LayoutBox>,
) -> (f32, f32, f32, f32) {
    if let Some(bx) = layout
        .get(occ_id)
        .or_else(|| layout.get(&OccurrenceId::new(node.id.as_str())))
    {
        return (bx.x, bx.y, bx.width, bx.height);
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
    max_depth: Option<u32>,
    active: BTreeSet<NodeId>,
}

impl<'a> XmlEmitCtx<'a> {
    fn new(
        doc: &'a AkDesignDocument,
        layout: &'a BTreeMap<OccurrenceId, LayoutBox>,
        max_depth: Option<u32>,
    ) -> Self {
        Self {
            writer: Writer::new_with_indent(Cursor::new(Vec::new()), b' ', 2),
            doc,
            layout,
            max_depth,
            active: BTreeSet::new(),
        }
    }

    fn write_node(
        &mut self,
        node_id: &NodeId,
        parent_occ: Option<&OccurrenceId>,
        depth: u32,
    ) -> DesignResult<()> {
        if !self.active.insert(node_id.clone()) {
            return Err(DesignError::Validation(format!(
                "cycle detected while emitting metadata XML at node `{node_id}`"
            )));
        }
        let node = self
            .doc
            .nodes
            .get(node_id)
            .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;

        let display_id = node
            .source_id
            .as_ref()
            .map(SourceId::as_str)
            .unwrap_or_else(|| node.id.as_str());
        let occ_id = match parent_occ {
            Some(parent) => parent.child(display_id),
            None => OccurrenceId::new(display_id),
        };
        let (x, y, w, h) = resolve_geometry(node, &occ_id, self.layout);

        let x_str = format_coord(x);
        let y_str = format_coord(y);
        let w_str = format_coord(w);
        let h_str = format_coord(h);

        let tag = node_kind_tag(node.kind);
        let mut elem = BytesStart::new(tag);
        elem.push_attribute(("id", display_id));
        elem.push_attribute(("name", node.name.as_str()));
        elem.push_attribute(("x", x_str.as_str()));
        elem.push_attribute(("y", y_str.as_str()));
        elem.push_attribute(("width", w_str.as_str()));
        elem.push_attribute(("height", h_str.as_str()));
        if !node.visible {
            elem.push_attribute(("visible", "false"));
        }

        let can_descend = self.max_depth.is_none_or(|limit| depth < limit);
        if !can_descend || node.children.is_empty() {
            self.writer
                .write_event(Event::Empty(elem))
                .map_err(|err| DesignError::Internal(format!("xml write error: {err}")))?;
        } else {
            self.writer
                .write_event(Event::Start(elem))
                .map_err(|err| DesignError::Internal(format!("xml write error: {err}")))?;
            for child_id in &node.children {
                self.write_node(child_id, Some(&occ_id), depth.saturating_add(1))?;
            }
            self.writer
                .write_event(Event::End(BytesEnd::new(tag)))
                .map_err(|err| DesignError::Internal(format!("xml write error: {err}")))?;
        }

        self.active.remove(node_id);
        Ok(())
    }

    fn write_page(&mut self, page: &PageMeta, depth: u32) -> DesignResult<()> {
        let mut elem = BytesStart::new("page");
        elem.push_attribute(("id", page.id.as_str()));
        elem.push_attribute(("name", page.name.as_str()));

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
    let mut ctx = XmlEmitCtx::new(doc, layout, max_depth);

    if let Some(root_id) = root_node {
        if doc.nodes.contains_key(root_id) {
            ctx.write_node(root_id, None, 0)?;
        } else if let Some(page) = doc.pages.iter().find(|p| &p.id == root_id) {
            ctx.write_page(page, 0)?;
        } else {
            return Err(DesignError::NotFound(format!(
                "root node or page `{root_id}` not found"
            )));
        }
    } else {
        let mut doc_elem = BytesStart::new("document");
        doc_elem.push_attribute(("name", doc.name.as_str()));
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
