//! Raster export of text positioned from stored text geometry.
use std::collections::BTreeMap;

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::fixtures::KIWI_SCHEMA_BIN;
use akort_design::ir::RgbaImage;
use akort_design::kiwi::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiValue, encode_fig_container, encode_message,
    try_default_fig_schema,
};
use akort_design::raster::RasterOutput;

use crate::common::pixel_at;

type Fields = Vec<(&'static str, KiwiValue)>;

const WHITE: [u8; 4] = [255; 4];
const BLACK: [u8; 4] = [0, 0, 0, 255];
const RESHAPED: &str = "StoredGlyphsNotUsed";

fn object(fields: Fields) -> KiwiValue {
    let fields = fields.into_iter().map(|(k, v)| (k.to_owned(), v));
    KiwiValue::Object(fields.collect())
}

fn text(value: &str) -> KiwiValue {
    KiwiValue::String(value.to_owned())
}

fn guid(local: u32) -> KiwiValue {
    object(vec![
        ("sessionID", KiwiValue::Uint(u32::from(local != 0))),
        ("localID", KiwiValue::Uint(local)),
    ])
}

fn floats(fields: &[(&'static str, f32)]) -> KiwiValue {
    let fields = fields.iter().map(|&(k, v)| (k, KiwiValue::Float(v)));
    object(fields.collect())
}

fn size(x: f32, y: f32) -> KiwiValue {
    floats(&[("x", x), ("y", y)])
}

fn at(x: f32, y: f32) -> KiwiValue {
    floats(&[
        ("m00", 1.0),
        ("m01", 0.0),
        ("m02", x),
        ("m10", 0.0),
        ("m11", 1.0),
        ("m12", y),
    ])
}

fn solid(gray: f32) -> KiwiValue {
    KiwiValue::Array(vec![object(vec![
        ("type", KiwiValue::enum_named("SOLID")),
        (
            "color",
            floats(&[("r", gray), ("g", gray), ("b", gray), ("a", 1.0)]),
        ),
        ("opacity", KiwiValue::Float(1.0)),
        ("visible", KiwiValue::Bool(true)),
    ])])
}

/// A native Figma node (without Akort `semantic_id` pluginData).
fn node(local: u32, parent: u32, ty: &str, name: &str, extra: Fields) -> KiwiValue {
    let mut fields: Fields = vec![
        ("guid", guid(local)),
        ("phase", KiwiValue::enum_named("CREATED")),
        ("type", KiwiValue::enum_named(ty)),
        ("name", text(name)),
    ];
    if local != 0 {
        let parent = vec![
            ("guid", guid(parent)),
            ("position", text(&format!("{local:06}"))),
        ];
        fields.push(("parentIndex", object(parent)));
    }
    fields.extend(extra);
    object(fields)
}

/// A square of 10 px that stands on y = 15 at each of `xs`, and the `[x, y, w, h]` underlines `rects`.
fn derived(xs: &[f32], rects: &[[f32; 4]]) -> KiwiValue {
    let glyphs = xs.iter().zip(0..).map(|(&x, index)| {
        object(vec![
            ("commandsBlob", KiwiValue::Uint(0)),
            ("position", size(x, 15.0)),
            ("fontSize", KiwiValue::Float(10.0)),
            ("firstCharacter", KiwiValue::Uint(index)),
            ("rotation", KiwiValue::Float(0.0)),
        ])
    });
    let mut fields: Fields = vec![
        ("layoutSize", size(60.0, 30.0)),
        ("glyphs", KiwiValue::Array(glyphs.collect())),
    ];
    if !rects.is_empty() {
        let rects = rects
            .iter()
            .map(|&[x, y, w, h]| floats(&[("x", x), ("y", y), ("w", w), ("h", h)]));
        let decoration = object(vec![
            ("styleID", KiwiValue::Uint(0)),
            ("rects", KiwiValue::Array(rects.collect())),
        ]);
        fields.push(("decorations", KiwiValue::Array(vec![decoration])));
    }
    object(fields)
}

/// An underlined black text whose font size does not fit its stored glyphs.
fn text_node(local: u32, parent: u32, id: &str, derived: KiwiValue) -> KiwiValue {
    let font = object(vec![
        ("family", text("Inter")),
        ("style", text("Regular")),
        ("postscript", text("")),
    ]);
    let extra = vec![
        ("size", size(60.0, 30.0)),
        ("transform", at(0.0, 0.0)),
        ("fillPaints", solid(0.0)),
        ("fontName", font),
        ("fontSize", KiwiValue::Float(25.0)),
        ("textDecoration", KiwiValue::enum_named("UNDERLINE")),
        ("textData", object(vec![("characters", text("ab"))])),
        ("derivedTextData", derived),
    ];
    node(local, parent, "TEXT", id, extra)
}

fn board(children: Vec<KiwiValue>) -> Vec<KiwiValue> {
    let extra = vec![
        ("size", size(60.0, 30.0)),
        ("transform", at(0.0, 0.0)),
        ("fillPaints", solid(1.0)),
    ];
    let mut nodes = vec![node(2, 1, "FRAME", "board", extra)];
    nodes.extend(children);
    nodes
}

/// The em square from the baseline up, as a Figma glyph blob.
fn square_blob() -> Vec<u8> {
    let mut blob = Vec::new();
    for (cmd, x, y) in [
        (1_u8, 0.0_f32, 0.0_f32),
        (2, 1.0, 0.0),
        (2, 1.0, 1.0),
        (2, 0.0, 1.0),
    ] {
        blob.push(cmd);
        blob.extend_from_slice(&x.to_le_bytes());
        blob.extend_from_slice(&y.to_le_bytes());
    }
    blob.push(0);
    blob
}

fn render(nodes: Vec<KiwiValue>) -> RasterOutput {
    let mut all = vec![
        node(0, 0, "DOCUMENT", "document", vec![]),
        node(1, 0, "CANVAS", "page", vec![]),
    ];
    all.extend(nodes);
    let blob = object(vec![("bytes", KiwiValue::Bytes(square_blob()))]);
    let message = KiwiValue::Object(BTreeMap::from([
        ("type".to_owned(), KiwiValue::enum_named("NODE_CHANGES")),
        ("nodeChanges".to_owned(), KiwiValue::Array(all)),
        ("blobs".to_owned(), KiwiValue::Array(vec![blob])),
    ]));
    let schema = try_default_fig_schema().expect("schema");
    let data = encode_message(schema, "Message", &message).expect("encode message");
    let kind = FigContainerKind::Design;
    let fig = encode_fig_container(kind, FIG_KIWI_DEFAULT_VERSION, KIWI_SCHEMA_BIN, &data)
        .expect("encode container");
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("text.fig"), fig).expect("write fig");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let result = engine.render_direct("text.fig", Some("1:2"), &RenderRequest::default());
    result.expect("render").output
}

fn has_diagnostic(out: &RasterOutput, code: &str) -> bool {
    out.diagnostics.iter().any(|d| d.code == code)
}

fn assert_gray(image: &RgbaImage, x: u32, y: u32, expected: u8) {
    let [r, g, b, a] = pixel_at(image, x, y);
    assert_eq!((r, g, a), (g, b, 255), "at {x},{y}");
    assert!(r.abs_diff(expected) <= 3, "{r} at {x},{y}");
}

fn assert_no_ink_in_row(image: &RgbaImage, y: u32) {
    for x in 0..image.width {
        assert_eq!(pixel_at(image, x, y), WHITE, "at {x},{y}");
    }
}

#[test]
fn stored_underlines_keep_their_fraction_and_thin_height() {
    let rects = [[10.0, 20.25, 20.0, 0.5], [25.0, 20.25, 15.0, 0.5]];
    let out = render(board(vec![text_node(
        3,
        2,
        "label",
        derived(&[10.0, 30.0], &rects),
    )]));
    assert!(!has_diagnostic(&out, RESHAPED), "{:?}", out.diagnostics);
    // Half a pixel of black, also where the two rectangles overlap.
    for x in [10, 24, 27, 39] {
        assert_gray(&out.image, x, 20, 128);
    }
    assert_eq!(pixel_at(&out.image, 9, 20), WHITE);
    assert_eq!(pixel_at(&out.image, 40, 20), WHITE);
    for row in [17, 18, 19, 21, 22] {
        assert_no_ink_in_row(&out.image, row);
    }
}

#[test]
fn an_underlined_text_without_stored_rects_has_no_underline() {
    let label = text_node(3, 2, "label", derived(&[10.0, 30.0], &[]));
    let out = render(board(vec![label]));
    for x in [12, 18, 32, 38] {
        assert_eq!(pixel_at(&out.image, x, 10), BLACK);
    }
    assert_eq!(pixel_at(&out.image, 25, 10), WHITE);
    for row in 15..30 {
        assert_no_ink_in_row(&out.image, row);
    }
}

#[test]
fn an_instance_draws_its_own_stored_glyphs_and_underline() {
    let master = node(
        10,
        1,
        "SYMBOL",
        "master",
        vec![("size", size(60.0, 30.0)), ("transform", at(100.0, 0.0))],
    );
    let label = text_node(11, 10, "master.label", derived(&[10.0, 30.0], &[]));
    let path = object(vec![("guids", KiwiValue::Array(vec![guid(11)]))]);
    let row = object(vec![
        ("guidPath", path),
        ("size", size(60.0, 30.0)),
        ("transform", at(0.0, 0.0)),
        (
            "derivedTextData",
            derived(&[45.0], &[[45.0, 20.25, 10.0, 0.5]]),
        ),
    ]);
    let instance = node(
        12,
        2,
        "INSTANCE",
        "copy",
        vec![
            ("size", size(60.0, 30.0)),
            ("transform", at(0.0, 0.0)),
            ("symbolData", object(vec![("symbolID", guid(10))])),
            ("derivedSymbolData", KiwiValue::Array(vec![row])),
        ],
    );
    let out = render(board(vec![master, label, instance]));
    assert!(!has_diagnostic(&out, RESHAPED), "{:?}", out.diagnostics);
    assert_eq!(pixel_at(&out.image, 50, 10), BLACK);
    assert_eq!(pixel_at(&out.image, 15, 10), WHITE);
    assert_gray(&out.image, 50, 20, 128);
    assert_eq!(pixel_at(&out.image, 15, 20), WHITE);
}
