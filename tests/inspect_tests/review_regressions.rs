//! Regression tests for inspect-at budget accounting, backdrop masks, and windowed probing.

use akort_design::engine::inspect::{InspectDepth, InspectRequest};
use akort_design::engine::{DesignEngine, DesignEngineConfig, RenderRequest};
use akort_design::ir::RenderBackend;

use crate::write_file;

#[test]
fn element_pngs_stay_charged_in_budget_and_overflow_degrades_with_diagnostic() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let layers = 48usize;
    let mut src = String::from(
        "design \"PngBudget\" version=1 {\n  artboard \"Board\" id=\"board\" x=0 y=0 w=140 h=140 {\n",
    );
    for i in 0..layers {
        let shift = (i % 12) as f32 * 0.05;
        src.push_str(&format!(
            "    rect \"L{i}\" id=\"layer.{i}\" x=0 y=0 w=140 h=140 {{\n      fill angular(#ff0000 0.0, #00ff00 {:.2}, #0000ff {:.2}, #ffff00 1.0)\n    }}\n",
            0.25 + shift,
            0.60 + shift * 0.5,
        ));
    }
    src.push_str("  }\n}\n");
    write_file(dir.path(), "scene.akdesign", src.as_bytes());

    let budget_bytes = 1_850_000usize;
    let mut cfg = DesignEngineConfig::default();
    cfg.limits.max_peak_request_bytes = budget_bytes;
    let engine = DesignEngine::with_config(dir.path(), cfg).expect("engine");

    let report = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &InspectRequest {
                x: 70.0,
                y: 70.0,
                pad_px: 70,
                depth: InspectDepth::All,
                render: RenderRequest {
                    backend: RenderBackend::Cpu,
                    ..RenderRequest::default()
                },
                ..InspectRequest::default()
            },
        )
        .expect("inspect_at must degrade element pictures instead of failing");

    assert_eq!(report.hits.len(), layers);
    let total_png_bytes: usize = report.context.png_bytes.len()
        + report
            .hits
            .iter()
            .filter_map(|h| h.element.as_ref())
            .map(|p| p.png_bytes.len())
            .sum::<usize>();
    assert!(
        total_png_bytes <= budget_bytes,
        "retained report PNGs ({total_png_bytes} bytes) exceeded request budget ({budget_bytes} bytes)"
    );

    let some_count = report.hits.iter().filter(|h| h.element.is_some()).count();
    let none_count = report.hits.iter().filter(|h| h.element.is_none()).count();
    assert!(some_count > 0, "expected early hits to fit in budget");
    assert!(none_count > 0, "expected later hits to exhaust budget");

    for hit in report.hits.iter().filter(|h| h.element.is_none()) {
        assert!(
            report.diagnostics.iter().any(|d| {
                d.code == "InspectPicturesLimited"
                    && d.node_id.as_deref() == Some(hit.node_id.as_str())
            }),
            "expected InspectPicturesLimited naming `{}` in {:?}",
            hit.node_id,
            report.diagnostics
        );
    }
}

#[test]
fn element_behind_backdrop_dependent_mask_reports_unavailable_diagnostic() {
    let src = r##"design "BackdropMaskElement" version=1 {
  artboard "Board" id="board" x=0 y=0 w=80 h=80 clip=true {
    rect "White below" id="bg" x=0 y=0 w=80 h=80 fill=#ffffff
    frame "Group" id="group" x=0 y=0 w=80 h=80 {
      rect "Mask" id="mask" x=10 y=10 w=20 h=20 fill=#00000080 mask=luminance {
        backdrop-blur 10
      }
      rect "Content" id="content" x=10 y=10 w=20 h=20 fill=#ff0000
    }
  }
}
"##;
    let dir = crate::write_akdesign(src);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let report = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &InspectRequest {
                x: 20.0,
                y: 20.0,
                depth: InspectDepth::All,
                render: RenderRequest {
                    backend: RenderBackend::Cpu,
                    ..RenderRequest::default()
                },
                ..InspectRequest::default()
            },
        )
        .expect("inspect_at");

    assert!(
        report.rgba[0] > report.rgba[1],
        "expected masked red content to tint white bg, got {:?}",
        report.rgba
    );
    let ids: Vec<&str> = report.hits.iter().map(|h| h.node_id.as_str()).collect();
    assert_eq!(ids, ["content", "bg"]);
    assert!(
        report.hits[0].element.is_none(),
        "element behind backdrop-dependent mask must be None"
    );
    assert!(
        report.diagnostics.iter().any(|d| {
            d.code == "InspectElementUnavailable"
                && d.node_id.as_deref() == Some("content")
                && d.message.contains("backdrop")
        }),
        "expected InspectElementUnavailable naming `content` with backdrop reason, got {:?}",
        report.diagnostics
    );
    assert!(
        report.hits[1].element.is_some(),
        "background rect not behind mask should still have an element picture"
    );
}

#[test]
fn backdrop_mask_inside_blurred_parent_excludes_outer_bg() {
    for (label, mask_fill) in [
        ("blurred-painted", "fill=#00000080 "),
        ("blurred-unpainted", ""),
    ] {
        let src = format!(
            r##"design "NestedBlur" version=1 {{
  artboard "Board" id="board" x=0 y=0 w=80 h=80 clip=true {{
    rect "White below" id="bg" x=0 y=0 w=80 h=80 fill=#ffffff
    frame "Blurred parent" id="group" x=0 y=0 w=80 h=80 {{
      blur 12
      rect "Mask" id="mask" x=10 y=10 w=20 h=20 {mask_fill}mask=luminance {{
        backdrop-blur 10
      }}
      rect "Content" id="content" x=10 y=10 w=20 h=20 fill=#ff0000
    }}
  }}
}}
"##
        );
        let dir = crate::write_akdesign(&src);
        let engine = DesignEngine::new(dir.path()).expect("engine");
        let report = engine
            .inspect_at(
                "scene.akdesign",
                Some("board"),
                &InspectRequest {
                    x: 20.0,
                    y: 20.0,
                    depth: InspectDepth::All,
                    render: RenderRequest {
                        backend: RenderBackend::Cpu,
                        ..RenderRequest::default()
                    },
                    ..InspectRequest::default()
                },
            )
            .expect("inspect_at");

        assert_eq!(
            report.rgba,
            [255, 255, 255, 255],
            "{label}: expected pure white composite"
        );
        let ids: Vec<&str> = report.hits.iter().map(|h| h.node_id.as_str()).collect();
        assert_eq!(
            ids,
            ["bg"],
            "{label}: masked content must not hit when backdrop-blur mask inside blurred layer sees empty surface"
        );
    }

    // With a white sibling inside the blurred parent, the inner backdrop-blur sees white so content hits.
    let inner_src = r##"design "NestedBlurInner" version=1 {
  artboard "Board" id="board" x=0 y=0 w=80 h=80 clip=true {
    rect "White below" id="bg" x=0 y=0 w=80 h=80 fill=#ffffff
    frame "Blurred parent" id="group" x=0 y=0 w=80 h=80 {
      blur 12
      rect "InnerWhite" id="inner" x=0 y=0 w=80 h=80 fill=#ffffff
      rect "Mask" id="mask" x=10 y=10 w=20 h=20 fill=#00000080 mask=luminance {
        backdrop-blur 10
      }
      rect "Content" id="content" x=10 y=10 w=20 h=20 fill=#ff0000
    }
  }
}
"##;
    let dir = crate::write_akdesign(inner_src);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let report = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &InspectRequest {
                x: 20.0,
                y: 20.0,
                depth: InspectDepth::All,
                render: RenderRequest {
                    backend: RenderBackend::Cpu,
                    ..RenderRequest::default()
                },
                ..InspectRequest::default()
            },
        )
        .expect("inspect_at inner");
    let ids: Vec<&str> = report.hits.iter().map(|h| h.node_id.as_str()).collect();
    assert_eq!(ids, ["content", "inner", "bg"]);
}
