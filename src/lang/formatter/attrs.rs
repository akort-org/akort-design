use std::collections::BTreeSet;
use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

use crate::ir::gradient_angle::AngledGradient;
use crate::ir::{
    AspectRatio, BlendMode, ColorRgba, ComponentPropDef, ComponentPropType, ConstraintAxis,
    END_RADIUS, Effect, EffectKind, EffectValue, EffectWord, GradientStop, HUE_METHODS, HueMethod,
    INTERPOLATION_SPACES, ImageScaleMode, InstanceOverride, LayerFontOverride, LayerOverride,
    LayerTextBoxOverride, LetterSpacing, LineHeight, LinkOverride, MaskKind, NodeKind, NodeRecord,
    OverrideValue, PATTERN_ALIGNMENTS, PATTERN_TILES, Paint, PaintKind, PatternAlignment,
    PatternTileType, PatternWords, PropertyValue, Proportions, RatioOverride, SizingMode, Stroke,
    StrokeAlign, StrokeCap, StrokeJoin, TextAutoResize, TextRun, Transform2D, names_of,
    normalize_f32,
};

use super::documentation::format_documentation;
use super::export_presets::write_export_preset;
use super::guides::{format_layout_guide, format_ruler};
use super::module::{
    format_auto_layout_attrs, format_matrix, format_size_attrs, format_transform_attrs,
};
use super::token_refs::{color_ref_text, write_color_attr};
use super::tokens_styles::{format_link, format_text_style_attrs};
use super::{
    escape_str, fmt_align, fmt_blend_mode, fmt_constraint_axis, fmt_f32, fmt_image_scale_mode,
    fmt_list, fmt_mask_kind, fmt_stroke_align, fmt_stroke_cap, fmt_stroke_join, fmt_text_align,
    fmt_text_align_vertical, fmt_text_auto_resize, format_color, format_token_shorthand,
    is_valid_ref_name, push_indent, write_ident_or_string,
};

pub(super) fn format_node_geometry_attrs<'a>(
    out: &mut String,
    node: &'a NodeRecord,
    enclosing_slot: Option<&str>,
    emitted_bindings: &mut BTreeSet<&'a str>,
) {
    if let Some(slot) = &node.slot_name
        && enclosing_slot != Some(slot.as_str())
    {
        let _ = write!(out, " slot=\"{}\"", escape_str(slot));
    }
    if !node.visible {
        out.push_str(" visible=false");
    }
    if node.locked {
        out.push_str(" locked=true");
    }
    let states_default = node.kind == NodeKind::Instance && node.states_literal_opacity();
    if node.states_opacity() && (states_default || normalize_f32(node.opacity) != 1.0) {
        let _ = write!(out, " opacity={}", fmt_f32(node.opacity));
    } else if node.states_opacity() {
        format_token_shorthand(out, node, emitted_bindings, "opacity", "opacity");
    }
    if node.blend_mode != BlendMode::PassThrough {
        let _ = write!(out, " blend={}", fmt_blend_mode(node.blend_mode));
    }
    if node.clips_content {
        out.push_str(" clip=true");
    }
    if node.is_mask {
        let mk = node.mask_kind.unwrap_or(MaskKind::Alpha);
        let _ = write!(out, " mask={}", fmt_mask_kind(mk));
    }

    format_transform_attrs(out, node.transform);
    format_size_attrs(out, node, emitted_bindings);

    if normalize_f32(node.rotation) != 0.0 {
        let _ = write!(out, " rotation={}", fmt_f32(node.rotation));
    }
    if node.flip_x {
        out.push_str(" flip-x=true");
    }
    if node.flip_y {
        out.push_str(" flip-y=true");
    }
    if let Some(matrix) = node.matrix {
        format_matrix(out, "matrix", matrix);
    }
    for (attr, stored_key, limit) in [
        ("min-w", "min_width", node.min_width),
        ("max-w", "max_width", node.max_width),
        ("min-h", "min_height", node.min_height),
        ("max-h", "max_height", node.max_height),
    ] {
        if let Some(v) = limit {
            let _ = write!(out, " {attr}={}", fmt_f32(v));
        } else {
            format_token_shorthand(out, node, emitted_bindings, attr, stored_key);
        }
    }
    format_documentation(out, node.documentation.as_deref());
    let Proportions { locked, ratio } = node.proportions;
    if locked {
        out.push_str(" lock-ratio=true");
    }
    if let Some(ratio) = ratio {
        write_ratio(out, ratio);
    }
    if node.constraints.horizontal != ConstraintAxis::Min {
        let _ = write!(
            out,
            " constraints-h={}",
            fmt_constraint_axis(node.constraints.horizontal)
        );
    }
    if node.constraints.vertical != ConstraintAxis::Min {
        let _ = write!(
            out,
            " constraints-v={}",
            fmt_constraint_axis(node.constraints.vertical)
        );
    }
    if normalize_f32(node.layout_grow) != 0.0 {
        let _ = write!(out, " grow={}", fmt_f32(node.layout_grow));
    }
    if let Some(align) = node.align_self {
        let _ = write!(out, " align-self={}", fmt_align(align));
    }
    if node.layout_positioning_absolute {
        out.push_str(" position=absolute");
    }
    if let Some(gp) = node.grid_placement {
        if let Some(r) = gp.row {
            let _ = write!(out, " grid-row={r}");
        }
        if let Some(c) = gp.col {
            let _ = write!(out, " grid-col={c}");
        }
        if gp.row_span != 1 {
            let _ = write!(out, " row-span={}", gp.row_span);
        }
        if gp.col_span != 1 {
            let _ = write!(out, " col-span={}", gp.col_span);
        }
        if let Some(align) = gp.grid_child_horizontal_align {
            let _ = write!(out, " grid-align-x={}", fmt_align(align));
        }
        if let Some(align) = gp.grid_child_vertical_align {
            let _ = write!(out, " grid-align-y={}", fmt_align(align));
        }
    }

    format_auto_layout_attrs(out, node, emitted_bindings);
}

pub(super) fn format_node_body_directives(
    out: &mut String,
    node: &NodeRecord,
    extra_fills: &[Paint],
    custom_style_refs: &[(&str, &str)],
    remaining_bindings: &[(&str, &str)],
    text_runs: &[TextRun],
    child_indent: usize,
) {
    for paint in extra_fills {
        format_fill_directive(out, paint, child_indent);
    }
    for stroke in &node.strokes {
        format_stroke_directive(out, stroke, child_indent);
    }
    for style in node.vector.iter().flat_map(|data| &data.vertex_styles) {
        push_indent(out, child_indent);
        let _ = write!(out, "vertex {}", style.vertex);
        if let Some(cap) = style.cap {
            let _ = write!(out, " cap={}", fmt_stroke_cap(cap));
        }
        if let Some(join) = style.join {
            let _ = write!(out, " join={}", fmt_stroke_join(join));
        }
        if let Some(radius) = style.radius {
            let _ = write!(out, " radius={}", fmt_f32(radius));
        }
        out.push('\n');
    }
    if let Some(look) = &node.stroke_look {
        super::stroke_looks::format_stroke_look(out, look, child_indent);
    }
    for effect in &node.effects {
        format_effect_directive(out, effect, child_indent);
    }
    if let Some(guides) = &node.guides {
        for guide in &guides.layout {
            format_layout_guide(out, guide, child_indent);
        }
        for &ruler in &guides.rulers {
            format_ruler(out, ruler, child_indent);
        }
    }
    for preset in &node.export_presets {
        super::export_presets::format_export_preset(out, preset, child_indent);
    }
    for (col_name, mode_name) in &node.pinned_modes {
        push_indent(out, child_indent);
        out.push_str("mode ");
        write_ident_or_string(out, col_name);
        out.push_str(" = ");
        write_ident_or_string(out, mode_name);
        out.push('\n');
    }
    for (k, v) in custom_style_refs {
        push_indent(out, child_indent);
        out.push_str("style ");
        write_ident_or_string(out, k);
        out.push_str(" = ");
        if is_valid_ref_name(v) {
            let _ = writeln!(out, "@{v}");
        } else {
            let _ = writeln!(out, "\"{}\"", escape_str(v));
        }
    }
    for (field, token) in remaining_bindings {
        push_indent(out, child_indent);
        out.push_str("bind ");
        write_ident_or_string(out, field);
        out.push_str(" = ");
        if let Some(reference) = color_ref_text(token) {
            let _ = writeln!(out, "{reference}");
        } else {
            let _ = writeln!(out, "\"{}\"", escape_str(token));
        }
    }
    for prop in node.component_props.values() {
        format_component_prop(out, prop, child_indent);
    }
    for (field, def_id) in &node.component_prop_refs {
        push_indent(out, child_indent);
        out.push_str("prop-ref ");
        write_ident_or_string(out, field);
        let _ = writeln!(out, "=\"{}\"", escape_str(def_id));
    }
    for ov in &node.instance_overrides {
        format_instance_override(out, ov, child_indent);
    }
    for run in text_runs {
        push_indent(out, child_indent);
        let _ = write!(out, "span start={} end={}", run.start, run.end);
        format_text_style_attrs(out, &run.style, true, true);
        out.push('\n');
    }
}

pub(super) fn inline_solid_paint(paint: &Paint) -> Option<String> {
    if !paint.visible
        || normalize_f32(paint.opacity) != 1.0
        || paint.blend_mode != BlendMode::Normal
    {
        return None;
    }
    match &paint.kind {
        PaintKind::Solid {
            color,
            token_ref: Some(tok),
        } if *color == ColorRgba::default() => color_ref_text(tok),
        PaintKind::Solid {
            color,
            token_ref: None,
        } => Some(format_color(*color)),
        _ => None,
    }
}

pub(super) fn format_fill_directive(out: &mut String, paint: &Paint, indent: usize) {
    push_indent(out, indent);
    out.push_str("fill ");
    format_paint_body(out, paint);
    out.push('\n');
}

fn format_paint_body(out: &mut String, paint: &Paint) {
    match &paint.kind {
        PaintKind::Solid { color, token_ref } => match token_ref {
            Some(tok) if let Some(reference) = color_ref_text(tok) => {
                out.push_str(&reference);
                if *color != ColorRgba::default() {
                    let _ = write!(out, " color={}", format_color(*color));
                }
            }
            Some(tok) => {
                let _ = write!(
                    out,
                    "solid color={} token=\"{}\"",
                    format_color(*color),
                    escape_str(tok)
                );
            }
            None => {
                out.push_str(&format_color(*color));
            }
        },
        PaintKind::GradientLinear {
            stops, transform, ..
        } => {
            format_gradient_paint(out, &paint.kind, "linear", stops, *transform);
            format_interpolation(out, &paint.kind);
        }
        PaintKind::GradientRadial {
            stops, transform, ..
        } => {
            format_gradient_paint(out, &paint.kind, "radial", stops, *transform);
            format_interpolation(out, &paint.kind);
        }
        PaintKind::GradientAngular {
            stops, transform, ..
        } => {
            format_gradient_paint(out, &paint.kind, "angular", stops, *transform);
            format_interpolation(out, &paint.kind);
        }
        PaintKind::GradientDiamond {
            stops, transform, ..
        } => {
            format_gradient_paint(out, &paint.kind, "diamond", stops, *transform);
            format_interpolation(out, &paint.kind);
        }
        PaintKind::Image {
            asset_hash,
            scale_mode,
            image_transform,
            scaling_factor,
            filters,
            rotation,
        } => {
            let _ = write!(out, "image \"{}\"", escape_str(asset_hash));
            if *scale_mode != ImageScaleMode::Fill {
                let _ = write!(out, " scale={}", fmt_image_scale_mode(*scale_mode));
            }
            if normalize_f32(*scaling_factor) != 1.0 {
                let _ = write!(out, " scaling-factor={}", fmt_f32(*scaling_factor));
            }
            if normalize_f32(*rotation) != 0.0 {
                let _ = write!(out, " rotation={}", fmt_f32(*rotation));
            }
            if let Some(t) = image_transform {
                let _ = write!(
                    out,
                    " transform=[{}, {}, {}, {}, {}, {}]",
                    fmt_f32(t.m00),
                    fmt_f32(t.m01),
                    fmt_f32(t.m02),
                    fmt_f32(t.m10),
                    fmt_f32(t.m11),
                    fmt_f32(t.m12)
                );
            }
            if let Some(f) = filters {
                let _ = write!(
                    out,
                    " filters=[{}, {}, {}, {}, {}, {}, {}]",
                    fmt_f32(f.exposure),
                    fmt_f32(f.contrast),
                    fmt_f32(f.saturation),
                    fmt_f32(f.temperature),
                    fmt_f32(f.tint),
                    fmt_f32(f.highlights),
                    fmt_f32(f.shadows)
                );
            }
        }
        PaintKind::Pattern { raw } if let Some(words) = PatternWords::from_raw(raw) => {
            format_pattern(out, &words);
        }
        PaintKind::Pattern { raw } => {
            out.push_str("pattern ");
            format_unknown_raw(out, &raw.kiwi_bytes, raw.metadata.as_ref());
        }
        PaintKind::Video {
            video_hash,
            poster_hash,
        } => {
            let _ = write!(out, "video \"{}\"", escape_str(video_hash));
            if let Some(poster) = poster_hash {
                let _ = write!(out, " poster=\"{}\"", escape_str(poster));
            }
        }
        PaintKind::Custom { kind, raw } => {
            let _ = write!(out, "custom \"{}\" ", escape_str(kind));
            format_unknown_raw(out, &raw.kiwi_bytes, raw.metadata.as_ref());
        }
    }
    if !paint.visible {
        out.push_str(" visible=false");
    }
    if normalize_f32(paint.opacity) != 1.0 {
        let _ = write!(out, " opacity={}", fmt_f32(paint.opacity));
    }
    if paint.blend_mode != BlendMode::Normal {
        let _ = write!(out, " blend={}", fmt_blend_mode(paint.blend_mode));
    }
}

fn format_pattern(out: &mut String, words: &PatternWords) {
    let _ = write!(out, "pattern \"{}\"", escape_str(&words.source));
    if words.tile != PatternTileType::default() {
        let _ = write!(out, " tile={}", names_of(words.tile, &PATTERN_TILES).1);
    }
    if normalize_f32(words.scale) != 1.0 {
        let _ = write!(out, " scale={}", fmt_f32(words.scale));
    }
    let [x, y] = words.spacing;
    if [x, y] != [0.0; 2] {
        let _ = write!(out, " spacing=[{}, {}]", fmt_f32(x), fmt_f32(y));
    }
    for (name, side) in [
        ("align-x", words.alignment[0]),
        ("align-y", words.alignment[1]),
    ] {
        if side != PatternAlignment::default() {
            let _ = write!(out, " {name}={}", names_of(side, &PATTERN_ALIGNMENTS).1);
        }
    }
}

fn format_interpolation(out: &mut String, kind: &PaintKind) {
    let Some(own) = kind.interpolation().filter(|own| !own.is_default()) else {
        return;
    };
    let (_, space) = names_of(own.space, &INTERPOLATION_SPACES);
    let _ = write!(out, " interpolation={space}");
    if own.hue != HueMethod::default() {
        let _ = write!(out, " hue={}", names_of(own.hue, &HUE_METHODS).1);
    }
}

fn format_gradient_paint(
    out: &mut String,
    kind: &PaintKind,
    word: &str,
    stops: &[GradientStop],
    transform: Transform2D,
) {
    let _ = write!(out, "{word}(");
    for (i, stop) in stops.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        if let Some(reference) = stop.token_ref.as_deref().and_then(color_ref_text) {
            out.push_str(&reference);
            if stop.color != ColorRgba::default() {
                let _ = write!(out, " {}", format_color(stop.color));
            }
        } else {
            out.push_str(&format_color(stop.color));
            if let Some(tok) = &stop.token_ref {
                let _ = write!(out, " token=\"{}\"", escape_str(tok));
            }
        }
        let _ = write!(out, " {}", fmt_f32(stop.position));
    }
    out.push(')');
    if transform == Transform2D::identity() {
        return;
    }
    let angle = AngledGradient::of(kind).and_then(|own| own.angle_of(transform));
    if let Some(angle) = angle {
        let _ = write!(out, " angle={}deg", fmt_f32(angle));
    } else {
        let _ = write!(
            out,
            " transform=[{}, {}, {}, {}, {}, {}]",
            fmt_f32(transform.m00),
            fmt_f32(transform.m01),
            fmt_f32(transform.m02),
            fmt_f32(transform.m10),
            fmt_f32(transform.m11),
            fmt_f32(transform.m12)
        );
    }
}

fn format_stroke_directive(out: &mut String, stroke: &Stroke, indent: usize) {
    push_indent(out, indent);
    out.push_str("stroke ");
    format_paint_body(out, &stroke.paint);
    if normalize_f32(stroke.weight) != 1.0 {
        let _ = write!(out, " weight={}", fmt_f32(stroke.weight));
    }
    if stroke.align != StrokeAlign::Inside {
        let _ = write!(out, " align={}", fmt_stroke_align(stroke.align));
    }
    if stroke.cap != StrokeCap::None {
        let _ = write!(out, " cap={}", fmt_stroke_cap(stroke.cap));
    }
    if stroke.join != StrokeJoin::Miter {
        let _ = write!(out, " join={}", fmt_stroke_join(stroke.join));
    }
    if normalize_f32(stroke.miter_limit) != 4.0 {
        let _ = write!(out, " miter={}", fmt_f32(stroke.miter_limit));
    }
    if !stroke.dash_pattern.is_empty() {
        out.push_str(" dash=[");
        for (i, d) in stroke.dash_pattern.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(&fmt_f32(*d));
        }
        out.push(']');
    }
    out.push('\n');
}

fn format_effect_in_words(
    out: &mut String,
    word: &EffectWord,
    values: &[(&'static str, EffectValue)],
) {
    out.push_str(word.word);
    if let Some(variant) = word.variant {
        let _ = write!(out, " {variant}");
    }
    let is_blur = matches!(word.word, "blur" | "backdrop-blur");
    let radius = values.iter().find(|(name, _)| *name == END_RADIUS);
    let mut is_told_apart = !is_blur;
    if is_blur {
        let radius = match radius {
            Some((_, EffectValue::Float(radius))) => *radius,
            _ => 0.0,
        };
        let _ = write!(out, " {}", fmt_f32(radius));
    }
    for (name, value) in values {
        if is_blur && *name == END_RADIUS {
            continue;
        }
        is_told_apart = true;
        let _ = match value {
            EffectValue::Float(value) => write!(out, " {name}={}", fmt_f32(*value)),
            EffectValue::Uint(value) => write!(out, " {name}={value}"),
            EffectValue::Bool(value) => write!(out, " {name}={value}"),
            EffectValue::Color(value) => write!(out, " {name}={}", format_color(*value)),
            EffectValue::Point([x, y]) if x == y => write!(out, " {name}={}", fmt_f32(*x)),
            EffectValue::Point([x, y]) => {
                write!(out, " {name}=[{}, {}]", fmt_f32(*x), fmt_f32(*y))
            }
        };
    }
    // Without a word of its own it would read as a plain blur.
    if !is_told_apart {
        out.push_str(" start-radius=0");
    }
}

pub(super) fn format_effect_directive(out: &mut String, effect: &Effect, indent: usize) {
    push_indent(out, indent);
    let token = effect.color_token.as_deref();
    match &effect.kind {
        EffectKind::DropShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
            show_shadow_behind_node,
        } => {
            let _ = write!(
                out,
                "shadow x={} y={} blur={} spread={}",
                fmt_f32(*offset_x),
                fmt_f32(*offset_y),
                fmt_f32(*radius),
                fmt_f32(*spread)
            );
            let shown = (token.is_none() || *color != ColorRgba::default()).then_some(*color);
            write_color_attr(out, "color", shown, token);
            if *show_shadow_behind_node {
                out.push_str(" behind=true");
            }
        }
        EffectKind::InnerShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
        } => {
            let _ = write!(
                out,
                "inner-shadow x={} y={} blur={} spread={}",
                fmt_f32(*offset_x),
                fmt_f32(*offset_y),
                fmt_f32(*radius),
                fmt_f32(*spread)
            );
            let shown = (token.is_none() || *color != ColorRgba::default()).then_some(*color);
            write_color_attr(out, "color", shown, token);
        }
        EffectKind::LayerBlur { radius } => {
            let _ = write!(out, "blur {}", fmt_f32(*radius));
        }
        EffectKind::BackgroundBlur { radius } => {
            let _ = write!(out, "backdrop-blur {}", fmt_f32(*radius));
        }
        EffectKind::Exotic { kind, raw }
            if let Some((word, values)) = EffectWord::of(kind, raw) =>
        {
            format_effect_in_words(out, word, &values);
        }
        EffectKind::Exotic { kind, raw } => {
            let _ = write!(out, "effect-exotic \"{}\" ", escape_str(kind));
            format_unknown_raw(out, &raw.kiwi_bytes, raw.metadata.as_ref());
        }
    }
    if !effect.visible {
        out.push_str(" visible=false");
    }
    if effect.blend_mode != BlendMode::Normal {
        let _ = write!(out, " blend={}", fmt_blend_mode(effect.blend_mode));
    }
    out.push('\n');
}

fn format_component_prop(out: &mut String, prop: &ComponentPropDef, indent: usize) {
    push_indent(out, indent);
    let ptype = match prop.prop_type {
        ComponentPropType::Boolean => "boolean",
        ComponentPropType::Text => "text",
        ComponentPropType::InstanceSwap => "instance-swap",
        ComponentPropType::Variant => "variant",
    };
    let _ = write!(
        out,
        "prop \"{}\" type={ptype} default=",
        escape_str(&prop.name)
    );
    format_property_value(out, &prop.default_value);
    if !prop.variant_options.is_empty() {
        out.push_str(" options=[");
        for (i, opt) in prop.variant_options.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "\"{}\"", escape_str(opt));
        }
        out.push(']');
    }
    out.push('\n');
}

fn format_instance_override(out: &mut String, ov: &InstanceOverride, indent: usize) {
    push_indent(out, indent);
    let _ = write!(out, "override \"{}\"", escape_str(&ov.target_path));
    match &ov.value {
        OverrideValue::Text(s) => {
            let _ = writeln!(out, " text=\"{}\"", escape_str(s));
        }
        OverrideValue::Icon(s) => {
            let _ = writeln!(out, " icon=\"{}\"", escape_str(s));
        }
        OverrideValue::ImageAsset(s) => {
            let _ = writeln!(out, " image=\"{}\"", escape_str(s));
        }
        OverrideValue::Visible(b) => {
            let _ = writeln!(out, " visible={b}");
        }
        OverrideValue::Fills(paints) => {
            if paints.is_empty() {
                out.push_str(" fill=none\n");
            } else if paints.len() == 1
                && let Some(inline) = inline_solid_paint(&paints[0])
            {
                let _ = writeln!(out, " fill={inline}");
            } else {
                out.push_str(" {\n");
                for p in paints {
                    format_fill_directive(out, p, indent + 1);
                }
                push_indent(out, indent);
                out.push_str("}\n");
            }
        }
        OverrideValue::Property(val) => {
            out.push_str(" prop=");
            format_property_value(out, val);
            out.push('\n');
        }
        OverrideValue::ComponentSwap(id) => {
            let _ = writeln!(out, " component=\"{}\"", escape_str(id.as_str()));
        }
        OverrideValue::StrokePaints(paints) => {
            if paints.is_empty() {
                out.push_str(" stroke-paints=[]\n");
            } else if paints.len() == 1
                && let Some(inline) = inline_solid_paint(&paints[0])
            {
                let _ = writeln!(out, " stroke={inline}");
            } else {
                out.push_str(" stroke-paints {\n");
                for p in paints {
                    format_fill_directive(out, p, indent + 1);
                }
                push_indent(out, indent);
                out.push_str("}\n");
            }
        }
        OverrideValue::Opacity(o) => {
            let _ = writeln!(out, " opacity={}", fmt_f32(*o));
        }
        OverrideValue::Size { width, height } => {
            let _ = writeln!(out, " size=[{}, {}]", fmt_f32(*width), fmt_f32(*height));
        }
        OverrideValue::Layer(layer) => format_layer_override(out, layer),
    }
}

fn write_ratio(out: &mut String, ratio: AspectRatio) {
    let [width, height] = [ratio.width, ratio.height].map(fmt_f32);
    let _ = write!(out, " aspect-ratio=[{width}, {height}]");
}

fn format_layer_override(out: &mut String, layer: &LayerOverride) {
    out.push_str(" layer {");
    let attrs_start = out.len();
    if let Some(name) = &layer.name {
        let _ = write!(out, " name=\"{}\"", escape_str(name));
    }
    if let Some(locked) = layer.locked {
        let _ = write!(out, " locked={locked}");
    }
    if layer.clears_guides {
        out.push_str(" layout-guides=none");
    }
    if let Some(own) = layer.proportions {
        if let Some(locked) = own.locked {
            let _ = write!(out, " lock-ratio={locked}");
        }
        match own.ratio {
            Some(RatioOverride::To(ratio)) => write_ratio(out, ratio),
            Some(RatioOverride::None) => out.push_str(" aspect-ratio=none"),
            None => {}
        }
    }
    if let Some(arc) = layer.arc_data {
        let _ = write!(
            out,
            " arc=[{}, {}, {}]",
            fmt_f32(arc.start_angle),
            fmt_f32(arc.end_angle),
            fmt_f32(arc.inner_radius)
        );
    }
    write_opt_f32(out, "stroke-weight", layer.stroke_weight);
    if let Some(padding) = &layer.padding {
        write_opt_f32(out, "pt", padding.top);
        write_opt_f32(out, "pr", padding.right);
        write_opt_f32(out, "pb", padding.bottom);
        write_opt_f32(out, "pl", padding.left);
    }
    if let Some(spacing) = &layer.spacing {
        write_opt_f32(out, "gap", spacing.gap);
        write_opt_f32(out, "row-gap", spacing.counter_axis);
    }
    if let Some(sizing) = &layer.sizing {
        for (key, mode) in [("w", sizing.horizontal), ("h", sizing.vertical)] {
            if let Some(mode) = mode {
                let _ = write!(out, " {key}={}", fmt_sizing_mode(mode));
            }
        }
    }
    if let Some(font) = &layer.font {
        format_layer_font_attrs(out, font);
    }
    if let Some(text_box) = &layer.text_box {
        format_layer_text_box(out, text_box);
    }
    match &layer.link {
        None => {}
        Some(LinkOverride::None) => out.push_str(" link=none"),
        Some(LinkOverride::To(link)) => format_link(out, link),
    }
    // A preset takes all attributes behind it, so the presets come last.
    if layer.exports.as_ref().is_some_and(Vec::is_empty) {
        out.push_str(" export=none");
    }
    for preset in layer.exports.iter().flatten() {
        out.push(' ');
        write_export_preset(out, preset);
    }
    if out.len() > attrs_start {
        out.push(' ');
    }
    out.push_str("}\n");
}

fn format_layer_text_box(out: &mut String, text_box: &LayerTextBoxOverride) {
    if let Some(growth) = text_box.growth {
        let growth = fmt_text_auto_resize(TextAutoResize::new(growth, false));
        let _ = write!(out, " auto-resize={growth}");
    }
    if let Some(truncates) = text_box.truncates {
        let _ = write!(out, " truncate={truncates}");
    }
    if let Some(lines) = text_box.max_lines {
        let _ = write!(out, " max-lines={lines}");
    }
    if let Some(align) = text_box.align {
        let _ = write!(out, " align={}", fmt_text_align(align));
    }
    if let Some(align) = text_box.align_vertical {
        let _ = write!(out, " align-v={}", fmt_text_align_vertical(align));
    }
    if let Some(list) = &text_box.list {
        let _ = write!(out, " list={}", fmt_list(list, usize::MAX));
    }
}

fn format_layer_font_attrs(out: &mut String, font: &LayerFontOverride) {
    if let Some(family) = &font.family {
        let _ = write!(out, " font=\"{}\"", escape_str(family));
    }
    if let Some(style) = &font.style {
        let _ = write!(out, " font-style=\"{}\"", escape_str(style));
    }
    if let Some(weight) = font.weight {
        let _ = write!(out, " font-weight={weight}");
    }
    if let Some(italic) = font.italic {
        let _ = write!(out, " italic={italic}");
    }
    write_opt_f32(out, "font-size", font.size);
    match font.line_height {
        None => {}
        Some(LineHeight::Auto) => out.push_str(" line-height=auto"),
        Some(LineHeight::Pixels(px)) => {
            let _ = write!(out, " line-height={}px", fmt_f32(px));
        }
        Some(LineHeight::Percent(pct)) => {
            let _ = write!(out, " line-height={}%", fmt_f32(pct));
        }
    }
    match font.letter_spacing {
        None => {}
        Some(LetterSpacing::Pixels(px)) => {
            let _ = write!(out, " letter-spacing={}", fmt_f32(px));
        }
        Some(LetterSpacing::Percent(pct)) => {
            let _ = write!(out, " letter-spacing={}%", fmt_f32(pct));
        }
    }
}

fn write_opt_f32(out: &mut String, key: &str, value: Option<f32>) {
    if let Some(value) = value {
        let _ = write!(out, " {key}={}", fmt_f32(value));
    }
}

fn fmt_sizing_mode(mode: SizingMode) -> &'static str {
    match mode {
        SizingMode::Fixed => "fixed",
        SizingMode::Hug => "hug",
        SizingMode::Fill => "fill",
    }
}

fn format_unknown_raw(out: &mut String, kiwi_bytes: &[u8], metadata: Option<&PropertyValue>) {
    if !kiwi_bytes.is_empty() {
        let _ = write!(out, "kiwi(\"{}\")", BASE64_STANDARD.encode(kiwi_bytes));
    } else if let Some(meta) = metadata {
        format_property_value(out, meta);
    } else {
        out.push_str("kiwi(\"\")");
    }
}

fn format_property_value(out: &mut String, val: &PropertyValue) {
    match val {
        PropertyValue::Null => out.push_str("null"),
        PropertyValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        PropertyValue::Int(i) => {
            let _ = write!(out, "{i}");
        }
        PropertyValue::Uint(u) => {
            let _ = write!(out, "{u}");
        }
        PropertyValue::Float(f) => {
            if f.is_finite() {
                out.push_str(&serde_json::to_string(f).unwrap_or_else(|_| "0.0".to_owned()));
            } else {
                out.push_str("null");
            }
        }
        PropertyValue::String(s) => {
            let _ = write!(out, "\"{}\"", escape_str(s));
        }
        PropertyValue::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                format_property_value(out, item);
            }
            out.push(']');
        }
        PropertyValue::Object(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "\"{}\": ", escape_str(k));
                format_property_value(out, v);
            }
            out.push('}');
        }
    }
}
