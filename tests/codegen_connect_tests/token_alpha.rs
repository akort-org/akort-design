//! A faded token in the code of each framework.

use std::collections::BTreeMap;

use akort_design::codegen::{DesignContextOutput, get_design_context};
use akort_design::ir::{
    AkDesignDocument, ColorRgba, NodeId, NodeKind, NodeRecord, OccurrenceId, Paint, PaintKind,
    ResolvedStyleSnapshot, ResolvedTokenValue, ResolvedView, SharedStyle, SharedStyleKind, Stroke,
    TextData, VariableValue,
};
use akort_design::variables::resolve_document_bindings;

const FRAMEWORKS: [&str; 4] = ["gpui", "react", "swiftui", "compose"];

fn solid(token: &str) -> Paint {
    Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::default(),
            token_ref: Some(token.to_owned()),
        },
        ..Paint::default()
    }
}

fn frame() -> NodeRecord {
    NodeRecord {
        id: NodeId::new("box"),
        kind: NodeKind::Frame,
        name: "Box".to_owned(),
        width: 10.0,
        height: 10.0,
        ..NodeRecord::default()
    }
}

fn document(nodes: Vec<NodeRecord>) -> AkDesignDocument {
    let nodes = nodes.into_iter().map(|node| (node.id.clone(), node));
    AkDesignDocument {
        nodes: nodes.collect(),
        ..AkDesignDocument::default()
    }
}

fn view(brand: ColorRgba) -> ResolvedView {
    let mut view = ResolvedView::default();
    let values = &mut view.tokens.values;
    values.insert("t.brand".to_owned(), VariableValue::Color(brand));
    view
}

fn emitted(doc: &AkDesignDocument, view: &ResolvedView, framework: &str) -> DesignContextOutput {
    let out = get_design_context(doc, view, "box", Some(framework), None).expect("design context");
    assert!(!out.code.contains("%}"), "{}", out.code);
    out
}

#[track_caller]
fn assert_code(doc: &AkDesignDocument, view: &ResolvedView, expected: [&[&str]; 4]) {
    for (framework, parts) in FRAMEWORKS.into_iter().zip(expected) {
        let out = emitted(doc, view, framework);
        for part in parts {
            assert!(out.code.contains(part), "`{part}` in {}", out.code);
        }
        assert_eq!(out.diagnostics, Vec::<String>::new(), "{framework}");
    }
}

#[test]
fn each_framework_fades_a_fill_and_a_stroke() {
    let mut node = frame();
    node.fills = vec![solid("t.brand{20%}")];
    node.strokes = vec![Stroke {
        paint: solid("t.brand{12.5%}"),
        weight: 1.0,
        ..Stroke::default()
    }];
    assert_code(
        &document(vec![node]),
        &view(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
        [
            &[
                ".bg(gpui::Hsla::from(gpui::rgb(theme::T_BRAND)).opacity(0.2))",
                ".border_color(gpui::Hsla::from(gpui::rgb(theme::T_BRAND)).opacity(0.125))",
            ],
            &["brand)]/20", "brand)]/[12.5%]"],
            &[
                ".background(DesignTokens.tBrand.opacity(0.2))",
                ".stroke(DesignTokens.tBrand.opacity(0.125), lineWidth: 1)",
            ],
            &[
                "DesignTokens.tBrand.copy(alpha = DesignTokens.tBrand.alpha * 0.2f)",
                "DesignTokens.tBrand.copy(alpha = DesignTokens.tBrand.alpha * 0.125f)",
            ],
        ],
    );
}

#[test]
fn each_framework_fades_a_text_and_a_translucent_token() {
    let mut node = frame();
    node.kind = NodeKind::Text;
    let mut text = TextData {
        content: "Hi".to_owned(),
        ..TextData::default()
    };
    text.default_style.color_token = Some("t.brand{100%}".to_owned());
    node.text = Some(text);
    assert_code(
        &document(vec![node]),
        &view(ColorRgba::new(1.0, 0.0, 0.0, 0.5)),
        [
            &[".text_color(gpui::Hsla::from(gpui::rgba(theme::T_BRAND)).opacity(1.0))"],
            &["text-[var(--color-t-brand)]/100"],
            &[".foregroundStyle(DesignTokens.tBrand.opacity(1.0))"],
            &["color = DesignTokens.tBrand.copy(alpha = DesignTokens.tBrand.alpha * 1.0f)"],
        ],
    );
}

#[test]
fn the_token_table_lists_the_plain_colour_of_the_occurrence() {
    let mut node = frame();
    node.fills = vec![solid("t.brand{50%}")];
    let doc = document(vec![node]);
    let mut view = view(ColorRgba::new(1.0, 0.0, 0.0, 1.0));
    // A pinned mode gives this node a translucent blue, which its property holds faded.
    let painted = VariableValue::Color(ColorRgba::new(0.0, 0.0, 1.0, 0.25));
    let values = BTreeMap::from([("fills[0].color".to_owned(), painted)]);
    let occurrence = OccurrenceId::new("box");
    view.bindings.node_values.insert(occurrence, values);
    let out = emitted(&doc, &view, "gpui");
    assert!(
        out.code
            .contains("gpui::Hsla::from(gpui::rgba(theme::T_BRAND)).opacity(0.5)")
    );
    let blue = VariableValue::Color(ColorRgba::new(0.0, 0.0, 1.0, 0.5));
    let expected = BTreeMap::from([("t.brand".to_owned(), ResolvedTokenValue::from(&blue))]);
    assert_eq!(out.resolved_tokens, expected);
}

/// A box that takes the lowest paint of a shared style, and a text that takes the top one.
fn styled_document() -> AkDesignDocument {
    let style = SharedStyle {
        name: "soft".to_owned(),
        kind: SharedStyleKind::Paint,
        paints: vec![solid("t.brand{20%}"), solid("t.brand{60%}")],
        ..SharedStyle::default()
    };
    let mut parent = frame();
    let soft = "soft".to_owned();
    parent.style_refs.insert("fill".to_owned(), soft.clone());
    parent.children = vec![NodeId::new("label")];
    let mut label = frame();
    label.id = NodeId::new("label");
    label.parent = Some(parent.id.clone());
    label.kind = NodeKind::Text;
    label.text = Some(TextData::default());
    label.style_refs.insert("fill".to_owned(), soft);
    let mut doc = document(vec![parent, label]);
    doc.styles.insert("soft".to_owned(), style);
    doc
}

fn assert_styled(doc: &AkDesignDocument, view: &ResolvedView) {
    for framework in FRAMEWORKS {
        let out = emitted(doc, view, framework);
        let parts = match framework {
            "react" => ["brand)]/20", "brand)]/60"],
            "compose" => ["alpha * 0.2f", "alpha * 0.6f"],
            _ => [".opacity(0.2)", ".opacity(0.6)"],
        };
        for part in parts {
            assert!(out.code.contains(part), "`{part}` in {}", out.code);
        }
        let red = VariableValue::Color(ColorRgba::new(1.0, 0.0, 0.0, 1.0));
        let expected = BTreeMap::from([("t.brand".to_owned(), ResolvedTokenValue::from(&red))]);
        assert_eq!(out.resolved_tokens, expected, "{framework}");
    }
}

#[test]
fn two_alphas_of_one_token_in_a_style_do_not_mix() {
    let red = ColorRgba::new(1.0, 0.0, 0.0, 1.0);
    let doc = styled_document();
    let mut view = view(red);
    let mut snapshot = ResolvedStyleSnapshot {
        style_name: "soft".to_owned(),
        style_kind: "paint".to_owned(),
        paints: doc.styles["soft"].paints.clone(),
        ..ResolvedStyleSnapshot::default()
    };
    let tokens = &mut snapshot.resolved_tokens;
    tokens.insert("t.brand".to_owned(), VariableValue::Color(red));
    for occurrence in ["box", "label"] {
        let styles = BTreeMap::from([("fill".to_owned(), snapshot.clone())]);
        let occurrence = OccurrenceId::new(occurrence);
        view.bindings.resolved_styles.insert(occurrence, styles);
    }
    assert_styled(&doc, &view);
}

#[test]
fn two_alphas_of_one_token_in_a_style_resolve_and_do_not_mix() {
    let mut doc = styled_document();
    let source = r##"{"t": {"name": "t", "default_mode": "m", "modes": [{"id": "m", "name": "m"}],
        "variables": {"brand": {"name": "brand", "var_type": "Color", "description": null,
        "values_by_mode": {"m": {"Color": {"r": 1.0, "g": 0.0, "b": 0.0, "a": 1.0}}}}}}}"##;
    doc.collections = serde_json::from_str(source).unwrap();
    let (tokens, bindings) = resolve_document_bindings(&doc, None).expect("resolve");
    let view = ResolvedView {
        tokens,
        bindings,
        ..ResolvedView::default()
    };
    assert_styled(&doc, &view);
}

#[test]
fn a_reference_that_leads_nowhere_is_reported() {
    // Two alphas are malformed; other braces belong to the name, which no variable has.
    for (reference, reason) in [
        ("t.brand{20%}{10%}", "malformed alpha"),
        ("t.brand{20}", "t.brand{20}"),
    ] {
        let mut node = frame();
        node.fills = vec![solid(reference)];
        let doc = document(vec![node]);
        for framework in FRAMEWORKS {
            let out = emitted(&doc, &view(ColorRgba::default()), framework);
            assert!(!out.code.contains("{20"), "{}", out.code);
            let reported = out.diagnostics.iter().any(|line| line.contains(reason));
            assert!(reported, "{reference}: {:?}", out.diagnostics);
        }
    }
}
