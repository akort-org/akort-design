use std::collections::BTreeMap;

use akort_design::codegen::{TargetFramework, get_design_context, select_framework};
use akort_design::ir::{
    AkDesignDocument, AutoLayout, ColorRgba, LayoutMode, NodeId, NodeKind, NodeRecord,
    OccurrenceId, Padding, Paint, PaintKind, ResolvedView, Stroke, TextData, TextStyle,
    VariableBindings, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
};
use akort_design::variables::{TokenExportFormat, export_tokens, resolve_tokens};

use crate::common::build_card_fixture;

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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
