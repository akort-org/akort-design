//! Component-to-instance property and binding inheritance.

use std::collections::BTreeMap;

use crate::ir::binding::{
    BindingField, BindingKeyTarget, binding_covers_field, binding_key, effective_binding,
};
use crate::ir::{
    Align, AutoLayout, CornerRadii, Justify, LayoutMode, NodeRecord, Paint, PaintKind, SizingMode,
    Stroke, StrokeWeights,
};

use super::query::OverrideFlags;
use super::{
    is_effect_style_key, is_fill_binding_field, is_fill_style_key, is_opacity_binding_field,
    is_radius_binding_field, is_size_binding_field, is_stroke_binding_field, is_stroke_style_key,
};

mod variant;

const LITERAL_EPSILON: f32 = 1e-4;

/// What an outer override changed about the component an instance is defined with.
#[derive(Clone, Copy)]
pub(super) enum ComponentChange<'a> {
    None,
    /// Another component replaces the instance's own, which is `None` when missing.
    Swapped(Option<&'a NodeRecord>),
    /// Another variant is selected than this one.
    Variant(&'a NodeRecord),
}

pub(super) fn inherit_component_properties(
    inst: &mut NodeRecord,
    comp: &NodeRecord,
    change: ComponentChange<'_>,
    flags: OverrideFlags,
) {
    if flags.size_overridden {
        for sizing in [&mut inst.layout_sizing_h, &mut inst.layout_sizing_v] {
            if *sizing == SizingMode::Hug {
                *sizing = SizingMode::Fixed;
            }
        }
    }
    match change {
        // The record is complete, so what looks unset here was cleared on purpose.
        ComponentChange::None if flags.render_only => return,
        ComponentChange::None => {}
        ComponentChange::Swapped(old) => replace_swapped_out_component(inst, old, comp, flags),
        ComponentChange::Variant(old) => {
            // A compiled instance already carries copies of `old`; completing it makes an authored one equal.
            let completing = OverrideFlags {
                render_only: false,
                ..flags
            };
            inherit_component_properties(inst, old, ComponentChange::None, completing);
            variant::rebase_on_variant(inst, old, comp, flags);
        }
    }
    // Everything that asks "what did the instance itself state?" runs before component values are copied in.
    let inherited_bindings = inheritable_bindings(inst, comp);
    let owns = |inst: &NodeRecord, field| {
        effective_binding(&inst.variable_bindings.fields, field).is_some()
    };
    let (owns_width, owns_height) = (
        owns(inst, BindingField::Width),
        owns(inst, BindingField::Height),
    );
    let (owns_fill, owns_stroke) = (
        owns(inst, BindingField::Fill(0)),
        owns(inst, BindingField::Stroke(0)),
    );

    inherit_auto_layout(
        &mut inst.auto_layout,
        inst.explicit_layout,
        comp.auto_layout.as_ref(),
    );

    let skip_fill_inheritance = flags.fills_overridden || !inst.fills.is_empty();
    if !skip_fill_inheritance {
        inst.fills = comp.fills.clone();
        if owns_fill {
            detach_first_solid_token(inst.fills.iter_mut());
        }
    }

    let skip_stroke_inheritance = flags.strokes_overridden || !inst.strokes.is_empty();
    if !skip_stroke_inheritance {
        inst.strokes = comp.strokes.clone();
        if owns_stroke {
            detach_first_solid_token(inst.strokes.iter_mut().map(|s| &mut s.paint));
        }
    }

    if inst.stroke_weights.is_none() {
        inst.stroke_weights = comp.stroke_weights;
    }

    if inst.effects.is_empty() {
        inst.effects = comp.effects.clone();
    }
    if inst.corner_radii == CornerRadii::default() {
        inst.corner_radii = comp.corner_radii;
    }
    if inst.corner_smoothing == 0.0 {
        inst.corner_smoothing = comp.corner_smoothing;
    }

    if !inst.clips_content {
        inst.clips_content = comp.clips_content;
    }
    if !flags.size_overridden {
        if !owns_width {
            inherit_axis(
                (&mut inst.width, &mut inst.layout_sizing_h),
                (comp.width, comp.layout_sizing_h),
            );
        }
        if !owns_height {
            inherit_axis(
                (&mut inst.height, &mut inst.layout_sizing_v),
                (comp.height, comp.layout_sizing_v),
            );
        }
    }
    inst.min_width = inst.min_width.or(comp.min_width);
    inst.max_width = inst.max_width.or(comp.max_width);
    inst.min_height = inst.min_height.or(comp.min_height);
    inst.max_height = inst.max_height.or(comp.max_height);

    let skip_fill_refs =
        skip_fill_inheritance || inst.style_refs.keys().any(|k| is_fill_style_key(k));
    let skip_stroke_refs =
        skip_stroke_inheritance || inst.style_refs.keys().any(|k| is_stroke_style_key(k));

    for (style_key, style_val) in &comp.style_refs {
        if (skip_fill_refs && is_fill_style_key(style_key))
            || (skip_stroke_refs && is_stroke_style_key(style_key))
        {
            continue;
        }
        inst.style_refs
            .entry(style_key.clone())
            .or_insert_with(|| style_val.clone());
    }
    for (field, token) in inherited_bindings {
        if (skip_fill_refs && is_fill_binding_field(&field))
            || (skip_stroke_refs && is_stroke_binding_field(&field))
            || (flags.opacity_overridden && is_opacity_binding_field(&field))
            || (flags.size_overridden && is_size_binding_field(&field))
        {
            continue;
        }
        inst.variable_bindings.fields.entry(field).or_insert(token);
    }
}

/// After a component swap, values taken from the old component become unset or the new one's, so none of them survive.
fn replace_swapped_out_component(
    inst: &mut NodeRecord,
    old: Option<&NodeRecord>,
    new: &NodeRecord,
    flags: OverrideFlags,
) {
    inst.variable_bindings.fields.retain(|k, _| {
        !(is_radius_binding_field(k)
            || drives_auto_layout(k)
            || drives_stroke_weight(k)
            || (!flags.opacity_overridden && is_opacity_binding_field(k))
            || (!flags.fills_overridden && is_fill_binding_field(k))
            || (!flags.strokes_overridden && is_stroke_binding_field(k)))
    });
    if !flags.fills_overridden {
        inst.fills.clear();
        inst.style_refs.retain(|k, _| !is_fill_style_key(k));
    }
    if !flags.strokes_overridden {
        inst.strokes.clear();
        inst.style_refs.retain(|k, _| !is_stroke_style_key(k));
    }
    // A stroke override states paints only, so the geometry below them is the new component's.
    if new.strokes.is_empty() {
        adopt_stroke_geometry(&mut inst.strokes, &[unpainted_stroke(new)]);
    } else {
        adopt_stroke_geometry(&mut inst.strokes, &new.strokes);
    }
    inst.stroke_weights = None;
    inst.unpainted_stroke_style = new.unpainted_stroke_style.clone();
    if !flags.opacity_overridden {
        inst.opacity = new.opacity;
    }
    inst.clips_content = new.clips_content;
    inst.effects.clear();
    inst.style_refs.retain(|k, _| !is_effect_style_key(k));
    inst.corner_radii = CornerRadii::default();
    inst.corner_smoothing = 0.0;
    inst.auto_layout = None;
    if flags.size_overridden {
        return;
    }
    let bound = |field| effective_binding(&inst.variable_bindings.fields, field).is_some();
    let (bound_w, bound_h) = (bound(BindingField::Width), bound(BindingField::Height));
    let old_w = old.map(|c| (c.width, c.layout_sizing_h));
    let old_h = old.map(|c| (c.height, c.layout_sizing_v));
    for (size, sizing, bound, old) in [
        (&mut inst.width, &mut inst.layout_sizing_h, bound_w, old_w),
        (&mut inst.height, &mut inst.layout_sizing_v, bound_h, old_h),
    ] {
        if bound {
            continue;
        }
        match *sizing {
            SizingMode::Fill => *size = 0.0,
            SizingMode::Hug => (*size, *sizing) = (0.0, SizingMode::Fixed),
            // As in Figma, a size that differs from the old component is a resize and survives.
            SizingMode::Fixed => {
                if old.is_some_and(|(base, mode)| {
                    mode == SizingMode::Fixed && (*size - base).abs() <= LITERAL_EPSILON
                }) {
                    *size = 0.0;
                }
            }
        }
    }
}

fn drives_stroke_weight(key: &str) -> bool {
    [
        BindingField::StrokeWeight,
        BindingField::BorderTopWeight,
        BindingField::BorderRightWeight,
        BindingField::BorderBottomWeight,
        BindingField::BorderLeftWeight,
    ]
    .into_iter()
    .any(|field| binding_covers_field(key, field))
}

/// The geometry a paint added to `node` gets while `node` has no stroke; unstated geometry is the format's default.
fn unpainted_stroke(node: &NodeRecord) -> Stroke {
    let Some(style) = node.unpainted_stroke_style.as_deref() else {
        return Stroke::default();
    };
    Stroke {
        paint: Paint::default(),
        weight: style.weight,
        align: style.align,
        cap: style.cap,
        join: style.join,
        miter_limit: style.miter_limit,
        dash_pattern: style.dash_pattern.clone(),
    }
}

fn drives_auto_layout(key: &str) -> bool {
    [
        BindingField::Gap,
        BindingField::CounterAxisSpacing,
        BindingField::GridRowGap,
        BindingField::GridColumnGap,
        BindingField::PaddingTop,
        BindingField::PaddingRight,
        BindingField::PaddingBottom,
        BindingField::PaddingLeft,
    ]
    .into_iter()
    .any(|field| binding_covers_field(key, field))
}

/// An axis without a token whose size is unset takes the component's size; if it also states no mode, the component's mode too.
fn inherit_axis(own: (&mut f32, &mut SizingMode), comp: (f32, SizingMode)) {
    let (size, sizing) = own;
    if size.is_finite() && *size > 0.0 {
        return;
    }
    *size = comp.0;
    if *sizing == SizingMode::Fixed {
        *sizing = comp.1;
    }
}

/// The component bindings the instance neither rebinds nor replaces by a literal, field by field.
fn inheritable_bindings(inst: &NodeRecord, comp: &NodeRecord) -> Vec<(String, String)> {
    let own = &inst.variable_bindings.fields;
    let from = &comp.variable_bindings.fields;
    let keeps = |field: BindingField| {
        effective_binding(own, field).is_none() && !literal_overrides(inst, comp, field)
    };
    select_bindings(from, keeps)
}

/// The bindings of `from` limited to the fields that `keeps` accepts.
pub(super) fn select_bindings(
    from: &BTreeMap<String, String>,
    keeps: impl Fn(BindingField) -> bool,
) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(from.len());
    for (key, token) in from {
        let fields: &[BindingField] = match binding_key(key) {
            Some(BindingKeyTarget::Field(field)) if !keeps(field) => continue,
            Some(BindingKeyTarget::Field(_)) | None => &[],
            Some(
                BindingKeyTarget::AxisShorthand(fields) | BindingKeyTarget::AllShorthand(fields),
            ) => fields,
        };
        if fields.iter().all(|field| keeps(*field)) {
            out.push((key.clone(), token.clone()));
            continue;
        }
        // Partly overridden shorthand: bind only the untouched sides, each to the token it had.
        for field in fields.iter().filter(|field| keeps(**field)) {
            if let Some(side) = side_key(*field)
                && let Some(token) = effective_binding(from, *field)
            {
                out.push((side.to_owned(), token.to_owned()));
            }
        }
    }
    out
}

/// Gives each stroke the weight, alignment and dashes of its counterpart in `from`, keeping its paint.
pub(super) fn adopt_stroke_geometry(strokes: &mut [Stroke], from: &[Stroke]) {
    for (i, stroke) in strokes.iter_mut().enumerate() {
        let Some(geometry) = from.get(i).or(from.last()) else {
            return;
        };
        let paint = std::mem::take(&mut stroke.paint);
        *stroke = Stroke {
            paint,
            ..geometry.clone()
        };
    }
}

/// Key for one member of a shorthand.
fn side_key(field: BindingField) -> Option<&'static str> {
    Some(match field {
        BindingField::Width => "width",
        BindingField::Height => "height",
        BindingField::PaddingTop => "padding_top",
        BindingField::PaddingRight => "padding_right",
        BindingField::PaddingBottom => "padding_bottom",
        BindingField::PaddingLeft => "padding_left",
        BindingField::CornerRadiusTopLeft => "top_left_radius",
        BindingField::CornerRadiusTopRight => "top_right_radius",
        BindingField::CornerRadiusBottomRight => "bottom_right_radius",
        BindingField::CornerRadiusBottomLeft => "bottom_left_radius",
        _ => return None,
    })
}

/// Whether the instance states a literal for `field` that differs from both the unset default and the component.
fn literal_overrides(inst: &NodeRecord, comp: &NodeRecord, field: BindingField) -> bool {
    let differs = |unset: f32, value: &dyn Fn(&NodeRecord) -> f32| {
        let own = value(inst);
        own.is_finite()
            && (own - unset).abs() > LITERAL_EPSILON
            && (own - value(comp)).abs() > LITERAL_EPSILON
    };
    let layout = |value: fn(&AutoLayout) -> f32, explicit: bool| {
        if explicit {
            return true;
        }
        let Some(own_al) = inst.auto_layout.as_ref() else {
            return false;
        };
        let own = value(own_al);
        if !own.is_finite() {
            return false;
        }
        let base = comp.auto_layout.as_ref().map_or(0.0, value);
        // Full auto-layout (`mode != None`, e.g. from `.fig` import) can state `0.0` explicitly;
        // partial layout (`mode == None`) without `explicit` only counts non-zero values.
        let is_stated = own_al.mode != LayoutMode::None || own.abs() > LITERAL_EPSILON;
        is_stated && (own - base).abs() > LITERAL_EPSILON
    };
    let corner = |value: fn(&CornerRadii) -> f32| differs(0.0, &|n| value(&n.corner_radii));
    let option = |value: fn(&NodeRecord) -> Option<f32>| {
        value(inst)
            .is_some_and(|own| value(comp).is_none_or(|base| (own - base).abs() > LITERAL_EPSILON))
    };
    let border = |value: fn(&StrokeWeights) -> f32| {
        inst.stroke_weights.is_some_and(|own| {
            comp.stroke_weights
                .is_none_or(|base| (value(&own) - value(&base)).abs() > LITERAL_EPSILON)
        })
    };
    let axis = |own: SizingMode, base: SizingMode, size: fn(&NodeRecord) -> f32| {
        if own == SizingMode::Fixed {
            size(inst) > 0.0 && differs(0.0, &size)
        } else {
            own != base
        }
    };
    match field {
        BindingField::Width => axis(inst.layout_sizing_h, comp.layout_sizing_h, |n| n.width),
        BindingField::Height => axis(inst.layout_sizing_v, comp.layout_sizing_v, |n| n.height),
        BindingField::MinWidth => option(|n| n.min_width),
        BindingField::MaxWidth => option(|n| n.max_width),
        BindingField::MinHeight => option(|n| n.min_height),
        BindingField::MaxHeight => option(|n| n.max_height),
        BindingField::Gap | BindingField::GridColumnGap => {
            layout(|al| al.gap, inst.explicit_layout.gap)
        }
        BindingField::CounterAxisSpacing | BindingField::GridRowGap => {
            option(|n| n.auto_layout.as_ref()?.counter_axis_spacing)
        }
        BindingField::PaddingTop => layout(|al| al.padding.top, inst.explicit_layout.padding_top),
        BindingField::PaddingRight => {
            layout(|al| al.padding.right, inst.explicit_layout.padding_right)
        }
        BindingField::PaddingBottom => {
            layout(|al| al.padding.bottom, inst.explicit_layout.padding_bottom)
        }
        BindingField::PaddingLeft => {
            layout(|al| al.padding.left, inst.explicit_layout.padding_left)
        }
        BindingField::CornerRadiusTopLeft => corner(|r| r.top_left),
        BindingField::CornerRadiusTopRight => corner(|r| r.top_right),
        BindingField::CornerRadiusBottomRight => corner(|r| r.bottom_right),
        BindingField::CornerRadiusBottomLeft => corner(|r| r.bottom_left),
        BindingField::Opacity => differs(1.0, &|n| n.opacity),
        BindingField::Visible => !inst.visible && comp.visible,
        BindingField::StrokeWeight => {
            let base = comp
                .strokes
                .first()
                .map_or_else(|| unpainted_stroke(comp).weight, |s| s.weight);
            inst.strokes.first().is_some_and(|own| {
                own.weight.is_finite()
                    && (own.weight - 1.0).abs() > LITERAL_EPSILON
                    && (own.weight - base).abs() > LITERAL_EPSILON
            })
        }
        BindingField::BorderTopWeight => border(|w| w.top),
        BindingField::BorderRightWeight => border(|w| w.right),
        BindingField::BorderBottomWeight => border(|w| w.bottom),
        BindingField::BorderLeftWeight => border(|w| w.left),
        // Paint overrides are decided for the whole paint list; an instance root has no text of its own.
        BindingField::Fill(_)
        | BindingField::Stroke(_)
        | BindingField::FillStop { .. }
        | BindingField::StrokeStop { .. }
        | BindingField::FontSize
        | BindingField::LineHeight
        | BindingField::LetterSpacing
        | BindingField::ParagraphSpacing
        | BindingField::ParagraphIndent
        | BindingField::FontFamily
        | BindingField::FontStyle
        | BindingField::TextContent
        | BindingField::TextColor
        | BindingField::TextRunColor(_) => false,
    }
}

fn is_explicit_layout_none(al: &AutoLayout, explicit: crate::ir::ExplicitLayoutFields) -> bool {
    *al == AutoLayout::default() && !explicit.has_partial_fields()
}

/// An instance layout without a mode (`instance pl=8` or `instance pl=0`) is a partial statement laid over the component's layout.
fn inherit_auto_layout(
    own: &mut Option<AutoLayout>,
    explicit: crate::ir::ExplicitLayoutFields,
    comp: Option<&AutoLayout>,
) {
    let Some(comp) = comp else {
        return;
    };
    let Some(partial) = own else {
        *own = Some(comp.clone());
        return;
    };
    if partial.mode != LayoutMode::None || is_explicit_layout_none(partial, explicit) {
        return;
    }
    let side = |own: f32, is_stated: bool, base: f32| {
        if is_stated || own != 0.0 { own } else { base }
    };
    let stated = std::mem::take(partial);
    partial.clone_from(comp);
    partial.wrap |= stated.wrap;
    partial.reverse_z_index |= stated.reverse_z_index;
    partial.strokes_included_in_layout |= stated.strokes_included_in_layout;
    if stated.justify != Justify::default() {
        partial.justify = stated.justify;
    }
    if stated.align_items != Align::default() {
        partial.align_items = stated.align_items;
    }
    partial.align_content = stated.align_content.or(partial.align_content);
    partial.gap = side(stated.gap, explicit.gap, partial.gap);
    partial.counter_axis_spacing = stated.counter_axis_spacing.or(partial.counter_axis_spacing);
    partial.padding.top = side(
        stated.padding.top,
        explicit.padding_top,
        partial.padding.top,
    );
    partial.padding.right = side(
        stated.padding.right,
        explicit.padding_right,
        partial.padding.right,
    );
    partial.padding.bottom = side(
        stated.padding.bottom,
        explicit.padding_bottom,
        partial.padding.bottom,
    );
    partial.padding.left = side(
        stated.padding.left,
        explicit.padding_left,
        partial.padding.left,
    );
    if !stated.grid_columns.is_empty() {
        partial.grid_columns = stated.grid_columns;
    }
    if !stated.grid_rows.is_empty() {
        partial.grid_rows = stated.grid_rows;
    }
}

/// The paint's own token would outrank the instance's `fill`/`stroke` binding once resolved.
fn detach_first_solid_token<'a>(mut paints: impl Iterator<Item = &'a mut Paint>) {
    if let Some(token_ref) = paints.find_map(|paint| match &mut paint.kind {
        PaintKind::Solid { token_ref, .. } => Some(token_ref),
        _ => None,
    }) {
        *token_ref = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::wire_render_only::RetainedMessageBuilder;
    use crate::ir::{
        AkDesignDocument, CompactWireStore, Effect, EffectKind, InstanceOverride, LayerOverride,
        LayerVisualOverride, NodeId, NodeKind, OverrideValue, Padding, PreservedFigData,
        SharedPreservedFigData, SourceId, StrokeAlign, UnpaintedStrokeStyle, VisualField, WireGuid,
    };
    use crate::limits::RequestMemoryBudget;
    use crate::scene::expand_subtree;

    const SIZE: OverrideFlags = OverrideFlags {
        fills_overridden: false,
        strokes_overridden: false,
        opacity_overridden: false,
        size_overridden: true,
        component_swapped: false,
        render_only: false,
    };

    type Axis = (SizingMode, f32);

    fn record(mode: LayoutMode, pad: f32, h: Axis, v: Axis) -> NodeRecord {
        NodeRecord {
            auto_layout: (mode != LayoutMode::None).then(|| AutoLayout {
                mode,
                gap: pad,
                padding: Padding {
                    top: pad,
                    right: pad,
                    bottom: pad,
                    left: pad,
                },
                ..AutoLayout::default()
            }),
            layout_sizing_h: h.0,
            width: h.1,
            layout_sizing_v: v.0,
            height: v.1,
            ..NodeRecord::default()
        }
    }

    fn axes(node: &NodeRecord) -> (Axis, Axis) {
        (
            (node.layout_sizing_h, node.width),
            (node.layout_sizing_v, node.height),
        )
    }

    const HUG: Axis = (SizingMode::Hug, 0.0);
    const fn fixed(size: f32) -> Axis {
        (SizingMode::Fixed, size)
    }

    fn bind(node: &mut NodeRecord, key: &str, token: &str) {
        let fields = &mut node.variable_bindings.fields;
        fields.insert(key.to_owned(), token.to_owned());
    }

    fn swapped(
        mut inst: NodeRecord,
        old: &NodeRecord,
        new: &NodeRecord,
        flags: OverrideFlags,
    ) -> NodeRecord {
        inherit_component_properties(&mut inst, new, ComponentChange::Swapped(Some(old)), flags);
        inst
    }

    #[test]
    fn swap_takes_layout_and_bindings_from_the_new_component() {
        let old = record(LayoutMode::Horizontal, 8.0, HUG, HUG);
        let mut new = record(LayoutMode::Vertical, 20.0, HUG, HUG);
        bind(&mut new, "gap", "new-gap");
        bind(&mut new, "padding", "new-pad");
        // As imported from a compiled file: old layout, measured size, old token.
        let hug = |size| (SizingMode::Hug, size);
        let mut inst = record(LayoutMode::Horizontal, 8.0, hug(46.0), hug(26.0));
        bind(&mut inst, "padding", "old-pad");
        let inst = swapped(inst, &old, &new, OverrideFlags::default());
        assert_eq!(inst.auto_layout, new.auto_layout);
        assert_eq!(axes(&inst), (HUG, HUG));
        assert_eq!(inst.variable_bindings, new.variable_bindings);

        let plain = record(LayoutMode::None, 0.0, fixed(50.0), fixed(60.0));
        let inst = record(LayoutMode::Horizontal, 8.0, hug(46.0), hug(26.0));
        let inst = swapped(inst, &old, &plain, OverrideFlags::default());
        assert_eq!(inst.auto_layout, None);
        assert_eq!(axes(&inst), (fixed(50.0), fixed(60.0)));
    }

    fn bordered(weight: f32, bindings: &[(&str, &str)]) -> NodeRecord {
        let mut node = NodeRecord {
            strokes: vec![Stroke {
                weight,
                ..Stroke::default()
            }],
            stroke_weights: Some(StrokeWeights {
                top: weight,
                ..StrokeWeights::default()
            }),
            ..NodeRecord::default()
        };
        for (key, token) in bindings {
            bind(&mut node, key, token);
        }
        node
    }

    const PAINTS: OverrideFlags = OverrideFlags {
        strokes_overridden: true,
        size_overridden: false,
        ..SIZE
    };

    #[test]
    fn swap_takes_stroke_weights_and_their_bindings_from_the_new_component() {
        let old = bordered(
            3.0,
            &[
                ("stroke_weight", "old"),
                ("border_top_weight", "old"),
                ("borderRightWeight", "old"),
                ("border_bottom_weight", "old"),
                ("BORDER_LEFT_WEIGHT", "old"),
            ],
        );
        let new = bordered(2.0, &[("border_top_weight", "new")]);
        for flags in [OverrideFlags::default(), PAINTS] {
            let inst = swapped(old.clone(), &old, &new, flags);
            assert_eq!(inst.variable_bindings, new.variable_bindings);
            assert_eq!(inst.stroke_weights, new.stroke_weights);
            assert_eq!(inst.strokes, new.strokes);
        }
        let plain = swapped(old.clone(), &old, &NodeRecord::default(), PAINTS);
        assert!(plain.variable_bindings.fields.is_empty());
        assert_eq!(plain.stroke_weights, None);
        assert_eq!(plain.strokes, [Stroke::default()]);
    }

    #[test]
    fn swap_takes_unpainted_stroke_geometry_from_the_new_component() {
        let style = |weight| {
            Some(Box::new(UnpaintedStrokeStyle {
                weight,
                align: StrokeAlign::Outside,
                cap: Default::default(),
                join: Default::default(),
                miter_limit: 4.0,
                dash_pattern: vec![5.0],
            }))
        };
        let unpainted = |weight| NodeRecord {
            unpainted_stroke_style: style(weight),
            ..NodeRecord::default()
        };
        let (old, mut new) = (unpainted(3.0), unpainted(7.0));
        bind(&mut new, "stroke_weight", "new");
        let inst = swapped(old.clone(), &old, &new, OverrideFlags::default());
        assert_eq!(inst.unpainted_stroke_style, style(7.0));
        assert!(inst.strokes.is_empty());
        let plain = NodeRecord::default();
        let reset = swapped(old.clone(), &old, &plain, OverrideFlags::default());
        assert_eq!(reset.unpainted_stroke_style, None);

        let paint = Paint {
            opacity: 0.25,
            ..Paint::default()
        };
        let mut painted = bordered(3.0, &[]);
        painted.strokes[0].paint = paint.clone();
        let inst = swapped(painted, &old, &new, PAINTS);
        let stroke = &inst.strokes[0];
        assert_eq!(stroke.paint, paint);
        assert_eq!((stroke.weight, stroke.align), (7.0, StrokeAlign::Outside));
        assert_eq!(stroke.dash_pattern, [5.0]);
        assert_eq!(inst.variable_bindings, new.variable_bindings);
    }

    #[test]
    fn swap_takes_opacity_and_clip_from_the_new_component() {
        let look = |opacity, clips_content, token: Option<&str>| {
            let mut node = NodeRecord {
                opacity,
                clips_content,
                ..NodeRecord::default()
            };
            if let Some(token) = token {
                bind(&mut node, "opacity", token);
            }
            node
        };
        let old = look(0.4, true, Some("old"));
        for new in [
            look(1.0, false, None),
            look(0.7, true, None),
            look(0.7, false, Some("new")),
        ] {
            let inst = swapped(old.clone(), &old, &new, OverrideFlags::default());
            assert_eq!(inst.opacity, new.opacity);
            assert_eq!(inst.clips_content, new.clips_content);
            assert_eq!(inst.variable_bindings, new.variable_bindings);
        }

        let stated = OverrideFlags {
            opacity_overridden: true,
            ..OverrideFlags::default()
        };
        let new = look(0.7, false, Some("new"));
        let inst = swapped(look(0.5, true, None), &old, &new, stated);
        assert_eq!(inst.opacity, 0.5);
        assert!(!inst.clips_content);
        assert!(inst.variable_bindings.fields.is_empty());
    }

    #[test]
    fn swap_keeps_fill_bound_and_resized_axes() {
        let old = record(LayoutMode::Horizontal, 8.0, fixed(24.0), fixed(24.0));
        let new = record(LayoutMode::Vertical, 20.0, HUG, fixed(48.0));
        let swap = |h, v, bound: Option<&str>| {
            let mut inst = record(LayoutMode::Horizontal, 8.0, h, v);
            if let Some(key) = bound {
                bind(&mut inst, key, "w");
            }
            axes(&swapped(inst, &old, &new, OverrideFlags::default()))
        };
        let fill = (SizingMode::Fill, 300.0);
        assert_eq!(swap(fill, fill, None).0.0, SizingMode::Fill);
        assert_eq!(swap(fill, fill, None).1, (SizingMode::Fill, 48.0));
        assert_eq!(
            swap(fixed(24.0), fixed(24.0), None),
            (HUG, fixed(48.0)),
            "the old component's own size is not a resize"
        );
        assert_eq!(
            swap(fixed(16.0), fixed(16.0), None),
            (fixed(16.0), fixed(16.0))
        );
        assert_eq!(
            swap(fixed(24.0), fixed(24.0), Some("width")),
            (fixed(24.0), fixed(48.0))
        );
    }

    #[test]
    fn size_override_fixes_a_hug_axis_with_and_without_swap() {
        let comp = record(LayoutMode::Vertical, 20.0, HUG, HUG);
        for change in [
            ComponentChange::None,
            ComponentChange::Swapped(Some(&comp)),
            ComponentChange::Variant(&comp),
        ] {
            let mut inst = record(
                LayoutMode::Horizontal,
                8.0,
                (SizingMode::Hug, 120.0),
                (SizingMode::Fill, 60.0),
            );
            inherit_component_properties(&mut inst, &comp, change, SIZE);
            assert_eq!(axes(&inst), (fixed(120.0), (SizingMode::Fill, 60.0)));
        }
    }

    #[test]
    fn swapped_out_variant_decides_what_counts_as_a_resize() {
        let mut doc = AkDesignDocument::default();
        let mut add = |id: &str, kind, name: &str, parent: Option<&str>, w: f32| {
            let mut node = record(LayoutMode::None, 0.0, fixed(w), fixed(w));
            (node.id, node.kind) = (NodeId::new(id), kind);
            (node.name, node.parent) = (name.to_owned(), parent.map(NodeId::new));
            if let Some(owner) = parent.and_then(|p| doc.nodes.get_mut(&NodeId::new(p))) {
                owner.children.push(node.id.clone());
            }
            doc.nodes.insert(node.id.clone(), node);
        };
        add("set", NodeKind::ComponentSet, "", None, 0.0);
        add("sm", NodeKind::Component, "size=sm", Some("set"), 10.0);
        add("lg", NodeKind::Component, "size=lg", Some("set"), 30.0);
        add("new", NodeKind::Component, "", None, 50.0);
        add("wrap", NodeKind::Component, "", None, 90.0);
        add("inner", NodeKind::Instance, "", Some("wrap"), 30.0);
        add("outer", NodeKind::Instance, "", None, 90.0);
        let stated = |path: &str, value| InstanceOverride {
            target_path: path.to_owned(),
            value,
        };
        let lg = OverrideValue::Property(crate::ir::PropertyValue::String("lg".to_owned()));
        let inner = doc.nodes.get_mut(&NodeId::new("inner")).expect("inner");
        inner.component_id = Some(NodeId::new("set"));
        inner.instance_overrides = vec![stated("size", lg)];
        let outer = doc.nodes.get_mut(&NodeId::new("outer")).expect("outer");
        outer.component_id = Some(NodeId::new("wrap"));
        let swap = OverrideValue::ComponentSwap(NodeId::new("new"));
        outer.instance_overrides = vec![stated("inner", swap)];

        let width = |doc: &AkDesignDocument| {
            let view = expand_subtree(doc, &NodeId::new("outer")).expect("expand");
            let inner = view
                .values()
                .find(|occ| occ.source_node_id.as_str() == "inner");
            inner.expect("inner occurrence").effective_node.width
        };
        assert_eq!(width(&doc), 50.0);
        let inner = doc.nodes.get_mut(&NodeId::new("inner")).expect("inner");
        inner.instance_overrides.clear();
        assert_eq!(width(&doc), 30.0, "30 differs from the default variant");
    }

    fn node(id: &str, kind: NodeKind, children: &[&str]) -> NodeRecord {
        NodeRecord {
            id: NodeId::new(id),
            kind,
            children: children.iter().map(|child| NodeId::new(*child)).collect(),
            ..NodeRecord::default()
        }
    }

    /// An instance of `component` that aims every value of `overrides` at `path`.
    fn instance(
        id: &str,
        component: &str,
        path: &str,
        overrides: Vec<OverrideValue>,
    ) -> NodeRecord {
        let stated = |value| InstanceOverride {
            target_path: path.to_owned(),
            value,
        };
        NodeRecord {
            component_id: Some(NodeId::new(component)),
            instance_overrides: overrides.into_iter().map(stated).collect(),
            ..node(id, NodeKind::Instance, &[])
        }
    }

    fn document(nodes: impl IntoIterator<Item = NodeRecord>) -> AkDesignDocument {
        AkDesignDocument {
            nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
            ..AkDesignDocument::default()
        }
    }

    /// The effective record of the only occurrence of `id` below `top`.
    fn effective(doc: &AkDesignDocument, id: &str) -> NodeRecord {
        let view = expand_subtree(doc, &NodeId::new("top")).expect("expand");
        let mut found = view
            .into_values()
            .filter(|occ| occ.source_node_id.as_str() == id);
        found.next().expect("occurrence").effective_node
    }

    #[test]
    fn the_outer_override_wins_whatever_kind_the_inner_one_has() {
        // `top` holds `mid`, which holds `i`; both state something for `i`.
        let stated = |inner: Vec<OverrideValue>, outer: Vec<OverrideValue>| {
            let mut component = node("c", NodeKind::Component, &[]);
            component.fills = vec![Paint::default()];
            let doc = document([
                component,
                node("w", NodeKind::Component, &["i"]),
                instance("i", "c", "", Vec::new()),
                node("m", NodeKind::Component, &["mid"]),
                instance("mid", "w", "i", inner),
                instance("top", "m", "mid/i", outer),
            ]);
            effective(&doc, "i")
        };
        let layer = || {
            let dim: (Box<str>, Option<Box<str>>) = ("opacity".into(), Some("t.dim".into()));
            let fields = vec![
                VisualField::FillStyle(Some("ink".into())),
                VisualField::Bindings(Box::new([dim])),
            ];
            OverrideValue::Layer(Box::new(LayerOverride {
                visual: Some(Box::new(LayerVisualOverride::new(fields))),
                ..LayerOverride::default()
            }))
        };
        let paint = Paint {
            opacity: 0.25,
            ..Paint::default()
        };
        let values = || {
            vec![
                OverrideValue::Fills(vec![paint.clone()]),
                OverrideValue::Opacity(0.5),
            ]
        };

        let literal = stated(vec![layer()], values());
        assert_eq!(literal.fills, std::slice::from_ref(&paint));
        assert_eq!(literal.opacity, 0.5);
        assert!(literal.style_refs.is_empty(), "{:?}", literal.style_refs);
        assert!(literal.variable_bindings.fields.is_empty());

        let styled = stated(values(), vec![layer()]);
        let style = styled.style_refs.get("fill").map(String::as_str);
        assert_eq!(style, Some("ink"));
        let token = styled.variable_bindings.fields.get("opacity");
        assert_eq!(token.map(String::as_str), Some("t.dim"));
    }

    fn render_only_data() -> SharedPreservedFigData {
        let budget = RequestMemoryBudget::default();
        let builder = RetainedMessageBuilder::new(&budget).expect("builder");
        SharedPreservedFigData::new(PreservedFigData {
            wire_store: CompactWireStore {
                render_only: Some(builder.finish().expect("message").message),
                ..CompactWireStore::default()
            },
            ..PreservedFigData::default()
        })
    }

    #[test]
    fn a_complete_wire_instance_inherits_only_after_a_swap() {
        let component = |id: &str| NodeRecord {
            fills: vec![Paint::default()],
            effects: vec![Effect {
                visible: true,
                blend_mode: Default::default(),
                kind: EffectKind::LayerBlur { radius: 4.0 },
            }],
            corner_radii: CornerRadii::uniform(8.0),
            ..node(id, NodeKind::Component, &[])
        };
        let values = |node: NodeRecord| (node.fills, node.effects, node.corner_radii);
        let shown = |render_only: bool, source_id: Option<&str>, swap: Option<&str>| {
            let mut inner = instance("i", "c", "", Vec::new());
            inner.wire_guid = Some(WireGuid::new(1, 2));
            inner.source_id = source_id.map(|id| SourceId::new(id).expect("source id"));
            let swap = swap.map(|id| OverrideValue::ComponentSwap(NodeId::new(id)));
            let mut doc = document([
                component("c"),
                component("d"),
                node("w", NodeKind::Component, &["i"]),
                inner,
                instance("top", "w", "i", swap.into_iter().collect()),
            ]);
            doc.preserved = render_only.then(render_only_data);
            values(effective(&doc, "i"))
        };
        let inherited = values(component("c"));
        let cleared = values(NodeRecord::default());
        assert_eq!(shown(true, None, None), cleared);
        assert_eq!(shown(true, None, Some("d")), inherited);
        assert_eq!(shown(true, None, Some("c")), cleared, "no other component");
        assert_eq!(shown(true, Some("card.item"), None), inherited);
        assert_eq!(shown(false, None, None), inherited);
    }
}
