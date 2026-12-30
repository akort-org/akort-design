//! Fills, strokes and effects that Figma has had only for a while: the words of the language, and the fields of a file that Figma opened.

use std::collections::BTreeMap;

use akort_design::engine::{DesignEngine, ListCacheMode, RenderRequest};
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
    assert_eq!(rows(&doc).join("\n"), row);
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
        "an image that is turned by 45 degrees is drawn upright".to_owned(),
    );
    let stored = [(hash.clone(), bytes)];
    let between = row.replace("90", "45");
    assert!(reported(&between, &stored).contains(&expected));
    for drawn in ["", " rotation=90", " rotation=360"] {
        let row = format!(r#"fill image "{hash}"{drawn}"#);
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
    // Figma's exports mix in the space of the document, whatever the paint says; so do we, and say it.
    let found = reported(row, &[]);
    let codes: Vec<&str> = found.iter().map(|(code, _)| code.as_str()).collect();
    assert_eq!(codes, ["GradientInterpolationNotDrawn"]);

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
    let message = "a pattern that is shifted line by line, overlaps or has tiles of broken size differs from Figma at its edges";
    let expected = ("PaintApproximated".to_owned(), message.to_owned());
    assert_eq!(reported(row, &[]), [expected]);
    assert_eq!(reported(r#"fill pattern "tile" spacing=[4, 4]"#, &[]), []);
    let error = compile_fig(&document(r#"fill pattern "nowhere""#), &none, None).unwrap_err();
    assert!(
        error.to_string().contains("the source `nowhere`"),
        "{error}"
    );
}

/// The only effect of the shape, without what all effects have.
fn only_effect(wire: &Fields) -> Vec<(String, String)> {
    let [effect] = wire["effects"].as_array().unwrap() else {
        panic!("one effect");
    };
    let fields = effect.as_object().unwrap().iter();
    let own = fields.filter(|(name, _)| !["visible", "blendMode"].contains(&name.as_str()));
    let text = |value: &KiwiValue| match value {
        KiwiValue::Float(value) => value.to_string(),
        KiwiValue::Bool(value) => value.to_string(),
        KiwiValue::Enum(word, _) => word.clone(),
        KiwiValue::Object(parts) => {
            let parts = parts
                .values()
                .map(|part| part.as_f32().unwrap().to_string());
            parts.collect::<Vec<_>>().join(" ")
        }
        other => panic!("{other:?}"),
    };
    own.map(|(name, value)| (name.clone(), text(value)))
        .collect()
}

/// The values are those of a file that Figma opened and drew.
#[test]
fn newer_effects_have_words_and_the_fields_of_figma() {
    let progressive = [
        ("blurOpType", "PROGRESSIVE"),
        ("endOffset", "0.5 1"),
        ("radius", "16"),
        ("startOffset", "0.5 0"),
        ("startRadius", "0"),
    ];
    let noise = |kind, more: &[(&'static str, &'static str)]| {
        let mut fields = vec![
            ("color", "1 0 0 0"),
            ("density", "0.5"),
            ("noiseSize", "2 2"),
            ("noiseType", kind),
        ];
        fields.extend(more);
        fields.push(("type", "NOISE"));
        fields
    };
    let with_type = |kind| [&progressive[..], &[("type", kind)]].concat();
    let texture = vec![
        ("clipToShape", "true"),
        ("noiseSize", "4 4"),
        ("radius", "8"),
        ("type", "GRAIN"),
    ];
    let glass = vec![
        ("chromaticAberration", "0.5"),
        ("radius", "2"),
        ("refractionIntensity", "0.8"),
        ("refractionRadius", "20"),
        ("specularAngle", "45"),
        ("specularIntensity", "0.5"),
        ("type", "GLASS"),
    ];
    for (row, name, mut expected) in [
        (
            "blur 16 start-radius=0",
            "progressive layer blur",
            with_type("FOREGROUND_BLUR"),
        ),
        (
            "backdrop-blur 16 start-radius=0",
            "progressive background blur",
            with_type("BACKGROUND_BLUR"),
        ),
        ("noise mono size=2", "noise effect", noise("MONOTONE", &[])),
        (
            "noise duo size=2",
            "noise effect",
            noise("DUOTONE", &[("secondaryColor", "1 0 0 1")]),
        ),
        (
            "noise multi size=2 opacity=0.5",
            "noise effect",
            noise("MULTITONE", &[("opacity", "0.5")]),
        ),
        ("texture size=4 radius=8", "texture effect", texture),
        ("glass frost=2", "glass effect", glass),
    ] {
        let wire = round_trip(row, &AssetStore::new());
        expected.sort_unstable();
        let expected: Vec<_> = expected
            .into_iter()
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .collect();
        assert_eq!(only_effect(&wire), expected, "{row}");
        if !name.starts_with("progressive") {
            let message = format!("unsupported {name} skipped during rasterization");
            let expected = ("UnsupportedEffectDiagnostic".to_owned(), message);
            let is_drawn = matches!(name, "glass effect" | "noise effect" | "texture effect");
            assert_ne!(reported(row, &[]).contains(&expected), is_drawn, "{row}");
        }
    }
}

#[test]
fn newer_effects_keep_every_value() {
    let none = AssetStore::new();
    for row in [
        "blur 4 start-radius=2 start=[0, 0.25] end=1 blend=multiply",
        "noise duo size=[3, 2] density=0.25 color=#ffffff80 secondary-color=#00ff00 visible=false",
        "texture size=0.5 radius=12 clip=false",
        "glass depth=5 refraction=1 light=0.25 angle=-30 dispersion=0 frost=6 bevel=3 reflection=2",
        "blur 16",
        "backdrop-blur 8",
    ] {
        round_trip(row, &none);
    }
    for (row, expected) in [
        ("noise size=2", "needs its kind"),
        (
            "noise mono opacity=1",
            "unknown `noise` attribute `opacity`",
        ),
        ("glass radius=1", "unknown `glass` attribute `radius`"),
    ] {
        let source = format!(r#"design "D" version=1 {{ rect "R" id="r" {{ {row} }} }}"#);
        let error = parse_source(&source, None, ParseMode::Strict).unwrap_err();
        assert!(error.to_string().contains(expected), "{row}: {error}");
    }
}

/// The values are those of a file that Figma opened and drew.
#[test]
fn strokes_have_a_changing_width_or_waver() {
    let none = AssetStore::new();
    let stroke = "stroke #000000 weight=8 align=center";
    let row = format!(
        "{stroke}\nwidth-point 0 ascent=0 descent=0\nwidth-point 1 ascent=1 descent=1 segment=2"
    );
    let wire = round_trip(&row, &none);
    let points: Vec<_> = wire["variableWidthPoints"]
        .as_array()
        .unwrap()
        .iter()
        .collect();
    let parts = |point: &KiwiValue| {
        let segment = point.field("segmentId").and_then(KiwiValue::as_i32);
        (
            float(point, "position"),
            float(point, "ascent"),
            float(point, "descent"),
            segment,
        )
    };
    assert_eq!(parts(points[0]), (0.0, 0.0, 0.0, Some(0)));
    assert_eq!(parts(points[1]), (1.0, 1.0, 1.0, Some(2)));
    assert_eq!(reported(&row, &[]), []);
    let outside = "stroke #000000 weight=8 align=outside\nwidth-point 0 ascent=0 descent=0\nwidth-point 1 ascent=1 descent=1";
    let diags = reported(outside, &[]);
    assert!(
        diags
            .iter()
            .any(|(code, m)| code == "VariableStrokeWidthApproximated"
                && m.contains("outside-aligned")),
        "expected outside-aligned diagnostic, got {diags:?}"
    );

    let row = format!("{stroke}\ndynamic-stroke frequency=0.3 wiggle=0.8 smoothen=0.5");
    let wire = round_trip(&row, &none);
    let own = &wire["dynamicStrokeSettings"];
    let values = ["frequency", "wiggle", "smoothen"].map(|name| float(own, name));
    assert_eq!(values, [0.3, 0.8, 0.5]);
    assert_eq!(reported(&row, &[]), []);
    let still = format!("{stroke}\ndynamic-stroke frequency=1 wiggle=0 smoothen=0");
    round_trip(&still, &none);
    assert_eq!(reported(&still, &[]), []);
}

#[test]
fn editing_width_points_on_imported_vector_invalidates_stored_stroke_in_render_and_export() {
    use akort_design::ir::{ColorRgba, ResolvedView, StrokeLook, WidthPoint};
    use akort_design::raster::{RasterOptions, Rasterizer, RenderBackend};
    use akort_design::text_icons::{CosmicTextShaper, LucideIconResolver};

    let source = r#"design "VecEdit" version=1 {
  page "Page" id="page" {
    frame "Board" id="board" x=0 y=0 w=200 h=100 fill=#ffffff {
      vector "v" id="v" x=10 y=10 w=160 h=80 path="M 0 40 L 160 40" {
        stroke #000000 weight=10
      }
    }
  }
}
"#;
    let base_doc = parse_source(source, None, ParseMode::Strict)
        .unwrap()
        .document;
    let empty_assets = AssetStore::new();
    let orig_fig = compile_fig(&base_doc, &empty_assets, None).unwrap();

    // Extract raw strokeGeometry command blob bytes of vector "v" from a compiled .fig.
    let stroke_blob_bytes = |fig: &[u8]| -> Option<Vec<Vec<u8>>> {
        let container =
            decode_fig_container(&read_zip_archive(fig).unwrap()["canvas.fig"]).unwrap();
        let schema = decode_binary_schema(&container.schema_raw).unwrap();
        let msg = decode_message(&schema, "Message", &container.data_raw).unwrap();
        let blobs = msg.field("blobs").and_then(KiwiValue::as_array)?;
        let nc = msg
            .field("nodeChanges")?
            .as_array()?
            .iter()
            .find(|n| n.field("name").and_then(KiwiValue::as_str) == Some("v"))?;
        let sg = nc.field("strokeGeometry")?.as_array()?;
        let mut out = Vec::with_capacity(sg.len());
        for entry in sg {
            let idx = entry.field("commandsBlob")?.as_u32()? as usize;
            let bytes = blobs.get(idx)?.field("bytes")?.as_bytes()?.to_vec();
            out.push(bytes);
        }
        Some(out)
    };

    let orig_blobs = stroke_blob_bytes(&orig_fig).expect("original .fig has baked strokeGeometry");
    let (unedited_doc, assets) = import_fig(&orig_fig).unwrap();

    // 1. Unedited vector must preserve its stored strokeGeometry blob byte for byte.
    let roundtripped_fig = compile_fig(&unedited_doc, &assets, None).unwrap();
    assert_eq!(
        stroke_blob_bytes(&roundtripped_fig),
        Some(orig_blobs.clone()),
        "unedited vector lost its stored strokeGeometry bytes"
    );

    let render_board = |doc: &AkDesignDocument| -> Vec<u8> {
        let resolved = ResolvedView::default();
        let shaper = CosmicTextShaper::new();
        let icons = LucideIconResolver;
        let board_id = doc
            .nodes
            .values()
            .find(|n| n.name == "Board")
            .unwrap()
            .id
            .clone();
        let store = akort_design::assets::WorkspaceAssetStore::default();
        let rast = Rasterizer::new(doc, &resolved, &store, &shaper, &icons);
        let opts = RasterOptions {
            scale: 1.0,
            backend: RenderBackend::Cpu,
            background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            ..RasterOptions::default()
        };
        rast.render_node(&board_id, &opts).unwrap().image.pixels
    };

    let before_px = render_board(&unedited_doc);

    // 2. Edit ONLY width_points on the imported vector.
    let mut edited_doc = unedited_doc.clone();
    let v_node = edited_doc
        .nodes
        .values_mut()
        .find(|n| n.name == "v")
        .unwrap();
    v_node.stroke_look = Some(Box::new(StrokeLook {
        width_points: vec![
            WidthPoint {
                position: 0.0,
                ascent: 0.0,
                descent: 0.0,
                segment: 0,
            },
            WidthPoint {
                position: 1.0,
                ascent: 2.0,
                descent: 2.0,
                segment: 0,
            },
        ],
        dynamic: None,
        stroke_seed: None,
    }));

    // 3. Direct render of the edited doc must reflect the new width_points (not stale strokeGeometry).
    let edited_px = render_board(&edited_doc);
    assert!(
        edited_px != before_px,
        "editing width_points on imported vector did not change rendered pixels"
    );

    // 4. Rebuild .fig and re-import: exported strokeGeometry must update and re-imported render must match edited_px.
    let rebuilt_fig = compile_fig(&edited_doc, &assets, None).unwrap();
    assert_ne!(
        stroke_blob_bytes(&rebuilt_fig),
        Some(orig_blobs),
        "exported .fig kept stale strokeGeometry after width_points edit"
    );
    let (reimported_doc, _) = import_fig(&rebuilt_fig).unwrap();
    let reimported_px = render_board(&reimported_doc);
    assert!(
        reimported_px != before_px,
        "re-imported .fig still rendered stale even stroke"
    );
    assert!(
        reimported_px == edited_px,
        "re-imported .fig render must match edited render"
    );
}

#[test]
fn small_width_point_edit_invalidates_and_unrelated_edit_preserves_stroke_bytes() {
    use akort_design::ir::{ColorRgba, ResolvedView, StrokeLook, WidthPoint};
    use akort_design::raster::{RasterOptions, Rasterizer, RenderBackend};
    use akort_design::text_icons::{CosmicTextShaper, LucideIconResolver};

    let source = r#"design "TinyEdit" version=1 {
  page "Page" id="page" {
    frame "Board" id="board" x=0 y=0 w=200 h=2100 clip=true fill=#ffffff {
      vector "v" id="v" x=20 y=1050 w=160 h=1 path="M 0 0 L 160 0" {
        stroke #000000 weight=2048 align=center
        width-point 0 ascent=0.5 descent=0.5
        width-point 1 ascent=0.5 descent=0.5
      }
    }
  }
}
"#;
    let base_doc = parse_source(source, None, ParseMode::Strict)
        .unwrap()
        .document;
    let orig_fig = compile_fig(&base_doc, &AssetStore::new(), None).unwrap();

    let stroke_blob_bytes = |fig: &[u8], node_name: &str| -> Option<Vec<Vec<u8>>> {
        let container =
            decode_fig_container(&read_zip_archive(fig).unwrap()["canvas.fig"]).unwrap();
        let schema = decode_binary_schema(&container.schema_raw).unwrap();
        let msg = decode_message(&schema, "Message", &container.data_raw).unwrap();
        let blobs = msg.field("blobs").and_then(KiwiValue::as_array)?;
        let nc = msg
            .field("nodeChanges")?
            .as_array()?
            .iter()
            .find(|n| n.field("name").and_then(KiwiValue::as_str) == Some(node_name))?;
        let sg = nc.field("strokeGeometry")?.as_array()?;
        let mut out = Vec::with_capacity(sg.len());
        for entry in sg {
            let idx = entry.field("commandsBlob")?.as_u32()? as usize;
            out.push(blobs.get(idx)?.field("bytes")?.as_bytes()?.to_vec());
        }
        Some(out)
    };

    let orig_blobs = stroke_blob_bytes(&orig_fig, "v").expect("original strokeGeometry");
    let (imported, assets) = import_fig(&orig_fig).unwrap();

    // Editing something unrelated on the node must keep the stored stroke bytes identical.
    let mut unrelated = imported.clone();
    let v_unrel = unrelated
        .nodes
        .values_mut()
        .find(|n| n.name == "v")
        .unwrap();
    v_unrel.name = "v-renamed".to_owned();
    v_unrel.opacity = 0.75;
    v_unrel.transform.m02 += 5.0;
    let unrel_fig = compile_fig(&unrelated, &assets, None).unwrap();
    assert_eq!(
        stroke_blob_bytes(&unrel_fig, "v-renamed"),
        Some(orig_blobs.clone()),
        "unrelated node edit altered untouched strokeGeometry bytes"
    );

    // Editing ascent/descent by 0.0005 (0.5 -> 0.5005) at weight 2048 moves edges by ~1 px.
    let mut tiny = imported.clone();
    let v_tiny = tiny.nodes.values_mut().find(|n| n.name == "v").unwrap();
    v_tiny.stroke_look = Some(Box::new(StrokeLook {
        width_points: vec![
            WidthPoint {
                position: 0.0,
                ascent: 0.5005,
                descent: 0.5005,
                segment: 0,
            },
            WidthPoint {
                position: 1.0,
                ascent: 0.5005,
                descent: 0.5005,
                segment: 0,
            },
        ],
        dynamic: None,
        stroke_seed: None,
    }));

    let render = |doc: &AkDesignDocument| -> Vec<u8> {
        let resolved = ResolvedView::default();
        let shaper = CosmicTextShaper::new();
        let icons = LucideIconResolver;
        let board_id = doc
            .nodes
            .values()
            .find(|n| n.name == "Board")
            .unwrap()
            .id
            .clone();
        let store = akort_design::assets::WorkspaceAssetStore::default();
        let rast = Rasterizer::new(doc, &resolved, &store, &shaper, &icons);
        let opts = RasterOptions {
            scale: 1.0,
            backend: RenderBackend::Cpu,
            background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            ..RasterOptions::default()
        };
        rast.render_node(&board_id, &opts).unwrap().image.pixels
    };

    let before_px = render(&imported);
    let edited_px = render(&tiny);
    assert!(
        edited_px != before_px,
        "0.5 -> 0.5005 width edit at weight 2048 was swallowed in render"
    );

    let tiny_fig = compile_fig(&tiny, &assets, None).unwrap();
    assert_ne!(
        stroke_blob_bytes(&tiny_fig, "v"),
        Some(orig_blobs),
        "0.5 -> 0.5005 width edit was swallowed in .fig export"
    );
    let (reimported, _) = import_fig(&tiny_fig).unwrap();
    assert_eq!(render(&reimported), edited_px);
}

#[test]
fn filled_vector_with_open_branch_keeps_branch_stroke_after_width_edit() {
    use akort_design::ir::{ColorRgba, ResolvedView, StrokeLook, WidthPoint};
    use akort_design::kiwi::{encode_fig_container, encode_message};
    use akort_design::raster::{RasterOptions, Rasterizer, RenderBackend};
    use akort_design::text_icons::{CosmicTextShaper, LucideIconResolver};

    // Closed square [0..40, 0..40] + open branch (40, 20) -> (120, 20).
    let source = r#"design "BranchVec" version=1 {
  page "Page" id="page" {
    frame "Board" id="board" x=0 y=0 w=160 h=80 clip=true fill=#ffffff {
      vector "v" id="v" x=10 y=20 w=120 h=40 path="M 0 0 L 40 0 L 40 40 L 0 40 Z M 40 20 L 120 20" fill=#00ff00 {
        stroke #000000 weight=8 align=center
      }
    }
  }
}
"#;
    let square_src = r#"design "Sq" version=1 {
  page "Page" id="page" {
    frame "Board" id="board" x=0 y=0 w=160 h=80 {
      vector "v" id="v" x=10 y=20 w=40 h=40 path="M 0 0 L 40 0 L 40 40 L 0 40 Z" fill=#00ff00
    }
  }
}
"#;
    let base_doc = parse_source(source, None, ParseMode::Strict)
        .unwrap()
        .document;
    let compiled = compile_fig(&base_doc, &AssetStore::new(), None).unwrap();
    let sq_fig = compile_fig(
        &parse_source(square_src, None, ParseMode::Strict)
            .unwrap()
            .document,
        &AssetStore::new(),
        None,
    )
    .unwrap();
    let sq_container =
        decode_fig_container(&read_zip_archive(&sq_fig).unwrap()["canvas.fig"]).unwrap();
    let sq_schema = decode_binary_schema(&sq_container.schema_raw).unwrap();
    let sq_msg = decode_message(&sq_schema, "Message", &sq_container.data_raw).unwrap();
    let sq_blob_idx = sq_msg
        .field("nodeChanges")
        .and_then(KiwiValue::as_array)
        .unwrap()
        .iter()
        .find(|n| n.field("name").and_then(KiwiValue::as_str) == Some("v"))
        .unwrap()
        .field("fillGeometry")
        .and_then(KiwiValue::as_array)
        .unwrap()[0]
        .field("commandsBlob")
        .and_then(KiwiValue::as_u32)
        .unwrap() as usize;
    let fill_only_bytes = sq_msg.field("blobs").and_then(KiwiValue::as_array).unwrap()[sq_blob_idx]
        .field("bytes")
        .and_then(KiwiValue::as_bytes)
        .unwrap()
        .to_vec();

    // Rewrite fillGeometry to hold only the closed square (as Figma writes a filled vector with an open branch),
    // while vectorNetworkBlob keeps both the closed square and the open branch.
    let zip = read_zip_archive(&compiled).unwrap();
    let container = decode_fig_container(&zip["canvas.fig"]).unwrap();
    let schema = decode_binary_schema(&container.schema_raw).unwrap();
    let mut msg = decode_message(&schema, "Message", &container.data_raw).unwrap();
    let KiwiValue::Object(root) = &mut msg else {
        panic!("msg object");
    };
    let fill_blob_idx = {
        let Some(KiwiValue::Array(blobs)) = root.get_mut("blobs") else {
            panic!("blobs");
        };
        let idx = blobs.len() as u32;
        blobs.push(KiwiValue::Object(std::collections::BTreeMap::from([(
            "bytes".to_owned(),
            KiwiValue::Bytes(fill_only_bytes),
        )])));
        idx
    };
    if let Some(KiwiValue::Array(ncs)) = root.get_mut("nodeChanges") {
        for nc in ncs {
            if nc.field("name").and_then(KiwiValue::as_str) == Some("v")
                && let KiwiValue::Object(fields) = nc
                && let Some(KiwiValue::Array(fg)) = fields.get_mut("fillGeometry")
                && let Some(KiwiValue::Object(entry)) = fg.first_mut()
            {
                entry.insert("commandsBlob".to_owned(), KiwiValue::Uint(fill_blob_idx));
            }
        }
    }
    let data = encode_message(&schema, "Message", &msg).unwrap();
    let fig = encode_fig_container(
        container.kind,
        container.version,
        &container.schema_raw,
        &data,
    )
    .unwrap();

    let (mut doc, assets) = import_fig(&fig).unwrap();
    let v_node = doc.nodes.values_mut().find(|n| n.name == "v").unwrap();
    v_node.stroke_look = Some(Box::new(StrokeLook {
        width_points: vec![
            WidthPoint {
                position: 0.0,
                ascent: 1.0,
                descent: 1.0,
                segment: 0,
            },
            WidthPoint {
                position: 1.0,
                ascent: 1.5,
                descent: 1.5,
                segment: 0,
            },
        ],
        dynamic: None,
        stroke_seed: None,
    }));

    let render = |doc: &AkDesignDocument| -> Vec<u8> {
        let resolved = ResolvedView::default();
        let shaper = CosmicTextShaper::new();
        let icons = LucideIconResolver;
        let board_id = doc
            .nodes
            .values()
            .find(|n| n.name == "Board")
            .unwrap()
            .id
            .clone();
        let store = akort_design::assets::WorkspaceAssetStore::default();
        let rast = Rasterizer::new(doc, &resolved, &store, &shaper, &icons);
        let opts = RasterOptions {
            scale: 1.0,
            backend: RenderBackend::Cpu,
            background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            ..RasterOptions::default()
        };
        rast.render_node(&board_id, &opts).unwrap().image.pixels
    };

    let edited_px = render(&doc);
    // Open branch passes through (x=10+80=90, y=20+20=40) on the 160x80 board.
    let branch_idx = (40 * 160 + 90) * 4;
    assert!(
        edited_px[branch_idx] < 50 && edited_px[branch_idx + 1] < 50,
        "direct render lost the open branch stroke: rgba={:?}",
        &edited_px[branch_idx..branch_idx + 4]
    );

    let rebuilt = compile_fig(&doc, &assets, None).unwrap();
    let (reimported, _) = import_fig(&rebuilt).unwrap();
    let reimported_px = render(&reimported);
    assert!(
        reimported_px[branch_idx] < 50 && reimported_px[branch_idx + 1] < 50,
        "exported .fig lost the open branch stroke: rgba={:?}",
        &reimported_px[branch_idx..branch_idx + 4]
    );
    assert_eq!(
        reimported_px, edited_px,
        "re-imported filled+branch vector render diverged from direct render"
    );
}

/// Upright progressive blurs within 64 px @ 1x render distinctly from even blurs with no approximation diagnostic, both from text and from .fig.
#[test]
fn a_progressive_blur_is_drawn_as_progressive_without_spurious_diagnostic() {
    let dir = TempDir::new().unwrap();
    let engine = DesignEngine::new(dir.path()).unwrap();
    let drawn = |row: &str| {
        let doc = document(&format!("fill #ff000080\n{row}"));
        let text = AkDesignFormatter::new().format(&doc);
        std::fs::write(dir.path().join("doc.akdesign"), text).unwrap();
        let fig = compile_fig(&doc, &AssetStore::new(), None).unwrap();
        std::fs::write(dir.path().join("doc.fig"), fig).unwrap();
        // `doc.akdesign` changes between the calls, which the display-list cache would note.
        let request = RenderRequest {
            list_cache: ListCacheMode::Off,
            ..RenderRequest::default()
        };
        let board = Some("board");
        [
            engine.render("doc.akdesign", board, &request),
            engine.render_direct("doc.akdesign", board, &request),
            engine.render_direct("doc.fig", board, &request),
        ]
        .map(|result| result.unwrap().output)
    };
    for word in ["blur", "backdrop-blur"] {
        let even = drawn(&format!("{word} 8"));
        let progressive = drawn(&format!(
            "{word} 8 start-radius=2 start=[0, 0.5] end=[1, 0.5]"
        ));
        let none = drawn(&format!("{word} 0"));
        // All three paths (render, render_direct .akdesign, render_direct .fig) must produce equal bytes.
        assert!(
            progressive[0].image == progressive[1].image,
            "{word} text vs direct"
        );
        assert!(
            progressive[0].image == progressive[2].image,
            "{word} text vs fig"
        );
        let codes = |output: &akort_design::raster::RasterOutput| {
            let codes = output.diagnostics.iter().map(|found| found.code.clone());
            codes
                .filter(|code| code != "BlurKernelApproximation")
                .collect::<Vec<_>>()
        };
        for ((even, progressive), none) in even.iter().zip(&progressive).zip(&none) {
            if word == "blur" {
                assert!(
                    progressive.image != even.image,
                    "{word} should differ from even blur"
                );
                assert!(progressive.image != none.image, "no blur at all");
            }
            assert_eq!(codes(progressive), [""; 0], "{word}");
            assert_eq!(codes(even), [""; 0], "{word}");
        }
        // Radius > 256 px @ 1x (R > 512 canvas texels) emits the narrowed ProgressiveBlurApproximated diagnostic.
        let huge_doc = document(&format!(
            "fill #ff000080\n{word} 257 start-radius=0 start=[0, 0.5] end=[1, 0.5]"
        ));
        let huge_fig = compile_fig(&huge_doc, &AssetStore::new(), None).unwrap();
        std::fs::write(dir.path().join("huge.fig"), huge_fig).unwrap();
        let huge = engine
            .render_direct("huge.fig", Some("board"), &RenderRequest::default())
            .unwrap()
            .output;
        assert_eq!(
            codes(&huge),
            ["ProgressiveBlurApproximated"],
            "{word} >256px"
        );
    }
}
