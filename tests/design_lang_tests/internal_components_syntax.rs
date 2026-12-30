//! Internal component syntax tests.

use akort_design::error::DesignResult;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, Align, EllipseArc, INTERNAL_COMPONENTS_PAGE_ID, InstanceOverride,
    LayerFontOverride, LayerOverride, LayerPaddingOverride, LayerSizingOverride,
    LayerSpacingOverride, LayerTextBoxOverride, LetterSpacing, LineHeight, LineList, LinkOverride,
    ListStyle, NodeId, OverrideValue, PageMeta, ParseMode, SizingMode, TextAlign,
    TextAlignVertical, TextGrowth,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::linker::{link_project, load_project_graph};
use akort_design::traits::{DesignFormatter, DesignParser};
use tempfile::TempDir;

const MASTER: &str = r##"component "Card" id="card" w=10 h=10 {
  rect "Bg" id="card.bg" w=10 h=10 fill=#ff0000
}"##;
const INSTANCE: &str = r#"instance "Card" id="inst" component="card" w=10 h=10"#;

fn try_parse(src: &str) -> DesignResult<AkDesignDocument> {
    AkDesignParser::new()
        .parse(src, ParseMode::Strict)
        .map(|module| module.document)
}

fn parse(src: &str) -> AkDesignDocument {
    try_parse(src).unwrap_or_else(|err| panic!("strict parse failed: {err}\n{src}"))
}

fn format(doc: &AkDesignDocument) -> String {
    AkDesignFormatter::new().format(doc)
}

fn roundtrip(doc: &AkDesignDocument) -> (String, AkDesignDocument) {
    let text = format(doc);
    let reparsed = parse(&text);
    assert_eq!(format(&reparsed), text, "formatting must be a fixed point");
    (text, reparsed)
}

fn design(body: &str) -> String {
    format!("design \"T\" version=1 {{\n{body}\n}}\n")
}

fn page(body: &str) -> String {
    format!("page \"Visible\" id=\"page.main\" {{\n{body}\n}}")
}

fn block(body: &str) -> String {
    format!("internal-components {{\n{body}\n}}")
}

fn hidden_master_source(instance: &str) -> String {
    design(&format!("{}\n{}", page(instance), block(MASTER)))
}

fn block_count(text: &str) -> usize {
    text.matches("internal-components").count()
}

fn root_ids(doc: &AkDesignDocument) -> Vec<Vec<NodeId>> {
    doc.pages.iter().map(|p| p.root_children.clone()).collect()
}

#[test]
fn hidden_master_prints_one_block_and_roundtrips_without_adding_a_page() {
    let doc = parse(&hidden_master_source(INSTANCE));
    assert_eq!(doc.pages.len(), 1);
    assert_eq!(root_ids(&doc), [vec![NodeId::new("inst")]]);
    assert_eq!(doc.nodes[&NodeId::new("card")].parent, None);
    assert_eq!(
        doc.nodes[&NodeId::new("card.bg")].parent,
        Some(NodeId::new("card"))
    );

    let (text, reparsed) = roundtrip(&doc);
    assert_eq!(block_count(&text), 1, "{text}");
    assert!(text.find("page \"Visible\"") < text.find("internal-components"));
    assert_eq!(reparsed.nodes, doc.nodes);
    assert_eq!(reparsed.pages, doc.pages);
}

#[test]
fn explicit_internal_page_prints_as_the_block() {
    let base = parse(&hidden_master_source(INSTANCE));
    let mut doc = base.clone();
    doc.pages.push(PageMeta {
        id: NodeId::new(INTERNAL_COMPONENTS_PAGE_ID),
        name: "Internal".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![NodeId::new("card")],
    });

    let (text, reparsed) = roundtrip(&doc);
    assert_eq!(block_count(&text), 1, "{text}");
    let leaked = format!("id=\"{INTERNAL_COMPONENTS_PAGE_ID}\"");
    assert!(!text.contains(&leaked), "{text}");
    assert_eq!(reparsed.pages, base.pages);
    assert_eq!(reparsed.nodes, base.nodes);
}

#[test]
fn block_only_file_parses_to_the_internal_page() {
    let second = r#"component-set "Set" id="set" w=10 h=10 {}"#;
    let doc = parse(&design(&block(&format!("{MASTER}\n{second}"))));
    assert_eq!(doc.pages.len(), 1);
    assert_eq!(doc.pages[0].id.as_str(), INTERNAL_COMPONENTS_PAGE_ID);
    assert_eq!(
        root_ids(&doc),
        [vec![NodeId::new("card"), NodeId::new("set")]]
    );

    let (text, reparsed) = roundtrip(&doc);
    assert_eq!(block_count(&text), 1, "{text}");
    assert_eq!(reparsed.nodes, doc.nodes);
    assert_eq!(reparsed.pages, doc.pages);
}

#[test]
fn placed_components_never_print_the_block() {
    let nested = format!("frame \"Holder\" id=\"holder\" w=20 h=20 {{\n{MASTER}\n}}");
    for body in [MASTER, nested.as_str(), ""] {
        let (text, _) = roundtrip(&parse(&design(&page(body))));
        assert_eq!(block_count(&text), 0, "{text}");
    }
}

#[test]
fn invalid_blocks_are_rejected() {
    parse(&design(&block(MASTER)));
    let other = r#"component "Other" id="other" w=1 h=1"#;
    for (case, body) in [
        ("rect root", block(r#"rect "R" id="r" w=1 h=1"#)),
        ("frame root", block(r#"frame "F" id="f" w=1 h=1"#)),
        (
            "second block",
            format!("{}\n{}", block(MASTER), block(other)),
        ),
        ("missing id", block(r#"component "NoId" w=1 h=1"#)),
    ] {
        assert!(try_parse(&design(&body)).is_err(), "{case} must fail");
    }
}

fn override_base() -> AkDesignDocument {
    let second = r#"instance "Card" id="other" component="card" w=10 h=10"#;
    parse(&hidden_master_source(&format!("{INSTANCE}\n{second}")))
}

fn assert_override_line(target: &str, value: OverrideValue, expected: &str) {
    let mut doc = override_base();
    let overrides = vec![InstanceOverride {
        target_path: target.to_owned(),
        value,
    }];
    let id = NodeId::new("inst");
    doc.nodes.get_mut(&id).expect("instance").instance_overrides = overrides.clone();

    let (text, reparsed) = roundtrip(&doc);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("override "))
        .collect();
    assert_eq!(lines, [expected]);
    assert!(!text.contains("unsupported"), "{text}");
    assert_eq!(reparsed.nodes[&id].instance_overrides, overrides);
}

#[test]
fn cleared_fill_override_is_fill_none() {
    assert_override_line(
        "card.bg",
        OverrideValue::Fills(vec![]),
        r#"override "card.bg" fill=none"#,
    );
}

#[test]
fn legacy_empty_override_block_and_two_clears_survive() {
    let legacy = format!("{INSTANCE} {{\n override \"card.bg\" {{ }}\n}}");
    let second = r#"instance "Card" id="other" component="card" w=10 h=10 {
      override "card.bg" fill=none
    }"#;
    let doc = parse(&hidden_master_source(&format!("{legacy}\n{second}")));
    let (text, reparsed) = roundtrip(&doc);
    assert_eq!(text.matches("fill=none").count(), 2, "{text}");
    for id in ["inst", "other"] {
        let overrides = &reparsed.nodes[&NodeId::new(id)].instance_overrides;
        assert_eq!(overrides.len(), 1, "{id}");
        assert_eq!(overrides[0].value, OverrideValue::Fills(vec![]), "{id}");
    }
}

fn assert_layer_line(layer: LayerOverride, body: &str) {
    let expected = if body.is_empty() {
        r#"override "m.row" layer {}"#.to_owned()
    } else {
        format!("override \"m.row\" layer {{ {body} }}")
    };
    assert_override_line("m.row", OverrideValue::Layer(Box::new(layer)), &expected);
}

fn padding(
    top: Option<f32>,
    right: Option<f32>,
    bottom: Option<f32>,
    left: Option<f32>,
) -> LayerOverride {
    LayerOverride {
        padding: Some(LayerPaddingOverride {
            top,
            right,
            bottom,
            left,
        }),
        ..Default::default()
    }
}

fn spacing(gap: Option<f32>, counter_axis: Option<f32>) -> LayerOverride {
    LayerOverride {
        spacing: Some(LayerSpacingOverride { gap, counter_axis }),
        ..Default::default()
    }
}

fn sizing(horizontal: Option<SizingMode>, vertical: Option<SizingMode>) -> LayerOverride {
    LayerOverride {
        sizing: Some(LayerSizingOverride {
            horizontal,
            vertical,
        }),
        ..Default::default()
    }
}

fn font(font: LayerFontOverride) -> LayerOverride {
    LayerOverride {
        font: Some(font),
        ..Default::default()
    }
}

#[test]
fn full_layer_override_has_fixed_attribute_order() {
    let layer = LayerOverride {
        name: Some("a \"b\"".into()),
        locked: Some(true),
        proportions: None,
        clears_guides: false,
        exports: None,
        arc_data: Some(EllipseArc {
            start_angle: 0.0,
            end_angle: 1.5,
            inner_radius: 0.5,
        }),
        stroke_weight: Some(5.0),
        padding: padding(Some(11.0), Some(13.0), Some(14.0), Some(12.0)).padding,
        spacing: Some(LayerSpacingOverride {
            gap: Some(9.0),
            counter_axis: Some(4.0),
        }),
        sizing: Some(LayerSizingOverride {
            horizontal: Some(SizingMode::Hug),
            vertical: Some(SizingMode::Fill),
        }),
        font: Some(LayerFontOverride {
            family: Some("Inter".to_owned()),
            style: Some("Bold".to_owned()),
            weight: Some(700),
            italic: Some(true),
            size: Some(30.0),
            line_height: Some(LineHeight::Pixels(20.0)),
            letter_spacing: Some(LetterSpacing::Percent(2.0)),
        }),
        text_box: Some(LayerTextBoxOverride {
            growth: Some(TextGrowth::Height),
            truncates: Some(true),
            max_lines: Some(2),
            align: Some(TextAlign::Right),
            align_vertical: Some(TextAlignVertical::Center),
            list: Some(vec![
                LineList::default(),
                LineList {
                    style: ListStyle::Unordered,
                    level: 2,
                },
            ]),
        }),
        link: Some(LinkOverride::None),
        visual: None,
    };
    assert_layer_line(
        layer,
        "name=\"a \\\"b\\\"\" locked=true arc=[0, 1.5, 0.5] stroke-weight=5 pt=11 pr=13 pb=14 pl=12 gap=9 row-gap=4 w=hug h=fill \
         font=\"Inter\" font-style=\"Bold\" font-weight=700 italic=true font-size=30 \
         line-height=20px letter-spacing=2% auto-resize=height truncate=true max-lines=2 \
         align=right align-v=center list=[none, unordered 2] link=none",
    );
}

#[test]
fn single_field_layer_overrides_keep_zero_false_and_fixed() {
    let zero = Some(0.0);
    let f = LayerFontOverride::default;
    let cases = [
        (LayerOverride::default(), ""),
        (
            LayerOverride {
                text_box: Some(LayerTextBoxOverride {
                    growth: Some(TextGrowth::None),
                    truncates: Some(false),
                    max_lines: Some(0),
                    align: Some(TextAlign::Left),
                    align_vertical: Some(TextAlignVertical::Top),
                    list: Some(vec![]),
                }),
                ..Default::default()
            },
            "auto-resize=none truncate=false max-lines=0 align=left align-v=top list=none",
        ),
        (
            LayerOverride {
                arc_data: Some(EllipseArc {
                    start_angle: 0.0,
                    end_angle: 0.0,
                    inner_radius: 0.0,
                }),
                ..Default::default()
            },
            "arc=[0, 0, 0]",
        ),
        (
            LayerOverride {
                stroke_weight: zero,
                ..Default::default()
            },
            "stroke-weight=0",
        ),
        (padding(zero, None, None, None), "pt=0"),
        (padding(None, zero, None, None), "pr=0"),
        (padding(None, None, zero, None), "pb=0"),
        (padding(None, None, None, zero), "pl=0"),
        (spacing(zero, None), "gap=0"),
        (spacing(None, zero), "row-gap=0"),
        (sizing(Some(SizingMode::Fixed), None), "w=fixed"),
        (sizing(None, Some(SizingMode::Fixed)), "h=fixed"),
        (
            font(LayerFontOverride {
                family: Some("Inter".to_owned()),
                ..f()
            }),
            "font=\"Inter\"",
        ),
        (
            font(LayerFontOverride {
                style: Some("Bold".to_owned()),
                ..f()
            }),
            "font-style=\"Bold\"",
        ),
        (
            font(LayerFontOverride {
                weight: Some(0),
                ..f()
            }),
            "font-weight=0",
        ),
        (
            font(LayerFontOverride {
                italic: Some(false),
                ..f()
            }),
            "italic=false",
        ),
        (font(LayerFontOverride { size: zero, ..f() }), "font-size=0"),
        (
            font(LayerFontOverride {
                line_height: Some(LineHeight::Auto),
                ..f()
            }),
            "line-height=auto",
        ),
        (
            font(LayerFontOverride {
                line_height: Some(LineHeight::Percent(120.0)),
                ..f()
            }),
            "line-height=120%",
        ),
        (
            font(LayerFontOverride {
                letter_spacing: Some(LetterSpacing::Pixels(0.0)),
                ..f()
            }),
            "letter-spacing=0",
        ),
    ];
    for (layer, body) in cases {
        assert_layer_line(layer, body);
    }
}

#[test]
fn invalid_layer_overrides_are_rejected() {
    let source = |body: &str| {
        hidden_master_source(&format!(
            "{INSTANCE} {{\n override \"card.bg\" layer {{ {body} }}\n}}"
        ))
    };
    parse(&source("w=hug font-weight=700"));
    for body in ["bogus=1", "w=wide", "font-weight=70000"] {
        assert!(try_parse(&source(body)).is_err(), "{body} must fail");
    }
}

fn grid_source(attrs: &str) -> String {
    design(&page(&format!("rect \"Cell\" id=\"cell\" w=1 h=1 {attrs}")))
}

#[test]
fn grid_child_alignment_roundtrips_per_axis() {
    let values = [
        ("start", Align::Start),
        ("center", Align::Center),
        ("end", Align::End),
        ("stretch", Align::Stretch),
    ];
    for (word, align) in values {
        for (attr, x, y) in [
            ("grid-align-x", Some(align), None),
            ("grid-align-y", None, Some(align)),
        ] {
            let doc = parse(&grid_source(&format!("{attr}={word}")));
            let (text, reparsed) = roundtrip(&doc);
            assert!(text.contains(&format!("{attr}={word}")), "{text}");
            assert_eq!(text.matches("grid-align-").count(), 1, "{text}");
            let placement = reparsed.nodes[&NodeId::new("cell")]
                .grid_placement
                .expect("grid placement");
            assert_eq!(placement.grid_child_horizontal_align, x, "{attr}={word}");
            assert_eq!(placement.grid_child_vertical_align, y, "{attr}={word}");
        }
    }
    let (text, _) = roundtrip(&parse(&grid_source("grid-row=1")));
    assert!(!text.contains("grid-align-"), "{text}");
}

#[test]
fn grid_child_alignment_rejects_other_words() {
    for attr in ["grid-align-x", "grid-align-y"] {
        for word in ["baseline", "between", "middle"] {
            let src = grid_source(&format!("{attr}={word}"));
            assert!(try_parse(&src).is_err(), "{attr}={word} must fail");
        }
    }
}

fn link_single_file(source: &str) -> DesignResult<AkDesignDocument> {
    let temp = TempDir::new().expect("tempdir");
    std::fs::write(temp.path().join("app.akdesign"), source).expect("write");
    let jailed = JailedFs::new(temp.path()).expect("jailed fs");
    let graph = load_project_graph(
        &jailed as &dyn WorkspaceFs,
        &AkDesignParser::new(),
        "app.akdesign",
        ParseMode::Strict,
    )?;
    link_project(graph).map(|linked| linked.document)
}

#[test]
fn reference_to_hidden_master_links_without_placing_it() {
    let linked = link_single_file(&hidden_master_source(INSTANCE)).expect("link");
    assert!(linked.nodes.contains_key(&NodeId::new("card")));
    let master = NodeId::new("card");
    assert!(
        linked
            .pages
            .iter()
            .all(|p| !p.root_children.contains(&master))
    );
}

#[test]
fn missing_component_stays_fatal_with_or_without_the_block() {
    let broken = r#"instance "Card" id="inst" component="ghost" w=10 h=10"#;
    for source in [design(&page(broken)), hidden_master_source(broken)] {
        let err = link_single_file(&source).expect_err("broken ref must not link");
        let message = err.to_string();
        assert!(message.contains("unresolved component"), "{message}");
        assert!(message.contains("ghost"), "{message}");
    }
}
