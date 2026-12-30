//! Our own plugin data in a `.fig`: it may add what the format cannot hold, and never changes what the file says.

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::{AssetStore, OverrideValue, ParseMode};
use akort_design::kiwi::{
    KiwiValue, compile_fig, decode_binary_schema, decode_fig_container, decode_message,
    encode_fig_container, encode_message, import_fig, read_zip_archive,
};
use akort_design::lang::parse_source;
use tempfile::TempDir;

const SOURCE: &str = r##"design "Plugin data" version=1 {
  page "Page" id="page" {
    frame "Board" id="board" x=0 y=0 w=300 h=300 fill=#ffffff {
      text "Under" id="under" x=10 y=10 w=100 h=20 font="Inter" size=12 fill=#000000 decoration=underline
      text "Edge" id="edge" x=10 y=40 w=150 h=60 font="Inter" size=40 {
        stroke #ff0000 weight=2 align=center
      }
      component "Card" id="card" x=10 y=120 w=120 h=40 fill=#ddeeff radius=6 {
        text "Title" id="title" name="title" x=8 y=8 w=100 h=20 font="Inter" size=14 fill=#000000
      }
      instance "Card" id="used" x=10 y=180 w=120 h=40 component="card" {
        override "title" text="Ours"
      }
    }
  }
}
"##;

/// The same file with `edit` made to each of its nodes.
pub(crate) fn edited(
    fig: &[u8],
    edit: impl Fn(&mut std::collections::BTreeMap<String, KiwiValue>),
) -> Vec<u8> {
    let archive = read_zip_archive(fig).ok();
    let canvas = archive
        .as_ref()
        .map_or(fig, |entries| &entries["canvas.fig"]);
    let container = decode_fig_container(canvas).unwrap();
    let schema = decode_binary_schema(&container.schema_raw).unwrap();
    let mut message = decode_message(&schema, "Message", &container.data_raw).unwrap();
    let KiwiValue::Object(fields) = &mut message else {
        panic!("a message is an object");
    };
    let Some(KiwiValue::Array(nodes)) = fields.get_mut("nodeChanges") else {
        panic!("no nodes");
    };
    for node in nodes {
        if let KiwiValue::Object(node) = node {
            edit(node);
        }
    }
    let data = encode_message(&schema, "Message", &message).unwrap();
    encode_fig_container(
        container.kind,
        container.version,
        &container.schema_raw,
        &data,
    )
    .unwrap()
}

fn compiled() -> Vec<u8> {
    let parsed = parse_source(SOURCE, None, ParseMode::Strict).unwrap();
    compile_fig(&parsed.document, &AssetStore::new(), None).unwrap()
}

fn drawn(fig: &[u8]) -> Vec<u8> {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("in.fig"), fig).unwrap();
    let engine = DesignEngine::new(dir.path()).unwrap();
    let (doc, _) = import_fig(fig).unwrap();
    let board = doc
        .nodes
        .values()
        .find(|node| node.name == "Board")
        .unwrap();
    let request = RenderRequest::default();
    let rendered = engine.render_direct("in.fig", Some(board.id.as_str()), &request);
    rendered.unwrap().output.image.pixels
}

/// The file as Figma saves it: it says of each instance how its layers lie.
fn saved_by_figma(fig: &[u8]) -> Vec<u8> {
    edited(fig, |node| {
        if node["type"].as_str() == Some("INSTANCE") {
            node.insert("derivedSymbolData".to_owned(), KiwiValue::Array(vec![]));
        }
    })
}

pub(crate) fn without_plugin_data(fig: &[u8]) -> Vec<u8> {
    edited(fig, |node| {
        node.remove("pluginData");
    })
}

#[test]
fn a_file_looks_the_same_with_and_without_our_plugin_data() {
    let own = compiled();
    let plain = drawn(&own);
    assert!(plain == drawn(&without_plugin_data(&own)), "our own file");
    let saved = saved_by_figma(&own);
    assert!(
        drawn(&saved) == drawn(&without_plugin_data(&saved)),
        "a file that Figma saved"
    );
}

#[test]
fn an_override_that_was_changed_in_figma_wins_over_our_copy_of_it() {
    let own = compiled();
    let retitled = edited(&saved_by_figma(&own), |node| {
        let Some(KiwiValue::Object(data)) = node.get_mut("symbolData") else {
            return;
        };
        let Some(KiwiValue::Array(rows)) = data.get_mut("symbolOverrides") else {
            return;
        };
        for row in rows {
            if let KiwiValue::Object(row) = row
                && let Some(KiwiValue::Object(text)) = row.get_mut("textData")
            {
                let characters = KiwiValue::String("Theirs".to_owned());
                text.insert("characters".to_owned(), characters);
            }
        }
    });
    let texts = |fig: &[u8]| -> Vec<OverrideValue> {
        let (doc, _) = import_fig(fig).unwrap();
        let instance = doc.nodes.values().find(|node| node.component_id.is_some());
        let overrides = instance.unwrap().instance_overrides.iter();
        overrides.map(|own| own.value.clone()).collect()
    };
    assert_eq!(texts(&own), [OverrideValue::Text("Ours".to_owned())]);
    assert_eq!(texts(&retitled), [OverrideValue::Text("Theirs".to_owned())]);
}
