//! Opacity bindings of older projects, of files that were edited in Figma, and of tokens without a number.
use std::path::{Path, PathBuf};

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::{AssetStore, NodeId, TEXT_LEVEL};
use akort_design::kiwi::{KiwiValue, compile_fig, import_fig};
use akort_design::raster::RenderBackend;
use akort_design::split_io::compute_baseline_digests;
use tempfile::TempDir;

use crate::opacity_tokens::{
    SOURCE, alpha_at, engine_with, figma_file, named, numbers, opacities, parse, pixels,
};
use crate::override_keys::{text, wire_nodes};
use crate::preserved_roundtrip::{encode_test_fig, kv_obj};

pub(crate) fn files_below(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        if !path.is_dir() {
            found.push(path);
        } else if !path.ends_with(".akort") {
            found.extend(files_below(&path));
        }
    }
    found
}

pub(crate) fn rewrite(dir: &Path, change: impl Fn(&str, String) -> String) {
    for path in files_below(dir) {
        let name = path.to_str().expect("utf-8").to_owned();
        if name.ends_with(".akd") || name.ends_with(".json") {
            let own = std::fs::read_to_string(&path).expect("read");
            std::fs::write(&path, change(&name, own)).expect("write");
        }
    }
}

/// What version 1.3.0 made of `figma_file`: level 12, the key of the fraction, and digests taken with that key.
fn older_project(split: bool) -> (TempDir, DesignEngine, &'static str) {
    let source = figma_file();
    let (dir, engine) = engine_with("in.fig", &source);
    let entry = if split {
        engine.split_import("in.fig").expect("import");
        "akdesign.toml"
    } else {
        engine.import("in.fig", "doc").expect("import");
        "doc.akd"
    };
    let (mut doc, _) = import_fig(&source).expect("import");
    let now = compute_baseline_digests(&doc).nodes;
    for node in doc.nodes.values_mut() {
        let fields = &mut node.variable_bindings.fields;
        if let Some(token) = fields.remove("opacity_percent") {
            fields.insert("opacity".to_owned(), token);
        }
    }
    let then = compute_baseline_digests(&doc).nodes;
    let changed: Vec<_> = now.iter().filter(|(id, own)| then[*id] != **own).collect();
    assert_eq!(changed.len(), 2);
    rewrite(dir.path(), |name, own| {
        if name.ends_with(".akd") {
            return own.replace("bind opacity_percent", "bind opacity");
        }
        let level = |level: u32| format!(r#""text_level": {level}"#);
        assert!(own.contains(&level(TEXT_LEVEL)));
        let own = own.replace(&level(TEXT_LEVEL), &level(12));
        changed.iter().fold(own, |own, (id, digest)| {
            assert!(own.contains(digest.as_str()), "{id}");
            own.replace(digest.as_str(), &then[*id])
        })
    });
    (dir, engine, entry)
}

fn build(dir: &TempDir, engine: &DesignEngine, entry: &str) -> Vec<u8> {
    let built = engine.compile_to_fig_reported(entry, None, None);
    let path = built.expect("build").0.path;
    std::fs::read(dir.path().join(path)).expect("read .fig")
}

fn alphas(engine: &DesignEngine, file: &str, target: &str) -> [u8; 2] {
    [false, true].map(|direct| alpha_at(&pixels(engine, file, target, direct, None)))
}

#[test]
fn an_older_project_keeps_the_percent_of_its_file_and_every_record() {
    for split in [false, true] {
        let (dir, engine, entry) = older_project(split);
        assert_eq!(alphas(&engine, entry, "both"), [51; 2], "split: {split}");
        let built = build(&dir, &engine, entry);
        assert_eq!(wire_nodes(&built), wire_nodes(&figma_file()), "{split}");
    }
}

#[test]
fn a_binding_added_by_hand_to_an_older_project_is_a_fraction() {
    for split in [false, true] {
        let (dir, engine, entry) = older_project(split);
        rewrite(dir.path(), |name, own| {
            if !name.ends_with(".akd") {
                return own;
            }
            let own = own.replace("float x = 20", "float x = 20\n    float mine = 0.5");
            let Some(line) = own.lines().find(|line| line.contains(r#"id="master""#)) else {
                return own;
            };
            let token = own.split('"').find(|part| part.ends_with("Set/x"));
            let token = token.expect("a binding").replace("Set/x", "Set/mine");
            let bound = format!("{line}\n      bind opacity = \"{token}\"");
            own.replace(line, &bound)
        });
        assert_eq!(alphas(&engine, entry, "both"), [51; 2], "split: {split}");
        let [built, direct] = alphas(&engine, entry, "master");
        assert_eq!(built, direct, "split: {split}");
        // Half of the 20 % that the layer inside has.
        assert!((25..=26).contains(&built), "{built}, split: {split}");
    }
}

#[test]
fn sync_back_leaves_an_older_project_with_one_meaning() {
    let (dir, engine, entry) = older_project(true);
    engine.sync_back("in.fig").expect("sync back");
    assert_eq!(alphas(&engine, entry, "both"), [51; 2]);
    let built = build(&dir, &engine, entry);
    assert_eq!(wire_nodes(&built), wire_nodes(&figma_file()));
}

/// The file of `SOURCE` after `edit` changed the record of the variable `name`.
fn edited(name: &str, edit: impl Fn(&mut KiwiValue)) -> Vec<u8> {
    let fig = compile_fig(&parse(SOURCE), &AssetStore::new(), None).expect("build");
    let is_named = |node: &KiwiValue| node.field("name").and_then(KiwiValue::as_str) == Some(name);
    let nodes = wire_nodes(&fig).into_values().map(|mut node| {
        if is_named(&node) {
            edit(&mut node);
        }
        node
    });
    encode_test_fig(nodes.collect(), vec![])
}

fn set(record: &mut KiwiValue, field: &str, value: KiwiValue) {
    let KiwiValue::Object(fields) = record else {
        panic!("a record");
    };
    fields.insert(field.to_owned(), value);
}

#[test]
fn a_percent_form_with_more_than_its_values_stays_a_token() {
    let name = "dim-opacity-percent";
    let entry = kv_obj([
        ("platform", KiwiValue::enum_named("WEB")),
        ("value", text("--custom-opacity")),
    ]);
    let code = kv_obj([("entries", KiwiValue::Array(vec![entry]))]);
    let plugin = kv_obj([
        ("pluginID", text("1")),
        ("key", text("k")),
        ("value", text("v")),
    ]);
    for (field, value) in [
        ("codeSyntax", code),
        ("isPublishable", KiwiValue::Bool(false)),
        ("pluginData", KiwiValue::Array(vec![plugin])),
        (
            "variableScopes",
            KiwiValue::Array(vec![KiwiValue::enum_named("ALL_SCOPES")]),
        ),
        ("symbolDescription", text("mine")),
    ] {
        let fig = edited(name, |record| set(record, field, value.clone()));
        let (doc, assets) = import_fig(&fig).expect("import");
        let kept = doc.collections["T"].variables.get(name);
        let kept = kept.unwrap_or_else(|| panic!("{field}"));
        if field == "codeSyntax" {
            let usage = kept.usage.as_ref().expect("usage");
            assert_eq!(usage.code["WEB"], "--custom-opacity");
        }
        let night = &doc.nodes[&NodeId::new("night")].variable_bindings.fields;
        assert_eq!(night["opacity_percent"], format!("T/{name}"), "{field}");
        assert_eq!(opacities(&doc)["night"], 0.125, "{field}");
        let again = compile_fig(&doc, &assets, None).expect("build again");
        assert_eq!(wire_nodes(&again), wire_nodes(&fig), "{field}");
        assert_eq!(named(&wire_nodes(&again), name).field(field), Some(&value));
    }
}

#[test]
fn a_percentage_edited_in_figma_is_kept() {
    let name = "half-opacity-percent";
    let fig = edited(name, |record| {
        let map = record.field("variableDataValues").expect("values").clone();
        let mut rows = map.field("entries").and_then(KiwiValue::as_array);
        let rows = rows.take().expect("entries").iter().map(|row| {
            let mut row = row.clone();
            let mut data = row.field("variableData").expect("data").clone();
            let value = data
                .field("value")
                .and_then(|value| value.field("floatValue"));
            if value.and_then(KiwiValue::as_f32) == Some(50.0) {
                let edited = kv_obj([("floatValue", KiwiValue::Float(80.0))]);
                set(&mut data, "value", edited);
                set(&mut row, "variableData", data);
            }
            row
        });
        let rows = kv_obj([("entries", KiwiValue::Array(rows.collect()))]);
        set(record, "variableDataValues", rows);
    });
    let (doc, assets) = import_fig(&fig).expect("import");
    let found = opacities(&doc);
    assert_eq!(
        (found["box"], found["wide"], found["night"]),
        (0.8, 0.8, 0.125)
    );
    let again = wire_nodes(&compile_fig(&doc, &assets, None).expect("build again"));
    assert_eq!(numbers(named(&again, name)), [80.0, 12.5]);
    assert_eq!(numbers(named(&again, "half")), [0.5, 0.125]);
    assert_eq!(again, wire_nodes(&fig));

    let (_dir, engine) = engine_with("in.fig", &fig);
    engine.import("in.fig", "doc").expect("import");
    for file in ["in.fig", "doc.akd"] {
        let shown = [false, true].map(|direct| pixels(&engine, file, "s", direct, None));
        let grey = shown.map(|pixels| pixels[(10 * 100 + 10) * 4]);
        assert_eq!(grey, [51; 2], "{file}");
    }
}

#[test]
fn a_token_without_a_number_leaves_a_layer_its_own_opacity() {
    let source = r#"design "Op" version=1 {
  tokens "T" modes=[m] {
    float half = 0.5
    string word = "no"
  }
  component "Chip" id="chip" w=20 h=20 fill=#000000 opacity=$half
  artboard "S" id="s" w=100 h=40 {
    instance "chip" id="plain"
    instance "chip" id="own" x=30 { bind opacity $word }
    rect "R" id="r" x=60 w=9 h=9 fill=#000000 opacity=0.2 { bind opacity $word }
  }
}"#;
    let (dir, engine) = engine_with("op.akd", source.as_bytes());
    let fig = build(&dir, &engine, "op.akd");
    std::fs::write(dir.path().join("built.fig"), fig).expect("write");
    engine.import("built.fig", "again").expect("import");
    for file in ["op.akd", "built.fig", "again.akd"] {
        assert_eq!(alphas(&engine, file, "plain"), [127; 2], "{file}");
        assert_eq!(alphas(&engine, file, "own"), [255; 2], "{file}");
        assert_eq!(alphas(&engine, file, "r"), [51; 2], "{file}");
    }
    let request = RenderRequest {
        backend: RenderBackend::Cpu,
        ..RenderRequest::default()
    };
    let built = engine.compile_to_fig_reported("op.akd", None, None);
    let direct = engine.render_direct("op.akd", Some("s"), &request);
    for found in [
        built.expect("build").1,
        direct.expect("render").output.diagnostics,
    ] {
        let ignored = found.iter().filter(|own| own.code == "TokenTypeMismatch");
        let mut layers: Vec<_> = ignored.filter_map(|own| own.node_id.as_deref()).collect();
        layers.sort_unstable();
        assert_eq!(layers, ["own", "r"], "{found:?}");
    }
}
