//! Style authority: which document owns shared style values and how style references resolve.

use std::collections::BTreeMap;

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::fixtures::KIWI_SCHEMA_BIN;
use akort_design::ir::{
    AkDesignDocument, ColorRgba, ExpandedInstance, NodeId, NodeKind, NodeRecord, OccurrenceId,
    Paint, PaintKind, ResolvedView, SharedStyle, SharedStyleKind, Stroke, VariableType,
    VariableValue, WireGuid,
};
use akort_design::kiwi::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiValue as K, encode_fig_container,
    encode_message, try_default_fig_schema,
};
use akort_design::layout::materialize_node_bindings;
use akort_design::variables::resolve_view_bindings;

use crate::common::{hex, make_collection, make_var};

const CACHED: &str = "#fef7ff";
const STALE_TOKEN: &str = "#ff0000";
const STYLE: &str = "#f3edf7";
const WIRE: Option<WireGuid> = Some(WireGuid {
    session_id: 1,
    local_id: 2,
});

fn paint(color: &str, token: Option<&str>) -> Paint {
    Paint {
        kind: PaintKind::Solid {
            color: hex(color),
            token_ref: token.map(str::to_owned),
        },
        ..Paint::default()
    }
}

/// Resolves and materializes `node` against token `Theme.stale`, `Theme.dim` = `dim` and style `Surface`.
fn materialize(node: NodeRecord, dim: f32) -> NodeRecord {
    let color = VariableValue::Color(hex(STALE_TOKEN));
    let theme = make_collection(
        "Theme",
        "light",
        vec![("light", "Light")],
        vec![
            make_var("stale", VariableType::Color, vec![("light", color)], None),
            make_var(
                "dim",
                VariableType::Float,
                vec![("light", VariableValue::Float(dim))],
                None,
            ),
        ],
    );
    let doc = AkDesignDocument {
        collections: BTreeMap::from([theme]),
        styles: BTreeMap::from([(
            "surface".to_owned(),
            SharedStyle {
                name: "Surface".to_owned(),
                kind: SharedStyleKind::Paint,
                paints: vec![paint(STYLE, None)],
                ..SharedStyle::default()
            },
        )]),
        ..AkDesignDocument::default()
    };
    let occ = OccurrenceId::new(node.id.as_str());
    let instance = ExpandedInstance {
        occurrence_id: occ.clone(),
        source_node_id: node.id.clone(),
        component_id: None,
        parent: None,
        children: Vec::new(),
        effective_node: node,
    };
    let instances = BTreeMap::from([(occ.clone(), instance)]);
    let (tokens, bindings) = resolve_view_bindings(&doc, &instances, None).expect("resolve");
    let view = ResolvedView {
        tokens,
        bindings,
        instances,
        ..ResolvedView::default()
    };
    let node = &view.instances[&occ].effective_node;
    materialize_node_bindings(node, &occ, Some(&node.id), &view).into_owned()
}

fn rect(wire_guid: Option<WireGuid>) -> NodeRecord {
    NodeRecord {
        id: NodeId::new("card"),
        kind: NodeKind::Rectangle,
        wire_guid,
        ..NodeRecord::default()
    }
}

fn bind(node: &mut NodeRecord, key: &str, token: &str) {
    let fields = &mut node.variable_bindings.fields;
    fields.insert(key.to_owned(), token.to_owned());
}

fn solid_color(paint: &Paint) -> ColorRgba {
    let PaintKind::Solid { color, .. } = &paint.kind else {
        panic!("not solid: {paint:?}");
    };
    *color
}

#[test]
fn a_style_beats_the_cached_paint_and_its_token_only_on_wire_nodes() {
    for (wire, expected) in [(WIRE, STYLE), (None, STALE_TOKEN)] {
        for (token, key) in [
            (Some("Theme.stale"), None),
            (None, Some("fill")),
            (None, Some("fills[0].color")),
        ] {
            let mut node = rect(wire);
            node.fills = vec![paint(CACHED, token)];
            node.style_refs = BTreeMap::from([("fill".to_owned(), "surface".to_owned())]);
            if let Some(key) = key {
                bind(&mut node, key, "Theme.stale");
            }
            let out = materialize(node, 1.0);
            assert_eq!(out.fills.len(), 1);
            assert_eq!(
                solid_color(&out.fills[0]),
                hex(expected),
                "{wire:?} {token:?} {key:?}"
            );
        }

        let mut node = rect(wire);
        node.strokes = vec![Stroke {
            paint: paint(CACHED, Some("Theme.stale")),
            weight: 3.0,
            ..Stroke::default()
        }];
        node.style_refs = BTreeMap::from([("stroke".to_owned(), "surface".to_owned())]);
        let out = materialize(node, 1.0);
        assert_eq!(out.strokes.len(), 1);
        assert_eq!(solid_color(&out.strokes[0].paint), hex(expected));
        assert_eq!(out.strokes[0].weight, 3.0);
    }
}

#[test]
fn a_style_leaves_the_tokens_of_the_other_slot_alone() {
    let mut node = rect(WIRE);
    node.fills = vec![paint(CACHED, Some("Theme.stale"))];
    node.strokes = vec![Stroke {
        paint: paint(CACHED, Some("Theme.stale")),
        ..Stroke::default()
    }];
    node.style_refs = BTreeMap::from([("fill".to_owned(), "surface".to_owned())]);
    let out = materialize(node.clone(), 1.0);
    assert_eq!(solid_color(&out.fills[0]), hex(STYLE));
    assert_eq!(solid_color(&out.strokes[0].paint), hex(STALE_TOKEN));

    node.style_refs.clear();
    let out = materialize(node, 1.0);
    assert_eq!(solid_color(&out.fills[0]), hex(STALE_TOKEN));
}

#[test]
fn the_key_of_an_opacity_binding_tells_its_unit() {
    for (key, value, expected) in [
        ("opacity_percent", 8.0, 0.08),
        ("opacity_percent", 0.5, 0.005),
        ("opacity_percent", 100.0, 1.0),
        ("opacity_percent", 250.0, 1.0),
        ("opacity_percent", -5.0, 0.0),
        ("opacity", 0.5, 0.5),
        ("opacity", 8.0, 1.0),
        ("OPACITY", 0.5, 0.5),
    ] {
        for wire in [WIRE, None] {
            let mut node = rect(wire);
            bind(&mut node, key, "Theme.dim");
            let out = materialize(node, value);
            assert_eq!(out.opacity, expected, "{key} {wire:?} {value}");
        }
    }
}

const RED: [f32; 3] = [1.0, 0.0, 0.0];
const GREEN: [f32; 3] = [0.0, 1.0, 0.0];
const BLUE: [f32; 3] = [0.0, 0.0, 1.0];
const STYLE_ID: u32 = 50;

fn obj(entries: Vec<(&str, K)>) -> K {
    let entries = entries.into_iter().map(|(k, v)| (k.to_owned(), v));
    K::Object(entries.collect())
}

fn guid(session: u32, local: u32) -> K {
    obj(vec![
        ("sessionID", K::Uint(session)),
        ("localID", K::Uint(local)),
    ])
}

fn fill(rgb: [f32; 3]) -> (&'static str, K) {
    let [r, g, b] = rgb.map(K::Float);
    let color = obj(vec![("r", r), ("g", g), ("b", b), ("a", K::Float(1.0))]);
    let paint = obj(vec![
        ("type", K::enum_named("SOLID")),
        ("color", color),
        ("opacity", K::Float(1.0)),
        ("visible", K::Bool(true)),
    ]);
    ("fillPaints", K::Array(vec![paint]))
}

fn record(id: (u32, u32), parent: Option<(u32, u32)>, ty: &str, extra: Vec<(&str, K)>) -> K {
    let mut fields = vec![
        ("guid", guid(id.0, id.1)),
        ("phase", K::enum_named("CREATED")),
        ("type", K::enum_named(ty)),
        ("name", K::String(format!("Layer {}", id.1))),
    ];
    if let Some((session, local)) = parent {
        let position = K::String(format!("{:06}", id.1));
        let index = obj(vec![("guid", guid(session, local)), ("position", position)]);
        fields.push(("parentIndex", index));
    }
    fields.extend(extra);
    obj(fields)
}

/// A blue text whose second half is a run described by `row`, next to a green fill style.
fn text_fig(row: Vec<(&str, K)>) -> Vec<u8> {
    let mut entry = vec![("styleID", K::Uint(1))];
    entry.extend(row);
    let ids = [0, 0, 1, 1].map(K::Uint).to_vec();
    let text_data = obj(vec![
        ("characters", K::String("HHHH".to_owned())),
        ("characterStyleIDs", K::Array(ids)),
        ("styleOverrideTable", K::Array(vec![obj(entry)])),
    ]);
    let font = obj(vec![
        ("family", K::String("Inter".to_owned())),
        ("style", K::String("Regular".to_owned())),
        ("postscript", K::String(String::new())),
    ]);
    let size = obj(vec![("x", K::Float(200.0)), ("y", K::Float(60.0))]);
    let label = vec![
        ("size", size),
        ("fontName", font),
        ("fontSize", K::Float(40.0)),
        ("textData", text_data),
        fill(BLUE),
    ];
    let style = vec![("styleType", K::enum_named("FILL")), fill(GREEN)];
    let page = Some((1, 1));
    let message = obj(vec![
        ("type", K::enum_named("NODE_CHANGES")),
        ("sessionID", K::Uint(0)),
        ("ackID", K::Uint(0)),
        (
            "nodeChanges",
            K::Array(vec![
                record((0, 0), None, "DOCUMENT", vec![]),
                record((1, 1), Some((0, 0)), "CANVAS", vec![]),
                record((1, STYLE_ID), page, "RECTANGLE", style),
                record((1, 10), page, "TEXT", label),
            ]),
        ),
    ]);
    let schema = try_default_fig_schema().expect("schema");
    let data = encode_message(schema, "Message", &message).expect("encode message");
    encode_fig_container(
        FigContainerKind::Design,
        FIG_KIWI_DEFAULT_VERSION,
        KIWI_SCHEMA_BIN,
        &data,
    )
    .expect("encode container")
}

/// Which of red, green and blue the rendered text shows at full strength.
fn painted(row: Vec<(&str, K)>) -> [bool; 3] {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("in.fig"), text_fig(row)).expect("write fig");
    let result = DesignEngine::new(dir.path())
        .expect("engine")
        .render_direct("in.fig", Some("1:10"), &RenderRequest::default())
        .expect("render");
    let pixels = &result.output.image.pixels;
    [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]]
        .map(|color| pixels.as_chunks::<4>().0.contains(&color))
}

#[test]
fn a_text_run_without_paint_takes_the_paint_of_its_fill_style() {
    let style_id = |id: K| ("styleIdForFill", obj(vec![("guid", id)]));
    let styled = || style_id(guid(1, STYLE_ID));
    let unset = || guid(u32::MAX, u32::MAX);

    assert_eq!(painted(vec![styled()]), [false, true, true]);
    let legacy = ("inheritFillStyleID", guid(1, STYLE_ID));
    assert_eq!(painted(vec![legacy]), [false, true, true]);
    assert_eq!(painted(vec![styled(), fill(RED)]), [true, false, true]);
    assert_eq!(painted(vec![style_id(unset())]), [false, false, true]);
}
