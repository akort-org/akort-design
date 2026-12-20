#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use akort_design::codegen::{
    TargetFramework, collect_subtree_code_connect, get_code_connect_map, get_code_connect_map_mcp,
    get_design_context, get_design_context_mcp, select_framework, validate_code_connect_source,
};
use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, AutoLayout, CodeConnectEntry, CodeConnectLabel, ColorRgba, CornerRadii,
    ExpandedInstance, FontSpec, LayoutBox, LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId,
    Padding, Paint, PaintKind, ResolvedStyleSnapshot, ResolvedView, SharedStyle, SharedStyleKind,
    SourceId, Stroke, TextData, TextStyle, VariableBindings, VariableCollection, VariableDef,
    VariableMode, VariableType, VariableValue,
};
use akort_design::variables::{TokenExportFormat, export_tokens, resolve_tokens};

fn build_card_fixture() -> (AkDesignDocument, ResolvedView) {
    let mut doc = AkDesignDocument::default();

    let title = NodeRecord {
        id: NodeId::new("card.title"),
        source_id: Some(SourceId::new_unchecked("card.title")),
        parent: Some(NodeId::new("card")),
        kind: NodeKind::Text,
        name: "Title".to_owned(),
        width: 288.0,
        height: 24.0,
        text: Some(TextData {
            content: "Hello World".to_owned(),
            default_style: TextStyle {
                font: FontSpec {
                    family: "Inter".to_owned(),
                    style: "SemiBold".to_owned(),
                    weight: 600,
                    italic: false,
                },
                font_size: 18.0,
                color: Some(ColorRgba::new(0.067, 0.094, 0.153, 1.0)),
                color_token: Some("$text-primary".to_owned()),
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    let card = NodeRecord {
        id: NodeId::new("card"),
        source_id: Some(SourceId::new_unchecked("card")),
        children: vec![NodeId::new("card.title")],
        kind: NodeKind::Frame,
        name: "Status Card".to_owned(),
        width: 320.0,
        height: 120.0,
        corner_radii: CornerRadii::uniform(8.0),
        fills: vec![Paint {
            kind: PaintKind::Solid {
                color: ColorRgba::from_hex("#123456").unwrap(),
                token_ref: Some("$bg-card".to_owned()),
            },
            ..Paint::default()
        }],
        strokes: vec![Stroke {
            paint: Paint {
                kind: PaintKind::Solid {
                    color: ColorRgba::from_hex("#654321").unwrap(),
                    token_ref: None,
                },
                ..Paint::default()
            },
            weight: 1.0,
            ..Stroke::default()
        }],
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 12.0,
            padding: Padding::uniform(16.0),
            ..AutoLayout::default()
        }),
        ..NodeRecord::default()
    };

    doc.nodes.insert(NodeId::new("card"), card.clone());
    doc.nodes.insert(NodeId::new("card.title"), title.clone());

    doc.code_connect.insert(
        "card".to_owned(),
        CodeConnectEntry {
            node_id: "card".to_owned(),
            source: "src/components/status_card.rs".to_owned(),
            component_name: "StatusCard".to_owned(),
            label: CodeConnectLabel::Gpui,
            prop_map: BTreeMap::from([("title".to_owned(), "card.title".to_owned())]),
        },
    );
    doc.code_connect.insert(
        "card.title".to_owned(),
        CodeConnectEntry {
            node_id: "card.title".to_owned(),
            source: "src/components/heading.tsx".to_owned(),
            component_name: "Heading".to_owned(),
            label: CodeConnectLabel::React,
            prop_map: BTreeMap::new(),
        },
    );

    let mut resolved = ResolvedView::default();
    resolved.tokens.values.insert(
        "$bg-card".to_owned(),
        VariableValue::Color(ColorRgba::from_hex("#123456").unwrap()),
    );
    resolved.tokens.values.insert(
        "$text-primary".to_owned(),
        VariableValue::Color(ColorRgba::from_hex("#111827").unwrap()),
    );

    let card_occ = OccurrenceId::new("card");
    let title_occ = OccurrenceId::new("card/title");
    resolved.instances.insert(
        card_occ.clone(),
        ExpandedInstance {
            occurrence_id: card_occ.clone(),
            source_node_id: NodeId::new("card"),
            component_id: None,
            parent: None,
            children: vec![title_occ.clone()],
            effective_node: card,
        },
    );
    resolved.instances.insert(
        title_occ.clone(),
        ExpandedInstance {
            occurrence_id: title_occ.clone(),
            source_node_id: NodeId::new("card.title"),
            component_id: None,
            parent: Some(card_occ.clone()),
            children: Vec::new(),
            effective_node: title,
        },
    );
    resolved.layout.insert(
        card_occ,
        LayoutBox {
            x: 10.0,
            y: 20.0,
            width: 320.0,
            height: 120.0,
            render_x: 10.0,
            render_y: 20.0,
            render_width: 320.0,
            render_height: 120.0,
        },
    );
    resolved.layout.insert(
        title_occ,
        LayoutBox {
            x: 26.0,
            y: 36.0,
            width: 288.0,
            height: 24.0,
            render_x: 26.0,
            render_y: 36.0,
            render_width: 288.0,
            render_height: 24.0,
        },
    );

    (doc, resolved)
}

#[test]
fn select_framework_honors_hints_and_languages() {
    assert_eq!(select_framework(Some("gpui"), None), TargetFramework::Gpui);
    assert_eq!(
        select_framework(Some("react-tailwind"), None),
        TargetFramework::ReactTailwind
    );
    assert_eq!(
        select_framework(Some("foo, tailwind"), None),
        TargetFramework::ReactTailwind
    );
    assert_eq!(
        select_framework(Some("swiftui"), Some("rust")),
        TargetFramework::SwiftUi
    );
    assert_eq!(
        select_framework(Some("compose"), None),
        TargetFramework::KotlinCompose
    );
    assert_eq!(
        select_framework(Some("kotlin-compose"), None),
        TargetFramework::KotlinCompose
    );
    assert_eq!(select_framework(None, Some("rust")), TargetFramework::Gpui);
    assert_eq!(
        select_framework(None, Some("typescript")),
        TargetFramework::ReactTailwind
    );
    assert_eq!(
        select_framework(None, Some("tsx")),
        TargetFramework::ReactTailwind
    );
    assert_eq!(
        select_framework(None, Some("javascript")),
        TargetFramework::ReactTailwind
    );
    assert_eq!(
        select_framework(None, Some("swift")),
        TargetFramework::SwiftUi
    );
    assert_eq!(
        select_framework(None, Some("kotlin")),
        TargetFramework::KotlinCompose
    );
    assert_eq!(select_framework(None, None), TargetFramework::Gpui);
}

#[test]
fn golden_gpui_output() {
    let (doc, resolved) = build_card_fixture();
    let out = get_design_context(&doc, &resolved, "card", Some("gpui"), None).unwrap();
    let expected = "\
// node: card | layout: x=10, y=20, w=320, h=120
// code-connect: card -> StatusCard (src/components/status_card.rs) [gpui]
// code-connect: card.title -> Heading (src/components/heading.tsx) [react]
pub fn status_card() -> impl IntoElement {
    // code-connect: StatusCard (src/components/status_card.rs)
    // layout: x=10, y=20, w=320, h=120
    div()
        .id(\"card\")
        .flex()
        .flex_col()
        .gap(px(12))
        .p(px(16))
        .w(px(320))
        .h(px(120))
        .bg(gpui::rgb(theme::BG_CARD))
        .border_1()
        .border_color(rgb(0x654321))
        .rounded(px(8))
        .child(
            // code-connect: Heading (src/components/heading.tsx)
            // layout: x=26, y=36, w=288, h=24
            div()
                .id(\"card/title\")
                .w(px(288))
                .h(px(24))
                .text_color(gpui::rgb(theme::TEXT_PRIMARY))
                .text_size(px(18))
                .font_weight(FontWeight::BOLD)
                .child(\"Hello World\")
        )
}";
    assert_eq!(out.code, expected);
    assert_eq!(out.framework, TargetFramework::Gpui);
    assert_eq!(out.language, "rust");
}

#[test]
fn golden_react_tailwind_output() {
    let (doc, resolved) = build_card_fixture();
    let out = get_design_context(&doc, &resolved, "card", Some("react-tailwind"), None).unwrap();
    let expected = "\
// node: card | layout: x=10, y=20, w=320, h=120
// code-connect: card -> StatusCard (src/components/status_card.rs) [gpui]
// code-connect: card.title -> Heading (src/components/heading.tsx) [react]
export function StatusCard() {
  // layout: x=10, y=20, w=320, h=120
  return (
    <div data-node-id=\"card\" className=\"flex flex-col gap-[12px] p-[16px] w-[320px] h-[120px] bg-[var(--color-bg-card)] border border-[#654321] rounded-[8px]\">
      {/* code-connect: Heading (src/components/heading.tsx) */}
      {/* layout: x=26, y=36, w=288, h=24 */}
      <span data-node-id=\"card/title\" className=\"w-[288px] h-[24px] text-[var(--color-text-primary)] text-[18px] font-semibold\">Hello World</span>
    </div>
  );
}";
    assert_eq!(out.code, expected);
    assert_eq!(out.framework, TargetFramework::ReactTailwind);
    assert_eq!(out.language, "tsx");
}

#[test]
fn golden_swiftui_output() {
    let (doc, resolved) = build_card_fixture();
    let out = get_design_context(&doc, &resolved, "card", Some("swiftui"), None).unwrap();
    let expected = "\
// node: card | layout: x=10, y=20, w=320, h=120
// code-connect: card -> StatusCard (src/components/status_card.rs) [gpui]
// code-connect: card.title -> Heading (src/components/heading.tsx) [react]
struct StatusCard: View {
    var body: some View {
        // code-connect: StatusCard (src/components/status_card.rs)
        // layout: x=10, y=20, w=320, h=120
        VStack(spacing: 12) {
            // code-connect: Heading (src/components/heading.tsx)
            // layout: x=26, y=36, w=288, h=24
            Text(\"Hello World\")
                .font(.system(size: 18, weight: .semibold))
                .foregroundStyle(DesignTokens.textPrimary)
        }
        .padding(16)
        .frame(width: 320, height: 120)
        .background(DesignTokens.bgCard)
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(Color(hex: \"#654321\"), lineWidth: 1))
    }
}";
    assert_eq!(out.code, expected);
    assert_eq!(out.framework, TargetFramework::SwiftUi);
    assert_eq!(out.language, "swift");
}

#[test]
fn golden_kotlin_compose_output() {
    let (doc, resolved) = build_card_fixture();
    let out = get_design_context(&doc, &resolved, "card", Some("kotlin-compose"), None).unwrap();
    let expected = "\
// node: card | layout: x=10, y=20, w=320, h=120
// code-connect: card -> StatusCard (src/components/status_card.rs) [gpui]
// code-connect: card.title -> Heading (src/components/heading.tsx) [react]
@Composable
fun StatusCard() {
    // code-connect: StatusCard (src/components/status_card.rs)
    // layout: x=10, y=20, w=320, h=120
    Column(verticalArrangement = Arrangement.spacedBy(12.dp), modifier = Modifier.width(320.dp).height(120.dp).background(DesignTokens.bgCard, RoundedCornerShape(8.dp)).border(1.dp, Color(0xff654321), RoundedCornerShape(8.dp)).padding(16.dp)) {
        // code-connect: Heading (src/components/heading.tsx)
        // layout: x=26, y=36, w=288, h=24
        Text(text = \"Hello World\", color = DesignTokens.textPrimary, fontSize = 18.sp, fontWeight = FontWeight.SemiBold)
    }
}";
    assert_eq!(out.code, expected);
    assert_eq!(out.framework, TargetFramework::KotlinCompose);
    assert_eq!(out.language, "kotlin");
}

#[test]
fn token_refs_are_preserved_and_never_emit_bound_hex() {
    let (mut doc, mut resolved) = build_card_fixture();
    if let Some(inst) = resolved.instances.get_mut(&OccurrenceId::new("card")) {
        inst.effective_node.variable_bindings = VariableBindings {
            fields: BTreeMap::from([("gap".to_owned(), "$space-md".to_owned())]),
        };
    }
    if let Some(card) = doc.nodes.get_mut(&NodeId::new("card")) {
        card.variable_bindings = VariableBindings {
            fields: BTreeMap::from([("gap".to_owned(), "$space-md".to_owned())]),
        };
    }
    resolved
        .tokens
        .values
        .insert("$space-md".to_owned(), VariableValue::Float(12.0));

    let gpui = get_design_context(&doc, &resolved, "card", Some("gpui"), None).unwrap();
    assert!(gpui.code.contains("gpui::rgb(theme::BG_CARD)"));
    assert!(gpui.code.contains("gpui::rgb(theme::TEXT_PRIMARY)"));
    assert!(gpui.code.contains("gpui::px(theme::SPACE_MD)"));
    assert!(!gpui.code.contains("123456"));
    assert!(!gpui.code.contains("111827"));
    assert!(gpui.code.contains("654321"));

    let react = get_design_context(&doc, &resolved, "card", Some("react-tailwind"), None).unwrap();
    assert!(react.code.contains("var(--color-bg-card)"));
    assert!(react.code.contains("var(--color-text-primary)"));
    assert!(react.code.contains("var(--spacing-md)"));
    assert!(!react.code.contains("123456"));
    assert!(!react.code.contains("111827"));
    assert!(react.code.contains("#654321"));

    let swift = get_design_context(&doc, &resolved, "card", Some("swiftui"), None).unwrap();
    assert!(swift.code.contains("DesignTokens.bgCard"));
    assert!(swift.code.contains("DesignTokens.textPrimary"));
    assert!(swift.code.contains("DesignTokens.spaceMd"));
    assert!(!swift.code.contains("123456"));
    assert!(!swift.code.contains("111827"));
    assert!(swift.code.contains("#654321"));

    let compose =
        get_design_context(&doc, &resolved, "card", Some("kotlin-compose"), None).unwrap();
    assert!(compose.code.contains("DesignTokens.bgCard"));
    assert!(compose.code.contains("DesignTokens.textPrimary"));
    assert!(compose.code.contains("DesignTokens.spaceMd"));
    assert!(!compose.code.contains("123456"));
    assert!(!compose.code.contains("111827"));
    assert!(compose.code.contains("0xff654321"));
}

#[test]
fn layout_boxes_code_connect_and_mcp_output() {
    let (doc, resolved) = build_card_fixture();
    let out = get_design_context(&doc, &resolved, "card", Some("gpui"), None).unwrap();
    let card_box = out.layout_boxes.get("card").unwrap();
    assert_eq!(card_box.x, 10.0);
    assert_eq!(card_box.y, 20.0);
    assert_eq!(card_box.width, 320.0);
    assert_eq!(card_box.height, 120.0);
    assert!(out.layout_boxes.contains_key("card/title"));
    assert_eq!(out.code_connect_hints.len(), 2);
    assert!(out.code_connect_hints.contains_key("card"));
    assert!(out.code_connect_hints.contains_key("card.title"));
    assert!(out.resolved_tokens.contains_key("$bg-card"));
    assert!(out.resolved_tokens.contains_key("$text-primary"));
    assert!(out.diagnostics.is_empty());

    let mcp = get_design_context_mcp(&doc, &resolved, "card", None, Some("swift")).unwrap();
    assert!(!mcp.is_error());
    assert!(mcp.has_text_content());
    assert_eq!(mcp.structured_content()["framework"], "SwiftUi");
    assert_eq!(mcp.structured_content()["language"], "swift");
    assert!(
        mcp.structured_content()["code_connect_hints"]
            .get("card")
            .is_some()
    );

    let fallback =
        get_design_context(&doc, &ResolvedView::default(), "card", Some("gpui"), None).unwrap();
    assert_eq!(fallback.node_id, "card");
    assert!(fallback.layout_boxes.contains_key("card"));
    assert!(fallback.layout_boxes.contains_key("card.title"));
    assert_eq!(fallback.code_connect_hints.len(), 2);
    assert_eq!(fallback.diagnostics.len(), 2);

    let err =
        get_design_context(&doc, &resolved, "does-not-exist", Some("gpui"), None).unwrap_err();
    assert!(matches!(err, DesignError::NotFound(_)));
}

#[test]
fn code_connect_map_filters_and_rejects_invalid_paths() {
    let (doc, resolved) = build_card_fixture();
    let all = get_code_connect_map(&doc, None).unwrap();
    assert_eq!(all.len(), 2);

    let filtered = get_code_connect_map(&doc, Some(&["card.title".to_owned()])).unwrap();
    assert_eq!(filtered.len(), 1);
    assert!(filtered.contains_key("card.title"));

    let subtree =
        collect_subtree_code_connect(&doc, &resolved, &OccurrenceId::new("card")).unwrap();
    assert_eq!(subtree.len(), 2);

    let mcp = get_code_connect_map_mcp(&doc, Some(&["card".to_owned()])).unwrap();
    assert!(!mcp.is_error());
    assert!(mcp.has_text_content());
    assert!(mcp.structured_content().get("card").is_some());
    assert!(mcp.structured_content().get("card.title").is_none());

    for bad in [
        "",
        "   ",
        "../escape.rs",
        "/abs/path.rs",
        "a\\b.rs",
        "C:drive.rs",
        "a//b.rs",
        "a/./b.rs",
        "a/../b.rs",
        "a/b/",
        "bad\0path.rs",
    ] {
        let err = validate_code_connect_source(bad).unwrap_err();
        assert!(
            matches!(err, DesignError::PathOutsideRoot { .. }),
            "expected PathOutsideRoot for `{bad:?}`, got {err:?}"
        );
    }

    assert!(validate_code_connect_source("src/components/card.rs").is_ok());
    assert!(validate_code_connect_source("packages/ui/Button.tsx").is_ok());

    let mut invalid_doc = AkDesignDocument::default();
    invalid_doc.code_connect.insert(
        "card".to_owned(),
        CodeConnectEntry {
            node_id: "card".to_owned(),
            source: "src/Card.tsx".to_owned(),
            component_name: "   ".to_owned(),
            label: CodeConnectLabel::React,
            prop_map: BTreeMap::new(),
        },
    );
    let err = get_code_connect_map(&invalid_doc, None).unwrap_err();
    assert!(matches!(err, DesignError::Validation(_)));
}

#[test]
fn font_size_token_binding_preserved_across_all_four_emitters() {
    let (mut doc, mut resolved) = build_card_fixture();
    let title_occ = OccurrenceId::new("card/title");
    if let Some(inst) = resolved.instances.get_mut(&title_occ) {
        inst.effective_node
            .variable_bindings
            .fields
            .insert("text.font_size".to_owned(), "Type.font_size.lg".to_owned());
    }
    if let Some(title) = doc.nodes.get_mut(&NodeId::new("card.title")) {
        title
            .variable_bindings
            .fields
            .insert("text.font_size".to_owned(), "Type.font_size.lg".to_owned());
    }
    resolved
        .tokens
        .values
        .insert("Type.font_size.lg".to_owned(), VariableValue::Float(18.0));

    let gpui = get_design_context(&doc, &resolved, "card", Some("gpui"), None).unwrap();
    assert!(
        gpui.code
            .contains(".text_size(gpui::px(theme::TYPE_FONT_SIZE_LG))"),
        "GPUI must emit font_size token: {}",
        gpui.code
    );
    assert!(!gpui.code.contains(".text_size(px(18))"));

    let react = get_design_context(&doc, &resolved, "card", Some("react-tailwind"), None).unwrap();
    assert!(
        react
            .code
            .contains("text-[length:var(--text-type-font-size-lg)]"),
        "React/Tailwind must emit font_size CSS var: {}",
        react.code
    );
    assert!(!react.code.contains("text-[18px]"));

    let swift = get_design_context(&doc, &resolved, "card", Some("swiftui"), None).unwrap();
    assert!(
        swift
            .code
            .contains(".font(.system(size: DesignTokens.typeFontSizeLg, weight: .semibold))"),
        "SwiftUI must emit font_size token: {}",
        swift.code
    );

    let compose =
        get_design_context(&doc, &resolved, "card", Some("kotlin-compose"), None).unwrap();
    assert!(
        compose
            .code
            .contains("fontSize = DesignTokens.typeFontSizeLg"),
        "Kotlin Compose must emit font_size token: {}",
        compose.code
    );
    assert!(!compose.code.contains("fontSize = 18.sp"));
}

#[test]
fn stroke_binding_uses_first_visible_stroke_index() {
    let (mut doc, mut resolved) = build_card_fixture();
    let hidden_stroke = Stroke {
        paint: Paint {
            visible: false,
            kind: PaintKind::Solid {
                color: ColorRgba::from_hex("#ff0000").unwrap(),
                token_ref: Some("Theme.stroke.hidden".to_owned()),
            },
            ..Paint::default()
        },
        weight: 2.0,
        ..Stroke::default()
    };
    let visible_stroke = Stroke {
        paint: Paint {
            visible: true,
            kind: PaintKind::Solid {
                color: ColorRgba::from_hex("#00ff00").unwrap(),
                token_ref: None,
            },
            ..Paint::default()
        },
        weight: 1.0,
        ..Stroke::default()
    };
    let bindings = VariableBindings {
        fields: BTreeMap::from([
            (
                "strokes[0].color".to_owned(),
                "Theme.stroke.hidden".to_owned(),
            ),
            (
                "strokes[1].color".to_owned(),
                "Theme.stroke.visible".to_owned(),
            ),
        ]),
    };

    if let Some(inst) = resolved.instances.get_mut(&OccurrenceId::new("card")) {
        inst.effective_node.strokes = vec![hidden_stroke.clone(), visible_stroke.clone()];
        inst.effective_node.variable_bindings = bindings.clone();
    }
    if let Some(card) = doc.nodes.get_mut(&NodeId::new("card")) {
        card.strokes = vec![hidden_stroke, visible_stroke];
        card.variable_bindings = bindings;
    }
    resolved.tokens.values.insert(
        "Theme.stroke.hidden".to_owned(),
        VariableValue::Color(ColorRgba::from_hex("#ff0000").unwrap()),
    );
    resolved.tokens.values.insert(
        "Theme.stroke.visible".to_owned(),
        VariableValue::Color(ColorRgba::from_hex("#00ff00").unwrap()),
    );

    let gpui = get_design_context(&doc, &resolved, "card", Some("gpui"), None).unwrap();
    assert!(
        gpui.code
            .contains(".border_color(gpui::rgb(theme::THEME_STROKE_VISIBLE))"),
        "must bind first visible stroke index 1, got:\n{}",
        gpui.code
    );
    assert!(
        !gpui.code.contains("THEME_STROKE_HIDDEN"),
        "must never pick hidden stroke[0] binding:\n{}",
        gpui.code
    );
}

#[test]
fn react_tailwind_var_names_round_trip_with_export_tokens_tailwind() {
    let mut doc = AkDesignDocument::default();
    doc.collections.insert(
        "Theme".to_owned(),
        VariableCollection {
            name: "Theme".to_owned(),
            default_mode: "light".to_owned(),
            modes: vec![VariableMode {
                id: "light".to_owned(),
                name: "Light".to_owned(),
            }],
            variables: BTreeMap::from([
                (
                    "bg.card".to_owned(),
                    VariableDef {
                        name: "bg.card".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "light".to_owned(),
                            VariableValue::Color(ColorRgba::from_hex("#ffffff").unwrap()),
                        )]),
                        description: None,
                    },
                ),
                (
                    "fg.primary".to_owned(),
                    VariableDef {
                        name: "fg.primary".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "light".to_owned(),
                            VariableValue::Color(ColorRgba::from_hex("#0f172a").unwrap()),
                        )]),
                        description: None,
                    },
                ),
            ]),
        },
    );
    doc.collections.insert(
        "Metrics".to_owned(),
        VariableCollection {
            name: "Metrics".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "default".to_owned(),
                name: "Default".to_owned(),
            }],
            variables: BTreeMap::from([
                (
                    "space.md".to_owned(),
                    VariableDef {
                        name: "space.md".to_owned(),
                        var_type: VariableType::Float,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Float(16.0),
                        )]),
                        description: None,
                    },
                ),
                (
                    "radius.card".to_owned(),
                    VariableDef {
                        name: "radius.card".to_owned(),
                        var_type: VariableType::Float,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Float(12.0),
                        )]),
                        description: None,
                    },
                ),
                (
                    "font.size.title".to_owned(),
                    VariableDef {
                        name: "font.size.title".to_owned(),
                        var_type: VariableType::Float,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Float(20.0),
                        )]),
                        description: None,
                    },
                ),
            ]),
        },
    );

    let title = NodeRecord {
        id: NodeId::new("card.title"),
        parent: Some(NodeId::new("card")),
        kind: NodeKind::Text,
        name: "Title".to_owned(),
        width: 200.0,
        height: 24.0,
        text: Some(TextData {
            content: "Heading".to_owned(),
            default_style: TextStyle {
                font_size: 20.0,
                color_token: Some("Theme.fg.primary".to_owned()),
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        variable_bindings: VariableBindings {
            fields: BTreeMap::from([(
                "font_size".to_owned(),
                "Metrics.font.size.title".to_owned(),
            )]),
        },
        ..NodeRecord::default()
    };
    let card = NodeRecord {
        id: NodeId::new("card"),
        children: vec![NodeId::new("card.title")],
        kind: NodeKind::Frame,
        name: "Card".to_owned(),
        width: 320.0,
        height: 120.0,
        fills: vec![Paint {
            kind: PaintKind::Solid {
                color: ColorRgba::from_hex("#000000").unwrap(),
                token_ref: Some("Theme.bg.card".to_owned()),
            },
            ..Paint::default()
        }],
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 16.0,
            ..AutoLayout::default()
        }),
        variable_bindings: VariableBindings {
            fields: BTreeMap::from([
                ("gap".to_owned(), "Metrics.space.md".to_owned()),
                ("corner_radius".to_owned(), "Metrics.radius.card".to_owned()),
            ]),
        },
        ..NodeRecord::default()
    };
    doc.nodes.insert(NodeId::new("card"), card);
    doc.nodes.insert(NodeId::new("card.title"), title);

    let resolved_tokens = resolve_tokens(&doc, None).expect("resolve tokens");
    let tailwind_css =
        export_tokens(&doc, &resolved_tokens, TokenExportFormat::Tailwind).expect("tailwind css");

    let resolved_view = ResolvedView {
        tokens: resolved_tokens,
        ..ResolvedView::default()
    };
    let ctx = get_design_context(&doc, &resolved_view, "card", Some("react-tailwind"), None)
        .expect("react-tailwind codegen");

    let mut emitted_vars = Vec::new();
    let mut rest = ctx.code.as_str();
    while let Some(start) = rest.find("var(--") {
        let after = &rest[start + 4..];
        let end = after.find(')').expect("closing paren for var()");
        emitted_vars.push(after[..end].to_owned());
        rest = &after[end + 1..];
    }
    assert!(
        emitted_vars.len() >= 5,
        "expected all 5 token vars in JSX, got {emitted_vars:?}\n{}",
        ctx.code
    );
    for var_name in &emitted_vars {
        assert!(
            tailwind_css.contains(&format!("  {var_name}:")),
            "emitted `{var_name}` not found in Tailwind @theme export:\n{tailwind_css}"
        );
    }
}

#[test]
fn codegen_p2_hidden_gpui_child_hidden_react_root_and_kotlin_dollar_escape() {
    let (mut doc, mut resolved) = build_card_fixture();

    // 1. Kotlin string literal must escape `$`.
    if let Some(inst) = resolved.instances.get_mut(&OccurrenceId::new("card/title"))
        && let Some(text) = &mut inst.effective_node.text
    {
        text.content = "Price: $42.00".to_owned();
    }
    let compose =
        get_design_context(&doc, &resolved, "card", Some("kotlin-compose"), None).unwrap();
    assert!(
        compose.code.contains("text = \"Price: \\$42.00\""),
        "Kotlin string literal must escape `$`: {}",
        compose.code
    );

    // 2. Hidden GPUI child must NOT emit an empty `.child(...)` wrapper.
    if let Some(inst) = resolved.instances.get_mut(&OccurrenceId::new("card/title")) {
        inst.effective_node.visible = false;
    }
    let gpui = get_design_context(&doc, &resolved, "card", Some("gpui"), None).unwrap();
    assert!(
        gpui.code.contains("// hidden: card/title"),
        "expected hidden comment in GPUI: {}",
        gpui.code
    );
    assert!(
        !gpui.code.contains(".child(\n"),
        "must not wrap hidden GPUI child in empty .child(): {}",
        gpui.code
    );

    // 3. Hidden React root must return `null` cleanly instead of empty `return ();`.
    if let Some(inst) = resolved.instances.get_mut(&OccurrenceId::new("card")) {
        inst.effective_node.visible = false;
    }
    if let Some(card) = doc.nodes.get_mut(&NodeId::new("card")) {
        card.visible = false;
    }
    let react = get_design_context(&doc, &resolved, "card", Some("react-tailwind"), None).unwrap();
    assert!(
        react.code.contains("return null;"),
        "hidden React root must return null cleanly: {}",
        react.code
    );
    assert!(
        !react.code.contains("return (\n  );"),
        "hidden React root must not emit invalid empty return (): {}",
        react.code
    );
}

#[test]
fn code_connect_mcp_response_matches_frozen_wire_shape() {
    let (mut doc, _) = build_card_fixture();
    doc.code_connect.insert(
        "card.badge".to_owned(),
        CodeConnectEntry {
            node_id: "card.badge".to_owned(),
            source: "src/components/badge.ts".to_owned(),
            component_name: "CustomBadge".to_owned(),
            label: CodeConnectLabel::Custom("WebComponent".to_owned()),
            prop_map: BTreeMap::from([("tone".to_owned(), "status".to_owned())]),
        },
    );

    let mcp = get_code_connect_map_mcp(&doc, None).expect("code connect mcp");
    assert!(!mcp.is_error());
    assert!(mcp.has_text_content());
    let root = mcp
        .structured_content()
        .as_object()
        .expect("structured_content must be JSON object");
    assert_eq!(root.len(), 3);

    for (key, expected_source, expected_name, expected_label) in [
        (
            "card",
            "src/components/status_card.rs",
            "StatusCard",
            "gpui",
        ),
        (
            "card.title",
            "src/components/heading.tsx",
            "Heading",
            "react",
        ),
        (
            "card.badge",
            "src/components/badge.ts",
            "CustomBadge",
            "WebComponent",
        ),
    ] {
        let entry = root
            .get(key)
            .and_then(|v| v.as_object())
            .expect("entry must be JSON object");
        let mut keys: Vec<&str> = entry.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec!["componentName", "label", "source"],
            "MCP entry `{key}` must match frozen wire shape with zero extra snake_case keys"
        );
        assert_eq!(entry["source"], expected_source);
        assert_eq!(entry["componentName"], expected_name);
        assert_eq!(entry["label"], expected_label);
    }
}

#[test]
fn f19_occurrence_node_values_and_resolved_styles_override_global_tokens() {
    let mut doc = AkDesignDocument::default();
    let light_bg = ColorRgba::from_hex("#ffffff").unwrap();
    let dark_bg = ColorRgba::from_hex("#111827").unwrap();
    let light_fg = ColorRgba::from_hex("#0f172a").unwrap();
    let dark_fg = ColorRgba::from_hex("#f8fafc").unwrap();
    let light_border = ColorRgba::from_hex("#cbd5e1").unwrap();
    let dark_border = ColorRgba::from_hex("#334155").unwrap();

    doc.collections.insert(
        "Theme".to_owned(),
        VariableCollection {
            name: "Theme".to_owned(),
            default_mode: "light".to_owned(),
            modes: vec![
                VariableMode {
                    id: "light".to_owned(),
                    name: "Light".to_owned(),
                },
                VariableMode {
                    id: "dark".to_owned(),
                    name: "Dark".to_owned(),
                },
            ],
            variables: BTreeMap::from([
                (
                    "bg.card".to_owned(),
                    VariableDef {
                        name: "bg.card".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([
                            ("light".to_owned(), VariableValue::Color(light_bg)),
                            ("dark".to_owned(), VariableValue::Color(dark_bg)),
                        ]),
                        description: None,
                    },
                ),
                (
                    "fg.primary".to_owned(),
                    VariableDef {
                        name: "fg.primary".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([
                            ("light".to_owned(), VariableValue::Color(light_fg)),
                            ("dark".to_owned(), VariableValue::Color(dark_fg)),
                        ]),
                        description: None,
                    },
                ),
                (
                    "border".to_owned(),
                    VariableDef {
                        name: "border".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([
                            ("light".to_owned(), VariableValue::Color(light_border)),
                            ("dark".to_owned(), VariableValue::Color(dark_border)),
                        ]),
                        description: None,
                    },
                ),
            ]),
        },
    );
    doc.collections.insert(
        "Metrics".to_owned(),
        VariableCollection {
            name: "Metrics".to_owned(),
            default_mode: "light".to_owned(),
            modes: vec![
                VariableMode {
                    id: "light".to_owned(),
                    name: "Light".to_owned(),
                },
                VariableMode {
                    id: "dark".to_owned(),
                    name: "Dark".to_owned(),
                },
            ],
            variables: BTreeMap::from([(
                "space.md".to_owned(),
                VariableDef {
                    name: "space.md".to_owned(),
                    var_type: VariableType::Float,
                    values_by_mode: BTreeMap::from([
                        ("light".to_owned(), VariableValue::Float(8.0)),
                        ("dark".to_owned(), VariableValue::Float(16.0)),
                    ]),
                    description: None,
                },
            )]),
        },
    );

    let paint_style = SharedStyle {
        name: "Surface.Card".to_owned(),
        kind: SharedStyleKind::Paint,
        paints: vec![Paint {
            visible: true,
            kind: PaintKind::Solid {
                color: dark_bg,
                token_ref: Some("Theme.bg.card".to_owned()),
            },
            ..Paint::default()
        }],
        ..SharedStyle::default()
    };
    let text_style = SharedStyle {
        name: "Text.Title".to_owned(),
        kind: SharedStyleKind::Text,
        text_style: Some(TextStyle {
            font_size: 16.0,
            color: Some(dark_fg),
            color_token: Some("Theme.fg.primary".to_owned()),
            ..TextStyle::default()
        }),
        ..SharedStyle::default()
    };
    doc.styles
        .insert("Surface.Card".to_owned(), paint_style.clone());
    doc.styles
        .insert("Text.Title".to_owned(), text_style.clone());

    let title = NodeRecord {
        id: NodeId::new("card.title"),
        parent: Some(NodeId::new("card")),
        kind: NodeKind::Text,
        name: "Title".to_owned(),
        width: 180.0,
        height: 24.0,
        style_refs: BTreeMap::from([("text".to_owned(), "Text.Title".to_owned())]),
        text: Some(TextData {
            content: "Dark Card".to_owned(),
            default_style: TextStyle {
                font_size: 16.0,
                color: None,
                color_token: None,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let card = NodeRecord {
        id: NodeId::new("card"),
        children: vec![NodeId::new("card.title")],
        kind: NodeKind::Frame,
        name: "Card".to_owned(),
        width: 240.0,
        height: 100.0,
        fills: Vec::new(),
        strokes: vec![Stroke {
            paint: Paint {
                visible: true,
                kind: PaintKind::Solid {
                    color: light_border,
                    token_ref: Some("Theme.border".to_owned()),
                },
                ..Paint::default()
            },
            weight: 1.0,
            ..Stroke::default()
        }],
        style_refs: BTreeMap::from([("fill".to_owned(), "Surface.Card".to_owned())]),
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 8.0,
            ..AutoLayout::default()
        }),
        variable_bindings: VariableBindings {
            fields: BTreeMap::from([("gap".to_owned(), "Metrics.space.md".to_owned())]),
        },
        ..NodeRecord::default()
    };
    doc.nodes.insert(NodeId::new("card"), card.clone());
    doc.nodes.insert(NodeId::new("card.title"), title.clone());

    let card_occ = OccurrenceId::new("card_dark");
    let title_occ = OccurrenceId::new("card_dark/title");
    let mut resolved = ResolvedView::default();
    resolved
        .active_modes
        .insert("Theme".to_owned(), "light".to_owned());
    resolved
        .tokens
        .active_modes
        .insert("Theme".to_owned(), "light".to_owned());
    resolved
        .tokens
        .values
        .insert("Theme.bg.card".to_owned(), VariableValue::Color(light_bg));
    resolved.tokens.values.insert(
        "Theme.fg.primary".to_owned(),
        VariableValue::Color(light_fg),
    );
    resolved.tokens.values.insert(
        "Theme.border".to_owned(),
        VariableValue::Color(light_border),
    );
    resolved
        .tokens
        .values
        .insert("Metrics.space.md".to_owned(), VariableValue::Float(8.0));

    resolved.instances.insert(
        card_occ.clone(),
        ExpandedInstance {
            occurrence_id: card_occ.clone(),
            source_node_id: NodeId::new("card"),
            component_id: None,
            parent: None,
            children: vec![title_occ.clone()],
            effective_node: card,
        },
    );
    resolved.instances.insert(
        title_occ.clone(),
        ExpandedInstance {
            occurrence_id: title_occ.clone(),
            source_node_id: NodeId::new("card.title"),
            component_id: None,
            parent: Some(card_occ.clone()),
            children: Vec::new(),
            effective_node: title,
        },
    );
    resolved.bindings.node_values.insert(
        card_occ.clone(),
        BTreeMap::from([
            (
                "strokes[0].color".to_owned(),
                VariableValue::Color(dark_border),
            ),
            ("gap".to_owned(), VariableValue::Float(16.0)),
        ]),
    );
    resolved.bindings.resolved_styles.insert(
        card_occ.clone(),
        BTreeMap::from([(
            "fill".to_owned(),
            ResolvedStyleSnapshot {
                style_name: "Surface.Card".to_owned(),
                style_kind: "paint".to_owned(),
                paints: paint_style.paints,
                resolved_tokens: BTreeMap::from([(
                    "Theme.bg.card".to_owned(),
                    VariableValue::Color(dark_bg),
                )]),
                ..ResolvedStyleSnapshot::default()
            },
        )]),
    );
    resolved.bindings.resolved_styles.insert(
        title_occ.clone(),
        BTreeMap::from([(
            "text".to_owned(),
            ResolvedStyleSnapshot {
                style_name: "Text.Title".to_owned(),
                style_kind: "text".to_owned(),
                text_style: text_style.text_style,
                resolved_tokens: BTreeMap::from([(
                    "Theme.fg.primary".to_owned(),
                    VariableValue::Color(dark_fg),
                )]),
                ..ResolvedStyleSnapshot::default()
            },
        )]),
    );

    let gpui = get_design_context(&doc, &resolved, "card_dark", Some("gpui"), None).unwrap();
    assert!(gpui.code.contains(".bg(gpui::rgb(theme::THEME_BG_CARD))"));
    assert!(
        gpui.code
            .contains(".text_color(gpui::rgb(theme::THEME_FG_PRIMARY))")
    );
    assert!(
        gpui.code
            .contains(".border_color(gpui::rgb(theme::THEME_BORDER))")
    );
    assert!(
        gpui.code
            .contains(".gap(gpui::px(theme::METRICS_SPACE_MD))")
    );
    assert_eq!(
        gpui.resolved_tokens.get("Theme.bg.card").unwrap(),
        "#111827"
    );
    assert_eq!(
        gpui.resolved_tokens.get("Theme.fg.primary").unwrap(),
        "#f8fafc"
    );
    assert_eq!(gpui.resolved_tokens.get("Theme.border").unwrap(), "#334155");
    assert_eq!(
        gpui.resolved_tokens
            .get("Metrics.space.md")
            .and_then(|v| v.as_f64()),
        Some(16.0)
    );
    assert!(
        gpui.diagnostics.is_empty(),
        "diagnostics: {:?}",
        gpui.diagnostics
    );

    let react =
        get_design_context(&doc, &resolved, "card_dark", Some("react-tailwind"), None).unwrap();
    assert!(react.code.contains("bg-[var(--color-theme-bg-card)]"));
    assert!(react.code.contains("text-[var(--color-theme-fg-primary)]"));
    assert!(react.code.contains("border-[var(--color-theme-border)]"));
    assert!(react.code.contains("gap-[var(--spacing-metrics-space-md)]"));
    assert_eq!(
        react.resolved_tokens.get("Theme.bg.card").unwrap(),
        "#111827"
    );
    assert_eq!(
        react.resolved_tokens.get("Theme.fg.primary").unwrap(),
        "#f8fafc"
    );
    assert_eq!(
        react.resolved_tokens.get("Theme.border").unwrap(),
        "#334155"
    );
    assert!(
        react.diagnostics.is_empty(),
        "diagnostics: {:?}",
        react.diagnostics
    );
}

#[test]
fn f20_gpui_wraps_color_and_dimension_tokens_matching_theme_rs() {
    let mut doc = AkDesignDocument::default();
    doc.collections.insert(
        "Theme".to_owned(),
        VariableCollection {
            name: "Theme".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "default".to_owned(),
                name: "Default".to_owned(),
            }],
            variables: BTreeMap::from([
                (
                    "bg.solid".to_owned(),
                    VariableDef {
                        name: "bg.solid".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Color(ColorRgba::from_hex("#112233").unwrap()),
                        )]),
                        description: None,
                    },
                ),
                (
                    "bg.translucent".to_owned(),
                    VariableDef {
                        name: "bg.translucent".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Color(ColorRgba::from_hex("#11223380").unwrap()),
                        )]),
                        description: None,
                    },
                ),
                (
                    "fg.primary".to_owned(),
                    VariableDef {
                        name: "fg.primary".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Color(ColorRgba::from_hex("#f8fafc").unwrap()),
                        )]),
                        description: None,
                    },
                ),
                (
                    "border.soft".to_owned(),
                    VariableDef {
                        name: "border.soft".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Color(ColorRgba::from_hex("#33445580").unwrap()),
                        )]),
                        description: None,
                    },
                ),
            ]),
        },
    );
    doc.collections.insert(
        "Metrics".to_owned(),
        VariableCollection {
            name: "Metrics".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "default".to_owned(),
                name: "Default".to_owned(),
            }],
            variables: BTreeMap::from([
                (
                    "space.gap".to_owned(),
                    VariableDef {
                        name: "space.gap".to_owned(),
                        var_type: VariableType::Float,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Float(12.0),
                        )]),
                        description: None,
                    },
                ),
                (
                    "space.pad".to_owned(),
                    VariableDef {
                        name: "space.pad".to_owned(),
                        var_type: VariableType::Float,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Float(16.0),
                        )]),
                        description: None,
                    },
                ),
                (
                    "size.w".to_owned(),
                    VariableDef {
                        name: "size.w".to_owned(),
                        var_type: VariableType::Float,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Float(320.0),
                        )]),
                        description: None,
                    },
                ),
                (
                    "size.h".to_owned(),
                    VariableDef {
                        name: "size.h".to_owned(),
                        var_type: VariableType::Float,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Float(120.0),
                        )]),
                        description: None,
                    },
                ),
                (
                    "radius.card".to_owned(),
                    VariableDef {
                        name: "radius.card".to_owned(),
                        var_type: VariableType::Float,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Float(8.0),
                        )]),
                        description: None,
                    },
                ),
                (
                    "font.size.body".to_owned(),
                    VariableDef {
                        name: "font.size.body".to_owned(),
                        var_type: VariableType::Float,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Float(14.0),
                        )]),
                        description: None,
                    },
                ),
            ]),
        },
    );

    let overlay = NodeRecord {
        id: NodeId::new("panel.overlay"),
        parent: Some(NodeId::new("panel")),
        kind: NodeKind::Frame,
        name: "Overlay".to_owned(),
        width: 100.0,
        height: 40.0,
        fills: vec![Paint {
            kind: PaintKind::Solid {
                color: ColorRgba::from_hex("#11223380").unwrap(),
                token_ref: Some("Theme.bg.translucent".to_owned()),
            },
            ..Paint::default()
        }],
        ..NodeRecord::default()
    };
    let label = NodeRecord {
        id: NodeId::new("panel.label"),
        parent: Some(NodeId::new("panel")),
        kind: NodeKind::Text,
        name: "Label".to_owned(),
        width: 120.0,
        height: 20.0,
        text: Some(TextData {
            content: "Tokens".to_owned(),
            default_style: TextStyle {
                font_size: 14.0,
                color_token: Some("Theme.fg.primary".to_owned()),
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        variable_bindings: VariableBindings {
            fields: BTreeMap::from([("font_size".to_owned(), "Metrics.font.size.body".to_owned())]),
        },
        ..NodeRecord::default()
    };
    let panel = NodeRecord {
        id: NodeId::new("panel"),
        children: vec![NodeId::new("panel.overlay"), NodeId::new("panel.label")],
        kind: NodeKind::Frame,
        name: "Panel".to_owned(),
        width: 320.0,
        height: 120.0,
        fills: vec![Paint {
            kind: PaintKind::Solid {
                color: ColorRgba::from_hex("#112233").unwrap(),
                token_ref: Some("Theme.bg.solid".to_owned()),
            },
            ..Paint::default()
        }],
        strokes: vec![Stroke {
            paint: Paint {
                kind: PaintKind::Solid {
                    color: ColorRgba::from_hex("#33445580").unwrap(),
                    token_ref: Some("Theme.border.soft".to_owned()),
                },
                ..Paint::default()
            },
            weight: 1.0,
            ..Stroke::default()
        }],
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 12.0,
            padding: Padding::uniform(16.0),
            ..AutoLayout::default()
        }),
        variable_bindings: VariableBindings {
            fields: BTreeMap::from([
                ("gap".to_owned(), "Metrics.space.gap".to_owned()),
                ("padding".to_owned(), "Metrics.space.pad".to_owned()),
                ("width".to_owned(), "Metrics.size.w".to_owned()),
                ("height".to_owned(), "Metrics.size.h".to_owned()),
                ("corner_radius".to_owned(), "Metrics.radius.card".to_owned()),
            ]),
        },
        ..NodeRecord::default()
    };
    doc.nodes.insert(NodeId::new("panel"), panel);
    doc.nodes.insert(NodeId::new("panel.overlay"), overlay);
    doc.nodes.insert(NodeId::new("panel.label"), label);

    let resolved_tokens = resolve_tokens(&doc, None).expect("resolve tokens");
    let theme_rs =
        export_tokens(&doc, &resolved_tokens, TokenExportFormat::Gpui).expect("gpui theme.rs");
    let resolved_view = ResolvedView {
        tokens: resolved_tokens,
        ..ResolvedView::default()
    };

    let out = get_design_context(&doc, &resolved_view, "panel", Some("gpui"), None)
        .expect("gpui codegen");
    assert!(out.code.contains(".bg(gpui::rgb(theme::THEME_BG_SOLID))"));
    assert!(
        out.code
            .contains(".bg(gpui::rgba(theme::THEME_BG_TRANSLUCENT))")
    );
    assert!(
        out.code
            .contains(".text_color(gpui::rgb(theme::THEME_FG_PRIMARY))")
    );
    assert!(
        out.code
            .contains(".border_color(gpui::rgba(theme::THEME_BORDER_SOFT))")
    );
    assert!(
        out.code
            .contains(".gap(gpui::px(theme::METRICS_SPACE_GAP))")
    );
    assert!(out.code.contains(".p(gpui::px(theme::METRICS_SPACE_PAD))"));
    assert!(out.code.contains(".w(gpui::px(theme::METRICS_SIZE_W))"));
    assert!(out.code.contains(".h(gpui::px(theme::METRICS_SIZE_H))"));
    assert!(
        out.code
            .contains(".text_size(gpui::px(theme::METRICS_FONT_SIZE_BODY))")
    );
    assert!(
        out.code
            .contains(".rounded(gpui::px(theme::METRICS_RADIUS_CARD))")
    );
    assert!(
        out.diagnostics.is_empty(),
        "diagnostics: {:?}",
        out.diagnostics
    );

    let mut emitted_idents = Vec::new();
    let mut rest = out.code.as_str();
    while let Some(pos) = rest.find("theme::") {
        let after = &rest[pos + 7..];
        let end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        emitted_idents.push(after[..end].to_owned());
        rest = &after[end..];
    }
    assert!(
        emitted_idents.len() >= 10,
        "expected all 10 theme:: constants in GPUI output, got {emitted_idents:?}\n{}",
        out.code
    );
    for ident in &emitted_idents {
        assert!(
            theme_rs.contains(&format!("pub const {ident}:")),
            "emitted `theme::{ident}` not found in exported theme.rs:\n{theme_rs}"
        );
    }
}

#[test]
fn f27_code_connect_and_hidden_comments_escape_newlines_and_jsx_delimiters() {
    let (mut doc, mut resolved) = build_card_fixture();
    if let Some(card_cc) = doc.code_connect.get_mut("card") {
        card_cc.component_name =
            "StatusCard\nconst evil = 1;\r// tail\u{2028}u2029\u{2029}".to_owned();
        card_cc.source = "src/components/card*/open/*path\n\r.tsx".to_owned();
        card_cc.label = CodeConnectLabel::Custom("gpui\n\r\u{2028}\u{2029}*/label".to_owned());
    }
    if let Some(title_cc) = doc.code_connect.get_mut("card.title") {
        title_cc.component_name = "Heading */ evil /*\n\r\u{2028}".to_owned();
        title_cc.source = "src/components/heading*/\n.tsx".to_owned();
    }

    for framework in ["gpui", "react-tailwind", "swiftui", "kotlin-compose"] {
        let out = get_design_context(&doc, &resolved, "card", Some(framework), None)
            .expect("codegen with hostile code connect metadata");
        assert!(
            !out.code.contains('\r'),
            "{framework}: raw CR leaked:\n{}",
            out.code
        );
        assert!(
            !out.code.contains('\u{2028}') && !out.code.contains('\u{2029}'),
            "{framework}: raw line/paragraph separator leaked:\n{}",
            out.code
        );
        for line in out.code.lines() {
            assert!(
                !line.trim_start().starts_with("const evil"),
                "{framework}: comment breakout leaked executable line `{line}`"
            );
        }
        assert!(
            out.code
                .contains("StatusCard\\nconst evil = 1;\\r// tail\\u{2028}u2029\\u{2029}"),
            "{framework}: expected escaped component_name:\n{}",
            out.code
        );
        assert!(
            out.code.contains("[gpui\\n\\r\\u{2028}\\u{2029}*/label]"),
            "{framework}: expected escaped label:\n{}",
            out.code
        );

        if framework == "react-tailwind" {
            let jsx_lines: Vec<&str> = out
                .code
                .lines()
                .filter(|line| line.trim_start().starts_with("{/* code-connect:"))
                .collect();
            assert_eq!(
                jsx_lines.len(),
                1,
                "expected one JSX code-connect comment:\n{}",
                out.code
            );
            let trimmed = jsx_lines[0].trim();
            let inner = trimmed
                .strip_prefix("{/* ")
                .and_then(|s| s.strip_suffix(" */}"))
                .expect("JSX comment must remain balanced on one line");
            assert!(
                !inner.contains("*/") && !inner.contains("/*"),
                "JSX comment inner body must not contain raw /* or */: {inner}"
            );
            assert!(
                inner.contains("Heading *\\/ evil /\\*\\n\\r\\u{2028}"),
                "expected escaped JSX component_name: {inner}"
            );
            assert!(
                inner.contains("src/components/heading*\\/\\n.tsx"),
                "expected escaped JSX source: {inner}"
            );
        }
    }

    let hidden_key = "card/hidden*/\n\r\u{2028}";
    let hidden_child = NodeRecord {
        id: NodeId::new("card.hidden"),
        parent: Some(NodeId::new("card")),
        kind: NodeKind::Frame,
        name: "Hidden".to_owned(),
        visible: false,
        width: 10.0,
        height: 10.0,
        ..NodeRecord::default()
    };
    let hidden_occ = OccurrenceId::new(hidden_key);
    resolved.instances.insert(
        hidden_occ.clone(),
        ExpandedInstance {
            occurrence_id: hidden_occ.clone(),
            source_node_id: NodeId::new("card.hidden"),
            component_id: None,
            parent: Some(OccurrenceId::new("card")),
            children: Vec::new(),
            effective_node: hidden_child,
        },
    );
    if let Some(card_inst) = resolved.instances.get_mut(&OccurrenceId::new("card")) {
        card_inst.children.push(hidden_occ);
    }

    for framework in ["gpui", "swiftui", "kotlin-compose"] {
        let out = get_design_context(&doc, &resolved, "card", Some(framework), None).unwrap();
        assert!(
            out.code.contains("// hidden: card/hidden*/\\n\\r\\u{2028}"),
            "{framework}: expected escaped hidden line comment:\n{}",
            out.code
        );
    }
    let react = get_design_context(&doc, &resolved, "card", Some("react-tailwind"), None).unwrap();
    assert!(
        react
            .code
            .contains("{/* hidden: card/hidden*\\/\\n\\r\\u{2028} */}"),
        "react: expected escaped hidden JSX comment:\n{}",
        react.code
    );
}

#[test]
fn f28_absolute_and_non_auto_layout_children_emit_computed_offsets() {
    let mut doc = AkDesignDocument::default();
    let badge = NodeRecord {
        id: NodeId::new("canvas.badge"),
        parent: Some(NodeId::new("canvas")),
        kind: NodeKind::Frame,
        name: "Badge".to_owned(),
        width: 40.0,
        height: 20.0,
        corner_radii: CornerRadii::uniform(4.0),
        fills: vec![Paint {
            kind: PaintKind::Solid {
                color: ColorRgba::from_hex("#22c55e").unwrap(),
                token_ref: None,
            },
            ..Paint::default()
        }],
        ..NodeRecord::default()
    };
    let label = NodeRecord {
        id: NodeId::new("canvas.label"),
        parent: Some(NodeId::new("canvas")),
        kind: NodeKind::Text,
        name: "Label".to_owned(),
        width: 60.0,
        height: 18.0,
        text: Some(TextData {
            content: "Hi".to_owned(),
            default_style: TextStyle {
                font_size: 14.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let canvas = NodeRecord {
        id: NodeId::new("canvas"),
        children: vec![NodeId::new("canvas.badge"), NodeId::new("canvas.label")],
        kind: NodeKind::Frame,
        name: "Canvas".to_owned(),
        width: 200.0,
        height: 120.0,
        auto_layout: None,
        ..NodeRecord::default()
    };
    doc.nodes.insert(NodeId::new("canvas"), canvas.clone());
    doc.nodes.insert(NodeId::new("canvas.badge"), badge.clone());
    doc.nodes.insert(NodeId::new("canvas.label"), label.clone());

    let mut resolved = ResolvedView::default();
    let canvas_occ = OccurrenceId::new("canvas");
    let badge_occ = OccurrenceId::new("canvas/badge");
    let label_occ = OccurrenceId::new("canvas/label");
    resolved.instances.insert(
        canvas_occ.clone(),
        ExpandedInstance {
            occurrence_id: canvas_occ.clone(),
            source_node_id: NodeId::new("canvas"),
            component_id: None,
            parent: None,
            children: vec![badge_occ.clone(), label_occ.clone()],
            effective_node: canvas,
        },
    );
    resolved.instances.insert(
        badge_occ.clone(),
        ExpandedInstance {
            occurrence_id: badge_occ.clone(),
            source_node_id: NodeId::new("canvas.badge"),
            component_id: None,
            parent: Some(canvas_occ.clone()),
            children: Vec::new(),
            effective_node: badge,
        },
    );
    resolved.instances.insert(
        label_occ.clone(),
        ExpandedInstance {
            occurrence_id: label_occ.clone(),
            source_node_id: NodeId::new("canvas.label"),
            component_id: None,
            parent: Some(canvas_occ.clone()),
            children: Vec::new(),
            effective_node: label,
        },
    );
    resolved.layout.insert(
        canvas_occ.clone(),
        LayoutBox {
            x: 100.0,
            y: 200.0,
            width: 200.0,
            height: 120.0,
            render_x: 100.0,
            render_y: 200.0,
            render_width: 200.0,
            render_height: 120.0,
        },
    );
    resolved.layout.insert(
        badge_occ,
        LayoutBox {
            x: 112.0,
            y: 224.0,
            width: 40.0,
            height: 20.0,
            render_x: 112.0,
            render_y: 224.0,
            render_width: 40.0,
            render_height: 20.0,
        },
    );
    resolved.layout.insert(
        label_occ,
        LayoutBox {
            x: 140.0,
            y: 208.0,
            width: 60.0,
            height: 18.0,
            render_x: 140.0,
            render_y: 208.0,
            render_width: 60.0,
            render_height: 18.0,
        },
    );

    let gpui = get_design_context(&doc, &resolved, "canvas", Some("gpui"), None).unwrap();
    assert!(gpui.code.contains(".relative()"), "{}", gpui.code);
    assert_eq!(gpui.code.matches(".absolute()").count(), 2, "{}", gpui.code);
    assert!(gpui.code.contains(".left(px(12))"), "{}", gpui.code);
    assert!(gpui.code.contains(".top(px(24))"), "{}", gpui.code);
    assert!(gpui.code.contains(".left(px(40))"), "{}", gpui.code);
    assert!(gpui.code.contains(".top(px(8))"), "{}", gpui.code);

    let react =
        get_design_context(&doc, &resolved, "canvas", Some("react-tailwind"), None).unwrap();
    assert!(
        react
            .code
            .contains("className=\"relative w-[200px] h-[120px]\""),
        "{}",
        react.code
    );
    assert!(
        react.code.contains("absolute left-[12px] top-[24px]"),
        "{}",
        react.code
    );
    assert!(
        react.code.contains("absolute left-[40px] top-[8px]"),
        "{}",
        react.code
    );

    let swift = get_design_context(&doc, &resolved, "canvas", Some("swiftui"), None).unwrap();
    assert!(
        swift.code.contains("ZStack(alignment: .topLeading) {"),
        "{}",
        swift.code
    );
    assert!(
        swift.code.contains(".offset(x: 12, y: 24)"),
        "{}",
        swift.code
    );
    assert!(
        swift.code.contains(".offset(x: 40, y: 8)"),
        "{}",
        swift.code
    );

    let compose =
        get_design_context(&doc, &resolved, "canvas", Some("kotlin-compose"), None).unwrap();
    assert!(
        compose.code.contains(".offset(x = 12.dp, y = 24.dp)"),
        "{}",
        compose.code
    );
    assert!(
        compose
            .code
            .contains("modifier = Modifier.offset(x = 40.dp, y = 8.dp)"),
        "{}",
        compose.code
    );

    if let Some(inst) = resolved.instances.get_mut(&canvas_occ) {
        inst.effective_node.auto_layout = Some(AutoLayout {
            mode: LayoutMode::None,
            ..AutoLayout::default()
        });
    }
    let gpui_none = get_design_context(&doc, &resolved, "canvas", Some("gpui"), None).unwrap();
    assert!(gpui_none.code.contains(".relative()"), "{}", gpui_none.code);
    assert_eq!(
        gpui_none.code.matches(".absolute()").count(),
        2,
        "{}",
        gpui_none.code
    );

    let (mut card_doc, mut card_resolved) = build_card_fixture();
    let pin = NodeRecord {
        id: NodeId::new("card.pin"),
        parent: Some(NodeId::new("card")),
        kind: NodeKind::Frame,
        name: "Pin".to_owned(),
        width: 16.0,
        height: 16.0,
        layout_positioning_absolute: true,
        ..NodeRecord::default()
    };
    card_doc.nodes.insert(NodeId::new("card.pin"), pin.clone());
    let pin_occ = OccurrenceId::new("card/pin");
    card_resolved.instances.insert(
        pin_occ.clone(),
        ExpandedInstance {
            occurrence_id: pin_occ.clone(),
            source_node_id: NodeId::new("card.pin"),
            component_id: None,
            parent: Some(OccurrenceId::new("card")),
            children: Vec::new(),
            effective_node: pin,
        },
    );
    if let Some(card_inst) = card_resolved.instances.get_mut(&OccurrenceId::new("card")) {
        card_inst.children.push(pin_occ.clone());
    }
    card_resolved.layout.insert(
        pin_occ,
        LayoutBox {
            x: 25.0,
            y: 35.0,
            width: 16.0,
            height: 16.0,
            render_x: 25.0,
            render_y: 35.0,
            render_width: 16.0,
            render_height: 16.0,
        },
    );

    let auto_gpui =
        get_design_context(&card_doc, &card_resolved, "card", Some("gpui"), None).unwrap();
    assert!(auto_gpui.code.contains(".relative()"), "{}", auto_gpui.code);
    assert_eq!(
        auto_gpui.code.matches(".absolute()").count(),
        1,
        "{}",
        auto_gpui.code
    );
    assert!(
        auto_gpui.code.contains(".left(px(15))"),
        "{}",
        auto_gpui.code
    );
    assert!(
        auto_gpui.code.contains(".top(px(15))"),
        "{}",
        auto_gpui.code
    );

    let auto_react = get_design_context(
        &card_doc,
        &card_resolved,
        "card",
        Some("react-tailwind"),
        None,
    )
    .unwrap();
    assert!(auto_react.code.contains("relative"), "{}", auto_react.code);
    assert_eq!(
        auto_react.code.matches("absolute left-[").count(),
        1,
        "{}",
        auto_react.code
    );
    assert!(
        auto_react.code.contains("absolute left-[15px] top-[15px]"),
        "{}",
        auto_react.code
    );

    let auto_swift =
        get_design_context(&card_doc, &card_resolved, "card", Some("swiftui"), None).unwrap();
    assert_eq!(
        auto_swift.code.matches(".offset(x:").count(),
        1,
        "{}",
        auto_swift.code
    );
    assert!(
        auto_swift.code.contains(".offset(x: 15, y: 15)"),
        "{}",
        auto_swift.code
    );

    let auto_compose = get_design_context(
        &card_doc,
        &card_resolved,
        "card",
        Some("kotlin-compose"),
        None,
    )
    .unwrap();
    assert_eq!(
        auto_compose.code.matches(".offset(x =").count(),
        1,
        "{}",
        auto_compose.code
    );
    assert!(
        auto_compose.code.contains(".offset(x = 15.dp, y = 15.dp)"),
        "{}",
        auto_compose.code
    );
}

#[test]
fn f46_gpui_escapes_rust_keyword_fn_names_and_emits_empty_for_hidden_root() {
    let (doc, mut resolved) = build_card_fixture();

    for (layer_name, expected_fn) in [
        ("Type", "type_node"),
        ("Self", "self_node"),
        ("Match", "match_node"),
        ("Gen", "gen_node"),
    ] {
        if let Some(inst) = resolved.instances.get_mut(&OccurrenceId::new("card")) {
            inst.effective_node.name = layer_name.to_owned();
        }
        let gpui = get_design_context(&doc, &resolved, "card", Some("gpui"), None).unwrap();
        let expected_sig = format!("pub fn {expected_fn}() -> impl IntoElement {{");
        assert!(
            gpui.code.contains(&expected_sig),
            "expected `{expected_sig}` for layer `{layer_name}`, got:\n{}",
            gpui.code
        );
        let bad_sig = format!("pub fn {}()", layer_name.to_ascii_lowercase());
        assert!(
            !gpui.code.contains(&bad_sig),
            "must not emit keyword fn `{bad_sig}`:\n{}",
            gpui.code
        );
        if layer_name == "Self" {
            let swift = get_design_context(&doc, &resolved, "card", Some("swiftui"), None).unwrap();
            assert!(
                swift.code.contains("struct SelfNode: View {"),
                "{}",
                swift.code
            );
            assert!(!swift.code.contains("struct Self:"), "{}", swift.code);
        }
    }

    if let Some(inst) = resolved.instances.get_mut(&OccurrenceId::new("card")) {
        inst.effective_node.name = "Status Card".to_owned();
        inst.effective_node.visible = false;
    }
    let gpui = get_design_context(&doc, &resolved, "card", Some("gpui"), None).unwrap();
    assert!(gpui.code.contains("// hidden: card"), "{}", gpui.code);
    assert!(gpui.code.contains("    gpui::Empty\n}"), "{}", gpui.code);

    let swift = get_design_context(&doc, &resolved, "card", Some("swiftui"), None).unwrap();
    assert!(swift.code.contains("// hidden: card"), "{}", swift.code);
    assert!(
        swift.code.contains("        EmptyView()\n    }\n}"),
        "{}",
        swift.code
    );
}
