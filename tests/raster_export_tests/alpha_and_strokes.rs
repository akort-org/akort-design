//! Alpha and stroke raster export tests.

use std::collections::BTreeMap;

use akort_design::engine::DesignEngine;
use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, FontSpec, NodeId, NodeKind, NodeRecord,
    OccurrenceId, PageMeta, Paint, PaintKind, ResolvedView, RgbaImage, SharedStyle,
    SharedStyleKind, Stroke, StrokeAlign, TextData, TextStyle, VariableCollection, VariableDef,
    VariableMode, VariableType, VariableValue, VectorData,
};
use akort_design::kiwi::convert::decode_vector_network_blob;
use akort_design::kiwi::import_fig;
use akort_design::layout::materialize_node_bindings;
use akort_design::raster::{
    RasterOptions, Rasterizer, RequestMemoryBudget, export_svg_with_budget,
};
use akort_design::scene::expand_scene;
use akort_design::text_icons::CosmicTextShaper;
use akort_design::variables::resolve::resolve_view_bindings_with_diagnostics;

use crate::common::{MockAssets, MockIcons, make_node, pixel_at, render_svg_to_rgba, solid_paint};

const IGNORED_OPACITY: &str = "PaintOpacityIgnoredByVariableAlpha";
const FILL_PX: (u32, u32) = (50, 50);
const STROKE_PX: (u32, u32) = (50, 5);
/// (paint.opacity, variable, expected alpha).
const CASES: [(f32, &str, f32); 3] = [
    (1.0, "theme.a60", 0.6),
    (0.6, "theme.a100", 1.0),
    (0.0, "theme.a60", 0.6),
];

fn token_paint(token: &str, opacity: f32) -> Paint {
    Paint {
        opacity,
        kind: PaintKind::Solid {
            color: ColorRgba::new(1.0, 0.0, 0.0, 0.8),
            token_ref: Some(token.to_owned()),
        },
        ..Paint::default()
    }
}

fn literal_paint(alpha: f32, opacity: f32) -> Paint {
    Paint {
        opacity,
        ..solid_paint(1.0, 0.0, 0.0, alpha)
    }
}

fn rect(id: &str) -> NodeRecord {
    make_node(id, NodeKind::Rectangle, 0.0, 0.0, 100.0, 100.0)
}

fn filled(id: &str, paint: Paint) -> NodeRecord {
    let mut node = rect(id);
    node.fills = vec![paint];
    node
}

fn stroked(id: &str, paint: Paint) -> NodeRecord {
    let mut node = rect(id);
    node.strokes = vec![stroke(paint, StrokeAlign::Inside, 10.0)];
    node
}

fn stroke(paint: Paint, align: StrokeAlign, weight: f32) -> Stroke {
    Stroke {
        paint,
        weight,
        align,
        ..Stroke::default()
    }
}

fn bound(mut node: NodeRecord, key: &str, token: &str) -> NodeRecord {
    let fields = &mut node.variable_bindings.fields;
    fields.insert(key.to_owned(), token.to_owned());
    node
}

fn styled(mut node: NodeRecord, slot: &str) -> NodeRecord {
    node.style_refs.insert(slot.to_owned(), "tinted".to_owned());
    node
}

fn color_var(name: &str, alpha: f32) -> (String, VariableDef) {
    let color = VariableValue::Color(ColorRgba::new(0.0, 0.0, 1.0, alpha));
    let def = VariableDef {
        name: name.to_owned(),
        var_type: VariableType::Color,
        values_by_mode: BTreeMap::from([("default".to_owned(), color)]),
        description: None,
        semantic: None,
        usage: None,
    };
    (name.to_owned(), def)
}

/// A clipped, unfilled 100x100 artboard `root` holding `nodes`, with tokens `theme.a60` and `theme.a100`.
fn scene(nodes: Vec<NodeRecord>) -> AkDesignDocument {
    let mut doc = AkDesignDocument::default();
    doc.collections.insert(
        "theme".to_owned(),
        VariableCollection {
            name: "theme".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "default".to_owned(),
                name: "Default".to_owned(),
            }],
            variables: BTreeMap::from([color_var("a60", 0.6), color_var("a100", 1.0)]),
        },
    );
    let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 100.0, 100.0);
    root.is_artboard = true;
    root.clips_content = true;
    for mut node in nodes {
        node.parent = Some(root.id.clone());
        root.children.push(node.id.clone());
        doc.nodes.insert(node.id.clone(), node);
    }
    doc.pages.push(PageMeta {
        id: NodeId::new("page"),
        name: "Page".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![root.id.clone()],
    });
    doc.nodes.insert(root.id.clone(), root);
    doc
}

fn with_tinted_style(mut doc: AkDesignDocument, paint: Paint) -> AkDesignDocument {
    let style = SharedStyle {
        name: "Tinted".to_owned(),
        kind: SharedStyleKind::Paint,
        paints: vec![paint],
        ..SharedStyle::default()
    };
    doc.styles.insert("tinted".to_owned(), style);
    doc
}

fn resolve(doc: &AkDesignDocument) -> DesignResult<ResolvedView> {
    let mut instances = BTreeMap::new();
    for page in &doc.pages {
        instances.extend(expand_scene(doc, &page.id)?);
    }
    let (tokens, bindings, diagnostics) =
        resolve_view_bindings_with_diagnostics(doc, &instances, None)?;
    Ok(ResolvedView {
        active_modes: tokens.active_modes.clone(),
        tokens,
        bindings,
        instances,
        diagnostics,
        ..ResolvedView::default()
    })
}

fn render_png(doc: &AkDesignDocument, view: &ResolvedView) -> RgbaImage {
    let (assets, shaper) = (MockAssets::new(), CosmicTextShaper::new());
    let out = Rasterizer::new_with_cosmic_shaper(doc, view, &assets, &shaper, &MockIcons)
        .render_node(&NodeId::new("root"), &RasterOptions::default())
        .expect("render png");
    assert_eq!((out.image.width, out.image.height), (100, 100));
    out.image
}

fn render_svg(doc: &AkDesignDocument, view: &ResolvedView) -> String {
    let (assets, shaper) = (MockAssets::new(), CosmicTextShaper::new());
    let budget = RequestMemoryBudget::default();
    let root = NodeId::new("root");
    export_svg_with_budget(doc, &root, view, &assets, &shaper, &MockIcons, &budget)
        .expect("export svg")
        .svg
}

fn close_to(actual: u8, alpha: f32) -> bool {
    (f32::from(actual) - alpha * 255.0).abs() <= 2.0
}

fn assert_alpha(
    doc: &AkDesignDocument,
    view: &ResolvedView,
    (x, y): (u32, u32),
    alpha: f32,
    label: &str,
) {
    let png = pixel_at(&render_png(doc, view), x, y);
    assert!(close_to(png[3], alpha), "png {label}: {png:?} != {alpha}");
    let svg = render_svg(doc, view);
    let px = pixel_at(&render_svg_to_rgba(&svg), x, y);
    assert!(close_to(px[3], alpha), "svg {label}: {px:?} != {alpha}");
}

fn assert_resolved_alpha(doc: &AkDesignDocument, at: (u32, u32), alpha: f32, label: &str) {
    let view = resolve(doc).expect("resolve view");
    assert_alpha(doc, &view, at, alpha, label);
}

fn ignored_opacity(view: &ResolvedView) -> Vec<&CapabilityDiagnostic> {
    let diagnostics = view.diagnostics.iter();
    diagnostics.filter(|d| d.code == IGNORED_OPACITY).collect()
}

#[test]
fn variable_alpha_replaces_paint_opacity_on_token_paints() {
    for (opacity, token, alpha) in CASES {
        let label = format!("{token} at opacity {opacity}");
        let paint = token_paint(token, opacity);
        let fill = scene(vec![filled("n", paint.clone())]);
        assert_resolved_alpha(&fill, FILL_PX, alpha, &format!("fill {label}"));
        let line = scene(vec![stroked("n", paint)]);
        assert_resolved_alpha(&line, STROKE_PX, alpha, &format!("stroke {label}"));
    }
}

#[test]
fn variable_alpha_replaces_paint_opacity_on_text_fill() {
    let mut text = make_node("t", NodeKind::Text, 0.0, 0.0, 100.0, 60.0);
    text.text = Some(TextData {
        content: "HI".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Bold".to_owned(),
                weight: 700,
                italic: false,
            },
            font_size: 40.0,
            ..TextStyle::default()
        },
        ..TextData::default()
    });
    text.fills = vec![token_paint("theme.a60", 0.0)];
    let doc = scene(vec![text]);
    let view = resolve(&doc).expect("resolve view");

    let image = render_png(&doc, &view);
    let peak = image.pixels.iter().skip(3).step_by(4).max().copied();
    assert!(peak.is_some_and(|a| close_to(a, 0.6)), "{peak:?}");
    let svg = render_svg(&doc, &view);
    assert!(svg.contains("<text "), "{svg}");
    assert!(svg.contains("fill-opacity=\"0.6\""), "{svg}");
}

#[test]
fn variable_alpha_wins_for_binding_only_paints() {
    for (opacity, token, alpha) in CASES {
        let literal = literal_paint(0.8, opacity);
        for key in ["fill", "fills[0].color"] {
            let doc = scene(vec![bound(filled("n", literal.clone()), key, token)]);
            assert_resolved_alpha(&doc, FILL_PX, alpha, &format!("{key} {opacity}"));
        }
        for key in ["stroke", "strokes[0].color"] {
            let doc = scene(vec![bound(stroked("n", literal.clone()), key, token)]);
            assert_resolved_alpha(&doc, STROKE_PX, alpha, &format!("{key} {opacity}"));
        }
    }
}

#[test]
fn variable_alpha_wins_for_shared_paint_styles() {
    for (opacity, token, alpha) in CASES {
        let base = literal_paint(1.0, 1.0);
        for (node, slot, at) in [
            (filled("n", base.clone()), "fill", FILL_PX),
            (stroked("n", base.clone()), "stroke", STROKE_PX),
        ] {
            let doc = scene(vec![styled(node, slot)]);
            let doc = with_tinted_style(doc, token_paint(token, opacity));
            assert_resolved_alpha(&doc, at, alpha, &format!("{slot} style {opacity}"));
        }
    }

    let doc = scene(vec![styled(filled("n", literal_paint(1.0, 1.0)), "fill")]);
    let doc = with_tinted_style(doc, literal_paint(0.8, 0.5));
    assert_resolved_alpha(&doc, FILL_PX, 0.4, "literal style");
}

#[test]
fn unresolved_paints_keep_literal_alpha_times_opacity() {
    let unbound = ResolvedView::default();
    for paint in [literal_paint(0.8, 0.5), token_paint("theme.a60", 0.5)] {
        let doc = scene(vec![filled("n", paint.clone())]);
        assert_alpha(&doc, &unbound, FILL_PX, 0.4, "fill without bindings");
        let doc = scene(vec![stroked("n", paint)]);
        assert_alpha(&doc, &unbound, STROKE_PX, 0.4, "stroke without bindings");
    }
    let doc = scene(vec![filled("n", literal_paint(0.8, 0.5))]);
    assert_resolved_alpha(&doc, FILL_PX, 0.4, "literal in a resolved view");
}

#[test]
fn unknown_color_variable_is_a_validation_error() {
    let paint = token_paint("theme.missing", 0.5);
    for node in [filled("n", paint.clone()), stroked("n", paint)] {
        let result = resolve(&scene(vec![node]));
        assert!(
            matches!(result, Err(DesignError::Validation(_))),
            "{result:?}"
        );
    }
}

#[test]
fn materialize_node_bindings_keeps_paint_opacity() {
    let mut own = filled("own", token_paint("theme.a60", 0.5));
    own.strokes = vec![stroke(literal_paint(0.8, 0.0), StrokeAlign::Inside, 2.0)];
    let own = bound(own, "stroke", "theme.a60");
    let shared = styled(filled("shared", literal_paint(1.0, 1.0)), "fill");
    let doc = with_tinted_style(scene(vec![own, shared]), token_paint("theme.a60", 0.5));
    let view = resolve(&doc).expect("resolve view");
    let materialize = |id: &str| {
        let occ = view
            .instances
            .iter()
            .find(|(_, inst)| inst.source_node_id.as_str() == id)
            .map(|(occ, _)| occ.clone())
            .unwrap_or_else(|| OccurrenceId::new(id));
        let node = &doc.nodes[&NodeId::new(id)];
        materialize_node_bindings(node, &occ, Some(&node.id), &view).into_owned()
    };
    let assert_paint = |paint: &Paint, opacity: f32| {
        assert_eq!(paint.opacity, opacity);
        let PaintKind::Solid { color, .. } = &paint.kind else {
            panic!("not solid: {paint:?}");
        };
        assert_eq!(*color, ColorRgba::new(0.0, 0.0, 1.0, 0.6));
    };
    let own = materialize("own");
    assert_paint(&own.fills[0], 0.5);
    assert_paint(&own.strokes[0].paint, 0.0);
    assert_paint(&materialize("shared").fills[0], 0.5);
}

#[test]
fn ignored_opacity_is_reported_once_per_view() {
    let mut both = stroked("b-both", token_paint("theme.a60", 0.5));
    both.fills = vec![literal_paint(1.0, 0.3)];
    let mut hidden = filled("e-hidden", token_paint("theme.a60", 0.5));
    hidden.fills[0].visible = false;
    let instance = |id: &str| {
        let mut node = make_node(id, NodeKind::Instance, 0.0, 0.0, 100.0, 100.0);
        node.component_id = Some(NodeId::new("comp"));
        node
    };
    let doc = scene(vec![
        filled("a-fill", token_paint("theme.a60", 0.5)),
        bound(both, "fill", "theme.a100"),
        filled("c-full", token_paint("theme.a60", 1.0)),
        filled("d-literal", literal_paint(0.8, 0.5)),
        hidden,
        styled(filled("f-style", literal_paint(1.0, 1.0)), "fill"),
        instance("inst-1"),
        instance("inst-2"),
    ]);
    let mut doc = with_tinted_style(doc, token_paint("theme.a60", 0.0));
    let mut component = make_node("comp", NodeKind::Component, 0.0, 0.0, 100.0, 100.0);
    let mut child = filled("child", token_paint("theme.a60", 0.4));
    child.parent = Some(component.id.clone());
    component.children = vec![child.id.clone()];
    doc.nodes.insert(child.id.clone(), child);
    doc.nodes.insert(component.id.clone(), component);

    let view = resolve(&doc).expect("resolve view");
    let found = ignored_opacity(&view);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].node_id, None);
    let message = &found[0].message;
    assert!(message.contains("5 paint(s) in 4 node(s)"), "{message}");
    assert!(
        message.ends_with("a-fill, b-both, child, f-style"),
        "{message}"
    );
}

#[test]
fn ignored_opacity_caps_samples_and_stays_silent_at_full_opacity() {
    let nodes = |opacity: f32| -> Vec<NodeRecord> {
        (0..7)
            .map(|i| filled(&format!("n{i}"), token_paint("theme.a60", opacity)))
            .collect()
    };
    let view = resolve(&scene(nodes(0.5))).expect("resolve view");
    let found = ignored_opacity(&view);
    assert_eq!(found.len(), 1, "{found:?}");
    let message = &found[0].message;
    assert!(message.contains("7 paint(s) in 7 node(s)"), "{message}");
    assert!(message.ends_with(" n0, n1, n2, n3, n4"), "{message}");

    let view = resolve(&scene(nodes(1.0))).expect("resolve view");
    assert!(ignored_opacity(&view).is_empty());
}

#[test]
fn fig_export_keeps_paint_opacity_and_omits_the_diagnostic() {
    let source = r##"design "D" version=1 {
  tokens "T" modes=[light, dark] {
    color ink = #ff000099 dark=#00ff0099
  }
  artboard "S" id="s" w=100 h=100 {
    rect "R" id="r" w=80 h=40 {
      fill $ink opacity=0.6
    }
  }
}
"##;
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("doc.akdesign"), source).expect("write source");
    let artifact = DesignEngine::new(dir.path())
        .expect("engine")
        .compile_to_fig("doc.akdesign", None, None)
        .expect("compile fig");
    let bytes = std::fs::read(dir.path().join(artifact.path)).expect("read artifact");
    let (doc, _assets) = import_fig(&bytes).expect("import fig");

    let node = doc.nodes.values().find(|n| n.name == "R").expect("rect R");
    assert_eq!(node.fills.len(), 1);
    assert!((node.fills[0].opacity - 0.6).abs() < 1e-6, "{node:?}");
    let view = resolve(&doc).expect("resolve imported view");
    assert_eq!(ignored_opacity(&view).len(), 1, "{:?}", view.diagnostics);
    let exported = serde_json::to_string(&doc).expect("serialize document");
    assert!(!exported.contains(IGNORED_OPACITY));
}

/// Network over (10,90), (50,10), (90,90) with one region looping through every segment.
fn network_blob(segments: &[(u32, u32)]) -> Vec<u8> {
    let count = segments.len() as u32;
    let mut words = vec![3, count, 1];
    for (x, y) in [(10.0_f32, 90.0_f32), (50.0, 10.0), (90.0, 90.0)] {
        words.extend([0, x.to_bits(), y.to_bits()]);
    }
    for &(start, end) in segments {
        words.extend([0, start, 0, 0, end, 0, 0]);
    }
    words.extend([1, 1, count]);
    words.extend(0..count);
    words.into_iter().flat_map(u32::to_le_bytes).collect()
}

fn vector(data: VectorData, stroke: Stroke) -> NodeRecord {
    let mut node = make_node("vec", NodeKind::Vector, 0.0, 0.0, 100.0, 100.0);
    node.vector = Some(data);
    node.strokes = vec![stroke];
    node
}

#[test]
fn open_network_region_is_not_closed_when_stroked() {
    let chevron = [(0, 1), (1, 2)];
    let triangle = [(0, 1), (1, 2), (2, 0)];
    for (segments, closed) in [(&chevron[..], false), (&triangle[..], true)] {
        let (_, paths) =
            decode_vector_network_blob(&network_blob(segments), 1.0, 1.0).expect("decode network");
        assert_eq!(paths.len(), 1, "{paths:?}");
        assert_eq!(paths[0].contains('Z'), closed, "{paths:?}");

        let data = VectorData {
            path_commands: paths,
            ..VectorData::default()
        };
        let line = stroke(literal_paint(1.0, 1.0), StrokeAlign::Center, 6.0);
        let doc = scene(vec![vector(data, line)]);
        let image = render_png(&doc, &ResolvedView::default());
        assert_eq!(pixel_at(&image, 30, 50)[3], 255, "drawn edge");
        let closing_edge = pixel_at(&image, 50, 90)[3];
        assert_eq!(closing_edge, if closed { 255 } else { 0 }, "closing edge");

        // Alignment has no meaning on an open path, so Inside must keep the full centred width.
        let mut inside = doc.clone();
        let node = inside.nodes.get_mut(&NodeId::new("vec")).expect("vector");
        node.strokes[0].align = StrokeAlign::Inside;
        let same = render_png(&inside, &ResolvedView::default()).pixels == image.pixels;
        assert_eq!(same, !closed, "inside equals centred only when open");
    }
}

#[test]
fn baked_vector_stroke_respects_alignment_only_when_closed() {
    const OPEN: &str = "M 20 20 L 80 20 L 80 80 L 20 80";
    let closed = format!("{OPEN} Z");
    // The baked outline covers 10..90, so any missing or extra clip shows up.
    let render = |path: &str, align: StrokeAlign| {
        let data = VectorData {
            path_commands: vec![path.to_owned()],
            baked_stroke_paths: vec!["M 10 10 L 90 10 L 90 90 L 10 90 Z".to_owned()],
            ..VectorData::default()
        };
        let line = stroke(literal_paint(1.0, 1.0), align, 10.0);
        let doc = scene(vec![vector(data, line)]);
        render_png(&doc, &ResolvedView::default())
    };
    let within = |v: u32, lo: u32, hi: u32| (lo..hi).contains(&v);
    let check = |image: &RgbaImage, label: &str, painted: &dyn Fn(bool, bool) -> bool| {
        for y in 0..100 {
            for x in 0..100 {
                let baked = within(x, 10, 90) && within(y, 10, 90);
                let shape = within(x, 20, 80) && within(y, 20, 80);
                let want = if painted(baked, shape) { 255 } else { 0 };
                assert_eq!(pixel_at(image, x, y)[3], want, "{label} at {x},{y}");
            }
        }
    };
    let inside = render(&closed, StrokeAlign::Inside);
    check(&inside, "inside", &|_, shape| shape);
    let outside = render(&closed, StrokeAlign::Outside);
    check(&outside, "outside", &|baked, shape| baked && !shape);
    let open = render(OPEN, StrokeAlign::Inside);
    check(&open, "open", &|_, shape| shape);
}
