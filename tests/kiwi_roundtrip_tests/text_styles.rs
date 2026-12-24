//! What a text style says about its letters: `.akdesign` to `.fig` and back, with the fields on the wire.

use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, AssetStore, ColorRgba, NodeId, NodeRecord, ParseMode, TextData,
};
use akort_design::kiwi::KiwiFigCompiler;
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::traits::{DesignFormatter as _, DesignParser as _, FigCompiler as _};
use serde_json::{Value, json};

use crate::common::decode_fig_message_parts;

/// A board with the text `abcd` in Inter, with `attrs` on the text and `body` in it.
fn document(attrs: &str, body: &str) -> AkDesignDocument {
    let source = format!(
        "design \"T\" version=1 {{\n  artboard \"Board\" id=\"board\" w=400 h=300 {{\n    text \"abcd\" id=\"t\" name=\"T\" x=8 y=8 w=100 h=40 font=\"Inter\" weight=400 size=20 color=#000000 {attrs} {{ {body} }}\n  }}\n}}\n"
    );
    parse(&source)
}

fn parse(source: &str) -> AkDesignDocument {
    AkDesignParser::new()
        .parse(source, ParseMode::LosslessImport)
        .unwrap_or_else(|err| panic!("{err}\n{source}"))
        .document
}

fn compile(doc: &AkDesignDocument) -> Result<Vec<u8>, DesignError> {
    KiwiFigCompiler::new().compile_fig(doc, &AssetStore::default(), None)
}

fn import(fig: &[u8]) -> AkDesignDocument {
    KiwiFigCompiler::new().import_fig(fig).expect("import").0
}

fn text_id(doc: &AkDesignDocument) -> NodeId {
    let is_text = |node: &&NodeRecord| node.name == "T";
    let node = doc.nodes.values().find(is_text).expect("text node");
    node.id.clone()
}

fn text_of(doc: &AkDesignDocument) -> TextData {
    doc.nodes[&text_id(doc)].text.clone().expect("text")
}

/// The record of the text node in `fig`.
fn wire(fig: &[u8]) -> Value {
    let (nodes, _) = decode_fig_message_parts(fig);
    let mut records = nodes.into_values().flatten();
    let text = records.find(|node| node["type"] == json!("TEXT"));
    text.expect("text on the wire")
}

/// Compiles the text, checks that it comes back the same through `.fig` and through its own source, and returns its record.
fn round_trip(attrs: &str, body: &str) -> Value {
    let authored = document(attrs, body);
    let fig = compile(&authored).unwrap_or_else(|err| panic!("{attrs}: {err}"));
    let imported = import(&fig);
    assert_eq!(text_of(&imported), text_of(&authored), "{attrs} {body}");
    let source = AkDesignFormatter::new().format(&imported);
    assert_eq!(text_of(&parse(&source)), text_of(&authored), "{source}");
    assert_eq!(compile(&imported).expect("compile again"), fig, "{attrs}");
    wire(&fig)
}

#[test]
fn opentype_features_reach_the_field_figma_keeps_them_in() {
    for (features, field, value) in [
        ("frac=1", "fontVariantNumericFraction", json!("DIAGONAL")),
        ("afrc=1", "fontVariantNumericFraction", json!("STACKED")),
        ("tnum=1", "fontVariantNumericSpacing", json!("TABULAR")),
        ("pnum=1", "fontVariantNumericSpacing", json!("PROPORTIONAL")),
        ("lnum=1", "fontVariantNumericFigure", json!("LINING")),
        ("onum=1", "fontVariantNumericFigure", json!("OLDSTYLE")),
        ("smcp=1", "fontVariantCaps", json!("SMALL")),
        ("smcp=1, c2sc=1", "fontVariantCaps", json!("ALL_SMALL")),
        ("subs=1", "fontVariantPosition", json!("SUB")),
        ("sups=1", "fontVariantPosition", json!("SUPER")),
        ("liga=0", "fontVariantCommonLigatures", json!(false)),
        ("calt=0", "fontVariantContextualLigatures", json!(false)),
        ("dlig=1", "fontVariantDiscretionaryLigatures", json!(true)),
        ("hlig=1", "fontVariantHistoricalLigatures", json!(true)),
        ("ordn=1", "fontVariantOrdinal", json!(true)),
        ("zero=1", "fontVariantSlashedZero", json!(true)),
        (
            "ss02=1, cv11=1",
            "toggledOnOTFeatures",
            json!(["CV11", "SS02"]),
        ),
        ("liga=1", "toggledOnOTFeatures", json!(["LIGA"])),
        (
            "pcap=1, c2pc=1",
            "toggledOnOTFeatures",
            json!(["C2PC", "PCAP"]),
        ),
        (
            "kern=0, dlig=0",
            "toggledOffOTFeatures",
            json!(["DLIG", "KERN"]),
        ),
    ] {
        let node = round_trip(&format!("opentype={{{features}}}"), "");
        assert_eq!(node[field], value, "{features}");
    }
    let node = round_trip("", "");
    let fields = node.as_object().expect("record").keys();
    let features = fields.filter(|key| key.starts_with("fontVariant") || key.contains("OTFeat"));
    assert_eq!(features.count(), 0, "a plain text states no feature");
}

#[test]
fn a_run_says_which_features_of_the_text_it_leaves_out() {
    let runs = "span start=0 end=2 font=\"Inter\" size=20 color=#000000 opentype={frac=1}
      span start=2 end=3 font=\"Inter\" size=20 color=#000000 opentype={tnum=1, calt=0, ss02=1}";
    let node = round_trip("opentype={tnum=1, calt=0, ss02=1}", runs);
    let rows = &node["textData"]["styleOverrideTable"];
    assert_eq!(rows[0]["fontVariantNumericFraction"], json!("DIAGONAL"));
    assert_eq!(rows[0]["fontVariantNumericSpacing"], json!("NORMAL"));
    assert_eq!(rows[0]["fontVariantContextualLigatures"], json!(true));
    assert_eq!(rows[0]["toggledOnOTFeatures"], json!([]));
    assert_eq!(rows[1]["fontVariantNumericSpacing"], json!("TABULAR"));
}

#[test]
fn an_edit_keeps_the_features_and_taking_one_away_is_stated() {
    let fig = compile(&document("opentype={tnum=1, calt=0}", "")).expect("compile");
    let mut doc = import(&fig);
    let id = text_id(&doc);
    let edit = |doc: &mut AkDesignDocument, change: &dyn Fn(&mut TextData)| {
        let node = doc.nodes.get_mut(&id).expect("node");
        change(node.text.as_mut().expect("text"));
        wire(&compile(doc).expect("compile the edit"))
    };
    let node = edit(&mut doc, &|text| {
        text.default_style.color = Some(ColorRgba::new(1.0, 0.0, 0.0, 1.0));
    });
    assert_eq!(node["fontVariantNumericSpacing"], json!("TABULAR"));
    assert_eq!(node["fontVariantContextualLigatures"], json!(false));
    let node = edit(&mut doc, &|text| {
        text.default_style.opentype_features.clear()
    });
    assert_eq!(node["fontVariantNumericSpacing"], json!("NORMAL"));
    assert_eq!(node["fontVariantContextualLigatures"], json!(true));
}

#[test]
fn features_a_fig_file_cannot_hold_are_an_error() {
    for features in ["salt=2", "abcd=1", "tnum=1, pnum=1", "c2sc=1"] {
        let err = compile(&document(&format!("opentype={{{features}}}"), "")).unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("OpenType features"),
            "{features}: {message}"
        );
        assert!(message.contains("text `t`"), "{message}");
    }
}

#[test]
fn feature_tags_have_one_spelling_and_off_by_default_is_left_out() {
    let text = text_of(&document("opentype={SS02=1, tnum=0, calt=0}", ""));
    let features: Vec<_> = text.default_style.opentype_features.into_iter().collect();
    assert_eq!(features, [("calt".to_owned(), 0), ("ss02".to_owned(), 1)]);
}

/// Tag, name and value of each axis that a record or a row states.
fn axes(style: &Value) -> Vec<(String, String, f64)> {
    let axes = style["fontVariations"].as_array().expect("axes").iter();
    let tag = |axis: &Value| {
        let tag = axis["axisTag"].as_u64().expect("tag");
        String::from_utf8(u32::try_from(tag).expect("tag").to_be_bytes().to_vec()).expect("tag")
    };
    let name = |axis: &Value| axis["axisName"].as_str().expect("name").to_owned();
    axes.map(|axis| {
        (
            tag(axis),
            name(axis),
            axis["value"].as_f64().expect("value"),
        )
    })
    .collect()
}

fn axis(tag: &str, name: &str, value: f64) -> (String, String, f64) {
    (tag.to_owned(), name.to_owned(), value)
}

#[test]
fn a_weight_that_the_font_style_does_not_name_is_an_axis() {
    let node = round_trip("font-style=\"Bold\" weight=600", "");
    assert_eq!(node["fontName"]["style"], json!("Bold"));
    assert_eq!(axes(&node), [axis("wght", "Weight", 600.0)]);
    // What the name says needs no axis.
    let node = round_trip("font-style=\"Bold\" weight=700", "");
    assert_eq!(node["fontVariations"], Value::Null);

    let node = round_trip(
        "font-style=\"Medium\" weight=450 axes={slnt=-4, wght=450.5, FILL=1, XTRA=2}",
        "",
    );
    let expected = [
        axis("FILL", "Fill", 1.0),
        axis("XTRA", "XTRA", 2.0),
        axis("slnt", "Slant", -4.0),
        axis("wght", "Weight", 450.5),
    ];
    assert_eq!(axes(&node), expected);
}

#[test]
fn a_run_states_its_axes_where_the_text_has_some() {
    let span = |range, style| format!("span {range} font=\"Inter\" size=20 color=#000000 {style}");
    let runs = [
        span("start=0 end=1", "font-style=\"Bold\" weight=700"),
        span("start=1 end=2", "font-style=\"Bold\" weight=650"),
    ]
    .join("\n");
    let node = round_trip("font-style=\"Bold\" weight=600", &runs);
    let rows = &node["textData"]["styleOverrideTable"];
    assert_eq!(rows[0]["fontVariations"], json!([]));
    assert_eq!(axes(&rows[1]), [axis("wght", "Weight", 650.0)]);
}

#[test]
fn an_edit_keeps_the_axes_and_a_new_weight_replaces_the_old() {
    let source = document("font-style=\"Bold\" weight=600 axes={slnt=0}", "");
    let mut doc = import(&compile(&source).expect("compile"));
    let id = text_id(&doc);
    let mut with_weight = |weight| {
        let node = doc.nodes.get_mut(&id).expect("node");
        node.text.as_mut().expect("text").default_style.font.weight = weight;
        axes(&wire(&compile(&doc).expect("compile the edit")))
    };
    let slant = axis("slnt", "Slant", 0.0);
    let weight = |value| axis("wght", "Weight", value);
    assert_eq!(with_weight(650), [slant.clone(), weight(650.0)]);
    assert_eq!(with_weight(700), [slant, weight(700.0)]);
}

#[test]
fn a_text_that_grows_and_is_cut_off_keeps_both() {
    for (attrs, resize, truncation) in [
        ("auto-resize=none", "NONE", Value::Null),
        ("auto-resize=truncate", "NONE", json!("ENDING")),
        ("auto-resize=height", "HEIGHT", Value::Null),
        ("auto-resize=height-truncate", "HEIGHT", json!("ENDING")),
        (
            "auto-resize=width-and-height",
            "WIDTH_AND_HEIGHT",
            Value::Null,
        ),
        (
            "auto-resize=width-and-height-truncate",
            "WIDTH_AND_HEIGHT",
            json!("ENDING"),
        ),
    ] {
        let node = round_trip(&format!("{attrs} max-lines=2"), "");
        assert_eq!(node["textAutoResize"], json!(resize), "{attrs}");
        assert_eq!(node["textTruncation"], truncation, "{attrs}");
        assert_eq!(node["maxLines"], json!(2), "{attrs}");
    }
}

/// A grid of two columns with one child, a text of `attrs`.
fn grid_document(attrs: &str) -> AkDesignDocument {
    parse(&format!(
        "design \"T\" version=1 {{\n  artboard \"Board\" id=\"board\" w=200 h=80 layout=grid grid-cols=[100, 100] grid-rows=[80] {{\n    text \"abcd\" id=\"t\" name=\"T\" w=40 h=20 font=\"Inter\" size=14 color=#000000 {attrs}\n  }}\n}}\n"
    ))
}

#[test]
fn a_grid_child_keeps_its_place_in_the_cell() {
    let placed = |doc: &AkDesignDocument| doc.nodes[&text_id(doc)].grid_placement;
    for (attrs, horizontal, vertical) in [
        (
            "grid-align-x=center grid-align-y=center",
            json!("CENTER"),
            json!("CENTER"),
        ),
        ("grid-align-x=end", json!("MAX"), Value::Null),
        ("grid-align-y=start", Value::Null, json!("MIN")),
        ("", Value::Null, Value::Null),
    ] {
        let authored = grid_document(&format!("grid-row=1 grid-col=2 {attrs}"));
        let fig = compile(&authored).expect("compile");
        let node = wire(&fig);
        assert_eq!(node["gridChildHorizontalAlign"], horizontal, "{attrs}");
        assert_eq!(node["gridChildVerticalAlign"], vertical, "{attrs}");
        let imported = import(&fig);
        assert_eq!(placed(&imported), placed(&authored), "{attrs}");
        let source = AkDesignFormatter::new().format(&imported);
        assert_eq!(placed(&parse(&source)), placed(&authored), "{source}");
        assert_eq!(compile(&imported).expect("compile again"), fig, "{attrs}");
    }
    let err = compile(&grid_document("grid-align-x=stretch")).unwrap_err();
    assert!(err.to_string().contains("grid-align-x"), "{err}");
}

#[test]
fn the_look_of_a_decoration_and_the_trim_reach_the_wire() {
    let number = |value: f64, units: &str| json!({"value": value, "units": units});
    let red = json!([{
        "type": "SOLID", "color": {"r": 1.0, "g": 0.0, "b": 0.0, "a": 1.0},
        "opacity": 0.5, "visible": true, "blendMode": "NORMAL"
    }]);
    for (attrs, field, value) in [
        (
            "decoration-style=dotted",
            "textDecorationStyle",
            json!("DOTTED"),
        ),
        (
            "decoration-style=wavy",
            "textDecorationStyle",
            json!("WAVY"),
        ),
        (
            "decoration-thickness=2.5",
            "textDecorationThickness",
            number(2.5, "PIXELS"),
        ),
        (
            "decoration-thickness=20%",
            "textDecorationThickness",
            number(20.0, "PERCENT"),
        ),
        (
            "underline-offset=3",
            "textUnderlineOffset",
            number(3.0, "PIXELS"),
        ),
        (
            "underline-offset=-10%",
            "textUnderlineOffset",
            number(-10.0, "PERCENT"),
        ),
        ("skip-ink=true", "textDecorationSkipInk", json!(true)),
        ("skip-ink=false", "textDecorationSkipInk", json!(false)),
        (
            "decoration-color=rgba(1, 0, 0, 0.5)",
            "textDecorationFillPaints",
            red,
        ),
        (
            "leading-trim=cap-height",
            "leadingTrim",
            json!("CAP_HEIGHT"),
        ),
    ] {
        let node = round_trip(&format!("decoration=underline {attrs}"), "");
        assert_eq!(node[field], value, "{attrs}");
    }
    let node = round_trip("decoration=underline", "");
    let fields = node.as_object().expect("record").keys();
    let look = fields.filter(|key| {
        let is_look = key.starts_with("textDecoration") && *key != "textDecoration";
        is_look || *key == "textUnderlineOffset" || *key == "leadingTrim"
    });
    assert_eq!(look.count(), 0, "a plain underline states no look");
}

#[test]
fn a_run_says_which_look_of_the_text_it_leaves_out() {
    let runs = "span start=0 end=2 font=\"Inter\" size=20 color=#000000 decoration=underline
      span start=2 end=3 font=\"Inter\" size=20 color=#000000 decoration=underline decoration-style=dotted decoration-thickness=3 decoration-color=#00ff00";
    let attrs = "decoration=underline decoration-style=wavy decoration-thickness=2 underline-offset=4 decoration-color=#ff0000";
    let node = round_trip(attrs, runs);
    let rows = &node["textData"]["styleOverrideTable"];
    let auto = json!({"value": 0.0, "units": "RAW"});
    assert_eq!(rows[0]["textDecorationStyle"], json!("SOLID"));
    assert_eq!(rows[0]["textDecorationThickness"], auto);
    assert_eq!(rows[0]["textDecorationFillPaints"], json!([]));
    assert_eq!(rows[1]["textDecorationStyle"], json!("DOTTED"));
    assert_eq!(rows[1]["textUnderlineOffset"], auto);
}

/// Figma draws a text without a paint as nothing, so the black that such a text has here is stated.
#[test]
fn a_text_without_a_fill_is_black_and_one_that_says_none_stays_without() {
    let stroke = "stroke #ff0000 weight=2 align=center";
    for (attrs, body, is_black) in [
        ("", "", true),
        ("fill=none", "", false),
        ("", stroke, false),
        ("fill=none", stroke, false),
    ] {
        let source = format!(
            "design \"T\" version=1 {{\n  artboard \"Board\" id=\"board\" w=400 h=300 {{\n    text \"abcd\" id=\"t\" name=\"T\" w=100 h=40 font=\"Inter\" size=20 {attrs} {{ {body} }}\n  }}\n}}\n"
        );
        let fig = compile(&parse(&source)).expect("compile");
        let paints = wire(&fig)["fillPaints"].clone();
        let color = json!({"r": 0.0, "g": 0.0, "b": 0.0, "a": 1.0});
        let wanted = if is_black { color } else { Value::Null };
        assert_eq!(paints[0]["color"], wanted, "{attrs} {body}: {paints}");

        let imported = import(&fig);
        assert_eq!(text_of(&imported).no_fill, !is_black, "{attrs} {body}");
        let source = AkDesignFormatter::new().format(&imported);
        assert_eq!(source.contains("fill=none"), !is_black, "{source}");
        assert_eq!(text_of(&parse(&source)), text_of(&imported), "{source}");
        assert_eq!(compile(&imported).expect("compile again"), fig);
        let again = wire(&compile(&parse(&source)).expect("compile its source"));
        assert_eq!(again["fillPaints"], paints, "{source}");
    }
}

#[test]
fn a_new_text_asks_for_the_layout_of_today_and_an_imported_one_keeps_its_own() {
    let versions = |node: &Value| {
        [
            "textUserLayoutVersion",
            "textExplicitLayoutVersion",
            "textBidiVersion",
        ]
        .map(|field| node[field].clone())
    };
    let fig = compile(&document("", "")).expect("compile");
    assert_eq!(versions(&wire(&fig)), [json!(5), json!(1), json!(1)]);
    let mut doc = import(&fig);
    let id = text_id(&doc);
    let node = doc.nodes.get_mut(&id).expect("node");
    node.text.as_mut().expect("text").content = "other".to_owned();
    let edited = compile(&doc).expect("compile the edit");
    assert_eq!(versions(&wire(&edited)), [json!(5), json!(1), json!(1)]);
}

#[test]
fn a_weight_gets_the_style_name_of_its_family() {
    let source = |family: &str, attrs: &str| {
        parse(&format!(
            "design \"T\" version=1 {{\n  artboard \"Board\" id=\"board\" w=400 h=300 {{\n    text \"abcd\" id=\"t\" name=\"T\" w=100 h=40 font=\"{family}\" {attrs}\n  }}\n}}\n"
        ))
    };
    for (family, attrs, style) in [
        ("Inter", "weight=600", "Semi Bold"),
        ("Inter", "weight=800", "Extra Bold"),
        ("Inter", "weight=200", "Extra Light"),
        ("Inter", "weight=600 italic=true", "Semi Bold Italic"),
        ("DM Sans", "weight=600", "SemiBold"),
        ("IBM Plex Sans", "weight=600", "SemiBold"),
        ("Inter", "font-style=\"SemiBold\" weight=600", "SemiBold"),
    ] {
        let node = wire(&compile(&source(family, attrs)).expect("compile"));
        assert_eq!(node["fontName"]["style"], json!(style), "{family} {attrs}");
        assert_eq!(node["fontVariations"], Value::Null, "{family} {attrs}");
    }
}
