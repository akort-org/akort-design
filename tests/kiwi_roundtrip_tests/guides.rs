//! Layout guides, rulers, hanging punctuation and the presets of nested layers between the wire and the text.

use std::collections::BTreeMap;

use akort_design::ir::{AkDesignDocument, AssetStore, GuideFrom, PreservedFigData, Ruler};
use akort_design::kiwi::KiwiValue;

use crate::override_keys::{
    export, fig, import, instance_nc, layer_nc, node, rename, row, shown, split_and_link, text,
    wire_nodes,
};
use crate::preserved_roundtrip::{kv_obj, mk_guid};

const GUIDES: &str = "layoutGrids";
const RULERS: &str = "guides";
const PRESETS: &str = "exportSettings";
const HANGS: &str = "hangingPunctuation";

fn guide(start: &str, axis: &str, count: i32) -> KiwiValue {
    let color = ["r", "g", "b", "a"].map(|channel| (channel, KiwiValue::Float(0.72)));
    kv_obj([
        ("type", KiwiValue::enum_named(start)),
        ("axis", KiwiValue::enum_named(axis)),
        ("visible", KiwiValue::Bool(false)),
        ("numSections", KiwiValue::Int(count)),
        ("offset", KiwiValue::Float(16.0)),
        ("sectionSize", KiwiValue::Float(60.0)),
        ("gutterSize", KiwiValue::Float(12.0)),
        ("color", kv_obj(color)),
        ("pattern", KiwiValue::enum_named("STRIPES")),
    ])
}

fn preset() -> KiwiValue {
    let scale = [
        ("type", KiwiValue::enum_named("CONTENT_SCALE")),
        ("value", KiwiValue::Float(2.0)),
    ];
    kv_obj([
        ("imageType", KiwiValue::enum_named("PNG")),
        ("suffix", text("@2x")),
        ("constraint", kv_obj(scale)),
        ("contentsOnly", KiwiValue::Bool(true)),
    ])
}

fn list(items: Vec<KiwiValue>) -> KiwiValue {
    KiwiValue::Array(items)
}

fn guided_fig() -> Vec<u8> {
    let columns = || (GUIDES, list(vec![guide("STRETCH", "X", 12)]));
    let rows = || (GUIDES, list(vec![guide("MIN", "Y", i32::MAX)]));
    let ruler = kv_obj([
        ("axis", KiwiValue::enum_named("X")),
        ("offset", KiwiValue::Float(432.0)),
        ("guid", mk_guid(7, 0)),
    ]);
    let overrides = vec![
        row(&[(1, 10)], vec![(GUIDES, list(Vec::new()))]),
        row(
            &[(1, 11)],
            vec![(GUIDES, list(Vec::new())), (PRESETS, list(vec![preset()]))],
        ),
    ];
    let label = vec![
        ("textData", kv_obj([("characters", text("\"a\""))])),
        (HANGS, KiwiValue::Bool(true)),
    ];
    let nodes = vec![
        layer_nc(10, 1, "SYMBOL", "card", vec![columns()]),
        layer_nc(11, 10, "FRAME", "card.a", vec![rows()]),
        layer_nc(12, 1, "FRAME", "ruled", vec![(RULERS, list(vec![ruler]))]),
        layer_nc(13, 1, "TEXT", "quote", label),
        instance_nc(40, "use", 10, overrides),
    ];
    fig(nodes, vec![])
}

fn check(doc: &AkDesignDocument) {
    let guides = |id: &str| node(doc, id).guides.as_deref().expect(id);
    assert_eq!(guides("card").layout[0].count, Some(12));
    let rows = &guides("card.a").layout[0];
    assert_eq!((rows.from, rows.count), (GuideFrom::Start, None));
    assert_eq!(guides("ruled").rulers, [Ruler::X(432.0)]);
    assert!(
        node(doc, "quote")
            .text
            .as_ref()
            .expect("text")
            .hanging_punctuation
    );
    assert_eq!(node(doc, "use").guides, None);
    let inner = shown(doc, "use", "card.a");
    assert!(inner.guides.expect("frame").layout.is_empty());
    assert_eq!(inner.export_presets.len(), 1);
}

fn rename_all(doc: &mut AkDesignDocument) {
    for id in ["card", "card.a", "ruled", "quote", "use"] {
        rename(doc, id, &format!("{id} edited"));
    }
}

fn assert_same(source: &[u8], doc: &AkDesignDocument, assets: &AssetStore) {
    let (source, edited) = (wire_nodes(source), wire_nodes(&export(doc, assets)));
    for local in [10, 11, 12, 13, 40] {
        for field in [GUIDES, RULERS, HANGS] {
            let of =
                |nodes: &BTreeMap<(u32, u32), KiwiValue>| nodes[&(1, local)].field(field).cloned();
            assert_eq!(of(&edited), of(&source), "{local} {field}");
        }
    }
}

#[test]
fn an_edited_file_keeps_its_guides() {
    let bytes = guided_fig();
    let (mut doc, assets) = import(&bytes);
    check(&doc);
    check(&split_and_link(&doc, &assets));
    assert_same(&bytes, &doc, &assets);
    rename_all(&mut doc);
    assert_same(&bytes, &doc, &assets);
    check(&import(&export(&doc, &assets)).0);
}

#[test]
fn a_text_alone_gives_the_guides_back() {
    let (mut doc, assets) = import(&guided_fig());
    doc.preserved = None;
    let bytes = export(&doc, &assets);
    check(&import(&bytes).0);
    let nodes = wire_nodes(&bytes);
    let instance = nodes.values().find(|nc| {
        let kind = nc.field("type").and_then(KiwiValue::as_str);
        kind == Some("INSTANCE")
    });
    let data = instance
        .expect("instance")
        .field("symbolData")
        .expect("data");
    let rows = data.field("symbolOverrides").and_then(KiwiValue::as_array);
    let rows = rows.expect("rows").iter();
    let empty = rows.filter(|row| row.field(GUIDES) == Some(&list(Vec::new())));
    assert_eq!(empty.count(), 2, "for the instance and for its layer");
}

#[test]
fn an_older_text_keeps_the_guides_of_its_file() {
    let bytes = guided_fig();
    let (mut doc, assets) = import(&bytes);
    let mut preserved = PreservedFigData::clone(doc.preserved.as_ref().expect("preserved"));
    preserved.text_level = 7;
    doc.preserved = Some(preserved.into());
    for node in doc.nodes.values_mut() {
        node.guides = None;
        node.instance_overrides.clear();
        if let Some(text) = &mut node.text {
            text.hanging_punctuation = false;
        }
    }
    rename_all(&mut doc);
    assert_same(&bytes, &doc, &assets);
}
