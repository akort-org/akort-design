use sha2::{Digest, Sha256};

use crate::ir::{
    AutoLayout, ColorRgba, CornerRadii, Effect, EffectKind, GridTrack, ImageFilters,
    InstanceOverride, LetterSpacing, LineHeight, NodeId, NodeKind, NodeRecord, OverrideValue,
    Paint, PaintKind, PropertyValue, StatedLook, Stroke, StrokeWeights, TextData, TextStyle,
    Transform2D, normalize_f32, normalize_f64,
};

pub(super) fn feed_str(h: &mut Sha256, s: &str) {
    h.update((s.len() as u64).to_le_bytes());
    h.update(s.as_bytes());
}

fn feed_u32(h: &mut Sha256, v: u32) {
    h.update(v.to_le_bytes());
}

pub(super) fn feed_u64(h: &mut Sha256, v: u64) {
    h.update(v.to_le_bytes());
}

pub(super) fn feed_bool(h: &mut Sha256, v: bool) {
    h.update([u8::from(v)]);
}

fn feed_f32(h: &mut Sha256, v: f32) {
    let bits = if v.is_nan() {
        0x7fc0_0000_u32
    } else {
        normalize_f32(v).to_bits()
    };
    h.update(bits.to_le_bytes());
}

fn feed_f64(h: &mut Sha256, v: f64) {
    let bits = if v.is_nan() {
        0x7ff8_0000_0000_0000_u64
    } else {
        normalize_f64(v).to_bits()
    };
    h.update(bits.to_le_bytes());
}

fn feed_property_value(h: &mut Sha256, val: &PropertyValue) {
    match val {
        PropertyValue::Null => feed_str(h, "Null"),
        PropertyValue::Bool(b) => {
            feed_str(h, "Bool");
            feed_bool(h, *b);
        }
        PropertyValue::Int(i) => {
            if *i >= 0 {
                feed_str(h, "Uint");
                feed_u64(h, *i as u64);
            } else {
                feed_str(h, "Int");
                h.update(i.to_le_bytes());
            }
        }
        PropertyValue::Uint(u) => {
            feed_str(h, "Uint");
            feed_u64(h, *u);
        }
        PropertyValue::Float(f) => {
            feed_str(h, "Float");
            feed_f64(h, *f);
        }
        PropertyValue::String(s) => {
            feed_str(h, "String");
            feed_str(h, s);
        }
        PropertyValue::Array(items) => {
            feed_str(h, "Array");
            feed_u64(h, items.len() as u64);
            for item in items {
                feed_property_value(h, item);
            }
        }
        PropertyValue::Object(map) => {
            feed_str(h, "Object");
            feed_u64(h, map.len() as u64);
            for (k, v) in map {
                feed_str(h, k);
                feed_property_value(h, v);
            }
        }
    }
}

fn feed_unknown_raw(h: &mut Sha256, kiwi_bytes: &[u8], metadata: Option<&PropertyValue>) {
    feed_u64(h, kiwi_bytes.len() as u64);
    h.update(kiwi_bytes);
    match metadata {
        Some(meta) => {
            feed_bool(h, true);
            feed_property_value(h, meta);
        }
        None => feed_bool(h, false),
    }
}

fn feed_instance_override(h: &mut Sha256, ov: &InstanceOverride) {
    feed_str(h, &ov.target_path);
    match &ov.value {
        OverrideValue::Text(s) => {
            feed_str(h, "Text");
            feed_str(h, s);
        }
        OverrideValue::Icon(s) => {
            feed_str(h, "Icon");
            feed_str(h, s);
        }
        OverrideValue::ImageAsset(s) => {
            feed_str(h, "ImageAsset");
            feed_str(h, s);
        }
        OverrideValue::Visible(b) => {
            feed_str(h, "Visible");
            feed_bool(h, *b);
        }
        OverrideValue::Fills(paints) => {
            feed_str(h, "Fills");
            feed_u64(h, paints.len() as u64);
            for paint in paints {
                feed_paint_structure(h, paint, false);
            }
        }
        OverrideValue::Property(val) => {
            feed_str(h, "Property");
            feed_property_value(h, val);
        }
        OverrideValue::ComponentSwap(comp_id) => {
            feed_str(h, "ComponentSwap");
            feed_str(h, comp_id.as_str());
        }
        OverrideValue::StrokePaints(paints) => {
            feed_str(h, "StrokePaints");
            feed_u64(h, paints.len() as u64);
            for paint in paints {
                feed_paint_structure(h, paint, false);
            }
        }
        OverrideValue::Opacity(o) => {
            feed_str(h, "Opacity");
            feed_f32(h, *o);
        }
        OverrideValue::Size { width, height } => {
            feed_str(h, "Size");
            feed_f32(h, *width);
            feed_f32(h, *height);
        }
        OverrideValue::Layer(layer) => {
            feed_str(h, "Layer");
            // An effect without a token hashes as it did before effects had tokens.
            let text = format!("{layer:?}").replace(", color_token: None }", " }");
            feed_str(h, &text);
        }
    }
}

fn feed_opt_f32(h: &mut Sha256, v: Option<f32>) {
    match v {
        Some(x) => {
            feed_bool(h, true);
            feed_f32(h, x);
        }
        None => feed_bool(h, false),
    }
}

pub(super) fn feed_opt_str(h: &mut Sha256, s: Option<&str>) {
    match s {
        Some(v) => {
            feed_bool(h, true);
            feed_str(h, v);
        }
        None => feed_bool(h, false),
    }
}

fn feed_color(h: &mut Sha256, c: ColorRgba) {
    feed_f32(h, c.r);
    feed_f32(h, c.g);
    feed_f32(h, c.b);
    feed_f32(h, c.a);
}

fn feed_transform(h: &mut Sha256, t: Transform2D) {
    feed_f32(h, t.m00);
    feed_f32(h, t.m01);
    feed_f32(h, t.m02);
    feed_f32(h, t.m10);
    feed_f32(h, t.m11);
    feed_f32(h, t.m12);
}

fn feed_corner_radii(h: &mut Sha256, r: CornerRadii) {
    feed_f32(h, r.top_left);
    feed_f32(h, r.top_right);
    feed_f32(h, r.bottom_right);
    feed_f32(h, r.bottom_left);
}

fn feed_stroke_weights(h: &mut Sha256, w: StrokeWeights) {
    feed_f32(h, w.top);
    feed_f32(h, w.right);
    feed_f32(h, w.bottom);
    feed_f32(h, w.left);
}

pub(super) fn feed_paint_structure(h: &mut Sha256, paint: &Paint, parameterize_solid: bool) {
    feed_str(h, &format!("{:?}", paint.blend_mode));
    match &paint.kind {
        PaintKind::Solid { color, token_ref } => {
            feed_str(h, "Solid");
            if !parameterize_solid {
                feed_bool(h, paint.visible);
                feed_f32(h, paint.opacity);
                feed_color(h, *color);
                feed_opt_str(h, token_ref.as_deref());
            }
        }
        PaintKind::GradientLinear {
            stops, transform, ..
        } => {
            feed_str(h, "GradientLinear");
            feed_bool(h, paint.visible);
            feed_f32(h, paint.opacity);
            feed_gradient(h, stops, *transform);
            feed_interpolation(h, &paint.kind);
        }
        PaintKind::GradientRadial {
            stops, transform, ..
        } => {
            feed_str(h, "GradientRadial");
            feed_bool(h, paint.visible);
            feed_f32(h, paint.opacity);
            feed_gradient(h, stops, *transform);
            feed_interpolation(h, &paint.kind);
        }
        PaintKind::GradientAngular {
            stops, transform, ..
        } => {
            feed_str(h, "GradientAngular");
            feed_bool(h, paint.visible);
            feed_f32(h, paint.opacity);
            feed_gradient(h, stops, *transform);
            feed_interpolation(h, &paint.kind);
        }
        PaintKind::GradientDiamond {
            stops, transform, ..
        } => {
            feed_str(h, "GradientDiamond");
            feed_bool(h, paint.visible);
            feed_f32(h, paint.opacity);
            feed_gradient(h, stops, *transform);
            feed_interpolation(h, &paint.kind);
        }
        PaintKind::Image {
            asset_hash,
            scale_mode,
            image_transform,
            scaling_factor,
            filters,
            rotation,
        } => {
            feed_str(h, "Image");
            feed_bool(h, paint.visible);
            feed_f32(h, paint.opacity);
            feed_str(h, asset_hash);
            feed_str(h, &format!("{scale_mode:?}"));
            match image_transform {
                Some(t) => {
                    feed_bool(h, true);
                    feed_transform(h, *t);
                }
                None => feed_bool(h, false),
            }
            feed_f32(h, *scaling_factor);
            feed_opt_filters(h, filters.as_ref());
            if *rotation != 0.0 {
                feed_f32(h, *rotation);
            }
        }
        PaintKind::Pattern { raw } => {
            feed_str(h, "Pattern");
            feed_bool(h, paint.visible);
            feed_f32(h, paint.opacity);
            feed_unknown_raw(h, &raw.kiwi_bytes, raw.metadata.as_ref());
        }
        PaintKind::Video {
            video_hash,
            poster_hash,
        } => {
            feed_str(h, "Video");
            feed_bool(h, paint.visible);
            feed_f32(h, paint.opacity);
            feed_str(h, video_hash);
            feed_opt_str(h, poster_hash.as_deref());
        }
        PaintKind::Custom { kind, raw } => {
            feed_str(h, "Custom");
            feed_bool(h, paint.visible);
            feed_f32(h, paint.opacity);
            feed_str(h, kind);
            feed_unknown_raw(h, &raw.kiwi_bytes, raw.metadata.as_ref());
        }
    }
}

fn feed_interpolation(h: &mut Sha256, kind: &PaintKind) {
    if let Some(own) = kind.interpolation().filter(|own| !own.is_default()) {
        feed_str(h, &format!("{own:?}"));
    }
}

fn feed_gradient(h: &mut Sha256, stops: &[crate::ir::GradientStop], transform: Transform2D) {
    feed_u64(h, stops.len() as u64);
    for stop in stops {
        feed_f32(h, stop.position);
        feed_color(h, stop.color);
        feed_opt_str(h, stop.token_ref.as_deref());
    }
    feed_transform(h, transform);
}

fn feed_opt_filters(h: &mut Sha256, filters: Option<&ImageFilters>) {
    match filters {
        Some(f) => {
            feed_bool(h, true);
            feed_f32(h, f.exposure);
            feed_f32(h, f.contrast);
            feed_f32(h, f.saturation);
            feed_f32(h, f.temperature);
            feed_f32(h, f.tint);
            feed_f32(h, f.highlights);
            feed_f32(h, f.shadows);
        }
        None => feed_bool(h, false),
    }
}

fn feed_stroke(h: &mut Sha256, stroke: &Stroke) {
    feed_paint_structure(h, &stroke.paint, false);
    feed_f32(h, stroke.weight);
    feed_str(h, &format!("{:?}", stroke.align));
    feed_str(h, &format!("{:?}", stroke.cap));
    feed_str(h, &format!("{:?}", stroke.join));
    feed_f32(h, stroke.miter_limit);
    feed_u64(h, stroke.dash_pattern.len() as u64);
    for &d in &stroke.dash_pattern {
        feed_f32(h, d);
    }
}

fn feed_effect(h: &mut Sha256, effect: &Effect) {
    feed_bool(h, effect.visible);
    feed_str(h, &format!("{:?}", effect.blend_mode));
    match &effect.kind {
        EffectKind::DropShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
            show_shadow_behind_node,
        } => {
            feed_str(h, "DropShadow");
            feed_color(h, *color);
            feed_f32(h, *offset_x);
            feed_f32(h, *offset_y);
            feed_f32(h, *radius);
            feed_f32(h, *spread);
            feed_bool(h, *show_shadow_behind_node);
        }
        EffectKind::InnerShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
        } => {
            feed_str(h, "InnerShadow");
            feed_color(h, *color);
            feed_f32(h, *offset_x);
            feed_f32(h, *offset_y);
            feed_f32(h, *radius);
            feed_f32(h, *spread);
        }
        EffectKind::LayerBlur { radius } => {
            feed_str(h, "LayerBlur");
            feed_f32(h, *radius);
        }
        EffectKind::BackgroundBlur { radius } => {
            feed_str(h, "BackgroundBlur");
            feed_f32(h, *radius);
        }
        EffectKind::Exotic { kind, raw } => {
            feed_str(h, "Exotic");
            feed_str(h, kind);
            feed_unknown_raw(h, &raw.kiwi_bytes, raw.metadata.as_ref());
        }
    }
    if let Some(token) = &effect.color_token {
        feed_str(h, "color_token");
        feed_str(h, token);
    }
}

fn feed_grid_track(h: &mut Sha256, track: GridTrack) {
    match track {
        GridTrack::Fixed(v) => {
            feed_str(h, "Fixed");
            feed_f32(h, v);
        }
        GridTrack::Fr(v) => {
            feed_str(h, "Fr");
            feed_f32(h, v);
        }
        GridTrack::Auto => feed_str(h, "Auto"),
        GridTrack::Hug => feed_str(h, "Hug"),
    }
}

fn feed_auto_layout(h: &mut Sha256, al: &AutoLayout) {
    feed_str(h, &format!("{:?}", al.mode));
    feed_bool(h, al.wrap);
    feed_str(h, &format!("{:?}", al.justify));
    feed_str(h, &format!("{:?}", al.align_items));
    feed_opt_str(h, al.align_content.map(|a| format!("{a:?}")).as_deref());
    feed_f32(h, al.gap);
    feed_opt_f32(h, al.counter_axis_spacing);
    feed_f32(h, al.padding.top);
    feed_f32(h, al.padding.right);
    feed_f32(h, al.padding.bottom);
    feed_f32(h, al.padding.left);
    feed_bool(h, al.reverse_z_index);
    feed_bool(h, al.strokes_included_in_layout);
    feed_u64(h, al.grid_columns.len() as u64);
    for &t in &al.grid_columns {
        feed_grid_track(h, t);
    }
    feed_u64(h, al.grid_rows.len() as u64);
    for &t in &al.grid_rows {
        feed_grid_track(h, t);
    }
}

fn feed_text_style(h: &mut Sha256, style: &TextStyle) {
    feed_str(h, &style.font.family);
    feed_str(h, &style.font.style);
    feed_u32(h, u32::from(style.font.weight));
    feed_bool(h, style.font.italic);
    feed_f32(h, style.font_size);
    match style.line_height {
        LineHeight::Auto => feed_str(h, "Auto"),
        LineHeight::Pixels(v) => {
            feed_str(h, "Pixels");
            feed_f32(h, v);
        }
        LineHeight::Percent(v) => {
            feed_str(h, "Percent");
            feed_f32(h, v);
        }
    }
    match style.letter_spacing {
        LetterSpacing::Pixels(v) => {
            feed_str(h, "Pixels");
            feed_f32(h, v);
        }
        LetterSpacing::Percent(v) => {
            feed_str(h, "Percent");
            feed_f32(h, v);
        }
    }
    match style.color {
        Some(c) => {
            feed_bool(h, true);
            feed_color(h, c);
        }
        None => feed_bool(h, false),
    }
    feed_opt_str(h, style.color_token.as_deref());
    feed_str(h, &format!("{:?}", style.text_case));
    feed_str(h, &format!("{:?}", style.decoration));
    feed_str(h, &format!("{:?}", style.decoration_look));
    feed_str(h, &format!("{:?}", style.leading_trim));
    if let Some(link) = &style.link {
        feed_str(h, &format!("{link:?}"));
    }
    feed_u64(h, style.font_axes.len() as u64);
    for (tag, &value) in &style.font_axes {
        feed_str(h, tag);
        feed_f32(h, value);
    }
    feed_u64(h, style.opentype_features.len() as u64);
    for (k, &v) in &style.opentype_features {
        feed_str(h, k);
        feed_u32(h, v);
    }
}

fn feed_text_structure(h: &mut Sha256, text: &TextData) {
    feed_text_style(h, &text.default_style);
    feed_u64(h, text.runs.len() as u64);
    for run in &text.runs {
        feed_u64(h, run.start as u64);
        feed_u64(h, run.end as u64);
        feed_text_style(h, &run.style);
    }
    feed_str(h, &format!("{:?}", text.align));
    feed_str(h, &format!("{:?}", text.align_vertical));
    feed_str(h, &format!("{:?}", text.auto_resize));
    feed_f32(h, text.paragraph_spacing);
    feed_f32(h, text.paragraph_indent);
    feed_str(h, &format!("{:?}", text.list));
    feed_bool(h, text.no_fill);
    match text.max_lines {
        Some(m) => {
            feed_bool(h, true);
            feed_u32(h, m);
        }
        None => feed_bool(h, false),
    }
}

pub(super) fn merkle_kind_tag(kind: NodeKind) -> NodeKind {
    // Allow a Component template and a hand-rolled Frame clone to hash identically.
    if kind == NodeKind::Component {
        NodeKind::Frame
    } else {
        kind
    }
}

pub(super) fn hash_node_skeleton(
    node: &NodeRecord,
    effective_component_id: Option<&NodeId>,
    child_hashes: &[&str],
) -> String {
    let mut h = Sha256::new();
    feed_str(&mut h, "skel:v2");
    feed_str(&mut h, &format!("{:?}", merkle_kind_tag(node.kind)));
    feed_opt_str(&mut h, node.slot_name.as_deref());
    if node.kind == NodeKind::Instance {
        feed_opt_str(&mut h, effective_component_id.map(NodeId::as_str));
        let prop_overrides: Vec<&InstanceOverride> = node
            .instance_overrides
            .iter()
            .filter(|ov| {
                matches!(
                    ov.value,
                    OverrideValue::Property(_) | OverrideValue::ComponentSwap(_)
                )
            })
            .collect();
        feed_u64(&mut h, prop_overrides.len() as u64);
        for ov in prop_overrides {
            feed_instance_override(&mut h, ov);
        }
    }
    feed_u64(&mut h, child_hashes.len() as u64);
    for ch in child_hashes {
        feed_str(&mut h, ch);
    }
    hex::encode(h.finalize())
}

fn feed_linear_transform(h: &mut Sha256, t: Transform2D) {
    feed_f32(h, t.m00);
    feed_f32(h, t.m01);
    feed_f32(h, t.m10);
    feed_f32(h, t.m11);
}

pub(super) fn hash_node_merkle(
    node: &NodeRecord,
    effective_component_id: Option<&NodeId>,
    slot_fills_digest: Option<&str>,
    child_hashes: &[&str],
    include_translation: bool,
) -> String {
    let mut h = Sha256::new();
    feed_str(&mut h, "merkle:v3");
    feed_str(&mut h, &format!("{:?}", merkle_kind_tag(node.kind)));
    feed_opt_str(&mut h, node.slot_name.as_deref());
    if node.kind == NodeKind::Instance {
        feed_opt_str(&mut h, effective_component_id.map(NodeId::as_str));
        feed_opt_str(&mut h, slot_fills_digest);
    }
    feed_u64(&mut h, node.instance_overrides.len() as u64);
    for ov in &node.instance_overrides {
        feed_instance_override(&mut h, ov);
    }
    feed_f32(&mut h, node.width);
    feed_f32(&mut h, node.height);
    if include_translation {
        feed_transform(&mut h, node.transform);
    } else {
        feed_linear_transform(&mut h, node.transform);
    }
    feed_f32(&mut h, node.opacity);
    feed_str(&mut h, &format!("{:?}", node.blend_mode));
    feed_bool(&mut h, node.clips_content);
    feed_bool(&mut h, node.is_mask);
    feed_opt_str(&mut h, node.mask_kind.map(|m| format!("{m:?}")).as_deref());
    feed_f32(&mut h, node.rotation);
    feed_bool(&mut h, node.flip_x);
    feed_bool(&mut h, node.flip_y);
    feed_opt_str(&mut h, node.matrix.map(|m| format!("{m:?}")).as_deref());
    feed_str(&mut h, &format!("{:?}", node.constraints));
    feed_corner_radii(&mut h, node.corner_radii);
    // A node that states nothing hashes as it did before nodes had this field.
    if node.stated_look != StatedLook::default() {
        feed_str(&mut h, "stated_look");
        feed_str(&mut h, &format!("{:?}", node.stated_look));
    }
    feed_f32(&mut h, node.corner_smoothing);

    feed_u64(&mut h, node.fills.len() as u64);
    for fill in &node.fills {
        feed_paint_structure(&mut h, fill, true);
    }
    feed_u64(&mut h, node.strokes.len() as u64);
    for stroke in &node.strokes {
        feed_stroke(&mut h, stroke);
    }
    match node.stroke_weights {
        Some(sw) => {
            feed_bool(&mut h, true);
            feed_stroke_weights(&mut h, sw);
        }
        None => feed_bool(&mut h, false),
    }
    feed_u64(&mut h, node.effects.len() as u64);
    for effect in &node.effects {
        feed_effect(&mut h, effect);
    }

    match &node.auto_layout {
        Some(al) => {
            feed_bool(&mut h, true);
            feed_auto_layout(&mut h, al);
        }
        None => feed_bool(&mut h, false),
    }
    feed_str(&mut h, &format!("{:?}", node.layout_sizing_h));
    feed_str(&mut h, &format!("{:?}", node.layout_sizing_v));
    feed_f32(&mut h, node.layout_grow);
    feed_opt_str(&mut h, node.align_self.map(|a| format!("{a:?}")).as_deref());
    feed_bool(&mut h, node.layout_positioning_absolute);
    feed_opt_f32(&mut h, node.min_width);
    feed_opt_f32(&mut h, node.max_width);
    feed_opt_f32(&mut h, node.min_height);
    feed_opt_f32(&mut h, node.max_height);
    if !node.proportions.is_default() {
        feed_str(&mut h, &format!("{:?}", node.proportions));
    }
    feed_opt_str(
        &mut h,
        node.grid_placement.map(|g| format!("{g:?}")).as_deref(),
    );

    match &node.text {
        Some(text) => {
            feed_bool(&mut h, true);
            feed_text_structure(&mut h, text);
        }
        None => feed_bool(&mut h, false),
    }
    match &node.vector {
        Some(vec_data) => {
            feed_bool(&mut h, true);
            feed_opt_str(&mut h, vec_data.winding_rule.as_deref());
            feed_u64(&mut h, vec_data.path_commands.len() as u64);
            for cmd in &vec_data.path_commands {
                feed_str(&mut h, cmd);
            }
            feed_u64(&mut h, vec_data.outline.len() as u64);
            for path in &vec_data.outline {
                feed_str(&mut h, path);
            }
            feed_u64(&mut h, vec_data.vertex_styles.len() as u64);
            for style in &vec_data.vertex_styles {
                feed_str(&mut h, &format!("{style:?}"));
            }
            feed_u64(&mut h, vec_data.fill_geometry_blobs.len() as u64);
            for &b in &vec_data.fill_geometry_blobs {
                feed_u32(&mut h, b);
            }
            feed_u64(&mut h, vec_data.stroke_geometry_blobs.len() as u64);
            for &b in &vec_data.stroke_geometry_blobs {
                feed_u32(&mut h, b);
            }
        }
        None => feed_bool(&mut h, false),
    }
    feed_opt_str(&mut h, node.boolean_op.map(|b| format!("{b:?}")).as_deref());
    match node.ellipse_arc {
        Some(arc) => {
            feed_bool(&mut h, true);
            feed_f32(&mut h, arc.start_angle);
            feed_f32(&mut h, arc.end_angle);
            feed_f32(&mut h, arc.inner_radius);
        }
        None => feed_bool(&mut h, false),
    }
    match node.polygon_sides {
        Some(sides) => {
            feed_bool(&mut h, true);
            feed_u32(&mut h, sides);
        }
        None => feed_bool(&mut h, false),
    }
    feed_opt_f32(&mut h, node.star_inner_radius);

    feed_u64(&mut h, node.variable_bindings.fields.len() as u64);
    for (k, v) in &node.variable_bindings.fields {
        feed_str(&mut h, k);
        feed_str(&mut h, v);
    }
    feed_u64(&mut h, node.style_refs.len() as u64);
    for (k, v) in &node.style_refs {
        feed_str(&mut h, k);
        feed_str(&mut h, v);
    }
    feed_u64(&mut h, node.pinned_modes.len() as u64);
    for (k, v) in &node.pinned_modes {
        feed_str(&mut h, k);
        feed_str(&mut h, v);
    }
    feed_u64(&mut h, node.component_prop_refs.len() as u64);
    for (k, v) in &node.component_prop_refs {
        feed_str(&mut h, k);
        feed_str(&mut h, v);
    }

    feed_u64(&mut h, child_hashes.len() as u64);
    for ch in child_hashes {
        feed_str(&mut h, ch);
    }

    hex::encode(h.finalize())
}
