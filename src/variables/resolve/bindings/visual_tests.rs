use super::*;
use crate::ir::wire_render_only::RetainedMessageBuilder;
use crate::ir::{
    CompactWireStore, LayerVisualOverride, PreservedFigData, SharedPreservedFigData, SharedStyle,
    SharedStyleKind, SourceId, VariableCollection, VariableDef, VariableMode, VariableType,
    VisualField, WireGuid,
};
use crate::limits::RequestMemoryBudget;
use crate::scene::expand_subtree;

const LIGHT: f32 = 1.0;
const DARK: f32 = 2.0;
const OTHER: f32 = 5.0;

fn pins(mode: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("m".to_owned(), mode.to_owned())])
}

/// Instance `i` of component `c`, whose only layer `row` binds two fields to `$m.width`.
fn document() -> AkDesignDocument {
    let node = |id: &str, kind: NodeKind| NodeRecord {
        id: NodeId::new(id),
        kind,
        ..NodeRecord::default()
    };
    let mut component = node("c", NodeKind::Component);
    component.children = vec![NodeId::new("row")];
    let mut row = node("row", NodeKind::Rectangle);
    for key in ["opacity", "stroke_weight"] {
        let fields = &mut row.variable_bindings.fields;
        fields.insert(key.to_owned(), "$m.width".to_owned());
    }
    let mut instance = node("i", NodeKind::Instance);
    instance.component_id = Some(NodeId::new("c"));

    let variable = |name: &str, light: f32, dark: f32| {
        let values = [("light", light), ("dark", dark)];
        let def = VariableDef {
            name: name.to_owned(),
            var_type: VariableType::Float,
            values_by_mode: values
                .map(|(mode, value)| (mode.to_owned(), VariableValue::Float(value)))
                .into(),
            ..VariableDef::default()
        };
        (name.to_owned(), def)
    };
    let mode = |name: &str| VariableMode {
        id: name.to_owned(),
        name: name.to_owned(),
    };
    let collection = VariableCollection {
        name: "m".to_owned(),
        default_mode: "light".to_owned(),
        modes: vec![mode("light"), mode("dark")],
        variables: BTreeMap::from([
            variable("width", LIGHT, DARK),
            variable("other", OTHER, OTHER),
        ]),
    };
    let style = SharedStyle {
        name: "surface".to_owned(),
        kind: SharedStyleKind::Paint,
        ..SharedStyle::default()
    };
    AkDesignDocument {
        nodes: [component, row, instance]
            .map(|node| (node.id.clone(), node))
            .into(),
        collections: BTreeMap::from([("m".to_owned(), collection)]),
        styles: BTreeMap::from([("surface".to_owned(), style)]),
        ..AkDesignDocument::default()
    }
}

fn mark_render_only(doc: &mut AkDesignDocument, is_compiled: bool) {
    let budget = RequestMemoryBudget::default();
    let builder = RetainedMessageBuilder::new(&budget).expect("builder");
    let mut message = builder.finish().expect("empty message").message;
    if is_compiled {
        message.mark_compiled_from_akdesign();
    }
    let wire_store = CompactWireStore {
        render_only: Some(message),
        ..CompactWireStore::default()
    };
    doc.preserved = Some(SharedPreservedFigData::new(PreservedFigData {
        wire_store,
        ..PreservedFigData::default()
    }));
}

type Resolved = (BTreeMap<String, f32>, Vec<String>);

/// The values and style slots at `occ`, which must not depend on the path that resolves them.
fn resolved_at(doc: &AkDesignDocument, occ: &str) -> Resolved {
    let (_, from_doc) = resolve_document_bindings(doc, None).expect("document bindings");
    let instances = expand_subtree(doc, &NodeId::new("i")).expect("expand");
    let (_, from_view) = resolve_view_bindings(doc, &instances, None).expect("view bindings");
    let occ = OccurrenceId::new(occ);
    let [from_doc, from_view] = [from_doc, from_view].map(|bindings| -> Resolved {
        let props = bindings.node_values.get(&occ).into_iter().flatten();
        let floats = props.map(|(key, value)| match value {
            VariableValue::Float(value) => (key.clone(), *value),
            other => unreachable!("only floats are bound, got {other:?}"),
        });
        let styles = bindings.resolved_styles.get(&occ).into_iter().flatten();
        let slots = styles.map(|(slot, _)| slot.clone());
        (floats.collect(), slots.collect())
    });
    assert_eq!(from_doc, from_view, "{occ}");
    from_doc
}

#[test]
fn a_visual_override_gives_a_layer_new_styles_bindings_and_modes() {
    let mut doc = document();
    let layer = LayerOverride {
        visual: Some(Box::new(LayerVisualOverride::new(vec![
            VisualField::FillStyle(Some("surface".into())),
            VisualField::Bindings([("opacity".into(), Some("$m.other".into()))].into()),
            VisualField::PinnedModes([("m".into(), Some("dark".into()))].into()),
        ]))),
        ..LayerOverride::default()
    };
    let instance = doc.nodes.get_mut(&NodeId::new("i")).expect("instance");
    instance.instance_overrides = vec![InstanceOverride {
        target_path: "row".to_owned(),
        value: OverrideValue::Layer(Box::new(layer)),
    }];

    let (values, styles) = resolved_at(&doc, "i/row");
    let expected = [("opacity", OTHER), ("stroke_weight", DARK)];
    assert_eq!(
        values,
        BTreeMap::from(expected.map(|(k, v)| (k.to_owned(), v)))
    );
    assert_eq!(styles, ["fill"]);

    let (_, bindings) = resolve_document_bindings(&doc, None).expect("document bindings");
    let master = OccurrenceId::new("row");
    let light = VariableValue::Float(LIGHT);
    assert_eq!(bindings.node_values[&master]["opacity"], light);
    assert_eq!(bindings.resolved_styles.get(&master), None);
}

#[test]
fn own_pins_beat_the_component_only_on_figma_instances_of_a_render_only_import() {
    let wire = Some(WireGuid::new(1, 2));
    let source = || Some(SourceId::new("card").expect("source id"));
    for (render_only, wire_guid, source_id, expected) in [
        (true, wire, None, DARK),
        (true, wire, source(), LIGHT),
        (true, None, None, LIGHT),
        (false, wire, None, LIGHT),
    ] {
        let mut doc = document();
        if render_only {
            mark_render_only(&mut doc, source_id.is_some());
        }
        let component = doc.nodes.get_mut(&NodeId::new("c")).expect("component");
        component.pinned_modes = pins("light");
        let instance = doc.nodes.get_mut(&NodeId::new("i")).expect("instance");
        instance.pinned_modes = pins("dark");
        instance.wire_guid = wire_guid;
        instance.source_id = source_id;
        let (values, _) = resolved_at(&doc, "i/row");
        assert_eq!(values["opacity"], expected, "{render_only} {wire_guid:?}");
    }
}

#[test]
fn a_figma_instance_keeps_the_pins_of_its_component_that_it_does_not_state() {
    let mut doc = document();
    mark_render_only(&mut doc, false);
    let component = doc.nodes.get_mut(&NodeId::new("c")).expect("component");
    component.pinned_modes = pins("dark");
    let instance = doc.nodes.get_mut(&NodeId::new("i")).expect("instance");
    instance.wire_guid = Some(WireGuid::new(1, 2));
    let (values, _) = resolved_at(&doc, "i/row");
    assert_eq!(values["opacity"], DARK);
}
