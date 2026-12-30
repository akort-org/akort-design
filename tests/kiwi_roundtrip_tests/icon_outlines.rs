//! Icons in a `.fig`: other programs see their shape, and we still see an icon.

use std::fmt::Write as _;

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::{AkDesignDocument, AssetStore, NodeKind, NodeRecord, ParseMode};
use akort_design::kiwi::{KiwiValue, compile_fig, import_fig};
use akort_design::lang::parse_source;
use akort_design::text_icons::LucideIconResolver;
use akort_design::traits::IconResolver;
use tempfile::TempDir;

use crate::plugin_data::{edited, without_plugin_data};

const CELL: usize = 48;
const COLUMNS: usize = 12;

const TWO_SIZES: &str = r##"design "Icons" version=1 {
  artboard "Board" id="board" w=200 h=100 fill=#ffffff {
    icon "box" id="small" x=10 y=10 size=16 color=#c2552d
    icon "box" id="wide" x=40 y=10 w=60 h=30 color=#1e3a8a
  }
}
"##;

fn compiled(source: &str) -> Vec<u8> {
    let parsed = parse_source(source, None, ParseMode::Strict).unwrap();
    compile_fig(&parsed.document, &AssetStore::new(), None).unwrap()
}

fn drawn(fig: &[u8], board: &str) -> Vec<u8> {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("in.fig"), fig).unwrap();
    let engine = DesignEngine::new(dir.path()).unwrap();
    let (doc, _) = import_fig(fig).unwrap();
    let id = named(&doc, board).id.clone();
    let request = RenderRequest::default();
    let rendered = engine.render_direct("in.fig", Some(id.as_str()), &request);
    rendered.unwrap().output.image.pixels
}

fn named<'d>(doc: &'d AkDesignDocument, name: &str) -> &'d NodeRecord {
    let mut nodes = doc.nodes.values();
    nodes.find(|node| node.name == name).unwrap()
}

fn icons(doc: &AkDesignDocument) -> Vec<&NodeRecord> {
    let nodes = doc.nodes.values();
    nodes.filter(|node| node.kind == NodeKind::Icon).collect()
}

/// The numbers of the network and of the first fill outline of each vector in the file.
fn outlines(fig: &[u8]) -> Vec<(u32, u32)> {
    let found = std::cell::RefCell::new(Vec::new());
    edited(fig, |node| {
        if node["type"].as_str() != Some("VECTOR") {
            return;
        }
        let network = node["vectorData"].field("vectorNetworkBlob");
        let fills = node["fillGeometry"].as_array().unwrap();
        let fill = fills[0].field("commandsBlob");
        found.borrow_mut().push((
            network.and_then(KiwiValue::as_u32).unwrap(),
            fill.and_then(KiwiValue::as_u32).unwrap(),
        ));
    });
    found.into_inner()
}

#[test]
fn the_outline_of_every_bundled_icon_looks_like_the_icon() {
    let names = LucideIconResolver.list_icons();
    let mut source = format!(
        "design \"All\" version=1 {{ artboard \"Sheet\" id=\"sheet\" w={} h={} fill=#ffffff {{\n",
        CELL * COLUMNS,
        CELL * names.len().div_ceil(COLUMNS)
    );
    for (i, name) in names.iter().enumerate() {
        let (x, y) = (i % COLUMNS * CELL, i / COLUMNS * CELL);
        writeln!(
            source,
            "icon \"{name}\" id=\"i{i}\" x={x} y={y} size={CELL} color=#000000"
        )
        .unwrap();
    }
    source.push_str("} }");

    let own = compiled(&source);
    let plain = without_plugin_data(&own);
    let (doc, _) = import_fig(&plain).unwrap();
    assert!(
        icons(&doc).is_empty(),
        "nothing tells that these were icons"
    );
    let (icon, outline) = (drawn(&own, "Sheet"), drawn(&plain, "Sheet"));

    for (i, name) in names.iter().enumerate() {
        let (left, top) = (i % COLUMNS * CELL, i / COLUMNS * CELL);
        let (mut ink, mut worst) = (0_u32, 0_u8);
        for y in top..top + CELL {
            for x in left..left + CELL {
                let at = (y * CELL * COLUMNS + x) * 4;
                ink += u32::from(255 - icon[at]);
                worst = worst.max(icon[at].abs_diff(outline[at]));
            }
        }
        assert!(ink > 0, "`{name}` is drawn at all");
        assert!(worst <= 8, "`{name}` differs by {worst} of 255");
    }
}

#[test]
fn an_icon_stays_an_icon() {
    let fig = compiled(TWO_SIZES);
    let (doc, _) = import_fig(&fig).unwrap();
    let found = icons(&doc);
    assert_eq!(found.len(), 2);
    for icon in found {
        assert_eq!(icon.icon_name.as_deref(), Some("box"));
        assert_eq!(icon.vector, None);
    }
    let again = compile_fig(&doc, &AssetStore::new(), None).unwrap();
    assert_eq!(drawn(&fig, "Board"), drawn(&again, "Board"));
}

#[test]
fn sizes_of_an_icon_share_its_network() {
    let [small, wide] = outlines(&compiled(TWO_SIZES))[..] else {
        panic!("two icons");
    };
    assert_eq!(small.0, wide.0);
    assert_ne!(small.1, wide.1);
}

#[test]
fn an_icon_of_an_older_file_has_no_outline() {
    let older = edited(&compiled(TWO_SIZES), |node| {
        node.remove("vectorData");
        node.remove("fillGeometry");
    });
    let (doc, _) = import_fig(&older).unwrap();
    assert_eq!(icons(&doc).len(), 2);
}

#[test]
fn an_icon_that_was_redrawn_in_figma_is_a_vector() {
    let source = r##"design "Icons" version=1 {
  artboard "Board" id="board" w=100 h=50 fill=#ffffff {
    icon "box" id="kept" name="Kept" size=24 color=#000000
    icon "check" id="redrawn" name="Redrawn" x=40 size=24 color=#000000
  }
}
"##;
    let fig = compiled(source);
    let kept = outlines(&fig)[0].0;
    let redrawn = edited(&fig, |node| {
        if node["name"].as_str() == Some("Redrawn")
            && let Some(KiwiValue::Object(data)) = node.get_mut("vectorData")
        {
            data.insert("vectorNetworkBlob".to_owned(), KiwiValue::Uint(kept));
        }
    });
    let (doc, _) = import_fig(&redrawn).unwrap();
    assert_eq!(named(&doc, "Kept").kind, NodeKind::Icon);
    let vector = named(&doc, "Redrawn");
    assert_eq!((vector.kind, &vector.icon_name), (NodeKind::Vector, &None));
    assert!(vector.vector.is_some());
}

#[test]
fn another_icon_in_an_imported_file_gets_another_outline() {
    let source = r##"design "Icons" version=1 {
  artboard "Board" id="board" w=50 h=50 fill=#ffffff {
    icon "box" id="icon" name="Icon" size=24 color=#000000
  }
}
"##;
    let (mut doc, assets) = import_fig(&compiled(source)).unwrap();
    let id = named(&doc, "Icon").id.clone();
    doc.nodes.get_mut(&id).unwrap().icon_name = Some("check".to_owned());
    let changed = compile_fig(&doc, &assets, None).unwrap();
    let fresh = compiled(&source.replace("\"box\"", "\"check\""));

    let (doc, _) = import_fig(&changed).unwrap();
    assert_eq!(named(&doc, "Icon").icon_name.as_deref(), Some("check"));
    let plain = |fig: &[u8]| drawn(&without_plugin_data(fig), "Board");
    assert_eq!(plain(&changed), plain(&fresh));
}
