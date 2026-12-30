//! Opacity tokens: the language binds a fraction, a Figma file a percentage.
use std::collections::BTreeMap;

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::{
    AkDesignDocument, AssetStore, NodeId, ParseMode, PreservedFigData, ThemeOverlay, VariableValue,
};
use akort_design::kiwi::{KiwiValue, compile_fig, import_fig};
use akort_design::lang::parse_source;
use akort_design::layout::materialize_node_bindings;
use akort_design::raster::RenderBackend;
use akort_design::variables::resolve_document_bindings;
use tempfile::TempDir;

use crate::override_keys::{Extra, fig, instance_nc, layer_nc, row, text, wire_nodes};
use crate::preserved_roundtrip::{kv_obj, mk_guid, mk_nc, mk_pi};

const SOURCE: &str = r#"design "Op" version=1 {
  tokens "T" modes=[day, night] default=day {
    float half = 0.5 night=0.125
    float dim = $half
    float third = 0.33333334
  }
  component "Chip" id="chip" w=20 h=20 fill=#000000 opacity=$dim
  artboard "Screen" id="s" w=100 h=100 fill=#ffffff {
    rect "Box" id="box" w=20 h=20 fill=#000000 opacity=$half
    rect "Wide" id="wide" x=30 w=$half h=20 fill=#000000 opacity=$half
    rect "Third" id="third" x=60 w=20 h=20 fill=#000000 opacity=$third
    rect "Night" id="night" y=30 w=20 h=20 fill=#000000 opacity=$dim mode="T:night"
    instance "chip" id="plain" x=30 y=30
    instance "chip" id="own" x=60 y=30 { bind opacity $third }
  }
}
"#;

fn parse(source: &str) -> AkDesignDocument {
    let parsed = parse_source(source, None, ParseMode::Strict);
    parsed.expect("parse").document
}

/// Fields of a stored variable or layer by its name.
fn named<'a>(nodes: &'a BTreeMap<(u32, u32), KiwiValue>, name: &str) -> &'a KiwiValue {
    let is_named = |node: &&KiwiValue| node.field("name").and_then(KiwiValue::as_str) == Some(name);
    nodes.values().find(is_named).expect(name)
}

fn entries<'a>(record: &'a KiwiValue, map: &str) -> &'a [KiwiValue] {
    let list = record.field(map).and_then(|map| map.field("entries"));
    list.and_then(KiwiValue::as_array).unwrap_or_default()
}

/// The numbers that a stored variable has, in the order of its modes.
fn numbers(variable: &KiwiValue) -> Vec<f32> {
    let values = entries(variable, "variableDataValues").iter();
    let number = |entry: &KiwiValue| {
        let value = entry.field("variableData")?.field("value")?;
        value.field("floatValue")?.as_f32()
    };
    values.filter_map(number).collect()
}

/// The guid of the variable that the stored layer binds to `field`.
fn bound(layer: &KiwiValue, field: &str) -> Option<KiwiValue> {
    let mut own = entries(layer, "variableConsumptionMap").iter();
    let entry =
        own.find(|entry| entry.field("variableField").and_then(KiwiValue::as_str) == Some(field))?;
    let value = entry.field("variableData")?.field("value")?;
    value.field("alias")?.field("guid").cloned()
}

fn opacities(doc: &AkDesignDocument) -> BTreeMap<String, f32> {
    let (_, bindings) = resolve_document_bindings(doc, None).expect("resolve");
    let view = akort_design::ir::ResolvedView {
        bindings,
        ..Default::default()
    };
    let nodes = doc.nodes.iter();
    let opacity = |(id, node): (&NodeId, _)| {
        let occ = akort_design::ir::OccurrenceId::new(id.as_str());
        let out = materialize_node_bindings(node, &occ, None, &view);
        (id.as_str().to_owned(), out.opacity)
    };
    nodes.map(opacity).collect()
}

fn engine_with(name: &str, bytes: &[u8]) -> (TempDir, DesignEngine) {
    let dir = TempDir::new().expect("temp dir");
    std::fs::write(dir.path().join(name), bytes).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    (dir, engine)
}

fn pixels(
    engine: &DesignEngine,
    file: &str,
    target: &str,
    direct: bool,
    overlay: Option<&ThemeOverlay>,
) -> Vec<u8> {
    let request = RenderRequest {
        overlay: overlay.cloned(),
        backend: RenderBackend::Cpu,
        ..RenderRequest::default()
    };
    let result = if direct {
        engine.render_direct(file, Some(target), &request)
    } else {
        engine.render(file, Some(target), &request)
    };
    result.expect("render").output.image.pixels.to_vec()
}

fn grey_at(pixels: &[u8], x: usize, y: usize) -> u8 {
    pixels[(y * 100 + x) * 4]
}

#[test]
fn the_file_binds_opacity_to_percent_and_other_fields_to_the_token() {
    let fig = compile_fig(&parse(SOURCE), &AssetStore::new(), None).expect("build");
    let nodes = wire_nodes(&fig);
    let guid = |name: &str| named(&nodes, name).field("guid").cloned();
    assert_eq!(numbers(named(&nodes, "half")), [0.5, 0.125]);
    assert_eq!(numbers(named(&nodes, "half-opacity-percent")), [50.0, 12.5]);
    let alias = entries(named(&nodes, "dim-opacity-percent"), "variableDataValues");
    for entry in alias {
        let value = entry.field("variableData").and_then(|v| v.field("value"));
        let target = value.and_then(|v| v.field("alias")?.field("guid").cloned());
        assert_eq!(target, guid("half-opacity-percent"));
    }
    assert!(!alias.is_empty());

    let wide = named(&nodes, "Wide");
    assert_eq!(bound(wide, "WIDTH"), guid("half"));
    assert_eq!(bound(wide, "OPACITY"), guid("half-opacity-percent"));
    let night = named(&nodes, "Night");
    assert_eq!(bound(night, "OPACITY"), guid("dim-opacity-percent"));
}

#[test]
fn an_import_gives_the_same_fractions_and_tokens_and_the_same_file() {
    let authored = parse(SOURCE);
    let fig = compile_fig(&authored, &AssetStore::new(), None).expect("build");
    let (doc, assets) = import_fig(&fig).expect("import");
    let tokens = |doc: &AkDesignDocument| -> Vec<String> {
        doc.collections["T"].variables.keys().cloned().collect()
    };
    assert_eq!(tokens(&doc), tokens(&authored));
    let expected = opacities(&authored);
    assert_eq!(expected["box"], 0.5);
    assert_eq!(expected["night"], 0.125);
    assert_eq!(expected["own"], 0.33333334);
    let found = opacities(&doc);
    for (id, opacity) in &expected {
        assert_eq!(found.get(id), Some(opacity), "{id}");
    }
    let wide = &doc.nodes[&NodeId::new("wide")].variable_bindings.fields;
    assert_eq!((&*wide["opacity"], &*wide["width"]), ("T/half", "T/half"));

    let again = compile_fig(&doc, &assets, None).expect("build again");
    assert_eq!(wire_nodes(&again), wire_nodes(&fig));
}

#[test]
fn every_way_to_render_gives_the_same_pixels() {
    let (dir, engine) = engine_with("op.akd", SOURCE.as_bytes());
    let built = engine.compile_to_fig_reported("op.akd", None, None);
    let path = built.expect("build").0.path;
    std::fs::copy(dir.path().join(path), dir.path().join("built.fig")).expect("copy");
    let night = ThemeOverlay {
        active_modes: BTreeMap::from([("T".to_owned(), "night".to_owned())]),
        ..ThemeOverlay::default()
    };
    let brand = ThemeOverlay {
        token_overrides: BTreeMap::from([("T.half".to_owned(), VariableValue::Float(0.25))]),
        ..ThemeOverlay::default()
    };
    for (overlay, box_grey) in [(None, 128), (Some(&night), 223), (Some(&brand), 191)] {
        let direct = pixels(&engine, "op.akd", "s", true, overlay);
        assert_eq!(grey_at(&direct, 10, 10), box_grey, "{overlay:?}");
        assert_eq!(grey_at(&direct, 40, 40), box_grey, "{overlay:?}");
        assert_eq!(grey_at(&direct, 70, 40), 170, "{overlay:?}");
        for (file, direct_too) in [("op.akd", false), ("built.fig", false), ("built.fig", true)] {
            let other = pixels(&engine, file, "s", direct_too, overlay);
            assert!(other == direct, "{file} {direct_too} {overlay:?}");
        }
    }
}

#[test]
fn the_percent_is_the_decimal_number_and_comes_back_as_the_exact_fraction() {
    let tokens: String = (0..=1000)
        .map(|i| format!("float v{i} = {}\n", i as f32 / 1000.0))
        .collect();
    let rects: String = (0..=1000)
        .map(|i| format!("rect \"R{i}\" id=\"r{i}\" w=1 h=1 opacity=$v{i}\n"))
        .collect();
    let source = format!(
        "design \"Op\" version=1 {{ tokens \"T\" modes=[m] {{ {tokens} }}\nartboard \"S\" id=\"s\" w=9 h=9 {{ {rects} }} }}"
    );
    let authored = parse(&source);
    let fig = compile_fig(&authored, &AssetStore::new(), None).expect("build");
    let nodes = wire_nodes(&fig);
    for i in 0..=1000 {
        let stored = numbers(named(&nodes, &format!("v{i}-opacity-percent")));
        assert_eq!(stored, [i as f32 / 10.0], "{i}");
        let fraction = i as f32 / 1000.0;
        assert!(
            (stored[0] / 100.0 - fraction).abs() <= f32::EPSILON / 2.0,
            "{i}"
        );
    }
    let (doc, _) = import_fig(&fig).expect("import");
    let found = opacities(&doc);
    for (id, opacity) in opacities(&authored) {
        assert_eq!(found[&id], opacity, "{id}");
    }
}

fn alias_to(variable: u32) -> KiwiValue {
    kv_obj([
        (
            "value",
            kv_obj([("alias", kv_obj([("guid", mk_guid(1, variable))]))]),
        ),
        ("dataType", KiwiValue::enum_named("ALIAS")),
        ("resolvedDataType", KiwiValue::enum_named("FLOAT")),
    ])
}

fn binds(fields: &[(&str, u32)]) -> (&'static str, KiwiValue) {
    let entry = |&(field, variable): &(&str, u32)| {
        kv_obj([
            ("variableField", KiwiValue::enum_named(field)),
            ("variableData", alias_to(variable)),
        ])
    };
    let list = KiwiValue::Array(fields.iter().map(entry).collect());
    ("variableConsumptionMap", kv_obj([("entries", list)]))
}

fn black() -> (&'static str, KiwiValue) {
    let zero = || KiwiValue::Float(0.0);
    let color = kv_obj([
        ("r", zero()),
        ("g", zero()),
        ("b", zero()),
        ("a", KiwiValue::Float(1.0)),
    ]);
    let paint = kv_obj([
        ("type", KiwiValue::enum_named("SOLID")),
        ("color", color),
        ("opacity", KiwiValue::Float(1.0)),
        ("visible", KiwiValue::Bool(true)),
    ]);
    ("fillPaints", KiwiValue::Array(vec![paint]))
}

/// A file as Figma writes it: `x` is 20 and gives a width of 20 and an opacity of 20 %; an instance binds `y`, 60.
fn figma_file() -> Vec<u8> {
    let word = KiwiValue::enum_named;
    let list = KiwiValue::Array;
    let internal = |local: u32, ty: &str, name: &str, mut fields: Extra| {
        fields.push(("parentIndex", mk_pi(0, 1, &format!("{local:06}"))));
        mk_nc(1, local, ty, name, fields)
    };
    let number = |value: f32| {
        let data = kv_obj([
            ("value", kv_obj([("floatValue", KiwiValue::Float(value))])),
            ("dataType", word("FLOAT")),
            ("resolvedDataType", word("FLOAT")),
        ]);
        let entry = kv_obj([("modeID", mk_guid(1, 71)), ("variableData", data)]);
        vec![
            ("variableSetID", kv_obj([("guid", mk_guid(1, 70))])),
            ("variableResolvedType", word("FLOAT")),
            (
                "variableDataValues",
                kv_obj([("entries", list(vec![entry]))]),
            ),
        ]
    };
    let mode = kv_obj([("id", mk_guid(1, 71)), ("name", text("m"))]);
    let canvas = vec![
        ("parentIndex", mk_pi(0, 0, "#")),
        ("internalOnly", KiwiValue::Bool(true)),
    ];
    let both = binds(&[("WIDTH", 72), ("OPACITY", 72)]);
    let row = row(&[(1, 21)], vec![binds(&[("OPACITY", 73)])]);
    fig(
        vec![
            layer_nc(10, 1, "ROUNDED_RECTANGLE", "both", vec![black(), both]),
            layer_nc(20, 1, "SYMBOL", "master", vec![]),
            layer_nc(
                21,
                20,
                "ROUNDED_RECTANGLE",
                "leaf",
                vec![black(), binds(&[("OPACITY", 72)])],
            ),
            instance_nc(30, "use", 20, vec![row]),
            mk_nc(0, 1, "CANVAS", "Internal Only Canvas", canvas),
            internal(
                70,
                "VARIABLE_SET",
                "Set",
                vec![("variableSetModes", list(vec![mode]))],
            ),
            internal(72, "VARIABLE", "x", number(20.0)),
            internal(73, "VARIABLE", "y", number(60.0)),
        ],
        vec![],
    )
}

fn alpha_at(pixels: &[u8]) -> u8 {
    pixels[3]
}

#[test]
fn a_figma_file_keeps_its_look_and_every_record_through_the_text() {
    let source = figma_file();
    let (_dir, engine) = engine_with("in.fig", &source);
    let looks = |file: &str, direct: bool| {
        ["both", "master", "use"]
            .map(|target| alpha_at(&pixels(&engine, file, target, direct, None)))
    };
    let expected = [51, 51, 153];
    assert_eq!(looks("in.fig", false), expected);

    for split in [false, true] {
        let (dir, engine) = engine_with("in.fig", &source);
        let (report, entry) = if split {
            (engine.split_import("in.fig"), "akdesign.toml")
        } else {
            (engine.import("in.fig", "doc"), "doc.akd")
        };
        report.expect("import");
        let own = |direct| alpha_at(&pixels(&engine, entry, "both", direct, None));
        assert_eq!((own(false), own(true)), (51, 51), "split: {split}");
        let built = engine.compile_to_fig_reported(entry, None, None);
        let path = built.expect("build").0.path;
        let bytes = std::fs::read(dir.path().join(path)).expect("read .fig");
        assert_eq!(wire_nodes(&bytes), wire_nodes(&source), "split: {split}");
    }
}

/// Texts of level 12 and older bind the percentage of a Figma file under the key of the fraction.
#[test]
fn an_older_text_keeps_the_percent_of_its_file() {
    let source = figma_file();
    let (mut doc, assets) = import_fig(&source).expect("import");
    for node in doc.nodes.values_mut() {
        let fields = &mut node.variable_bindings.fields;
        if let Some(token) = fields.remove("opacity_percent") {
            fields.insert("opacity".to_owned(), token);
        }
    }
    let mut preserved = PreservedFigData::clone(doc.preserved.as_ref().expect("envelope"));
    preserved.text_level = 12;
    doc.preserved = Some(preserved.into());
    let rebuilt = compile_fig(&doc, &assets, None).expect("build again");
    assert_eq!(wire_nodes(&rebuilt), wire_nodes(&source));
}

#[test]
fn a_percent_form_that_was_changed_stays_a_token_of_its_own() {
    let fig = compile_fig(&parse(SOURCE), &AssetStore::new(), None).expect("build");
    let (mut doc, assets) = import_fig(&fig).expect("import");
    let theme = doc.collections.get_mut("T").expect("collection");
    let half = theme.variables.get_mut("half").expect("token");
    half.values_by_mode
        .insert("day".to_owned(), VariableValue::Float(0.75));
    let edited = compile_fig(&doc, &assets, None).expect("build");
    assert_eq!(
        numbers(named(&wire_nodes(&edited), "half-opacity-percent")),
        [75.0, 12.5]
    );

    let mut split = parse(SOURCE);
    let theme = split.collections.get_mut("T").expect("collection");
    let mut other = theme.variables["half"].clone();
    other.name = "half-opacity-percent".to_owned();
    theme.variables.insert(other.name.clone(), other);
    let fig = compile_fig(&split, &AssetStore::new(), None).expect("build");
    let nodes = wire_nodes(&fig);
    assert_eq!(numbers(named(&nodes, "half-opacity-percent")), [0.5, 0.125]);
    assert_eq!(
        numbers(named(&nodes, "half-opacity-percent-2")),
        [50.0, 12.5]
    );
    let (doc, _) = import_fig(&fig).expect("import");
    assert_eq!(opacities(&doc)["box"], 0.5);
    let kept = &doc.collections["T"].variables;
    assert!(kept.contains_key("half-opacity-percent"));
    assert!(!kept.contains_key("half-opacity-percent-2"));
}

#[test]
fn a_token_that_is_no_number_is_reported() {
    let source = r#"design "Op" version=1 {
  tokens "T" modes=[m] { string word = "no" }
  artboard "S" id="s" w=9 h=9 { rect "R" id="r" w=9 h=9 opacity=0.5 { bind opacity $word } }
}"#;
    let (_dir, engine) = engine_with("op.akd", source.as_bytes());
    let built = engine.compile_to_fig_reported("op.akd", None, None);
    let (_, diagnostics) = built.expect("build");
    let found = diagnostics
        .iter()
        .find(|found| found.code == "OpacityBindingNotExported");
    let found = found.unwrap_or_else(|| panic!("{diagnostics:?}"));
    assert_eq!(found.node_id.as_deref(), Some("r"));
}
