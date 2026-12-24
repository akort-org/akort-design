//! Authored `.akdesign` direct render vs compiled `.fig` re-import parity.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use akort_design::engine::{DesignEngine, MatrixSweepOptions, RenderRequest};
use akort_design::error::DesignError;
use akort_design::fixtures;
use akort_design::ir::{
    AkDesignDocument, INTERNAL_COMPONENTS_PAGE_ID, NodeId, NodeKind, NodeRecord, ParseMode,
    ResolvedView, RgbaImage, ThemeOverlay,
};
use akort_design::kiwi::{
    KiwiValue, decode_binary_schema, decode_commands_blob, decode_fig_container, decode_message,
    import_fig, read_zip_archive,
};
use akort_design::lang::AkDesignParser;
use akort_design::layout::TaffyLayoutEngine;
use akort_design::linker::{link_project, load_project_graph};
use akort_design::scene::expand_scene;
use akort_design::text_icons::CosmicTextShaper;
use akort_design::traits::{DesignService as _, LayoutEngine as _};
use akort_design::variables::resolve_view_bindings;
use tempfile::TempDir;

use crate::common::write_workspace_file;

const BOX_TOLERANCE: f32 = 0.01;

struct Workspace {
    dir: TempDir,
    engine: DesignEngine,
}

impl Workspace {
    fn new(files: &[(&str, &str)]) -> Self {
        let dir = TempDir::new().expect("tempdir");
        for (path, source) in files {
            write_workspace_file(dir.path(), path, source.as_bytes());
        }
        let engine = DesignEngine::new(dir.path()).expect("engine");
        Self { dir, engine }
    }

    fn single(source: &str) -> Self {
        Self::new(&[("doc.akdesign", source)])
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    /// Compiles `entry` and copies the artifact to `out`, returning the fig bytes.
    fn compile(&self, entry: &str, out: &str) -> Vec<u8> {
        let artifact = self
            .engine
            .compile_to_fig(entry, None, None)
            .unwrap_or_else(|err| panic!("compile `{entry}`: {err}"));
        self.publish(&artifact.path, out)
    }

    fn publish(&self, artifact_path: &str, out: &str) -> Vec<u8> {
        let bytes = std::fs::read(self.root().join(artifact_path)).expect("read artifact");
        write_workspace_file(self.root(), out, &bytes);
        bytes
    }

    fn render(&self, file: &str, node: &str, overlay: Option<ThemeOverlay>) -> RgbaImage {
        let req = RenderRequest {
            overlay,
            ..RenderRequest::default()
        };
        self.engine
            .render_direct(file, Some(node), &req)
            .unwrap_or_else(|err| panic!("render `{node}` of `{file}`: {err}"))
            .output
            .image
    }

    /// Resolved boxes of every node on a visible page, keyed by node name.
    fn boxes(&self, file: &str) -> BTreeMap<String, Vec<[f32; 4]>> {
        if file.ends_with(".fig") {
            let bytes = std::fs::read(self.root().join(file)).expect("read fig");
            return resolved_boxes(&import_fig(&bytes).expect("import fig").0);
        }
        let graph = load_project_graph(
            self.engine.fs(),
            &AkDesignParser::new(),
            file,
            ParseMode::LosslessImport,
        )
        .expect("load graph");
        resolved_boxes(&link_project(graph).expect("link").document)
    }

    fn assert_parity(&self, entry: &str, node: &str, layout_names: &[&str]) -> AkDesignDocument {
        let fig = self.compile(entry, "out.fig");
        if !layout_names.is_empty() {
            let authored = self.boxes(entry);
            let imported = self.boxes("out.fig");
            for name in layout_names {
                assert_same_boxes(name, &authored, &imported);
            }
        }
        let direct = self.render(entry, node, None);
        let compiled = self.render("out.fig", node, None);
        assert_same_pixels(&direct, &compiled);
        import_fig(&fig).expect("import compiled fig").0
    }
}

fn resolved_boxes(doc: &AkDesignDocument) -> BTreeMap<String, Vec<[f32; 4]>> {
    let shaper = CosmicTextShaper::new();
    let mut out: BTreeMap<String, Vec<[f32; 4]>> = BTreeMap::new();
    for page in &doc.pages {
        if page.id.as_str() == INTERNAL_COMPONENTS_PAGE_ID {
            continue;
        }
        let instances = expand_scene(doc, &page.id).expect("expand");
        let (tokens, bindings) =
            resolve_view_bindings(doc, &instances, None).expect("resolve bindings");
        let resolved = ResolvedView {
            tokens,
            bindings,
            instances,
            ..ResolvedView::default()
        };
        let layout = TaffyLayoutEngine
            .compute_layout(doc, &page.id, &resolved, &shaper)
            .expect("layout");
        for (occurrence, b) in layout {
            if let Some(instance) = resolved.instances.get(&occurrence) {
                out.entry(instance.effective_node.name.clone())
                    .or_default()
                    .push([b.x, b.y, b.width, b.height]);
            }
        }
    }
    out
}

fn assert_same_boxes(
    name: &str,
    authored: &BTreeMap<String, Vec<[f32; 4]>>,
    imported: &BTreeMap<String, Vec<[f32; 4]>>,
) {
    let a = authored
        .get(name)
        .unwrap_or_else(|| panic!("no authored box for `{name}`: {:?}", authored.keys()));
    let b = imported
        .get(name)
        .unwrap_or_else(|| panic!("no imported box for `{name}`: {:?}", imported.keys()));
    let close = a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(p, q)| p.iter().zip(q).all(|(u, v)| (u - v).abs() <= BOX_TOLERANCE));
    assert!(close, "boxes [x,y,w,h] of `{name}` differ: {a:?} vs {b:?}");
}

fn box_width(boxes: &BTreeMap<String, Vec<[f32; 4]>>, name: &str) -> f32 {
    boxes
        .get(name)
        .unwrap_or_else(|| panic!("no box for `{name}`: {:?}", boxes.keys()))[0][2]
}

fn assert_same_pixels(direct: &RgbaImage, compiled: &RgbaImage) {
    assert!(
        direct
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p != &direct.pixels[..4]),
        "direct render is uniform; comparison would be vacuous"
    );
    assert_eq!(
        (direct.width, direct.height),
        (compiled.width, compiled.height),
        "render dimensions differ"
    );
    let differing: Vec<(usize, usize)> = direct
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(compiled.pixels.as_chunks::<4>().0)
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, _)| (i % direct.width as usize, i / direct.width as usize))
        .collect();
    let xs = differing.iter().map(|p| p.0);
    let ys = differing.iter().map(|p| p.1);
    assert!(
        differing.is_empty(),
        "{} differing RGBA pixels, direct vs compiled, within x {:?}..={:?} y {:?}..={:?}",
        differing.len(),
        xs.clone().min(),
        xs.max(),
        ys.clone().min(),
        ys.max()
    );
}

fn node_named<'a>(doc: &'a AkDesignDocument, name: &str) -> &'a NodeRecord {
    doc.nodes
        .values()
        .find(|n| n.name == name)
        .unwrap_or_else(|| {
            let names: Vec<_> = doc.nodes.values().map(|n| &n.name).collect();
            panic!("no node named `{name}` in {names:?}")
        })
}

fn assert_binding(node: &NodeRecord, token: &str) {
    let fields = &node.variable_bindings.fields;
    let color_token = node
        .text
        .as_ref()
        .and_then(|t| t.default_style.color_token.as_ref());
    assert!(
        fields.values().chain(color_token).any(|v| v == token
            || v.ends_with(&format!("/{token}"))
            || v.ends_with(&format!(".{token}"))),
        "node `{}` lost binding to `{token}`: {fields:?} color_token={color_token:?}",
        node.name
    );
}

// ---------- 1. fill= / color= conflicts ----------

fn conflict_source(attrs: &str) -> String {
    format!(
        r##"design "Conflict" version=1 {{
  tokens "Theme" modes=[light] {{
    color ink = #ff0000
    color sky = #0000ff
  }}
  styles {{
    paint brand fill=#ff0000
  }}
  artboard "Screen" id="screen" w=200 h=80 fill=#ffffff {{
    text "Conflicted" id="conflict.label" font="Inter" size=20 {attrs}
  }}
}}
"##
    )
}

fn assert_conflict_rejected(attrs: &str) {
    let ws = Workspace::single(&conflict_source(attrs));
    match ws.engine.compile_to_fig("doc.akdesign", None, None) {
        Err(DesignError::Validation(msg)) => assert!(
            msg.contains("conflict.label") || msg.contains("Conflicted"),
            "`{attrs}`: error must name the node: {msg}"
        ),
        other => panic!("`{attrs}`: expected Validation error, got {other:?}"),
    }
}

#[test]
fn conflicting_literal_fill_and_color_fails_compile() {
    assert_conflict_rejected("fill=#ff0000 color=#0000ff");
}

#[test]
fn conflicting_token_fill_and_color_fails_compile() {
    assert_conflict_rejected("fill=$ink color=$sky");
}

#[test]
fn conflicting_style_fill_and_color_fails_compile() {
    assert_conflict_rejected("fill=@brand color=#0000ff");
}

#[test]
fn matching_fill_and_color_pairs_compile() {
    for attrs in [
        "fill=#ff0000 color=#ff0000",
        "fill=$ink color=$ink",
        "fill=@brand color=#ff0000",
    ] {
        let ws = Workspace::single(&conflict_source(attrs));
        if let Err(err) = ws.engine.compile_to_fig("doc.akdesign", None, None) {
            panic!("`{attrs}` must compile: {err}");
        }
    }
}

// ---------- 2. token-only shorthands ----------

fn token_source(body: &str) -> String {
    format!(
        r##"design "Tokens" version=1 {{
  tokens "Theme" modes=[light] {{
    radius card = 14
    space pad.a = 18
    space pad.b = 40
    size dot = 36
    size big = 28
    color ink = #b91c1c
  }}
  artboard "Screen" id="screen" w=320 h=200 fill=#ffffff layout=column gap=8 p=8 {{
{body}
  }}
}}
"##
    )
}

fn boxed(attrs: &str) -> String {
    token_source(&format!(
        r##"    frame "Box" id="box" w=hug h=hug layout=row fill=#2563eb {attrs} {{
      rect "Inner" id="box.inner" w=30 h=20 fill=#facc15
    }}"##
    ))
}

/// Parity of one token shorthand; returns the re-imported node.
fn token_parity(source: &str, name: &str) -> NodeRecord {
    let ws = Workspace::single(source);
    let doc = ws.assert_parity("doc.akdesign", "screen", &[name]);
    node_named(&doc, name).clone()
}

fn padding_of(node: &NodeRecord) -> [f32; 4] {
    let p = node
        .auto_layout
        .as_ref()
        .unwrap_or_else(|| panic!("`{}` has no auto layout", node.name))
        .padding;
    [p.top, p.right, p.bottom, p.left]
}

#[test]
fn token_radius_shorthand_round_trips() {
    let node = token_parity(&boxed("radius=$card p=10"), "Box");
    let r = node.corner_radii;
    assert_eq!(
        [r.top_left, r.top_right, r.bottom_right, r.bottom_left],
        [14.0; 4]
    );
    assert_binding(&node, "card");
}

#[test]
fn token_p_shorthand_round_trips() {
    let node = token_parity(&boxed("p=$pad.a"), "Box");
    assert_eq!(padding_of(&node), [18.0; 4]);
    assert_binding(&node, "pad.a");
}

#[test]
fn token_px_shorthand_round_trips() {
    let node = token_parity(&boxed("px=$pad.a"), "Box");
    assert_eq!(padding_of(&node), [0.0, 18.0, 0.0, 18.0]);
    assert_binding(&node, "pad.a");
}

#[test]
fn token_py_shorthand_round_trips() {
    let node = token_parity(&boxed("py=$pad.a"), "Box");
    assert_eq!(padding_of(&node), [18.0, 0.0, 18.0, 0.0]);
    assert_binding(&node, "pad.a");
}

#[test]
fn token_p_with_pl_override_round_trips() {
    let node = token_parity(&boxed("p=$pad.a pl=$pad.b"), "Box");
    assert_eq!(padding_of(&node), [18.0, 18.0, 18.0, 40.0]);
    assert_binding(&node, "pad.a");
    assert_binding(&node, "pad.b");
}

#[test]
fn token_size_shorthand_on_shape_round_trips() {
    let source = token_source(r##"    rect "Dot" id="dot" size=$dot fill=#2563eb"##);
    let node = token_parity(&source, "Dot");
    assert_eq!((node.width, node.height), (36.0, 36.0));
    assert_binding(&node, "dot");
}

#[test]
fn token_size_shorthand_on_text_round_trips() {
    let source = token_source(r##"    text "Big" id="big" font="Inter" size=$big color=#111111"##);
    let node = token_parity(&source, "Big");
    let size = node.text.as_ref().expect("text").default_style.font_size;
    assert_eq!(size, 28.0);
    assert_binding(&node, "big");
}

#[test]
fn token_color_shorthand_on_text_round_trips() {
    let source = token_source(r##"    text "Inked" id="inked" font="Inter" size=24 color=$ink"##);
    let node = token_parity(&source, "Inked");
    assert_binding(&node, "ink");
}

#[test]
fn literal_instance_radius_beats_component_token_radius() {
    let source = r##"design "Radius" version=1 {
  tokens "Theme" modes=[light] {
    radius card = 24
  }
  component "Card" id="card" w=120 h=60 radius=$card fill=#2563eb {
    rect "Mark" id="card.mark" x=50 y=25 w=10 h=10 fill=#facc15
  }
  page "Main" id="main" {
    artboard "Screen" id="screen" w=320 h=200 fill=#ffffff layout=column gap=8 p=8 {
      instance id="screen.sharp" name="Sharp" component="card" radius=2
      instance id="screen.round" name="Round" component="card"
    }
  }
}
"##;
    let ws = Workspace::single(source);
    let fig = ws.compile("doc.akdesign", "out.fig");
    let direct = ws.render("doc.akdesign", "screen", None);
    // Pixel (9, top+1) is outside a 24px corner but inside a 2px one.
    let pixel = |img: &RgbaImage, x: u32, y: u32| {
        let i = ((y * img.width + x) * 4) as usize;
        img.pixels[i..i + 4].to_vec()
    };
    assert_ne!(
        pixel(&direct, 9, 9),
        pixel(&direct, 9, 77),
        "direct render: literal radius=2 must win over radius=$card"
    );
    assert_same_pixels(&direct, &ws.render("out.fig", "screen", None));
    let doc = import_fig(&fig).expect("import").0;
    let r = node_named(&doc, "Sharp").corner_radii;
    assert_eq!(
        [r.top_left, r.top_right, r.bottom_right, r.bottom_left],
        [2.0; 4],
        "imported literal of the overriding instance"
    );
}

// ---------- 3. hug instances with text overrides ----------

const HUG_COMPONENTS: &str = r##"  component "Chip" id="chip" w=hug h=hug layout=row p=6 fill=#2563eb {
    text "Hi" id="chip.label" w=hug h=hug font="Inter" size=16 color=#ffffff
  }
  component "Holder" id="holder" w=hug h=hug layout=row p=5 fill=#16a34a {
    slot "body"
  }
  component "Wrap" id="wrap" w=hug h=hug layout=row p=7 fill=#dc2626 {
    instance id="wrap.chip" name="WrapChip" component="chip"
  }
  component "Outer" id="outer" w=hug h=hug layout=row p=9 fill=#7c3aed {
    instance id="outer.wrap" name="OuterWrap" component="wrap"
  }"##;

const LONG: &str = "A considerably longer label";

fn hug_parity(instances: &str, overridden: &str, plain: &str) {
    let source = format!(
        r##"design "Hug" version=1 {{
{HUG_COMPONENTS}
  page "Main" id="main" {{
    artboard "Screen" id="screen" w=640 h=300 fill=#ffffff layout=column gap=8 p=8 {{
{instances}
    }}
  }}
}}
"##
    );
    let ws = Workspace::single(&source);
    let authored = ws.boxes("doc.akdesign");
    let (long, short) = (
        box_width(&authored, overridden),
        box_width(&authored, plain),
    );
    assert!(
        long > short + 50.0,
        "authored override must widen the hug instance: {long} vs {short}"
    );
    ws.assert_parity("doc.akdesign", "screen", &[overridden, plain, "Screen"]);
}

#[test]
fn hug_instance_with_direct_text_override() {
    hug_parity(
        &format!(
            r##"      instance id="a" name="Changed" component="chip" {{
        override "chip.label" text="{LONG}"
      }}
      instance id="b" name="Plain" component="chip""##
        ),
        "Changed",
        "Plain",
    );
}

#[test]
fn hug_instance_with_text_override_inside_slot_fill() {
    hug_parity(
        &format!(
            r##"      instance id="a" name="Changed" component="holder" {{
        slot "body" {{
          instance id="a.chip" name="SlotChip" component="chip" {{
            override "chip.label" text="{LONG}"
          }}
        }}
      }}
      instance id="b" name="Plain" component="holder" {{
        slot "body" {{
          instance id="b.chip" name="PlainSlotChip" component="chip"
        }}
      }}"##
        ),
        "Changed",
        "Plain",
    );
}

#[test]
fn hug_instance_with_one_level_nested_text_override() {
    hug_parity(
        &format!(
            r##"      instance id="a" name="Changed" component="wrap" {{
        override "wrap.chip/chip.label" text="{LONG}"
      }}
      instance id="b" name="Plain" component="wrap""##
        ),
        "Changed",
        "Plain",
    );
}

#[test]
fn hug_instance_with_two_level_nested_text_override() {
    hug_parity(
        &format!(
            r##"      instance id="a" name="Changed" component="outer" {{
        override "outer.wrap/wrap.chip/chip.label" text="{LONG}"
      }}
      instance id="b" name="Plain" component="outer""##
        ),
        "Changed",
        "Plain",
    );
}

#[test]
fn component_set_variant_with_different_padding_round_trips() {
    let source = r##"design "Variants" version=1 {
  component-set "Btn" id="btn" {
    component "size=sm" id="btn.sm" w=hug h=hug layout=row p=4 fill=#2563eb {
      text "Go" id="btn.sm.label" w=hug h=hug font="Inter" size=16 color=#ffffff
    }
    component "size=lg" id="btn.lg" w=hug h=hug layout=row p=24 fill=#16a34a {
      text "Go" id="btn.lg.label" w=hug h=hug font="Inter" size=16 color=#ffffff
    }
  }
  page "Main" id="main" {
    artboard "Screen" id="screen" w=320 h=200 fill=#ffffff layout=column gap=8 p=8 {
      instance id="a" name="Large" component="btn" {
        override "size" = "lg"
      }
      instance id="b" name="Small" component="btn"
    }
  }
}
"##;
    let ws = Workspace::single(source);
    let authored = ws.boxes("doc.akdesign");
    assert!(
        box_width(&authored, "Large") > box_width(&authored, "Small") + 30.0,
        "lg variant padding must apply: {authored:?}"
    );
    ws.assert_parity("doc.akdesign", "screen", &["Large", "Small", "Screen"]);
}

// ---------- 4. unplaced transitively imported components ----------

const TOKENS_MOD: &str = r##"tokens "Theme" modes=[light, dark] {
  color bg = #ffffff dark=#101010
}
"##;

const MOD_B: &str = r##"component "BadgeB" id="b.root" w=hug h=hug layout=row p=4 fill=#3b82f6 {
  text "bee" id="b.label" font="Inter" size=14 color=#ffffff
}
"##;

const MOD_A: &str = r##"use "components/b.akdesign" as b

component "CardA" id="a.root" w=hug h=hug layout=row p=8 fill=#dc2626 {
  instance id="a.badge" name="BadgeInA" component="b::b.root"
}
"##;

const SCREEN: &str = r##"use "components/a.akdesign" as a
use "tokens/theme.akdesign" as tokens

artboard "Home" id="home" w=300 h=200 fill=$tokens.bg layout=column gap=8 p=8 {
  instance id="home.card" name="CardUse" component="a::a.root"
  component "PlacedComp" id="home.placed" w=40 h=20 fill=#22c55e
}
"##;

const SCREEN_PATH: &str = "screens/home.akdesign";

fn module_workspace() -> Workspace {
    Workspace::new(&[
        ("tokens/theme.akdesign", TOKENS_MOD),
        ("components/a.akdesign", MOD_A),
        ("components/b.akdesign", MOD_B),
        (SCREEN_PATH, SCREEN),
    ])
}

fn is_master(node: &NodeRecord) -> bool {
    matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet)
}

fn assert_masters_placed_correctly(fig: &[u8], source_pages: usize) {
    let doc = import_fig(fig).expect("import").0;
    let visible: Vec<_> = doc
        .pages
        .iter()
        .filter(|p| p.id.as_str() != INTERNAL_COMPONENTS_PAGE_ID)
        .collect();
    assert_eq!(
        visible.len(),
        source_pages,
        "visible page count: {:?}",
        visible.iter().map(|p| &p.name).collect::<Vec<_>>()
    );
    for name in ["CardA", "BadgeB", "PlacedComp"] {
        let count = doc
            .nodes
            .values()
            .filter(|n| is_master(n) && n.name == name)
            .count();
        assert_eq!(count, 1, "master `{name}` must exist exactly once");
    }
    let visible_roots: BTreeSet<&NodeId> = visible.iter().flat_map(|p| &p.root_children).collect();
    for id in &visible_roots {
        let node = &doc.nodes[*id];
        assert!(
            !(is_master(node) && matches!(node.name.as_str(), "CardA" | "BadgeB")),
            "unplaced master `{}` is a visible page root",
            node.name
        );
    }
    let placed = node_named(&doc, "PlacedComp");
    let parent = placed.parent.as_ref().and_then(|p| doc.nodes.get(p));
    assert_eq!(
        parent.map(|p| p.name.as_str()),
        Some("Home"),
        "placed component moved"
    );
}

fn source_page_count(ws: &Workspace) -> usize {
    let result = ws
        .engine
        .get_metadata(SCREEN_PATH, None, None)
        .expect("source metadata");
    let akort_design::ir::McpStructuredContent::Metadata(meta) = result.structured_content() else {
        panic!("expected metadata content");
    };
    meta.xml.matches("<page ").count()
}

#[test]
fn unplaced_imported_masters_stay_off_visible_pages() {
    let ws = module_workspace();
    let pages = source_page_count(&ws);
    let fig = ws.compile(SCREEN_PATH, "out.fig");
    assert_masters_placed_correctly(&fig, pages);
    ws.assert_parity(SCREEN_PATH, "home", &["Home", "CardUse", "PlacedComp"]);
}

#[test]
fn matrix_compile_keeps_unplaced_masters_off_visible_pages() {
    let ws = module_workspace();
    let pages = source_page_count(&ws);
    let opts = MatrixSweepOptions {
        all_modes: true,
        compile_fig: true,
        ..Default::default()
    };
    let report = ws
        .engine
        .sweep_matrix(SCREEN_PATH, &opts)
        .expect("matrix sweep");
    assert_eq!(report.cells.len(), 2, "one cell per mode");
    let mut renders = Vec::new();
    for (idx, cell) in report.cells.iter().enumerate() {
        let out = format!("cell-{idx}.fig");
        let artifact = cell.artifact.as_ref().expect("cell artifact");
        let fig = ws.publish(&artifact.path, &out);
        assert_masters_placed_correctly(&fig, pages);
        let overlay = ThemeOverlay {
            active_modes: cell.active_modes.clone(),
            ..ThemeOverlay::default()
        };
        let direct = ws.render(SCREEN_PATH, "home", Some(overlay));
        assert_same_pixels(&direct, &ws.render(&out, "home", None));
        renders.push(direct.pixels);
    }
    assert_ne!(renders[0], renders[1], "modes must render differently");
}

// ---------- 5. upright text and vector paths ----------

/// Every exported glyph outline in em units; y-up means an 'A' never descends.
fn glyph_outline_y_ranges(fig: &[u8]) -> Vec<(f32, f32)> {
    let zip = read_zip_archive(fig).expect("fig zip");
    let container = decode_fig_container(&zip["canvas.fig"]).expect("container");
    let schema = decode_binary_schema(&container.schema_raw).expect("schema");
    let msg = decode_message(&schema, "Message", &container.data_raw).expect("message");
    let blobs = msg
        .field("blobs")
        .and_then(KiwiValue::as_array)
        .expect("blobs");
    let nodes = msg
        .field("nodeChanges")
        .and_then(KiwiValue::as_array)
        .expect("nodeChanges");
    nodes
        .iter()
        .filter_map(|nc| nc.field("derivedTextData")?.field("glyphs")?.as_array())
        .flatten()
        .filter_map(|g| g.field("commandsBlob").and_then(KiwiValue::as_u32))
        .map(|idx| {
            let bytes = blobs[idx as usize]
                .field("bytes")
                .and_then(KiwiValue::as_bytes)
                .expect("blob bytes");
            let commands = decode_commands_blob(bytes).expect("glyph commands");
            let ys: Vec<f32> = commands
                .split_whitespace()
                .filter_map(|t| t.parse::<f32>().ok())
                .skip(1)
                .step_by(2)
                .collect();
            (
                ys.iter().copied().fold(f32::INFINITY, f32::min),
                ys.iter().copied().fold(f32::NEG_INFINITY, f32::max),
            )
        })
        .collect()
}

#[test]
fn authored_text_exports_upright_glyphs() {
    let ws = Workspace::single(
        r##"design "Upright" version=1 {
  artboard "Screen" id="screen" w=200 h=100 fill=#ffffff {
    text "AAA" id="a" font="Inter" size=64 color=#000000
  }
}
"##,
    );
    ws.assert_parity("doc.akdesign", "screen", &["AAA"]);
    let ranges = glyph_outline_y_ranges(&std::fs::read(ws.root().join("out.fig")).expect("fig"));
    assert!(!ranges.is_empty(), "no derived glyph outlines exported");
    for (min, max) in ranges {
        assert!(
            min > -0.05 && max > 0.5,
            "glyph flipped: y in [{min}, {max}]"
        );
    }
}

#[test]
fn texts_without_a_fill_look_the_same_from_a_fig_file() {
    let ws = Workspace::single(
        r##"design "Fills" version=1 {
  artboard "Screen" id="screen" w=200 h=160 fill=#ffffff {
    text "MMM" id="black" y=0 w=200 h=40 font="Inter" size=32
    text "MMM" id="none" y=40 w=200 h=40 font="Inter" size=32 fill=none
    text "MMM" id="hollow" y=80 w=200 h=40 font="Inter" size=32 {
      stroke #ff0000 weight=1 align=inside
    }
    text "MMM" id="stated" y=120 w=200 h=40 font="Inter" size=32 fill=none {
      stroke #ff0000 weight=1 align=inside
    }
  }
}
"##,
    );
    ws.assert_parity("doc.akdesign", "screen", &["MMM"]);
    let image = ws.render("doc.akdesign", "screen", None);
    let has = |color: [u8; 3], text: usize| {
        let row = 4 * image.width as usize;
        let rows = &image.pixels[40 * text * row..40 * (text + 1) * row];
        rows.chunks_exact(4).any(|px| px[..3] == color)
    };
    let shown = [0, 1, 2, 3].map(|text| (has([0; 3], text), has([255, 0, 0], text)));
    let hollow = (false, true);
    assert_eq!(shown, [(true, false), (false, false), hollow, hollow]);
}

/// A hugging row follows the trimmed boxes, and the lines keep their place, thickness and color.
#[test]
fn trimmed_and_underlined_texts_look_the_same_from_a_fig_file() {
    let ws = Workspace::single(
        r##"design "Lines" version=1 {
  artboard "Screen" id="screen" w=360 h=160 fill=#ffffff {
    frame "Row" id="row" x=10 y=10 h=hug w=hug layout=row p=4 gap=8 fill=#eeeeee {
      text "Hxg" id="trim" font="Inter" size=24 line-height=40 color=#000000 auto-resize=width-and-height leading-trim=cap-height
      text "Hxg" id="whole" font="Inter" size=24 line-height=40 color=#000000 auto-resize=width-and-height
    }
    text "underlined" id="line" x=10 y=80 w=200 h=40 font="Inter" size=24 color=#000000 decoration=underline decoration-thickness=3 underline-offset=6 decoration-color=#ff0000
  }
}
"##,
    );
    ws.assert_parity("doc.akdesign", "screen", &["Row", "Hxg", "underlined"]);
    let boxes = ws.boxes("doc.akdesign");
    let heights: Vec<_> = boxes["Hxg"].iter().map(|sides| sides[3]).collect();
    // The capitals of Inter are 1490 of 2048 units high.
    assert_eq!(heights, [17.0, 40.0]);
    let image = ws.render("doc.akdesign", "screen", None);
    let red = |y| {
        let pixel = image
            .pixels
            .as_chunks::<4>()
            .0
            .get(((y * image.width) + 60) as usize);
        pixel.is_some_and(|px| px[0] > 200 && px[1] < 60 && px[2] < 60)
    };
    let rows: Vec<_> = (80..140).filter(|y| red(*y)).collect();
    assert_eq!(rows.len(), 3, "{rows:?}");
}

#[test]
fn compact_relative_and_arc_paths_round_trip() {
    let ws = Workspace::single(
        r##"design "Paths" version=1 {
  artboard "Screen" id="screen" w=320 h=120 fill=#ffffff {
    vector "Compact" id="compact" x=10 y=10 w=60 h=60 path="M0 0h60v60h-60zm15 15h30v30h-30z" fill=#2563eb
    vector "Relative" id="relative" x=90 y=10 w=60 h=60 path="m5 5l50 0l-10 25c-5 10-15 20-20 25s-15-5-20-10q-5-20 0-40t0 0z" fill=#16a34a
    vector "Arc" id="arc" x=170 y=10 w=80 h=60 path="M10 30a20 20 0 0 1 40 0a20 20 0 1010 20L10 50Z" fill=#dc2626
  }
}
"##,
    );
    ws.assert_parity("doc.akdesign", "screen", &["Compact", "Relative", "Arc"]);
}

#[test]
fn minimal_fixture_round_trips() {
    let ws = Workspace::single(fixtures::minimal_akdesign_source());
    ws.assert_parity(
        "doc.akdesign",
        "dashboard",
        &["Dashboard", "Header", "Akort", "orbit", "Divider"],
    );
}

// ---------- 6. slot containers, swaps and variants chosen from outside ----------

fn slot_source(card_attrs: &str) -> String {
    format!(
        r##"design "Slot" version=1 {{
  component "Card" id="card" w=200 h=120 layout=column {card_attrs} p=8 fill=#dddddd {{
    frame "Row" id="card.row" w=fill h=80 layout=row items=center gap=4 fill=#ffffff {{
      slot "body"
    }}
  }}
  artboard "Screen" id="screen" w=400 h=300 fill=#ffffff layout=column gap=8 p=8 {{
    instance "Use" id="use" component="card" {{
      slot "body" {{
        frame "Hug" id="hug" w=hug h=hug layout=row p=6 fill=#dc2626 {{
          rect "Dot" id="dot" w=20 h=10 fill=#ffffff
        }}
        rect "Wide" id="wide" w=fill h=20 fill=#2563eb
      }}
    }}
  }}
}}
"##
    )
}

fn assert_slot_parity(card_attrs: &str) {
    let ws = Workspace::single(&slot_source(card_attrs));
    let names = ["Use", "Row", "Hug", "Dot", "Wide"];
    ws.assert_parity("doc.akdesign", "screen", &names);
    let wide = ws.boxes("out.fig")["Wide"][0];
    assert_eq!([wide[2], wide[3]], [148.0, 20.0]);
}

#[test]
fn slot_fill_in_a_row_inside_a_stretching_column_round_trips() {
    assert_slot_parity("items=stretch");
}

#[test]
fn slot_fill_in_a_row_inside_a_start_aligned_column_round_trips() {
    assert_slot_parity("");
}

#[test]
fn nested_component_swap_to_another_layout_round_trips() {
    let ws = Workspace::single(
        r##"design "Swap" version=1 {
  component "A" id="a" w=hug h=hug layout=row p=8 fill=#2563eb {
    rect "R" id="a.r" w=30 h=10 fill=#ffffff
  }
  component "B" id="b" w=hug h=hug layout=column p=20 gap=6 fill=#16a34a {
    rect "R1" id="b.r1" w=60 h=10 fill=#ffffff
    rect "R2" id="b.r2" w=60 h=10 fill=#ffffff
  }
  component "Wrap" id="wrap" w=hug h=hug layout=row p=4 fill=#dddddd {
    instance "Inner" id="inner" component="a"
  }
  artboard "Screen" id="screen" w=400 h=300 fill=#ffffff layout=column gap=8 p=8 {
    instance "Plain" id="plain" component="wrap"
    instance "Swapped" id="swapped" component="wrap" {
      override "inner" component="b"
    }
  }
}
"##,
    );
    let names = ["Plain", "Swapped", "Inner", "R", "R1", "R2"];
    ws.assert_parity("doc.akdesign", "screen", &names);
}

/// Renders `Inner` with its own `sm` variant and with `lg` chosen from one and two levels outside.
fn variant_parity(inner: &str, extra: &str) -> BTreeMap<String, Vec<[f32; 4]>> {
    let nested = extra.replace("\"inner\"", "\"mid/inner\"");
    let source = format!(
        r##"design "Variant" version=1 {{
  tokens "T" {{ space pad = 4 }}
  component-set "Btn" id="btn" {{
    component "size=sm" id="sm" w=hug h=hug layout=row p=$pad gap=2 radius=6 fill=#2563eb {{
      rect "SmA" id="sm.a" w=30 h=10 fill=#ffffff
      rect "SmB" id="sm.b" w=30 h=10 fill=#ffffff
    }}
    component "size=lg" id="lg" w=hug h=hug layout=column p=24 gap=9 radius=14 fill=#16a34a {{
      rect "LgA" id="lg.a" w=30 h=10 fill=#ffffff
      rect "LgB" id="lg.b" w=50 h=10 fill=#ffffff
    }}
  }}
  component "Wrap" id="wrap" w=hug h=hug layout=row p=3 fill=#dddddd {{
    instance "Inner" id="inner" component="btn" {inner}
  }}
  component "Outer" id="outer" w=hug h=hug layout=column p=5 fill=#eeeeee {{
    instance "Mid" id="mid" component="wrap"
  }}
  artboard "Screen" id="screen" w=500 h=420 fill=#ffffff layout=column gap=8 p=8 {{
    instance "Plain" id="plain" component="wrap"
    instance "One" id="one" component="wrap" {{
      override "inner/size" = "lg"
      {extra}
    }}
    instance "Two" id="two" component="outer" {{
      override "mid/inner/size" = "lg"
      {nested}
    }}
  }}
}}
"##
    );
    let ws = Workspace::single(&source);
    let names = ["Plain", "One", "Two", "Mid", "Inner", "LgA", "LgB"];
    ws.assert_parity("doc.akdesign", "screen", &names);
    ws.boxes("out.fig")
}

fn sizes(boxes: &BTreeMap<String, Vec<[f32; 4]>>, name: &str) -> Vec<[f32; 2]> {
    boxes[name].iter().map(|b| [b[2], b[3]]).collect()
}

#[test]
fn variant_chosen_from_outside_replaces_the_copied_layout() {
    let boxes = variant_parity("", "");
    assert_eq!(
        sizes(&boxes, "One"),
        [[98.0 + 6.0, 77.0 + 6.0]],
        "lg padding, gap and column"
    );
    assert_eq!(sizes(&boxes, "Two"), [[114.0, 93.0]]);
    assert_eq!(sizes(&boxes, "Plain"), [[70.0 + 6.0, 18.0 + 6.0]]);
}

#[test]
fn own_padding_and_fill_survive_a_variant_chosen_from_outside() {
    let boxes = variant_parity("pl=40", "");
    assert_eq!(sizes(&boxes, "One"), [[114.0 + 6.0, 77.0 + 6.0]]);
    let boxes = variant_parity("fill=#ff00ff radius=3", "");
    assert_eq!(sizes(&boxes, "One"), [[104.0, 83.0]]);
}

#[test]
fn variant_chosen_from_outside_combines_with_a_size_override() {
    let boxes = variant_parity("", r#"override "inner" size=[120, 90]"#);
    assert_eq!(sizes(&boxes, "One"), [[126.0, 96.0]]);
    assert_eq!(sizes(&boxes, "Plain"), [[76.0, 24.0]]);
}

#[test]
fn overridden_instance_text_keeps_shared_style_font_weight_on_roundtrip() {
    let source = r##"
design "TextWeightRoundtrip" version=1 {
  styles {
    text "title-sm" font="Inter" weight=600 size=13 line-height=18
    text "italic-md" font="Inter" weight=500 italic=true size=14 line-height=20
  }
  component "RepoCard" id="card" w=260 h=hug layout=column gap=4 p=12 fill=#ffffff {
    text "akort" id="card.name" color=#111827 auto-resize=width-and-height text-style=@title-sm
    text "default" id="card.sub" color=#4b5563 auto-resize=width-and-height text-style=@italic-md
  }
  artboard "Screen" id="screen" w=320 h=180 fill=#f8fafc layout=column gap=8 p=16 {
    instance "DefaultCard" id="inst.default" component="card"
    instance "OverriddenCard" id="inst.override" component="card" {
      override "card.name" text="akort-design"
      override "card.sub" text="custom italic weight"
    }
  }
}
"##;
    let ws = Workspace::single(source);
    ws.assert_parity(
        "doc.akdesign",
        "screen",
        &["DefaultCard", "OverriddenCard", "akort", "default"],
    );
}
