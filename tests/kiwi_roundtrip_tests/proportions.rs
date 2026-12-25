//! `proportionsConstrained` and `targetAspectRatio` between the wire, the text and an instance.

use akort_design::ir::{AkDesignDocument, AspectRatio};
use akort_design::kiwi::KiwiValue;

use crate::override_keys::{
    export, fig, import, instance_nc, layer_nc, node, rename, row, shown, split_and_link,
    wire_nodes,
};
use crate::preserved_roundtrip::{kv_obj, mk_sz};

const LOCK: &str = "proportionsConstrained";
const RATIO: &str = "targetAspectRatio";

fn ratio(w: f32, h: f32) -> (&'static str, KiwiValue) {
    (RATIO, kv_obj([("value", mk_sz(w, h))]))
}

fn sized_fig() -> Vec<u8> {
    let lock = |is_on| (LOCK, KiwiValue::Bool(is_on));
    let none = || (RATIO, KiwiValue::Object(Default::default()));
    let rows = vec![
        row(&[(1, 10)], vec![lock(false)]),
        row(&[(1, 11)], vec![lock(true), none()]),
    ];
    let nodes = vec![
        layer_nc(
            10,
            1,
            "SYMBOL",
            "card",
            vec![lock(true), ratio(364.0, 205.0)],
        ),
        layer_nc(11, 10, "RECTANGLE", "card.a", vec![ratio(1.0, 1.0)]),
        layer_nc(12, 1, "RECTANGLE", "open", vec![lock(false)]),
        instance_nc(40, "use", 10, rows),
    ];
    fig(nodes, vec![])
}

fn check(doc: &AkDesignDocument) {
    let card = node(doc, "card").proportions;
    assert!(card.locked);
    assert_eq!(card.ratio, AspectRatio::new(364.0, 205.0));
    assert!(!node(doc, "use").proportions.locked);
    let inner = shown(doc, "use", "card.a").proportions;
    assert!(inner.locked);
    assert_eq!(inner.ratio, None);
}

#[test]
fn the_lock_and_the_ratio_go_through_the_text_and_back() {
    let bytes = sized_fig();
    let (mut doc, assets) = import(&bytes);
    check(&doc);
    check(&split_and_link(&doc, &assets));
    for id in ["card", "card.a", "open", "use"] {
        rename(&mut doc, id, &format!("{id} edited"));
    }
    let edited = export(&doc, &assets);
    let (source, edited_nodes) = (wire_nodes(&bytes), wire_nodes(&edited));
    for local in [10, 11, 12] {
        for field in [LOCK, RATIO] {
            let [own, stored] =
                [&edited_nodes, &source].map(|nodes| nodes[&(1, local)].field(field));
            assert_eq!(own, stored, "{local} {field}");
        }
    }
    check(&import(&edited).0);
}
