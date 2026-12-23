//! Paint alpha and text decorations (lane p0-g).
use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::{
    AkDesignDocument, AssetStore, ColorRgba, NodeRecord, RenderBackend, RgbaImage,
};
use akort_design::kiwi::{
    KiwiFigCompiler, KiwiValue, decode_binary_schema, decode_fig_container, decode_message,
    read_zip_archive,
};
use akort_design::traits::FigCompiler;
use tempfile::TempDir;

/// Alpha of an `..80` and a `..40` hex colour.
const HALF: f32 = 128.0 / 255.0;
const QUARTER: f32 = 64.0 / 255.0;
const SIZE: f32 = 16.0;
const UNDERLINE: f32 = 0.19887;
const STRIKETHROUGH: f32 = -0.32742;
const THICKNESS: f32 = 0.06818;

struct Workspace {
    dir: TempDir,
    engine: DesignEngine,
    fig: Vec<u8>,
}

/// Compiles `body` inside a white artboard and publishes the artifact as `out.fig`.
fn workspace(body: &str) -> Workspace {
    let source = format!(
        r##"design "PaintText" version=1 {{
  tokens "Theme" modes=[light] {{
    color dim = #ff000040
  }}
  artboard "Screen" id="screen" w=420 h=240 fill=#ffffff {{
{body}
  }}
}}
"##
    );
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("doc.akdesign"), source).expect("write source");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let artifact = engine
        .compile_to_fig("doc.akdesign", None, None)
        .expect("compile to fig");
    let fig = std::fs::read(dir.path().join(&artifact.path)).expect("read artifact");
    std::fs::write(dir.path().join("out.fig"), &fig).expect("write out.fig");
    Workspace { dir, engine, fig }
}

impl Workspace {
    fn render(&self, file: &str) -> RgbaImage {
        assert!(self.dir.path().join(file).is_file(), "missing {file}");
        let req = RenderRequest {
            backend: RenderBackend::Cpu,
            ..RenderRequest::default()
        };
        self.engine
            .render_direct(file, Some("screen"), &req)
            .unwrap_or_else(|err| panic!("render {file}: {err}"))
            .output
            .image
    }
}

struct Wire(Vec<KiwiValue>);

impl Wire {
    fn decode(fig: &[u8]) -> Self {
        let zip = read_zip_archive(fig).expect("read fig zip");
        let container = decode_fig_container(&zip["canvas.fig"]).expect("decode canvas.fig");
        let schema = decode_binary_schema(&container.schema_raw).expect("decode schema");
        let msg = decode_message(&schema, "Message", &container.data_raw).expect("decode message");
        Self(list(&msg, "nodeChanges").to_vec())
    }

    fn named(&self, name: &str) -> &KiwiValue {
        self.0
            .iter()
            .find(|nc| nc.field("name").and_then(KiwiValue::as_str) == Some(name))
            .unwrap_or_else(|| panic!("node change `{name}`"))
    }
}

fn field<'a>(value: &'a KiwiValue, name: &str) -> &'a KiwiValue {
    value
        .field(name)
        .unwrap_or_else(|| panic!("field `{name}` in {value:?}"))
}

fn list<'a>(value: &'a KiwiValue, name: &str) -> &'a [KiwiValue] {
    field(value, name)
        .as_array()
        .unwrap_or_else(|| panic!("array `{name}`"))
}

fn num(value: &KiwiValue, name: &str) -> f32 {
    field(value, name)
        .as_f32()
        .unwrap_or_else(|| panic!("float `{name}`"))
}

fn uint(value: &KiwiValue, name: &str) -> u32 {
    field(value, name)
        .as_u32()
        .unwrap_or_else(|| panic!("uint `{name}`"))
}

fn close(actual: f32, expected: f32, what: &str) {
    assert!(
        (actual - expected).abs() < 1e-3,
        "{what}: {actual} != {expected}"
    );
}

fn only<'a>(owner: &'a KiwiValue, key: &str) -> &'a KiwiValue {
    let paints = list(owner, key);
    assert_eq!(paints.len(), 1, "{key}: {paints:?}");
    &paints[0]
}

/// Checks a solid paint's rgb, colour alpha of 1 and paint opacity.
fn assert_solid(paint: &KiwiValue, rgb: [f32; 3], opacity: f32, what: &str) {
    let color = field(paint, "color");
    for (channel, expected) in ["r", "g", "b"].into_iter().zip(rgb) {
        close(num(color, channel), expected, what);
    }
    close(num(color, "a"), 1.0, &format!("{what} color.a"));
    close(num(paint, "opacity"), opacity, &format!("{what} opacity"));
}

#[test]
fn solid_paint_alpha_moves_into_paint_opacity_on_the_wire() {
    let ws = workspace(
        r##"    rect "opaque" id="opaque" x=0 y=0 w=20 h=20 { fill #ff0000 opacity=0.5 }
    rect "literal" id="literal" x=30 y=0 w=20 h=20 { fill #00ff0080 }
    rect "literal.half" id="literal.half" x=60 y=0 w=20 h=20 { fill #00ff0080 opacity=0.5 }
    rect "token" id="token" x=90 y=0 w=20 h=20 { fill $dim opacity=0.5 }
    rect "stroked" id="stroked" x=120 y=0 w=20 h=20 { stroke #0000ff80 opacity=0.5 width=4 }
    rect "gradient" id="gradient" x=150 y=0 w=20 h=20 { fill linear(#ff000080 0, #0000ff 1) }"##,
    );
    let wire = Wire::decode(&ws.fig);
    let fill = |name: &str| only(wire.named(name), "fillPaints");

    assert_solid(fill("opaque"), [1.0, 0.0, 0.0], 0.5, "opaque");
    assert_solid(fill("literal"), [0.0, 1.0, 0.0], HALF, "literal");
    assert_solid(
        fill("literal.half"),
        [0.0, 1.0, 0.0],
        HALF * 0.5,
        "literal.half",
    );
    // A bound paint takes the variable alpha, not alpha times authored opacity.
    assert_solid(fill("token"), [1.0, 0.0, 0.0], QUARTER, "token");
    assert!(fill("token").field("colorVar").is_some(), "colorVar kept");
    assert_solid(
        only(wire.named("stroked"), "strokePaints"),
        [0.0, 0.0, 1.0],
        HALF * 0.5,
        "stroke",
    );

    let gradient = fill("gradient");
    close(num(gradient, "opacity"), 1.0, "gradient opacity");
    let stops = list(gradient, "stops");
    assert_eq!(stops.len(), 2);
    close(num(field(&stops[0], "color"), "a"), HALF, "stop 0 alpha");
    close(num(field(&stops[1], "color"), "a"), 1.0, "stop 1 alpha");
}

fn import(fig: &[u8]) -> AkDesignDocument {
    KiwiFigCompiler::new()
        .import_fig(fig)
        .expect("import fig")
        .0
}

fn node_named<'a>(doc: &'a AkDesignDocument, name: &str) -> &'a NodeRecord {
    doc.nodes
        .values()
        .find(|n| n.name == name)
        .unwrap_or_else(|| panic!("no node `{name}`"))
}

fn assert_alpha(color: Option<ColorRgba>, expected: f32, what: &str) {
    close(color.expect(what).a, expected, what);
}

#[test]
fn text_colour_alpha_survives_import_and_dirty_reexport_once() {
    let ws = workspace(
        r##"    text "plain " name="label" id="label" x=0 y=0 w=200 h=30 font="Inter" size=16 color=#ff000080 {
      span "tinted" color=#0000ff40
    }"##,
    );
    let assert_wire = |fig: &[u8], stage: &str| {
        let wire = Wire::decode(fig);
        let label = wire.named("label");
        assert_solid(only(label, "fillPaints"), [1.0, 0.0, 0.0], HALF, stage);
        let table = list(field(label, "textData"), "styleOverrideTable");
        assert_eq!(table.len(), 1, "{stage}: {table:?}");
        assert_solid(
            only(&table[0], "fillPaints"),
            [0.0, 0.0, 1.0],
            QUARTER,
            stage,
        );
    };
    let assert_ir = |doc: &AkDesignDocument| {
        // A translucent node paint imports as a fill; only an opaque one becomes the default colour.
        let node = node_named(doc, "label");
        assert_eq!(node.fills.len(), 1, "{:?}", node.fills);
        close(node.fills[0].opacity, HALF, "fill opacity");
        let text = node.text.as_ref().expect("text");
        assert_eq!(text.runs.len(), 1);
        assert_alpha(text.runs[0].style.color, QUARTER, "span alpha");
    };
    assert_wire(&ws.fig, "authored");

    let mut doc = import(&ws.fig);
    assert_ir(&doc);
    let id = node_named(&doc, "label").id.clone();
    doc.nodes.get_mut(&id).expect("label").opacity = 0.5;
    let again = KiwiFigCompiler::new()
        .compile_fig(&doc, &AssetStore::new(), None)
        .expect("re-export edited document");
    close(
        num(Wire::decode(&again).named("label"), "opacity"),
        0.5,
        "edit reached the wire",
    );
    assert_wire(&again, "dirty re-export");
    assert_ir(&import(&again));
}

#[test]
fn translucent_paints_render_identically_after_fig_round_trip() {
    let ws = workspace(
        r##"    rect "box" id="box" x=10 y=10 w=120 h=80 {
      fill #ff000080
      stroke #0000ff80 width=8
    }
    rect "bound" id="bound" x=150 y=10 w=80 h=80 { fill $dim }
    text "Translucent" id="t1" x=10 y=110 w=300 h=50 font="Inter" size=32 color=#00800080
    text "Bound ink" id="t2" x=10 y=170 w=300 h=50 font="Inter" size=32 color=$dim"##,
    );
    let direct = ws.render("doc.akdesign");
    let compiled = ws.render("out.fig");
    let inked = direct
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[..3] != [255, 255, 255] && p[3] != 0)
        .count();
    assert!(inked > 1000, "image is nearly empty: {inked} inked pixels");
    assert_eq!(
        (direct.width, direct.height),
        (compiled.width, compiled.height)
    );
    let differing = direct
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(compiled.pixels.as_chunks::<4>().0)
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(differing, 0, "differing pixels after round trip");
}

struct Glyph {
    index: usize,
    x: f32,
    y: f32,
    right: f32,
}

fn glyphs(derived: &KiwiValue) -> Vec<Glyph> {
    list(derived, "glyphs")
        .iter()
        .map(|g| {
            let position = field(g, "position");
            let x = num(position, "x");
            Glyph {
                index: uint(g, "firstCharacter") as usize,
                x,
                y: num(position, "y"),
                right: x + num(g, "advance") * num(g, "fontSize"),
            }
        })
        .collect()
}

/// Expected rect over the glyphs of the ASCII byte range `chars` of `content`.
fn expected_rect(all: &[Glyph], content: &str, chars: std::ops::Range<usize>, k: f32) -> [f32; 4] {
    let segment: Vec<&Glyph> = all.iter().filter(|g| chars.contains(&g.index)).collect();
    let first = segment.first().expect("segment has glyphs");
    let last = segment
        .iter()
        .rfind(|g| content.as_bytes()[g.index] != b' ')
        .expect("segment has ink");
    [
        first.x,
        (first.y + 0.5).floor() + k * SIZE,
        last.right - first.x,
        THICKNESS * SIZE,
    ]
}

fn assert_rects(entry: &KiwiValue, expected: &[[f32; 4]]) {
    let rects = list(entry, "rects");
    assert_eq!(rects.len(), expected.len(), "{rects:?}");
    for (rect, want) in rects.iter().zip(expected) {
        for (key, value) in ["x", "y", "w", "h"].into_iter().zip(want) {
            close(num(rect, key), *value, key);
        }
        assert!(num(rect, "w") > 0.0);
    }
}

fn decoration(derived: &KiwiValue, style_id: u32) -> &KiwiValue {
    list(derived, "decorations")
        .iter()
        .find(|d| uint(d, "styleID") == style_id)
        .unwrap_or_else(|| panic!("no decoration for style {style_id}"))
}

#[test]
fn two_line_underline_has_one_rect_per_line_without_trailing_space() {
    let ws = workspace(
        r##"    text "alpha beta \ngamma delta " name="lines" id="lines" x=0 y=0 w=400 h=80 font="Inter" size=16 decoration=underline"##,
    );
    let content = "alpha beta \ngamma delta ";
    let wire = Wire::decode(&ws.fig);
    let derived = field(wire.named("lines"), "derivedTextData");
    let all = glyphs(derived);
    assert_eq!(list(derived, "decorations").len(), 1);
    let break_at = content.find('\n').expect("newline");
    let first = expected_rect(&all, content, 0..break_at, UNDERLINE);
    let second = expected_rect(&all, content, break_at + 1..content.len(), UNDERLINE);
    assert!(second[1] > first[1], "second line sits lower");
    close(first[3], 1.09088, "thickness");
    assert_rects(decoration(derived, 0), &[first, second]);
}

#[test]
fn mixed_decorations_are_keyed_by_character_style_id() {
    let content = "aa bb cc dd ee";
    let ws = workspace(
        r##"    text "aa " name="mixed" id="mixed" x=0 y=0 w=400 h=40 font="Inter" size=16 {
      span "bb" decoration=underline
      span " cc "
      span "dd" decoration=strikethrough
      span " ee"
    }"##,
    );
    let wire = Wire::decode(&ws.fig);
    let node = wire.named("mixed");
    let ids: Vec<u32> = list(field(node, "textData"), "characterStyleIDs")
        .iter()
        .map(|v| v.as_u32().expect("style id"))
        .collect();
    assert_eq!(ids.len(), content.len());
    let derived = field(node, "derivedTextData");
    let all = glyphs(derived);
    assert_eq!(list(derived, "decorations").len(), 2);
    let (under, strike) = (ids[3], ids[9]);
    assert!(under != 0 && strike != 0 && under != strike, "{ids:?}");
    assert_eq!((ids[4], ids[10]), (under, strike));
    assert_rects(
        decoration(derived, under),
        &[expected_rect(&all, content, 3..5, UNDERLINE)],
    );
    assert_rects(
        decoration(derived, strike),
        &[expected_rect(&all, content, 9..11, STRIKETHROUGH)],
    );
}

#[test]
fn default_strikethrough_is_emitted_and_plain_text_has_no_key() {
    let ws = workspace(
        r##"    text "Struck out" name="struck" id="struck" x=0 y=0 w=300 h=30 font="Inter" size=16 decoration=strikethrough
    text "Plain text" name="plain" id="plain" x=0 y=40 w=300 h=30 font="Inter" size=16"##,
    );
    let wire = Wire::decode(&ws.fig);
    let struck = field(wire.named("struck"), "derivedTextData");
    assert_eq!(list(struck, "decorations").len(), 1);
    assert_rects(
        decoration(struck, 0),
        &[expected_rect(
            &glyphs(struck),
            "Struck out",
            0..10,
            STRIKETHROUGH,
        )],
    );
    let plain = field(wire.named("plain"), "derivedTextData");
    assert!(plain.field("decorations").is_none(), "{plain:?}");
}
