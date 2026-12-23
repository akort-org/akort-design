//! Engine pipeline tests for stored-geometry layout reuse (resolve_stored) against the layout engine.
//!
//! Every layer has a color of its own, so the box of its ink shows where it was placed.
use std::collections::BTreeMap;

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::fixtures::KIWI_SCHEMA_BIN;
use akort_design::ir::{CapabilityDiagnostic, RgbaImage, ThemeOverlay, ViewportSpec};
use akort_design::kiwi::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiValue, encode_fig_container, encode_message,
    try_default_fig_schema,
};
use akort_design::raster::RasterOutput;
use tempfile::TempDir;

use crate::common::write_workspace_file;

type Fields = Vec<(&'static str, KiwiValue)>;
type Rgb = [u8; 3];

const RED: Rgb = [255, 0, 0];
const BLUE: Rgb = [0, 0, 255];
const WHITE: Rgb = [255; 3];
const BOARD: &str = "1:2";
const NOT_USED: &str = "StoredLayoutNotUsed";
const MISSING: &str = "StoredGeometryMissing";

fn object(fields: Fields) -> KiwiValue {
    let fields = fields.into_iter().map(|(k, v)| (k.to_owned(), v));
    KiwiValue::Object(fields.collect())
}

fn text(value: &str) -> KiwiValue {
    KiwiValue::String(value.to_owned())
}

fn guid(session: u32, local: u32) -> KiwiValue {
    object(vec![
        ("sessionID", KiwiValue::Uint(session)),
        ("localID", KiwiValue::Uint(local)),
    ])
}

fn floats(fields: &[(&'static str, f32)]) -> KiwiValue {
    let fields = fields.iter().map(|&(k, v)| (k, KiwiValue::Float(v)));
    object(fields.collect())
}

fn size(x: f32, y: f32) -> (&'static str, KiwiValue) {
    ("size", floats(&[("x", x), ("y", y)]))
}

fn matrix([m00, m01, m02, m10, m11, m12]: [f32; 6]) -> (&'static str, KiwiValue) {
    let fields = [
        ("m00", m00),
        ("m01", m01),
        ("m02", m02),
        ("m10", m10),
        ("m11", m11),
        ("m12", m12),
    ];
    ("transform", floats(&fields))
}

fn at(x: f32, y: f32) -> (&'static str, KiwiValue) {
    matrix([1.0, 0.0, x, 0.0, 1.0, y])
}

fn fill(color: Rgb) -> (&'static str, KiwiValue) {
    let [r, g, b] = color.map(|channel| f32::from(channel) / 255.0);
    let paint = object(vec![
        ("type", KiwiValue::enum_named("SOLID")),
        ("color", floats(&[("r", r), ("g", g), ("b", b), ("a", 1.0)])),
        ("opacity", KiwiValue::Float(1.0)),
        ("visible", KiwiValue::Bool(true)),
    ]);
    ("fillPaints", KiwiValue::Array(vec![paint]))
}

fn record(id: (u32, u32), parent: (u32, u32), ty: &str, extra: Fields) -> KiwiValue {
    let parent = vec![
        ("guid", guid(parent.0, parent.1)),
        ("position", text(&format!("{:06}", id.1))),
    ];
    let mut fields: Fields = vec![
        ("guid", guid(id.0, id.1)),
        ("phase", KiwiValue::enum_named("CREATED")),
        ("type", KiwiValue::enum_named(ty)),
        ("name", text(ty)),
        ("parentIndex", object(parent)),
    ];
    fields.extend(extra);
    object(fields)
}

/// A node of session 1 at `[x, y, width, height]`.
fn node(local: u32, parent: u32, ty: &str, [x, y, w, h]: [f32; 4], mut extra: Fields) -> KiwiValue {
    extra.extend([at(x, y), size(w, h)]);
    record((1, local), (1, parent), ty, extra)
}

fn rect(local: u32, parent: u32, bounds: [f32; 4], color: Rgb, mut extra: Fields) -> KiwiValue {
    extra.push(fill(color));
    node(local, parent, "RECTANGLE", bounds, extra)
}

/// A row of `symbolOverrides` or `derivedSymbolData`.
fn row(path: &[u32], mut fields: Fields) -> KiwiValue {
    let guids = path.iter().map(|&local| guid(1, local)).collect();
    let path = object(vec![("guids", KiwiValue::Array(guids))]);
    fields.push(("guidPath", path));
    object(fields)
}

fn instance(
    local: u32,
    parent: u32,
    master: u32,
    bounds: [f32; 4],
    overrides: Vec<KiwiValue>,
    derived: Vec<KiwiValue>,
) -> KiwiValue {
    let symbol_data = object(vec![
        ("symbolID", guid(1, master)),
        ("symbolOverrides", KiwiValue::Array(overrides)),
    ]);
    let mut extra = vec![("symbolData", symbol_data)];
    if !derived.is_empty() {
        extra.push(("derivedSymbolData", KiwiValue::Array(derived)));
    }
    node(local, parent, "INSTANCE", bounds, extra)
}

/// Master 10 with the red layer 11 (override key 900), and master 50 of equal size with the blue layer 51.
fn masters() -> Vec<KiwiValue> {
    let right = ("horizontalConstraint", KiwiValue::enum_named("MAX"));
    let key = ("overrideKey", guid(1, 900));
    vec![
        node(10, 1, "SYMBOL", [0.0, 500.0, 40.0, 20.0], vec![]),
        rect(11, 10, [5.0, 5.0, 10.0, 10.0], RED, vec![key, right]),
        node(50, 1, "SYMBOL", [100.0, 500.0, 40.0, 20.0], vec![]),
        rect(51, 50, [0.0, 0.0, 8.0, 8.0], BLUE, vec![]),
    ]
}

/// The masters, a white board of 200 x 100, `children`, and a collection with the modes Compact and Roomy.
fn fig(children: Vec<KiwiValue>) -> Vec<u8> {
    let modes = [(201, "Compact"), (202, "Roomy")].map(|(id, name)| {
        object(vec![
            ("id", guid(5, id)),
            ("name", text(name)),
            ("sortPosition", text(&format!("a{id}"))),
        ])
    });
    let modes = vec![("variableSetModes", KiwiValue::Array(modes.to_vec()))];
    let internal = vec![("internalOnly", KiwiValue::Bool(true))];
    let document = object(vec![
        ("guid", guid(0, 0)),
        ("phase", KiwiValue::enum_named("CREATED")),
        ("type", KiwiValue::enum_named("DOCUMENT")),
        ("name", text("Document")),
    ]);
    let mut set = record((5, 2), (0, 1), "VARIABLE_SET", modes);
    if let KiwiValue::Object(fields) = &mut set {
        fields.insert("name".to_owned(), text("Sizes"));
    }
    let mut nodes = vec![
        document,
        record((1, 1), (0, 0), "CANVAS", vec![]),
        record((0, 1), (0, 0), "CANVAS", internal),
        set,
        node(
            2,
            1,
            "FRAME",
            [300.0, 40.0, 200.0, 100.0],
            vec![fill(WHITE)],
        ),
    ];
    nodes.extend(masters());
    nodes.extend(children);
    let message = KiwiValue::Object(BTreeMap::from([
        ("type".to_owned(), KiwiValue::enum_named("NODE_CHANGES")),
        ("nodeChanges".to_owned(), KiwiValue::Array(nodes)),
    ]));
    let schema = try_default_fig_schema().expect("schema");
    let data = encode_message(schema, "Message", &message).expect("encode message");
    let kind = FigContainerKind::Design;
    encode_fig_container(kind, FIG_KIWI_DEFAULT_VERSION, KIWI_SCHEMA_BIN, &data)
        .expect("encode container")
}

fn render_with(children: Vec<KiwiValue>, req: &RenderRequest) -> RasterOutput {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "in.fig", &fig(children));
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let result = engine.render_direct("in.fig", Some(BOARD), req);
    result.expect("render").output
}

/// Renders children that all have stored geometry.
fn render(children: Vec<KiwiValue>) -> RgbaImage {
    let out = render_with(children, &RenderRequest::default());
    for code in [NOT_USED, MISSING] {
        assert_eq!(found(&out, code).len(), 0, "{:?}", out.diagnostics);
    }
    out.image
}

fn found<'a>(out: &'a RasterOutput, code: &str) -> Vec<&'a CapabilityDiagnostic> {
    out.diagnostics.iter().filter(|d| d.code == code).collect()
}

/// `[x, y, width, height]` of the pixels of `color`.
fn ink(image: &RgbaImage, color: Rgb) -> Option<[u32; 4]> {
    let (pixels, _) = image.pixels.as_chunks::<4>();
    let mut edges: Option<[u32; 4]> = None;
    for (index, &[r, g, b, a]) in (0_u32..).zip(pixels) {
        let is_near = |(got, want): (u8, u8)| got.abs_diff(want) <= 8;
        if a < 250 || ![r, g, b].into_iter().zip(color).all(is_near) {
            continue;
        }
        let (x, y) = (index % image.width, index / image.width);
        let [left, top, right, bottom] = edges.unwrap_or([x, y, x, y]);
        edges = Some([left.min(x), top.min(y), right.max(x), bottom.max(y)]);
    }
    edges.map(|[left, top, right, bottom]| [left, top, right - left + 1, bottom - top + 1])
}

/// A resized instance whose only row moves and widens the red layer, named by its override key.
fn keyed_instance() -> KiwiValue {
    let derived = row(&[900], vec![size(30.0, 10.0), at(25.0, 5.0)]);
    instance(20, 2, 10, [10.0, 10.0, 80.0, 20.0], vec![], vec![derived])
}

#[test]
fn a_row_that_names_an_override_key_places_the_layer() {
    let image = render(vec![keyed_instance()]);
    assert_eq!((image.width, image.height), (200, 100));
    assert_eq!(ink(&image, RED), Some([35, 15, 30, 10]));
}

#[test]
fn size_and_transform_fall_back_to_the_own_record_separately() {
    let bounds = |y| [10.0, y, 40.0, 20.0];
    let image = render(vec![
        instance(
            20,
            2,
            10,
            bounds(10.0),
            vec![],
            vec![row(&[11], vec![size(30.0, 10.0)])],
        ),
        instance(
            21,
            2,
            50,
            bounds(50.0),
            vec![],
            vec![row(&[51], vec![at(9.0, 2.0)])],
        ),
    ]);
    assert_eq!(ink(&image, RED), Some([15, 15, 30, 10]));
    assert_eq!(ink(&image, BLUE), Some([19, 52, 8, 8]));
}

/// Master 30 holds instance 31 of master 10, whose own row moves the red layer to 1, 2.
fn outer_master() -> Vec<KiwiValue> {
    let own = row(&[11], vec![at(1.0, 2.0)]);
    vec![
        node(30, 1, "SYMBOL", [0.0, 600.0, 100.0, 40.0], vec![]),
        instance(31, 30, 10, [20.0, 10.0, 40.0, 20.0], vec![], vec![own]),
    ]
}

#[test]
fn the_outer_instance_wins_and_the_inner_one_fills_in() {
    let mut children = outer_master();
    let derived = row(&[31, 900], vec![size(12.0, 6.0)]);
    let bounds = [10.0, 10.0, 100.0, 40.0];
    children.push(instance(40, 2, 30, bounds, vec![], vec![derived]));
    assert_eq!(ink(&render(children), RED), Some([31, 22, 12, 6]));
}

#[test]
fn a_swapped_instance_places_the_layers_of_its_new_master() {
    let mut children = outer_master();
    let swap = row(&[31], vec![("overriddenSymbolID", guid(1, 50))]);
    let derived = row(&[31, 51], vec![size(9.0, 7.0), at(3.0, 4.0)]);
    let bounds = [10.0, 10.0, 100.0, 40.0];
    children.push(instance(40, 2, 30, bounds, vec![swap], vec![derived]));
    let image = render(children);
    assert_eq!(ink(&image, BLUE), Some([33, 24, 9, 7]));
    assert_eq!(ink(&image, RED), None);
}

#[test]
fn a_rotated_sublayer_keeps_its_stored_matrix() {
    let turned = matrix([0.0, -1.0, 30.0, 1.0, 0.0, 5.0]);
    let derived = row(&[11], vec![size(30.0, 10.0), turned]);
    let bounds = [10.0, 10.0, 40.0, 20.0];
    let image = render(vec![instance(20, 2, 10, bounds, vec![], vec![derived])]);
    assert_eq!(ink(&image, RED), Some([30, 15, 10, 30]));
}

/// An instance of the blue master with stored geometry.
fn blue_instance() -> KiwiValue {
    let derived = row(&[51], vec![at(3.0, 4.0)]);
    instance(61, 2, 50, [10.0, 50.0, 40.0, 20.0], vec![], vec![derived])
}

#[test]
fn only_a_resized_instance_without_rows_is_computed() {
    let resized = |local, y| instance(local, 2, 10, [10.0, y, 80.0, 20.0], vec![], vec![]);
    let children = vec![resized(60, 10.0), resized(62, 10.0), blue_instance()];
    let out = render_with(children, &RenderRequest::default());
    // The red layer sticks to the right edge, 25 px from it.
    assert_eq!(ink(&out.image, RED), Some([55, 15, 10, 10]));
    assert_eq!(ink(&out.image, BLUE), Some([13, 54, 8, 8]));
    let missing = found(&out, MISSING);
    assert_eq!(missing.len(), 1, "{:?}", out.diagnostics);
    assert_eq!(missing[0].node_id.as_deref(), Some("1:2/1:60"));
    assert!(missing[0].message.starts_with("2 instance(s)"));
    assert_eq!(found(&out, NOT_USED).len(), 0);
}

#[test]
fn rows_without_a_box_say_that_the_layers_did_not_move() {
    let bounds = [10.0, 10.0, 80.0, 20.0];
    let unmoved = instance(60, 2, 10, bounds, vec![], vec![row(&[11], vec![])]);
    let image = render(vec![unmoved, blue_instance()]);
    assert_eq!(ink(&image, RED), Some([15, 15, 10, 10]));
}

#[test]
fn a_replaced_text_without_rows_is_computed() {
    let characters = |value| ("textData", object(vec![("characters", text(value))]));
    let font = object(vec![
        ("family", text("Inter")),
        ("style", text("Regular")),
        ("postscript", text("")),
    ]);
    let label = vec![
        ("fontName", font),
        ("fontSize", KiwiValue::Float(10.0)),
        characters("Old"),
    ];
    let children = |local, value| {
        let bounds = [10.0, 10.0, 60.0, 20.0];
        let replaced = row(&[71], vec![characters(value)]);
        vec![
            node(70, 1, "SYMBOL", [0.0, 700.0, 60.0, 20.0], vec![]),
            node(71, 70, "TEXT", [0.0, 0.0, 60.0, 20.0], label.clone()),
            instance(local, 2, 70, bounds, vec![replaced], vec![]),
            blue_instance(),
        ]
    };
    for (value, expected) in [("New", 1), ("Old", 0)] {
        let out = render_with(children(72, value), &RenderRequest::default());
        let missing = found(&out, MISSING).len();
        assert_eq!(missing, expected, "{value}: {:?}", out.diagnostics);
        assert_eq!(ink(&out.image, BLUE), Some([13, 54, 8, 8]));
    }
}

fn viewport() -> Option<ViewportSpec> {
    Some(ViewportSpec {
        name: None,
        width: 200,
        height: 100,
        scale: 1.0,
    })
}

#[test]
fn a_viewport_or_an_overlay_computes_the_layout_and_says_so() {
    let overlay = ThemeOverlay {
        active_modes: BTreeMap::from([("Sizes".to_owned(), "Roomy".to_owned())]),
        ..ThemeOverlay::default()
    };
    for (viewport, overlay) in [
        (viewport(), None),
        (None, Some(overlay.clone())),
        (viewport(), Some(overlay)),
    ] {
        let req = RenderRequest {
            viewport,
            overlay,
            ..RenderRequest::default()
        };
        let out = render_with(vec![keyed_instance()], &req);
        assert_eq!(found(&out, NOT_USED).len(), 1, "{:?}", out.diagnostics);
        assert_eq!(found(&out, MISSING).len(), 0);
        // Right-aligned in 80 px, and not where the row says.
        assert_eq!(ink(&out.image, RED), Some([55, 15, 10, 10]));
    }
}

#[test]
fn an_empty_overlay_does_not_give_up_stored_geometry() {
    let req = RenderRequest {
        overlay: Some(ThemeOverlay::default()),
        ..RenderRequest::default()
    };
    let out = render_with(vec![keyed_instance()], &req);
    assert_eq!(found(&out, NOT_USED).len(), 0, "{:?}", out.diagnostics);
    assert_eq!(ink(&out.image, RED), Some([35, 15, 30, 10]));
}

#[test]
fn an_authored_document_is_computed_without_a_diagnostic() {
    let source = r##"design "D" version=1 {
  page "Screens" id="screens" {
    component "Chip" id="chip" x=300 w=60 h=20 {
      text "Old" id="chip.label" x=0 y=0 w=60 h=20 size=10
      rect "Dot" id="chip.dot" x=50 y=5 w=10 h=10 fill=#ff0000 constraints=[max, min]
    }
    artboard "Board" id="board" w=200 h=100 fill=#ffffff {
      instance id="board.chip" component="chip" x=10 y=10 w=100 h=20
    }
  }
}
"##;
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "src.akdesign", source.as_bytes());
    let engine = DesignEngine::new(dir.path()).expect("engine");
    for viewport in [None, viewport()] {
        let req = RenderRequest {
            viewport,
            ..RenderRequest::default()
        };
        let session = engine
            .open_render_session("src.akdesign", Some(&["board"]), &req, false)
            .expect("session");
        let out = session.render(Some("board")).expect("render").output;
        for code in [NOT_USED, MISSING] {
            assert_eq!(found(&out, code).len(), 0, "{:?}", out.diagnostics);
        }
        assert_eq!(ink(&out.image, RED), Some([100, 15, 10, 10]));
    }
}
