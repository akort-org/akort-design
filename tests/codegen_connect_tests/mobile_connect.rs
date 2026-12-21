use std::collections::BTreeMap;

use akort_design::codegen::{
    TargetFramework, collect_subtree_code_connect, get_code_connect_map, get_code_connect_map_mcp,
    get_design_context, get_design_context_mcp, validate_code_connect_source,
};
use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, CodeConnectEntry, CodeConnectLabel, ColorRgba, ExpandedInstance,
    McpStructuredContent, NodeId, NodeKind, NodeRecord, OccurrenceId, Paint, PaintKind,
    ResolvedView, Stroke, VariableBindings, VariableValue,
};

use crate::common::build_card_fixture;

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
    match mcp.structured_content() {
        McpStructuredContent::DesignContext(ctx) => {
            assert_eq!(ctx.framework, "SwiftUi");
            assert_eq!(ctx.language, "swift");
            assert!(ctx.code_connect_hints.contains_key("card"));
        }
        other => panic!("expected McpStructuredContent::DesignContext, got {other:?}"),
    }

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
    match mcp.structured_content() {
        McpStructuredContent::CodeConnectMap(map) => {
            assert!(map.contains_key("card"));
            assert!(!map.contains_key("card.title"));
        }
        other => panic!("expected McpStructuredContent::CodeConnectMap, got {other:?}"),
    }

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
    let map = match mcp.structured_content() {
        McpStructuredContent::CodeConnectMap(map) => map,
        other => panic!("expected McpStructuredContent::CodeConnectMap, got {other:?}"),
    };
    assert_eq!(map.len(), 3);
    let wire_val: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(mcp.structured_content()).expect("serialize"))
            .expect("parse wire json");
    let wire_root = wire_val
        .as_object()
        .expect("structured_content must serialize as JSON object");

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
        let entry = map.get(key).expect("entry must exist");
        assert_eq!(entry.source, expected_source);
        assert_eq!(entry.component_name, expected_name);
        assert_eq!(entry.label, expected_label);
        let wire_entry = wire_root
            .get(key)
            .and_then(|v| v.as_object())
            .expect("wire entry must be JSON object");
        let mut keys: Vec<&str> = wire_entry.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec!["componentName", "label", "source"],
            "MCP entry `{key}` must match frozen wire shape with zero extra snake_case keys"
        );
        assert_eq!(wire_entry["source"], expected_source);
        assert_eq!(wire_entry["componentName"], expected_name);
        assert_eq!(wire_entry["label"], expected_label);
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
