//! Stroke widths of single sides: those that apply are in the text, those that rest are only in the envelope.

use akort_design::ir::{NodeId, StrokeWeights};
use akort_design::kiwi::KiwiValue;

use crate::override_keys::{export, fig, import, layer_nc, node, split_and_link, wire_nodes};
use crate::preserved_roundtrip::kv_obj;

const SIDES: [&str; 4] = [
    "borderTopWeight",
    "borderRightWeight",
    "borderBottomWeight",
    "borderLeftWeight",
];
const RESTING: &str = "RestingSideWeightsNotInText";

/// A frame with a stroke of 1 px; no flag at all, as in most files, means that the sides rest.
fn source(sides: &[f32], applies: Option<bool>) -> Vec<u8> {
    let color = ["r", "g", "b", "a"].map(|channel| (channel, KiwiValue::Float(1.0)));
    let stroke = kv_obj([
        ("type", KiwiValue::enum_named("SOLID")),
        ("color", kv_obj(color)),
        ("opacity", KiwiValue::Float(1.0)),
        ("visible", KiwiValue::Bool(true)),
    ]);
    let mut fields = vec![
        ("strokeWeight", KiwiValue::Float(1.0)),
        ("strokePaints", KiwiValue::Array(vec![stroke])),
    ];
    let sides = SIDES.into_iter().zip(sides);
    fields.extend(sides.map(|(side, weight)| (side, KiwiValue::Float(*weight))));
    fields.extend(applies.map(|on| ("borderStrokeWeightsIndependent", KiwiValue::Bool(on))));
    fig(vec![layer_nc(10, 1, "FRAME", "box", fields)], vec![])
}

fn stored(fig: &[u8]) -> [Option<f32>; 4] {
    let nodes = wire_nodes(fig);
    let is_frame =
        |node: &&KiwiValue| node.field("type").and_then(KiwiValue::as_str) == Some("FRAME");
    let frame = nodes.values().find(is_frame).unwrap();
    SIDES.map(|side| frame.field(side).and_then(KiwiValue::as_f32))
}

#[test]
fn equal_weights_that_apply_are_in_the_text() {
    let (doc, assets) = import(&source(&[2.0; 4], Some(true)));
    let of_sides = |weight| StrokeWeights {
        top: weight,
        right: weight,
        bottom: weight,
        left: weight,
    };
    assert_eq!(node(&doc, "box").stroke_weights, Some(of_sides(2.0)));
    let mut again = split_and_link(&doc, &assets);
    assert_eq!(node(&again, "box").stroke_weights, Some(of_sides(2.0)));
    again.preserved = None;
    assert_eq!(stored(&export(&again, &assets)), [Some(2.0); 4]);
}

#[test]
fn an_edited_layer_keeps_the_weights_that_rest() {
    for applies in [None, Some(false)] {
        let source = source(&[3.0, 1.0, 1.0], applies);
        let kept = [Some(3.0), Some(1.0), Some(1.0), None];
        assert_eq!(stored(&source), kept);
        let (mut doc, assets) = import(&source);
        let id = NodeId::new("box");
        doc.nodes.get_mut(&id).unwrap().opacity = 0.5;
        assert_eq!(stored(&export(&doc, &assets)), kept, "{applies:?}");
    }
    // Sides that applied and were taken out of the text are gone.
    let (mut doc, assets) = import(&source(&[3.0; 4], Some(true)));
    let layer = doc.nodes.get_mut(&NodeId::new("box")).unwrap();
    layer.stroke_weights = None;
    assert_eq!(stored(&export(&doc, &assets)), [None; 4]);
}

#[test]
fn an_import_counts_resting_weights_that_the_stroke_does_not_give() {
    let count = |sides: &[f32], applies| {
        let (doc, _) = import(&source(sides, applies));
        let preserved = doc.preserved.as_ref().unwrap();
        let entries = preserved.import_diagnostics().entries();
        entries.get(RESTING).map(|entry| entry.count)
    };
    assert_eq!(count(&[3.0, 1.0, 1.0, 1.0], None), Some(1));
    assert_eq!(count(&[1.0; 4], None), None);
    assert_eq!(count(&[3.0, 1.0, 1.0, 1.0], Some(true)), None);
}
