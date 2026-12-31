//! A boolean in a resized instance has the pixels of the same boolean authored at that size.

use std::fs;

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::kiwi::{KiwiValue, decode_fig_container};
use akort_design::raster::RenderBackend::Cpu;
use tempfile::TempDir;

use crate::boolean_cases::{FILE, cases, shoot, workspace};

#[test]
fn a_scaled_boolean_has_the_pixels_of_one_authored_at_that_size() {
    for case in cases() {
        let (_authored, authored) = workspace(&case.authored);
        let (_scaled, scaled) = workspace(&case.scaled);
        let want = shoot(&authored, Cpu, false).output;
        for direct in [false, true] {
            let got = shoot(&scaled, Cpu, direct).output;
            let label = format!("{} direct={direct}", case.name);
            assert!(got.image.pixels == want.image.pixels, "{label}");
            assert!(got.diagnostics.is_empty(), "{label}: {:?}", got.diagnostics);
        }
    }
}

#[test]
fn a_scaled_boolean_has_the_svg_path_of_one_authored_at_that_size() {
    let paths = |source: &str| {
        let (_dir, engine) = workspace(source);
        let out = engine.export_svg(FILE, Some("a"), None, None);
        let svg = out.expect("svg").svg;
        let paths = svg.split(" d=\"").skip(1);
        let paths: Vec<_> = paths
            .filter_map(|rest| rest.split('"').next().map(str::to_owned))
            .collect();
        assert!(!paths.is_empty(), "{svg}");
        paths
    };
    let cases = cases();
    let case = cases.iter().find(|case| case.scaled.contains("vector"));
    let case = case.expect("a case with a vector");
    assert_eq!(paths(&case.scaled), paths(&case.authored));
}

#[test]
fn a_pinned_boolean_keeps_its_pixels_in_a_resized_instance() {
    let case = &cases()[0];
    let pinned = case.scaled.replace(" constraints=[scale, scale]", "");
    assert_ne!(pinned, case.scaled);
    let unresized = pinned.replace("w=160 h=160", "w=40 h=40");
    let [pinned, unresized] = [pinned, unresized].map(|source| {
        let (_dir, engine) = workspace(&source);
        shoot(&engine, Cpu, false).output.image
    });
    assert!(pinned.pixels == unresized.pixels);
}

fn preserved_workspace(source: &str) -> (TempDir, DesignEngine, Vec<u8>) {
    let dir = TempDir::new().expect("tempdir");
    fs::write(dir.path().join("seed.akd"), source).expect("write seed");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let compiled = engine
        .compile_to_fig("seed.akd", None, None)
        .expect("compile seed");
    let seed_bytes = fs::read(dir.path().join(&compiled.path)).expect("read seed fig");
    fs::write(dir.path().join("seed.fig"), &seed_bytes).expect("write seed fig");
    engine
        .import("seed.fig", "imported.akd")
        .expect("import preserved");
    (dir, engine, seed_bytes)
}

fn render_imported(engine: &DesignEngine, direct: bool) -> Vec<u8> {
    let req = RenderRequest {
        backend: Cpu,
        ..RenderRequest::default()
    };
    let out = if direct {
        engine.render_direct("imported.akd", Some("a"), &req)
    } else {
        engine.render("imported.akd", Some("a"), &req)
    };
    out.expect("render imported").output.image.pixels
}

fn node_changes_by_name(fig_bytes: &[u8]) -> std::collections::BTreeMap<String, KiwiValue> {
    let zip = akort_design::kiwi::read_zip_archive(fig_bytes).expect("read fig zip");
    let container = decode_fig_container(&zip["canvas.fig"]).expect("decode canvas.fig");
    let schema = akort_design::kiwi::decode_binary_schema(&container.schema_raw).expect("schema");
    let msg =
        akort_design::kiwi::decode_message(&schema, "Message", &container.data_raw).expect("msg");
    let mut by_name = std::collections::BTreeMap::new();
    for nc in msg
        .field("nodeChanges")
        .and_then(KiwiValue::as_array)
        .expect("nodeChanges")
    {
        if let Some(name) = nc.field("name").and_then(KiwiValue::as_str) {
            by_name.insert(name.to_owned(), nc.clone());
        }
    }
    by_name
}

#[test]
fn a_preserved_project_with_bound_min_width_matches_direct_after_token_edit() {
    let source = r#"design "PreservedLimit" version=1 {
  tokens "size" {
    float limit = 80
  }
  artboard "A" id="a" w=200 h=120 fill=#ffffff {
    boolean "Ring" id="ring" op=subtract x=10 y=10 w=40 h=40 fill=#111827 {
      ellipse "o" id="o" w=40 h=40
      ellipse "n" id="n" x=10 y=10 w=20 h=20
    }
    boolean "Untouched" id="untouched" op=subtract x=10 y=60 w=40 h=40 fill=#111827 {
      ellipse "uo" id="uo" w=40 h=40
      ellipse "un" id="un" x=10 y=10 w=20 h=20
    }
  }
}
"#;
    let (dir, engine, seed_bytes) = preserved_workspace(source);
    let before = render_imported(&engine, true);

    let imported_path = dir.path().join("imported.akd");
    let text = fs::read_to_string(&imported_path).expect("read imported.akd");
    let ring_line = text
        .lines()
        .find(|line| line.contains("boolean \"Ring\""))
        .expect("ring line in imported.akd")
        .to_owned();
    let edited = text.replacen(
        &ring_line,
        &ring_line.replacen(" {", " min-w=$size.limit {", 1),
        1,
    );
    assert_ne!(edited, text, "expected Ring in imported.akd:\n{text}");
    fs::write(&imported_path, edited).expect("write edited");

    let compiled_pixels = render_imported(&engine, false);
    let direct_pixels = render_imported(&engine, true);
    assert_ne!(
        direct_pixels, before,
        "bound min-w edit must change rendered pixels"
    );
    assert!(
        compiled_pixels == direct_pixels,
        "compiled render differs from direct render"
    );

    let recompiled = engine
        .compile_to_fig("imported.akd", None, None)
        .expect("compile edited");
    let recompiled_bytes =
        fs::read(dir.path().join(&recompiled.path)).expect("read recompiled fig");
    let before_ncs = node_changes_by_name(&seed_bytes);
    let after_ncs = node_changes_by_name(&recompiled_bytes);
    for name in ["Untouched", "uo", "un"] {
        assert_eq!(
            after_ncs[name], before_ncs[name],
            "untouched node `{name}` changed"
        );
    }
}

#[test]
fn a_preserved_project_with_instance_size_override_matches_direct() {
    let source = r#"design "PreservedOverride" version=1 {
  component "I" id="i" w=40 h=40 {
    boolean "Ring" id="ring" op=subtract w=40 h=40 fill=#111827 {
      ellipse "o" id="o" w=40 h=40
      ellipse "n" id="n" x=10 y=10 w=20 h=20
    }
  }
  artboard "A" id="a" x=300 w=200 h=120 fill=#ffffff {
    instance "x" id="x" component="i" x=10 y=10 w=40 h=40
    boolean "Untouched" id="untouched" op=subtract x=10 y=60 w=40 h=40 fill=#111827 {
      ellipse "uo" id="uo" w=40 h=40
      ellipse "un" id="un" x=10 y=10 w=20 h=20
    }
  }
}
"#;
    let (dir, engine, seed_bytes) = preserved_workspace(source);
    let before = render_imported(&engine, true);

    let imported_path = dir.path().join("imported.akd");
    let text = fs::read_to_string(&imported_path).expect("read imported.akd");
    let ring_id = text
        .lines()
        .find(|line| line.contains("boolean \"Ring\""))
        .and_then(|line| line.split("id=\"").nth(1))
        .and_then(|rest| rest.split('"').next())
        .expect("ring id in imported.akd")
        .to_owned();
    let inst_line = text
        .lines()
        .find(|line| line.contains("instance \"x\""))
        .expect("instance line in imported.akd")
        .to_owned();
    let edited = text.replacen(
        &inst_line,
        &format!("{inst_line} {{\n      override \"{ring_id}\" size=[80, 40]\n    }}"),
        1,
    );
    assert_ne!(edited, text, "expected instance in imported.akd:\n{text}");
    fs::write(&imported_path, edited).expect("write edited");

    let compiled_pixels = render_imported(&engine, false);
    let direct_pixels = render_imported(&engine, true);
    assert_ne!(
        direct_pixels, before,
        "size override must change rendered pixels"
    );
    assert!(
        compiled_pixels == direct_pixels,
        "compiled render differs from direct render"
    );

    let recompiled = engine
        .compile_to_fig("imported.akd", None, None)
        .expect("compile edited");
    let recompiled_bytes =
        fs::read(dir.path().join(&recompiled.path)).expect("read recompiled fig");
    let before_ncs = node_changes_by_name(&seed_bytes);
    let after_ncs = node_changes_by_name(&recompiled_bytes);
    for name in ["Untouched", "uo", "un", "Ring", "o", "n"] {
        assert_eq!(
            after_ncs[name], before_ncs[name],
            "untouched node `{name}` changed"
        );
    }
}

#[test]
fn a_preserved_project_with_unrelated_edit_keeps_imported_boolean_geometry_identical() {
    let source = r#"design "PreservedNegative" version=1 {
  artboard "A" id="a" w=200 h=120 fill=#ffffff {
    boolean "FixedRing" id="fixed_ring" op=subtract x=10 y=10 w=40 h=40 fill=#111827 {
      ellipse "fo" id="fo" w=40 h=40
      ellipse "fn" id="fn" x=10 y=10 w=20 h=20
    }
    rect "Other" id="other" x=120 y=10 w=20 h=20 fill=#ef4444
  }
}
"#;
    let (dir, engine, seed_bytes) = preserved_workspace(source);
    let imported_path = dir.path().join("imported.akd");
    let text = fs::read_to_string(&imported_path).expect("read imported.akd");
    let edited = text.replacen("#ef4444", "#22c55e", 1);
    assert_ne!(edited, text, "expected rect fill in imported.akd:\n{text}");
    fs::write(&imported_path, edited).expect("write edited");

    let recompiled = engine
        .compile_to_fig("imported.akd", None, None)
        .expect("compile edited");
    let recompiled_bytes =
        fs::read(dir.path().join(&recompiled.path)).expect("read recompiled fig");
    let before_ncs = node_changes_by_name(&seed_bytes);
    let after_ncs = node_changes_by_name(&recompiled_bytes);
    for name in ["FixedRing", "fo", "fn"] {
        assert_eq!(
            after_ncs[name], before_ncs[name],
            "unrelated edit changed imported boolean node `{name}`"
        );
    }
}

#[test]
fn zero_opacity_operand_matches_hidden_operand_in_fill_boolean() {
    let make = |undrawn_attr: &str| {
        format!(
            r#"design "D" version=1 {{
  artboard "A" id="a" w=120 h=50 layout=column fill=#ffffff {{
    boolean "Shape" id="shape" op=union w=fill h=20 fill=#000000 {{
      rect "Shown" id="shown" w=20 h=20
      rect "Undrawn" id="undrawn" x=100 w=20 h=20 {undrawn_attr}
    }}
  }}
}}
"#
        )
    };
    let (_d_op, eng_op) = workspace(&make("opacity=0"));
    let (_d_hd, eng_hd) = workspace(&make("visible=false"));
    for direct in [false, true] {
        let op_img = shoot(&eng_op, Cpu, direct).output.image;
        let hd_img = shoot(&eng_hd, Cpu, direct).output.image;
        assert!(
            op_img.pixels == hd_img.pixels,
            "direct={direct}: opacity=0 operand must match visible=false operand"
        );
        // Row 10 across all 120 columns must be solid black (full w=fill span).
        for x in 0..120usize {
            let idx = (10 * 120 + x) * 4;
            assert_eq!(
                &op_img.pixels[idx..idx + 4],
                &[0, 0, 0, 255],
                "direct={direct}: pixel ({x}, 10) should be black"
            );
        }
    }
}
