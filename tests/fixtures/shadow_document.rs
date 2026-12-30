use akort_design::ir::{
    AkDesignDocument, Effect, InstanceOverride, LayerOverride, LayerVisualOverride, NodeId,
    NodeKind, NodeRecord, OverrideValue, SharedStyle, SharedStyleKind, VisualField,
};

const EFFECTS: &str = r#"[
    {"visible": true, "blend_mode": "Normal", "kind": {"DropShadow": {
        "color": {"r": 0.0, "g": 0.0, "b": 0.0, "a": 0.25},
        "offset_x": 0.0, "offset_y": 4.0, "radius": 8.0, "spread": 0.0,
        "show_shadow_behind_node": false}}},
    {"visible": true, "blend_mode": "Normal", "kind": {"LayerBlur": {"radius": 2.0}}}
]"#;

/// A card with shadows on itself, on a layer of an instance and in a shared style.
pub(crate) fn shadow_document() -> AkDesignDocument {
    let effects: Vec<Effect> = serde_json::from_str(EFFECTS).unwrap();
    let visual = LayerVisualOverride::new(vec![VisualField::Effects(effects.clone().into())]);
    let layer = LayerOverride {
        visual: Some(Box::new(visual)),
        ..LayerOverride::default()
    };
    let card = NodeRecord {
        id: NodeId::new("card"),
        kind: NodeKind::Frame,
        name: "Card".to_owned(),
        width: 100.0,
        height: 50.0,
        effects: effects.clone(),
        instance_overrides: vec![InstanceOverride {
            target_path: "label".to_owned(),
            value: OverrideValue::Layer(Box::new(layer)),
        }],
        ..NodeRecord::default()
    };
    let style = SharedStyle {
        name: "raised".to_owned(),
        kind: SharedStyleKind::Effect,
        effects,
        ..SharedStyle::default()
    };
    let mut doc = AkDesignDocument::default();
    doc.nodes.insert(card.id.clone(), card);
    doc.styles.insert("raised".to_owned(), style);
    doc
}
