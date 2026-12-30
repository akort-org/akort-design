//! Descriptions, links to documentation, and scopes and code names of variables between the wire and the text.

use akort_design::ir::{AkDesignDocument, AssetStore, PreservedFigData};
use akort_design::kiwi::KiwiValue;

use crate::override_keys::{
    export, fig, import, instance_nc, layer_nc, node, rename, split_and_link, text, wire_nodes,
};
use crate::preserved_roundtrip::{kv_obj, mk_guid, mk_nc, mk_pi};

const TEXT: &str = "symbolDescription";
const HTML: &str = "description";
const LINKS: &str = "symbolLinks";
const WORDS: &str = "Say \"yes\"\nor no";
const COPY: &str = "<p>Say &quot;yes&quot;<br>or no</p>";
const MORE: &str = "<p>Say <strong>yes</strong></p>";

type Extra = Vec<(&'static str, KiwiValue)>;

fn links(uri: &str) -> (&'static str, KiwiValue) {
    let link = [("uri", text(uri)), ("displayName", text("Docs"))];
    (LINKS, KiwiValue::Array(vec![kv_obj(link)]))
}

fn words() -> Extra {
    vec![
        (TEXT, text(WORDS)),
        (HTML, text(COPY)),
        links("https://a.b"),
    ]
}

fn with(mut nc: KiwiValue, extra: Extra) -> KiwiValue {
    if let KiwiValue::Object(fields) = &mut nc {
        fields.extend(
            extra
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value)),
        );
    }
    nc
}

/// Records on the internal canvas.
fn resources() -> Vec<KiwiValue> {
    let on_canvas = |local: u32| ("parentIndex", mk_pi(0, 1, &format!("a{local}")));
    let word = KiwiValue::enum_named;
    let set = kv_obj([("guid", mk_guid(1, 70))]);
    let mode = [("id", mk_guid(1, 71)), ("name", text("light"))];
    let value = kv_obj([
        ("value", kv_obj([("floatValue", KiwiValue::Float(4.0))])),
        ("dataType", word("FLOAT")),
        ("resolvedDataType", word("FLOAT")),
    ]);
    let value = kv_obj([("modeID", mk_guid(1, 71)), ("variableData", value)]);
    let code = kv_obj([("platform", word("WEB")), ("value", text("var(--gap)"))]);
    let entries = |rows| kv_obj([("entries", KiwiValue::Array(rows))]);
    let internal = vec![
        ("parentIndex", mk_pi(0, 0, "#")),
        ("internalOnly", KiwiValue::Bool(true)),
    ];
    let set_fields = vec![
        on_canvas(70),
        ("variableSetModes", KiwiValue::Array(vec![kv_obj(mode)])),
    ];
    let variable = vec![
        on_canvas(72),
        ("variableSetID", set),
        ("variableResolvedType", word("FLOAT")),
        ("variableDataValues", entries(vec![value])),
        ("variableScopes", KiwiValue::Array(vec![word("GAP")])),
        ("codeSyntax", entries(vec![code])),
        (HTML, text("Gap")),
        (TEXT, text("Gap")),
    ];
    let style = vec![
        on_canvas(73),
        ("styleType", word("EFFECT")),
        ("styleDescription", text("Shadow of a card")),
        (HTML, text("Shadow of a card")),
    ];
    vec![
        mk_nc(0, 1, "CANVAS", "Internal Only Canvas", internal),
        mk_nc(1, 70, "VARIABLE_SET", "Space", set_fields),
        mk_nc(1, 72, "VARIABLE", "gap", variable),
        mk_nc(1, 73, "RECTANGLE", "Card", style),
    ]
}

fn documented_fig() -> Vec<u8> {
    let other = vec![(TEXT, text("Mine")), links("https://a.b")];
    let mut nodes = vec![
        layer_nc(10, 1, "SYMBOL", "card", words()),
        layer_nc(
            11,
            10,
            "RECTANGLE",
            "card.a",
            vec![(HTML, text(MORE)), (LINKS, KiwiValue::Array(Vec::new()))],
        ),
        with(instance_nc(40, "same", 10, vec![]), words()),
        instance_nc(41, "silent", 10, vec![]),
        with(instance_nc(42, "other", 10, vec![]), other),
    ];
    nodes.extend(resources());
    fig(nodes, vec![])
}

fn check(doc: &AkDesignDocument) {
    let of = |id: &str| node(doc, id).documentation.as_deref();
    let card = of("card").expect("card");
    assert_eq!(
        (card.text.as_deref(), card.html.as_deref()),
        (Some(WORDS), None)
    );
    assert_eq!(of("card.a").expect("part").html.as_deref(), Some(MORE));
    assert_eq!(of("same"), None, "said by the component");
    let silent = of("silent").expect("silent");
    assert_eq!(silent.text.as_deref(), Some(""));
    assert_eq!(silent.links.as_deref(), Some(&[][..]));
    let other = of("other").expect("other");
    assert_eq!((other.text.as_deref(), &other.links), (Some("Mine"), &None));
    let usage = doc.collections["Space"].variables["gap"].usage.as_deref();
    let usage = usage.expect("usage");
    assert_eq!(usage.scopes.as_deref(), Some(&["GAP".to_owned()][..]));
    assert_eq!(usage.code["WEB"], "var(--gap)");
    let style = doc.styles["Card"].documentation.as_deref().expect("style");
    assert_eq!(style.text.as_deref(), Some("Shadow of a card"));
}

/// Changes every record without touching what it documents.
fn edit(doc: &mut AkDesignDocument) {
    for id in ["card", "card.a", "same", "silent", "other"] {
        rename(doc, id, &format!("{id} edited"));
    }
    let space = doc.collections.get_mut("Space").expect("collection");
    let gap = space.variables.get_mut("gap").expect("variable");
    for value in gap.values_by_mode.values_mut() {
        *value = akort_design::ir::VariableValue::Float(8.0);
    }
    let card = doc.styles.get_mut("Card").expect("style");
    card.effects.push(akort_design::ir::Effect {
        kind: akort_design::ir::EffectKind::LayerBlur { radius: 2.0 },
        visible: true,
        blend_mode: akort_design::ir::BlendMode::Normal,
        color_token: None,
    });
}

fn assert_same_words(source: &[u8], doc: &AkDesignDocument, assets: &AssetStore) {
    let (source, edited) = (wire_nodes(source), wire_nodes(&export(doc, assets)));
    let fields = [
        TEXT,
        HTML,
        LINKS,
        "styleDescription",
        "variableScopes",
        "codeSyntax",
    ];
    for local in [10, 11, 40, 41, 42, 72, 73] {
        for field in fields {
            let of = |nodes: &std::collections::BTreeMap<(u32, u32), KiwiValue>| {
                nodes[&(1, local)].field(field).cloned()
            };
            assert_eq!(of(&edited), of(&source), "{local} {field}");
        }
    }
}

#[test]
fn an_edited_file_keeps_what_it_says_about_its_parts() {
    let bytes = documented_fig();
    let (mut doc, assets) = import(&bytes);
    check(&doc);
    check(&split_and_link(&doc, &assets));
    assert_same_words(&bytes, &doc, &assets);
    edit(&mut doc);
    assert_same_words(&bytes, &doc, &assets);
}

#[test]
fn a_text_alone_gives_the_words_back_and_fills_in_no_empty_instance() {
    let (mut doc, assets) = import(&documented_fig());
    doc.preserved = None;
    let bytes = export(&doc, &assets);
    check(&import(&bytes).0);
    let nodes = wire_nodes(&bytes);
    let of = |name: &str| {
        let named = |nc: &&KiwiValue| nc.field("name").and_then(KiwiValue::as_str) == Some(name);
        nodes.values().find(named).expect(name)
    };
    assert_eq!(of("same").field(TEXT), Some(&text(WORDS)));
    assert_eq!(of("silent").field(TEXT), None);
    assert_eq!(of("silent").field(LINKS), None);
}

/// A text from before the language had words for this does not remove it by saying nothing.
#[test]
fn an_older_text_keeps_the_words_of_its_file() {
    let bytes = documented_fig();
    let (mut doc, assets) = import(&bytes);
    let mut preserved = PreservedFigData::clone(doc.preserved.as_ref().expect("preserved"));
    preserved.text_level = 7;
    doc.preserved = Some(preserved.into());
    for node in doc.nodes.values_mut() {
        node.documentation = None;
    }
    for style in doc.styles.values_mut() {
        style.documentation = None;
    }
    for collection in doc.collections.values_mut() {
        for variable in collection.variables.values_mut() {
            variable.usage = None;
        }
    }
    assert_same_words(&bytes, &doc, &assets);
    edit(&mut doc);
    assert_same_words(&bytes, &doc, &assets);
}
