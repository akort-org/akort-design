//! Values that follow from other fields or name other nodes, where two sides of a merge touch them.

use akort_design::ir::{AkDesignDocument, NodeId, NodeRecord, ParseMode, SourceId, Transform2D};
use akort_design::lang::{AkDesignFormatter, parse_source};
use akort_design::traits::DesignFormatter as _;
use akort_design::vcs::merge_scenes;

fn doc(layers: &str) -> AkDesignDocument {
    let source = format!(
        "design \"D\" version=1 {{\n  artboard \"A\" id=\"a\" w=300 h=300 {{\n{layers}\n  }}\n}}\n"
    );
    let parsed = parse_source(&source, None, ParseMode::Strict);
    parsed.expect("parse").document
}

/// The digits of a turn that the angle alone does not give back.
fn turned(x: f32) -> AkDesignDocument {
    let mut doc = doc(&format!(
        "rect \"R\" id=\"r\" x={x} y=20 w=37 h=23 rotation=30 fill=#ff0000"
    ));
    let own = node(&mut doc);
    own.matrix = Some(Transform2D {
        m00: 0.866_025_4,
        m01: -0.500_000_06,
        m02: x + 1.0,
        m10: 0.499_999_97,
        m11: 0.866_025_5,
        m12: 12.0,
    });
    doc
}

fn node(doc: &mut AkDesignDocument) -> &mut NodeRecord {
    doc.nodes.get_mut(&NodeId::new("r")).expect("rect")
}

#[test]
fn moving_and_resizing_a_turned_layer_is_no_conflict() {
    let (base, ours, mut theirs) = (turned(10.0), turned(50.0), turned(10.0));
    let own = node(&mut theirs);
    own.width = 80.0;
    own.matrix = own.matrix.map(|matrix| Transform2D {
        m02: matrix.m02 + 3.0,
        ..matrix
    });
    let mut merged = merge_scenes(&base, &ours, &theirs).expect("merge");
    assert!(merged.conflicts.is_empty(), "{:?}", merged.conflicts);
    let own = node(&mut merged.document);
    assert_eq!((own.transform.m02, own.width), (50.0, 80.0));
    let turn = own.matrix.expect("the digits of the turn").m01;
    assert_eq!(turn, -0.500_000_06);
}

#[test]
fn a_turn_of_one_side_wins_over_the_old_digits_of_the_other() {
    let (base, mut ours, theirs) = (turned(10.0), turned(10.0), turned(50.0));
    let own = node(&mut ours);
    (own.rotation, own.matrix) = (45.0, None);
    let mut merged = merge_scenes(&base, &ours, &theirs).expect("merge");
    assert!(merged.conflicts.is_empty(), "{:?}", merged.conflicts);
    let own = node(&mut merged.document);
    assert_eq!((own.transform.m02, own.rotation), (50.0, 45.0));
    assert_eq!(own.matrix, None);
}

#[test]
fn a_pattern_follows_its_source_to_a_new_id() {
    let base = doc("rect \"R\" id=\"r\" w=9 h=9 fill=#ff0000");
    let with_tile = |source_id: &str, name: &str, fill: &str| {
        let mut doc = doc(&format!(
            "rect \"R\" id=\"r\" w=9 h=9 fill=#ff0000\nrect \"{name}\" id=\"tile\" x=40 w=5 h=5 fill=#00ff00\n{fill}"
        ));
        let tile = doc.nodes.get_mut(&NodeId::new("tile")).expect("tile");
        tile.source_id = Some(SourceId::new(source_id).expect("id"));
        doc
    };
    let ours = with_tile("ours.tile", "Ours", "");
    let theirs = with_tile(
        "theirs.tile",
        "Theirs",
        "rect \"P\" id=\"p\" x=80 w=50 h=50 { fill pattern \"tile\" }",
    );
    let merged = merge_scenes(&base, &ours, &theirs).expect("merge");
    assert!(merged.conflicts.is_empty(), "{:?}", merged.conflicts);
    let mut nodes = merged.document.nodes.values();
    let source = nodes.find(|node| node.name == "Theirs").expect("tile");
    assert_ne!(source.id.as_str(), "tile", "both sides added that id");
    let text = AkDesignFormatter::new().format(&merged.document);
    let expected = format!("pattern \"{}\"", source.id);
    assert!(text.contains(&expected), "{text}");
}
