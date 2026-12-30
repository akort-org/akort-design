//! The instance that stands on a screen for a component of that screen which has a file of its own.

use crate::ir::{NodeId, NodeKind, NodeRecord};

/// Gives `to` all that says how `from` sits in its parent.
fn copy_place(from: &NodeRecord, to: &mut NodeRecord) {
    to.transform = from.transform;
    to.layout_positioning_absolute = from.layout_positioning_absolute;
    to.grid_placement = from.grid_placement;
    to.align_self = from.align_self;
    to.layout_grow = from.layout_grow;
    to.slot_name.clone_from(&from.slot_name);
    to.visible = from.visible;
    to.locked = from.locked;
    to.opacity = from.opacity;
    to.rotation = from.rotation;
    to.flip_x = from.flip_x;
    to.flip_y = from.flip_y;
    to.matrix = from.matrix;
}

/// Leaves the place of `component` to its stand-in.
pub(crate) fn clear_place(component: &mut NodeRecord) {
    copy_place(&NodeRecord::default(), component);
}

/// The stand-in of `component`, still without an id and a parent.
pub(crate) fn stand_in(component: &NodeRecord) -> NodeRecord {
    let mut own = NodeRecord {
        order_key: component.order_key.clone(),
        kind: NodeKind::Instance,
        name: component.name.clone(),
        blend_mode: component.blend_mode,
        width: component.width,
        height: component.height,
        constraints: component.constraints,
        layout_sizing_h: component.layout_sizing_h,
        layout_sizing_v: component.layout_sizing_v,
        min_width: component.min_width,
        max_width: component.max_width,
        min_height: component.min_height,
        max_height: component.max_height,
        proportions: component.proportions,
        component_id: Some(component.id.clone()),
        pinned_modes: component.pinned_modes.clone(),
        style_refs: component.style_refs.clone(),
        variable_bindings: component.variable_bindings.clone(),
        ..NodeRecord::default()
    };
    copy_place(component, &mut own);
    if own.opacity != 1.0 {
        own.state_opacity(own.opacity);
    }
    own.state_bindings();
    own
}

/// `component` in the place of `instance`; `None` if that says more than a stand-in, because somebody changed it.
pub(crate) fn placed_like(component: &NodeRecord, instance: &NodeRecord) -> Option<NodeRecord> {
    let mut placed = component.clone();
    copy_place(instance, &mut placed);
    let expected = NodeRecord {
        id: instance.id.clone(),
        source_id: instance.source_id.clone(),
        wire_guid: instance.wire_guid,
        parent: instance.parent.clone(),
        order_key: instance.order_key.clone(),
        ..stand_in(&placed)
    };
    (expected == *instance).then_some(placed)
}

/// The component that `node` may be a stand-in for; [`placed_like`] tells whether it is one.
pub(crate) fn stands_for(node: &NodeRecord) -> Option<&NodeId> {
    let component = node.component_id.as_ref();
    component.filter(|_| node.kind == NodeKind::Instance)
}
