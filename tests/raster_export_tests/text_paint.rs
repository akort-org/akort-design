//! Text paint precedence across raster, SVG export and document validation.

use std::collections::BTreeMap;

use akort_design::assets::{ValidationMode, check_document, validate_document};
use akort_design::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, FontSpec, GradientStop, LintSeverity,
    NodeId, NodeKind, NodeRecord, PageMeta, Paint, PaintKind, ResolvedView, RgbaImage, SharedStyle,
    SharedStyleKind, TextData, TextRun, TextStyle, Transform2D, VariableCollection, VariableDef,
    VariableMode, VariableType, VariableValue,
};
use akort_design::limits::DesignLimits;
use akort_design::raster::{
    RasterOptions, RasterOutput, Rasterizer, RequestMemoryBudget, SvgExportOutput,
    export_svg_with_budget,
};
use akort_design::scene::expand_scene;
use akort_design::text_icons::CosmicTextShaper;
use akort_design::variables::resolve_view_bindings;

use crate::common::{MockAssets, MockIcons, make_node, solid_paint};

const RED: ColorRgba = rgba(1.0, 0.0, 0.0);
const GREEN: ColorRgba = rgba(0.0, 1.0, 0.0);
const BLUE: ColorRgba = rgba(0.0, 0.0, 1.0);

const fn rgba(r: f32, g: f32, b: f32) -> ColorRgba {
    ColorRgba { r, g, b, a: 1.0 }
}

fn solid(color: ColorRgba) -> Paint {
    solid_paint(color.r, color.g, color.b, color.a)
}

fn token_paint(token: &str) -> Paint {
    Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::default(),
            token_ref: Some(token.to_owned()),
        },
        ..Paint::default()
    }
}

fn gradient_stops() -> Vec<GradientStop> {
    [(0.0, RED), (1.0, BLUE)]
        .into_iter()
        .map(|(position, color)| GradientStop {
            position,
            color,
            token_ref: None,
        })
        .collect()
}

fn style(color: Option<ColorRgba>, token: Option<&str>) -> TextStyle {
    TextStyle {
        font: FontSpec {
            family: "Inter".to_owned(),
            style: "Bold".to_owned(),
            weight: 700,
            italic: false,
        },
        font_size: 40.0,
        color,
        color_token: token.map(str::to_owned),
        ..TextStyle::default()
    }
}

fn label(color: Option<ColorRgba>, token: Option<&str>, fills: Vec<Paint>) -> NodeRecord {
    let mut node = make_node("label", NodeKind::Text, 0.0, 0.0, 160.0, 60.0);
    node.text = Some(TextData {
        content: "HI HI".to_owned(),
        default_style: style(color, token),
        ..TextData::default()
    });
    if let Some(token) = token {
        node.variable_bindings
            .fields
            .insert("text.color".to_owned(), token.to_owned());
    }
    node.fills = fills;
    node
}

fn with_fill_style(mut node: NodeRecord, style_ref: &str) -> NodeRecord {
    node.style_refs
        .insert("fill".to_owned(), style_ref.to_owned());
    node
}

fn color_var(name: &str, color: ColorRgba) -> (String, VariableDef) {
    let def = VariableDef {
        name: name.to_owned(),
        var_type: VariableType::Color,
        values_by_mode: BTreeMap::from([("default".to_owned(), VariableValue::Color(color))]),
        description: None,
        semantic: None,
        usage: None,
    };
    (name.to_owned(), def)
}

/// One page holding `node`, tokens `brand` (green) and `accent` (red), and fill style `brand-paint` (blue).
fn doc_with(node: NodeRecord) -> AkDesignDocument {
    let mut doc = AkDesignDocument {
        name: "TextPaint".to_owned(),
        version: 1,
        ..AkDesignDocument::default()
    };
    doc.collections.insert(
        "theme".to_owned(),
        VariableCollection {
            name: "theme".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "default".to_owned(),
                name: "Default".to_owned(),
            }],
            variables: BTreeMap::from([color_var("brand", GREEN), color_var("accent", RED)]),
        },
    );
    doc.styles.insert(
        "brand-paint".to_owned(),
        SharedStyle {
            name: "Brand Paint".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![solid(BLUE)],
            ..SharedStyle::default()
        },
    );
    doc.pages.push(PageMeta {
        id: NodeId::new("page-1"),
        name: "Page 1".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![node.id.clone()],
    });
    doc.nodes.insert(node.id.clone(), node);
    doc
}

fn render_with(doc: &AkDesignDocument, resolved: &ResolvedView) -> (RasterOutput, SvgExportOutput) {
    let shaper = CosmicTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let target = NodeId::new("label");
    let png = Rasterizer::new_with_cosmic_shaper(doc, resolved, &assets, &shaper, &icons)
        .render_node(&target, &RasterOptions::default())
        .expect("render text png");
    let budget = RequestMemoryBudget::default();
    let svg = export_svg_with_budget(doc, &target, resolved, &assets, &shaper, &icons, &budget)
        .expect("export text svg");
    (png, svg)
}

fn render(node: NodeRecord) -> (RasterOutput, SvgExportOutput) {
    let doc = doc_with(node);
    let instances = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene");
    let (tokens, bindings) =
        resolve_view_bindings(&doc, &instances, None).expect("resolve bindings");
    let resolved = ResolvedView {
        active_modes: tokens.active_modes.clone(),
        tokens,
        bindings,
        instances,
        ..ResolvedView::default()
    };
    render_with(&doc, &resolved)
}

/// Fully covered glyph pixels within 3/255 of `rgb`.
fn count_pixels(image: &RgbaImage, rgb: [u8; 3]) -> usize {
    image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[3] == 255 && (0..3).all(|i| px[i].abs_diff(rgb[i]) <= 3))
        .count()
}

fn painted_pixels(image: &RgbaImage) -> usize {
    image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[3] > 0)
        .count()
}

fn text_elements(svg: &str) -> usize {
    svg.matches("<text ").count()
}

fn has_code(diagnostics: &[CapabilityDiagnostic], code: &str) -> bool {
    diagnostics.iter().any(|diag| diag.code == code)
}

#[test]
fn color_token_fill_token_and_matching_pair_render_identically() {
    let mut bound = label(None, None, Vec::new());
    bound
        .variable_bindings
        .fields
        .insert("fill".to_owned(), "theme.brand".to_owned());

    let (color_png, color_svg) = render(label(None, Some("theme.brand"), Vec::new()));
    assert!(count_pixels(&color_png.image, [0, 255, 0]) > 50);
    assert!(color_svg.svg.contains("fill=\"#00ff00\""));

    for node in [
        label(None, None, vec![token_paint("theme.brand")]),
        label(None, Some("theme.brand"), vec![token_paint("theme.brand")]),
        bound,
    ] {
        let (png, svg) = render(node);
        assert_eq!(png.png_sha256, color_png.png_sha256);
        assert_eq!(svg.svg, color_svg.svg);
    }
}

#[test]
fn color_token_resolves_from_the_token_table_without_bindings() {
    for token in ["brand", "$theme.brand", "theme/brand"] {
        let doc = doc_with(label(None, Some(token), Vec::new()));
        let mut resolved = ResolvedView::default();
        resolved
            .tokens
            .values
            .insert("theme.brand".to_owned(), VariableValue::Color(GREEN));
        let (png, svg) = render_with(&doc, &resolved);
        assert!(count_pixels(&png.image, [0, 255, 0]) > 50, "{token}");
        assert!(svg.svg.contains("fill=\"#00ff00\""), "{token}");
        assert!(!has_code(&png.diagnostics, "UnresolvedTextColorToken"));
    }
}

#[test]
fn unresolved_color_token_paints_black_with_a_diagnostic() {
    let doc = doc_with(label(None, Some("theme.brand"), Vec::new()));
    let (png, svg) = render_with(&doc, &ResolvedView::default());
    assert!(count_pixels(&png.image, [0, 0, 0]) > 50);
    assert!(svg.svg.contains("fill=\"#000000\""));
    assert!(has_code(&png.diagnostics, "UnresolvedTextColorToken"));
    assert!(has_code(&svg.diagnostics, "UnresolvedTextColorToken"));
}

#[test]
fn fills_beat_a_differing_color_in_shaped_text() {
    let (png, svg) = render(label(Some(RED), None, vec![solid(BLUE)]));
    assert!(count_pixels(&png.image, [0, 0, 255]) > 50);
    assert_eq!(count_pixels(&png.image, [255, 0, 0]), 0);
    assert!(svg.svg.contains("fill=\"#0000ff\""));
    assert!(!svg.svg.contains("#ff0000"));
}

#[test]
fn multi_fill_text_composites_every_layer() {
    let top = Paint {
        opacity: 0.5,
        ..solid(BLUE)
    };
    let (png, svg) = render(label(None, None, vec![solid(RED), top]));
    assert!(count_pixels(&png.image, [128, 0, 128]) > 50);
    assert_eq!(text_elements(&svg.svg), 2);
    let bottom_at = svg.svg.find("fill=\"#ff0000\"").expect("red layer");
    let top_at = svg
        .svg
        .find("fill=\"#0000ff\" fill-opacity=\"0.5\"")
        .expect("translucent blue layer");
    assert!(bottom_at < top_at);
}

#[test]
fn all_invisible_fills_hide_text_instead_of_falling_back() {
    let hidden = Paint {
        visible: false,
        ..solid(BLUE)
    };
    let transparent = Paint {
        opacity: 0.0,
        ..solid(GREEN)
    };
    let (png, svg) = render(label(Some(RED), None, vec![hidden, transparent]));
    assert_eq!(painted_pixels(&png.image), 0);
    assert_eq!(text_elements(&svg.svg), 0);
}

#[test]
fn span_matching_the_default_color_inherits_the_node_paint() {
    let mut node = label(Some(RED), None, vec![solid(BLUE)]);
    let text = node.text.as_mut().expect("text payload");
    text.runs = vec![
        TextRun {
            start: 0,
            end: 2,
            style: style(Some(RED), None),
        },
        TextRun {
            start: 3,
            end: 5,
            style: style(Some(GREEN), None),
        },
    ];
    let (png, svg) = render(node.clone());
    assert!(count_pixels(&png.image, [0, 0, 255]) > 25);
    assert!(count_pixels(&png.image, [0, 255, 0]) > 25);
    assert_eq!(count_pixels(&png.image, [255, 0, 0]), 0);
    assert!(svg.svg.contains("fill=\"#0000ff\""));
    assert!(svg.svg.contains("fill=\"#00ff00\""));
    assert!(!svg.svg.contains("#ff0000"));

    // A recoloured span keeps its own single paint when the node has several layers.
    node.fills = vec![solid(RED), solid(BLUE)];
    let (png, svg) = render(node);
    assert!(count_pixels(&png.image, [0, 255, 0]) > 25);
    assert_eq!(svg.svg.matches("fill=\"#00ff00\"").count(), 1);
    assert_eq!(svg.svg.matches("fill=\"none\"").count(), 1);
}

#[test]
fn angular_gradient_text_is_clipped_to_glyphs_in_svg() {
    let gradient = Paint {
        kind: PaintKind::GradientAngular {
            stops: gradient_stops(),
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
        ..Paint::default()
    };
    let (png, svg) = render(label(None, None, vec![gradient]));
    assert!(painted_pixels(&png.image) > 50);
    assert_eq!(count_pixels(&png.image, [0, 0, 0]), 0);
    let parsed = roxmltree::Document::parse(&svg.svg).expect("valid SVG XML");
    assert!(parsed.descendants().any(|clip| {
        clip.has_tag_name("clipPath") && clip.children().any(|child| child.has_tag_name("text"))
    }));
    assert!(!has_code(&svg.diagnostics, "UnsupportedPaintDiagnostic"));
}

fn paint_conflicts(doc: &AkDesignDocument, mode: ValidationMode) -> Vec<String> {
    validate_document(doc, mode, &DesignLimits::default())
        .expect("structurally valid document")
        .into_iter()
        .filter(|issue| issue.rule == "text-paint-conflict")
        .map(|issue| {
            assert_eq!(issue.severity, LintSeverity::Error);
            assert_eq!(issue.node_id.as_deref(), Some("label"));
            issue.message
        })
        .collect()
}

#[test]
fn conflicting_fill_and_color_fail_validation() {
    let gradient = Paint {
        kind: PaintKind::GradientLinear {
            stops: gradient_stops(),
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
        ..Paint::default()
    };
    let cases = [
        (
            label(Some(RED), None, vec![solid(BLUE)]),
            "`fill=#0000ff` vs `color=#ff0000`",
        ),
        (
            label(None, Some("theme.accent"), vec![token_paint("theme.brand")]),
            "`fill=$theme.brand` vs `color=$theme.accent`",
        ),
        (
            with_fill_style(label(Some(RED), None, Vec::new()), "brand-paint"),
            "`fill=@brand-paint` (#0000ff) vs `color=#ff0000`",
        ),
        (
            label(Some(RED), None, vec![gradient]),
            "`fill=linear gradient` vs `color=#ff0000`",
        ),
    ];
    for (node, expected) in cases {
        let doc = doc_with(node);
        for mode in [
            ValidationMode::StrictAuthoring,
            ValidationMode::LosslessImport,
        ] {
            let conflicts = paint_conflicts(&doc, mode);
            assert_eq!(conflicts.len(), 1, "{expected}");
            assert!(conflicts[0].contains(expected), "{}", conflicts[0]);
            let err = check_document(&doc, mode, &DesignLimits::default())
                .expect_err("conflicting text paint must fail the check");
            assert!(err.to_string().contains(expected), "{err}");
        }
    }
}

#[test]
fn matching_fill_and_color_pass_validation() {
    for node in [
        label(Some(RED), None, vec![solid(RED)]),
        label(None, Some("brand"), vec![token_paint("theme.brand")]),
        with_fill_style(label(Some(BLUE), None, Vec::new()), "brand-paint"),
        with_fill_style(label(None, None, Vec::new()), "brand-paint"),
        label(Some(RED), None, Vec::new()),
    ] {
        let doc = doc_with(node);
        assert!(paint_conflicts(&doc, ValidationMode::StrictAuthoring).is_empty());
        check_document(
            &doc,
            ValidationMode::LosslessImport,
            &DesignLimits::default(),
        )
        .expect("matching text paint must pass the check");
    }
}
