//! An instance follows its component wherever it states nothing, however the values compare.
use std::collections::BTreeMap;

use akort_design::engine::DesignEngine;
use akort_design::ir::{AkDesignDocument, NodeId, NodeRecord, ParseMode, TEXT_LEVEL, ThemeOverlay};
use akort_design::kiwi::{KiwiValue, import_fig};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::linker::{link_project, load_project_graph};
use akort_design::traits::DesignFormatter as _;
use akort_design::vcs::merge_scenes;
use tempfile::TempDir;

use crate::opacity_projects::{files_below, rewrite};
use crate::opacity_tokens::{black, engine_with, figma_file_at, parse, pixels};
use crate::override_keys::{Extra, fig, instance_nc, layer_nc, row, wire_nodes};
use crate::preserved_roundtrip::mk_guid;

fn float(value: f32) -> KiwiValue {
    KiwiValue::Float(value)
}

fn radii(corners: [f32; 4]) -> Extra {
    vec![
        ("cornerRadius", float(corners[0])),
        ("rectangleTopLeftCornerRadius", float(corners[0])),
        ("rectangleTopRightCornerRadius", float(corners[1])),
        ("rectangleBottomRightCornerRadius", float(corners[2])),
        ("rectangleBottomLeftCornerRadius", float(corners[3])),
    ]
}

fn look(opacity: f32, radius: f32) -> Extra {
    let mut own = radii([radius; 4]);
    own.extend([black(), ("opacity", float(opacity))]);
    own
}

/// An instance as Figma saves it: the record holds the final look, and only `rows` say what is its own.
fn saved(
    local: u32,
    parent: u32,
    id: &str,
    master: u32,
    rows: Vec<KiwiValue>,
    own: Extra,
) -> KiwiValue {
    let KiwiValue::Object(mut fields) = instance_nc(local, id, master, rows) else {
        unreachable!("a record")
    };
    let parent = crate::preserved_roundtrip::mk_pi(1, parent, &format!("{local:06}"));
    let derived = ("derivedSymbolData", KiwiValue::Array(vec![]));
    let own = own.into_iter().chain([derived, ("parentIndex", parent)]);
    fields.extend(own.map(|(name, value)| (name.to_owned(), value)));
    KiwiValue::Object(fields)
}

/// `outer` swaps the instance in `holder` from `old` to `new`; that instance states an opacity of 1 and sharp corners.
fn swapped_file() -> Vec<u8> {
    let mut own = radii([0.0; 4]);
    own.push(("opacity", float(1.0)));
    let nested = saved(
        41,
        40,
        "nested",
        20,
        vec![row(&[(1, 20)], own)],
        look(1.0, 0.0),
    );
    let swap = row(&[(1, 41)], vec![("overriddenSymbolID", mk_guid(1, 21))]);
    fig(
        vec![
            layer_nc(20, 1, "SYMBOL", "old", look(0.5, 12.0)),
            layer_nc(21, 1, "SYMBOL", "new", look(0.25, 16.0)),
            layer_nc(40, 1, "SYMBOL", "holder", vec![]),
            nested,
            saved(50, 1, "outer", 40, vec![swap], vec![]),
        ],
        vec![],
    )
}

/// The alpha of the top left corner and of the middle, rendered through the cache and directly.
fn alphas(engine: &DesignEngine, file: &str, id: &str) -> [[u8; 2]; 2] {
    [false, true].map(|direct| {
        let own = pixels(engine, file, id, direct, None);
        [own[3], own[(20 * 100 + 50) * 4 + 3]]
    })
}

fn build(dir: &TempDir, engine: &DesignEngine, file: &str) -> Vec<u8> {
    let built = engine.compile_to_fig_reported(file, None, None);
    std::fs::read(dir.path().join(built.expect("build").0.path)).expect("read")
}

fn save_build(dir: &TempDir, engine: &DesignEngine, file: &str) {
    let bytes = build(dir, engine, file);
    std::fs::write(dir.path().join("built.fig"), bytes).expect("write");
}

fn linked(engine: &DesignEngine, file: &str) -> AkDesignDocument {
    let parser = AkDesignParser::new();
    let graph = load_project_graph(engine.fs(), &parser, file, ParseMode::LosslessImport);
    link_project(graph.expect("graph")).expect("link").document
}

fn node<'d>(doc: &'d AkDesignDocument, id: &str) -> &'d NodeRecord {
    &doc.nodes[&NodeId::new(id)]
}

#[test]
fn an_own_opacity_and_radius_survive_a_swap_in_the_file_and_in_the_project() {
    let source = swapped_file();
    let (dir, engine) = engine_with("in.fig", &source);
    engine.import("in.fig", "doc").expect("import");
    assert_eq!(
        wire_nodes(&build(&dir, &engine, "doc.akd")),
        wire_nodes(&source)
    );
    save_build(&dir, &engine, "doc.akd");
    for file in ["in.fig", "doc.akd", "built.fig"] {
        assert_eq!(alphas(&engine, file, "outer"), [[255, 255]; 2], "{file}");
    }
}

#[test]
fn a_copied_look_follows_the_component() {
    let source = fig(
        vec![
            layer_nc(20, 1, "SYMBOL", "master", look(0.5, 12.0)),
            saved(30, 1, "copy", 20, vec![], look(0.5, 12.0)),
        ],
        vec![],
    );
    let (dir, engine) = engine_with("in.fig", &source);
    engine.import("in.fig", "doc").expect("import");
    assert_eq!(
        wire_nodes(&build(&dir, &engine, "doc.akd")),
        wire_nodes(&source)
    );
    let text = std::fs::read_to_string(dir.path().join("doc.akd")).expect("read");
    let line = text
        .lines()
        .find(|line| line.contains("id=\"copy\""))
        .expect("copy");
    assert!(
        !line.contains("opacity") && !line.contains("radius"),
        "{line}"
    );

    let edited = text
        .replace("opacity=0.5", "opacity=0.25")
        .replace("radius=12", "radius=0");
    assert_ne!(edited, text);
    std::fs::write(dir.path().join("doc.akd"), edited).expect("write");
    save_build(&dir, &engine, "doc.akd");
    for file in ["doc.akd", "built.fig"] {
        assert_eq!(alphas(&engine, file, "copy"), [[64, 64]; 2], "{file}");
    }
    let built = std::fs::read(dir.path().join("built.fig")).expect("read");
    let data = wire_nodes(&built)[&(1, 30)]
        .field("symbolData")
        .cloned()
        .expect("data");
    let rows = data.field("symbolOverrides").and_then(KiwiValue::as_array);
    let fields = rows
        .unwrap_or_default()
        .iter()
        .filter_map(KiwiValue::as_object);
    let mut fields = fields.flat_map(|row| row.keys());
    assert!(
        fields.all(|field| ["guidPath", "name"].contains(&field.as_str())),
        "{rows:?}"
    );
}

#[test]
fn authored_corners_stay_literal_in_another_mode() {
    let source = r##"design "C" version=1 {
  tokens "T" modes=[light, dark] default=light { radius r = 12 dark=24 }
  component "C" id="c" w=100 h=60 fill=#000000 radius=$r
  artboard "S" id="s" w=100 h=60 fill=#ffffff { instance "c" id="i" radius=[0, 12, 0, 12] }
}
"##;
    let (dir, engine) = engine_with("doc.akd", source.as_bytes());
    save_build(&dir, &engine, "doc.akd");
    let dark = ThemeOverlay {
        active_modes: BTreeMap::from([("T".to_owned(), "dark".to_owned())]),
        ..ThemeOverlay::default()
    };
    let light = pixels(&engine, "doc.akd", "s", true, None);
    assert_eq!((light[0], light[99 * 4]), (0, 255));
    for (file, direct) in [
        ("doc.akd", true),
        ("doc.akd", false),
        ("built.fig", true),
        ("built.fig", false),
    ] {
        let own = pixels(&engine, file, "s", direct, Some(&dark));
        assert!(own == light, "{file} direct={direct}");
    }
}

/// Two modules with an envelope each: the first is of version 1.4.0, the second of today.
#[test]
fn each_text_is_read_at_the_level_of_its_own_envelope() {
    let file = |master: u32, base: u32| {
        let mut sharp = radii([0.0; 4]);
        sharp.push(("opacity", float(1.0)));
        let rows = vec![row(&[(1, master)], sharp)];
        fig(
            vec![
                layer_nc(
                    master,
                    1,
                    "SYMBOL",
                    &format!("master{base}"),
                    look(0.5, 12.0),
                ),
                saved(
                    master + 1,
                    1,
                    &format!("own{base}"),
                    master,
                    rows,
                    look(1.0, 0.0),
                ),
                saved(
                    master + 2,
                    1,
                    &format!("copy{base}"),
                    master,
                    vec![],
                    look(0.5, 12.0),
                ),
            ],
            vec![],
        )
    };
    let (dir, engine) = engine_with("a.fig", &file(100, 1));
    std::fs::write(dir.path().join("b.fig"), file(200, 2)).expect("write");
    engine.import("a.fig", "a").expect("import");
    engine.import("b.fig", "b").expect("import");
    rewrite(dir.path(), |name, own| {
        // Both files have a page of this id.
        if name.contains("/b.") {
            own.replace("page1", "page2")
        } else {
            own
        }
    });
    let plain = |own: &str| own.replace(" opacity=1", "").replace(" radius=0", "");
    rewrite(dir.path(), |name, own| {
        let level = |level: u32| format!(r#""text_level": {level}"#);
        if name.ends_with(".json") && name.contains("/a.") {
            return own.replace(&level(TEXT_LEVEL), &level(13));
        }
        if !name.ends_with(".akd") {
            return own;
        }
        assert!(
            own.contains(" radius=0") && own.contains(" opacity=1"),
            "{own}"
        );
        let own = plain(&own);
        if name.ends_with("a.akd") {
            // Version 1.4.0 printed what the record of an instance copies.
            own.replace("id=\"copy1\"", "id=\"copy1\" opacity=0.5 radius=12")
        } else {
            own
        }
    });
    let entry = joined(dir.path());
    let doc = linked(&engine, entry);
    let both = |id: &str| {
        let own = node(&doc, id);
        (own.states_opacity(), own.states_corner_radii())
    };
    assert_eq!(both("own2"), (false, false), "deleted from the new text");
    assert_eq!(alphas(&engine, entry, "own2"), [[0, 127]; 2]);
    assert_eq!(both("copy2"), (false, false));
    assert_eq!(
        both("own1"),
        (true, true),
        "the old text had no word for it"
    );
    assert_eq!(alphas(&engine, entry, "own1"), [[255, 255]; 2]);
    assert_eq!(
        both("copy1"),
        (false, false),
        "the old text printed the copy"
    );
}

#[test]
fn a_fraction_in_a_new_text_is_no_percent_beside_an_older_one() {
    let (dir, engine) = engine_with("a.fig", &figma_file_at(0, ""));
    std::fs::write(dir.path().join("b.fig"), figma_file_at(100, "2")).expect("write");
    engine.import("a.fig", "a").expect("import");
    engine.import("b.fig", "b").expect("import");
    rewrite(dir.path(), |name, own| {
        let level = |level: u32| format!(r#""text_level": {level}"#);
        let own = if name.contains("/b.") {
            own.replace("page1", "page2")
        } else {
            own
        };
        if name.contains("/a.") && name.ends_with(".json") {
            own.replace(&level(TEXT_LEVEL), &level(12))
        } else if name.ends_with(".akd") {
            // The key of version 1.3.0, which names a fraction today.
            assert!(own.contains("bind opacity_percent"), "{own}");
            own.replace("bind opacity_percent", "bind opacity")
        } else {
            own
        }
    });
    let entry = joined(dir.path());
    let doc = linked(&engine, entry);
    let keys = |id: &str| -> Vec<String> {
        let fields = node(&doc, id).variable_bindings.fields.keys();
        let keys = fields.filter(|key| key.starts_with("opacity"));
        keys.cloned().collect()
    };
    assert_eq!(keys("both"), ["opacity_percent"], "once, not twice");
    assert_eq!(keys("both2"), ["opacity"], "20 as a fraction");
    for direct in [false, true] {
        let alpha = |id: &str| pixels(&engine, entry, id, direct, None)[3];
        assert_eq!([alpha("both"), alpha("both2")], [51, 255], "{direct}");
    }
}

/// The project of `fig` as a text of `level` has it, before anything reads it in the light of its records.
fn text_of_level(fig: &[u8], level: u32, change: impl Fn(String) -> String) -> AkDesignDocument {
    let (doc, _) = import_fig(fig).expect("import");
    let mut own = parse(&change(AkDesignFormatter::new().format(&doc)));
    let mut preserved = doc.preserved.expect("preserved");
    preserved.text_level = level;
    own.preserved = Some(preserved);
    own
}

#[test]
fn a_merge_reads_each_side_at_its_own_level() {
    let mut sharp = radii([0.0; 4]);
    sharp.push(("opacity", float(1.0)));
    let source = fig(
        vec![
            layer_nc(20, 1, "SYMBOL", "master", look(0.5, 12.0)),
            saved(30, 1, "copy", 20, vec![], look(0.5, 12.0)),
            saved(
                31,
                1,
                "own",
                20,
                vec![row(&[(1, 20)], sharp)],
                look(1.0, 0.0),
            ),
        ],
        vec![],
    );
    let plain = |own: String| own.replace(" opacity=1", "").replace(" radius=0", "");
    let older =
        |own: String| plain(own).replace("id=\"copy\"", "id=\"copy\" opacity=0.5 radius=12");
    let states = |doc: &AkDesignDocument, id: &str| {
        (
            node(doc, id).states_opacity(),
            node(doc, id).states_corner_radii(),
        )
    };
    let old = text_of_level(&source, 13, older);
    let kept = text_of_level(&source, TEXT_LEVEL, |own| own);
    let gone = text_of_level(&source, TEXT_LEVEL, plain);
    for (base, ours, theirs, expected) in [
        (&old, &old, &gone, false),
        (&old, &gone, &old, false),
        (&kept, &old, &gone, false),
        (&old, &old, &kept, true),
        (&old, &old, &old, true),
        (&kept, &kept, &old, true),
    ] {
        let merged = merge_scenes(base, ours, theirs).expect("merge");
        assert!(merged.conflicts.is_empty(), "{:?}", merged.conflicts);
        let doc = &merged.document;
        assert_eq!(states(doc, "own"), (expected, expected));
        assert_eq!(states(doc, "copy"), (false, false));
        // One side is of level 13. The merge settled what its instances state, which is level 14, but only
        // an export adds the variables of its shadows, which are level 15.
        let level = doc.preserved.as_ref().expect("preserved").text_level;
        assert_eq!((level, TEXT_LEVEL), (14, 15));
        // Reading it again changes nothing.
        let again = merge_scenes(doc, doc, doc).expect("merge");
        assert_eq!(again.document.nodes, doc.nodes);
    }
}

/// Makes one project of the two imports and returns its entry.
fn joined(dir: &std::path::Path) -> &'static str {
    std::fs::create_dir(dir.join("pages")).expect("create");
    for name in ["a", "b"] {
        let path = dir.join(format!("{name}.akd"));
        let own = std::fs::read_to_string(&path).expect("read");
        let envelope = files_below(dir).into_iter().find(|path| {
            let file = path.file_name().and_then(|file| file.to_str());
            file.is_some_and(|file| {
                file.starts_with(&format!("{name}.")) && file.ends_with(".json")
            })
        });
        let envelope = envelope.expect("an envelope");
        let envelope = envelope.strip_prefix(dir).expect("in the project");
        let own = own.replacen("{\n", &format!("{{\n  preservation {envelope:?}\n"), 1);
        std::fs::write(dir.join(format!("pages/{name}.akd")), own).expect("write");
        std::fs::remove_file(&path).expect("remove");
    }
    let manifest =
        "name = \"P\"\npages = [\"pages/a.akd\", \"pages/b.akd\"]\n\n[rules]\nstrict_ids = false\n";
    std::fs::write(dir.join("akdesign.toml"), manifest).expect("write");
    "akdesign.toml"
}

#[test]
fn a_conflict_shows_that_a_side_states_nothing() {
    let doc = |own: &str| {
        parse(&format!(
            "design \"M\" version=1 {{\n component \"C\" id=\"c\" w=9 h=9 radius=4 opacity=0.5\n artboard \"S\" id=\"s\" w=90 h=90 {{\n instance \"c\" id=\"i\" {own}\n }}\n}}\n"
        ))
    };
    let (base, ours) = (doc("opacity=1 radius=0"), doc(""));
    let merged = merge_scenes(&base, &ours, &doc("opacity=0.25 radius=2")).expect("merge");
    assert_eq!(merged.conflicts.len(), 2, "{:?}", merged.conflicts);
    for conflict in &merged.conflicts {
        assert_ne!(conflict.base, conflict.ours, "{}", conflict.property);
        assert_ne!(conflict.theirs, conflict.ours, "{}", conflict.property);
    }
}
