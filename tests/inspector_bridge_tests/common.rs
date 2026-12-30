use std::collections::BTreeMap;

use akort_design::inspector_bridge::validate_inspector_v1_json;
use akort_design::ir::{
    AkDesignDocument, ColorRgba, LayoutBox, NodeId, NodeKind, NodeRecord, PageMeta, Paint,
    PaintKind, SourceId,
};
use serde_json::Value;

pub(crate) fn solid_paint(
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    opacity: f32,
    token_ref: Option<&str>,
) -> Paint {
    Paint {
        visible: true,
        opacity,
        kind: PaintKind::Solid {
            color: ColorRgba::new(r, g, b, a),
            token_ref: token_ref.map(str::to_owned),
        },
        ..Paint::default()
    }
}

pub(crate) fn layout_box(x: f32, y: f32, width: f32, height: f32) -> LayoutBox {
    LayoutBox {
        x,
        y,
        width,
        height,
        render_x: x,
        render_y: y,
        render_width: width,
        render_height: height,
    }
}

pub(crate) fn make_artboard(id: &str, name: &str, width: f32, height: f32) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        source_id: Some(SourceId::new_unchecked(id)),
        kind: NodeKind::Frame,
        is_artboard: true,
        name: name.to_owned(),
        width,
        height,
        ..NodeRecord::default()
    }
}

pub(crate) fn make_doc_with_page(
    name: &str,
    roots: Vec<NodeId>,
    nodes: Vec<NodeRecord>,
) -> AkDesignDocument {
    let mut map = BTreeMap::new();
    for node in nodes {
        map.insert(node.id.clone(), node);
    }
    AkDesignDocument {
        name: name.to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: roots,
        }],
        nodes: map,
        ..AkDesignDocument::default()
    }
}

pub(crate) fn assert_invalid(value: Value) {
    let bytes = serde_json::to_vec(&value).expect("serialize");
    assert!(
        validate_inspector_v1_json(&bytes).is_err(),
        "expected validation failure for: {value}"
    );
}
