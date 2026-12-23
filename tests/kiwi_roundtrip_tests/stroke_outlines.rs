//! Which stroke outlines of a file a scoped render draws: the import and the recorder have to agree on them.
//!
//! Every stored outline here is a square that no stroke would give, so its pixels show that it was drawn.
use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::kiwi::KiwiValue;
use akort_design::raster::RasterOutput;
use tempfile::TempDir;

use crate::preserved_roundtrip::{encode_test_fig, kv_obj, mk_guid, mk_nc, mk_pi, mk_sz};

type Fields = Vec<(&'static str, KiwiValue)>;

const BOARD: &str = "1:2";
const APPROXIMATE: &str = "RoundedStrokeApproximation";
const NO_BLOB: &str = "StrokeGeometryBlobFallback";
/// Left edges of the squares in the blobs 0 to 2; each is 10 wide and spans the rows 10 to 20.
const SQUARES: [f32; 3] = [10.0, 24.0, 40.0];

fn square(left: f32) -> Vec<u8> {
    let mut commands = Vec::new();
    let (right, top, bottom) = (left + 10.0, 10.0_f32, 20.0_f32);
    let corners = [
        (1_u8, left, top),
        (2, right, top),
        (2, right, bottom),
        (2, left, bottom),
    ];
    for (op, x, y) in corners {
        commands.push(op);
        commands.extend(x.to_le_bytes());
        commands.extend(y.to_le_bytes());
    }
    commands.push(0);
    commands
}

fn solid(color: [f32; 3]) -> KiwiValue {
    let [r, g, b] = color.map(KiwiValue::Float);
    let color = kv_obj([("r", r), ("g", g), ("b", b), ("a", KiwiValue::Float(1.0))]);
    KiwiValue::Array(vec![kv_obj([
        ("type", KiwiValue::enum_named("SOLID")),
        ("color", color),
        ("opacity", KiwiValue::Float(1.0)),
        ("visible", KiwiValue::Bool(true)),
    ])])
}

fn outline(blob: u32) -> (&'static str, KiwiValue) {
    let geometry = kv_obj([
        ("windingRule", KiwiValue::enum_named("NONZERO")),
        ("commandsBlob", KiwiValue::Uint(blob)),
    ]);
    ("strokeGeometry", KiwiValue::Array(vec![geometry]))
}

fn node(id: u32, parent: u32, node_type: &str, [x, w]: [f32; 2], mut extra: Fields) -> KiwiValue {
    let [one, zero] = [1.0, 0.0].map(KiwiValue::Float);
    let transform = kv_obj([
        ("m00", one.clone()),
        ("m01", zero.clone()),
        ("m02", KiwiValue::Float(x)),
        ("m10", zero.clone()),
        ("m11", one),
        ("m12", zero),
    ]);
    extra.push(("parentIndex", mk_pi(1, parent, &format!("{id:06}"))));
    extra.push(("size", mk_sz(w, 40.0)));
    extra.push(("transform", transform));
    mk_nc(1, id, node_type, node_type, extra)
}

/// A box, 40 high, with a blue stroke of weight 4 and radius 8.
fn stroked(id: u32, parent: u32, w: f32, smoothing: f32, align: &str, blob: u32) -> KiwiValue {
    let fields = vec![
        ("cornerRadius", KiwiValue::Float(8.0)),
        ("cornerSmoothing", KiwiValue::Float(smoothing)),
        ("strokePaints", solid([0.0, 0.0, 1.0])),
        ("strokeWeight", KiwiValue::Float(4.0)),
        ("strokeAlign", KiwiValue::enum_named(align)),
        ("strokeJoin", KiwiValue::enum_named("MITER")),
        outline(blob),
    ];
    node(id, parent, "ROUNDED_RECTANGLE", [0.0, w], fields)
}

/// The symbol 10 with `layer`, which is node 11, and an instance on the board with one derived row for it.
fn instance(layer: KiwiValue, w: f32, stored: Option<u32>) -> Vec<KiwiValue> {
    let path = kv_obj([("guids", KiwiValue::Array(vec![mk_guid(1, 11)]))]);
    let mut row = vec![("guidPath", path), ("size", mk_sz(w, 40.0))];
    row.extend(stored.map(outline));
    let row = KiwiValue::Object(row.into_iter().map(|(k, v)| (k.to_owned(), v)).collect());
    let fields = vec![
        ("symbolData", kv_obj([("symbolID", mk_guid(1, 10))])),
        ("derivedSymbolData", KiwiValue::Array(vec![row])),
    ];
    vec![
        node(10, 1, "SYMBOL", [300.0, 40.0], vec![]),
        layer,
        node(20, 2, "INSTANCE", [0.0, w], fields),
    ]
}

/// Renders the board alone, so that the import reads only what it needs.
fn render(shapes: Vec<KiwiValue>) -> RasterOutput {
    let page = vec![("parentIndex", mk_pi(0, 0, "!"))];
    let white = vec![("fillPaints", solid([1.0; 3]))];
    let mut records = vec![
        mk_nc(0, 0, "DOCUMENT", "Document", vec![]),
        mk_nc(1, 1, "CANVAS", "Page 1", page),
        node(2, 1, "FRAME", [0.0, 100.0], white),
    ];
    records.extend(shapes);
    let fig = encode_test_fig(records, SQUARES.map(square).to_vec());
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("in.fig"), fig).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let result = engine.render_direct("in.fig", Some(BOARD), &RenderRequest::default());
    result.expect("render").output
}

/// Which of the stored squares are drawn, and whether the stroke covers the middle of the left side.
fn drawn(output: &RasterOutput) -> ([bool; 3], bool) {
    let is_blue = |x: u32, y: u32| {
        let at = 4 * (y * output.image.width + x) as usize;
        output.image.pixels[at..at + 4] == [0, 0, 255, 255]
    };
    (
        SQUARES.map(|left| is_blue(left as u32 + 5, 15)),
        is_blue(1, 30),
    )
}

fn codes(output: &RasterOutput) -> Vec<&str> {
    let codes = output.diagnostics.iter().map(|d| d.code.as_str());
    codes
        .filter(|code| [APPROXIMATE, NO_BLOB].contains(code))
        .collect()
}

#[test]
fn a_smooth_shape_draws_the_stroke_outline_of_its_own_record() {
    for align in ["INSIDE", "CENTER"] {
        let output = render(vec![stroked(3, 2, 40.0, 0.6, align, 0)]);
        assert_eq!(drawn(&output), ([true, false, false], false), "{align}");
        assert!(
            codes(&output).is_empty(),
            "{align}: {:?}",
            output.diagnostics
        );
    }
}

#[test]
fn a_smooth_layer_draws_the_outline_of_its_size_in_the_instance() {
    let layer = || stroked(11, 10, 40.0, 0.6, "INSIDE", 0);
    let resized = render(instance(layer(), 60.0, Some(2)));
    assert_eq!(drawn(&resized), ([false, false, true], false));
    assert!(codes(&resized).is_empty(), "{:?}", resized.diagnostics);

    // Only the master states an outline, at the size that the layer keeps here.
    let own_size = render(instance(layer(), 40.0, None));
    assert_eq!(drawn(&own_size), ([true, false, false], false));
    assert!(codes(&own_size).is_empty(), "{:?}", own_size.diagnostics);
}

#[test]
fn a_smooth_stroke_without_an_outline_is_drawn_and_reported() {
    let layer = stroked(11, 10, 40.0, 0.6, "INSIDE", 0);
    let resized = render(instance(layer, 60.0, None));
    assert_eq!(drawn(&resized), ([false; 3], true));
    assert_eq!(codes(&resized), [APPROXIMATE]);

    let dangling = render(vec![stroked(3, 2, 40.0, 0.6, "INSIDE", 9)]);
    assert_eq!(drawn(&dangling), ([false; 3], true));
    let mut found = codes(&dangling);
    found.sort_unstable();
    assert_eq!(found, [APPROXIMATE, NO_BLOB]);
}

#[test]
fn a_plain_round_shape_draws_its_ring_whatever_is_stored() {
    for align in ["INSIDE", "CENTER"] {
        let own = render(vec![stroked(3, 2, 40.0, 0.0, align, 0)]);
        let layer = stroked(11, 10, 40.0, 0.0, align, 0);
        let resized = render(instance(layer, 60.0, Some(2)));
        for output in [own, resized] {
            assert_eq!(drawn(&output), ([false; 3], true), "{align}");
            assert!(codes(&output).is_empty(), "{:?}", output.diagnostics);
        }
    }
}
