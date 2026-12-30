//! Moves an instance from the variant it is defined with to the one an outer override selects.

use std::collections::BTreeMap;

use crate::ir::binding::{BindingField, effective_binding};
use crate::ir::{AutoLayout, Effect, NodeRecord, Paint, PaintKind, SizingMode, Stroke};

use super::{LITERAL_EPSILON, OverrideFlags, adopt_stroke_geometry, select_bindings};
use crate::scene::tree::{is_fill_binding_field, is_stroke_binding_field};
use crate::variables::resolve::{shadow_color_mut, shadow_token};

/// Compares the instance with the variant it is defined with; a token decides before the literal it resolves to.
struct Definition<'a> {
    own: &'a BTreeMap<String, String>,
    old: &'a BTreeMap<String, String>,
}

impl Definition<'_> {
    fn same_token(&self, field: BindingField) -> bool {
        effective_binding(self.own, field) == effective_binding(self.old, field)
    }

    fn is_copy(&self, field: BindingField, same_literal: bool) -> bool {
        self.same_token(field) && (same_literal || effective_binding(self.own, field).is_some())
    }

    fn number(&self, field: BindingField, own: f32, old: f32, new: &mut f32) {
        if !self.is_copy(field, close(own, old)) {
            *new = own;
        }
    }

    fn option(
        &self,
        field: BindingField,
        own: &mut Option<f32>,
        old: Option<f32>,
        new: Option<f32>,
    ) {
        let same = match (*own, old) {
            (Some(own), Some(old)) => close(own, old),
            (own, old) => own == old,
        };
        if self.is_copy(field, same) {
            *own = new;
        }
    }

    fn same_paints(&self, own: &[&Paint], old: &[&Paint], covers: fn(&str) -> bool) -> bool {
        let tokens = |fields: &BTreeMap<String, String>| -> Vec<(String, String)> {
            let bound = fields.iter().filter(|(key, _)| covers(key));
            bound.map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        tokens(self.own) == tokens(self.old)
            && own.len() == old.len()
            && own
                .iter()
                .zip(old)
                .all(|(a, b)| unresolved(a) == unresolved(b))
    }
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() <= LITERAL_EPSILON
}

/// The paint without the colours its tokens resolve to; those depend on the theme.
fn unresolved(paint: &Paint) -> Paint {
    let mut paint = paint.clone();
    match &mut paint.kind {
        PaintKind::Solid {
            color,
            token_ref: Some(_),
        } => *color = Default::default(),
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops.iter_mut().filter(|stop| stop.token_ref.is_some()) {
                stop.color = Default::default();
            }
        }
        _ => {}
    }
    paint
}

/// Compares shadows with a token by the token, because their stored colours depend on the theme.
fn same_effects(own: &[Effect], old: &[Effect]) -> bool {
    let unresolved = |effect: &Effect| {
        let mut effect = effect.clone();
        if shadow_token(&effect).is_some()
            && let Some(color) = shadow_color_mut(&mut effect.kind)
        {
            *color = Default::default();
        }
        effect
    };
    own.len() == old.len()
        && own
            .iter()
            .zip(old)
            .all(|(own, old)| own == old || unresolved(own) == unresolved(old))
}

fn follow<T: PartialEq + Clone>(own: &mut T, old: &T, new: &T) {
    if own == old {
        own.clone_from(new);
    }
}

/// `inst` is already completed from `old`: what equals `old` is a copy and becomes `new`'s, the rest is its own.
pub(super) fn rebase_on_variant(
    inst: &mut NodeRecord,
    old: &NodeRecord,
    new: &NodeRecord,
    flags: OverrideFlags,
) {
    let own_bindings = std::mem::take(&mut inst.variable_bindings.fields);
    let def = Definition {
        own: &own_bindings,
        old: &old.variable_bindings.fields,
    };

    rebase_layout(&def, &mut inst.auto_layout, old, new);
    if !flags.size_overridden {
        for (field, size, sizing, old, new) in [
            (
                BindingField::Width,
                &mut inst.width,
                &mut inst.layout_sizing_h,
                (old.width, old.layout_sizing_h),
                (new.width, new.layout_sizing_h),
            ),
            (
                BindingField::Height,
                &mut inst.height,
                &mut inst.layout_sizing_v,
                (old.height, old.layout_sizing_v),
                (new.height, new.layout_sizing_v),
            ),
        ] {
            let same = *sizing == old.1 && (old.1 != SizingMode::Fixed || close(*size, old.0));
            if def.is_copy(field, same) {
                (*size, *sizing) = new;
            }
        }
    }
    for (field, own, old, new) in [
        (
            BindingField::MinWidth,
            &mut inst.min_width,
            old.min_width,
            new.min_width,
        ),
        (
            BindingField::MaxWidth,
            &mut inst.max_width,
            old.max_width,
            new.max_width,
        ),
        (
            BindingField::MinHeight,
            &mut inst.min_height,
            old.min_height,
            new.min_height,
        ),
        (
            BindingField::MaxHeight,
            &mut inst.max_height,
            old.max_height,
            new.max_height,
        ),
    ] {
        def.option(field, own, old, new);
    }

    follow(
        &mut inst.proportions.ratio,
        &old.proportions.ratio,
        &new.proportions.ratio,
    );
    let (own, base) = (inst.corner_radii, old.corner_radii);
    let mut radii = new.corner_radii;
    for (field, own, base, new) in [
        (
            BindingField::CornerRadiusTopLeft,
            own.top_left,
            base.top_left,
            &mut radii.top_left,
        ),
        (
            BindingField::CornerRadiusTopRight,
            own.top_right,
            base.top_right,
            &mut radii.top_right,
        ),
        (
            BindingField::CornerRadiusBottomRight,
            own.bottom_right,
            base.bottom_right,
            &mut radii.bottom_right,
        ),
        (
            BindingField::CornerRadiusBottomLeft,
            own.bottom_left,
            base.bottom_left,
            &mut radii.bottom_left,
        ),
    ] {
        def.number(field, own, base, new);
    }
    inst.corner_radii = radii;
    follow(
        &mut inst.corner_smoothing,
        &old.corner_smoothing,
        &new.corner_smoothing,
    );
    follow(
        &mut inst.clips_content,
        &old.clips_content,
        &new.clips_content,
    );
    if same_effects(&inst.effects, &old.effects) {
        inst.effects.clone_from(&new.effects);
    }

    if !flags.fills_overridden {
        let (own, base): (Vec<_>, Vec<_>) =
            (inst.fills.iter().collect(), old.fills.iter().collect());
        if def.same_paints(&own, &base, is_fill_binding_field) {
            inst.fills.clear();
        }
    }
    rebase_strokes(&def, inst, old, new, flags);

    // The component's opacity and visibility reach an instance only through a token.
    if def.is_copy(BindingField::Opacity, false) {
        inst.opacity = 1.0;
    }
    if def.is_copy(BindingField::Visible, false) {
        inst.visible = true;
    }

    inst.style_refs
        .retain(|key, style| old.style_refs.get(key) != Some(style));
    let kept = select_bindings(def.own, |field| !def.same_token(field));
    let unknown = |key: &str, token: &str| def.old.get(key).map(String::as_str) != Some(token);
    inst.variable_bindings.fields = kept
        .into_iter()
        .filter(|(key, token)| unknown(key, token))
        .collect();
}

fn rebase_layout(
    def: &Definition<'_>,
    slot: &mut Option<AutoLayout>,
    old: &NodeRecord,
    new: &NodeRecord,
) {
    let base = old.auto_layout.clone().unwrap_or_default();
    let Some(own) = slot.take_if(|own| own.mode == base.mode && *own != AutoLayout::default())
    else {
        // Another mode is a full statement, and all defaults is an explicit `layout=none`.
        return;
    };
    let mut out = new.auto_layout.clone().unwrap_or_default();
    let keep = |own: bool, base: bool, new: &mut bool| {
        if own != base {
            *new = own;
        }
    };
    keep(own.wrap, base.wrap, &mut out.wrap);
    keep(
        own.reverse_z_index,
        base.reverse_z_index,
        &mut out.reverse_z_index,
    );
    keep(
        own.strokes_included_in_layout,
        base.strokes_included_in_layout,
        &mut out.strokes_included_in_layout,
    );
    if own.justify != base.justify {
        out.justify = own.justify;
    }
    if own.align_items != base.align_items {
        out.align_items = own.align_items;
    }
    if own.align_content != base.align_content {
        out.align_content = own.align_content;
    }
    if own.grid_columns != base.grid_columns {
        out.grid_columns = own.grid_columns;
    }
    if own.grid_rows != base.grid_rows {
        out.grid_rows = own.grid_rows;
    }
    def.number(BindingField::Gap, own.gap, base.gap, &mut out.gap);
    let mut spacing = own.counter_axis_spacing;
    def.option(
        BindingField::CounterAxisSpacing,
        &mut spacing,
        base.counter_axis_spacing,
        out.counter_axis_spacing,
    );
    out.counter_axis_spacing = spacing;
    let (pad, base_pad) = (own.padding, base.padding);
    for (field, own, base, new) in [
        (
            BindingField::PaddingTop,
            pad.top,
            base_pad.top,
            &mut out.padding.top,
        ),
        (
            BindingField::PaddingRight,
            pad.right,
            base_pad.right,
            &mut out.padding.right,
        ),
        (
            BindingField::PaddingBottom,
            pad.bottom,
            base_pad.bottom,
            &mut out.padding.bottom,
        ),
        (
            BindingField::PaddingLeft,
            pad.left,
            base_pad.left,
            &mut out.padding.left,
        ),
    ] {
        def.number(field, own, base, new);
    }
    if new.auto_layout.is_some() || out != AutoLayout::default() {
        *slot = Some(out);
    }
}

fn rebase_strokes(
    def: &Definition<'_>,
    inst: &mut NodeRecord,
    old: &NodeRecord,
    new: &NodeRecord,
    flags: OverrideFlags,
) {
    let borders = [
        BindingField::BorderTopWeight,
        BindingField::BorderRightWeight,
        BindingField::BorderBottomWeight,
        BindingField::BorderLeftWeight,
    ];
    if borders.into_iter().all(|field| def.same_token(field)) {
        follow(
            &mut inst.stroke_weights,
            &old.stroke_weights,
            &new.stroke_weights,
        );
    }
    follow(&mut inst.stroke_look, &old.stroke_look, &new.stroke_look);
    let paints = |strokes: &[Stroke]| -> Vec<Paint> {
        strokes.iter().map(|stroke| stroke.paint.clone()).collect()
    };
    let (own, base) = (paints(&inst.strokes), paints(&old.strokes));
    let same_paints = !flags.strokes_overridden
        && def.same_paints(
            &own.iter().collect::<Vec<_>>(),
            &base.iter().collect::<Vec<_>>(),
            is_stroke_binding_field,
        );
    let bound_weight = effective_binding(def.own, BindingField::StrokeWeight).is_some();
    let same_geometry = (bound_weight || def.same_token(BindingField::StrokeWeight))
        && inst.strokes.iter().enumerate().all(|(i, own)| {
            old.strokes
                .get(i)
                .or(old.strokes.last())
                .is_some_and(|base| {
                    (bound_weight || close(own.weight, base.weight))
                        && (own.align, own.cap, own.join) == (base.align, base.cap, base.join)
                        && close(own.miter_limit, base.miter_limit)
                        && own.dash_pattern == base.dash_pattern
                })
        });
    if same_geometry {
        if same_paints {
            inst.strokes.clear();
        } else {
            adopt_stroke_geometry(&mut inst.strokes, &new.strokes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ComponentChange, inherit_component_properties};
    use super::*;
    use crate::ir::{ColorRgba, CornerRadii, LayoutMode, Padding, StrokeAlign};

    fn paint(hex: &str, token: Option<&str>) -> Paint {
        Paint {
            kind: PaintKind::Solid {
                color: ColorRgba::from_hex(hex).expect("hex"),
                token_ref: token.map(str::to_owned),
            },
            ..Paint::default()
        }
    }

    fn variant(mode: LayoutMode, size: f32, hex: &str) -> NodeRecord {
        NodeRecord {
            auto_layout: Some(AutoLayout {
                mode,
                gap: size,
                padding: Padding::uniform(size),
                ..AutoLayout::default()
            }),
            layout_sizing_h: SizingMode::Hug,
            layout_sizing_v: SizingMode::Fixed,
            height: size * 10.0,
            corner_radii: CornerRadii::uniform(size),
            fills: vec![paint(hex, None)],
            strokes: vec![Stroke {
                paint: paint(hex, None),
                weight: size,
                ..Stroke::default()
            }],
            ..NodeRecord::default()
        }
    }

    fn bind(node: &mut NodeRecord, key: &str, token: &str) {
        let fields = &mut node.variable_bindings.fields;
        fields.insert(key.to_owned(), token.to_owned());
    }

    fn choose(inst: &NodeRecord, old: &NodeRecord, new: &NodeRecord) -> NodeRecord {
        let mut out = inst.clone();
        let change = ComponentChange::Variant(old);
        inherit_component_properties(&mut out, new, change, OverrideFlags::default());
        out
    }

    #[test]
    fn unset_and_copied_values_both_become_the_new_variant() {
        let old = variant(LayoutMode::Horizontal, 4.0, "#0000ff");
        let mut new = variant(LayoutMode::Vertical, 24.0, "#00ff00");
        bind(&mut new, "gap", "new-gap");
        assert_eq!(choose(&NodeRecord::default(), &old, &new), new);
        let mut compiled = old.clone();
        compiled.width = 68.0;
        assert_eq!(choose(&compiled, &old, &new), new, "measured hug width");
    }

    #[test]
    fn own_values_survive_field_by_field_in_both_forms() {
        let old = variant(LayoutMode::Horizontal, 4.0, "#0000ff");
        let new = variant(LayoutMode::Vertical, 24.0, "#00ff00");
        let mut authored = NodeRecord {
            fills: vec![paint("#ff00ff", None)],
            height: 77.0,
            ..NodeRecord::default()
        };
        authored.auto_layout = Some(AutoLayout {
            padding: Padding {
                left: 9.0,
                ..Padding::default()
            },
            ..AutoLayout::default()
        });
        let mut compiled = old.clone();
        compiled.fills.clone_from(&authored.fills);
        compiled.height = 77.0;
        compiled.corner_radii.top_left = 1.0;
        compiled.auto_layout.as_mut().expect("layout").padding.left = 9.0;

        let mut want = new.clone();
        want.fills.clone_from(&authored.fills);
        want.height = 77.0;
        want.auto_layout.as_mut().expect("layout").padding.left = 9.0;
        assert_eq!(choose(&authored, &old, &new), want);
        want.corner_radii.top_left = 1.0;
        assert_eq!(choose(&compiled, &old, &new), want);
    }

    #[test]
    fn a_token_decides_before_the_literal_it_resolves_to() {
        let mut old = variant(LayoutMode::Horizontal, 4.0, "#0000ff");
        bind(&mut old, "padding", "pad");
        old.fills = vec![paint("#0000ff", Some("ink"))];
        let new = variant(LayoutMode::Vertical, 24.0, "#00ff00");

        let mut copy = old.clone();
        copy.fills = vec![paint("#ffffff", Some("ink"))];
        copy.auto_layout.as_mut().expect("layout").padding = Padding::uniform(12.0);
        let out = choose(&copy, &old, &new);
        assert_eq!(out, new, "another theme's value is still a copy");

        let mut own = copy;
        own.variable_bindings.fields.clear();
        bind(&mut own, "padding_left", "mine");
        for side in ["padding_top", "padding_right", "padding_bottom"] {
            bind(&mut own, side, "pad");
        }
        let out = choose(&own, &old, &new);
        let padding = out.auto_layout.expect("layout").padding;
        assert_eq!((padding.left, padding.top), (12.0, 24.0));
        let bound: Vec<_> = out.variable_bindings.fields.into_iter().collect();
        assert_eq!(bound, [("padding_left".to_owned(), "mine".to_owned())]);
    }

    #[test]
    fn own_stroke_paint_takes_the_new_variants_geometry() {
        let old = variant(LayoutMode::Horizontal, 4.0, "#0000ff");
        let mut new = variant(LayoutMode::Vertical, 24.0, "#00ff00");
        new.strokes[0].align = StrokeAlign::Outside;
        let mut inst = old.clone();
        inst.strokes[0].paint = paint("#ff00ff", None);
        let out = choose(&inst, &old, &new).strokes;
        assert_eq!(out[0].paint, paint("#ff00ff", None));
        assert_eq!((out[0].weight, out[0].align), (24.0, StrokeAlign::Outside));

        inst.strokes[0].weight = 7.0;
        let out = choose(&inst, &old, &new).strokes;
        assert_eq!((out[0].weight, out[0].align), (7.0, old.strokes[0].align));
    }

    #[test]
    fn variants_with_and_without_layout() {
        let row = variant(LayoutMode::Horizontal, 4.0, "#0000ff");
        let mut plain = variant(LayoutMode::None, 0.0, "#00ff00");
        plain.auto_layout = None;
        plain.layout_sizing_h = SizingMode::Fixed;
        (plain.width, plain.height) = (120.0, 60.0);
        plain.corner_radii = CornerRadii::uniform(3.0);
        assert_eq!(choose(&row, &row, &plain), plain);
        assert_eq!(choose(&plain, &plain, &row), row);
        let none = NodeRecord {
            auto_layout: Some(AutoLayout::default()),
            ..NodeRecord::default()
        };
        let out = choose(&none, &row, &row.clone());
        assert_eq!(out.auto_layout, none.auto_layout, "explicit layout=none");
    }
}
