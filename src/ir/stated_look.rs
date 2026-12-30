//! Which of its opacity and corner radii an instance states itself; the others are those of its component.
//!
//! A value that is not stated is at most a copy, which only a complete record of a Figma file has and draws.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ir::binding::{BindingField, binding_covers_field, effective_binding};
use crate::ir::{CornerRadii, NodeKind, NodeRecord};
use crate::scene::tree::select_bindings;

const CORNERS: [BindingField; 4] = [
    BindingField::CornerRadiusTopLeft,
    BindingField::CornerRadiusTopRight,
    BindingField::CornerRadiusBottomRight,
    BindingField::CornerRadiusBottomLeft,
];
const ALL_CORNERS: u8 = 0b1111;
const DEFAULT_OPACITY: f32 = 1.0;

/// The properties that an instance states, by a literal or a token; always empty on other nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct StatedLook {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    opacity: bool,
    /// Bits for top-left, top-right, bottom-right and bottom-left.
    #[serde(default, skip_serializing_if = "is_zero")]
    corners: u8,
}

const _: () = assert!(size_of::<StatedLook>() == 2);

fn is_zero(corners: &u8) -> bool {
    *corners == 0
}

/// Whether [`StatedLook`] tells who gives a node this property.
pub(crate) fn is_look_field(field: BindingField) -> bool {
    field == BindingField::Opacity || CORNERS.contains(&field)
}

fn covers_look(key: &str) -> bool {
    let mut fields = CORNERS.into_iter().chain([BindingField::Opacity]);
    fields.any(|field| binding_covers_field(key, field))
}

impl StatedLook {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn has(self, field: BindingField) -> bool {
        match field {
            BindingField::Opacity => self.opacity,
            _ => CORNERS
                .iter()
                .position(|corner| *corner == field)
                .is_some_and(|bit| self.corners & (1 << bit) != 0),
        }
    }

    pub(crate) fn has_all_corners(self) -> bool {
        self.corners == ALL_CORNERS
    }

    pub(crate) fn add(&mut self, field: BindingField) {
        if field == BindingField::Opacity {
            self.opacity = true;
        } else if let Some(bit) = CORNERS.iter().position(|corner| *corner == field) {
            self.corners |= 1 << bit;
        }
    }

    pub(crate) fn add_all_corners(&mut self) {
        self.corners = ALL_CORNERS;
    }

    /// Adds what the stored binding `key` drives.
    pub(crate) fn add_bound(&mut self, key: &str) {
        for field in CORNERS.into_iter().chain([BindingField::Opacity]) {
            if binding_covers_field(key, field) {
                self.add(field);
            }
        }
    }
}

/// Radii as a merge or a diff shows them: a corner that an instance leaves to its component is null.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ShownRadii {
    pub top_left: Option<f32>,
    pub top_right: Option<f32>,
    pub bottom_right: Option<f32>,
    pub bottom_left: Option<f32>,
}

fn corners_of(radii: CornerRadii) -> [f32; 4] {
    [
        radii.top_left,
        radii.top_right,
        radii.bottom_right,
        radii.bottom_left,
    ]
}

fn radii_of([top_left, top_right, bottom_right, bottom_left]: [f32; 4]) -> CornerRadii {
    CornerRadii {
        top_left,
        top_right,
        bottom_right,
        bottom_left,
    }
}

/// What an instance states of its look, kept while its record is completed from a component.
pub(crate) struct OwnLook {
    opacity: f32,
    radii: CornerRadii,
    stated: StatedLook,
    bindings: BTreeMap<String, String>,
}

impl NodeRecord {
    /// Whether the node has a value of its own for `field`, its opacity or a corner radius.
    pub(crate) fn states(&self, field: BindingField) -> bool {
        self.kind != NodeKind::Instance || self.stated_look.has(field)
    }

    /// Whether the node has an opacity of its own, which replaces that of its component.
    pub fn states_opacity(&self) -> bool {
        self.states(BindingField::Opacity)
    }

    /// Whether the node has a radius of its own for any corner.
    pub fn states_corner_radii(&self) -> bool {
        CORNERS.into_iter().any(|corner| self.states(corner))
    }

    /// Whether the node states an opacity without a token, so that its number counts.
    pub(crate) fn states_literal_opacity(&self) -> bool {
        let fields = &self.variable_bindings.fields;
        self.states_opacity() && effective_binding(fields, BindingField::Opacity).is_none()
    }

    /// Whether a corner that the node states has no token, so that its number counts.
    pub(crate) fn states_literal_corner(&self) -> bool {
        let fields = &self.variable_bindings.fields;
        let mut corners = CORNERS.into_iter();
        corners.any(|corner| self.states(corner) && effective_binding(fields, corner).is_none())
    }

    /// Sets the opacity as a statement of this node.
    pub fn state_opacity(&mut self, opacity: f32) {
        self.opacity = opacity;
        if self.kind == NodeKind::Instance {
            self.stated_look.opacity = true;
        }
    }

    /// Sets the radii as a statement of this node.
    pub fn state_corner_radii(&mut self, radii: CornerRadii) {
        self.corner_radii = radii;
        if self.kind == NodeKind::Instance {
            self.stated_look.add_all_corners();
        }
    }

    /// Makes statements of the bindings of this node, which must not be copies.
    pub fn state_bindings(&mut self) {
        if self.kind == NodeKind::Instance {
            for key in self.variable_bindings.fields.keys() {
                self.stated_look.add_bound(key);
            }
        }
    }

    /// Makes a statement of the binding `key`.
    pub(crate) fn state_binding(&mut self, key: &str) {
        if self.kind == NodeKind::Instance {
            self.stated_look.add_bound(key);
        }
    }

    /// Whether `key` binds only what an instance leaves to its component.
    pub(crate) fn is_copied_binding(&self, key: &str) -> bool {
        let mut stated = StatedLook::default();
        stated.add_bound(key);
        self.kind == NodeKind::Instance
            && covers_look(key)
            && !(stated.opacity && self.stated_look.opacity)
            && stated.corners & self.stated_look.corners == 0
    }

    /// Resets what an instance does not state, values and tokens alike.
    pub(crate) fn drop_copied_look(&mut self) {
        let stated = self.stated_look;
        if !stated.opacity {
            self.opacity = DEFAULT_OPACITY;
        }
        let mut radii = corners_of(self.corner_radii);
        for (corner, radius) in CORNERS.into_iter().zip(&mut radii) {
            if !stated.has(corner) {
                *radius = 0.0;
            }
        }
        self.corner_radii = radii_of(radii);
        let fields = &mut self.variable_bindings.fields;
        if fields.keys().any(|key| covers_look(key)) {
            let kept = select_bindings(fields, |field| !is_look_field(field) || stated.has(field));
            *fields = kept.into_iter().collect();
        }
    }

    /// Takes the numbers that this instance does not state from `component`.
    pub(crate) fn copy_look_values(&mut self, component: &Self) {
        let stated = self.stated_look;
        if !stated.opacity {
            self.opacity = component.opacity;
        }
        let mut radii = corners_of(self.corner_radii);
        let others = corners_of(component.corner_radii);
        for ((corner, radius), other) in CORNERS.into_iter().zip(&mut radii).zip(others) {
            if !stated.has(corner) {
                *radius = other;
            }
        }
        self.corner_radii = radii_of(radii);
    }

    /// Takes all that this instance does not state from `component`, as a complete record has it.
    pub(crate) fn copy_look(&mut self, component: &Self) {
        self.drop_copied_look();
        self.copy_look_values(component);
        let stated = self.stated_look;
        let keeps = |field| is_look_field(field) && !stated.has(field);
        let from = component.variable_bindings.fields.iter();
        let from = from.filter(|(key, _)| covers_look(key));
        let from = from.map(|(key, token)| (key.clone(), token.clone()));
        let copies = select_bindings(&from.collect(), keeps);
        self.variable_bindings.fields.extend(copies);
    }

    pub(crate) fn own_look(&self) -> OwnLook {
        let bindings = self.variable_bindings.fields.iter();
        let bindings = bindings.filter(|(key, _)| covers_look(key));
        OwnLook {
            opacity: self.opacity,
            radii: self.corner_radii,
            stated: self.stated_look,
            bindings: bindings.map(|(k, v)| (k.clone(), v.clone())).collect(),
        }
    }

    pub(crate) fn set_own_look(&mut self, own: OwnLook) {
        self.opacity = own.opacity;
        self.corner_radii = own.radii;
        self.stated_look = own.stated;
        let fields = &mut self.variable_bindings.fields;
        fields.retain(|key, _| !covers_look(key));
        fields.extend(own.bindings);
    }

    /// The opacity to show in a merge or a diff; `None` if an instance leaves it to its component.
    pub(crate) fn shown_opacity(&self) -> Option<f32> {
        self.states_opacity().then_some(self.opacity)
    }

    pub(crate) fn shown_radii(&self) -> ShownRadii {
        let radii = corners_of(self.corner_radii);
        let [top_left, top_right, bottom_right, bottom_left] =
            std::array::from_fn(|i| self.states(CORNERS[i]).then_some(radii[i]));
        ShownRadii {
            top_left,
            top_right,
            bottom_right,
            bottom_left,
        }
    }

    /// Takes what a merge made of [`Self::shown_opacity`] and [`Self::shown_radii`].
    pub(crate) fn set_shown_look(&mut self, opacity: Option<f32>, radii: ShownRadii) {
        self.opacity = opacity.unwrap_or(DEFAULT_OPACITY);
        let corners = [
            radii.top_left,
            radii.top_right,
            radii.bottom_right,
            radii.bottom_left,
        ];
        self.corner_radii = radii_of(corners.map(Option::unwrap_or_default));
        self.stated_look = StatedLook::default();
        if self.kind == NodeKind::Instance {
            self.stated_look.opacity = opacity.is_some();
            let stated = CORNERS.into_iter().zip(corners);
            for (corner, _) in stated.filter(|(_, radius)| radius.is_some()) {
                self.stated_look.add(corner);
            }
        }
    }
}
