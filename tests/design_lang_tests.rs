#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt::Write as _;

use akort_design::error::{DesignError, ErrorCode};
use akort_design::fixtures;
use akort_design::ir::{
    AkDesignDocument, Align, BlendMode, BooleanOp, CodeConnectLabel, ColorRgba, ComponentPropDef,
    ComponentPropType, DocumentColorProfile, Effect, EffectKind, GradientStop, GridTrack,
    ImageScaleMode, InstanceOverride, Justify, LayoutMode, LetterSpacing, LineHeight, MaskKind,
    ModuleKind, NodeId, NodeKind, NodeRecord, OverrideValue, PageMeta, Paint, PaintKind, ParseMode,
    SharedStyleKind, SizingMode, SourceId, StrokeAlign, StrokeCap, StrokeJoin, TextAlign,
    Transform2D, VariableType, VariableValue, VectorData, is_valid_source_id,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser, TokenKind, lex};
use akort_design::limits::{MAX_ARTBOARDS, MAX_AST_DEPTH, MAX_POLYGON_SIDES, MAX_SOURCE_BYTES};
use akort_design::traits::{DesignFormatter, DesignParser};

#[test]
fn minimal_fixture_parses_strict_and_roundtrips_idempotently() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = fixtures::minimal_akdesign_source();

    let parsed = parser
        .parse_with_file(src, Some("minimal.akdesign"), ParseMode::Strict)
        .expect("minimal.akdesign must parse in strict mode");

    assert_eq!(parsed.kind, ModuleKind::SingleFile);
    assert_eq!(parsed.rel_path, "minimal.akdesign");
    assert_eq!(parsed.document.name, "Akort Dashboard");
    assert_eq!(parsed.document.version, 1);
    assert_eq!(parsed.document.pages.len(), 1);
    assert_eq!(
        parsed.document.pages[0].root_children,
        vec![NodeId::new("dashboard")]
    );
    assert_eq!(parsed.document.nodes.len(), 5);
    assert_eq!(parsed.spans.len(), 5);

    let theme = parsed
        .document
        .collections
        .get("Theme")
        .expect("Theme collection missing");
    assert_eq!(theme.default_mode, "dark");
    assert_eq!(theme.modes.len(), 2);
    assert_eq!(theme.variables.len(), 7);
    assert_eq!(
        theme.variables["bg.surface"].values_by_mode.get("light"),
        Some(&VariableValue::Color(
            ColorRgba::from_hex("#ffffff").unwrap()
        ))
    );
    assert_eq!(
        theme.variables["opacity.dim"].values_by_mode.get("dark"),
        Some(&VariableValue::Float(0.65))
    );

    let cc = parsed
        .document
        .code_connect
        .get("header")
        .expect("header code-connect missing");
    assert_eq!(cc.component_name, "DashboardHeader");
    assert_eq!(cc.label, CodeConnectLabel::Gpui);

    let dashboard = parsed
        .document
        .nodes
        .get(&NodeId::new("dashboard"))
        .expect("dashboard node missing");
    assert_eq!(dashboard.kind, NodeKind::Frame);
    assert!(dashboard.is_artboard);
    assert_eq!(dashboard.width, 1440.0);
    assert_eq!(dashboard.height, 900.0);
    assert_eq!(dashboard.children.len(), 2);

    let header = parsed
        .document
        .nodes
        .get(&NodeId::new("header"))
        .expect("header node missing");
    assert_eq!(header.layout_sizing_h, SizingMode::Fill);
    assert_eq!(header.layout_sizing_v, SizingMode::Hug);
    assert_eq!(
        header.variable_bindings.fields.get("corner_radii"),
        Some(&"card".to_owned())
    );
    let al = header.auto_layout.as_ref().expect("header auto_layout");
    assert_eq!(al.mode, LayoutMode::Horizontal);
    assert_eq!(al.justify, Justify::SpaceBetween);
    assert_eq!(al.align_items, Align::Center);

    let icon = parsed
        .document
        .nodes
        .get(&NodeId::new("header.logo-icon"))
        .expect("icon missing");
    assert_eq!(icon.kind, NodeKind::Icon);
    assert_eq!(icon.icon_name.as_deref(), Some("orbit"));
    assert_eq!(icon.width, 20.0);
    assert_eq!(icon.height, 20.0);

    let title = parsed
        .document
        .nodes
        .get(&NodeId::new("header.title"))
        .expect("title missing");
    assert_eq!(title.kind, NodeKind::Text);
    let td = title.text.as_ref().expect("text data missing");
    assert_eq!(td.content, "Akort");
    assert_eq!(td.default_style.font.family, "Inter");
    assert_eq!(td.default_style.font.weight, 600);
    assert_eq!(td.default_style.font_size, 18.0);
    assert_eq!(
        td.default_style.color_token.as_deref(),
        Some("text.primary")
    );

    let fmt_doc = formatter.format(&parsed.document);
    assert!(fmt_doc.ends_with('\n'));
    let reparsed_doc = parser
        .parse(&fmt_doc, ParseMode::Strict)
        .expect("formatted doc must re-parse");
    assert_eq!(reparsed_doc.document, parsed.document);
    assert_eq!(formatter.format(&reparsed_doc.document), fmt_doc);

    let fmt_mod = formatter
        .format_module(&parsed)
        .expect("format_module must succeed");
    let reparsed_mod = parser
        .parse(&fmt_mod, ParseMode::Strict)
        .expect("formatted module must re-parse");
    assert_eq!(reparsed_mod.document, parsed.document);
    assert_eq!(formatter.format_module(&reparsed_mod).unwrap(), fmt_mod);
}

#[test]
fn strict_mode_rejects_missing_invalid_and_duplicate_ids_with_exact_locations() {
    let parser = AkDesignParser::new();

    let missing_id = "design \"App\" version=1 {\n  artboard \"Home\" w=100 h=100\n}\n";
    let err = parser
        .parse_with_file(missing_id, Some("missing.akdesign"), ParseMode::Strict)
        .unwrap_err();
    match err {
        DesignError::Parse(diag) => {
            assert_eq!(diag.file.as_deref(), Some("missing.akdesign"));
            assert_eq!(diag.line, 2);
            assert_eq!(diag.col, 3);
            assert!(diag.message.contains("missing required `id`"));
        }
        other => panic!("expected Parse error, got {other:?}"),
    }

    let bad_id = "design \"App\" version=1 {\n  rect \"Box\" id=\"Bad_ID\" w=10 h=10\n}\n";
    let err = parser
        .parse_with_file(bad_id, Some("bad.akdesign"), ParseMode::Strict)
        .unwrap_err();
    match err {
        DesignError::Parse(diag) => {
            assert_eq!(diag.file.as_deref(), Some("bad.akdesign"));
            assert_eq!(diag.line, 2);
            assert_eq!(diag.col, 17);
            assert!(diag.message.contains("invalid SourceId"));
        }
        other => panic!("expected Parse error, got {other:?}"),
    }

    let dup_id = "design \"App\" version=1 {\n  rect \"A\" id=\"dup\" w=10 h=10\n  rect \"B\" id=\"dup\" w=10 h=10\n}\n";
    let err = parser
        .parse_with_file(dup_id, Some("dup.akdesign"), ParseMode::Strict)
        .unwrap_err();
    match err {
        DesignError::Parse(diag) => {
            assert_eq!(diag.file.as_deref(), Some("dup.akdesign"));
            assert_eq!(diag.line, 3);
            assert_eq!(diag.col, 15);
            assert!(diag.message.contains("duplicate node id `dup`"));
        }
        other => panic!("expected Parse error, got {other:?}"),
    }
}

#[test]
fn draft_assign_ids_backfills_deterministically_and_disambiguates_collisions() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
design "Draft" version=1 {
  artboard "Foo" w=800 h=600 {
    frame "Foo" w=100 h=100 {
      rect "Foo" w=50 h=50
    }
    text "123 Numeric"
  }
}
"#;

    let parsed = parser
        .parse(src, ParseMode::DraftAssignIds)
        .expect("draft mode must assign missing IDs");

    assert!(parsed.document.nodes.contains_key(&NodeId::new("foo")));
    assert!(parsed.document.nodes.contains_key(&NodeId::new("foo-2")));
    assert!(parsed.document.nodes.contains_key(&NodeId::new("foo-3")));
    assert!(
        parsed
            .document
            .nodes
            .contains_key(&NodeId::new("text-123-numeric"))
    );

    for (id, node) in &parsed.document.nodes {
        assert!(is_valid_source_id(id.as_str()));
        assert_eq!(node.id, *id);
        assert_eq!(
            node.source_id.as_ref().map(SourceId::as_str),
            Some(id.as_str())
        );
        assert!(parsed.spans.contains_key(id));
    }

    let root = &parsed.document.nodes[&NodeId::new("foo")];
    assert_eq!(
        root.children,
        vec![NodeId::new("foo-2"), NodeId::new("text-123-numeric")]
    );
    let mid = &parsed.document.nodes[&NodeId::new("foo-2")];
    assert_eq!(mid.parent, Some(NodeId::new("foo")));
    assert_eq!(mid.children, vec![NodeId::new("foo-3")]);
    assert_eq!(
        parsed.document.pages[0].root_children,
        vec![NodeId::new("foo")]
    );

    let formatted = formatter.format_module(&parsed).unwrap();
    let strict_reparse = parser
        .parse(&formatted, ParseMode::Strict)
        .expect("formatted draft must pass strict mode");
    assert_eq!(strict_reparse.document, parsed.document);

    let dup_explicit =
        "design \"D\" version=1 {\n  rect \"A\" id=\"same\"\n  rect \"B\" id=\"same\"\n}\n";
    let err = parser
        .parse(dup_explicit, ParseMode::DraftAssignIds)
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::ParseError);
}

#[test]
fn formatter_assign_missing_ids_directly_updates_references() {
    let formatter = AkDesignFormatter::new();
    let mut nodes = BTreeMap::new();
    nodes.insert(
        NodeId::new(""),
        NodeRecord {
            id: NodeId::new(""),
            name: "Card".to_owned(),
            kind: NodeKind::Frame,
            children: vec![NodeId::new("__missing_1")],
            ..NodeRecord::default()
        },
    );
    nodes.insert(
        NodeId::new("__missing_1"),
        NodeRecord {
            id: NodeId::new("__missing_1"),
            parent: Some(NodeId::new("")),
            name: "Card".to_owned(),
            kind: NodeKind::Text,
            ..NodeRecord::default()
        },
    );
    let mut doc = AkDesignDocument {
        name: "Direct".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: NodeId::new("page.default"),
            name: "Page 1".to_owned(),
            background: None,
            root_children: vec![NodeId::new("")],
        }],
        nodes,
        ..AkDesignDocument::default()
    };

    formatter.assign_missing_ids(&mut doc);
    assert_eq!(doc.pages[0].root_children, vec![NodeId::new("card")]);
    let parent = doc.nodes.get(&NodeId::new("card")).expect("card assigned");
    assert_eq!(parent.children, vec![NodeId::new("card-2")]);
    let child = doc
        .nodes
        .get(&NodeId::new("card-2"))
        .expect("card-2 assigned");
    assert_eq!(child.parent, Some(NodeId::new("card")));
}

#[test]
fn lossless_import_preserves_raw_ids_and_display_names() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
design "Imported Fig" version=1 {
  artboard "Header / Primary (v2)" id="12:34" w=1200 h=80 {
    text "Hello — World" id="12:35" name="Title / Main" font="Inter" size=20
    rect "Valid Kebab" id="valid.kebab-1" w=10 h=10
  }
}
"#;

    let parsed = parser
        .parse(src, ParseMode::LosslessImport)
        .expect("lossless import must accept non-kebab IDs");

    let ab = &parsed.document.nodes[&NodeId::new("12:34")];
    assert_eq!(ab.name, "Header / Primary (v2)");
    assert!(ab.source_id.is_none());

    let txt = &parsed.document.nodes[&NodeId::new("12:35")];
    assert_eq!(txt.name, "Title / Main");
    assert_eq!(txt.text.as_ref().unwrap().content, "Hello — World");
    assert!(txt.source_id.is_none());

    let valid = &parsed.document.nodes[&NodeId::new("valid.kebab-1")];
    assert_eq!(
        valid.source_id.as_ref().map(SourceId::as_str),
        Some("valid.kebab-1")
    );

    let formatted = formatter.format(&parsed.document);
    let reparsed = parser
        .parse(&formatted, ParseMode::LosslessImport)
        .expect("formatted lossless doc must re-parse in LosslessImport");
    assert_eq!(reparsed.document, parsed.document);

    let dup = "design \"X\" version=1 {\n  rect \"A\" id=\"1:2\"\n  rect \"B\" id=\"1:2\"\n}\n";
    assert_eq!(
        parser
            .parse(dup, ParseMode::LosslessImport)
            .unwrap_err()
            .code(),
        ErrorCode::ParseError
    );
}

#[test]
fn format_module_preserves_uses_slots_slot_fills_and_preservation_ref() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
use "components/button" as btn
use "tokens/theme" as theme

design "Modular App" version=1 color-profile=display-p3 {
  preservation ".akdesign/preserved.json"

  component "Card" id="card" w=320 h=200 {
    prop "elevated" type=boolean default=true
    slot "header"
    slot "body" {
      text "Default body" id="card.default-body"
    }
  }

  artboard "Screen" id="screen" w=1440 h=900 {
    instance "Card" id="screen.card" component="card" {
      override "card.default-body" text="Custom"
      slot "body" {
        text "Injected content" id="screen.card.injected"
      }
    }
  }
}
"#;

    let parsed = parser
        .parse(src, ParseMode::Strict)
        .expect("modular file must parse");
    assert_eq!(
        parsed.document.color_profile,
        DocumentColorProfile::DisplayP3
    );
    assert_eq!(
        parsed.preservation_ref.as_deref(),
        Some(".akdesign/preserved.json")
    );
    assert_eq!(parsed.uses.len(), 2);
    assert_eq!(parsed.uses[0].alias, "btn");
    assert_eq!(parsed.uses[1].alias, "theme");

    let card_slots = parsed.slots.get(&NodeId::new("card")).expect("card slots");
    assert_eq!(card_slots.len(), 2);
    assert_eq!(card_slots[0].name, "header");
    assert!(card_slots[0].default_children.is_empty());
    assert_eq!(card_slots[1].name, "body");
    assert_eq!(
        card_slots[1].default_children,
        vec![NodeId::new("card.default-body")]
    );

    let inst_fills = parsed
        .slot_fills
        .get(&NodeId::new("screen.card"))
        .expect("instance slot_fills");
    assert_eq!(inst_fills.len(), 1);
    assert_eq!(inst_fills[0].slot_name, "body");
    assert_eq!(
        inst_fills[0].children,
        vec![NodeId::new("screen.card.injected")]
    );

    let formatted = formatter.format_module(&parsed).unwrap();
    let reparsed = parser
        .parse(&formatted, ParseMode::Strict)
        .expect("formatted module must re-parse");

    assert_eq!(reparsed.document, parsed.document);
    assert_eq!(reparsed.preservation_ref, parsed.preservation_ref);
    assert_eq!(reparsed.slots, parsed.slots);
    assert_eq!(reparsed.slot_fills, parsed.slot_fills);
    assert_eq!(reparsed.uses.len(), parsed.uses.len());
    for (a, b) in reparsed.uses.iter().zip(parsed.uses.iter()) {
        assert_eq!(a.module_path, b.module_path);
        assert_eq!(a.alias, b.alias);
    }
    assert_eq!(formatter.format_module(&reparsed).unwrap(), formatted);
}

#[test]
fn comprehensive_keyword_coverage_roundtrip() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
use "tokens/primitives" as prim

design "Kitchen Sink" version=2 {
  tokens "Theme" modes=[dark, light] {
    color bg.base = #0f1115 light=#ffffff description="Base surface"
    color bg.alias = $bg.base light=alias("Primitives", "white")
    float spacing.lg = 24
    string brand.name = "Akort"
    bool feature.beta = true light=false
  }

  theme-override "Theme" mode=high-contrast {
    color bg.base = #000000
    spacing.lg = 32
  }

  styles {
    paint "surface/brand" fill=#3b82f6
    paint "surface/grad" {
      fill linear(#3b82f6 0, #9333ea 1)
    }
    text "type/h1" font="Inter" weight=700 size=28 line-height=120% letter-spacing=-0.5 color=#ffffff
    effect "elev/card" {
      shadow x=0 y=8 blur=24 spread=-4 color=#00000066 behind=true
    }
    grid "grid/12"
  }

  code-connect "btn.primary" source="src/ui/button.rs" component="Button" label="React" {
    prop "label" = "children"
    prop "variant" = "intent"
  }

  page "Components" id="page.components" bg=#0b0d12 {
    section "Buttons" id="sec.buttons" w=800 h=400 {
      component-set "ButtonSet" id="btn.set" layout=row gap=12 {
        component "Primary" id="btn.primary" w=160 h=44 radius=[8, 8, 8, 8] corner-smoothing=0.6 blend=normal opacity=0.95 clip=true {
          fill linear($bg.base 0, #3b82f6 1) opacity=0.9
          fill radial(#ffffff40 0, #00000000 1) blend=overlay
          fill angular(#ff0000 0, #00ff00 0.5, #0000ff 1)
          fill diamond(#111111 0, #eeeeee 1)
          fill image "sha256:abc123" scale=fit scaling-factor=0.5
          stroke #3b82f6 weight=2 align=center cap=round join=round miter=6 dash=[4, 2]
          shadow x=0 y=2 blur=8 spread=0 color=#00000040
          inner-shadow x=0 y=1 blur=2 spread=0 color=#ffffff20
          blur 4
          backdrop-blur 12
          mode "Theme" = light
          bind gap = $spacing.lg
          style custom-key = @prim.accent
          prop "variant" type=variant default="primary" options=["primary", "ghost"]
          prop "disabled" type=boolean default=false
          prop "icon" type=instance-swap default="icon.check"
          prop "label" type=text default="Submit"
          text "Submit" id="btn.primary.label" font="Inter" weight=600 size=14 align=center text-style=@type.h1 {
            span start=0 end=3 font="Inter" weight=700 size=14 color=#ffffff
          }
        }
      }
    }
  }

  page "Shapes" id="page.shapes" {
    artboard "Canvas" id="canvas" w=1024 h=768 layout=grid cols=[1fr, 200, auto, hug] rows=[auto, 1fr] {
      group "VectorGroup" id="grp.vec" x=10 y=20 rotation=15 flip-x=true flip-y=false {
        boolean "Cutout" id="bool.cut" op=subtract {
          rect "Box" id="shape.rect" w=100 h=100 fill=#ff0000 mask=alpha
          ellipse "Hole" id="shape.ellipse" w=40 h=40 arc=[0, 6.28, 0.5] mask=vector
        }
        line "Rule" id="shape.line" w=200 h=1
        polygon "Hex" id="shape.poly" w=60 h=60 sides=6
        star "Badge" id="shape.star" w=60 h=60 points=5 inner-radius=0.45
        vector "Arrow" id="shape.vec" path="M0 0 L10 10 Z" winding="evenodd" mask=luminance
        icon "star" id="shape.icon" size=24 color=#f59e0b
        image "hero.png" id="shape.img" w=320 h=180
        instance "Button" id="inst.btn" component="btn.primary" grow=1 position=absolute grid-row=1 grid-col=2 row-span=2 col-span=1 {
          override "btn.primary.label" text="Go"
          override "shape.icon" icon="arrow-right"
          override "shape.img" image="alt.png"
          override "shape.line" visible=false
          override "shape.rect" fill=#22c55e
          override "disabled" prop=true
        }
      }
    }
  }
}
"#;

    let parsed = parser
        .parse(src, ParseMode::Strict)
        .expect("comprehensive fixture must parse");

    let theme = &parsed.document.collections["Theme"];
    assert_eq!(theme.modes.len(), 3);
    assert_eq!(
        theme.variables["bg.base"]
            .values_by_mode
            .get("high-contrast"),
        Some(&VariableValue::Color(
            ColorRgba::from_hex("#000000").unwrap()
        ))
    );
    assert_eq!(theme.variables["brand.name"].var_type, VariableType::String);
    assert_eq!(
        theme.variables["feature.beta"].var_type,
        VariableType::Boolean
    );

    assert_eq!(parsed.document.styles.len(), 5);
    assert_eq!(
        parsed.document.styles["surface/brand"].kind,
        SharedStyleKind::Paint
    );
    assert_eq!(
        parsed.document.styles["type/h1"]
            .text_style
            .as_ref()
            .unwrap()
            .line_height,
        LineHeight::Percent(120.0)
    );
    assert_eq!(
        parsed.document.styles["type/h1"]
            .text_style
            .as_ref()
            .unwrap()
            .letter_spacing,
        LetterSpacing::Pixels(-0.5)
    );
    assert_eq!(
        parsed.document.styles["grid/12"].kind,
        SharedStyleKind::Grid
    );

    let cc = &parsed.document.code_connect["btn.primary"];
    assert_eq!(cc.label, CodeConnectLabel::React);
    assert_eq!(
        cc.prop_map.get("label").map(String::as_str),
        Some("children")
    );

    let btn = &parsed.document.nodes[&NodeId::new("btn.primary")];
    assert_eq!(btn.blend_mode, BlendMode::Normal);
    assert!(btn.clips_content);
    assert_eq!(btn.fills.len(), 5);
    assert!(matches!(
        btn.fills[0].kind,
        PaintKind::GradientLinear { .. }
    ));
    assert!(matches!(
        btn.fills[1].kind,
        PaintKind::GradientRadial { .. }
    ));
    assert!(matches!(
        btn.fills[2].kind,
        PaintKind::GradientAngular { .. }
    ));
    assert!(matches!(
        btn.fills[3].kind,
        PaintKind::GradientDiamond { .. }
    ));
    assert!(matches!(
        btn.fills[4].kind,
        PaintKind::Image {
            scale_mode: ImageScaleMode::Fit,
            ..
        }
    ));
    assert_eq!(btn.strokes.len(), 1);
    assert_eq!(btn.strokes[0].align, StrokeAlign::Center);
    assert_eq!(btn.strokes[0].cap, StrokeCap::Round);
    assert_eq!(btn.strokes[0].join, StrokeJoin::Round);
    assert_eq!(btn.strokes[0].dash_pattern, vec![4.0, 2.0]);
    assert_eq!(btn.effects.len(), 4);
    assert!(matches!(btn.effects[0].kind, EffectKind::DropShadow { .. }));
    assert!(matches!(
        btn.effects[1].kind,
        EffectKind::InnerShadow { .. }
    ));
    assert!(matches!(btn.effects[2].kind, EffectKind::LayerBlur { .. }));
    assert!(matches!(
        btn.effects[3].kind,
        EffectKind::BackgroundBlur { .. }
    ));
    assert_eq!(
        btn.pinned_modes.get("Theme").map(String::as_str),
        Some("light")
    );
    assert_eq!(
        btn.variable_bindings.fields.get("gap").map(String::as_str),
        Some("spacing.lg")
    );
    assert_eq!(
        btn.component_props["variant"].prop_type,
        ComponentPropType::Variant
    );
    assert_eq!(
        btn.component_props["icon"].prop_type,
        ComponentPropType::InstanceSwap
    );

    let lbl = &parsed.document.nodes[&NodeId::new("btn.primary.label")];
    assert_eq!(lbl.text.as_ref().unwrap().align, TextAlign::Center);
    assert_eq!(lbl.text.as_ref().unwrap().runs.len(), 1);
    assert_eq!(
        lbl.style_refs.get("text").map(String::as_str),
        Some("type.h1")
    );

    let canvas = &parsed.document.nodes[&NodeId::new("canvas")];
    assert_eq!(
        canvas.auto_layout.as_ref().unwrap().grid_columns,
        vec![
            GridTrack::Fr(1.0),
            GridTrack::Fixed(200.0),
            GridTrack::Auto,
            GridTrack::Hug,
        ]
    );
    assert_eq!(
        parsed.document.nodes[&NodeId::new("bool.cut")].boolean_op,
        Some(BooleanOp::Subtract)
    );
    assert_eq!(
        parsed.document.nodes[&NodeId::new("shape.rect")].mask_kind,
        Some(MaskKind::Alpha)
    );
    assert_eq!(
        parsed.document.nodes[&NodeId::new("shape.ellipse")].mask_kind,
        Some(MaskKind::Vector)
    );
    assert_eq!(
        parsed.document.nodes[&NodeId::new("shape.vec")].mask_kind,
        Some(MaskKind::Luminance)
    );

    let inst = &parsed.document.nodes[&NodeId::new("inst.btn")];
    assert_eq!(inst.instance_overrides.len(), 6);
    assert!(matches!(
        inst.instance_overrides[0].value,
        OverrideValue::Text(_)
    ));
    assert!(matches!(
        inst.instance_overrides[5].value,
        OverrideValue::Property(serde_json::Value::Bool(true))
    ));

    let formatted = formatter.format_module(&parsed).unwrap();
    let reparsed = parser
        .parse(&formatted, ParseMode::Strict)
        .expect("comprehensive formatted output must re-parse");
    assert_eq!(reparsed.document, parsed.document);
    assert_eq!(formatter.format_module(&reparsed).unwrap(), formatted);
}

#[test]
fn split_module_files_parse_without_design_wrapper() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();

    let token_src = "tokens \"Core\" modes=[dark] {\n  color primary = #3b82f6\n}\n";
    let tok_mod = parser.parse(token_src, ParseMode::Strict).unwrap();
    assert_eq!(tok_mod.kind, ModuleKind::Token);
    let tok_fmt = formatter.format_module(&tok_mod).unwrap();
    assert!(!tok_fmt.starts_with("design "));
    assert_eq!(
        parser.parse(&tok_fmt, ParseMode::Strict).unwrap().document,
        tok_mod.document
    );

    let theme_src = "theme-override \"Core\" mode=contrast {\n  color primary = #ffffff\n}\n";
    let theme_mod = parser.parse(theme_src, ParseMode::Strict).unwrap();
    assert_eq!(theme_mod.kind, ModuleKind::Theme);

    let comp_src = "component \"Chip\" id=\"chip\" w=80 h=24\n";
    let comp_mod = parser.parse(comp_src, ParseMode::Strict).unwrap();
    assert_eq!(comp_mod.kind, ModuleKind::Component);

    let screen_src = "artboard \"Login\" id=\"login\" w=1440 h=900\n";
    let screen_mod = parser.parse(screen_src, ParseMode::Strict).unwrap();
    assert_eq!(screen_mod.kind, ModuleKind::Screen);
}

#[test]
fn diagnostics_and_limits_report_exact_locations_and_codes() {
    let parser = AkDesignParser::new();

    let bad_hex = "design \"A\" version=1 {\n  rect \"R\" id=\"r\" fill=#12345g\n}\n";
    match parser
        .parse_with_file(bad_hex, Some("hex.akdesign"), ParseMode::Strict)
        .unwrap_err()
    {
        DesignError::Parse(diag) => {
            assert_eq!(diag.file.as_deref(), Some("hex.akdesign"));
            assert_eq!(diag.line, 2);
            assert_eq!(diag.col, 24);
        }
        other => panic!("expected Parse error, got {other:?}"),
    }

    let non_finite = "design \"A\" version=1 {\n  rect \"R\" id=\"r\" w=1e999\n}\n";
    assert_eq!(
        parser
            .parse(non_finite, ParseMode::Strict)
            .unwrap_err()
            .code(),
        ErrorCode::ParseError
    );

    let unterminated_str = "design \"A\" version=1 {\n  text \"oops\n}\n";
    match parser
        .parse_with_file(unterminated_str, Some("str.akdesign"), ParseMode::Strict)
        .unwrap_err()
    {
        DesignError::Parse(diag) => {
            assert_eq!(diag.file.as_deref(), Some("str.akdesign"));
            assert_eq!(diag.line, 2);
            assert_eq!(diag.col, 8);
            assert!(diag.message.contains("unterminated string"));
        }
        other => panic!("expected Parse error, got {other:?}"),
    }

    let unterminated_comment = "/* never closed\nframe \"A\" id=\"a\"";
    match lex(unterminated_comment, Some("c.akdesign")).unwrap_err() {
        DesignError::Parse(diag) => {
            assert_eq!(diag.file.as_deref(), Some("c.akdesign"));
            assert_eq!(diag.line, 1);
            assert_eq!(diag.col, 1);
            assert!(diag.message.contains("unterminated block comment"));
        }
        other => panic!("expected Parse error, got {other:?}"),
    }

    let mut deep = String::from("design \"Deep\" version=1 {\n");
    for i in 0..=MAX_AST_DEPTH {
        let _ = writeln!(deep, "frame \"f\" id=\"f-{i}\" {{");
    }
    for _ in 0..=MAX_AST_DEPTH {
        deep.push_str("}\n");
    }
    deep.push_str("}\n");
    match parser.parse(&deep, ParseMode::Strict).unwrap_err() {
        DesignError::LimitExceeded { limit, .. } => assert_eq!(limit, "MAX_AST_DEPTH"),
        other => panic!("expected LimitExceeded(MAX_AST_DEPTH), got {other:?}"),
    }

    let mut many_ab = String::from("design \"Many\" version=1 {\n");
    for i in 0..=MAX_ARTBOARDS {
        let _ = writeln!(many_ab, "  artboard \"A\" id=\"ab-{i}\"");
    }
    many_ab.push_str("}\n");
    match parser.parse(&many_ab, ParseMode::Strict).unwrap_err() {
        DesignError::LimitExceeded { limit, .. } => assert_eq!(limit, "MAX_ARTBOARDS"),
        other => panic!("expected LimitExceeded(MAX_ARTBOARDS), got {other:?}"),
    }

    let huge = " ".repeat(MAX_SOURCE_BYTES + 1);
    match parser.parse(&huge, ParseMode::Strict).unwrap_err() {
        DesignError::LimitExceeded { limit, .. } => assert_eq!(limit, "MAX_SOURCE_BYTES"),
        other => panic!("expected LimitExceeded(MAX_SOURCE_BYTES), got {other:?}"),
    }
}

#[test]
fn lexer_handles_comments_escapes_and_refs() {
    let src =
        "// line comment\n/* block\ncomment */ \"hi\\n\\u{2603}\" $a.b @c.d #abc #11223344 -42.5";
    let tokens = lex(src, None).expect("lex must succeed");
    assert_eq!(
        tokens[0].kind,
        TokenKind::StringLit("hi\n\u{2603}".to_owned())
    );
    assert_eq!(tokens[0].line, 3);
    assert_eq!(tokens[1].kind, TokenKind::TokenRef("a.b".to_owned()));
    assert_eq!(tokens[2].kind, TokenKind::StyleRef("c.d".to_owned()));
    assert_eq!(tokens[3].kind, TokenKind::HexColor("#abc".to_owned()));
    assert_eq!(tokens[4].kind, TokenKind::HexColor("#11223344".to_owned()));
    assert_eq!(tokens[5].kind, TokenKind::Number(-42.5));
    assert_eq!(tokens[6].kind, TokenKind::Eof);
}

#[test]
fn malformed_and_fuzz_corpus_never_panics() {
    let parser = AkDesignParser::new();
    let corpus = [
        "",
        "   \n\t\r\n",
        "{",
        "}",
        "[[[[[",
        "design",
        "design \"\" version=-1 {}",
        "design \"x\" version=1 { tokens \"T\" modes=[a b] {} }",
        "design \"x\" version=1 { frame \"f\" id=\"a\" w= }",
        "design \"x\" version=1 { frame \"f\" id=\"a\" fill=$ }",
        "design \"x\" version=1 { frame \"f\" id=\"a\" fill=@ }",
        "design \"x\" version=1 { frame \"f\" id=\"a\" radius=[1, 2] }",
        "design \"x\" version=1 { text \"hi\" id=\"a\" { span start=10 end=2 } }",
        "design \"x\" version=1 { text \"é\" id=\"a\" { span start=0 end=1 } }",
        "design \"x\" version=1 { code-connect \"a\" }",
        "design \"x\" version=1 { frame \"f\" id=\"a\" { fill linear( } }",
        "design \"x\" version=1 { frame \"f\" id=\"a\" { override \"x\" } }",
        "\"\\u{}\" ",
        "\"\\u{110000}\"",
        "\"\\q\"",
        "#12",
        "#12345",
        "#1234567",
        "$.bad",
        "@bad.",
        "???",
        "\0\0\0",
        "design \"A\" version=1 { frame \"x\" id=\"a\" { prop \"p\" default=[[[[[[[[[[ } }",
    ];

    for input in corpus {
        for mode in [
            ParseMode::Strict,
            ParseMode::DraftAssignIds,
            ParseMode::LosslessImport,
        ] {
            if let Err(err) = parser.parse(input, mode) {
                assert!(matches!(
                    err,
                    DesignError::Parse(_) | DesignError::LimitExceeded { .. }
                ));
            }
        }
    }
}

#[test]
fn slot_formatting_preserves_interleaved_child_order() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
design "Slot Order" version=1 {
  component "Card" id="card" w=320 h=240 {
    text "Before" id="card.before"
    slot "header"
    slot "body" {
      text "In Slot" id="card.in-slot"
    }
    text "After" id="card.after"
    slot "footer"
  }

  artboard "Screen" id="screen" w=800 h=600 {
    instance "Card" id="screen.card" component="card" {
      text "Lead" id="inst.lead"
      slot "body" {
        text "Injected" id="inst.injected"
      }
      text "Trail" id="inst.trail"
    }
  }
}
"#;

    let parsed = parser
        .parse(src, ParseMode::Strict)
        .expect("interleaved slot document must parse");
    assert_eq!(
        parsed.document.nodes[&NodeId::new("card")].children,
        vec![
            NodeId::new("card.before"),
            NodeId::new("card.in-slot"),
            NodeId::new("card.after"),
        ]
    );
    assert_eq!(
        parsed.document.nodes[&NodeId::new("screen.card")].children,
        vec![
            NodeId::new("inst.lead"),
            NodeId::new("inst.injected"),
            NodeId::new("inst.trail"),
        ]
    );

    let fmt_mod = formatter.format_module(&parsed).unwrap();
    let reparsed_mod = parser
        .parse(&fmt_mod, ParseMode::Strict)
        .expect("format_module output must re-parse");
    assert_eq!(reparsed_mod.document, parsed.document);
    assert_eq!(reparsed_mod.slots, parsed.slots);
    assert_eq!(reparsed_mod.slot_fills, parsed.slot_fills);
    assert_eq!(formatter.format_module(&reparsed_mod).unwrap(), fmt_mod);

    let fmt_doc = formatter.format(&parsed.document);
    let reparsed_doc = parser
        .parse(&fmt_doc, ParseMode::Strict)
        .expect("format output must re-parse");
    assert_eq!(reparsed_doc.document, parsed.document);
    assert_eq!(formatter.format(&reparsed_doc.document), fmt_doc);
}

#[test]
fn lossless_rgba_colors_roundtrip_bit_exact() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let precise = ColorRgba::new(0.05882353, 0.09019608, 0.16470589, 0.35);
    let extended = ColorRgba::new(1.125, 0.25, -0.05, 0.35);
    let exact_hex = ColorRgba::from_hex("#3b82f6").unwrap();

    let base_src = r#"
design "Precision Colors" version=1 {
  tokens "Palette" modes=[dark] {
    color tint = #000000
  }

  page "Main" id="page.main" bg=#000000 {
    frame "Card" id="card" w=200 h=100 {
      rect "FillBox" id="box.fill" w=100 h=50 fill=#000000
      text "Label" id="label" color=#000000
    }
  }
}
"#;
    let mut doc = parser
        .parse(base_src, ParseMode::Strict)
        .expect("base color doc must parse")
        .document;

    doc.collections
        .get_mut("Palette")
        .unwrap()
        .variables
        .get_mut("tint")
        .unwrap()
        .values_by_mode
        .insert("dark".to_owned(), VariableValue::Color(precise));
    doc.pages[0].background = Some(precise);

    let card = doc.nodes.get_mut(&NodeId::new("card")).unwrap();
    card.fills.push(Paint {
        kind: PaintKind::GradientLinear {
            stops: vec![
                GradientStop {
                    position: 0.0,
                    color: precise,
                    token_ref: None,
                },
                GradientStop {
                    position: 1.0,
                    color: exact_hex,
                    token_ref: None,
                },
            ],
            transform: Transform2D::identity(),
        },
        ..Paint::default()
    });
    card.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: precise,
            offset_x: 0.0,
            offset_y: 4.0,
            radius: 12.0,
            spread: 0.0,
            show_shadow_behind_node: false,
        },
    });

    let fill_box = doc.nodes.get_mut(&NodeId::new("box.fill")).unwrap();
    fill_box.fills[0].kind = PaintKind::Solid {
        color: precise,
        token_ref: None,
    };

    let label = doc.nodes.get_mut(&NodeId::new("label")).unwrap();
    label.text.as_mut().unwrap().default_style.color = Some(extended);

    let formatted = formatter.format(&doc);
    assert!(formatted.contains("rgba(0.05882353, 0.09019608, 0.16470589, 0.35)"));
    assert!(formatted.contains("rgba(1.125, 0.25, -0.05, 0.35)"));
    assert!(formatted.contains("#3b82f6"));

    let reparsed = parser
        .parse(&formatted, ParseMode::Strict)
        .expect("formatted rgba doc must re-parse");
    assert_eq!(reparsed.document, doc);
    assert_eq!(formatter.format(&reparsed.document), formatted);

    match &reparsed.document.nodes[&NodeId::new("card")].effects[0].kind {
        EffectKind::DropShadow { color, .. } => {
            assert_eq!(color.r.to_bits(), precise.r.to_bits());
            assert_eq!(color.g.to_bits(), precise.g.to_bits());
            assert_eq!(color.b.to_bits(), precise.b.to_bits());
            assert_eq!(color.a.to_bits(), precise.a.to_bits());
        }
        other => panic!("expected DropShadow, got {other:?}"),
    }
}

#[test]
fn vector_data_blob_refs_roundtrip_losslessly() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
design "Vector Blobs" version=1 {
  vector "Full" id="vec.full" path="M0 0 L10 10 Z" winding="evenodd" vector-network-blob=7 fill-geometry-blobs=[8, 9] stroke-geometry-blobs=[10]
  vector "BlobsOnly" id="vec.blobs" vector-network-blob=11 fill-geometry-blobs=[12] stroke-geometry-blobs=[13, 14]
  vector "Empty" id="vec.empty" paths=[]
}
"#;

    let parsed = parser
        .parse(src, ParseMode::Strict)
        .expect("vector blob document must parse");

    assert_eq!(
        parsed.document.nodes[&NodeId::new("vec.full")].vector,
        Some(VectorData {
            winding_rule: Some("evenodd".to_owned()),
            path_commands: vec!["M0 0 L10 10 Z".to_owned()],
            network_blob_index: Some(7),
            fill_geometry_blobs: vec![8, 9],
            stroke_geometry_blobs: vec![10],
        })
    );
    assert_eq!(
        parsed.document.nodes[&NodeId::new("vec.blobs")].vector,
        Some(VectorData {
            winding_rule: None,
            path_commands: Vec::new(),
            network_blob_index: Some(11),
            fill_geometry_blobs: vec![12],
            stroke_geometry_blobs: vec![13, 14],
        })
    );
    assert_eq!(
        parsed.document.nodes[&NodeId::new("vec.empty")].vector,
        Some(VectorData::default())
    );

    let formatted = formatter.format(&parsed.document);
    assert!(formatted.contains("paths=[]"));
    let reparsed = parser
        .parse(&formatted, ParseMode::Strict)
        .expect("formatted vector blob doc must re-parse");
    assert_eq!(reparsed.document, parsed.document);
    assert_eq!(formatter.format(&reparsed.document), formatted);

    let formatted_mod = formatter.format_module(&parsed).unwrap();
    assert!(formatted_mod.contains("paths=[]"));
    let reparsed_mod = parser
        .parse(&formatted_mod, ParseMode::Strict)
        .expect("format_module vector blob doc must re-parse");
    assert_eq!(reparsed_mod.document, parsed.document);
    assert_eq!(
        formatter.format_module(&reparsed_mod).unwrap(),
        formatted_mod
    );
}

#[test]
fn polygon_sides_and_star_points_enforce_max_polygon_sides() {
    let parser = AkDesignParser::new();

    let ok_src = format!(
        "design \"Polys\" version=1 {{\n  polygon \"MaxPoly\" id=\"poly.max\" sides={MAX_POLYGON_SIDES}\n  star \"MaxStar\" id=\"star.max\" points={MAX_POLYGON_SIDES}\n}}\n"
    );
    let parsed = parser
        .parse(&ok_src, ParseMode::Strict)
        .expect("MAX_POLYGON_SIDES must be allowed");
    assert_eq!(
        parsed.document.nodes[&NodeId::new("poly.max")].polygon_sides,
        Some(MAX_POLYGON_SIDES)
    );
    assert_eq!(
        parsed.document.nodes[&NodeId::new("star.max")].polygon_sides,
        Some(MAX_POLYGON_SIDES)
    );

    let over = MAX_POLYGON_SIDES + 1;
    let bad_poly =
        format!("design \"P\" version=1 {{\n  polygon \"Over\" id=\"p\" sides={over}\n}}\n");
    match parser.parse(&bad_poly, ParseMode::Strict).unwrap_err() {
        DesignError::LimitExceeded { limit, actual, max } => {
            assert_eq!(limit, "MAX_POLYGON_SIDES");
            assert_eq!(actual, u64::from(over));
            assert_eq!(max, u64::from(MAX_POLYGON_SIDES));
        }
        other => panic!("expected LimitExceeded(MAX_POLYGON_SIDES), got {other:?}"),
    }

    let bad_star =
        format!("design \"S\" version=1 {{\n  star \"Over\" id=\"s\" points={over}\n}}\n");
    match parser.parse(&bad_star, ParseMode::Strict).unwrap_err() {
        DesignError::LimitExceeded { limit, actual, max } => {
            assert_eq!(limit, "MAX_POLYGON_SIDES");
            assert_eq!(actual, u64::from(over));
            assert_eq!(max, u64::from(MAX_POLYGON_SIDES));
        }
        other => panic!("expected LimitExceeded(MAX_POLYGON_SIDES), got {other:?}"),
    }
}

#[test]
fn theme_module_and_sparse_mode_tokens_roundtrip() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();

    let theme_src = r#"
theme "Core" mode=dark {
  color bg = #111111
  float gap = 16
}

theme-override "Core" mode=high-contrast {
  color bg = #000000
}
"#;
    let theme_mod = parser
        .parse(theme_src, ParseMode::Strict)
        .expect("theme module must parse");
    assert_eq!(theme_mod.kind, ModuleKind::Theme);
    assert!(
        !theme_mod.document.collections["Core"].variables["gap"]
            .values_by_mode
            .contains_key("high-contrast")
    );

    let theme_fmt = formatter.format_module(&theme_mod).unwrap();
    assert!(theme_fmt.contains("theme-override \"Core\" mode=dark"));
    assert!(theme_fmt.contains("theme-override \"Core\" mode=high-contrast"));
    assert!(!theme_fmt.contains("tokens "));
    let theme_reparsed = parser
        .parse(&theme_fmt, ParseMode::Strict)
        .expect("formatted theme module must re-parse");
    assert_eq!(theme_reparsed.kind, ModuleKind::Theme);
    assert_eq!(theme_reparsed.document, theme_mod.document);
    assert_eq!(formatter.format_module(&theme_reparsed).unwrap(), theme_fmt);

    let sparse_src = r#"
tokens "Sparse" modes=[dark, light] {
  color only.light light=#ffffff
  color only.desc description="No mode values"
  float both = 8 light=12
}
"#;
    let sparse_mod = parser
        .parse(sparse_src, ParseMode::Strict)
        .expect("sparse tokens module must parse");
    assert_eq!(sparse_mod.kind, ModuleKind::Token);
    let col = &sparse_mod.document.collections["Sparse"];
    assert!(
        !col.variables["only.light"]
            .values_by_mode
            .contains_key("dark")
    );
    assert_eq!(
        col.variables["only.light"].values_by_mode.get("light"),
        Some(&VariableValue::Color(
            ColorRgba::from_hex("#ffffff").unwrap()
        ))
    );
    assert!(col.variables["only.desc"].values_by_mode.is_empty());
    assert_eq!(
        col.variables["only.desc"].description.as_deref(),
        Some("No mode values")
    );

    let sparse_fmt = formatter.format_module(&sparse_mod).unwrap();
    let sparse_reparsed = parser
        .parse(&sparse_fmt, ParseMode::Strict)
        .expect("formatted sparse tokens must re-parse");
    assert_eq!(sparse_reparsed.kind, ModuleKind::Token);
    assert_eq!(sparse_reparsed.document, sparse_mod.document);
    assert_eq!(
        formatter.format_module(&sparse_reparsed).unwrap(),
        sparse_fmt
    );
}

#[test]
fn string_escapes_json_control_chars_and_large_integers_roundtrip() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();

    let tokens = lex(r#""\b\f\/\x1b\x7f\u001b\uD83D\uDE00\u{7f}""#, None)
        .expect("extended escapes must lex");
    assert_eq!(
        tokens[0].kind,
        TokenKind::StringLit("\u{0008}\u{000c}/\x1b\x7f\x1b😀\x7f".to_owned())
    );
    assert!(lex(r#""\uD83D""#, None).is_err());
    assert!(lex(r#""\uDE00""#, None).is_err());

    let base_src = r#"
design "EscapesAndInts" version=1 {
  component "Widget" id="widget" w=100 h=40 {
    text "seed" id="widget.label"
  }
  instance "Widget" id="inst" component="widget"
}
"#;
    let mut doc = parser
        .parse(base_src, ParseMode::Strict)
        .expect("base doc must parse")
        .document;

    let ctrl = "\u{0008}\u{000c}\x1b\x7f\0\t\n\"\\".to_owned();
    let big_pos: i64 = 9_007_199_254_740_993;
    let big_neg: i64 = -9_007_199_254_740_993;
    let big_u64: u64 = u64::MAX;

    let label = doc.nodes.get_mut(&NodeId::new("widget.label")).unwrap();
    label.text.as_mut().unwrap().content = ctrl.clone();

    let widget = doc.nodes.get_mut(&NodeId::new("widget")).unwrap();
    widget.fills.push(Paint {
        kind: PaintKind::Pattern {
            raw: serde_json::json!({ "ctrl": ctrl }),
        },
        ..Paint::default()
    });
    widget.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: "noise".to_owned(),
            raw: serde_json::json!({ "esc": "\x1b\x7f" }),
        },
    });
    widget.component_props.insert(
        "meta".to_owned(),
        ComponentPropDef {
            name: "meta".to_owned(),
            prop_type: ComponentPropType::Text,
            default_value: serde_json::json!({
                "key\x1b": "\u{0008}\u{000c}\x1b\x7f",
                "big_pos": big_pos,
                "big_neg": big_neg,
                "big_u64": big_u64,
            }),
            variant_options: Vec::new(),
        },
    );

    let inst = doc.nodes.get_mut(&NodeId::new("inst")).unwrap();
    inst.instance_overrides.push(InstanceOverride {
        target_path: "meta".to_owned(),
        value: OverrideValue::Property(serde_json::json!(big_pos)),
    });

    let formatted = formatter.format(&doc);
    let reparsed = parser
        .parse(&formatted, ParseMode::Strict)
        .expect("formatted control-char & 64-bit int doc must re-parse");
    assert_eq!(reparsed.document, doc);
    assert_eq!(formatter.format(&reparsed.document), formatted);

    let meta = &reparsed.document.nodes[&NodeId::new("widget")].component_props["meta"];
    assert_eq!(meta.default_value["big_pos"].as_i64(), Some(big_pos));
    assert_eq!(meta.default_value["big_neg"].as_i64(), Some(big_neg));
    assert_eq!(meta.default_value["big_u64"].as_u64(), Some(big_u64));
    match &reparsed.document.nodes[&NodeId::new("inst")].instance_overrides[0].value {
        OverrideValue::Property(val) => assert_eq!(val.as_i64(), Some(big_pos)),
        other => panic!("expected Property override, got {other:?}"),
    }
}

#[test]
fn lossless_import_preserves_explicit_missing_prefix_ids() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();

    let explicit_first = r#"
design "Case 1" version=1 {
  rect "Raw" id="__missing_0" w=10 h=10
  rect "NoId" w=20 h=20
}
"#;
    let p1 = parser
        .parse(explicit_first, ParseMode::LosslessImport)
        .expect("explicit __missing_0 before missing-ID node must parse");
    assert_eq!(p1.document.nodes.len(), 2);
    assert_eq!(p1.document.nodes[&NodeId::new("__missing_0")].name, "Raw");
    assert!(
        p1.document.nodes[&NodeId::new("__missing_0")]
            .source_id
            .is_none()
    );
    assert!(p1.document.nodes.contains_key(&NodeId::new("noid")));
    let f1 = formatter.format(&p1.document);
    assert_eq!(
        parser
            .parse(&f1, ParseMode::LosslessImport)
            .unwrap()
            .document,
        p1.document
    );

    let missing_first = r#"
design "Case 2" version=1 {
  rect "NoId" w=20 h=20
  rect "Raw" id="__missing_0" w=10 h=10
}
"#;
    let p2 = parser
        .parse(missing_first, ParseMode::LosslessImport)
        .expect("missing-ID node before explicit __missing_0 must parse");
    assert_eq!(p2.document.nodes.len(), 2);
    assert_eq!(p2.document.nodes[&NodeId::new("__missing_0")].name, "Raw");
    assert!(
        p2.document.nodes[&NodeId::new("__missing_0")]
            .source_id
            .is_none()
    );
    assert!(p2.document.nodes.contains_key(&NodeId::new("noid")));
    let f2 = formatter.format(&p2.document);
    assert_eq!(
        parser
            .parse(&f2, ParseMode::LosslessImport)
            .unwrap()
            .document,
        p2.document
    );

    let missing_parent = r#"
design "Case 3" version=1 {
  frame "Container" w=100 h=100 {
    rect "RawChild" id="__missing_0" w=10 h=10
  }
}
"#;
    let p3 = parser
        .parse(missing_parent, ParseMode::LosslessImport)
        .expect("missing-ID parent with explicit __missing_0 child must parse");
    assert_eq!(p3.document.nodes.len(), 2);
    let container = &p3.document.nodes[&NodeId::new("container")];
    assert_eq!(container.children, vec![NodeId::new("__missing_0")]);
    let child = &p3.document.nodes[&NodeId::new("__missing_0")];
    assert_eq!(child.name, "RawChild");
    assert!(child.source_id.is_none());
    assert_eq!(child.parent, Some(NodeId::new("container")));
    assert!(p3.spans.contains_key(&NodeId::new("container")));
    assert!(p3.spans.contains_key(&NodeId::new("__missing_0")));
    let f3 = formatter.format(&p3.document);
    assert_eq!(
        parser
            .parse(&f3, ParseMode::LosslessImport)
            .unwrap()
            .document,
        p3.document
    );

    let missing_page = r#"
design "Case 4" version=1 {
  page "Canvas" {
    rect "RawChild" id="__missing_0" w=10 h=10
  }
}
"#;
    let p4 = parser
        .parse(missing_page, ParseMode::LosslessImport)
        .expect("missing-ID page with explicit __missing_0 child must parse");
    assert_eq!(p4.document.pages.len(), 1);
    assert_eq!(p4.document.pages[0].id, NodeId::new("canvas"));
    assert_eq!(
        p4.document.pages[0].root_children,
        vec![NodeId::new("__missing_0")]
    );
    assert_eq!(
        p4.document.nodes[&NodeId::new("__missing_0")].name,
        "RawChild"
    );
    assert!(p4.spans.contains_key(&NodeId::new("canvas")));
    assert!(p4.spans.contains_key(&NodeId::new("__missing_0")));
}

#[test]
fn slot_formatting_preserves_repeated_slot_boundaries_and_empty_slots() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
design "Repeated Slots" version=1 {
  component "Card" id="card" w=320 h=240 {
    slot "body" {
      text "First" id="card.first"
    }
    slot "mid"
    slot "body" {
      text "Second" id="card.second"
    }
  }

  artboard "Screen" id="screen" w=800 h=600 {
    instance "Card" id="screen.card" component="card" {
      slot "body" {
        text "Fill A" id="inst.first"
      }
      slot "mid"
      slot "body" {
        text "Fill B" id="inst.second"
      }
    }
  }
}
"#;

    let parsed = parser
        .parse(src, ParseMode::Strict)
        .expect("repeated slot blocks must parse");

    let card_slots = &parsed.slots[&NodeId::new("card")];
    assert_eq!(card_slots.len(), 3);
    assert_eq!(card_slots[0].name, "body");
    assert_eq!(
        card_slots[0].default_children,
        vec![NodeId::new("card.first")]
    );
    assert_eq!(card_slots[1].name, "mid");
    assert!(card_slots[1].default_children.is_empty());
    assert_eq!(card_slots[2].name, "body");
    assert_eq!(
        card_slots[2].default_children,
        vec![NodeId::new("card.second")]
    );

    let inst_fills = &parsed.slot_fills[&NodeId::new("screen.card")];
    assert_eq!(inst_fills.len(), 3);
    assert_eq!(inst_fills[0].slot_name, "body");
    assert_eq!(inst_fills[0].children, vec![NodeId::new("inst.first")]);
    assert_eq!(inst_fills[1].slot_name, "mid");
    assert!(inst_fills[1].children.is_empty());
    assert_eq!(inst_fills[2].slot_name, "body");
    assert_eq!(inst_fills[2].children, vec![NodeId::new("inst.second")]);

    let fmt_mod = formatter.format_module(&parsed).unwrap();
    let reparsed = parser
        .parse(&fmt_mod, ParseMode::Strict)
        .expect("formatted repeated slot module must re-parse");
    assert_eq!(reparsed.document, parsed.document);
    assert_eq!(reparsed.slots, parsed.slots);
    assert_eq!(reparsed.slot_fills, parsed.slot_fills);
    assert_eq!(formatter.format_module(&reparsed).unwrap(), fmt_mod);
}

#[test]
fn mixed_theme_module_preserves_descriptions_valueless_tokens_and_explicit_default() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();

    let pure_with_desc = r#"
theme "Core" mode=dark {
  color bg = #111111 description="Dark canvas"
  float gap = 16 description="Base gap"
}

theme-override "Core" mode=high-contrast {
  color bg = #000000
}
"#;
    let pure_mod = parser
        .parse(pure_with_desc, ParseMode::Strict)
        .expect("pure theme with descriptions must parse");
    assert_eq!(pure_mod.kind, ModuleKind::Theme);
    assert_eq!(
        pure_mod.document.collections["Core"].variables["bg"]
            .description
            .as_deref(),
        Some("Dark canvas")
    );
    let pure_fmt = formatter.format_module(&pure_mod).unwrap();
    let pure_reparsed = parser
        .parse(&pure_fmt, ParseMode::Strict)
        .expect("formatted pure theme with descriptions must re-parse");
    assert_eq!(pure_reparsed.kind, ModuleKind::Theme);
    assert_eq!(pure_reparsed.document, pure_mod.document);
    assert_eq!(formatter.format_module(&pure_reparsed).unwrap(), pure_fmt);

    let mixed_split_src = r#"
tokens "Core" modes=[light, dark] default=dark {
  color bg = #111111 light=#ffffff description="Primary surface"
  color placeholder description="Unassigned token"
}

theme-override "Core" mode=high-contrast {
  color bg = #000000
  color hc.only = #ffff00 description="High contrast only"
}
"#;
    let mixed_split = parser
        .parse(mixed_split_src, ParseMode::Strict)
        .expect("mixed theme module with third override mode must parse");
    assert_eq!(mixed_split.kind, ModuleKind::Theme);
    let col = &mixed_split.document.collections["Core"];
    assert_eq!(col.default_mode, "dark");
    assert_eq!(
        col.modes
            .iter()
            .map(|m| m.name.as_str())
            .collect::<Vec<_>>(),
        vec!["light", "dark", "high-contrast"]
    );
    assert!(col.variables["placeholder"].values_by_mode.is_empty());
    assert_eq!(
        col.variables["placeholder"].description.as_deref(),
        Some("Unassigned token")
    );
    assert_eq!(
        col.variables["hc.only"].description.as_deref(),
        Some("High contrast only")
    );

    let mixed_split_fmt = formatter.format_module(&mixed_split).unwrap();
    let mixed_split_reparsed = parser
        .parse(&mixed_split_fmt, ParseMode::Strict)
        .expect("formatted mixed theme module must re-parse");
    assert_eq!(mixed_split_reparsed.kind, ModuleKind::Theme);
    assert_eq!(mixed_split_reparsed.document, mixed_split.document);
    assert_eq!(
        formatter.format_module(&mixed_split_reparsed).unwrap(),
        mixed_split_fmt
    );

    let mixed_same_last_src = r#"
tokens "Core" modes=[light, dark] default=dark {
  color bg = #111111 light=#ffffff description="Primary surface"
  color placeholder description="Unassigned token"
}

theme-override "Core" mode=dark {
  color bg = #000000
}
"#;
    let mixed_same_last = parser
        .parse(mixed_same_last_src, ParseMode::Strict)
        .expect("mixed theme overriding default last mode must parse");
    assert_eq!(mixed_same_last.kind, ModuleKind::Theme);
    let mixed_same_fmt = formatter.format_module(&mixed_same_last).unwrap();
    let mixed_same_reparsed = parser
        .parse(&mixed_same_fmt, ParseMode::Strict)
        .expect("formatted mixed theme overriding default last mode must re-parse");
    assert_eq!(mixed_same_reparsed.kind, ModuleKind::Theme);
    assert_eq!(mixed_same_reparsed.document, mixed_same_last.document);
    assert_eq!(
        formatter.format_module(&mixed_same_reparsed).unwrap(),
        mixed_same_fmt
    );
}
