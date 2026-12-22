//! Component-to-instance property and binding inheritance.

use crate::ir::binding::{BindingField, BindingKeyTarget, binding_key, effective_binding};
use crate::ir::{
    Align, AutoLayout, CornerRadii, Justify, LayoutMode, NodeRecord, Paint, PaintKind, SizingMode,
    StrokeWeights,
};

use super::query::OverrideFlags;
use super::{
    is_effect_style_key, is_fill_binding_field, is_fill_style_key, is_opacity_binding_field,
    is_radius_binding_field, is_size_binding_field, is_stroke_binding_field, is_stroke_style_key,
};

const LITERAL_EPSILON: f32 = 1e-4;

pub(super) fn inherit_component_properties(
    inst: &mut NodeRecord,
    comp: &NodeRecord,
    comp_swapped: bool,
    flags: OverrideFlags,
) {
    if comp_swapped {
        inst.variable_bindings.fields.retain(|k, _| {
            !(is_radius_binding_field(k)
                || (!flags.fills_overridden && is_fill_binding_field(k))
                || (!flags.strokes_overridden && is_stroke_binding_field(k)))
        });
    }
    // Everything that asks "what did the instance itself state?" runs before component values are copied in.
    let inherited_bindings = inheritable_bindings(inst, comp, comp_swapped);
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

    inherit_auto_layout(&mut inst.auto_layout, comp.auto_layout.as_ref());

    let skip_fill_inheritance = if comp_swapped {
        if !flags.fills_overridden {
            inst.fills = comp.fills.clone();
            inst.style_refs.retain(|k, _| !is_fill_style_key(k));
        }
        flags.fills_overridden
    } else {
        let skip = flags.fills_overridden || !inst.fills.is_empty();
        if !skip {
            inst.fills = comp.fills.clone();
            if owns_fill {
                detach_first_solid_token(inst.fills.iter_mut());
            }
        }
        skip
    };

    let skip_stroke_inheritance = if comp_swapped {
        if !flags.strokes_overridden {
            inst.strokes = comp.strokes.clone();
            inst.stroke_weights = comp.stroke_weights;
            inst.style_refs.retain(|k, _| !is_stroke_style_key(k));
        }
        flags.strokes_overridden
    } else {
        let skip = flags.strokes_overridden || !inst.strokes.is_empty();
        if !skip {
            inst.strokes = comp.strokes.clone();
            if owns_stroke {
                detach_first_solid_token(inst.strokes.iter_mut().map(|s| &mut s.paint));
            }
        }
        skip
    };

    if inst.stroke_weights.is_none() {
        inst.stroke_weights = comp.stroke_weights;
    }

    if comp_swapped {
        inst.effects = comp.effects.clone();
        inst.style_refs.retain(|k, _| !is_effect_style_key(k));
        inst.corner_radii = comp.corner_radii;
        inst.corner_smoothing = comp.corner_smoothing;
    } else {
        if inst.effects.is_empty() {
            inst.effects = comp.effects.clone();
        }
        if inst.corner_radii == CornerRadii::default() {
            inst.corner_radii = comp.corner_radii;
        }
        if inst.corner_smoothing == 0.0 {
            inst.corner_smoothing = comp.corner_smoothing;
        }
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
fn inheritable_bindings(
    inst: &NodeRecord,
    comp: &NodeRecord,
    comp_swapped: bool,
) -> Vec<(String, String)> {
    let own = &inst.variable_bindings.fields;
    let from = &comp.variable_bindings.fields;
    let keeps = |field: BindingField| {
        effective_binding(own, field).is_none()
            && !literal_overrides(inst, comp, field, comp_swapped)
    };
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
fn literal_overrides(
    inst: &NodeRecord,
    comp: &NodeRecord,
    field: BindingField,
    comp_swapped: bool,
) -> bool {
    let differs = |unset: f32, value: &dyn Fn(&NodeRecord) -> f32| {
        let own = value(inst);
        own.is_finite()
            && (own - unset).abs() > LITERAL_EPSILON
            && (own - value(comp)).abs() > LITERAL_EPSILON
    };
    let layout = |value: fn(&AutoLayout) -> f32| {
        differs(0.0, &|n| n.auto_layout.as_ref().map_or(0.0, value))
    };
    // A component swap resets the corners to the new component.
    let corner =
        |value: fn(&CornerRadii) -> f32| !comp_swapped && differs(0.0, &|n| value(&n.corner_radii));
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
        BindingField::Gap | BindingField::GridColumnGap => layout(|al| al.gap),
        BindingField::CounterAxisSpacing | BindingField::GridRowGap => {
            option(|n| n.auto_layout.as_ref()?.counter_axis_spacing)
        }
        BindingField::PaddingTop => layout(|al| al.padding.top),
        BindingField::PaddingRight => layout(|al| al.padding.right),
        BindingField::PaddingBottom => layout(|al| al.padding.bottom),
        BindingField::PaddingLeft => layout(|al| al.padding.left),
        BindingField::CornerRadiusTopLeft => corner(|r| r.top_left),
        BindingField::CornerRadiusTopRight => corner(|r| r.top_right),
        BindingField::CornerRadiusBottomRight => corner(|r| r.bottom_right),
        BindingField::CornerRadiusBottomLeft => corner(|r| r.bottom_left),
        BindingField::Opacity => differs(1.0, &|n| n.opacity),
        BindingField::Visible => !inst.visible && comp.visible,
        BindingField::StrokeWeight => {
            differs(1.0, &|n| n.strokes.first().map_or(1.0, |s| s.weight))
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

/// An instance layout without a mode (`instance pl=8`) is a partial statement laid over the component's layout.
fn inherit_auto_layout(own: &mut Option<AutoLayout>, comp: Option<&AutoLayout>) {
    let Some(comp) = comp else {
        return;
    };
    let Some(partial) = own else {
        *own = Some(comp.clone());
        return;
    };
    // All defaults is an explicit `layout=none`.
    if partial.mode != LayoutMode::None || *partial == AutoLayout::default() {
        return;
    }
    let side = |own: f32, base: f32| if own == 0.0 { base } else { own };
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
    partial.gap = side(stated.gap, partial.gap);
    partial.counter_axis_spacing = stated.counter_axis_spacing.or(partial.counter_axis_spacing);
    partial.padding.top = side(stated.padding.top, partial.padding.top);
    partial.padding.right = side(stated.padding.right, partial.padding.right);
    partial.padding.bottom = side(stated.padding.bottom, partial.padding.bottom);
    partial.padding.left = side(stated.padding.left, partial.padding.left);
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
