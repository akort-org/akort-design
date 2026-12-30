//! Vector geometry Figma can draw (lane p0-f): authored strokes and vector networks.

use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, AssetStore, BlendMode, ColorRgba, NodeId, NodeKind, NodeRecord, PageMeta,
    Paint, PaintKind, SourceId, Stroke, StrokeAlign, StrokeCap, StrokeJoin, VectorData,
};
use akort_design::kiwi::convert::decode_vector_network_blob;
use akort_design::kiwi::{KiwiFigCompiler, decode_commands_blob};
use akort_design::traits::FigCompiler;

use crate::common::decode_fig_message_parts;

const SIZE: (f32, f32) = (30.0, 20.0);
const OPEN: &str = "M 0 0 L 30 0 L 30 20";
const CLOSED: &str = "M 0 0 L 30 0 L 30 20 L 0 0 Z";

fn paint(visible: bool) -> Paint {
    Paint {
        visible,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            token_ref: None,
        },
    }
}

fn stroke(weight: f32, align: StrokeAlign) -> Stroke {
    Stroke {
        paint: paint(true),
        weight,
        align,
        cap: StrokeCap::None,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        dash_pattern: Vec::new(),
    }
}

fn paths(cmds: &[&str]) -> VectorData {
    VectorData {
        path_commands: cmds.iter().map(|c| (*c).to_owned()).collect(),
        ..Default::default()
    }
}

fn vector_doc(vector: VectorData, filled: bool, strokes: Vec<Stroke>) -> AkDesignDocument {
    let page_id = NodeId::new("page-1");
    let sid = SourceId::new("shape.vector").expect("sid");
    let node_id = NodeId::from(sid.clone());
    let mut doc = AkDesignDocument {
        name: "Figma Vectors".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![node_id.clone()],
        }],
        ..Default::default()
    };
    doc.nodes.insert(
        node_id.clone(),
        NodeRecord {
            id: node_id,
            source_id: Some(sid),
            parent: Some(page_id),
            kind: NodeKind::Vector,
            name: "Shape".to_owned(),
            width: SIZE.0,
            height: SIZE.1,
            fills: if filled {
                vec![paint(true)]
            } else {
                Vec::new()
            },
            strokes,
            vector: Some(vector),
            ..Default::default()
        },
    );
    doc
}

fn compile(doc: &AkDesignDocument) -> Vec<u8> {
    KiwiFigCompiler::new()
        .compile_fig(doc, &AssetStore::new(), None)
        .expect("compile")
}

fn import(fig: &[u8]) -> AkDesignDocument {
    KiwiFigCompiler::new().import_fig(fig).expect("import").0
}

fn shape(doc: &AkDesignDocument) -> &NodeRecord {
    doc.nodes
        .values()
        .find(|n| n.name == "Shape")
        .expect("shape")
}

/// The vector geometry Figma reads from the compiled file.
struct Wire {
    /// `(windingRule, commands)` per entry, or `None` when the field is absent.
    fill: Option<Vec<(String, String)>>,
    stroke: Option<Vec<(String, String)>>,
    network: Option<Vec<u8>>,
    normalized_size: Option<(f64, f64)>,
}

impl Wire {
    fn fill_paths(&self) -> Option<Vec<&str>> {
        let fill = self.fill.as_ref()?;
        Some(fill.iter().map(|(_, p)| p.as_str()).collect())
    }

    /// `(min x, min y, max x, max y)` over every coordinate of `strokeGeometry`.
    fn stroke_bounds(&self) -> [f32; 4] {
        let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for (_, path) in self.stroke.as_ref().expect("strokeGeometry") {
            let numbers: Vec<f32> = path
                .split_whitespace()
                .filter_map(|t| t.parse().ok())
                .collect();
            for p in numbers.as_chunks::<2>().0 {
                b = [
                    b[0].min(p[0]),
                    b[1].min(p[1]),
                    b[2].max(p[0]),
                    b[3].max(p[1]),
                ];
            }
        }
        b
    }

    fn decoded_network(&self) -> (Option<String>, Vec<String>) {
        let blob = self.network.as_ref().expect("vectorNetworkBlob");
        decode_vector_network_blob(blob, 1.0, 1.0).expect("decode network")
    }
}

fn wire(fig: &[u8]) -> Wire {
    let (nodes, blobs) = decode_fig_message_parts(fig);
    let nc = nodes
        .values()
        .flatten()
        .find(|nc| nc["name"] == "Shape")
        .expect("shape node change");
    let blob = |v: &serde_json::Value| {
        let idx = usize::try_from(v.as_u64().expect("blob index")).expect("usize");
        blobs[idx].clone()
    };
    let geometry = |key: &str| {
        let entries = nc.get(key)?.as_array()?;
        let entry = |e: &serde_json::Value| {
            let commands = decode_commands_blob(&blob(&e["commandsBlob"])).expect("commands");
            let rule = e["windingRule"].as_str().expect("winding").to_owned();
            (rule, commands)
        };
        Some(entries.iter().map(entry).collect())
    };
    let data = nc.get("vectorData");
    Wire {
        fill: geometry("fillGeometry"),
        stroke: geometry("strokeGeometry"),
        network: data.map(|d| blob(&d["vectorNetworkBlob"])),
        normalized_size: data.map(|d| {
            let size = &d["normalizedSize"];
            (
                size["x"].as_f64().expect("x"),
                size["y"].as_f64().expect("y"),
            )
        }),
    }
}

/// Compiles twice, then once more after an import; all three must be the same document.
fn compile_stable(doc: &AkDesignDocument) -> Wire {
    let fig = compile(doc);
    assert_eq!(fig, compile(doc), "second compile differs");

    let imported = import(&fig);
    let again = compile(&imported);
    assert_eq!(
        again,
        compile(&import(&again)),
        "recompile after import is not a fixed point"
    );
    let key = |fig: &[u8]| -> BTreeMap<_, _> { decode_fig_message_parts(fig).0 };
    assert_eq!(key(&fig), key(&again), "import changed the node records");
    wire(&fig)
}

fn assert_bounds(actual: [f32; 4], expected: [f32; 4]) {
    assert!(
        actual
            .iter()
            .zip(expected)
            .all(|(a, e)| (a - e).abs() < 1e-3),
        "stroke bounds {actual:?}, expected {expected:?}"
    );
}

/// Little-endian blob from `u32` and `f32` literals.
fn network_bytes(
    counts: [u32; 3],
    vertices: &[[f32; 2]],
    segments: &[(u32, [f32; 2], u32, [f32; 2])],
    regions: &[u32],
) -> Vec<u8> {
    let mut out = Vec::new();
    let u = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    let xy = |out: &mut Vec<u8>, p: [f32; 2]| {
        for v in p {
            out.extend_from_slice(&v.to_le_bytes());
        }
    };
    for count in counts {
        u(&mut out, count);
    }
    for v in vertices {
        u(&mut out, 0);
        xy(&mut out, *v);
    }
    for (start, ts, end, te) in segments {
        u(&mut out, 0);
        u(&mut out, *start);
        xy(&mut out, *ts);
        u(&mut out, *end);
        xy(&mut out, *te);
    }
    for v in regions {
        u(&mut out, *v);
    }
    out
}

#[test]
fn open_stroke_only_vector_exports_outline_and_network_without_fill() {
    let doc = vector_doc(
        paths(&[OPEN]),
        false,
        vec![stroke(2.0, StrokeAlign::Center)],
    );
    let w = compile_stable(&doc);

    assert!(w.fill.is_none(), "an unfilled open path has no fill area");
    assert_bounds(w.stroke_bounds(), [0.0, -1.0, 31.0, 20.0]);
    assert_eq!(w.decoded_network(), (None, vec![OPEN.to_owned()]));
    assert_eq!(w.normalized_size, Some((30.0, 20.0)));

    let imported = import(&compile(&doc));
    let vector = shape(&imported).vector.as_ref().expect("vector");
    assert_eq!(vector.baked_stroke_paths.len(), 1);
    assert!(vector.path_commands.is_empty() && vector.network_blob_index.is_some());
}

#[test]
fn closed_stroke_only_vector_keeps_fill_edge_and_doubles_aligned_weight() {
    let square = "M 0 0 L 30 0 L 30 20 L 0 20 L 0 0 Z";
    for (align, reach) in [
        (StrokeAlign::Center, 1.0),
        (StrokeAlign::Inside, 2.0),
        (StrokeAlign::Outside, 2.0),
    ] {
        let doc = vector_doc(paths(&[square]), false, vec![stroke(2.0, align)]);
        let w = compile_stable(&doc);
        assert_eq!(w.fill_paths(), Some(vec![square]), "{align:?}");
        assert_bounds(
            w.stroke_bounds(),
            [-reach, -reach, 30.0 + reach, 20.0 + reach],
        );
        assert_eq!(
            w.decoded_network(),
            (Some("NONZERO".to_owned()), vec![square.to_owned()]),
            "{align:?}"
        );
    }
}

#[test]
fn aligned_stroke_of_an_open_vector_keeps_its_weight() {
    let doc = vector_doc(
        paths(&[OPEN]),
        false,
        vec![stroke(2.0, StrokeAlign::Inside)],
    );
    assert_bounds(
        compile_stable(&doc).stroke_bounds(),
        [0.0, -1.0, 31.0, 20.0],
    );
}

#[test]
fn filled_and_stroked_vector_exports_both_geometries() {
    for path in [OPEN, CLOSED] {
        let doc = vector_doc(paths(&[path]), true, vec![stroke(2.0, StrokeAlign::Center)]);
        let w = compile_stable(&doc);
        assert_eq!(w.fill_paths(), Some(vec![path]));
        assert_eq!(w.stroke.as_ref().map(Vec::len), Some(1), "{path}");
        assert_eq!(w.decoded_network().1, [path], "{path}");
    }
}

#[test]
fn network_bytes_match_the_figma_layout() {
    let zero = [0.0, 0.0];
    let mut data = paths(&["M 0 0 L 30 0 C 30 8 24 20 0 0 Z M 4 4 Q 7 10 10 4"]);
    data.winding_rule = Some("evenodd".to_owned());
    let w = compile_stable(&vector_doc(
        data,
        true,
        vec![stroke(1.0, StrokeAlign::Center)],
    ));
    // A quadratic becomes a cubic whose tangents are 2/3 of the way to the control point.
    let expected = network_bytes(
        [4, 3, 1],
        &[[0.0, 0.0], [30.0, 0.0], [4.0, 4.0], [10.0, 4.0]],
        &[
            (0, zero, 1, zero),
            (1, [0.0, 8.0], 0, [24.0, 20.0]),
            (2, [2.0, 4.0], 3, [-2.0, 4.0]),
        ],
        // ODD, one loop of the two segments of the closed subpath.
        &[0, 1, 2, 0, 1],
    );
    assert_eq!(w.network.as_deref(), Some(expected.as_slice()));
}

#[test]
fn network_recovers_curves_holes_and_windings() {
    let hole = "M 0 0 L 20 0 L 20 20 L 0 20 L 0 0 Z M 5 5 L 15 5 L 15 15 L 5 15 L 5 5 Z";
    let single_curve = "M 0 0 C 30 0 30 20 0 0 Z";
    let mut data = paths(&[hole, single_curve]);
    data.path_winding_rules = vec!["ODD".to_owned(), "NONZERO".to_owned()];
    let w = compile_stable(&vector_doc(
        data,
        true,
        vec![stroke(1.0, StrokeAlign::Center)],
    ));
    assert_eq!(
        w.decoded_network(),
        (
            Some("ODD".to_owned()),
            vec![hole.to_owned(), single_curve.to_owned()]
        )
    );
    let rules: Vec<_> = w.fill.iter().flatten().map(|(r, _)| r.as_str()).collect();
    assert_eq!(rules, ["ODD", "NONZERO"]);

    // The implied closing line becomes a real segment.
    let implied = paths(&["M0 0H30V20Z"]);
    let w = compile_stable(&vector_doc(
        implied,
        true,
        vec![stroke(1.0, StrokeAlign::Center)],
    ));
    assert_eq!(w.decoded_network().1, [CLOSED]);
}

#[test]
fn open_path_that_returns_to_its_start_stays_open() {
    let path = "M 0 0 L 30 0 L 30 20 L 0 0";
    let doc = vector_doc(
        paths(&[path]),
        false,
        vec![stroke(2.0, StrokeAlign::Inside)],
    );
    let w = compile_stable(&doc);
    assert!(w.fill.is_none());
    assert_eq!(w.decoded_network(), (None, vec![path.to_owned()]));
}

#[test]
fn vector_without_a_visible_stroke_has_a_network_and_no_stroke() {
    let mut hidden = stroke(2.0, StrokeAlign::Center);
    hidden.paint = paint(false);
    let weightless = stroke(0.0, StrokeAlign::Center);
    for strokes in [Vec::new(), vec![hidden], vec![weightless]] {
        let w = wire(&compile(&vector_doc(paths(&[OPEN]), false, strokes)));
        assert_eq!(w.fill_paths(), Some(vec![OPEN]));
        assert!(w.stroke.is_none());
        assert_eq!(w.decoded_network(), (None, vec![OPEN.to_owned()]));
    }
    let filled = compile_stable(&vector_doc(paths(&[CLOSED]), true, Vec::new()));
    assert_eq!(filled.fill_paths(), Some(vec![CLOSED]));
    assert_eq!(
        filled.decoded_network(),
        (Some("NONZERO".to_owned()), vec![CLOSED.to_owned()])
    );
}

#[test]
fn authored_outline_is_not_replaced() {
    let mut data = paths(&[OPEN]);
    data.baked_stroke_paths = vec![CLOSED.to_owned()];
    let doc = vector_doc(data, false, vec![stroke(2.0, StrokeAlign::Center)]);
    let w = wire(&compile(&doc));
    assert_eq!(
        w.stroke,
        Some(vec![("NONZERO".to_owned(), CLOSED.to_owned())])
    );
    assert_eq!(w.fill_paths(), Some(vec![OPEN]));
    assert_eq!(w.decoded_network(), (None, vec![OPEN.to_owned()]));
}
