//! Links of texts between the wire, the text and split projects.

use akort_design::ir::{
    AkDesignDocument, LinkOverride, LinkTarget, NodeId, OverrideValue, PreservedFigData, TextLink,
};
use akort_design::kiwi::KiwiValue;

use crate::override_keys::{
    export, fig, import, instance_nc, layer_nc, node, rename, row, shown, split_and_link, text,
    wire_nodes,
};
use crate::preserved_roundtrip::{kv_obj, mk_guid};

const URL: &str = "https://a.b/?q=\"x\"&r=1";
/// A node that the file does not have.
const NOWHERE: (u32, u32) = (55343, 13515);

fn to_url() -> (&'static str, KiwiValue) {
    ("hyperlink", kv_obj([("url", text(URL))]))
}

fn to_node((session, local): (u32, u32)) -> (&'static str, KiwiValue) {
    ("hyperlink", kv_obj([("guid", mk_guid(session, local))]))
}

/// `textData` of "abcd", whose last two letters have the style `row`.
fn styled(style: (&'static str, KiwiValue)) -> (&'static str, KiwiValue) {
    let ids = [0, 0, 1, 1].map(KiwiValue::Uint).to_vec();
    let entry = kv_obj([("styleID", KiwiValue::Uint(1)), style]);
    let data = [
        ("characters", text("abcd")),
        ("characterStyleIDs", KiwiValue::Array(ids)),
        ("styleOverrideTable", KiwiValue::Array(vec![entry])),
    ];
    ("textData", kv_obj(data))
}

fn linked_fig() -> Vec<u8> {
    let plain = || ("textData", kv_obj([("characters", text("x"))]));
    let empty = || ("hyperlink", KiwiValue::Object(Default::default()));
    let rows = vec![row(&[(1, 12)], vec![empty()])];
    let nodes = vec![
        layer_nc(10, 1, "SYMBOL", "card", vec![]),
        layer_nc(12, 10, "TEXT", "card.label", vec![plain(), to_url()]),
        layer_nc(
            20,
            1,
            "TEXT",
            "parts",
            vec![styled(to_node((1, 10))), to_url()],
        ),
        layer_nc(21, 1, "TEXT", "page", vec![plain(), to_node((1, 1))]),
        layer_nc(22, 1, "TEXT", "lost", vec![plain(), to_node(NOWHERE)]),
        layer_nc(23, 1, "TEXT", "lost.too", vec![plain(), to_node(NOWHERE)]),
        layer_nc(24, 1, "TEXT", "unlinked", vec![plain(), empty()]),
        instance_nc(40, "quiet", 10, rows),
    ];
    fig(nodes, vec![])
}

fn target_of(doc: &AkDesignDocument, id: &str) -> Vec<Option<String>> {
    let text = node(doc, id).text.as_ref().expect("text");
    let runs = text.runs.iter().map(|run| &run.style);
    let styles = std::iter::once(&text.default_style).chain(runs);
    let links = styles.map(|style| style.link.as_ref());
    let targets = links.map(|link| match &link?.target {
        LinkTarget::Url(url) => Some(url.clone()),
        LinkTarget::Node(id) => Some(id.to_string()),
    });
    targets.collect()
}

fn check(doc: &AkDesignDocument) {
    let target = |id| target_of(doc, id);
    let to = |id: &str| Some(id.to_owned());
    assert_eq!(target("card.label"), [to(URL)]);
    assert_eq!(target("parts"), [to(URL), to("card")]);
    assert_eq!(target("page"), [to("page1")]);
    assert_eq!(target("lost"), [to("55343:13515")]);
    assert_eq!(target("unlinked"), [None]);
    let quiet = shown(doc, "quiet", "card.label").text.expect("text");
    assert_eq!(quiet.default_style.link, None);
}

#[test]
fn links_name_nodes_and_pages_by_id_and_go_back_to_their_guids() {
    let bytes = linked_fig();
    let (mut doc, assets) = import(&bytes);
    check(&doc);
    let preserved = doc.preserved.as_ref().expect("preserved");
    let entries = preserved.import_diagnostics().entries();
    let missing = entries.get("LinkTargetMissing").expect("reported");
    assert_eq!(missing.count, 1, "once for each target");

    let untouched = wire_nodes(&export(&doc, &assets));
    for id in ["parts", "page", "lost", "unlinked", "quiet"] {
        let name = format!("{id} edited");
        rename(&mut doc, id, &name);
    }
    let edited = export(&doc, &assets);
    let (source, edited_nodes) = (wire_nodes(&bytes), wire_nodes(&edited));
    for local in [20, 21, 22, 24] {
        let of = |nodes: &std::collections::BTreeMap<(u32, u32), KiwiValue>| {
            nodes[&(1, local)].field("hyperlink").cloned()
        };
        assert_eq!(of(&edited_nodes), of(&source), "{local}");
        assert_eq!(of(&untouched), of(&source), "{local}");
    }
    check(&import(&edited).0);
}

#[test]
fn a_link_follows_its_target_into_another_file_of_the_project() {
    let (doc, assets) = import(&linked_fig());
    let mut linked = split_and_link(&doc, &assets);
    check(&linked);
    rename(&mut linked, "card", "Another name");
    check(&linked);
    check(&import(&export(&linked, &assets)).0);
}

#[test]
fn a_target_that_is_no_node_and_no_guid_is_an_error() {
    let (mut doc, assets) = import(&linked_fig());
    let label = doc.nodes.get_mut(&NodeId::new("page")).expect("page");
    label.text.as_mut().expect("text").default_style.link = Some(TextLink {
        target: LinkTarget::Node(NodeId::new("intro")),
        new_tab: false,
    });
    let compiled = akort_design::kiwi::KiwiFigCompiler::new();
    let result = akort_design::traits::FigCompiler::compile_fig(&compiled, &doc, &assets, None);
    let err = result.expect_err("no such node").to_string();
    assert!(err.contains("`intro`"), "{err}");
}

/// A text from before the language had links, lists of single lines and names in overrides does not take them away.
#[test]
fn an_older_text_keeps_the_links_it_could_not_say() {
    let (mut doc, assets) = import(&linked_fig());
    let mut preserved = PreservedFigData::clone(doc.preserved.as_ref().expect("preserved"));
    preserved.text_level = 6;
    doc.preserved = Some(preserved.into());
    for node in doc.nodes.values_mut() {
        if let Some(text) = &mut node.text {
            text.default_style.link = None;
            for run in &mut text.runs {
                run.style.link = None;
            }
        }
        node.instance_overrides.retain(|own| match &own.value {
            OverrideValue::Layer(layer) => layer.link != Some(LinkOverride::None),
            _ => true,
        });
    }
    let bytes = export(&doc, &assets);
    check(&import(&bytes).0);
}
