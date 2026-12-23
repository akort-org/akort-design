//! What an import takes from plain shapes: independent corner and border flags, and their stored outlines.
//!
//! The bytes and outlines that a render-only import keeps are tested next to `project_node_record_from_nc`,
//! because that import is private to the crate.
use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::{AkDesignDocument, CornerRadii, NodeRecord, StrokeWeights};
use akort_design::kiwi::{KiwiValue, import_fig};
use tempfile::TempDir;

use crate::preserved_roundtrip::{encode_test_fig, kv_obj, mk_nc, mk_pi, mk_sz};

const CORNER_FLAG: &str = "rectangleCornerRadiiIndependent";
const BORDER_FLAG: &str = "borderStrokeWeightsIndependent";
const RADII: [(&str, f32); 5] = [
    ("cornerRadius", 6.0),
    ("rectangleTopLeftCornerRadius", 20.0),
    ("rectangleTopRightCornerRadius", 1.0),
    ("rectangleBottomRightCornerRadius", 2.0),
    ("rectangleBottomLeftCornerRadius", 3.0),
];
const BORDERS: [(&str, f32); 5] = [
    ("strokeWeight", 5.0),
    ("borderTopWeight", 1.0),
    ("borderRightWeight", 2.0),
    ("borderBottomWeight", 3.0),
    ("borderLeftWeight", 4.0),
];

fn floats(fields: &[(&'static str, f32)]) -> Vec<(&'static str, KiwiValue)> {
    let fields = fields.iter();
    fields.map(|&(k, v)| (k, KiwiValue::Float(v))).collect()
}

fn flagged(
    flag: &'static str,
    fields: &[(&'static str, f32)],
    value: Option<bool>,
) -> Vec<(&'static str, KiwiValue)> {
    let mut out = floats(fields);
    out.extend(value.map(|value| (flag, KiwiValue::Bool(value))));
    out
}

fn solid(r: f32, g: f32, b: f32) -> KiwiValue {
    let color = [("r", r), ("g", g), ("b", b), ("a", 1.0)].map(|(k, v)| (k, KiwiValue::Float(v)));
    KiwiValue::Array(vec![kv_obj([
        ("type", KiwiValue::enum_named("SOLID")),
        ("color", kv_obj(color)),
        ("opacity", KiwiValue::Float(1.0)),
    ])])
}

/// A page with one 40 x 40 rectangle per entry, named by it.
fn rectangles(shapes: Vec<(&str, Vec<(&str, KiwiValue)>)>, blobs: Vec<Vec<u8>>) -> Vec<u8> {
    let page = vec![("parentIndex", mk_pi(0, 0, "!"))];
    let mut records = vec![
        mk_nc(0, 0, "DOCUMENT", "Document", vec![]),
        mk_nc(1, 1, "CANVAS", "Page 1", page),
    ];
    for (id, (name, mut extra)) in (10_u32..).zip(shapes) {
        extra.push(("parentIndex", mk_pi(1, 1, &format!("{id:06}"))));
        extra.push(("size", mk_sz(40.0, 40.0)));
        records.push(mk_nc(1, id, "ROUNDED_RECTANGLE", name, extra));
    }
    encode_test_fig(records, blobs)
}

fn node<'a>(doc: &'a AkDesignDocument, name: &str) -> &'a NodeRecord {
    let found = doc.nodes.values().find(|node| node.name == name);
    found.expect("imported rectangle")
}

#[test]
fn corner_and_border_fields_count_only_with_their_flag() {
    let fig = rectangles(
        vec![
            ("corners on", flagged(CORNER_FLAG, &RADII, Some(true))),
            ("corners off", flagged(CORNER_FLAG, &RADII, Some(false))),
            ("corners unset", flagged(CORNER_FLAG, &RADII, None)),
            ("no uniform radius", flagged(CORNER_FLAG, &RADII[1..], None)),
            ("borders on", flagged(BORDER_FLAG, &BORDERS, Some(true))),
            ("borders off", flagged(BORDER_FLAG, &BORDERS, Some(false))),
            ("borders unset", flagged(BORDER_FLAG, &BORDERS, None)),
        ],
        vec![],
    );
    let (doc, _) = import_fig(&fig).expect("import");
    let radii = |name| node(&doc, name).corner_radii;
    let independent = CornerRadii {
        top_left: 20.0,
        top_right: 1.0,
        bottom_right: 2.0,
        bottom_left: 3.0,
    };
    assert_eq!(radii("corners on"), independent);
    assert_eq!(radii("corners off"), CornerRadii::uniform(6.0));
    assert_eq!(radii("corners unset"), CornerRadii::uniform(6.0));
    assert_eq!(radii("no uniform radius"), CornerRadii::default());

    let weights = |name| node(&doc, name).stroke_weights;
    let independent = StrokeWeights {
        top: 1.0,
        right: 2.0,
        bottom: 3.0,
        left: 4.0,
    };
    assert_eq!(weights("borders on"), Some(independent));
    assert_eq!(weights("borders off"), None);
    assert_eq!(weights("borders unset"), None);
}

#[test]
fn a_rendered_file_ignores_corners_without_the_flag() {
    let shape = |independent: bool| {
        let mut fields = floats(&RADII[1..]);
        let flag = KiwiValue::Bool(independent);
        fields.push((CORNER_FLAG, flag));
        fields.push(("fillPaints", solid(1.0, 0.0, 0.0)));
        fields
    };
    let fig = rectangles(
        vec![("square", shape(false)), ("round", shape(true))],
        vec![],
    );
    let (doc, _) = import_fig(&fig).expect("import");
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("shapes.fig"), &fig).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let request = RenderRequest::default();
    let session = engine
        .open_render_session("shapes.fig", None, &request, false)
        .expect("session");
    let corner_is_red = |name: &str| {
        let id = node(&doc, name).id.as_str();
        let output = session.render(Some(id)).expect("render").output;
        output.image.pixels[..4] == [255, 0, 0, 255]
    };
    assert!(corner_is_red("square"));
    assert!(!corner_is_red("round"));
}

#[test]
fn an_editable_import_keeps_every_stored_outline_of_a_plain_shape() {
    let mut blob = vec![1_u8];
    blob.extend([0.0_f32, 0.0].map(f32::to_le_bytes).concat());
    blob.push(2);
    blob.extend([40.0_f32, 40.0].map(f32::to_le_bytes).concat());
    let outline = |index| {
        KiwiValue::Array(vec![kv_obj([
            ("windingRule", KiwiValue::enum_named("NONZERO")),
            ("commandsBlob", KiwiValue::Uint(index)),
        ])])
    };
    let dashes = KiwiValue::Array(vec![KiwiValue::Float(4.0); 2]);
    let fields = vec![
        ("fillGeometry", outline(0)),
        ("strokeGeometry", outline(1)),
        ("strokePaints", solid(0.0, 0.0, 1.0)),
        ("dashPattern", dashes),
    ];
    let fig = rectangles(vec![("dashed", fields)], vec![blob.clone(), blob]);
    let (doc, _) = import_fig(&fig).expect("import");
    let vector = node(&doc, "dashed").vector.as_ref().expect("outlines");
    assert_eq!(vector.winding_rule.as_deref(), Some("NONZERO"));
    assert_eq!(vector.path_commands, ["M 0 0 L 40 40"]);
    assert_eq!(vector.baked_stroke_paths, ["M 0 0 L 40 40"]);
    assert_eq!(vector.fill_geometry_blobs, [0]);
    assert_eq!(vector.stroke_geometry_blobs, [1]);
}
