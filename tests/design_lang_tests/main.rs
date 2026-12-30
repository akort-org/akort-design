#![forbid(unsafe_code)]

mod comments;
mod documentation;
mod faded_refs;
mod faded_refs_errors;
mod formatter;
mod guides;
mod internal_components_syntax;
mod lexer_faded_refs;
mod lexer_parser;
mod limits_regressions;
mod line_height;
mod nodes_paints;
mod proportions;
mod syntax_map;
mod text_links;
mod text_lists;
mod token_semantics;
mod token_shorthands;

use std::collections::BTreeMap;

use akort_design::fixtures;
use akort_design::ir::{
    AkDesignDocument, Align, BlendMode, BooleanOp, CodeConnectLabel, ColorRgba, ComponentPropType,
    EffectKind, GridTrack, ImageScaleMode, Justify, LayoutMode, LetterSpacing, LineHeight,
    MaskKind, ModuleKind, NodeId, NodeKind, NodeRecord, OverrideValue, PageMeta, PaintKind,
    ParseMode, PropertyValue, SharedStyleKind, SizingMode, StrokeAlign, StrokeCap, StrokeJoin,
    TextAlign, VariableType, VariableValue,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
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
            background_token: None,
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
        OverrideValue::Property(PropertyValue::Bool(true))
    ));

    let formatted = formatter.format_module(&parsed).unwrap();
    let reparsed = parser
        .parse(&formatted, ParseMode::Strict)
        .expect("comprehensive formatted output must re-parse");
    assert_eq!(reparsed.document, parsed.document);
    assert_eq!(formatter.format_module(&reparsed).unwrap(), formatted);
}

#[test]
fn formatting_icon_image_instance_without_ref_does_not_invent_positional_ref() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
design "No Invented Refs" version=1 {
  artboard "Screen" id="screen" w=400 h=300 {
    image id="hero" name="Hero" w=100 h=60
    icon id="ico" name="Search" size=24
    instance id="inst" name="Card" w=120 h=80
    image id="img.empty" w=20 h=20
    icon id="ico.empty" size=16
    instance id="inst.empty" w=40 h=40
    image id="img.blank" name="Blank" asset="" w=10 h=10
    icon id="ico.blank" name="BlankIco" icon="" size=16
    instance id="inst.blank" name="BlankInst" component="" w=10 h=10
    image "hero.png" id="img.ref" name="Hero Banner" w=100 h=60
    icon "search-glyph" id="ico.ref" name="Search Icon" size=24
    instance "Card" id="inst.ref" component="card.comp" w=120 h=80
    instance "" id="inst.empty-name-ref" component="card.comp" w=120 h=80
  }
}
"#;

    let parsed = parser
        .parse(src, ParseMode::Strict)
        .expect("icon/image/instance without refs must parse");
    assert_eq!(
        parsed.document.nodes[&NodeId::new("hero")].image_asset,
        None
    );
    assert_eq!(parsed.document.nodes[&NodeId::new("ico")].icon_name, None);
    assert_eq!(
        parsed.document.nodes[&NodeId::new("inst")].component_id,
        None
    );

    let fmt_mod = formatter.format_module(&parsed).unwrap();
    let fmt_doc = formatter.format(&parsed.document);
    assert_eq!(fmt_mod, fmt_doc);

    assert!(!fmt_mod.contains("image \"Hero\""));
    assert!(!fmt_mod.contains("icon \"Search\""));
    assert!(!fmt_mod.contains("instance \"Card\" id=\"inst\""));
    assert!(fmt_mod.contains("image id=\"hero\" name=\"Hero\""));
    assert!(fmt_mod.contains("icon id=\"ico\" name=\"Search\""));
    assert!(fmt_mod.contains("instance id=\"inst\" name=\"Card\""));
    assert!(fmt_mod.contains("image \"hero.png\" id=\"img.ref\" name=\"Hero Banner\""));
    assert!(fmt_mod.contains("icon \"search-glyph\" id=\"ico.ref\" name=\"Search Icon\""));
    assert!(fmt_mod.contains("instance \"Card\" id=\"inst.ref\" component=\"card.comp\""));
    assert!(fmt_mod.contains("instance \"\" id=\"inst.empty-name-ref\" component=\"card.comp\""));

    let reparsed = parser
        .parse(&fmt_mod, ParseMode::Strict)
        .expect("formatted icon/image/instance without refs must strict-reparse");
    assert_eq!(
        reparsed.document.nodes[&NodeId::new("hero")].image_asset,
        None
    );
    assert_eq!(reparsed.document.nodes[&NodeId::new("hero")].name, "Hero");
    assert_eq!(reparsed.document.nodes[&NodeId::new("ico")].icon_name, None);
    assert_eq!(reparsed.document.nodes[&NodeId::new("ico")].name, "Search");
    assert_eq!(
        reparsed.document.nodes[&NodeId::new("inst")].component_id,
        None
    );
    assert_eq!(reparsed.document.nodes[&NodeId::new("inst")].name, "Card");
    assert_eq!(reparsed.document, parsed.document);
    assert_eq!(formatter.format_module(&reparsed).unwrap(), fmt_mod);
}
