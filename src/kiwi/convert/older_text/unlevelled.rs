//! What the texts could not say before they had a level: those of the first version that wrote split projects.

use std::collections::BTreeMap;

use crate::ir::{
    InstanceOverride, LayerFontOverride, LeadingTrim, NodeRecord, OverrideValue, Paint, PaintKind,
    StrokeCap, TextAutoResize, TextStyle, Transform2D,
};
use crate::layout::build_local_transform2d;
use crate::scene::tree::split_property_target;

mod placement;

use super::super::text::{infer_font_weight_and_italic, is_variant_feature};

/// Which property ids name one property: copies of a component share ids, and the choice among them has changed.
#[derive(Debug, Default)]
pub(in crate::kiwi::convert) struct RelatedProps(BTreeMap<String, String>);

impl RelatedProps {
    fn root<'p>(&'p self, mut id: &'p str) -> &'p str {
        while let Some(next) = self.0.get(id) {
            id = next;
        }
        id
    }

    pub(in crate::kiwi::convert) fn relate(&mut self, a: &str, b: &str) {
        let (a, b) = (self.root(a).to_owned(), self.root(b).to_owned());
        if a != b {
            self.0.insert(a, b);
        }
    }

    fn are_one(&self, a: &str, b: &str) -> bool {
        self.root(a) == self.root(b)
    }
}

pub(super) fn complete(own: &mut NodeRecord, stored: &NodeRecord, props: &RelatedProps) {
    if own.export_presets.is_empty() {
        own.export_presets.clone_from(&stored.export_presets);
    }
    complete_placement(own, stored);
    if let (Some(own), Some(stored)) = (&mut own.vector, &stored.vector)
        && own.path_commands == stored.path_commands
    {
        if own.outline.is_empty() {
            own.outline.clone_from(&stored.outline);
        }
        if own.vertex_styles.is_empty() {
            own.vertex_styles.clone_from(&stored.vertex_styles);
        }
    }
    for (own, stored) in own.strokes.iter_mut().zip(&stored.strokes) {
        complete_cap(&mut own.cap, stored.cap);
    }
    if let (Some(own), Some(stored)) = (
        &mut own.unpainted_stroke_style,
        &stored.unpainted_stroke_style,
    ) {
        complete_cap(&mut own.cap, stored.cap);
    }
    let has_paint = !own.fills.is_empty();
    if let (Some(own), Some(stored)) = (&mut own.text, &stored.text) {
        own.no_fill |= stored.no_fill && !has_paint && own.default_style.color.is_none();
        if own.auto_resize == TextAutoResize::Truncate && stored.auto_resize.truncates() {
            own.auto_resize = stored.auto_resize;
        }
        for (own, stored) in super::matching_styles(own, stored) {
            complete_style(own, stored);
        }
    }
    for (field, own) in &mut own.component_prop_refs {
        if let Some(stored) = stored.component_prop_refs.get(field)
            && props.are_one(own, stored)
        {
            own.clone_from(stored);
        }
    }
    for own in &mut own.instance_overrides {
        complete_override(own, &stored.instance_overrides, props);
    }
}

/// The last digits of a turn, and a slight shear, which only the angle stood for.
///
/// A place that is not to the last digit the one that the import wrote is the author's, so it stays.
fn complete_placement(own: &mut NodeRecord, stored: &NodeRecord) {
    let place = |node: &NodeRecord, [width, height]: [f32; 2]| {
        let t = node.transform;
        build_local_transform2d(t.m02, t.m12, width, height, node)
    };
    let size = [stored.width, stored.height];
    let raw = place(stored, size);
    let turns_by = |transform: Transform2D| Transform2D {
        m02: 0.0,
        m12: 0.0,
        ..transform
    };
    let is_turned = turns_by(raw) != Transform2D::identity();
    if own.matrix.is_some() || !is_turned {
        return;
    }
    let written = placement::written(raw, size, stored.flip_x && stored.flip_y);
    let own_turn = (own.rotation, [own.flip_x, own.flip_y]);
    if own_turn != (written.rotation, written.flips)
        || turns_by(own.transform) != turns_by(written.transform)
    {
        return;
    }
    if own.transform == written.transform && [own.width, own.height] == size {
        (own.transform, own.matrix) = (stored.transform, stored.matrix);
        own.rotation = stored.rotation;
        (own.flip_x, own.flip_y) = (stored.flip_x, stored.flip_y);
        return;
    }
    let is_sheared = turns_by(stored.transform) != turns_by(own.transform);
    if !is_sheared {
        own.rotation = stored.rotation;
    }
    let at = place(own, [own.width, own.height]);
    let moved = Transform2D {
        m02: at.m02,
        m12: at.m12,
        ..raw
    };
    if is_sheared {
        // A shear has no angle, so the whole matrix says it.
        own.transform = moved;
        (own.rotation, own.flip_x, own.flip_y) = (0.0, false, false);
    } else if stored.matrix.is_some() {
        own.matrix = Some(moved);
    }
}

/// Heads without a word came in as no cap.
fn complete_cap(own: &mut StrokeCap, stored: StrokeCap) {
    let had_no_word = matches!(
        stored,
        StrokeCap::TriangleFilled | StrokeCap::Diamond | StrokeCap::Circle
    );
    if *own == StrokeCap::None && had_no_word {
        *own = stored;
    }
}

/// An image that is not cropped was written with the matrix that changes nothing.
pub(super) fn complete_image(own: &mut Paint, stored: &Paint) {
    if let PaintKind::Image {
        image_transform: own,
        ..
    } = &mut own.kind
        && let PaintKind::Image {
            image_transform: None,
            ..
        } = &stored.kind
        && *own == Some(Transform2D::identity())
    {
        *own = None;
    }
}

pub(super) fn complete_style(own: &mut TextStyle, stored: &TextStyle) {
    if own.leading_trim == LeadingTrim::None {
        own.leading_trim = stored.leading_trim;
    }
    if own.decoration_look.is_default() {
        own.decoration_look = stored.decoration_look;
    }
    for (tag, value) in &stored.opentype_features {
        if is_variant_feature(tag) && !own.opentype_features.contains_key(tag) {
            own.opentype_features.insert(tag.clone(), *value);
        }
    }
    let (of_name, _) = infer_font_weight_and_italic(&own.font.style);
    if own.font.style == stored.font.style && own.font_axes.is_empty() && own.font.weight == of_name
    {
        own.font.weight = stored.font.weight;
        own.font_axes.clone_from(&stored.font_axes);
    }
}

fn complete_font(own: &mut LayerFontOverride, stored: &LayerFontOverride) {
    let of_name = own.style.as_deref().map(infer_font_weight_and_italic);
    if own.style == stored.style && of_name.map(|(weight, _)| weight) == own.weight {
        own.weight = stored.weight;
    }
}

/// Whether two targets are one but for the id of the property at their end.
fn is_same_target(own: &str, stored: &str, props: &RelatedProps) -> bool {
    own == stored
        || split_property_target(own)
            .zip(split_property_target(stored))
            .is_some_and(|(own, stored)| own.0 == stored.0 && props.are_one(own.1, stored.1))
}

fn complete_override(
    own: &mut InstanceOverride,
    stored: &[InstanceOverride],
    props: &RelatedProps,
) {
    for item in stored {
        if !is_same_target(&own.target_path, &item.target_path, props) {
            continue;
        }
        own.target_path.clone_from(&item.target_path);
        if let (OverrideValue::Layer(own), OverrideValue::Layer(stored)) =
            (&mut own.value, &item.value)
            && let (Some(own), Some(stored)) = (&mut own.font, &stored.font)
        {
            complete_font(own, stored);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_id_containing_at_prop_is_not_treated_as_component_property_target() {
        let mut props = RelatedProps::default();
        props
            .0
            .insert("card.akd".to_owned(), "other.akd".to_owned());
        assert!(!is_same_target(
            "title@prop:card.akd",
            "title@prop:other.akd",
            &props
        ));
        assert!(is_same_target(
            "title@prop:card.akd/@prop:card.akd",
            "title@prop:card.akd/@prop:other.akd",
            &props
        ));
    }
}
