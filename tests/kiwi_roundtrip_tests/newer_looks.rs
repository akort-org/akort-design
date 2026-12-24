//! Fills, strokes and effects that Figma has had only for a while: the words of the language, and the fields of a file that Figma opened.

use std::collections::BTreeMap;

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::{
    AkDesignDocument, AssetSnapshot, AssetStore, ParseMode, PreservedFigData, TEXT_LEVEL,
};
use akort_design::kiwi::{
    KiwiValue, compile_fig, decode_binary_schema, decode_fig_container, decode_message, import_fig,
    read_zip_archive,
};
use akort_design::lang::{AkDesignFormatter, parse_source};
use akort_design::traits::DesignFormatter as _;
use tempfile::TempDir;

use crate::common::sha256_hex;

type Fields = BTreeMap<String, KiwiValue>;

/// A document with one shape, named "n", that has these rows.
fn document(rows: &str) -> AkDesignDocument {
    let source = format!(
        r#"design "Looks" version=1 {{
  page "Page" id="page" {{
    frame "Board" id="board" x=0 y=0 w=200 h=200 {{
      rect "Tile" id="tile" x=150 y=150 w=10 h=10 fill=#ff0000
      rect "n" id="n" x=10 y=10 w=100 h=80 {{
        {rows}
      }}
    }}
  }}
}}
"#
    );
    let parsed = parse_source(&source, None, ParseMode::Strict);
    parsed
        .unwrap_or_else(|error| panic!("{rows}: {error}"))
        .document
}

/// The nodes of a file by name.
fn nodes(fig: &[u8]) -> BTreeMap<String, Fields> {
    let container = decode_fig_container(&read_zip_archive(fig).unwrap()["canvas.fig"]).unwrap();
    let schema = decode_binary_schema(&container.schema_raw).unwrap();
    let message = decode_message(&schema, "Message", &container.data_raw).unwrap();
    let nodes = message.field("nodeChanges").unwrap().as_array().unwrap();
    let named = nodes.iter().map(|node| {
        let name = node
            .field("name")
            .and_then(KiwiValue::as_str)
            .unwrap_or_default();
        (name.to_owned(), node.as_object().unwrap().clone())
    });
    named.collect()
}

/// The rows of the shape in the text of `doc`.
fn rows(doc: &AkDesignDocument) -> Vec<String> {
    let text = AkDesignFormatter::new().format(doc);
    let shape = text
        .lines()
        .skip_while(|line| !line.contains(r#"rect "n""#));
    let rows = shape.skip(1).take_while(|line| line.trim() != "}");
    rows.map(|line| line.trim().to_owned()).collect()
}

/// The shape as the file stores it, once `row` has come back from there unchanged, also after an edit and from an older text.
fn round_trip(row: &str, assets: &AssetStore) -> Fields {
    let fig = compile_fig(&document(row), assets, None).unwrap();
    let (mut doc, assets) = import_fig(&fig).unwrap();
    assert_eq!(rows(&doc), [row]);
    let wire = nodes(&fig).remove("n").unwrap();
    let look = |fig: &[u8]| {
        let mut wire = nodes(fig).remove("n").unwrap();
        wire.remove("opacity");
        wire.remove("pluginData");
        wire
    };
    let node = doc.nodes.values_mut().find(|node| node.name == "n");
    node.unwrap().opacity = 0.5;
    let edited = compile_fig(&doc, &assets, None).unwrap();
    assert_eq!(look(&edited), look(&fig), "after an edit");
    wire
}

/// The diagnostics of drawing the shape with this row.
fn reported(row: &str, assets: &[(String, Vec<u8>)]) -> Vec<(String, String)> {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir(dir.path().join("assets")).unwrap();
    for (hash, bytes) in assets {
        std::fs::write(dir.path().join(format!("assets/{hash}.png")), bytes).unwrap();
    }
    let text = AkDesignFormatter::new().format(&document(row));
    std::fs::write(dir.path().join("doc.akdesign"), text).unwrap();
    let engine = DesignEngine::new(dir.path()).unwrap();
    let request = RenderRequest::default();
    let drawn = engine.render_direct("doc.akdesign", Some("board"), &request);
    let found = drawn.unwrap().output.diagnostics.into_iter();
    found.map(|found| (found.code, found.message)).collect()
}

fn float(fields: &KiwiValue, name: &str) -> f32 {
    fields.field(name).and_then(KiwiValue::as_f32).unwrap()
}

fn only_paint(wire: &Fields) -> &KiwiValue {
    let [paint] = wire["fillPaints"].as_array().unwrap() else {
        panic!("one paint");
    };
    paint
}

fn photo() -> (String, Vec<u8>) {
    let mut out = std::io::Cursor::new(Vec::new());
    let pixels = image::RgbaImage::from_pixel(4, 2, image::Rgba([200, 90, 30, 255]));
    let picture = image::DynamicImage::ImageRgba8(pixels);
    picture.write_to(&mut out, image::ImageFormat::Png).unwrap();
    let bytes = out.into_inner();
    (sha256_hex(&bytes), bytes)
}

#[test]
fn an_image_is_turned() {
    let (hash, bytes) = photo();
    let mut assets = AssetStore::new();
    assets.insert(hash.clone(), bytes.clone(), AssetSnapshot::default());
    let row = format!(r#"fill image "{hash}" rotation=90"#);
    let wire = round_trip(&row, &assets);
    assert_eq!(float(only_paint(&wire), "rotation"), 90.0);

    let expected = (
        "PaintApproximated".to_owned(),
        "an image that is turned by 90 degrees is drawn upright".to_owned(),
    );
    let stored = [(hash.clone(), bytes)];
    assert!(reported(&row, &stored).contains(&expected));
    for upright in ["", " rotation=360"] {
        let row = format!(r#"fill image "{hash}"{upright}"#);
        assert_eq!(reported(&row, &stored), [], "{row}");
    }

    // A text from before the word existed says nothing about it.
    let fig = compile_fig(&document(&row), &assets, None).unwrap();
    let (mut doc, assets) = import_fig(&fig).unwrap();
    let mut preserved = PreservedFigData::clone(doc.preserved.as_ref().unwrap());
    preserved.text_level = TEXT_LEVEL.min(1);
    doc.preserved = Some(preserved.into());
    let node = doc
        .nodes
        .values_mut()
        .find(|node| node.name == "n")
        .unwrap();
    let plain = document(&row.replace(" rotation=90", ""));
    let plain = plain
        .nodes
        .into_values()
        .find(|node| node.name == "n")
        .unwrap();
    node.fills = plain.fills;
    let older = compile_fig(&doc, &assets, None).unwrap();
    assert_eq!(float(only_paint(&nodes(&older)["n"]), "rotation"), 90.0);
}

#[test]
fn a_gradient_mixes_in_a_space_of_its_own() {
    let none = AssetStore::new();
    let row = "fill linear(#ff0000 0, #0000ff 1) interpolation=oklab";
    let wire = round_trip(row, &none);
    let word = |field: &str| only_paint(&wire).field(field).and_then(KiwiValue::as_str);
    assert_eq!(word("interpolationColorSpace"), Some("OKLAB"));
    assert_eq!(word("interpolationHueMethod"), Some("SHORTER"));
    let message = "a gradient that mixes its colors in oklab is drawn in the space of the document";
    let expected = ("PaintApproximated".to_owned(), message.to_owned());
    assert_eq!(reported(row, &[]), [expected]);

    for (space, hue) in [
        ("oklch", "longer"),
        ("hsl", "increasing"),
        ("srgb-linear", "decreasing"),
    ] {
        for kind in ["radial", "angular", "diamond"] {
            let row = format!("fill {kind}(#ff0000 0, #0000ff 1) interpolation={space} hue={hue}");
            round_trip(&row, &none);
        }
    }
    let plain = round_trip("fill linear(#ff0000 0, #0000ff 1)", &none);
    assert!(
        only_paint(&plain)
            .field("interpolationColorSpace")
            .is_none()
    );
}

#[test]
fn a_pattern_names_the_node_that_is_its_tile() {
    let none = AssetStore::new();
    let wire = round_trip(r#"fill pattern "tile" spacing=[4, 4]"#, &none);
    let paint = only_paint(&wire);
    let word = |field: &str| paint.field(field).and_then(KiwiValue::as_str);
    for (field, expected) in [
        ("type", "PATTERN"),
        ("patternTileType", "RECTANGULAR"),
        ("horizontalAlignment", "START"),
        ("verticalAlignment", "START"),
    ] {
        assert_eq!(word(field), Some(expected));
    }
    assert_eq!([float(paint, "scale"), float(paint, "spacing")], [1.0, 0.0]);
    let spacing = paint.field("patternSpacing").unwrap();
    assert_eq!([float(spacing, "x"), float(spacing, "y")], [4.0, 4.0]);
    let fig = compile_fig(&document(r#"fill pattern "tile""#), &none, None).unwrap();
    assert_eq!(paint.field("sourceNodeId"), nodes(&fig)["Tile"].get("guid"));
    assert_eq!(paint.as_object().unwrap().len(), 11);

    let row = r#"fill pattern "tile" tile=horizontal-hexagonal scale=0.5 spacing=[0.25, 0] align-x=center align-y=end opacity=0.5"#;
    round_trip(row, &none);
    assert_eq!(reported(row, &[]), []);
    let error = compile_fig(&document(r#"fill pattern "nowhere""#), &none, None).unwrap_err();
    assert!(
        error.to_string().contains("the source `nowhere`"),
        "{error}"
    );
}
