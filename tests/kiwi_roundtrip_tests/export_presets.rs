//! Export presets from the text to the .fig file and back.

use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, AssetStore, NodeId, ParseMode, PreservedFigData, TEXT_LEVEL,
};
use akort_design::kiwi::{
    KiwiValue, compile_fig, decode_binary_schema, decode_fig_container, decode_message, import_fig,
    read_zip_archive,
};
use akort_design::lang::{AkDesignFormatter, parse_source};
use akort_design::traits::DesignFormatter as _;

const PRESETS: [&str; 9] = [
    r#"export png scale=2 suffix="@2x""#,
    "export png scale=1 contents-only=false absolute-bounds=true bicubic=false",
    r#"export jpeg width=640 suffix="\"wide\"" color-profile=display-p3-v4 quality=0.8"#,
    "export svg scale=1 outline-text=false data-names=true ids=always stroke-masks=true",
    "export pdf height=300 color-profile=cmyk quality=0.5 print=true",
    "export mp4 scale=1 frame-rate-ratio=[30000, 1001] duration=2.5 codec=h264",
    "export gif scale=0.5 frame-rate=12 loop-count=-1 background=transparent",
    "export png scale=2 contents-only=unset absolute-bounds=unset color-profile=unset bicubic=unset",
    "export pdf scale=unset suffix=unset color-profile=srgb",
];

fn source(presets: &[&str]) -> String {
    let presets = presets.join("\n        ");
    format!(
        r#"design "Exports" version=1 {{
  page "Page" id="page" {{
    artboard "Screen" id="screen" x=0 y=0 w=100 h=80 {{
      rect "Box" id="box" x=10 y=10 w=30 h=20 {{
        {presets}
      }}
      rect "Plain" id="plain" x=50 y=10 w=30 h=20
    }}
  }}
}}
"#
    )
}

fn parse(presets: &[&str]) -> AkDesignDocument {
    parse_source(&source(presets), None, ParseMode::Strict)
        .unwrap()
        .document
}

fn compile(doc: &AkDesignDocument) -> Vec<u8> {
    compile_fig(doc, &AssetStore::new(), None).unwrap()
}

/// `exportSettings` of the node with this name.
fn stored(fig: &[u8], name: &str) -> Vec<BTreeMap<String, KiwiValue>> {
    let container = decode_fig_container(&read_zip_archive(fig).unwrap()["canvas.fig"]).unwrap();
    let schema = decode_binary_schema(&container.schema_raw).unwrap();
    let message = decode_message(&schema, "Message", &container.data_raw).unwrap();
    let nodes = message.field("nodeChanges").unwrap().as_array().unwrap();
    let named = |node: &&KiwiValue| node.field("name").and_then(KiwiValue::as_str) == Some(name);
    let node = nodes.iter().find(named).unwrap();
    let rows = node.field("exportSettings").and_then(KiwiValue::as_array);
    let rows = rows.unwrap_or(&[]).iter();
    rows.map(|row| row.as_object().unwrap().clone()).collect()
}

fn directives(doc: &AkDesignDocument) -> Vec<String> {
    let text = AkDesignFormatter::new().format(doc);
    let lines = text.lines().map(str::trim);
    lines
        .filter(|line| line.starts_with("export "))
        .map(str::to_owned)
        .collect()
}

#[test]
fn every_preset_comes_back_from_the_text_and_from_the_fig_file() {
    let doc = parse(&PRESETS);
    assert_eq!(directives(&doc), PRESETS);
    let fig = compile(&doc);
    let (imported, assets) = import_fig(&fig).unwrap();
    assert_eq!(directives(&imported), PRESETS);
    let again = compile_fig(&imported, &assets, None).unwrap();
    assert_eq!(stored(&again, "Box"), stored(&fig, "Box"));
    assert!(stored(&fig, "Plain").is_empty());
}

#[test]
fn a_short_preset_has_all_fields_that_figma_writes() {
    let fig = compile(&parse(&[
        r#"export png scale=2 suffix="@2x""#,
        "export svg",
    ]));
    let rows = stored(&fig, "Box");
    let word = |row: usize, field: &str| rows[row][field].as_str().unwrap().to_owned();
    let flag = |row: usize, field: &str| rows[row][field].as_bool().unwrap();
    assert_eq!(word(0, "suffix"), "@2x");
    assert_eq!(word(0, "imageType"), "PNG");
    assert_eq!(word(0, "colorProfile"), "DOCUMENT");
    let size = rows[0]["constraint"].as_object().unwrap();
    assert_eq!(size["type"].as_str(), Some("CONTENT_SCALE"));
    assert_eq!(size["value"].as_f32(), Some(2.0));
    assert!(flag(0, "contentsOnly") && flag(0, "useBicubicSampler"));
    assert!(!flag(0, "useAbsoluteBounds"));
    assert_eq!(rows[0].len(), 7);
    assert_eq!(word(1, "svgIDMode"), "IF_NEEDED");
    assert!(flag(1, "svgOutlineText") && !flag(1, "svgDataName"));
    assert_eq!(rows[1].len(), 12);
}

#[test]
fn a_changed_node_keeps_its_presets_and_a_removed_one_goes() {
    let (mut doc, assets) = import_fig(&compile(&parse(&PRESETS))).unwrap();
    let id = doc.nodes.values().find(|node| node.name == "Box").unwrap();
    let id: NodeId = id.id.clone();
    doc.nodes.get_mut(&id).unwrap().opacity = 0.5;
    let moved = compile_fig(&doc, &assets, None).unwrap();
    assert_eq!(stored(&moved, "Box").len(), PRESETS.len());
    doc.nodes.get_mut(&id).unwrap().export_presets.clear();
    let cleared = compile_fig(&doc, &assets, None).unwrap();
    assert!(stored(&cleared, "Box").is_empty());
}

#[test]
fn a_wrong_preset_is_an_error() {
    for (preset, expected) in [
        ("export bmp", "unknown export format `bmp`"),
        ("export png scale=0", "must be above 0"),
        ("export png scale=2 width=100", "one of `scale`"),
        ("export png size=2", "unknown `export` attribute `size`"),
        (
            "export pdf color-profile=lab",
            "unknown color-profile `lab`",
        ),
        ("export gif frame-rate=1.5", "must be a whole number"),
    ] {
        let error = parse_source(&source(&[preset]), None, ParseMode::Strict).unwrap_err();
        assert!(error.to_string().contains(expected), "{preset}: {error}");
    }
}

#[test]
fn a_setting_that_the_fig_version_lacks_fails_the_build() {
    let doc = parse(&["export pdf crop-marks=true"]);
    let error = compile_fig(&doc, &AssetStore::new(), None).unwrap_err();
    let error = error.to_string();
    assert!(error.contains("node `Box` (box)") && error.contains("`crop-marks`"));
}

#[test]
fn what_a_file_does_not_say_stays_unsaid() {
    let rows = stored(&compile(&parse(&PRESETS[7..])), "Box");
    let fields = |row: usize| rows[row].keys().map(String::as_str).collect::<Vec<_>>();
    assert_eq!(fields(0), ["constraint", "imageType", "suffix"]);
    assert!(!fields(1).contains(&"constraint") && !fields(1).contains(&"suffix"));
    assert!(fields(1).contains(&"contentsOnly"));
}

/// A text from before the language knew presets does not remove them by saying nothing.
#[test]
fn an_older_text_keeps_the_presets_of_its_file() {
    let (mut doc, assets) = import_fig(&compile(&parse(&PRESETS))).unwrap();
    let mut preserved = PreservedFigData::clone(doc.preserved.as_ref().unwrap());
    assert_eq!(preserved.text_level, TEXT_LEVEL);
    preserved.text_level = 0;
    doc.preserved = Some(preserved.into());
    let id = doc.nodes.values().find(|node| node.name == "Box").unwrap();
    let id: NodeId = id.id.clone();
    let node = doc.nodes.get_mut(&id).unwrap();
    node.export_presets.clear();
    for opacity in [1.0, 0.5] {
        doc.nodes.get_mut(&id).unwrap().opacity = opacity;
        let fig = compile_fig(&doc, &assets, None).unwrap();
        assert_eq!(stored(&fig, "Box").len(), PRESETS.len(), "{opacity}");
    }
}
