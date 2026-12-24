//! What Figma instances state about the look of their layers, from the wire to pixels.
use std::collections::BTreeMap;

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::{NodeId, RgbaImage};
use akort_design::kiwi::{
    KiwiFigCompiler, KiwiValue, decode_binary_schema, decode_fig_container, decode_message,
    read_zip_archive,
};
use akort_design::raster::RasterOutput;
use akort_design::traits::FigCompiler;
use tempfile::TempDir;

use crate::preserved_roundtrip::{encode_test_fig, kv_obj, mk_guid, mk_nc, mk_pi, mk_sz};

type Extra = Vec<(&'static str, KiwiValue)>;

const RED: [f32; 3] = [1.0, 0.0, 0.0];
const GREEN: [f32; 3] = [0.0, 1.0, 0.0];
const BLUE: [f32; 3] = [0.0, 0.0, 1.0];

const PAGE: u32 = 1;
const INTERNAL_PAGE: u32 = 2;
const STYLE: u32 = 50;
const SET: u32 = 60;
const LIGHT: u32 = 61;
const DARK: u32 = 62;
const VARIABLE: u32 = 63;

/// The size every layer has unless it states another.
const SIZE: (u32, u32) = (100, 40);
const CENTRE: (u32, u32) = (50, 20);
const CORNERS: [(u32, u32); 4] = [(0, 0), (99, 0), (99, 39), (0, 39)];

const IGNORED: &str = "InstanceOverrideFieldIgnored";

fn float(value: f32) -> KiwiValue {
    KiwiValue::Float(value)
}

fn color([r, g, b]: [f32; 3], a: f32) -> KiwiValue {
    kv_obj([
        ("r", float(r)),
        ("g", float(g)),
        ("b", float(b)),
        ("a", float(a)),
    ])
}

fn layer(local: u32, parent: u32, ty: &str, extra: Extra) -> KiwiValue {
    let mut fields: Extra = vec![
        ("parentIndex", mk_pi(1, parent, &format!("{local:06}"))),
        ("size", mk_sz(SIZE.0 as f32, SIZE.1 as f32)),
    ];
    fields.extend(extra);
    mk_nc(1, local, ty, &format!("Layer {local}"), fields)
}

fn symbol(local: u32, extra: Extra) -> KiwiValue {
    layer(local, PAGE, "SYMBOL", extra)
}

fn rect(local: u32, parent: u32, extra: Extra) -> KiwiValue {
    layer(local, parent, "ROUNDED_RECTANGLE", extra)
}

fn instance_in(
    parent: u32,
    local: u32,
    master: u32,
    rows: Vec<KiwiValue>,
    mut extra: Extra,
) -> KiwiValue {
    let data = kv_obj([
        ("symbolID", mk_guid(1, master)),
        ("symbolOverrides", KiwiValue::Array(rows)),
    ]);
    extra.push(("symbolData", data));
    // This field tells the instances of Figma from ours.
    extra.push(("derivedSymbolData", KiwiValue::Array(vec![])));
    layer(local, parent, "INSTANCE", extra)
}

fn instance(local: u32, master: u32, rows: Vec<KiwiValue>, extra: Extra) -> KiwiValue {
    instance_in(PAGE, local, master, rows, extra)
}

/// An override row for the layer `target`, a child of the master.
fn row(target: u32, fields: Extra) -> KiwiValue {
    let guids = KiwiValue::Array(vec![mk_guid(1, target)]);
    let path = ("guidPath", kv_obj([("guids", guids)]));
    let fields = fields.into_iter().chain([path]);
    KiwiValue::Object(fields.map(|(k, v)| (k.to_owned(), v)).collect())
}

fn paint(rgb: [f32; 3], variable: Option<u32>) -> (&'static str, KiwiValue) {
    let mut paint = BTreeMap::from([
        ("type".to_owned(), KiwiValue::enum_named("SOLID")),
        ("color".to_owned(), color(rgb, 1.0)),
        ("opacity".to_owned(), float(1.0)),
        ("visible".to_owned(), KiwiValue::Bool(true)),
    ]);
    if let Some(variable) = variable {
        let alias = kv_obj([("alias", kv_obj([("guid", mk_guid(1, variable))]))]);
        let data = kv_obj([
            ("value", alias),
            ("dataType", KiwiValue::enum_named("ALIAS")),
            ("resolvedDataType", KiwiValue::enum_named("COLOR")),
        ]);
        paint.insert("colorVar".to_owned(), data);
    }
    let paints = KiwiValue::Array(vec![KiwiValue::Object(paint)]);
    ("fillPaints", paints)
}

fn fill(rgb: [f32; 3]) -> (&'static str, KiwiValue) {
    paint(rgb, None)
}

fn radius(value: f32) -> (&'static str, KiwiValue) {
    ("cornerRadius", float(value))
}

fn no_effects() -> (&'static str, KiwiValue) {
    ("effects", KiwiValue::Array(vec![]))
}

fn shadow() -> (&'static str, KiwiValue) {
    let effect = kv_obj([
        ("type", KiwiValue::enum_named("DROP_SHADOW")),
        ("color", color([0.0; 3], 0.5)),
        ("offset", mk_sz(0.0, 4.0)),
        ("radius", float(8.0)),
        ("spread", float(0.0)),
        ("visible", KiwiValue::Bool(true)),
        ("blendMode", KiwiValue::enum_named("NORMAL")),
    ]);
    ("effects", KiwiValue::Array(vec![effect]))
}

fn fill_style(local: u32) -> (&'static str, KiwiValue) {
    ("styleIdForFill", kv_obj([("guid", mk_guid(1, local))]))
}

fn pin(mode: u32) -> (&'static str, KiwiValue) {
    let entry = kv_obj([
        ("variableSetID", kv_obj([("guid", mk_guid(1, SET))])),
        ("variableModeID", mk_guid(1, mode)),
    ]);
    let entries = KiwiValue::Array(vec![entry]);
    ("variableModeBySetMap", kv_obj([("entries", entries)]))
}

/// A green fill style and a colour variable that is red in its light default mode and green in the dark one.
fn resources() -> [KiwiValue; 3] {
    let style = vec![("styleType", KiwiValue::enum_named("FILL")), fill(GREEN)];
    let modes = [(LIGHT, "light"), (DARK, "dark")].map(|(id, name)| {
        kv_obj([
            ("id", mk_guid(1, id)),
            ("name", KiwiValue::String(name.to_owned())),
            ("sortPosition", KiwiValue::String(format!("a{id:04}"))),
        ])
    });
    let values = [(LIGHT, RED), (DARK, GREEN)].map(|(mode, rgb)| {
        let data = kv_obj([
            ("value", kv_obj([("colorValue", color(rgb, 1.0))])),
            ("dataType", KiwiValue::enum_named("COLOR")),
            ("resolvedDataType", KiwiValue::enum_named("COLOR")),
        ]);
        kv_obj([("modeID", mk_guid(1, mode)), ("variableData", data)])
    });
    let values = KiwiValue::Array(values.to_vec());
    let variable = vec![
        ("variableSetID", kv_obj([("guid", mk_guid(1, SET))])),
        ("variableResolvedType", KiwiValue::enum_named("COLOR")),
        ("variableDataValues", kv_obj([("entries", values)])),
    ];
    let modes = vec![("variableSetModes", KiwiValue::Array(modes.to_vec()))];
    [
        layer(STYLE, INTERNAL_PAGE, "RECTANGLE", style),
        layer(SET, INTERNAL_PAGE, "VARIABLE_SET", modes),
        layer(VARIABLE, INTERNAL_PAGE, "VARIABLE", variable),
    ]
}

fn fig(nodes: Vec<KiwiValue>) -> Vec<u8> {
    let page = vec![("parentIndex", mk_pi(0, 0, "!"))];
    let internal = vec![
        ("parentIndex", mk_pi(0, 0, "#")),
        ("internalOnly", KiwiValue::Bool(true)),
    ];
    let mut all = vec![
        mk_nc(0, 0, "DOCUMENT", "Document", vec![]),
        mk_nc(1, PAGE, "CANVAS", "Page 1", page),
        mk_nc(1, INTERNAL_PAGE, "CANVAS", "Internal Only Canvas", internal),
    ];
    all.extend(resources());
    all.extend(nodes);
    encode_test_fig(all, vec![])
}

fn draw(fig: &[u8], local: u32) -> RasterOutput {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("in.fig"), fig).expect("write fig");
    DesignEngine::new(dir.path())
        .expect("engine")
        .render_direct(
            "in.fig",
            Some(&format!("1:{local}")),
            &RenderRequest::default(),
        )
        .unwrap_or_else(|err| panic!("render 1:{local}: {err}"))
        .output
}

fn pixel(image: &RgbaImage, (x, y): (u32, u32)) -> [u8; 4] {
    let at = (y * image.width + x) as usize * 4;
    image.pixels[at..at + 4].try_into().expect("four bytes")
}

fn opaque(rgb: [f32; 3]) -> [u8; 4] {
    let [r, g, b] = rgb.map(|channel| (channel * 255.0) as u8);
    [r, g, b, 255]
}

fn has(image: &RgbaImage, rgb: [f32; 3]) -> bool {
    let (pixels, _) = image.pixels.as_chunks::<4>();
    pixels.contains(&opaque(rgb))
}

/// Which corners are cut off; the image must be a layer of the default size filled with `rgb`.
fn cut_corners(image: &RgbaImage, rgb: [f32; 3]) -> [bool; 4] {
    assert_eq!((image.width, image.height), SIZE);
    assert_eq!(pixel(image, CENTRE), opaque(rgb));
    CORNERS.map(|corner| {
        let found = pixel(image, corner);
        assert!(
            found == opaque(rgb) || found[3] == 0,
            "{corner:?}: {found:?}"
        );
        found[3] == 0
    })
}

#[test]
fn a_row_with_only_a_fill_style_repaints_the_layer() {
    let bytes = fig(vec![
        symbol(10, vec![]),
        rect(11, 10, vec![fill(BLUE)]),
        instance(40, 10, vec![row(11, vec![fill_style(STYLE)])], vec![]),
        instance(41, 10, vec![], vec![]),
    ]);
    let styled = draw(&bytes, 40).image;
    assert_eq!(cut_corners(&styled, GREEN), [false; 4]);
    assert!(!has(&styled, BLUE));
    assert_eq!(cut_corners(&draw(&bytes, 41).image, BLUE), [false; 4]);
}

#[test]
fn rows_round_corners_and_clear_effects() {
    let all = vec![radius(20.0), no_effects()];
    let one = vec![("rectangleTopLeftCornerRadius", float(20.0)), no_effects()];
    let bytes = fig(vec![
        symbol(10, vec![]),
        rect(11, 10, vec![fill(BLUE), shadow()]),
        instance(40, 10, vec![row(11, all)], vec![]),
        instance(41, 10, vec![row(11, one)], vec![]),
        instance(42, 10, vec![], vec![]),
    ]);
    assert_eq!(cut_corners(&draw(&bytes, 40).image, BLUE), [true; 4]);
    let one = cut_corners(&draw(&bytes, 41).image, BLUE);
    assert_eq!(one, [true, false, false, false]);
    let plain = draw(&bytes, 42).image;
    assert!(plain.width > SIZE.0, "the shadow of the master is gone");
}

#[test]
fn what_an_instance_record_clears_does_not_come_back_from_the_master() {
    let cleared = vec![fill(GREEN), radius(0.0), no_effects()];
    let bytes = fig(vec![
        symbol(10, vec![fill(RED), radius(20.0), shadow()]),
        instance(40, 10, vec![], cleared),
        instance(41, 10, vec![], vec![fill(GREEN)]),
        instance(42, 10, vec![], vec![]),
    ]);
    for local in [40, 41] {
        let image = draw(&bytes, local).image;
        assert_eq!(cut_corners(&image, GREEN), [false; 4], "1:{local}");
    }
    let unpainted = draw(&bytes, 42).image;
    assert_eq!((unpainted.width, unpainted.height), SIZE);
    assert!(unpainted.pixels.iter().all(|byte| *byte == 0));
}

#[test]
fn a_swapped_instance_takes_the_look_of_its_new_master() {
    let swap = row(31, vec![("overriddenSymbolID", mk_guid(1, 20))]);
    let bytes = fig(vec![
        symbol(10, vec![fill(RED)]),
        symbol(20, vec![fill(GREEN), radius(20.0)]),
        symbol(30, vec![]),
        instance_in(30, 31, 10, vec![], vec![fill(RED)]),
        instance(40, 30, vec![swap], vec![]),
        instance(41, 30, vec![], vec![]),
    ]);
    let swapped = draw(&bytes, 40).image;
    assert_eq!(cut_corners(&swapped, GREEN), [true; 4]);
    assert!(!has(&swapped, RED));
    assert_eq!(cut_corners(&draw(&bytes, 41).image, RED), [false; 4]);
}

#[test]
fn pinned_modes_of_rows_and_instances_recolour_bound_layers() {
    let bound = || vec![paint(RED, Some(VARIABLE))];
    let bytes = fig(vec![
        symbol(10, vec![]),
        layer(11, 10, "FRAME", vec![]),
        rect(12, 11, bound()),
        symbol(20, vec![pin(DARK)]),
        rect(21, 20, bound()),
        instance(40, 10, vec![row(11, vec![pin(DARK)])], vec![]),
        instance(41, 10, vec![], vec![]),
        instance(42, 20, vec![], vec![pin(LIGHT)]),
        instance(43, 20, vec![], vec![]),
    ]);
    // 42 pins against its master, and 43 leaves the pin of its master alone.
    for (local, expected) in [(40, GREEN), (41, RED), (42, RED), (43, GREEN)] {
        let image = draw(&bytes, local).image;
        assert_eq!(pixel(&image, CENTRE), opaque(expected), "1:{local}");
    }
}

/// The override rows of instance `1:local`; `fig` is a bare container or an archive.
fn wire_rows(fig: &[u8], local: u32) -> Vec<KiwiValue> {
    let unzipped;
    let canvas = if fig.starts_with(b"PK") {
        let mut archive = read_zip_archive(fig).expect("read fig zip");
        unzipped = archive.remove("canvas.fig").expect("canvas.fig");
        unzipped.as_slice()
    } else {
        fig
    };
    let container = decode_fig_container(canvas).expect("container");
    let schema = decode_binary_schema(&container.schema_raw).expect("schema");
    let message = decode_message(&schema, "Message", &container.data_raw).expect("message");
    let nodes = message.field("nodeChanges").and_then(KiwiValue::as_array);
    let guid = mk_guid(1, local);
    let node = nodes
        .expect("nodeChanges")
        .iter()
        .find(|node| node.field("guid") == Some(&guid))
        .expect("instance record");
    let data = node.field("symbolData").expect("symbolData");
    let rows = data.field("symbolOverrides").and_then(KiwiValue::as_array);
    rows.expect("symbolOverrides").to_vec()
}

#[test]
fn an_editable_import_reports_the_fields_it_ignores_and_exports_them_unchanged() {
    let stated = vec![fill_style(STYLE), radius(20.0), pin(DARK)];
    let ignored = stated.len() as u64;
    let bytes = fig(vec![
        symbol(10, vec![]),
        rect(11, 10, vec![fill(BLUE)]),
        instance(40, 10, vec![row(11, stated)], vec![]),
    ]);
    let compiler = KiwiFigCompiler::new();
    let (doc, assets) = compiler.import_fig(&bytes).expect("import");
    assert_eq!(doc.nodes[&NodeId::new("1:40")].instance_overrides, []);
    let preserved = doc.preserved.as_ref().expect("preserved");
    let entries = preserved.import_diagnostics().entries();
    assert_eq!(entries.get(IGNORED).map(|entry| entry.count), Some(ignored));

    let exported = compiler.compile_fig(&doc, &assets, None).expect("export");
    let rows = wire_rows(&bytes, 40);
    assert_eq!(rows.len(), 1);
    assert_eq!(wire_rows(&exported, 40), rows);

    let drawn = draw(&bytes, 40);
    assert_eq!(cut_corners(&drawn.image, GREEN), [true; 4]);
    let codes: Vec<_> = drawn.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert!(!codes.contains(&IGNORED), "{codes:?}");
}

const AUTHORED: &str = r##"design "Look" version=1 {
  tokens "Theme" modes=[light, dark] {
    color ink = #2563eb dark=#f59e0b
    space inset = 12
  }
  component "Card" id="card" w=120 h=60 layout=row p=$Theme.inset radius=14 fill=$Theme.ink {
    shadow x=0 y=4 blur=6 spread=0 color=#00000080
    rect "Dot" id="card.dot" w=20 h=20 fill=#dc2626
  }
  component "Pinned" id="pinned" w=60 h=40 fill=$Theme.ink {
    mode "Theme" = light
  }
  artboard "Screen" id="screen" w=420 h=240 fill=#ffffff {
    instance "Plain" id="plain" component="card" x=20 y=20
    instance "Square" id="square" component="card" x=160 y=20 radius=2
    instance "Flush" id="flush" component="card" x=20 y=110 pl=0
    instance "Dark" id="dark" component="card" x=160 y=110 {
      mode "Theme" = dark
    }
    instance "Both" id="both" component="pinned" x=300 y=20 {
      mode "Theme" = dark
    }
  }
}
"##;

#[test]
fn instances_compiled_by_akort_keep_inheriting_and_draw_as_from_source() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("doc.akdesign"), AUTHORED).expect("write source");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let artifact = engine
        .compile_to_fig("doc.akdesign", None, None)
        .expect("compile");
    let compiled = std::fs::read(dir.path().join(&artifact.path)).expect("read artifact");
    std::fs::write(dir.path().join("out.fig"), compiled).expect("write out.fig");

    let request = RenderRequest::default();
    let render = |file: &str| {
        let result = engine.render_direct(file, Some("screen"), &request);
        result.expect("direct render").output.image
    };
    let source = render("doc.akdesign");
    for (at, expected) in [
        ((80, 70), [0x25, 0x63, 0xeb, 255]),
        ((24, 42), [0x25, 0x63, 0xeb, 255]),
        ((24, 130), [0xdc, 0x26, 0x26, 255]),
        ((220, 160), [0xf5, 0x9e, 0x0b, 255]),
        ((330, 40), [0x25, 0x63, 0xeb, 255]),
    ] {
        assert_eq!(pixel(&source, at), expected, "{at:?}");
    }

    let through_fig = engine
        .render("doc.akdesign", Some("screen"), &request)
        .expect("compiled render")
        .output
        .image;
    for (name, image) in [("render", through_fig), ("out.fig", render("out.fig"))] {
        assert_eq!((image.width, image.height), (source.width, source.height));
        assert!(image.pixels == source.pixels, "{name} differs from source");
    }
}
