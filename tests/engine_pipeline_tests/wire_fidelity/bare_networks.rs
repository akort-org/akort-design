//! Vectors without a stored stroke outline, as Figma writes those of others: the network alone must give the picture.

use super::*;
use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::RenderBackend;
use akort_design::kiwi::{encode_fig_container, encode_message};

/// `fig` without the outlines that a stroke or a fill was given.
fn without_outlines(fig: &[u8]) -> Vec<u8> {
    let zip = read_zip_archive(fig).expect("fig zip");
    let container = decode_fig_container(&zip["canvas.fig"]).expect("container");
    let schema = decode_binary_schema(&container.schema_raw).expect("schema");
    let mut message = decode_message(&schema, "Message", &container.data_raw).expect("message");
    let KiwiValue::Object(fields) = &mut message else {
        panic!("no message");
    };
    let Some(KiwiValue::Array(nodes)) = fields.get_mut("nodeChanges") else {
        panic!("no nodes");
    };
    for node in nodes {
        if let KiwiValue::Object(fields) = node {
            fields.remove("strokeGeometry");
            fields.remove("fillGeometry");
        }
    }
    let data = encode_message(&schema, "Message", &message).expect("encode");
    encode_fig_container(
        container.kind,
        container.version,
        &container.schema_raw,
        &data,
    )
    .expect("container")
}

fn picture(fig: &[u8]) -> Vec<u8> {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "in.fig", fig);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let request = RenderRequest {
        backend: RenderBackend::Cpu,
        ..RenderRequest::default()
    };
    let result = engine.render_direct("in.fig", Some("board"), &request);
    result.expect("render").output.image.pixels
}

#[test]
fn a_network_alone_draws_the_same_stroke() {
    let zigzag = r#"path="M 10 10 L 90 30 L 20 60 L 90 90" winding="NONE""#;
    for (what, attributes, vertices) in [
        ("cap", "cap=triangle-arrow", ""),
        ("radius", "", ""),
        ("one end", "", "vertex last cap=line-arrow"),
        ("one join", "", "vertex 1 join=round"),
        ("one radius", "", "vertex 2 radius=12"),
    ] {
        let radius = if what == "radius" { "radius=14" } else { "" };
        let fig = compile(&format!(
            r##"design "D" version=1 {{
  artboard "Board" id="board" x=0 y=0 w=120 h=120 clip=true {{
    vector "v" id="v" x=5 y=5 w=100 h=100 {zigzag} {radius} {{
      stroke #000000 weight=5 align=center {attributes}
      {vertices}
    }}
  }}
}}
"##
        ));
        let (stored, bare) = (picture(&fig), picture(&without_outlines(&fig)));
        let is_drawn = |pixels: &[u8]| {
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[3] > 200 && p[0] < 50)
        };
        assert!(is_drawn(&stored), "{what}");
        let far = stored.iter().zip(&bare).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(far <= Some(40), "{what}: {far:?}");
    }
}

#[test]
fn a_stretched_vector_keeps_its_weight_caps_and_radii() {
    let small = "M 5 5 L 45 15 L 10 30 L 45 45";
    let large = "M 10 10 L 90 30 L 20 60 L 90 90";
    for (what, radius, vertices) in [
        ("plain", "", ""),
        ("radius", "radius=8", ""),
        ("one end", "", "vertex last cap=triangle-arrow"),
        (
            "all",
            "radius=6",
            "vertex last cap=line-arrow\n vertex 1 join=round",
        ),
    ] {
        let vector = |path: &str, side: u32| {
            format!(
                r##"vector "v" id="v" x=0 y=0 w={side} h={side} constraints-h=scale constraints-v=scale path="{path}" winding="NONE" {radius} {{
      stroke #000000 weight=4 align=center
      {vertices}
    }}"##
            )
        };
        let design = |nodes: String| format!("design \"D\" version=1 {{\n{nodes}\n}}\n");
        let board = |child: String| {
            format!(
                "  artboard \"Board\" id=\"board\" x=300 y=0 w=120 h=120 clip=true {{\n    {child}\n  }}"
            )
        };
        let stretched = design(format!(
            "  component \"C\" id=\"c\" w=50 h=50 {{\n    {}\n  }}\n{}",
            vector(small, 50),
            board("instance \"I\" id=\"i\" component=\"c\" x=0 y=0 w=100 h=100".to_owned()),
        ));
        let drawn = design(board(vector(large, 100)));
        let (stretched, drawn) = (picture(&compile(&stretched)), picture(&compile(&drawn)));
        let wrong = stretched
            .as_chunks::<4>()
            .0
            .iter()
            .zip(drawn.as_chunks::<4>().0);
        let wrong = wrong.filter(|(a, b)| a[3].abs_diff(b[3]) > 40).count();
        assert_eq!(wrong, 0, "{what}");
    }
}
