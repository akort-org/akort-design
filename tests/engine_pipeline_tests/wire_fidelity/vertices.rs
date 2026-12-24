//! Caps, joins and radii of single vertices, and the radius of a whole vector.

use super::*;
use akort_design::error::DesignError;
use akort_design::kiwi::decode_commands_blob;

/// `(styleID, x, y)` of every vertex of the network, and the rows of the table as text.
fn network(wire: &Wire, name: &str) -> (Vec<(u32, f32, f32)>, Vec<String>) {
    let data = wire.node(name).field("vectorData").expect("vectorData");
    let blob = wire.blob(data.field("vectorNetworkBlob"));
    let words: Vec<[u8; 4]> = blob.as_chunks::<4>().0.to_vec();
    let count = u32::from_le_bytes(words[0]) as usize;
    let vertices = words[3..].as_chunks::<3>().0.iter().take(count);
    let vertices = vertices.map(|[style, x, y]| {
        (
            u32::from_le_bytes(*style),
            f32::from_le_bytes(*x),
            f32::from_le_bytes(*y),
        )
    });
    let table = data
        .field("styleOverrideTable")
        .and_then(KiwiValue::as_array);
    let rows = table.unwrap_or_default().iter().map(|row| {
        let text = |field: &str| {
            let value = row.field(field)?;
            let text = value.as_str().map(str::to_owned);
            Some(format!(
                "{field}={}",
                text.or_else(|| value.as_f32().map(|v| v.to_string()))?
            ))
        };
        let id = row.field("styleID").and_then(KiwiValue::as_u32).unwrap();
        let fields = ["strokeCap", "strokeJoin", "cornerRadius"].into_iter();
        let fields: Vec<_> = fields.filter_map(text).collect();
        format!("{id}: {}", fields.join(" "))
    });
    (vertices.collect(), rows.collect())
}

fn geometry(wire: &Wire, name: &str, field: &str) -> Vec<String> {
    let entries = wire.node(name).field(field).and_then(KiwiValue::as_array);
    let entries = entries.unwrap_or_default().iter();
    entries
        .map(|entry| decode_commands_blob(wire.blob(entry.field("commandsBlob"))).unwrap())
        .collect()
}

#[test]
fn an_arrow_has_a_head_at_one_end_only() {
    let wire = stable(
        r##"vector "arrow" id="arrow" x=10 y=20 w=100 h=40 path="M 0 40 L 60 40 L 100 0" {
          stroke #000000 weight=4 align=center cap=round
          vertex last cap=triangle-arrow
          vertex 1 join=bevel
        }"##,
    );
    let (vertices, rows) = network(&wire, "arrow");
    assert_eq!(vertices, [(0, 0.0, 40.0), (1, 60.0, 40.0), (2, 100.0, 0.0)]);
    assert_eq!(
        rows,
        ["1: strokeJoin=BEVEL", "2: strokeCap=ARROW_EQUILATERAL"]
    );
    let cap = wire
        .node("arrow")
        .field("strokeCap")
        .and_then(KiwiValue::as_str);
    assert_eq!(cap, Some("ROUND"));
    assert_eq!(geometry(&wire, "arrow", "strokeGeometry").len(), 1);
}

#[test]
fn a_radius_rounds_the_fill_and_the_stroke_but_not_the_network() {
    let wire = stable(
        r##"vector "bar" id="bar" x=10 y=20 w=40 h=80 path="M 0 0 L 40 0 L 40 80 L 0 80 Z" radius=10 fill=#00ff00 {
          stroke #000000 weight=6 align=center
          vertex 2 radius=0
        }"##,
    );
    let (vertices, rows) = network(&wire, "bar");
    let expected = [
        (0, 0.0, 0.0),
        (0, 40.0, 0.0),
        (1, 40.0, 80.0),
        (0, 0.0, 80.0),
    ];
    assert_eq!(
        (vertices.as_slice(), rows),
        (&expected[..], vec!["1: cornerRadius=0".to_owned()])
    );
    let radius = wire
        .node("bar")
        .field("cornerRadius")
        .and_then(KiwiValue::as_f32);
    assert_eq!(radius, Some(10.0));
    let fill = &geometry(&wire, "bar", "fillGeometry")[0];
    assert!(
        fill.starts_with("M 0 10 C ") && fill.contains(" L 40 80 "),
        "{fill}"
    );
    // The sharp corner of the stroke would be at (-3, -3).
    let stroke = &geometry(&wire, "bar", "strokeGeometry")[0];
    let numbers: Vec<f32> = stroke
        .split(' ')
        .filter_map(|word| word.parse().ok())
        .collect();
    let near = numbers.as_chunks::<2>().0.iter().map(|[x, y]| x + y);
    assert!(near.fold(f32::MAX, f32::min) > -2.0, "{stroke}");
    assert!(
        numbers.as_chunks::<2>().0.contains(&[43.0, 83.0]),
        "{stroke}"
    );
}

#[test]
fn a_vertex_that_does_not_exist_is_an_error() {
    let dir = TempDir::new().expect("tempdir");
    let source = |row: &str| {
        format!(
            "design \"D\" version=1 {{ artboard \"B\" id=\"b\" w=100 h=100 {{ vector \"v\" id=\"v\" w=9 h=9 path=\"M 0 0 L 9 9\" {{ stroke #000000\n{row} }} }} }}"
        )
    };
    for (row, message) in [
        ("vertex 2 cap=round", "2 vertices"),
        ("vertex 0 cap=round vertex first join=round", "styled twice"),
        ("vertex 0 weight=3", "unknown `vertex` attribute"),
    ] {
        write_workspace_file(dir.path(), "doc.akdesign", source(row).as_bytes());
        let engine = akort_design::engine::DesignEngine::new(dir.path()).expect("engine");
        let error: DesignError = engine
            .compile_to_fig("doc.akdesign", None, None)
            .unwrap_err();
        assert!(error.to_string().contains(message), "{row}: {error}");
    }
}

#[test]
fn every_cap_reaches_the_wire_and_comes_back() {
    let caps = [
        ("none", None),
        ("round", Some("ROUND")),
        ("square", Some("SQUARE")),
        ("line-arrow", Some("ARROW_LINES")),
        ("triangle-arrow", Some("ARROW_EQUILATERAL")),
        ("triangle-filled", Some("TRIANGLE_FILLED")),
        ("diamond", Some("DIAMOND_FILLED")),
        ("circle", Some("CIRCLE_FILLED")),
    ];
    let nodes = caps.map(|(cap, _)| {
        format!(
            r##"    vector "{cap}" id="v-{cap}" x=10 y=10 w=90 h=40 path="M 0 40 L 90 0" winding="NONE" {{
      stroke #000000 weight=2 align=center cap={cap}
    }}"##
        )
    });
    let wire = stable(&nodes.join("\n"));
    for (cap, want) in caps {
        let stored = wire
            .node(cap)
            .field("strokeCap")
            .and_then(KiwiValue::as_str);
        assert_eq!(stored.filter(|name| *name != "NONE"), want, "{cap}");
    }
}
