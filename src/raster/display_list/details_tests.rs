//! Every field of `NodeDetails` describes the effective node as the recorder resolved it.

use std::collections::BTreeMap;

use super::super::{RecordInputs, record_node_frame};
use super::*;
use crate::ir::{
    BlendMode, ColorRgba, CornerRadii, Effect, EffectKind, GradientInterpolation, GradientStop,
    ImageScaleMode, LetterSpacing, LineHeight, NodeId, NodeKind, NodeRecord, PageMeta, Paint,
    PaintKind, ParseMode, PropertyValue, ResolvedStyleSnapshot, ResolvedView, SourceSpan, Stroke,
    StrokeAlign, StrokeCap, StrokeJoin, TextAlign, TextAlignVertical, TextData, TextRun, TextStyle,
    ThemeOverlay, Transform2D, UnknownEffectRaw, UnknownPaintRaw,
};
use crate::kiwi::convert::{compile_fig, import_fig};
use crate::lang::parse_source;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::raster::display_list::{DisplayList, NodeNotes};
use crate::raster::resolve_standalone_target;
use crate::scene::expand_scene;
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};
use crate::variables::resolve::resolve_view_bindings_with_diagnostics;

const MIB: usize = 1024 * 1024;

fn rgba(r: f32, g: f32, b: f32, a: f32) -> ColorRgba {
    ColorRgba { r, g, b, a }
}

fn rect(id: &str, w: f32, h: f32) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        name: id.to_owned(),
        kind: NodeKind::Rectangle,
        width: w,
        height: h,
        ..NodeRecord::default()
    }
}

fn frame(id: &str, children: &[&str]) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        name: id.to_owned(),
        kind: NodeKind::Frame,
        width: 200.0,
        height: 200.0,
        children: children.iter().map(|c| NodeId::new(*c)).collect(),
        ..NodeRecord::default()
    }
}

fn doc_of(nodes: Vec<NodeRecord>) -> AkDesignDocument {
    let root = nodes.first().map(|n| n.id.clone());
    AkDesignDocument {
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        pages: vec![PageMeta {
            id: NodeId::new("page"),
            name: "page".to_owned(),
            background: None,
            background_token: None,
            root_children: root.into_iter().collect(),
        }],
        ..AkDesignDocument::default()
    }
}

fn record_details(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    root_id: &str,
    sources: Option<&BTreeMap<NodeId, SourceSpan>>,
) -> (DisplayList, RequestMemoryBudget) {
    let budget = RequestMemoryBudget::new(8 * MIB);
    let metadata = RequestMemoryBudget::new(2 * MIB);
    let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
    let inputs = RecordInputs {
        doc,
        resolved,
        shaper: &shaper,
        icons: &icons,
        prepared: None,
        cosmic_shaper: None,
        limits: DesignLimits::default(),
        budget,
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    let target = resolve_standalone_target(doc, resolved, &NodeId::new(root_id)).unwrap();
    let notes = NodeNotes::Details { sources };
    let (list, _) = record_node_frame(inputs, &target, None, Some(1.0), notes, &metadata).unwrap();
    assert_eq!(list.nodes_lost(), None);
    assert_eq!(list.node_details().len(), list.nodes().len());
    (list, metadata)
}

fn detail_named<'a>(list: &'a DisplayList, name: &str) -> &'a NodeDetails {
    list.node_details()
        .iter()
        .find(|d| d.name == name)
        .unwrap_or_else(|| panic!("no details for `{name}`"))
}

fn resolved_for(doc: &AkDesignDocument, overlay: Option<&ThemeOverlay>) -> ResolvedView {
    let instances = expand_scene(doc, &doc.pages[0].id).unwrap();
    let (tokens, bindings, diagnostics) =
        resolve_view_bindings_with_diagnostics(doc, &instances, overlay).unwrap();
    ResolvedView {
        active_modes: tokens.active_modes.clone(),
        viewport: None,
        tokens,
        bindings,
        instances,
        layout: BTreeMap::new(),
        world_transforms: BTreeMap::new(),
        stored_geometry: Default::default(),
        diagnostics,
    }
}

fn parse_doc(source: &str) -> AkDesignDocument {
    let mut parsed =
        parse_source(source, Some("test.akdesign"), ParseMode::DraftAssignIds).unwrap();
    std::mem::take(&mut parsed.document)
}

fn solid_paint(color: ColorRgba, token: Option<&str>) -> Paint {
    Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color,
            token_ref: token.map(str::to_owned),
        },
    }
}

fn stops() -> Vec<GradientStop> {
    vec![
        GradientStop {
            position: 0.0,
            color: rgba(1.0, 0.0, 0.0, 1.0),
            token_ref: Some("Theme.start".to_owned()),
        },
        GradientStop {
            position: 1.0,
            color: rgba(0.0, 0.0, 1.0, 1.0),
            token_ref: None,
        },
    ]
}

#[test]
fn every_paint_kind_and_common_fields_are_recorded() {
    let raw_bytes = vec![0xDE, 0xAD, 0xBE, 0xEF, 0x42];
    let tf = Transform2D {
        m00: 1.0,
        m01: 0.0,
        m02: 10.0,
        m10: 0.0,
        m11: 1.0,
        m12: 20.0,
    };
    let mut node = rect("paints", 100.0, 80.0);
    node.opacity = 0.65;
    node.blend_mode = BlendMode::Multiply;
    node.clips_content = true;
    node.corner_radii = CornerRadii {
        top_left: 4.0,
        top_right: 8.0,
        bottom_right: 12.0,
        bottom_left: 16.0,
    };
    node.corner_smoothing = 0.6;
    node.fills = vec![
        Paint {
            visible: false,
            opacity: 0.4,
            blend_mode: BlendMode::Screen,
            kind: PaintKind::Solid {
                color: rgba(0.2, 0.3, 0.4, 1.0),
                token_ref: Some("Theme.accent".to_owned()),
            },
        },
        Paint {
            kind: PaintKind::GradientLinear {
                stops: stops(),
                transform: tf,
                interpolation: GradientInterpolation::default(),
            },
            ..Paint::default()
        },
        Paint {
            kind: PaintKind::GradientRadial {
                stops: stops(),
                transform: tf,
                interpolation: GradientInterpolation::default(),
            },
            ..Paint::default()
        },
        Paint {
            kind: PaintKind::GradientAngular {
                stops: stops(),
                transform: tf,
                interpolation: GradientInterpolation::default(),
            },
            ..Paint::default()
        },
        Paint {
            kind: PaintKind::GradientDiamond {
                stops: stops(),
                transform: tf,
                interpolation: GradientInterpolation::default(),
            },
            ..Paint::default()
        },
        Paint {
            kind: PaintKind::Image {
                asset_hash: "abc123".to_owned(),
                scale_mode: ImageScaleMode::Tile,
                image_transform: None,
                scaling_factor: 2.0,
                filters: None,
                rotation: 90.0,
            },
            ..Paint::default()
        },
        Paint {
            kind: PaintKind::Video {
                video_hash: "vid999".to_owned(),
                poster_hash: Some("poster123".to_owned()),
            },
            ..Paint::default()
        },
        Paint {
            kind: PaintKind::Pattern {
                raw: UnknownPaintRaw::from_kiwi_bytes(raw_bytes.clone()),
            },
            ..Paint::default()
        },
        Paint {
            kind: PaintKind::Custom {
                kind: "MESH_GRADIENT".to_owned(),
                raw: UnknownPaintRaw::from_kiwi_bytes(raw_bytes),
            },
            ..Paint::default()
        },
    ];
    node.strokes = vec![Stroke {
        paint: solid_paint(rgba(0.1, 0.2, 0.3, 1.0), Some("Theme.border")),
        weight: 2.5,
        align: StrokeAlign::Outside,
        cap: StrokeCap::Round,
        join: StrokeJoin::Bevel,
        miter_limit: 4.0,
        dash_pattern: vec![6.0, 3.0],
    }];

    let doc = doc_of(vec![node]);
    let (list, _) = record_details(&doc, &ResolvedView::default(), "paints", None);
    let d = detail_named(&list, "paints");

    assert_eq!(d.kind, NodeKind::Rectangle);
    assert_eq!(d.opacity, 0.65);
    assert_eq!(d.blend_mode, BlendMode::Multiply);
    assert!(d.clips_content);
    assert_eq!(
        d.corner_radii,
        CornerRadii {
            top_left: 4.0,
            top_right: 8.0,
            bottom_right: 12.0,
            bottom_left: 16.0,
        }
    );
    assert_eq!(d.corner_smoothing, 0.6);

    assert_eq!(d.fills.len(), 9);
    assert!(!d.fills[0].visible);
    assert_eq!(d.fills[0].opacity, 0.4);
    assert_eq!(d.fills[0].blend_mode, BlendMode::Screen);
    assert_eq!(
        d.fills[0].kind,
        PaintKindDetails::Solid {
            color: rgba(0.2, 0.3, 0.4, 1.0),
            token: Some("Theme.accent".to_owned()),
        }
    );
    let expected_stops = vec![
        StopDetails {
            position: 0.0,
            color: rgba(1.0, 0.0, 0.0, 1.0),
            token: Some("Theme.start".to_owned()),
        },
        StopDetails {
            position: 1.0,
            color: rgba(0.0, 0.0, 1.0, 1.0),
            token: None,
        },
    ];
    for (idx, shape) in [
        (1, GradientShape::Linear),
        (2, GradientShape::Radial),
        (3, GradientShape::Angular),
        (4, GradientShape::Diamond),
    ] {
        assert_eq!(
            d.fills[idx].kind,
            PaintKindDetails::Gradient {
                shape,
                stops: expected_stops.clone(),
                transform: tf,
            }
        );
    }
    assert_eq!(
        d.fills[5].kind,
        PaintKindDetails::Image {
            asset: "abc123".to_owned(),
            scale_mode: ImageScaleMode::Tile,
        }
    );
    assert_eq!(
        d.fills[6].kind,
        PaintKindDetails::Video {
            poster: Some("poster123".to_owned()),
        }
    );
    assert_eq!(d.fills[7].kind, PaintKindDetails::Pattern);
    assert_eq!(
        d.fills[8].kind,
        PaintKindDetails::Custom {
            name: "MESH_GRADIENT".to_owned(),
        }
    );

    let json = serde_json::to_string(d).unwrap();
    assert!(!json.contains("3q2+70I="));
    assert!(!json.contains("kiwi_bytes"));

    assert_eq!(d.strokes.len(), 1);
    assert_eq!(d.strokes[0].weight, 2.5);
    assert_eq!(d.strokes[0].align, StrokeAlign::Outside);
    assert_eq!(d.strokes[0].cap, StrokeCap::Round);
    assert_eq!(d.strokes[0].join, StrokeJoin::Bevel);
    assert_eq!(d.strokes[0].dash_pattern, vec![6.0, 3.0]);
    assert_eq!(
        d.tokens.get("fills[0]").map(String::as_str),
        Some("Theme.accent")
    );
    assert_eq!(
        d.tokens.get("fills[1].stops[0]").map(String::as_str),
        Some("Theme.start")
    );
    assert_eq!(
        d.tokens.get("strokes[0]").map(String::as_str),
        Some("Theme.border")
    );
}

#[test]
fn every_effect_kind_is_recorded_without_raw_bytes() {
    let raw_bytes = vec![0xCA, 0xFE, 0xBA, 0xBE];
    let mut node = rect("effects", 80.0, 80.0);
    node.fills = vec![solid_paint(rgba(1.0, 1.0, 1.0, 1.0), None)];
    node.effects = vec![
        Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::DropShadow {
                color: rgba(0.0, 0.0, 0.0, 0.25),
                offset_x: 2.0,
                offset_y: 4.0,
                radius: 8.0,
                spread: 1.0,
                show_shadow_behind_node: true,
            },
            color_token: None,
        },
        Effect {
            visible: false,
            blend_mode: BlendMode::Multiply,
            kind: EffectKind::InnerShadow {
                color: rgba(0.0, 0.0, 0.0, 0.5),
                offset_x: -1.0,
                offset_y: -2.0,
                radius: 3.0,
                spread: 0.5,
            },
            color_token: None,
        },
        Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::LayerBlur { radius: 6.0 },
            color_token: None,
        },
        Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::BackgroundBlur { radius: 12.0 },
            color_token: None,
        },
        Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::Exotic {
                kind: "UNKNOWN_FX".to_owned(),
                raw: UnknownEffectRaw {
                    kiwi_bytes: raw_bytes,
                    metadata: Some(PropertyValue::Bool(true)),
                },
            },
            color_token: None,
        },
    ];

    let doc = doc_of(vec![node]);
    let (list, _) = record_details(&doc, &ResolvedView::default(), "effects", None);
    let d = detail_named(&list, "effects");

    assert_eq!(d.effects.len(), 5);
    assert_eq!(
        d.effects[0],
        EffectDetails {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKindDetails::DropShadow {
                color: rgba(0.0, 0.0, 0.0, 0.25),
                offset: [2.0, 4.0],
                radius: 8.0,
                spread: 1.0,
            },
        }
    );
    assert_eq!(
        d.effects[1],
        EffectDetails {
            visible: false,
            blend_mode: BlendMode::Multiply,
            kind: EffectKindDetails::InnerShadow {
                color: rgba(0.0, 0.0, 0.0, 0.5),
                offset: [-1.0, -2.0],
                radius: 3.0,
                spread: 0.5,
            },
        }
    );
    assert_eq!(
        d.effects[2].kind,
        EffectKindDetails::LayerBlur { radius: 6.0 }
    );
    assert_eq!(
        d.effects[3].kind,
        EffectKindDetails::BackgroundBlur { radius: 12.0 }
    );
    assert_eq!(
        d.effects[4].kind,
        EffectKindDetails::Other {
            name: "exotic effect `UNKNOWN_FX`".to_owned(),
        }
    );
    let json = serde_json::to_string(d).unwrap();
    assert!(!json.contains("yv66vg=="));
    assert!(!json.contains("kiwi_bytes"));
}

#[test]
fn typography_records_effective_text_and_color_variants() {
    let text_node = |id: &str,
                     color: Option<ColorRgba>,
                     color_token: Option<&str>,
                     fills: Vec<Paint>,
                     no_fill: bool| {
        let mut style = TextStyle::default();
        style.font.family = "Inter".to_owned();
        style.font.style = "Bold Italic".to_owned();
        style.font.weight = 700;
        style.font.italic = true;
        style.font_size = 18.0;
        style.line_height = LineHeight::Pixels(24.0);
        style.letter_spacing = LetterSpacing::Percent(2.0);
        style.color = color;
        style.color_token = color_token.map(str::to_owned);
        let mut run_style = style.clone();
        run_style.color_token = Some("Theme.link".to_owned());
        let text = TextData {
            content: "Hello".to_owned(),
            default_style: style,
            runs: vec![TextRun {
                start: 0,
                end: 5,
                style: run_style,
            }],
            align: TextAlign::Center,
            align_vertical: TextAlignVertical::Bottom,
            no_fill,
            ..TextData::default()
        };
        NodeRecord {
            id: NodeId::new(id),
            name: id.to_owned(),
            kind: NodeKind::Text,
            width: 120.0,
            height: 40.0,
            fills,
            text: Some(text),
            ..NodeRecord::default()
        }
    };

    let red = rgba(1.0, 0.0, 0.0, 1.0);
    let blue = rgba(0.0, 0.0, 1.0, 1.0);
    let root = frame("root", &["plain", "filled", "layered", "hollow"]);
    let nodes = vec![
        root,
        text_node("plain", Some(red), Some("Theme.ink"), vec![], false),
        text_node(
            "filled",
            None,
            None,
            vec![Paint {
                opacity: 0.5,
                ..solid_paint(blue, None)
            }],
            false,
        ),
        text_node(
            "layered",
            None,
            None,
            vec![
                solid_paint(red, None),
                Paint {
                    blend_mode: BlendMode::Multiply,
                    ..solid_paint(blue, None)
                },
            ],
            false,
        ),
        text_node("hollow", None, None, vec![], true),
    ];
    let doc = doc_of(nodes);
    let (list, _) = record_details(&doc, &ResolvedView::default(), "root", None);

    let plain = detail_named(&list, "plain");
    let t = plain.typography.as_ref().unwrap();
    assert_eq!(t.text, "Hello");
    assert_eq!(t.family, "Inter");
    assert_eq!(t.style, "Bold Italic");
    assert_eq!(t.weight, 700);
    assert!(t.italic);
    assert_eq!(t.size, 18.0);
    assert_eq!(t.line_height, LineHeight::Pixels(24.0));
    assert_eq!(t.letter_spacing, LetterSpacing::Percent(2.0));
    assert_eq!(t.align, TextAlign::Center);
    assert_eq!(t.align_vertical, TextAlignVertical::Bottom);
    assert_eq!(t.color, Some(red));
    assert_eq!(t.run_count, 1);
    assert_eq!(
        plain.tokens.get("text.color").map(String::as_str),
        Some("Theme.ink")
    );
    assert_eq!(
        plain.tokens.get("text.runs[0].color").map(String::as_str),
        Some("Theme.link")
    );

    assert_eq!(
        detail_named(&list, "filled")
            .typography
            .as_ref()
            .unwrap()
            .color,
        Some(rgba(0.0, 0.0, 1.0, 0.5))
    );
    assert_eq!(
        detail_named(&list, "layered")
            .typography
            .as_ref()
            .unwrap()
            .color,
        Some(red)
    );
    assert_eq!(
        detail_named(&list, "hollow")
            .typography
            .as_ref()
            .unwrap()
            .color,
        None
    );
}

#[test]
fn instance_with_overrides_records_effective_node_and_component_ref() {
    let source = r##"
design "Test" {
    page "Main" id="main" {
        component "Primary Button" id="btn.comp" w=120 h=40 fill=#ff0000 {
            text "Original" id="btn.label" size=14 color=#ffffff
        }
        artboard "Screen" id="screen" w=200 h=100 {
            instance "CTA" id="btn.inst" component="btn.comp" opacity=0.8 {
                override "btn.label" text="Saved"
                override "btn.label" fill=#00ff00
            }
        }
    }
}
"##;
    let doc = parse_doc(source);
    let resolved = resolved_for(&doc, None);
    let (list, _) = record_details(&doc, &resolved, "screen", None);

    let inst = detail_named(&list, "CTA");
    assert_eq!(inst.kind, NodeKind::Instance);
    assert_eq!(inst.opacity, 0.8);
    assert_eq!(
        inst.component,
        Some(ComponentRef {
            id: NodeId::new("btn.comp"),
            name: "Primary Button".to_owned(),
        })
    );

    let label = detail_named(&list, "Original");
    assert_eq!(label.kind, NodeKind::Text);
    assert_eq!(label.component, None);
    let typo = label.typography.as_ref().unwrap();
    assert_eq!(typo.text, "Saved");
    assert_eq!(typo.color, Some(rgba(0.0, 1.0, 0.0, 1.0)));
}

#[test]
fn bound_tokens_and_shared_styles_record_resolved_values() {
    let source = r##"
design "Test" {
    tokens "Theme" modes=[light, dark] default=light {
        color bg = #ffffff dark=#111111
        color ink = #000000 dark=#eeeeee
        color edge = #cccccc dark=#333333
        number alpha = 1.0 dark=0.75
    }
    styles {
        paint "Surface" fill=$Theme.bg
        text "Body" font="Inter" weight=500 size=16 color=$Theme.ink
    }
    page "Main" id="main" {
        artboard "Card" id="card" w=200 h=100 fill=@Surface stroke=$Theme.edge {
            bind opacity = $Theme.alpha
            text "Caption" id="cap" text-style=@Body
        }
    }
}
"##;
    let doc = parse_doc(source);
    let overlay = ThemeOverlay {
        active_modes: BTreeMap::from([("Theme".to_owned(), "dark".to_owned())]),
        ..ThemeOverlay::default()
    };
    let resolved = resolved_for(&doc, Some(&overlay));
    let (list, _) = record_details(&doc, &resolved, "card", None);

    let card = detail_named(&list, "Card");
    assert_eq!(card.opacity, 0.75);
    assert_eq!(card.styles.get("fill").map(String::as_str), Some("Surface"));
    assert_eq!(
        card.tokens.get("opacity").map(String::as_str),
        Some("Theme.alpha")
    );
    assert_eq!(
        card.tokens.get("strokes[0]").map(String::as_str),
        Some("Theme.edge")
    );
    let dark_bg = rgba(
        0x11 as f32 / 255.0,
        0x11 as f32 / 255.0,
        0x11 as f32 / 255.0,
        1.0,
    );
    assert_eq!(
        card.fills[0].kind,
        PaintKindDetails::Solid {
            color: dark_bg,
            token: Some("Theme.bg".to_owned()),
        }
    );

    let cap = detail_named(&list, "Caption");
    assert_eq!(cap.styles.get("text").map(String::as_str), Some("Body"));
    let dark_ink = rgba(
        0xee as f32 / 255.0,
        0xee as f32 / 255.0,
        0xee as f32 / 255.0,
        1.0,
    );
    assert_eq!(cap.typography.as_ref().unwrap().color, Some(dark_ink));
}

#[test]
fn resolved_styles_fallback_key_populates_style_name() {
    let mut child = rect("child", 20.0, 20.0);
    child
        .style_refs
        .insert("fill".to_owned(), "brand_key".to_owned());
    let root = frame("root", &["child"]);
    let doc = doc_of(vec![root, child]);
    let mut resolved = ResolvedView::default();
    resolved.bindings.resolved_styles.insert(
        OccurrenceId::new("child"),
        BTreeMap::from([(
            "fill".to_owned(),
            ResolvedStyleSnapshot {
                style_name: "Brand Surface".to_owned(),
                style_kind: "paint".to_owned(),
                paints: vec![solid_paint(rgba(0.5, 0.2, 0.1, 1.0), None)],
                ..ResolvedStyleSnapshot::default()
            },
        )]),
    );
    let (list, _) = record_details(&doc, &resolved, "root", None);
    let d = detail_named(&list, "child");
    assert_eq!(
        d.styles.get("fill").map(String::as_str),
        Some("Brand Surface")
    );
}

#[test]
fn source_span_present_and_absent() {
    let root = frame("root", &["with_span", "without_span"]);
    let doc = doc_of(vec![
        root,
        rect("with_span", 20.0, 20.0),
        rect("without_span", 20.0, 20.0),
    ]);
    let span = SourceSpan {
        file: "screens/home.akdesign".to_owned(),
        line: 12,
        col: 5,
        start_byte: 100,
        end_byte: 180,
    };
    let sources = BTreeMap::from([(NodeId::new("with_span"), span.clone())]);

    let (with_sources, _) = record_details(&doc, &ResolvedView::default(), "root", Some(&sources));
    assert_eq!(detail_named(&with_sources, "with_span").source, Some(span));
    assert_eq!(detail_named(&with_sources, "without_span").source, None);

    let (without_sources, _) = record_details(&doc, &ResolvedView::default(), "root", None);
    assert_eq!(detail_named(&without_sources, "with_span").source, None);
}

#[test]
fn heap_bytes_counts_metadata_and_releases_on_drop() {
    let mut node = rect("rich", 40.0, 40.0);
    node.fills = vec![solid_paint(rgba(1.0, 0.0, 0.0, 1.0), Some("Theme.accent"))];
    node.strokes = vec![Stroke {
        paint: solid_paint(rgba(0.0, 0.0, 0.0, 1.0), Some("Theme.border")),
        dash_pattern: vec![4.0, 2.0],
        ..Stroke::default()
    }];
    node.effects = vec![Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: "CUSTOM_FX".to_owned(),
            raw: UnknownEffectRaw::default(),
        },
        color_token: None,
    }];
    node.style_refs
        .insert("fill".to_owned(), "Surface".to_owned());
    let doc = doc_of(vec![node]);
    let span = SourceSpan {
        file: "file.akdesign".to_owned(),
        line: 1,
        col: 1,
        start_byte: 0,
        end_byte: 10,
    };
    let sources = BTreeMap::from([(NodeId::new("rich"), span)]);

    let (list, metadata) = record_details(&doc, &ResolvedView::default(), "rich", Some(&sources));
    let d = detail_named(&list, "rich");
    assert!(d.heap_bytes() > "rich".len() + "Theme.accent".len() + "file.akdesign".len());
    assert!(metadata.current_bytes() >= d.heap_bytes());
    drop(list);
    assert_eq!(metadata.current_bytes(), 0);
}

#[test]
fn authored_tokens_survive_compiled_fig_round_trip() {
    let source = r##"
design "Test" {
    tokens "Theme" modes=[light, dark] default=light {
        color accent = #2255ff dark=#6688ff
        color border = #cccccc dark=#444444
        color ink = #111111 dark=#f5f5f5
        number alpha = 0.9 dark=0.7
    }
    page "Main" id="main" {
        artboard "Card" id="card" w=120 h=60 fill=$Theme.accent stroke=$Theme.border {
            bind opacity = $Theme.alpha
            text "Label" id="label" color=$Theme.ink
        }
    }
}
"##;
    let authored = parse_doc(source);
    let fig_bytes = compile_fig(&authored, &Default::default(), None).unwrap();
    let (imported, _) = import_fig(&fig_bytes).unwrap();
    let card_id = imported
        .nodes
        .values()
        .find(|n| n.name == "Card")
        .map(|n| n.id.0.clone())
        .expect("Card in imported .fig");
    let resolved = resolved_for(&imported, None);
    let (list, _) = record_details(&imported, &resolved, &card_id, None);

    let card = detail_named(&list, "Card");
    let label = detail_named(&list, "Label");
    assert_eq!(
        card.tokens.get("fills[0]").map(String::as_str),
        Some("Theme/accent"),
        "card tokens: {:?}",
        card.tokens
    );
    assert_eq!(
        card.tokens.get("strokes[0]").map(String::as_str),
        Some("Theme/border"),
        "card tokens: {:?}",
        card.tokens
    );
    assert_eq!(
        card.tokens.get("opacity").map(String::as_str),
        Some("Theme/alpha"),
        "card tokens: {:?}",
        card.tokens
    );
    assert_eq!(
        label
            .tokens
            .get("text.color")
            .or_else(|| label.tokens.get("fills[0]"))
            .map(String::as_str),
        Some("Theme/ink"),
        "label tokens: {:?}",
        label.tokens
    );
}
