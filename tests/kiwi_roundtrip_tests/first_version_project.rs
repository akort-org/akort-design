//! A project whose texts and envelope the first version with split projects wrote (main at 5d930bed, `import source.fig --split`).
//!
//! `source.fig` is made by us; it has what those texts had no words for. Do not write the project anew with a later version.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use akort_design::engine::DesignEngine;
use akort_design::fs::JailedFs;
use akort_design::ir::{CapabilityDiagnostic, ParseMode};
use akort_design::kiwi::KiwiValue;
use akort_design::lang::AkDesignParser;
use akort_design::linker::{link_project, load_project_graph};
use akort_design::split_io::baselines::compute_legacy_baseline_digest_candidates;
use tempfile::TempDir;

use crate::override_keys::wire_nodes;

const FILES: [&str; 7] = [
    "akdesign.toml",
    "assets/7cb78957faaa62b71d5817708932e11535e1d9d5c824dfc0496b214567aa576f.png",
    "components/chip.akdesign",
    "pages/page.akdesign",
    "preservation/fig-envelope.json",
    "screens/uses.akdesign",
    "tokens/tokens.akdesign",
];
const CARD: &str = "screens/card.akdesign";

type Records = BTreeMap<String, KiwiValue>;

fn fixture(name: &str) -> Vec<u8> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/first_version_project");
    std::fs::read(root.join(name)).expect("fixture")
}

fn by_name(fig: &[u8]) -> Records {
    let nodes = wire_nodes(fig).into_values();
    let named = nodes.map(|node| {
        let field = |name| node.field(name).and_then(KiwiValue::as_str).unwrap_or("");
        (format!("{} {}", field("type"), field("name")), node)
    });
    named.collect()
}

/// The project in a directory of its own, after `edit` of the screen with the texts.
fn project(edit: impl Fn(String) -> String) -> TempDir {
    let dir = TempDir::new().expect("temp dir");
    let card = String::from_utf8(fixture(CARD)).expect("text");
    let card = (CARD, edit(card).into_bytes());
    for (name, bytes) in FILES
        .map(|name| (name, fixture(name)))
        .into_iter()
        .chain([card])
    {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().expect("directory")).expect("create");
        std::fs::write(path, bytes).expect("write");
    }
    dir
}

fn build(edit: impl Fn(String) -> String) -> (Records, Vec<CapabilityDiagnostic>) {
    let dir = project(edit);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let built = engine.compile_to_fig_reported("akdesign.toml", None, None);
    let (artifact, found) = built.expect("build");
    let fig = std::fs::read(dir.path().join(artifact.path)).expect("read .fig");
    (by_name(&fig), found)
}

/// The fields in which two records differ.
fn changed(own: &KiwiValue, stored: &KiwiValue) -> BTreeSet<String> {
    let fields = [own, stored].map(|record| record.as_object().expect("record"));
    let names = fields.iter().flat_map(|fields| fields.keys());
    let changed = names.filter(|name| fields[0].get(*name) != fields[1].get(*name));
    changed.cloned().collect()
}

/// Else every node counts as edited, and all that only its record says is dropped.
#[test]
fn the_digests_of_that_version_still_match() {
    let dir = project(|text| text);
    let jailed = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = AkDesignParser::new();
    let graph = load_project_graph(&jailed, &parser, "akdesign.toml", ParseMode::LosslessImport);
    let doc = link_project(graph.expect("graph")).expect("link").document;
    let preserved = doc.preserved.as_ref().expect("envelope");
    let own = compute_legacy_baseline_digest_candidates(&doc);
    // The place of the component is not in the texts.
    let moved = ["chip", "parts"];
    for (id, digest) in &preserved.baseline_node_digests {
        let matches = own.nodes[id].contains(digest);
        assert_eq!(matches, !moved.contains(&id.as_str()), "{id}");
    }
    assert_eq!(preserved.baseline_style_digests.len(), 3);
    for (name, digest) in &preserved.baseline_style_digests {
        assert!(own.styles[name].contains(digest), "{name}");
    }
}

#[test]
fn an_unedited_project_builds_the_file_it_came_from() {
    let (own, found) = build(|text| text);
    let stored = by_name(&fixture("source.fig"));
    assert!(own.keys().eq(stored.keys()), "{:?}", own.keys());
    for (name, record) in &stored {
        // That version lost the place of a component inside a section.
        let expected = match name.as_str() {
            "SYMBOL Chip" => BTreeSet::from(["parentIndex".to_owned()]),
            "DOCUMENT small" => continue,
            _ => BTreeSet::new(),
        };
        assert_eq!(changed(&own[name], record), expected, "{name}");
    }
    let moved = found
        .iter()
        .filter(|found| found.code == "NestedComponentsMoved");
    let moved: Vec<_> = moved.collect();
    assert_eq!(moved.len(), 1, "{found:?}");
    assert_eq!(moved[0].node_id.as_deref(), Some("chip"));
    assert!(moved[0].message.contains("import the .fig file again"));
}

#[test]
fn an_edited_layer_keeps_what_its_text_could_not_say() {
    let (own, _) = build(|text| text.replace(" x=10 ", " x=10 opacity=0.5 "));
    let stored = by_name(&fixture("source.fig"));
    let mut edited = 0;
    for (name, record) in &stored {
        let changes = changed(&own[name], record);
        if !changes.contains("opacity") {
            continue;
        }
        edited += 1;
        assert_eq!(changes, BTreeSet::from(["opacity".to_owned()]), "{name}");
    }
    assert_eq!(edited, 11);
}

/// The last digits of a turn come from the record, but never the place, however little it was moved.
#[test]
fn a_layer_that_was_moved_a_little_stays_where_it_was_put() {
    const STEP: f32 = 0.0005;
    let place = |records: &Records, name: &str| {
        let transform = records[name].field("transform").expect("transform").clone();
        ["m00", "m01", "m10", "m11", "m02", "m12"].map(|at| {
            let value = transform.field(at).and_then(KiwiValue::as_f32);
            value.expect("number")
        })
    };
    let (own, _) = build(|text| {
        let text = text.replace("id=\"plain\" x=10 ", "id=\"plain\" x=10.0005 ");
        text.replace("id=\"turned\" x=40 ", "id=\"turned\" x=40.0005 ")
    });
    let stored = by_name(&fixture("source.fig"));
    for name in ["TEXT Plain", "RECTANGLE Turned"] {
        let (own, stored) = (place(&own, name), place(&stored, name));
        assert_eq!(own[..4], stored[..4], "{name}: the turn");
        assert!(
            (own[4] - stored[4] - STEP).abs() < 1e-5,
            "{name}: {own:?} {stored:?}"
        );
        assert_eq!(own[5], stored[5], "{name}");
    }
}
