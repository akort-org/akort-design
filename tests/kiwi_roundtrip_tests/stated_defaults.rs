//! `radius=0` and `opacity=1` on an instance are statements of their own, unlike an attribute that is not there.
use akort_design::engine::DesignEngine;
use akort_design::ir::{AkDesignDocument, AssetStore, CornerRadii, NodeId, StatedLook, TEXT_LEVEL};
use akort_design::kiwi::{KiwiValue, compile_fig, import_fig};
use akort_design::lang::AkDesignFormatter;
use akort_design::traits::DesignFormatter as _;
use akort_design::vcs::merge_scenes;

use crate::opacity_projects::rewrite;
use crate::opacity_tokens::{black, engine_with, parse, pixels};
use crate::override_keys::{fig, instance_nc, layer_nc, row, wire_nodes};

const HALF: u8 = 127;
const QUARTER: u8 = 191;

const HEAD: &str = r##"design "Stated" version=1 {
  tokens "T" modes=[m] {
    float half = 0.5
    float one = 1
    radius r = 12
    radius none = 0
  }
  component "Plain" id="c" w=30 h=30 fill=#000000 radius=12 opacity=0.5
  component "Bound" id="t" w=30 h=30 fill=#000000 radius=$r opacity=$half
  component "Mixed" id="m" w=30 h=30 fill=#000000 radius=[12, 0, 12, 0]
  component "Other" id="d" w=30 h=30 fill=#000000 radius=12 opacity=0.25
  component-set "Set" id="set" w=80 h=30 {
    component "S=a" id="set.a" w=30 h=30 fill=#000000 radius=12 opacity=0.5 {}
    component "S=b" id="set.b" x=40 w=30 h=30 fill=#000000 radius=12 opacity=0.25 {}
  }
  component "Holder" id="h" w=30 h=30 {
    instance "c" id="h.free"
  }
  component "HolderStated" id="hs" w=30 h=30 {
    instance "c" id="hs.own" radius=0 opacity=1
  }
  component "HolderSet" id="hv" w=30 h=30 {
    instance "set" id="hv.free"
  }
  component "HolderSetStated" id="hvs" w=30 h=30 {
    instance "set" id="hvs.own" radius=0 opacity=1
  }
"##;

/// Instance, the grey of its middle, and whether its top left and top right corners are sharp.
const CASES: &[(&str, u8, [bool; 2])] = &[
    (r#"instance "c" ID"#, HALF, [false, false]),
    (r#"instance "c" ID opacity=1"#, 0, [false, false]),
    (r#"instance "c" ID opacity=0.25"#, QUARTER, [false, false]),
    (r#"instance "c" ID radius=0"#, HALF, [true, true]),
    (
        r#"instance "c" ID radius=[0, 0, 0, 0] opacity=1"#,
        0,
        [true, true],
    ),
    (
        r#"instance "c" ID radius=[0, 12, 12, 12]"#,
        HALF,
        [true, false],
    ),
    (r#"instance "c" ID opacity=$T.one"#, 0, [false, false]),
    (r#"instance "c" ID radius=$T.none"#, HALF, [true, true]),
    (
        r#"instance "c" ID { bind top_left_radius $T.none }"#,
        HALF,
        [true, false],
    ),
    (r#"instance "t" ID"#, HALF, [false, false]),
    (r#"instance "t" ID opacity=1"#, 0, [false, false]),
    (r#"instance "t" ID radius=0"#, HALF, [true, true]),
    (
        r#"instance "t" ID radius=[0, 12, 0, 12]"#,
        HALF,
        [true, false],
    ),
    (r#"instance "m" ID"#, 0, [false, true]),
    (r#"instance "m" ID radius=0"#, 0, [true, true]),
    (r#"instance "set" ID"#, HALF, [false, false]),
    (
        r#"instance "set" ID { override S="b" }"#,
        QUARTER,
        [false, false],
    ),
    (
        r#"instance "set" ID radius=0 opacity=1 { override S="b" }"#,
        0,
        [true, true],
    ),
    (r#"instance "h" ID"#, HALF, [false, false]),
    (
        r#"instance "h" ID { override "h.free" opacity=1 }"#,
        0,
        [false, false],
    ),
    (
        r#"instance "h" ID { override "h.free" component="d" }"#,
        QUARTER,
        [false, false],
    ),
    (r#"instance "hs" ID"#, 0, [true, true]),
    (
        r#"instance "hs" ID { override "hs.own" opacity=0.25 }"#,
        QUARTER,
        [true, true],
    ),
    (r#"instance "hv" ID"#, HALF, [false, false]),
    (
        r#"instance "hv" ID { override "hv.free" prop={S: "b"} }"#,
        QUARTER,
        [false, false],
    ),
    (
        r#"instance "hvs" ID { override "hvs.own" prop={S: "b"} }"#,
        0,
        [true, true],
    ),
];

const COLUMNS: usize = 9;
const WIDTH: usize = COLUMNS * 40;

fn board() -> String {
    let rows = CASES.iter().enumerate().map(|(i, (own, ..))| {
        let (x, y) = (i % COLUMNS * 40, i / COLUMNS * 40);
        own.replacen("ID", &format!("id=\"i{i}\" x={x} y={y}"), 1) + "\n"
    });
    let rows: String = rows.collect();
    format!("{HEAD}artboard \"Board\" id=\"s\" w={WIDTH} h=120 fill=#ffffff {{\n{rows}}}\n}}\n")
}

fn node<'d>(doc: &'d AkDesignDocument, id: &str) -> &'d akort_design::ir::NodeRecord {
    &doc.nodes[&NodeId::new(id)]
}

fn assert_board(pixels: &[u8], way: &str) {
    for (i, (own, middle, sharp)) in CASES.iter().enumerate() {
        let (x, y) = (i % COLUMNS * 40, i / COLUMNS * 40);
        let at = |dx: usize, dy: usize| pixels[((y + dy) * WIDTH + x + dx) * 4];
        assert!(
            at(15, 15).abs_diff(*middle) <= 1,
            "{way}: {own}: {}",
            at(15, 15)
        );
        for (corner, is_sharp) in [at(1, 1), at(28, 1)].into_iter().zip(sharp) {
            let expected = if *is_sharp { *middle } else { 255 };
            assert!(
                corner.abs_diff(expected) <= 1,
                "{way}: {own}: corner {corner}"
            );
        }
    }
}

fn format(doc: &AkDesignDocument) -> String {
    AkDesignFormatter::new().format(doc)
}

#[test]
fn a_stated_default_wins_and_an_unset_value_is_inherited_in_every_way_to_render() {
    let (dir, engine) = engine_with("doc.akd", board().as_bytes());
    let built = engine.compile_to_fig_reported("doc.akd", None, None);
    let path = built.expect("build").0.path;
    let fig = std::fs::read(dir.path().join(path)).expect("read");
    std::fs::write(dir.path().join("built.fig"), &fig).expect("write");
    let (imported, _) = import_fig(&fig).expect("import");
    std::fs::write(dir.path().join("again.akd"), format(&imported)).expect("write");
    for file in ["doc.akd", "built.fig", "again.akd"] {
        for direct in [true, false] {
            let own = pixels(&engine, file, "s", direct, None);
            assert_board(&own, &format!("{file} direct={direct}"));
        }
    }
}

#[test]
fn the_formatter_keeps_what_an_instance_states_and_nothing_else() {
    let source = r##"design "F" version=1 {
  component "C" id="c" w=30 h=30 radius=12 opacity=0.5
  artboard "S" id="s" w=90 h=90 {
    instance "c" id="both" radius=0 opacity=1
    instance "c" id="zeros" radius=[0, 0, 0, 0]
    instance "c" id="free"
    rect "R" id="r" w=9 h=9 radius=0 opacity=1
  }
}
"##;
    let doc = parse(source);
    assert!(node(&doc, "both").states_opacity() && node(&doc, "both").states_corner_radii());
    assert!(!node(&doc, "zeros").states_opacity() && node(&doc, "zeros").states_corner_radii());
    for id in ["free", "r"] {
        assert!(node(&doc, id).stated_look.is_empty(), "{id}");
    }
    let text = format(&doc);
    let line = |id: &str| {
        let found = text
            .lines()
            .find(|line| line.contains(&format!("id=\"{id}\"")));
        found.expect(id).to_owned()
    };
    assert!(line("both").contains("radius=0") && line("both").contains("opacity=1"));
    assert!(line("zeros").contains("radius=0") && !line("zeros").contains("opacity"));
    for id in ["free", "r"] {
        assert!(
            !line(id).contains("radius") && !line(id).contains("opacity"),
            "{id}"
        );
    }
    assert_eq!(parse(&text).nodes, doc.nodes);
    assert_eq!(format(&parse(&text)), text);
}

#[test]
fn a_file_keeps_the_statements_and_an_import_builds_the_same_records() {
    let doc = parse(&board());
    let fig = compile_fig(&doc, &AssetStore::new(), None).expect("build");
    let (imported, assets) = import_fig(&fig).expect("import");
    for (id, own) in &doc.nodes {
        assert_eq!(
            node(&imported, id.as_str()).stated_look,
            own.stated_look,
            "{id}"
        );
    }
    let again = compile_fig(&imported, &assets, None).expect("build again");
    assert_eq!(wire_nodes(&again), wire_nodes(&fig));
}

/// As Figma writes it: the record leaves out a radius of 0, and only the row of the instance states it.
fn figma_file() -> Vec<u8> {
    let float = KiwiValue::Float;
    let derived = || ("derivedSymbolData", KiwiValue::Array(vec![]));
    let look = || {
        vec![
            black(),
            ("cornerRadius", float(12.0)),
            ("opacity", float(0.5)),
        ]
    };
    let instance = |local: u32, id: &str, rows, own: Vec<(&'static str, KiwiValue)>| {
        let KiwiValue::Object(mut fields) = instance_nc(local, id, 20, rows) else {
            unreachable!("a record")
        };
        let own = own.into_iter().chain([black(), derived()]);
        fields.extend(own.map(|(name, value)| (name.to_owned(), value)));
        KiwiValue::Object(fields)
    };
    let sharp = row(
        &[(1, 20)],
        vec![("cornerRadius", float(0.0)), ("opacity", float(1.0))],
    );
    fig(
        vec![
            layer_nc(20, 1, "SYMBOL", "master", look()),
            instance(30, "copy", vec![], look()),
            instance(31, "sharp", vec![sharp], vec![("opacity", float(1.0))]),
        ],
        vec![],
    )
}

fn looks(engine: &DesignEngine, file: &str, id: &str) -> [[u8; 2]; 2] {
    [false, true].map(|direct| {
        let own = pixels(engine, file, id, direct, None);
        [own[3], own[(20 * 100 + 50) * 4 + 3]]
    })
}

const COPY: [[u8; 2]; 2] = [[0, 127]; 2];
const SHARP: [[u8; 2]; 2] = [[255, 255]; 2];

#[test]
fn a_figma_record_draws_its_opacity_once_and_its_sharp_corners() {
    let source = figma_file();
    let (dir, engine) = engine_with("in.fig", &source);
    engine.import("in.fig", "doc").expect("import");
    for file in ["in.fig", "doc.akd"] {
        assert_eq!(looks(&engine, file, "copy"), COPY, "{file}");
        assert_eq!(looks(&engine, file, "sharp"), SHARP, "{file}");
    }
    let built = engine.compile_to_fig_reported("doc.akd", None, None);
    let built = std::fs::read(dir.path().join(built.expect("build").0.path)).expect("read");
    assert_eq!(wire_nodes(&built), wire_nodes(&source));
}

#[test]
fn an_older_project_gets_its_statements_and_a_removed_one_is_gone() {
    let source = figma_file();
    let (dir, engine) = engine_with("in.fig", &source);
    engine.import("in.fig", "doc").expect("import");
    let (mut doc, _) = import_fig(&source).expect("import");
    let digests =
        |doc: &AkDesignDocument| akort_design::split_io::compute_baseline_digests(doc).nodes;
    let now = digests(&doc);
    // Version 1.4.0 kept every copy and no statement.
    let ids = ["sharp", "copy"].map(NodeId::new);
    for id in &ids {
        doc.nodes.get_mut(id).expect("instance").stated_look = StatedLook::default();
    }
    let copy = doc.nodes.get_mut(&ids[1]).expect("copy");
    (copy.opacity, copy.corner_radii) = (0.5, CornerRadii::uniform(12.0));
    let then = digests(&doc);

    rewrite(dir.path(), |name, own| {
        if !name.ends_with(".akd") {
            return own;
        }
        assert!(
            own.contains(" opacity=1") && own.contains(" radius=0"),
            "{own}"
        );
        own.replace(" opacity=1", "").replace(" radius=0", "")
    });
    assert_eq!(looks(&engine, "doc.akd", "sharp"), COPY, "removed by hand");

    rewrite(dir.path(), |name, own| {
        if name.ends_with(".akd") {
            return own.replace("id=\"copy\"", "id=\"copy\" opacity=0.5 radius=12");
        }
        let level = |level: u32| format!(r#""text_level": {level}"#);
        let own = own.replace(&level(TEXT_LEVEL), &level(13));
        ids.iter().fold(own, |own, id| {
            assert!(now[id] != then[id] && own.contains(&now[id]), "{id}");
            own.replace(&now[id], &then[id])
        })
    });
    assert_eq!(looks(&engine, "doc.akd", "sharp"), SHARP, "version 1.4.0");
    let built = |engine: &DesignEngine| {
        let built = engine.compile_to_fig_reported("doc.akd", None, None);
        std::fs::read(dir.path().join(built.expect("build").0.path)).expect("read")
    };
    assert_eq!(wire_nodes(&built(&engine)), wire_nodes(&source));

    // Only the component changes, and what the text of its instance copies goes with it.
    rewrite(dir.path(), |name, own| {
        if !name.ends_with(".akd") {
            return own;
        }
        let is_master = |line: &&str| line.contains("id=\"master\"");
        let line = own.lines().find(is_master).expect("master").to_owned();
        own.replace(&line, &line.replace("opacity=0.5", "opacity=0.25"))
    });
    assert_eq!(looks(&engine, "doc.akd", "copy"), [[0, 64]; 2]);
    assert_eq!(looks(&engine, "doc.akd", "sharp"), SHARP);
}

#[test]
fn a_merge_keeps_a_statement_and_reports_two_that_differ() {
    let doc = |own: &str| {
        parse(&format!(
            "design \"M\" version=1 {{\n component \"C\" id=\"c\" w=9 h=9 radius=4 opacity=0.5\n artboard \"S\" id=\"s\" w=90 h=90 {{\n instance \"c\" id=\"i\" {own}\n }}\n}}\n"
        ))
    };
    let (free, stated) = (doc(""), doc("radius=0 opacity=1"));
    for (ours, theirs) in [(&free, &stated), (&stated, &free)] {
        let merged = merge_scenes(&free, ours, theirs).expect("merge");
        assert!(merged.conflicts.is_empty(), "{:?}", merged.conflicts);
        let own = node(&merged.document, "i");
        assert_eq!(own.stated_look, node(&stated, "i").stated_look);
    }
    let merged = merge_scenes(&stated, &stated, &free).expect("merge");
    assert!(node(&merged.document, "i").stated_look.is_empty());

    let other = doc("radius=2 opacity=0.25");
    let merged = merge_scenes(&free, &other, &stated).expect("merge");
    let fields: Vec<_> = merged
        .conflicts
        .iter()
        .map(|own| own.property.as_str())
        .collect();
    assert_eq!(fields, ["corner_radii", "opacity"]);
    let own = node(&merged.document, "i");
    assert_eq!(
        (own.opacity, own.corner_radii),
        (0.25, CornerRadii::uniform(2.0))
    );
    assert!(own.states_opacity() && own.states_corner_radii());
}
