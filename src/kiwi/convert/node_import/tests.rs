use super::*;
use crate::fixtures::KIWI_SCHEMA_BIN;
use crate::ir::AkDesignDocument;
use crate::kiwi::convert::utf::{guid_to_kiwi, vector_to_kiwi};
use crate::kiwi::convert::{FigImportSource, import_fig, import_fig_for_render};
use crate::kiwi::render_scan::RenderScope;
use crate::kiwi::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, encode_fig_container, encode_message,
    try_default_fig_schema,
};
use crate::limits::DesignLimits;

/// The triangle that every blob of the fixtures holds.
const TRIANGLE: &str = "M 0 0 L 9 0 L 9 9 Z";

type Fields = Vec<(&'static str, KiwiValue)>;

fn obj(fields: Fields) -> KiwiValue {
    KiwiValue::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn outline(rule: &str, blob: u32) -> KiwiValue {
    KiwiValue::Array(vec![obj(vec![
        ("windingRule", KiwiValue::enum_named(rule)),
        ("commandsBlob", KiwiValue::Uint(blob)),
    ])])
}

/// A page with one node `1:10+i` per entry of `nodes`, and three blobs.
fn fig(nodes: Vec<(&str, Fields)>) -> Vec<u8> {
    let record = |id: u32, parent: Option<u32>, node_type: &str, extra: Fields| {
        let mut fields = vec![
            ("guid", guid_to_kiwi(WireGuid::new(1, id))),
            ("phase", KiwiValue::enum_named("CREATED")),
            ("type", KiwiValue::enum_named(node_type)),
            ("name", KiwiValue::String(format!("n{id}"))),
        ];
        if let Some(parent) = parent {
            let position = KiwiValue::String(format!("{id:06}"));
            let guid = guid_to_kiwi(WireGuid::new(1, parent));
            let index = obj(vec![("guid", guid), ("position", position)]);
            fields.push(("parentIndex", index));
        }
        fields.extend(extra);
        obj(fields)
    };
    let mut records = vec![
        record(0, None, "DOCUMENT", vec![]),
        record(1, Some(0), "CANVAS", vec![]),
    ];
    for (id, (node_type, mut extra)) in (10..).zip(nodes) {
        extra.push(("size", vector_to_kiwi(9.0, 9.0)));
        records.push(record(id, Some(1), node_type, extra));
    }
    let mut commands = Vec::new();
    for (op, x, y) in [(1_u8, 0.0_f32, 0.0_f32), (2, 9.0, 0.0), (2, 9.0, 9.0)] {
        commands.push(op);
        commands.extend(x.to_le_bytes());
        commands.extend(y.to_le_bytes());
    }
    commands.push(0);
    let blob = obj(vec![("bytes", KiwiValue::Bytes(commands))]);
    let message = obj(vec![
        ("type", KiwiValue::enum_named("NODE_CHANGES")),
        ("nodeChanges", KiwiValue::Array(records)),
        ("blobs", KiwiValue::Array(vec![blob; 3])),
    ]);
    let schema = try_default_fig_schema().expect("schema");
    let data = encode_message(schema, "Message", &message).expect("message");
    let kind = FigContainerKind::Design;
    encode_fig_container(kind, FIG_KIWI_DEFAULT_VERSION, KIWI_SCHEMA_BIN, &data).expect("fig")
}

/// The document of a render-only import, and the bytes it keeps charged.
fn render_only(bytes: &[u8]) -> (AkDesignDocument, usize) {
    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
    let source = FigImportSource::Bytes(bytes);
    let (doc, _assets) = import_fig_for_render(source, RenderScope::Document, &budget, &limits)
        .expect("render-only import");
    let retained = budget.current_bytes();
    (doc.clone(), retained)
}

fn vector_of<'a>(doc: &'a AkDesignDocument, name: &str) -> Option<&'a VectorData> {
    let node = doc.nodes.values().find(|node| node.name == name);
    node.expect("node").vector.as_ref()
}

#[test]
fn plain_shapes_keep_no_outline_in_a_render_only_import() {
    const COUNT: usize = 1_000;
    let fixture = |with_outlines: bool| {
        let mut extra = vec![("cornerRadius", KiwiValue::Float(2.0))];
        if with_outlines {
            extra.push(("fillGeometry", outline("NONZERO", 0)));
            extra.push(("strokeGeometry", outline("NONZERO", 1)));
        }
        fig(vec![("ROUNDED_RECTANGLE", extra); COUNT])
    };
    let bytes = fixture(true);
    let (doc, retained) = render_only(&bytes);
    assert!(doc.nodes.values().filter(|n| n.width == 9.0).count() == COUNT);
    assert!(doc.nodes.values().all(|node| node.vector.is_none()));
    let (_, bare) = render_only(&fixture(false));
    assert!(
        retained <= bare + 8 * COUNT,
        "{retained} bytes with outlines, {bare} without"
    );

    let (editable, _) = import_fig(&bytes).expect("import");
    let vector = vector_of(&editable, "n10").expect("editable outline");
    assert_eq!(vector.path_commands, [TRIANGLE]);
    assert_eq!(vector.baked_stroke_paths, [TRIANGLE]);
    assert_eq!(vector.fill_geometry_blobs, [0]);
    assert_eq!(vector.stroke_geometry_blobs, [1]);
}

#[test]
fn dashes_and_smooth_corners_keep_their_blobs_and_rules_but_no_path_strings() {
    let dashed = |fill_rule: &str, stroke_rule: &str| {
        vec![
            ("fillGeometry", outline(fill_rule, 0)),
            ("strokeGeometry", outline(stroke_rule, 2)),
            (
                "dashPattern",
                KiwiValue::Array(vec![KiwiValue::Float(4.0); 2]),
            ),
        ]
    };
    let smooth = |radius| {
        vec![
            ("fillGeometry", outline("NONZERO", 0)),
            ("strokeGeometry", outline("NONZERO", 2)),
            ("cornerSmoothing", KiwiValue::Float(0.6)),
            ("cornerRadius", KiwiValue::Float(radius)),
        ]
    };
    let bytes = fig(vec![
        ("FRAME", dashed("NONZERO", "NONZERO")),
        ("ELLIPSE", dashed("NONZERO", "ODD")),
        ("VECTOR", dashed("NONZERO", "ODD")),
        ("ELLIPSE", vec![("fillGeometry", outline("ODD", 0))]),
        ("FRAME", smooth(2.0)),
        ("FRAME", smooth(0.0)),
    ]);
    let (doc, _) = render_only(&bytes);
    for (name, rule) in [("n10", "NONZERO"), ("n11", "ODD"), ("n14", "NONZERO")] {
        let want = VectorData {
            baked_stroke_windings: vec![rule.to_owned()],
            stroke_geometry_blobs: vec![2],
            ..VectorData::default()
        };
        assert_eq!(vector_of(&doc, name), Some(&want), "{name}");
    }
    let store = &doc.preserved.as_ref().expect("preserved").wire_store;
    let message = store.render_only.as_ref().expect("render-only message");
    assert!(message.blob_payload(store.blob_slices[2]).is_ok());

    let (editable, _) = import_fig(&bytes).expect("import");
    let frame = vector_of(&editable, "n10").expect("editable dashes");
    assert_eq!(frame.baked_stroke_paths, [TRIANGLE]);
    assert_eq!(vector_of(&doc, "n12"), vector_of(&editable, "n12"));
    let odd = VectorData {
        winding_rule: Some("ODD".to_owned()),
        ..VectorData::default()
    };
    assert_eq!(vector_of(&doc, "n13"), Some(&odd));
    assert_eq!(vector_of(&doc, "n15"), None, "square corners");
}

#[test]
fn an_unpainted_layer_keeps_its_stroke_geometry_in_a_render_only_import() {
    let dashes = || KiwiValue::Array([10.0, 5.0].map(KiwiValue::Float).to_vec());
    let stated = || {
        vec![
            ("strokeWeight", KiwiValue::Float(2.0)),
            ("strokeAlign", KiwiValue::enum_named("OUTSIDE")),
            ("strokeCap", KiwiValue::enum_named("ROUND")),
            ("strokeJoin", KiwiValue::enum_named("BEVEL")),
            ("miterLimit", KiwiValue::Float(8.0)),
            ("dashPattern", dashes()),
        ]
    };
    let mut painted = stated();
    let paint = obj(vec![("type", KiwiValue::enum_named("SOLID"))]);
    painted.push(("strokePaints", KiwiValue::Array(vec![paint])));
    let usual = vec![
        ("strokeWeight", KiwiValue::Float(1.0)),
        ("strokeAlign", KiwiValue::enum_named("INSIDE")),
    ];
    let bytes = fig(vec![
        ("FRAME", stated()),
        ("FRAME", painted),
        ("FRAME", usual),
        ("FRAME", vec![]),
    ]);
    let (doc, _) = render_only(&bytes);
    let node = |doc: &AkDesignDocument, name: &str| -> NodeRecord {
        let mut nodes = doc.nodes.values();
        nodes.find(|node| node.name == name).expect("node").clone()
    };

    let unpainted = node(&doc, "n10");
    assert!(
        unpainted.strokes.is_empty(),
        "no stroke stands in for the paint"
    );
    let style = unpainted.unpainted_stroke_style.expect("geometry");
    let with_paint = node(&doc, "n11");
    assert_eq!(with_paint.unpainted_stroke_style, None);
    let [stroke] = with_paint.strokes.as_slice() else {
        panic!("one stroke: {:?}", with_paint.strokes);
    };
    assert_eq!(style.dash_pattern, [10.0, 5.0]);
    assert_eq!(style.to_stroke(stroke.paint.clone()), *stroke);
    for name in ["n12", "n13"] {
        assert_eq!(node(&doc, name).unpainted_stroke_style, None, "{name}");
    }

    let (editable, _) = import_fig(&bytes).expect("import");
    assert_eq!(node(&editable, "n10").unpainted_stroke_style, None);
}
