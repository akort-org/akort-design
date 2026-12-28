use std::collections::BTreeMap;

use akort_design::ir::{AssetStore, ColorRgba, LayoutBox, OccurrenceId, ParseMode, ResolvedView};
use akort_design::kiwi::{
    KiwiValue, compile_fig, decode_binary_schema, decode_fig_container, decode_message,
    encode_fig_container, encode_message, import_fig, read_zip_archive,
};
use akort_design::lang::parse_source;
use akort_design::raster::{RasterOptions, Rasterizer, RenderBackend};
use akort_design::text_icons::{CosmicTextShaper, LucideIconResolver};

fn stroke_blob_bytes(fig: &[u8], node_name: &str) -> Option<Vec<Vec<u8>>> {
    let raw = match read_zip_archive(fig) {
        Ok(zip) => zip["canvas.fig"].clone(),
        Err(_) => fig.to_vec(),
    };
    let container = decode_fig_container(&raw).unwrap();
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
}

#[test]
fn untouched_vector_with_one_ulp_layout_width_keeps_stored_stroke() {
    let base_src = r#"design "UlpSize" version=1 {
  page "Page" id="page" {
    frame "Board" id="board" x=0 y=0 w=160 h=80 clip=true fill=#ffffff {
      vector "v" id="v" x=10 y=10 w=96 h=40 path="M 0 20 L 96 20" {
        stroke #000000 weight=4 align=center
      }
    }
  }
}
"#;
    let bar_src = r#"design "Bar" version=1 {
  page "Page" id="page" {
    frame "Board" id="board" x=0 y=0 w=160 h=80 {
      vector "v" id="v" x=10 y=10 w=96 h=40 path="M 10 0 L 30 0 L 30 40 L 10 40 Z" fill=#000000
    }
  }
}
"#;
    let compiled = compile_fig(
        &parse_source(base_src, None, ParseMode::Strict)
            .unwrap()
            .document,
        &AssetStore::new(),
        None,
    )
    .unwrap();
    let bar_fig = compile_fig(
        &parse_source(bar_src, None, ParseMode::Strict)
            .unwrap()
            .document,
        &AssetStore::new(),
        None,
    )
    .unwrap();
    let bar_container =
        decode_fig_container(&read_zip_archive(&bar_fig).unwrap()["canvas.fig"]).unwrap();
    let bar_schema = decode_binary_schema(&bar_container.schema_raw).unwrap();
    let bar_msg = decode_message(&bar_schema, "Message", &bar_container.data_raw).unwrap();
    let bar_idx = bar_msg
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
    let distinct_blob = bar_msg
        .field("blobs")
        .and_then(KiwiValue::as_array)
        .unwrap()[bar_idx]
        .field("bytes")
        .and_then(KiwiValue::as_bytes)
        .unwrap()
        .to_vec();

    // Replace v's stored strokeGeometry with a distinct vertical bar outline [10..30, 0..40].
    let container =
        decode_fig_container(&read_zip_archive(&compiled).unwrap()["canvas.fig"]).unwrap();
    let schema = decode_binary_schema(&container.schema_raw).unwrap();
    let mut msg = decode_message(&schema, "Message", &container.data_raw).unwrap();
    let KiwiValue::Object(root) = &mut msg else {
        panic!("msg object");
    };
    let custom_idx = {
        let Some(KiwiValue::Array(blobs)) = root.get_mut("blobs") else {
            panic!("blobs");
        };
        let idx = blobs.len() as u32;
        blobs.push(KiwiValue::Object(BTreeMap::from([(
            "bytes".to_owned(),
            KiwiValue::Bytes(distinct_blob.clone()),
        )])));
        idx
    };
    if let Some(KiwiValue::Array(ncs)) = root.get_mut("nodeChanges") {
        for nc in ncs {
            if nc.field("name").and_then(KiwiValue::as_str) == Some("v")
                && let KiwiValue::Object(fields) = nc
                && let Some(KiwiValue::Array(sg)) = fields.get_mut("strokeGeometry")
                && let Some(KiwiValue::Object(entry)) = sg.first_mut()
            {
                entry.insert("commandsBlob".to_owned(), KiwiValue::Uint(custom_idx));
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

    let (doc, assets) = import_fig(&fig).unwrap();
    let board_id = doc
        .nodes
        .values()
        .find(|n| n.name == "Board")
        .unwrap()
        .id
        .clone();
    let v_id = doc
        .nodes
        .values()
        .find(|n| n.name == "v")
        .unwrap()
        .id
        .clone();

    let render_with_width = |w: f32| -> Vec<u8> {
        let mut resolved = ResolvedView::default();
        resolved.layout.insert(
            OccurrenceId::new(v_id.as_str()),
            LayoutBox {
                x: 10.0,
                y: 10.0,
                width: w,
                height: 40.0,
                render_x: 10.0,
                render_y: 10.0,
                render_width: w,
                render_height: 40.0,
            },
        );
        let shaper = CosmicTextShaper::new();
        let icons = LucideIconResolver;
        let store = akort_design::assets::WorkspaceAssetStore::default();
        let rast = Rasterizer::new(&doc, &resolved, &store, &shaper, &icons);
        let opts = RasterOptions {
            scale: 1.0,
            backend: RenderBackend::Cpu,
            background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            ..RasterOptions::default()
        };
        rast.render_node(&board_id, &opts).unwrap().image.pixels
    };

    let exact_px = render_with_width(96.0);
    // Inside the distinct baked vertical bar at (x=10+20=30, y=10+5=15), outside the horizontal line at y=30.
    let bar_px = (15 * 160 + 30) * 4;
    assert!(
        exact_px[bar_px] < 50,
        "exact render should draw baked bar outline"
    );

    // 1. One f32 step larger layout width must keep the stored baked outline in render and export.
    let one_ulp = 96.0_f32.next_up();
    let ulp_px = render_with_width(one_ulp);
    assert_eq!(
        ulp_px, exact_px,
        "one-ULP layout width lost stored baked stroke outline in render"
    );

    let mut ulp_doc = doc.clone();
    ulp_doc.nodes.get_mut(&v_id).unwrap().width = one_ulp;
    let ulp_fig = compile_fig(&ulp_doc, &assets, None).unwrap();
    assert_eq!(
        stroke_blob_bytes(&ulp_fig, "v"),
        Some(vec![distinct_blob.clone()]),
        "one-ULP width changed untouched strokeGeometry bytes on rebuild"
    );

    // 2. A real resize (96 -> 120) must regenerate in both render and .fig export.
    let resized_px = render_with_width(120.0);
    assert!(
        resized_px[bar_px] > 200,
        "real resize should regenerate from centerline, not keep stale bar"
    );
    let line_px = (30 * 160 + 115) * 4;
    assert!(
        resized_px[line_px] < 50,
        "real resize should draw regenerated horizontal stroke at x=115"
    );

    let mut resized_doc = doc.clone();
    resized_doc.nodes.get_mut(&v_id).unwrap().width = 120.0;
    let resized_fig = compile_fig(&resized_doc, &assets, None).unwrap();
    assert_ne!(
        stroke_blob_bytes(&resized_fig, "v"),
        Some(vec![distinct_blob]),
        "real resize failed to regenerate strokeGeometry on rebuild"
    );
}

#[test]
fn stroke_seed_roundtrips_distinguishing_absent_zero_and_nonzero() {
    use akort_design::lang::AkDesignFormatter;
    use akort_design::traits::DesignFormatter;

    let src = r#"design "StrokeSeeds" version=1 {
  page "Page" id="page" {
    frame "Board" id="board" x=0 y=0 w=200 h=100 {
      vector "absent" id="absent" x=0 y=0 w=96 h=20 path="M 0 10 L 96 10" {
        stroke #000000 weight=2 align=center
        dynamic-stroke frequency=1 wiggle=1 smoothen=0
      }
      vector "zero" id="zero" x=0 y=20 w=96 h=20 path="M 0 10 L 96 10" {
        stroke #000000 weight=2 align=center
        dynamic-stroke frequency=1 wiggle=1 smoothen=0 seed=0
      }
      vector "one" id="one" x=0 y=40 w=96 h=20 path="M 0 10 L 96 10" {
        stroke #000000 weight=2 align=center
        dynamic-stroke frequency=1 wiggle=1 smoothen=0 seed=1
      }
      vector "wide" id="wide" x=0 y=60 w=96 h=20 path="M 0 10 L 96 10" {
        stroke #000000 weight=2 align=center
        stroke-seed 4294967297
      }
    }
  }
}
"#;
    let doc = parse_source(src, None, ParseMode::Strict).unwrap().document;
    let seed_of = |d: &akort_design::ir::AkDesignDocument, name: &str| {
        d.nodes
            .values()
            .find(|n| n.name == name)
            .and_then(|n| n.stroke_look.as_deref())
            .and_then(|l| l.stroke_seed)
    };
    assert_eq!(seed_of(&doc, "absent"), None);
    assert_eq!(seed_of(&doc, "zero"), Some(0));
    assert_eq!(seed_of(&doc, "one"), Some(1));
    assert_eq!(seed_of(&doc, "wide"), Some(4_294_967_297));

    // Format -> re-parse preserves absent vs 0 vs 1 vs 64-bit seed.
    let formatted = AkDesignFormatter::new().format(&doc);
    assert!(formatted.contains("dynamic-stroke frequency=1 wiggle=1 smoothen=0\n"));
    assert!(formatted.contains("dynamic-stroke frequency=1 wiggle=1 smoothen=0 seed=0\n"));
    assert!(formatted.contains("dynamic-stroke frequency=1 wiggle=1 smoothen=0 seed=1\n"));
    assert!(formatted.contains("stroke-seed 4294967297\n"));
    let reparsed = parse_source(&formatted, None, ParseMode::Strict)
        .unwrap()
        .document;
    for (name, want) in [
        ("absent", None),
        ("zero", Some(0)),
        ("one", Some(1)),
        ("wide", Some(4_294_967_297)),
    ] {
        assert_eq!(seed_of(&reparsed, name), want, "format roundtrip {name}");
    }

    // Compile .fig -> check raw wire field presence/value -> re-import -> rebuild.
    let fig = compile_fig(&reparsed, &AssetStore::new(), None).unwrap();
    let container = decode_fig_container(&read_zip_archive(&fig).unwrap()["canvas.fig"]).unwrap();
    let schema = decode_binary_schema(&container.schema_raw).unwrap();
    let msg = decode_message(&schema, "Message", &container.data_raw).unwrap();
    let wire_seed = |name: &str| {
        msg.field("nodeChanges")
            .and_then(KiwiValue::as_array)
            .unwrap()
            .iter()
            .find(|n| n.field("name").and_then(KiwiValue::as_str) == Some(name))
            .unwrap()
            .field("strokeSeed")
            .cloned()
    };
    assert_eq!(
        wire_seed("absent"),
        None,
        "absent strokeSeed must stay absent on wire"
    );
    assert_eq!(
        wire_seed("zero"),
        Some(KiwiValue::Uint64(0)),
        "explicit 0 strokeSeed must stay 0 on wire"
    );
    assert_eq!(wire_seed("one"), Some(KiwiValue::Uint64(1)));
    assert_eq!(wire_seed("wide"), Some(KiwiValue::Uint64(4_294_967_297)));

    let (imported, _assets) = import_fig(&fig).unwrap();
    for (name, want) in [
        ("absent", None),
        ("zero", Some(0)),
        ("one", Some(1)),
        ("wide", Some(4_294_967_297)),
    ] {
        assert_eq!(seed_of(&imported, name), want, "fig import {name}");
    }
}

#[test]
fn fig_build_and_render_carry_stroke_look_outline_diagnostics() {
    use akort_design::engine::{DesignEngine, RenderRequest};

    let src = r##"design "WaveDiag" version=1 {
  page "Page" id="page" {
    frame "Board" id="board" x=0 y=0 w=120 h=60 fill=#ffffff {
      vector "curve" id="curve" x=10 y=10 w=40 h=40 stroke-path="M 0 40 C 0 18 18 0 40 0" {
        stroke #000000 weight=2 align=center
        dynamic-stroke frequency=1 wiggle=1 smoothen=0
      }
    }
  }
}
"##;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("design.akdesign"), src).unwrap();
    let engine = DesignEngine::new(dir.path()).unwrap();

    let (_, build_diags) = engine
        .compile_to_fig_reported("design.akdesign", None, None)
        .unwrap();
    assert!(
        build_diags
            .iter()
            .any(|d| d.code == "WaveringStrokeApproximated" && d.message.contains("start stub")),
        "expected WaveringStrokeApproximated in .fig build result, got {:?}",
        build_diags
    );

    let req = RenderRequest {
        scale: 1.0,
        ..RenderRequest::default()
    };
    let rendered = engine
        .render("design.akdesign", Some("board"), &req)
        .unwrap();
    assert!(
        rendered
            .output
            .diagnostics
            .iter()
            .any(|d| d.code == "WaveringStrokeApproximated" && d.message.contains("start stub")),
        "expected WaveringStrokeApproximated in PNG render through built .fig, got {:?}",
        rendered.output.diagnostics
    );
}
