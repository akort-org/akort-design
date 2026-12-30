//! Defaults that an instance states against its component; any other value is stated by being there.

use serde::{Deserialize, Serialize};

use crate::ir::{CornerRadii, NodeKind, NodeRecord};

const DEFAULT_OPACITY: f32 = 1.0;

/// Which properties an instance sets to their default itself, instead of leaving them to its component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct StatedDefaults {
    /// `opacity=1`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub opacity: bool,
    /// `radius=0`, for all four corners.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub corner_radii: bool,
}

impl StatedDefaults {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl NodeRecord {
    /// Whether the node has an opacity of its own, which replaces that of its component.
    pub fn states_opacity(&self) -> bool {
        self.stated_defaults.opacity || self.opacity != DEFAULT_OPACITY
    }

    /// Whether the node has radii of its own, which replace all four corners of its component.
    pub fn states_corner_radii(&self) -> bool {
        self.stated_defaults.corner_radii || self.corner_radii != CornerRadii::default()
    }

    /// Sets the opacity as a statement of this node.
    pub fn state_opacity(&mut self, opacity: f32) {
        self.opacity = opacity;
        self.stated_defaults.opacity =
            self.kind == NodeKind::Instance && opacity == DEFAULT_OPACITY;
    }

    /// Sets the radii as a statement of this node.
    pub fn state_corner_radii(&mut self, radii: CornerRadii) {
        self.corner_radii = radii;
        self.stated_defaults.corner_radii =
            self.kind == NodeKind::Instance && radii == CornerRadii::default();
    }

    /// Takes away the marks that say nothing: only an instance has a component, and only a default needs one.
    pub(crate) fn normalize_stated_defaults(&mut self) {
        let is_instance = self.kind == NodeKind::Instance;
        let own = &mut self.stated_defaults;
        own.opacity &= is_instance && self.opacity == DEFAULT_OPACITY;
        own.corner_radii &= is_instance && self.corner_radii == CornerRadii::default();
    }
}
