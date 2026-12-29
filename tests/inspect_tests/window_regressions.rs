//! Regression tests for P1-1 windowed/tiled inspect-at probes and unresolved backdrop masks.

use akort_design::engine::inspect::{InspectDepth, InspectRequest};
use akort_design::engine::{DesignEngine, DesignEngineConfig, RenderRequest};
use akort_design::ir::RenderBackend;

use crate::{hit_ids, pixel_at, write_akdesign};

fn cpu_inspect_all(x: f32, y: f32) -> InspectRequest {
    InspectRequest {
        x,
        y,
        pad_px: 4,
        depth: InspectDepth::All,
        render: RenderRequest {
            backend: RenderBackend::Cpu,
            ..RenderRequest::default()
        },
    }
}

fn assert_no_unresolved_mask(report: &akort_design::engine::inspect::InspectReport, label: &str) {
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.code == "InspectMaskUnresolved"),
        "{label}: unexpected InspectMaskUnresolved in {:?}",
        report.diagnostics
    );
}

#[test]
fn wide_9003_blurred_alpha_mask_resolves_exact() {
    let src = r##"design "Wide" version=1 {
  artboard "Board" id="board" x=0 y=0 w=9003 h=40 clip=true {
    rect "Mask" id="mask" x=8 y=8 w=20 h=20 fill=#ffffff mask=alpha {
      blur 12
    }
    rect "Content" id="content" x=8 y=8 w=20 h=20 fill=#ff0000
  }
}
"##;
    let dir = write_akdesign(src);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let rendered = engine
        .render(
            "scene.akdesign",
            Some("board"),
            &RenderRequest {
                backend: RenderBackend::Cpu,
                ..RenderRequest::default()
            },
        )
        .expect("render");
    let report = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &cpu_inspect_all(18.0, 18.0),
        )
        .expect("inspect_at must succeed on 9003x40 blurred mask");

    assert_eq!(report.rgba, pixel_at(&rendered.output.image, 18, 18));
    assert_eq!(hit_ids(&report), ["content"]);
    assert_no_unresolved_mask(&report, "wide-exact");
}

#[test]
fn wide_9003_backdrop_luminance_mask_resolves_exact() {
    let src = r##"design "WideBackdrop" version=1 {
  artboard "Board" id="board" x=0 y=0 w=9003 h=40 clip=true {
    rect "Background" id="bg" x=0 y=0 w=80 h=40 fill=#ffffff
    rect "Mask" id="mask" x=8 y=8 w=20 h=20 fill=#ffffff80 mask=luminance {
      backdrop-blur 12
    }
    rect "Content" id="content" x=8 y=8 w=20 h=20 fill=#ff0000
  }
}
"##;
    let dir = write_akdesign(src);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let rendered = engine
        .render(
            "scene.akdesign",
            Some("board"),
            &RenderRequest {
                backend: RenderBackend::Cpu,
                ..RenderRequest::default()
            },
        )
        .expect("render");
    let report = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &cpu_inspect_all(18.0, 18.0),
        )
        .expect("inspect_at must succeed on 9003x40 backdrop luminance mask");

    assert_eq!(report.rgba, pixel_at(&rendered.output.image, 18, 18));
    assert_eq!(hit_ids(&report), ["content", "bg"]);
    assert_no_unresolved_mask(&report, "wide-backdrop");
}

#[test]
fn wide_9003_boolean_inside_stroke_8300_resolves_exact() {
    let mut path = String::with_capacity(96_000);
    for k in 0..3001_u32 {
        let x0 = k * 3;
        let x1 = x0 + 2;
        if k > 0 {
            path.push(' ');
        }
        use std::fmt::Write;
        write!(&mut path, "M{x0} 5 L{x1} 5 L{x1} 20 L{x0} 20 Z").unwrap();
    }
    let src = format!(
        r##"design "WideStroke" version=1 {{
  artboard "Board" id="board" x=0 y=0 w=9003 h=24 clip=true {{
    boolean "Stroked" id="stroked" x=0 y=0 w=9003 h=24 op=union {{
      stroke #ff0000 weight=8300 align=inside
      vector "Stripes" id="stripes" x=0 y=0 w=9003 h=24 path="{path}"
    }}
  }}
}}
"##
    );
    let dir = write_akdesign(&src);
    let engine = DesignEngine::new(dir.path()).expect("engine");

    let hit_stripe = engine
        .inspect_at("scene.akdesign", Some("board"), &cpu_inspect_all(1.0, 12.0))
        .expect("inspect_at on stripe");
    assert_eq!(hit_ids(&hit_stripe), ["stroked"]);
    assert_eq!(hit_stripe.rgba, [255, 0, 0, 255]);
    assert_no_unresolved_mask(&hit_stripe, "bool-fallback-stripe");

    let miss_gap = engine
        .inspect_at("scene.akdesign", Some("board"), &cpu_inspect_all(2.5, 12.0))
        .expect("inspect_at in gap");
    assert!(hit_ids(&miss_gap).is_empty());
    assert_no_unresolved_mask(&miss_gap, "bool-fallback-gap");
}

#[test]
fn large_7990x1200_blurred_mask_with_distant_shadow_resolves_exact() {
    let src = r##"design "Pixels" version=1 {
  artboard "Board" id="board" x=0 y=0 w=7990 h=1200 clip=true {
    rect "Mask" id="mask" x=30 y=590 w=20 h=20 fill=#ffffff mask=alpha {
      blur 12
    }
    rect "Content" id="content" x=27 y=585 w=30 h=30 fill=#ff0000
    rect "Distant Shadow" id="shadow" x=6000 y=5 w=20 h=20 fill=#ffffff {
      shadow x=0 y=750 blur=4 spread=0 color=#000000ff
    }
  }
}
"##;
    let dir = write_akdesign(src);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let report = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &cpu_inspect_all(40.0, 600.0),
        )
        .expect("inspect_at must succeed on 7990x1200 with distant shadow");

    assert_eq!(hit_ids(&report), ["content"]);
    assert_no_unresolved_mask(&report, "pixels-7990x1200");
}

#[test]
fn wide_7990x200_under_20mb_budget_resolves_exact() {
    let src = r##"design "Budget20M" version=1 {
  artboard "Board" id="board" x=0 y=0 w=7990 h=200 clip=true {
    rect "Background" id="bg" x=0 y=0 w=120 h=200 fill=#ffffff
    rect "Mask" id="mask" x=30 y=90 w=20 h=20 fill=#ffffff80 mask=luminance {
      backdrop-blur 12
    }
    rect "Content" id="content" x=30 y=90 w=20 h=20 fill=#ff0000
    rect "Distant Shadow" id="shadow" x=6000 y=5 w=20 h=20 fill=#ffffff {
      shadow x=0 y=150 blur=4 spread=0 color=#000000ff
    }
  }
}
"##;
    let dir = write_akdesign(src);
    let mut cfg = DesignEngineConfig::default();
    cfg.limits.max_peak_request_bytes = 20 * 1024 * 1024;
    let engine = DesignEngine::with_config(dir.path(), cfg).expect("engine");
    let report = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &cpu_inspect_all(40.0, 100.0),
        )
        .expect("inspect_at must succeed on 7990x200 under 20 MB budget");

    assert_eq!(hit_ids(&report), ["content", "bg"]);
    assert_no_unresolved_mask(&report, "budget-20mb");
}

#[test]
fn huge_backdrop_blur_mask_on_9003x100_reports_unresolved_without_failing() {
    let src = r##"design "HugeBackdrop" version=1 {
  artboard "Board" id="board" x=0 y=0 w=9003 h=100 clip=true {
    rect "Background" id="bg" x=0 y=0 w=9003 h=100 fill=#ffffff
    rect "Mask" id="mask" x=0 y=0 w=9003 h=100 fill=#ffffff80 mask=luminance {
      backdrop-blur 5000
    }
    rect "Content" id="content" x=4400 y=20 w=200 h=60 fill=#ff0000
  }
}
"##;
    let dir = write_akdesign(src);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let rendered = engine
        .render(
            "scene.akdesign",
            Some("board"),
            &RenderRequest {
                backend: RenderBackend::Cpu,
                ..RenderRequest::default()
            },
        )
        .expect("render");
    let report = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &cpu_inspect_all(4500.0, 50.0),
        )
        .expect("inspect_at must not fail when backdrop mask reads exceed MAX_RENDER_EDGE");

    assert_eq!(report.rgba, pixel_at(&rendered.output.image, 4500, 50));
    assert_eq!(hit_ids(&report), ["content", "bg"]);
    assert!(report.hits[0].element.is_none());
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| { d.code == "InspectMaskUnresolved" && d.node_id.as_deref() == Some("mask") }),
        "expected InspectMaskUnresolved naming `mask`, got {:?}",
        report.diagnostics
    );
    assert!(
        report.diagnostics.iter().any(|d| {
            d.code == "InspectElementUnavailable" && d.node_id.as_deref() == Some("content")
        }),
        "expected InspectElementUnavailable naming `content`, got {:?}",
        report.diagnostics
    );
}

#[test]
fn tight_budget_backdrop_mask_on_7990x200_reports_unresolved_without_failing() {
    let src = r##"design "TightBudgetBackdrop" version=1 {
  artboard "Board" id="board" x=0 y=0 w=7990 h=200 clip=true {
    rect "Background" id="bg" x=0 y=0 w=7990 h=200 fill=#ffffff
    rect "Mask" id="mask" x=0 y=0 w=7990 h=200 fill=#ffffff80 mask=luminance {
      backdrop-blur 3500
    }
    rect "Content" id="content" x=3900 y=50 w=200 h=100 fill=#ff0000
  }
}
"##;
    let dir = write_akdesign(src);
    let mut cfg = DesignEngineConfig::default();
    cfg.limits.max_peak_request_bytes = 25 * 1024 * 1024;
    let engine = DesignEngine::with_config(dir.path(), cfg).expect("engine");
    let rendered = engine
        .render(
            "scene.akdesign",
            Some("board"),
            &RenderRequest {
                backend: RenderBackend::Cpu,
                ..RenderRequest::default()
            },
        )
        .expect("render");
    let report = engine
        .inspect_at(
            "scene.akdesign",
            Some("board"),
            &cpu_inspect_all(4000.0, 100.0),
        )
        .expect("inspect_at must not fail when backdrop mask reads exceed budget");

    assert_eq!(report.rgba, pixel_at(&rendered.output.image, 4000, 100));
    assert_eq!(hit_ids(&report), ["content", "bg"]);
    assert!(report.hits[0].element.is_none());
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| { d.code == "InspectMaskUnresolved" && d.node_id.as_deref() == Some("mask") }),
        "expected InspectMaskUnresolved naming `mask`, got {:?}",
        report.diagnostics
    );
    assert!(
        report.diagnostics.iter().any(|d| {
            d.code == "InspectElementUnavailable" && d.node_id.as_deref() == Some("content")
        }),
        "expected InspectElementUnavailable naming `content`, got {:?}",
        report.diagnostics
    );
}
