//! Designs whose probes are large or read a backdrop: each hit is exact, or reported as unproven and never lost.

use std::fmt::Write;
use std::time::{Duration, Instant};

use akort_design::engine::inspect::{InspectDepth, InspectReport, InspectRequest};
use akort_design::engine::{DesignEngine, DesignEngineConfig, RenderRequest};
use akort_design::ir::RenderBackend;

use crate::{hit_ids, pixel_at, write_akdesign};

struct Case {
    name: &'static str,
    size: [u32; 2],
    body: String,
    at: [u32; 2],
    hits: &'static [&'static str],
    /// The nodes that `InspectHitUnproven` names; empty if every hit is exact.
    unproven: &'static [&'static str],
}

impl Case {
    fn exact(
        name: &'static str,
        size: [u32; 2],
        body: impl Into<String>,
        at: [u32; 2],
        hits: &'static [&'static str],
    ) -> Self {
        Self {
            name,
            size,
            body: body.into(),
            at,
            hits,
            unproven: &[],
        }
    }

    fn unproven(self, nodes: &'static [&'static str]) -> Self {
        Self {
            unproven: nodes,
            ..self
        }
    }

    /// Inspects the design, checks everything it promises, and returns the report with the time of the inspection alone.
    fn check(&self, max_request_bytes: Option<usize>) -> (InspectReport, Duration) {
        let Self {
            name,
            size: [w, h],
            body,
            ..
        } = self;
        let src = format!(
            "design \"Case\" version=1 {{\nartboard \"Board\" id=\"board\" x=0 y=0 w={w} h={h} clip=true {{\n{body}\n}}\n}}\n"
        );
        let dir = write_akdesign(&src);
        let mut config = DesignEngineConfig::default();
        if let Some(bytes) = max_request_bytes {
            config.limits.max_peak_request_bytes = bytes;
        }
        let engine = DesignEngine::with_config(dir.path(), config).expect("engine");
        let render = RenderRequest {
            backend: RenderBackend::Cpu,
            ..RenderRequest::default()
        };
        let rendered = (engine.render("scene.akdesign", Some("board"), &render)).expect(name);
        let [x, y] = self.at;
        let request = InspectRequest {
            x: x as f32,
            y: y as f32,
            pad_px: 4,
            depth: InspectDepth::All,
            render,
        };
        let start = Instant::now();
        let report = engine
            .inspect_at("scene.akdesign", Some("board"), &request)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let elapsed = start.elapsed();

        assert_eq!(
            report.rgba,
            pixel_at(&rendered.output.image, x, y),
            "{name}: rgba"
        );
        assert_eq!(hit_ids(&report), self.hits, "{name}: hits");
        let named: Vec<&str> = (report.diagnostics.iter())
            .filter(|found| found.code == "InspectHitUnproven")
            .map(|found| found.node_id.as_deref().unwrap_or("?"))
            .collect();
        assert_eq!(named, self.unproven, "{name}: {:?}", report.diagnostics);
        eprintln!("{name}: {named:?} unproven, inspected in {elapsed:?}");
        (report, elapsed)
    }
}

fn unproven_message(report: &InspectReport) -> &str {
    let found = (report.diagnostics.iter()).find(|found| found.code == "InspectHitUnproven");
    &found.expect("an unproven hit").message
}

/// `count` rectangles as one path: enough of them make a Boolean draw its stroke from a mask.
fn stripes(count: usize, [left, top, right, bottom]: [usize; 4], step: usize) -> String {
    let mut path = String::new();
    for at in 0..count {
        let (x0, x1) = (left + at * step, right + at * step);
        let _ = write!(
            path,
            "M{x0} {top} L{x1} {top} L{x1} {bottom} L{x0} {bottom} Z "
        );
    }
    path
}

fn stroked_boolean([w, h]: [u32; 2], stroke: &str, base: &str, path: &str) -> String {
    format!(
        "boolean \"Stroked\" id=\"stroked\" x=0 y=0 w={w} h={h} op=union {{\nstroke {stroke}\n{base}\nvector \"Stripes\" id=\"stripes\" x=0 y=0 w={w} h={h} path=\"{path}\" fill=#ffffff\n}}\n"
    )
}

const WHITE_BACKGROUND: &str = "rect \"Bg\" id=\"bg\" x=0 y=0 w=80 h=80 fill=#ffffff\n";
const BLURRED_MASK: &str = "rect \"Mask\" id=\"mask\" x=8 y=8 w=20 h=20 fill=#ffffff mask=alpha {\nblur 12\n}\nrect \"Content\" id=\"content\" x=8 y=8 w=20 h=20 fill=#ff0000\n";

#[test]
fn wide_pictures_with_small_effects_are_exact() {
    let wide = [9003, 40];
    Case::exact("wide-exact", wide, BLURRED_MASK, [18, 18], &["content"]).check(None);

    let backdrop = "rect \"Bg\" id=\"bg\" x=0 y=0 w=80 h=40 fill=#ffffff\nrect \"Mask\" id=\"mask\" x=8 y=8 w=20 h=20 fill=#ffffff80 mask=luminance {\nbackdrop-blur 12\n}\nrect \"Content\" id=\"content\" x=8 y=8 w=20 h=20 fill=#ff0000";
    Case::exact(
        "wide-backdrop",
        wide,
        backdrop,
        [18, 18],
        &["content", "bg"],
    )
    .check(None);

    let distant = "rect \"Mask\" id=\"mask\" x=30 y=590 w=20 h=20 fill=#ffffff mask=alpha {\nblur 12\n}\nrect \"Content\" id=\"content\" x=27 y=585 w=30 h=30 fill=#ff0000\nrect \"Distant\" id=\"shadow\" x=6000 y=5 w=20 h=20 fill=#ffffff {\nshadow x=0 y=750 blur=4 spread=0 color=#000000ff\n}";
    Case::exact("pixels", [7990, 1200], distant, [40, 600], &["content"]).check(None);

    let low = "rect \"Bg\" id=\"bg\" x=0 y=0 w=120 h=200 fill=#ffffff\nrect \"Mask\" id=\"mask\" x=30 y=90 w=20 h=20 fill=#ffffff80 mask=luminance {\nbackdrop-blur 12\n}\nrect \"Content\" id=\"content\" x=30 y=90 w=20 h=20 fill=#ff0000\nrect \"Distant\" id=\"shadow\" x=6000 y=5 w=20 h=20 fill=#ffffff {\nshadow x=0 y=150 blur=4 spread=0 color=#000000ff\n}";
    Case::exact("20-MB", [7990, 200], low, [40, 100], &["content", "bg"])
        .check(Some(20 * 1024 * 1024));
}

#[test]
fn a_mask_with_a_far_shadow_is_unproven() {
    let body = |more: &str| {
        format!(
            "ellipse \"Mask\" id=\"mask\" x=1 y=8 w=20 h=20 fill=#ffffff mask=alpha {{\nshadow x=8500 y=0 blur=2 spread=0 color=#ffffffff behind=true\n{more}\n}}\nrect \"Content\" id=\"content\" x=8501 y=8 w=20 h=20 fill=#ff0000"
        )
    };
    for (name, more) in [
        ("r2-wide-offset-mask", ""),
        ("r2-wide-offset-backdrop", "backdrop-blur 1"),
    ] {
        let case = Case::exact(name, [9003, 40], body(more), [8510, 18], &["content"]);
        let (report, _) = case.unproven(&["mask"]).check(None);
        let message = unproven_message(&report);
        assert!(message.contains("MAX_RENDER_EDGE"), "{message}");
    }
}

#[test]
fn a_mask_over_the_backdrop_in_a_blurred_layer_is_unproven() {
    let blurred = |inner: &str, mask: &str, content: &str| {
        format!(
            "frame \"Blurred\" id=\"group\" x=0 y=0 w=80 h=80 {{\nblur 12\n{inner}\nrect \"Mask\" id=\"mask\" {mask} mask=luminance {{\nbackdrop-blur 10\n}}\nrect \"Content\" id=\"content\" {content}\n}}"
        )
    };
    let edge = "rect \"Inner\" id=\"inner\" x=-4 y=0 w=4 h=60 fill=#ffffff";
    for (name, content) in [
        ("r2-mask-blurred-edge", "x=0 y=8 w=20 h=30 fill=#ff0000"),
        ("r2-mask-blurred-edge-1col", "x=0 y=8 w=1 h=30 fill=#ff0000"),
        (
            "r2-mask-blurred-edge-1col-white",
            "x=0 y=8 w=1 h=30 fill=#ffffff",
        ),
        ("r2-mask-blurred-edge-1px", "x=0 y=20 w=1 h=1 fill=#ff0000"),
        (
            "r2-mask-blurred-edge-white",
            "x=0 y=20 w=1 h=1 fill=#ffffff",
        ),
    ] {
        let body = blurred(edge, "x=-3 y=8 w=23 h=30 fill=#00000080", content);
        let case = Case::exact(name, [60, 60], body, [0, 20], &["content"]);
        let (report, _) = case.unproven(&["mask"]).check(None);
        assert!(unproven_message(&report).contains("reads the backdrop inside a layer"));
        assert!(report.hits[0].element.is_none());
    }
    for (name, fill) in [
        ("blurred-mask-parent", ""),
        ("blurred-mask-parent-painted", "fill=#00000080"),
    ] {
        let mask = format!("x=10 y=10 w=20 h=20 {fill}");
        let inside = blurred("", &mask, "x=10 y=10 w=20 h=20 fill=#ff0000");
        let body = format!("{WHITE_BACKGROUND}{inside}");
        let case = Case::exact(name, [80, 80], body, [20, 20], &["content", "bg"]);
        case.unproven(&["mask"]).check(None);
    }

    let plain = "frame \"Group\" id=\"group\" x=0 y=0 w=80 h=80 {\nrect \"Mask\" id=\"mask\" x=10 y=10 w=20 h=20 fill=#00000080 mask=luminance {\nbackdrop-blur 10\n}\nrect \"Content\" id=\"content\" x=10 y=10 w=20 h=20 fill=#ff0000\n}";
    let body = format!("{WHITE_BACKGROUND}{plain}");
    Case::exact(
        "mask-no-parent-blur",
        [80, 80],
        body,
        [20, 20],
        &["content", "bg"],
    )
    .check(None);
}

#[test]
fn an_unproven_mask_does_not_open_the_clips_around_it() {
    let body = "frame \"Clip\" id=\"clip\" x=0 y=0 w=30 h=80 clip=true {\nframe \"Blurred\" id=\"group\" x=0 y=0 w=80 h=80 {\nblur 4\nrect \"Mask\" id=\"mask\" x=0 y=0 w=80 h=80 fill=#ffffff80 mask=luminance {\nbackdrop-blur 10\n}\nrect \"Content\" id=\"content\" x=0 y=0 w=80 h=80 fill=#ff0000\n}\n}";
    let inside = Case::exact("clip-inside", [80, 80], body, [20, 20], &["content"]);
    inside.unproven(&["mask"]).check(None);
    Case::exact("clip-outside", [80, 80], body, [50, 20], &[]).check(None);
}

#[test]
fn boolean_strokes_are_exact_on_the_whole_canvas_and_unproven_beyond_a_surface() {
    let size = [9003, 24];
    let body = stroked_boolean(
        size,
        "#ff0000 weight=8300 align=inside",
        "",
        &stripes(3000, [0, 5, 2, 20], 3),
    );
    for at in [[1, 12], [2, 12]] {
        let case = Case::exact("bool-fallback", size, body.as_str(), at, &["stroked"]);
        case.unproven(&["stroked"]).check(None);
    }

    let size = [4500, 24];
    let body = stroked_boolean(
        size,
        "#ff0000 weight=9000 align=inside",
        "rect \"Base\" id=\"base\" x=0 y=0 w=4500 h=24 fill=#ffffff",
        &stripes(2100, [0, 5, 1, 20], 2),
    );
    let (report, _) = Case::exact("r2-bool-boundary", size, body, [4400, 12], &[]).check(None);
    assert_eq!(report.rgba, [0; 4]);
}

#[test]
fn a_boolean_stroke_behind_a_wide_backdrop_blur_takes_seconds_at_most() {
    let mut body = stroked_boolean(
        [1, 2],
        "#ffffff weight=60 align=outside",
        "",
        &stripes(2500, [0, 1, 1, 2], 0),
    );
    body.push_str("rect \"Mask\" id=\"mask\" x=200 y=200 w=300 h=300 fill=#ffffff80 mask=luminance {\nbackdrop-blur 180\n}\nrect \"Content\" id=\"content\" x=300 y=300 w=200 h=200 fill=#ff0000");
    let case = Case::exact("r2-bool-slow", [500, 500], body, [400, 400], &["content"]);
    let (_, elapsed) = case.check(None);
    if !cfg!(debug_assertions) {
        assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    }
}

#[test]
fn masks_that_exceed_a_surface_or_the_budget_are_unproven() {
    let huge = "rect \"Bg\" id=\"bg\" x=0 y=0 w=9003 h=100 fill=#ffffff\nrect \"Mask\" id=\"mask\" x=0 y=0 w=9003 h=100 fill=#ffffff80 mask=luminance {\nbackdrop-blur 5000\n}\nrect \"Content\" id=\"content\" x=4400 y=20 w=200 h=60 fill=#ff0000";
    let hits = &["content", "bg"];
    let case = Case::exact("huge-backdrop", [9003, 100], huge, [4500, 50], hits);
    let (report, _) = case.unproven(&["mask"]).check(None);
    assert!(report.hits[0].element.is_none());
    assert!(
        (report.diagnostics.iter()).any(|found| found.code == "InspectElementUnavailable"
            && found.node_id.as_deref() == Some("content")),
        "{:?}",
        report.diagnostics
    );

    let tight = "rect \"Bg\" id=\"bg\" x=0 y=0 w=7990 h=200 fill=#ffffff\nrect \"Mask\" id=\"mask\" x=0 y=0 w=7990 h=200 fill=#ffffff80 mask=luminance {\nbackdrop-blur 3500\n}\nrect \"Content\" id=\"content\" x=3900 y=50 w=200 h=100 fill=#ff0000";
    let case = Case::exact("tight-budget", [7990, 200], tight, [4000, 100], hits);
    case.unproven(&["mask"]).check(Some(25 * 1024 * 1024));

    // The same for a mask that draws no backdrop.
    let blurred = "rect \"Mask\" id=\"mask\" x=0 y=0 w=7990 h=200 fill=#ffffff mask=alpha {\nblur 3500\n}\nrect \"Content\" id=\"content\" x=3900 y=50 w=200 h=100 fill=#ff0000";
    let case = Case::exact(
        "tight-alpha",
        [7990, 200],
        blurred,
        [4000, 100],
        &["content"],
    );
    case.unproven(&["mask"]).check(Some(25 * 1024 * 1024));
}
