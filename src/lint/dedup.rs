use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ir::{
    AkDesignDocument, AutoLayout, ColorRgba, CornerRadii, Effect, EffectKind, GridTrack,
    ImageFilters, InstanceOverride, LetterSpacing, LineHeight, LintIssue, LintSeverity, NodeId,
    NodeKind, NodeRecord, OccurrenceId, OverrideValue, Paint, PaintKind, ProjectSourceIndex,
    ResolvedView, Stroke, StrokeWeights, TextData, TextStyle, Transform2D, normalize_f32,
};
use crate::limits::MAX_NODES;
use crate::lint::rules::{
    LintConfig, RULE_NO_DUPLICATE_SUBTREE, RULE_PREFER_EXISTING_COMPONENT, make_issue,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OverrideEligibility {
    Eligible { overrides: Vec<InstanceOverride> },
    Ineligible { reason: String },
}

struct ArenaNode<'a> {
    node: &'a NodeRecord,
    occ_id: Option<&'a OccurrenceId>,
    children: Vec<usize>,
    subtree_size: usize,
    merkle_hash: String,
    skeleton_hash: String,
}

struct SubtreeArena<'a> {
    nodes: Vec<ArenaNode<'a>>,
}

impl<'a> SubtreeArena<'a> {
    fn from_doc_root(doc: &'a AkDesignDocument, root_id: &'a NodeId) -> Option<Self> {
        let mut arena = Self { nodes: Vec::new() };
        let mut visiting = BTreeSet::new();
        arena.build_from_doc(doc, root_id, &mut visiting, MAX_NODES)?;
        Some(arena)
    }

    fn build_from_doc(
        &mut self,
        doc: &'a AkDesignDocument,
        node_id: &'a NodeId,
        visiting: &mut BTreeSet<&'a NodeId>,
        budget: usize,
    ) -> Option<usize> {
        if self.nodes.len() >= budget || !visiting.insert(node_id) {
            return None;
        }
        let node = doc.nodes.get(node_id)?;
        let idx = self.nodes.len();
        self.nodes.push(ArenaNode {
            node,
            occ_id: None,
            children: Vec::new(),
            subtree_size: 1,
            merkle_hash: String::new(),
            skeleton_hash: String::new(),
        });

        let mut child_indices = Vec::with_capacity(node.children.len());
        for child_id in &node.children {
            if let Some(child_idx) = self.build_from_doc(doc, child_id, visiting, budget) {
                child_indices.push(child_idx);
            }
        }
        visiting.remove(node_id);

        let child_merkle: Vec<&str> = child_indices
            .iter()
            .map(|&i| self.nodes[i].merkle_hash.as_str())
            .collect();
        let child_skel: Vec<&str> = child_indices
            .iter()
            .map(|&i| self.nodes[i].skeleton_hash.as_str())
            .collect();
        let size = 1 + child_indices
            .iter()
            .map(|&i| self.nodes[i].subtree_size)
            .sum::<usize>();

        let merkle_hash = hash_node_merkle(node, &child_merkle);
        let skeleton_hash = hash_node_skeleton(node, &child_skel);
        let entry = &mut self.nodes[idx];
        entry.children = child_indices;
        entry.subtree_size = size;
        entry.merkle_hash = merkle_hash;
        entry.skeleton_hash = skeleton_hash;
        Some(idx)
    }

    fn from_resolved_root(resolved: &'a ResolvedView, root_occ: &'a OccurrenceId) -> Option<Self> {
        let mut arena = Self { nodes: Vec::new() };
        let mut visiting = BTreeSet::new();
        arena.build_from_resolved(resolved, root_occ, &mut visiting, MAX_NODES)?;
        Some(arena)
    }

    fn build_from_resolved(
        &mut self,
        resolved: &'a ResolvedView,
        occ_id: &'a OccurrenceId,
        visiting: &mut BTreeSet<&'a OccurrenceId>,
        budget: usize,
    ) -> Option<usize> {
        if self.nodes.len() >= budget || !visiting.insert(occ_id) {
            return None;
        }
        let inst = resolved.instances.get(occ_id)?;
        let node = &inst.effective_node;
        let idx = self.nodes.len();
        self.nodes.push(ArenaNode {
            node,
            occ_id: Some(occ_id),
            children: Vec::new(),
            subtree_size: 1,
            merkle_hash: String::new(),
            skeleton_hash: String::new(),
        });

        let mut child_indices = Vec::with_capacity(inst.children.len());
        for child_occ in &inst.children {
            if let Some(child_idx) = self.build_from_resolved(resolved, child_occ, visiting, budget)
            {
                child_indices.push(child_idx);
            }
        }
        visiting.remove(occ_id);

        let child_merkle: Vec<&str> = child_indices
            .iter()
            .map(|&i| self.nodes[i].merkle_hash.as_str())
            .collect();
        let child_skel: Vec<&str> = child_indices
            .iter()
            .map(|&i| self.nodes[i].skeleton_hash.as_str())
            .collect();
        let size = 1 + child_indices
            .iter()
            .map(|&i| self.nodes[i].subtree_size)
            .sum::<usize>();

        let merkle_hash = hash_node_merkle(node, &child_merkle);
        let skeleton_hash = hash_node_skeleton(node, &child_skel);
        let entry = &mut self.nodes[idx];
        entry.children = child_indices;
        entry.subtree_size = size;
        entry.merkle_hash = merkle_hash;
        entry.skeleton_hash = skeleton_hash;
        Some(idx)
    }

    fn collect_descendants(&self, root_idx: usize, out: &mut BTreeSet<OccurrenceId>) {
        let mut stack = vec![root_idx];
        while let Some(idx) = stack.pop() {
            let entry = &self.nodes[idx];
            if let Some(occ) = entry.occ_id {
                out.insert(occ.clone());
            }
            for &child in &entry.children {
                stack.push(child);
            }
        }
    }
}

fn feed_str(h: &mut Sha256, s: &str) {
    h.update((s.len() as u64).to_le_bytes());
    h.update(s.as_bytes());
}

fn feed_u32(h: &mut Sha256, v: u32) {
    h.update(v.to_le_bytes());
}

fn feed_u64(h: &mut Sha256, v: u64) {
    h.update(v.to_le_bytes());
}

fn feed_bool(h: &mut Sha256, v: bool) {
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

fn feed_opt_f32(h: &mut Sha256, v: Option<f32>) {
    match v {
        Some(x) => {
            feed_bool(h, true);
            feed_f32(h, x);
        }
        None => feed_bool(h, false),
    }
}

fn feed_opt_str(h: &mut Sha256, s: Option<&str>) {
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

fn feed_paint_structure(h: &mut Sha256, paint: &Paint, parameterize_solid: bool) {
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
        PaintKind::GradientLinear { stops, transform } => {
            feed_str(h, "GradientLinear");
            feed_bool(h, paint.visible);
            feed_f32(h, paint.opacity);
            feed_gradient(h, stops, *transform);
        }
        PaintKind::GradientRadial { stops, transform } => {
            feed_str(h, "GradientRadial");
            feed_bool(h, paint.visible);
            feed_f32(h, paint.opacity);
            feed_gradient(h, stops, *transform);
        }
        PaintKind::GradientAngular { stops, transform } => {
            feed_str(h, "GradientAngular");
            feed_bool(h, paint.visible);
            feed_f32(h, paint.opacity);
            feed_gradient(h, stops, *transform);
        }
        PaintKind::GradientDiamond { stops, transform } => {
            feed_str(h, "GradientDiamond");
            feed_bool(h, paint.visible);
            feed_f32(h, paint.opacity);
            feed_gradient(h, stops, *transform);
        }
        PaintKind::Image {
            asset_hash,
            scale_mode,
            image_transform,
            scaling_factor,
            filters,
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
        }
        PaintKind::Pattern { raw } => {
            feed_str(h, "Pattern");
            feed_bool(h, paint.visible);
            feed_f32(h, paint.opacity);
            feed_str(h, &raw.to_string());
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
            feed_str(h, &raw.to_string());
        }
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
            feed_str(h, &raw.to_string());
        }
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
    feed_str(h, &format!("{:?}", text.list_style));
    match text.max_lines {
        Some(m) => {
            feed_bool(h, true);
            feed_u32(h, m);
        }
        None => feed_bool(h, false),
    }
}

fn merkle_kind_tag(kind: NodeKind) -> NodeKind {
    // Allow a Component template and a hand-rolled Frame clone to hash identically.
    if kind == NodeKind::Component {
        NodeKind::Frame
    } else {
        kind
    }
}

fn hash_node_skeleton(node: &NodeRecord, child_hashes: &[&str]) -> String {
    let mut h = Sha256::new();
    feed_str(&mut h, "skel:v1");
    feed_str(&mut h, &format!("{:?}", merkle_kind_tag(node.kind)));
    feed_u64(&mut h, child_hashes.len() as u64);
    for ch in child_hashes {
        feed_str(&mut h, ch);
    }
    hex::encode(h.finalize())
}

fn hash_node_merkle(node: &NodeRecord, child_hashes: &[&str]) -> String {
    let mut h = Sha256::new();
    feed_str(&mut h, "merkle:v1");
    feed_str(&mut h, &format!("{:?}", merkle_kind_tag(node.kind)));
    feed_f32(&mut h, node.opacity);
    feed_str(&mut h, &format!("{:?}", node.blend_mode));
    feed_bool(&mut h, node.clips_content);
    feed_bool(&mut h, node.is_mask);
    feed_opt_str(&mut h, node.mask_kind.map(|m| format!("{m:?}")).as_deref());
    feed_f32(&mut h, node.rotation);
    feed_bool(&mut h, node.flip_x);
    feed_bool(&mut h, node.flip_y);
    feed_str(&mut h, &format!("{:?}", node.constraints));
    feed_corner_radii(&mut h, node.corner_radii);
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

    feed_u64(&mut h, child_hashes.len() as u64);
    for ch in child_hashes {
        feed_str(&mut h, ch);
    }

    hex::encode(h.finalize())
}

pub fn compute_subtree_merkle_hash(doc: &AkDesignDocument, root_id: &NodeId) -> Option<String> {
    let arena = SubtreeArena::from_doc_root(doc, root_id)?;
    arena.nodes.first().map(|n| n.merkle_hash.clone())
}

fn fills_are_compatible_solid_override(tmpl: &[Paint], cand: &[Paint]) -> Result<(), String> {
    if tmpl.len() != cand.len() {
        return Err(format!(
            "fill count differs ({} vs {})",
            tmpl.len(),
            cand.len()
        ));
    }
    for (idx, (tp, cp)) in tmpl.iter().zip(cand.iter()).enumerate() {
        if tp == cp {
            continue;
        }
        if tp.blend_mode != cp.blend_mode {
            return Err(format!(
                "fill[{idx}] blend_mode differs ({:?} vs {:?})",
                tp.blend_mode, cp.blend_mode
            ));
        }
        match (&tp.kind, &cp.kind) {
            (PaintKind::Solid { .. }, PaintKind::Solid { .. }) => {}
            _ => {
                return Err(format!(
                    "fill[{idx}] has non-solid or incompatible gradient/media structure"
                ));
            }
        }
    }
    Ok(())
}

fn check_text_override(
    tmpl: Option<&TextData>,
    cand: Option<&TextData>,
    target_path: &str,
    overrides: &mut Vec<InstanceOverride>,
) -> Result<(), String> {
    match (tmpl, cand) {
        (None, None) => Ok(()),
        (Some(t), Some(c)) => {
            if t.default_style != c.default_style {
                return Err("typography default_style differs".to_owned());
            }
            if t.runs != c.runs {
                return Err("text runs styling differs".to_owned());
            }
            if t.align != c.align
                || t.align_vertical != c.align_vertical
                || t.auto_resize != c.auto_resize
                || (t.paragraph_spacing - c.paragraph_spacing).abs() > 1e-4
                || (t.paragraph_indent - c.paragraph_indent).abs() > 1e-4
                || t.list_style != c.list_style
                || t.max_lines != c.max_lines
            {
                return Err("text layout/formatting differs".to_owned());
            }
            if t.content != c.content {
                overrides.push(InstanceOverride {
                    target_path: target_path.to_owned(),
                    value: OverrideValue::Text(c.content.clone()),
                });
            }
            Ok(())
        }
        _ => Err("text presence differs".to_owned()),
    }
}

fn f32_eq(a: f32, b: f32) -> bool {
    if a.is_nan() && b.is_nan() {
        return true;
    }
    (a - b).abs() <= 1e-4
}

fn child_path_segment(tmpl: &NodeRecord, idx: usize) -> String {
    if let Some(sid) = &tmpl.source_id {
        sid.as_str().to_owned()
    } else if !tmpl.name.is_empty() {
        tmpl.name.clone()
    } else {
        idx.to_string()
    }
}

fn check_arena_pair(
    tmpl_arena: &SubtreeArena<'_>,
    tmpl_idx: usize,
    cand_arena: &SubtreeArena<'_>,
    cand_idx: usize,
    path: &str,
    overrides: &mut Vec<InstanceOverride>,
) -> Result<(), String> {
    let t_entry = &tmpl_arena.nodes[tmpl_idx];
    let c_entry = &cand_arena.nodes[cand_idx];
    let t = t_entry.node;
    let c = c_entry.node;
    let loc = if path.is_empty() { "root" } else { path };

    if merkle_kind_tag(t.kind) != merkle_kind_tag(c.kind) {
        return Err(format!(
            "{loc}: node kind differs ({:?} vs {:?})",
            t.kind, c.kind
        ));
    }
    if t_entry.children.len() != c_entry.children.len() {
        return Err(format!(
            "{loc}: child count differs ({} vs {})",
            t_entry.children.len(),
            c_entry.children.len()
        ));
    }
    if t.blend_mode != c.blend_mode {
        return Err(format!(
            "{loc}: blend_mode differs ({:?} vs {:?})",
            t.blend_mode, c.blend_mode
        ));
    }
    if !f32_eq(t.opacity, c.opacity) {
        return Err(format!(
            "{loc}: opacity differs ({} vs {})",
            t.opacity, c.opacity
        ));
    }
    if t.clips_content != c.clips_content
        || t.is_mask != c.is_mask
        || t.mask_kind != c.mask_kind
        || !f32_eq(t.rotation, c.rotation)
        || t.flip_x != c.flip_x
        || t.flip_y != c.flip_y
    {
        return Err(format!("{loc}: transform/mask/clip property differs"));
    }
    if t.constraints != c.constraints
        || t.auto_layout != c.auto_layout
        || t.layout_sizing_h != c.layout_sizing_h
        || t.layout_sizing_v != c.layout_sizing_v
        || !f32_eq(t.layout_grow, c.layout_grow)
        || t.align_self != c.align_self
        || t.layout_positioning_absolute != c.layout_positioning_absolute
        || t.min_width != c.min_width
        || t.max_width != c.max_width
        || t.min_height != c.min_height
        || t.max_height != c.max_height
        || t.grid_placement != c.grid_placement
    {
        return Err(format!("{loc}: layout property differs"));
    }
    if t.corner_radii != c.corner_radii || !f32_eq(t.corner_smoothing, c.corner_smoothing) {
        return Err(format!("{loc}: corner_radii/smoothing differs"));
    }
    if t.strokes != c.strokes || t.stroke_weights != c.stroke_weights {
        return Err(format!("{loc}: strokes differ"));
    }
    if t.effects != c.effects {
        return Err(format!("{loc}: effects differ"));
    }
    if t.vector != c.vector
        || t.boolean_op != c.boolean_op
        || t.ellipse_arc != c.ellipse_arc
        || t.polygon_sides != c.polygon_sides
        || t.star_inner_radius != c.star_inner_radius
    {
        return Err(format!("{loc}: geometry property differs"));
    }
    if t.variable_bindings != c.variable_bindings
        || t.style_refs != c.style_refs
        || t.pinned_modes != c.pinned_modes
    {
        return Err(format!("{loc}: token/style bindings differ"));
    }

    if t.fills != c.fills {
        if let Err(reason) = fills_are_compatible_solid_override(&t.fills, &c.fills) {
            return Err(format!("{loc}: {reason}"));
        }
        overrides.push(InstanceOverride {
            target_path: path.to_owned(),
            value: OverrideValue::Fills(c.fills.clone()),
        });
    }

    if let Err(reason) = check_text_override(t.text.as_ref(), c.text.as_ref(), path, overrides) {
        return Err(format!("{loc}: {reason}"));
    }

    if t.visible != c.visible {
        overrides.push(InstanceOverride {
            target_path: path.to_owned(),
            value: OverrideValue::Visible(c.visible),
        });
    }

    if t.icon_name != c.icon_name {
        match &c.icon_name {
            Some(icon) if t.kind == NodeKind::Icon || t.icon_name.is_some() => {
                overrides.push(InstanceOverride {
                    target_path: path.to_owned(),
                    value: OverrideValue::Icon(icon.clone()),
                });
            }
            _ => return Err(format!("{loc}: incompatible icon_name difference")),
        }
    }

    if t.image_asset != c.image_asset {
        match &c.image_asset {
            Some(asset) if t.kind == NodeKind::Image || t.image_asset.is_some() => {
                overrides.push(InstanceOverride {
                    target_path: path.to_owned(),
                    value: OverrideValue::ImageAsset(asset.clone()),
                });
            }
            _ => return Err(format!("{loc}: incompatible image_asset difference")),
        }
    }

    for (child_pos, (&t_child, &c_child)) in t_entry
        .children
        .iter()
        .zip(c_entry.children.iter())
        .enumerate()
    {
        let seg = child_path_segment(tmpl_arena.nodes[t_child].node, child_pos);
        let child_path = if path.is_empty() {
            seg
        } else {
            format!("{path}/{seg}")
        };
        check_arena_pair(
            tmpl_arena,
            t_child,
            cand_arena,
            c_child,
            &child_path,
            overrides,
        )?;
    }

    Ok(())
}

fn check_arena_eligibility(
    tmpl_arena: &SubtreeArena<'_>,
    tmpl_root: usize,
    cand_arena: &SubtreeArena<'_>,
    cand_root: usize,
) -> OverrideEligibility {
    let mut overrides = Vec::new();
    match check_arena_pair(
        tmpl_arena,
        tmpl_root,
        cand_arena,
        cand_root,
        "",
        &mut overrides,
    ) {
        Ok(()) => OverrideEligibility::Eligible { overrides },
        Err(reason) => OverrideEligibility::Ineligible { reason },
    }
}

pub fn check_override_eligibility(
    doc: &AkDesignDocument,
    template_id: &NodeId,
    resolved: &ResolvedView,
    candidate_occ: &OccurrenceId,
) -> OverrideEligibility {
    let Some(tmpl_arena) = SubtreeArena::from_doc_root(doc, template_id) else {
        return OverrideEligibility::Ineligible {
            reason: format!("template `{template_id}` not found in document"),
        };
    };
    let Some(cand_arena) = SubtreeArena::from_resolved_root(resolved, candidate_occ) else {
        return OverrideEligibility::Ineligible {
            reason: format!("candidate `{candidate_occ}` not found in resolved view"),
        };
    };
    check_arena_eligibility(&tmpl_arena, 0, &cand_arena, 0)
}

pub fn is_valid_kebab_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_lowercase() {
        return false;
    }
    let mut prev_hyphen = false;
    for &b in &bytes[1..] {
        if b == b'-' {
            if prev_hyphen {
                return false;
            }
            prev_hyphen = true;
        } else if b.is_ascii_lowercase() || b.is_ascii_digit() {
            prev_hyphen = false;
        } else {
            return false;
        }
    }
    !prev_hyphen
}

pub fn to_kebab_case(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut prev_hyphen = false;

    for (i, &ch) in chars.iter().enumerate() {
        if ch.is_ascii_alphanumeric() {
            let is_upper = ch.is_ascii_uppercase();
            let prev_is_lower_or_digit =
                i > 0 && (chars[i - 1].is_ascii_lowercase() || chars[i - 1].is_ascii_digit());
            let next_is_lower = chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
            let prev_is_upper = i > 0 && chars[i - 1].is_ascii_uppercase();

            if is_upper
                && !out.is_empty()
                && !prev_hyphen
                && (prev_is_lower_or_digit || (prev_is_upper && next_is_lower))
            {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
            prev_hyphen = false;
        } else if !out.is_empty() && !prev_hyphen {
            out.push('-');
            prev_hyphen = true;
        }
    }

    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "extracted-component".to_owned()
    } else if !out.as_bytes()[0].is_ascii_lowercase() {
        format!("component-{out}")
    } else {
        out
    }
}

fn component_qualified_name(
    comp_id: &NodeId,
    comp_node: &NodeRecord,
    source_index: Option<&ProjectSourceIndex>,
) -> String {
    let comp_name = if comp_node.name.trim().is_empty() {
        comp_id.as_str()
    } else {
        comp_node.name.trim()
    };
    let raw_module = source_index
        .and_then(|idx| {
            idx.component_files
                .get(comp_name)
                .or_else(|| idx.component_files.get(comp_id.as_str()))
                .map(String::as_str)
                .or_else(|| idx.node_to_file.get(comp_id).map(|s| s.file.as_str()))
        })
        .unwrap_or("components");
    let without_prefix = raw_module.strip_prefix("./").unwrap_or(raw_module);
    let cleaned = without_prefix
        .strip_suffix(".akdesign")
        .unwrap_or(without_prefix);
    let module = if cleaned.is_empty() {
        "components"
    } else {
        cleaned
    };
    format!("{module}::{comp_name}")
}

fn candidate_file_key<'a>(
    source_id: &NodeId,
    doc: &'a AkDesignDocument,
    source_index: Option<&'a ProjectSourceIndex>,
) -> &'a str {
    if let Some(span) = source_index.and_then(|idx| idx.node_to_file.get(source_id)) {
        return span.file.as_str();
    }
    if let Some(span) = doc
        .provenance
        .as_ref()
        .and_then(|prov| prov.node_sources.get(source_id))
    {
        return span.file.as_str();
    }
    "<single-file>"
}

struct CandidateRoot<'a> {
    arena: SubtreeArena<'a>,
    occ_id: &'a OccurrenceId,
    source_id: &'a NodeId,
    node_count: usize,
    merkle_hash: String,
    skeleton_hash: String,
    file_key: &'a str,
}

fn collect_non_instance_roots<'a>(resolved: &'a ResolvedView) -> Vec<&'a OccurrenceId> {
    let mut is_excluded_by_ancestor: BTreeSet<&'a OccurrenceId> = BTreeSet::new();
    let mut roots = Vec::new();
    for (occ_id, inst) in &resolved.instances {
        let is_top_level = match &inst.parent {
            None => true,
            Some(parent_occ) => !resolved.instances.contains_key(parent_occ),
        };
        if is_top_level {
            roots.push(occ_id);
        }
    }
    roots.sort();

    let mut candidate_occs = Vec::new();
    for root in roots {
        let mut stack = vec![(root, false)];
        let mut visited = BTreeSet::new();
        while let Some((occ_id, inside_excluded)) = stack.pop() {
            if !visited.insert(occ_id) {
                continue;
            }
            let Some(inst) = resolved.instances.get(occ_id) else {
                continue;
            };
            let kind = inst.effective_node.kind;
            // Never treat Instance or Component definition internals as hand-rolled candidates.
            let exclude_here = inside_excluded
                || matches!(
                    kind,
                    NodeKind::Instance | NodeKind::Component | NodeKind::ComponentSet
                );
            if exclude_here {
                is_excluded_by_ancestor.insert(occ_id);
            } else if !matches!(kind, NodeKind::Document | NodeKind::Canvas) {
                candidate_occs.push(occ_id);
            }
            for child in inst.children.iter().rev() {
                stack.push((child, exclude_here));
            }
        }
    }

    candidate_occs.sort();
    candidate_occs.retain(|occ| !is_excluded_by_ancestor.contains(occ));
    candidate_occs
}

pub fn lint_duplicates(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    config: &LintConfig,
) -> Vec<LintIssue> {
    let run_prefer = config.is_rule_enabled(RULE_PREFER_EXISTING_COMPONENT);
    let run_dup = config.is_rule_enabled(RULE_NO_DUPLICATE_SUBTREE);
    if !run_prefer && !run_dup {
        return Vec::new();
    }

    let min_nodes = config.min_duplicate_nodes.max(1);
    let mut issues = Vec::new();

    let mut components: Vec<(&NodeId, SubtreeArena<'_>)> = Vec::new();
    for (node_id, node) in &doc.nodes {
        if node.kind == NodeKind::Component
            && let Some(arena) = SubtreeArena::from_doc_root(doc, node_id)
            && arena.nodes[0].subtree_size >= min_nodes
        {
            components.push((node_id, arena));
        }
    }
    components.sort_by(|a, b| {
        b.1.nodes[0]
            .subtree_size
            .cmp(&a.1.nodes[0].subtree_size)
            .then_with(|| a.0.cmp(b.0))
    });

    let mut comp_by_merkle: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut comp_by_skeleton: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, (_, arena)) in components.iter().enumerate() {
        comp_by_merkle
            .entry(arena.nodes[0].merkle_hash.clone())
            .or_default()
            .push(idx);
        comp_by_skeleton
            .entry(arena.nodes[0].skeleton_hash.clone())
            .or_default()
            .push(idx);
    }

    let candidate_occs = collect_non_instance_roots(resolved);
    let mut candidates: Vec<CandidateRoot<'_>> = Vec::new();
    for occ_id in candidate_occs {
        let Some(inst) = resolved.instances.get(occ_id) else {
            continue;
        };
        let Some(arena) = SubtreeArena::from_resolved_root(resolved, occ_id) else {
            continue;
        };
        let root_node = &arena.nodes[0];
        if root_node.subtree_size < min_nodes {
            continue;
        }
        candidates.push(CandidateRoot {
            merkle_hash: root_node.merkle_hash.clone(),
            skeleton_hash: root_node.skeleton_hash.clone(),
            node_count: root_node.subtree_size,
            file_key: candidate_file_key(&inst.source_node_id, doc, source_index),
            occ_id,
            source_id: &inst.source_node_id,
            arena,
        });
    }
    candidates.sort_by(|a, b| {
        b.node_count
            .cmp(&a.node_count)
            .then_with(|| a.occ_id.cmp(b.occ_id))
    });

    let mut covered: BTreeSet<OccurrenceId> = BTreeSet::new();

    if run_prefer && !components.is_empty() {
        for cand in &candidates {
            if covered.contains(cand.occ_id) {
                continue;
            }
            let mut matched_eligible = false;
            if let Some(comp_indices) = comp_by_merkle.get(&cand.merkle_hash) {
                let mut first_ineligible: Option<(String, String)> = None;
                for &comp_idx in comp_indices {
                    let (comp_id, comp_arena) = &components[comp_idx];
                    let qualified =
                        component_qualified_name(comp_id, comp_arena.nodes[0].node, source_index);
                    match check_arena_eligibility(comp_arena, 0, &cand.arena, 0) {
                        OverrideEligibility::Eligible { overrides } => {
                            let ov_note = if overrides.is_empty() {
                                String::new()
                            } else {
                                format!(" with {} override(s)", overrides.len())
                            };
                            issues.push(make_issue(
                                RULE_PREFER_EXISTING_COMPONENT,
                                LintSeverity::Error,
                                Some(cand.source_id),
                                doc,
                                source_index,
                                format!(
                                    "Subtree `{}` ({} nodes) duplicates existing component `{qualified}`",
                                    cand.arena.nodes[0].node.name, cand.node_count
                                ),
                                Some(format!(
                                    "Replace with `instance` of `{qualified}`{ov_note}"
                                )),
                            ));
                            cand.arena.collect_descendants(0, &mut covered);
                            matched_eligible = true;
                            break;
                        }
                        OverrideEligibility::Ineligible { reason } => {
                            if first_ineligible.is_none() {
                                first_ineligible = Some((qualified, reason));
                            }
                        }
                    }
                }
                if !matched_eligible && let Some((qualified, reason)) = first_ineligible {
                    issues.push(make_issue(
                        RULE_PREFER_EXISTING_COMPONENT,
                        LintSeverity::Info,
                        Some(cand.source_id),
                        doc,
                        source_index,
                        format!(
                            "Subtree `{}` has similar structure to `{qualified}` but cannot be replaced with an instance ({reason})",
                            cand.arena.nodes[0].node.name
                        ),
                        Some("Refactor shared parts manually or extend the component contract".to_owned()),
                    ));
                }
            }

            if !matched_eligible
                && !covered.contains(cand.occ_id)
                && !comp_by_merkle.contains_key(&cand.merkle_hash)
                && let Some(comp_indices) = comp_by_skeleton.get(&cand.skeleton_hash)
                && let Some(&comp_idx) = comp_indices.first()
            {
                let (comp_id, comp_arena) = &components[comp_idx];
                let qualified =
                    component_qualified_name(comp_id, comp_arena.nodes[0].node, source_index);
                if let OverrideEligibility::Ineligible { reason } =
                    check_arena_eligibility(comp_arena, 0, &cand.arena, 0)
                {
                    issues.push(make_issue(
                        RULE_PREFER_EXISTING_COMPONENT,
                        LintSeverity::Info,
                        Some(cand.source_id),
                        doc,
                        source_index,
                        format!(
                            "Subtree `{}` matches the skeleton of `{qualified}` but has non-overridable differences ({reason})",
                            cand.arena.nodes[0].node.name
                        ),
                        Some("Review whether shared styling can be aligned manually".to_owned()),
                    ));
                }
            }
        }
    }

    if run_dup {
        let mut by_merkle: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (idx, cand) in candidates.iter().enumerate() {
            if !covered.contains(cand.occ_id) {
                by_merkle
                    .entry(cand.merkle_hash.as_str())
                    .or_default()
                    .push(idx);
            }
        }

        let mut groups: Vec<(&str, Vec<usize>)> = by_merkle.into_iter().collect();
        groups.sort_by(|a, b| {
            let size_a = candidates[a.1[0]].node_count;
            let size_b = candidates[b.1[0]].node_count;
            size_b.cmp(&size_a).then_with(|| a.0.cmp(b.0))
        });

        for (_, member_indices) in groups {
            let active: Vec<usize> = member_indices
                .into_iter()
                .filter(|&i| !covered.contains(candidates[i].occ_id))
                .collect();
            if active.len() < 2 {
                continue;
            }
            let distinct_files: BTreeSet<&str> =
                active.iter().map(|&i| candidates[i].file_key).collect();
            let is_cross_file = distinct_files.len() >= 2;
            let is_intra_clone = active.len() >= 3;
            if !is_cross_file && !is_intra_clone {
                continue;
            }

            let tmpl = &candidates[active[0]];
            let mut ineligibility: Option<String> = None;
            for &member_idx in &active[1..] {
                let member = &candidates[member_idx];
                if let OverrideEligibility::Ineligible { reason } =
                    check_arena_eligibility(&tmpl.arena, 0, &member.arena, 0)
                {
                    ineligibility = Some(reason);
                    break;
                }
            }

            let scope_label = if is_cross_file {
                format!("across {} files", distinct_files.len())
            } else {
                "in the same file".to_owned()
            };
            let raw_name = if tmpl.arena.nodes[0].node.name.trim().is_empty() {
                tmpl.source_id.as_str()
            } else {
                tmpl.arena.nodes[0].node.name.trim()
            };
            let kebab = to_kebab_case(raw_name);
            debug_assert!(is_valid_kebab_name(&kebab));

            let (severity, fix_hint) = match ineligibility {
                None => (
                    LintSeverity::Error,
                    format!(
                        "akort-design extract {} --to components/{kebab}.akdesign",
                        tmpl.source_id.as_str()
                    ),
                ),
                Some(reason) => (
                    LintSeverity::Info,
                    format!(
                        "Refactor duplicated subtrees manually (not override-eligible: {reason})"
                    ),
                ),
            };

            issues.push(make_issue(
                RULE_NO_DUPLICATE_SUBTREE,
                severity,
                Some(tmpl.source_id),
                doc,
                source_index,
                format!(
                    "Duplicate {}-node subtree `{}` appears {} times {scope_label}",
                    tmpl.node_count,
                    tmpl.arena.nodes[0].node.name,
                    active.len()
                ),
                Some(fix_hint),
            ));

            for &member_idx in &active {
                candidates[member_idx]
                    .arena
                    .collect_descendants(0, &mut covered);
            }
        }
    }

    issues
}
