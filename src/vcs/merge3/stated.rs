//! Merges a value together with the mark that an instance states it although it is the default.

use serde::{Serialize, Serializer};

use crate::ir::{CornerRadii, NodeRecord, StatedDefaults};

use super::conflict_values::MergeState;

/// Compares with the mark, but a conflict shows the value alone.
#[derive(Clone, PartialEq)]
struct Stated<T> {
    value: T,
    is_stated: bool,
}

impl<T: Serialize> Serialize for Stated<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.value.serialize(serializer)
    }
}

/// The merged opacity and radii, and which of them are stated defaults.
pub(super) fn merge_stated(
    state: &mut MergeState,
    key: &str,
    [base, ours, theirs]: [&NodeRecord; 3],
) -> (f32, CornerRadii, StatedDefaults) {
    let opacity = |node: &NodeRecord| Stated {
        value: node.opacity,
        is_stated: node.states_opacity(),
    };
    let radii = |node: &NodeRecord| Stated {
        value: node.corner_radii,
        is_stated: node.states_corner_radii(),
    };
    let own = (opacity(base), opacity(ours), opacity(theirs));
    let opacity = state.merge_field(key, "opacity", &own.0, &own.1, &own.2);
    let own = (radii(base), radii(ours), radii(theirs));
    let radii = state.merge_field(key, "corner_radii", &own.0, &own.1, &own.2);
    let stated = StatedDefaults {
        opacity: opacity.is_stated,
        corner_radii: radii.is_stated,
    };
    (opacity.value, radii.value, stated)
}
