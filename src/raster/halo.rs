use std::collections::BTreeSet;

use crate::ir::{
    AkDesignDocument, BlendMode, BlurKernel, EffectKind, GlassEffect, MaskKind, NodeId, NodeKind,
    OccurrenceId, ProgressiveBlur, ResolvedView, Transform2D,
};
use crate::kiwi::schema_table::{
    KiwiSchema, decode_binary_schema_with_limits, try_default_fig_schema,
};
use crate::layout::{resolve_node_world_transform, resolve_occurrence, resolve_root_occurrence};
use crate::limits::{DesignLimits, RequestMemoryBudget};

use super::effects::{layer_blur_px, progressive_max_reach_px};
use super::exact::glass::GlassParams;
use super::is_active_sibling_mask;
use super::transforms::lookup_layout_box;

const MAX_HALO_WALK_DEPTH: usize = 512;
fn shadow_reach_2x(blur: u32, offset_y: f32, spread: f32, eff_scale: f32) -> f64 {
    let s = f64::from(eff_scale);
    let off = if offset_y.is_finite() {
        (f64::from(offset_y) * s).abs()
    } else {
        0.0
    };
    let spr = if spread.is_finite() {
        (f64::from(spread) * s).abs()
    } else {
        0.0
    };
    f64::from(blur) + off + spr
}

struct HaloWalker<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    eff_scale: f32,
    kernel: BlurKernel,
    visiting: BTreeSet<OccurrenceId>,
    max_reach_2x: f64,
    wire_schema: Option<Option<KiwiSchema>>,
}

impl<'a> HaloWalker<'a> {
    fn new(
        doc: &'a AkDesignDocument,
        resolved: &'a ResolvedView,
        (eff_scale, kernel): (f32, BlurKernel),
    ) -> Self {
        Self {
            doc,
            resolved,
            eff_scale,
            kernel,
            visiting: BTreeSet::new(),
            max_reach_2x: 0.0,
            wire_schema: None,
        }
    }

    fn blur_2x(&self, radius: f32) -> u32 {
        layer_blur_px(self.kernel, radius, self.eff_scale)
    }

    fn walk_children(
        &mut self,
        ordered: &[(OccurrenceId, NodeId)],
        parent_ts: Transform2D,
        parent_origin: Option<(f32, f32)>,
        mut canvas_reach_2x: f64,
        in_layer_blur: bool,
        depth: usize,
    ) -> f64 {
        let mut produced_reach_2x: f64 = 0.0;
        let mut idx = 0;
        while idx < ordered.len() {
            let (ref child_occ, ref child_src) = ordered[idx];
            let Some(child_resolved) =
                resolve_occurrence(self.doc, self.resolved, child_occ, child_src)
            else {
                idx += 1;
                continue;
            };
            let child_node = child_resolved.node.as_ref();
            if !child_node.visible {
                idx += 1;
                continue;
            }
            if is_active_sibling_mask(child_node) {
                let mask_kind = child_node.mask_kind.unwrap_or(MaskKind::Alpha);
                let mask_reach_2x = if mask_kind == MaskKind::Vector {
                    0.0
                } else {
                    self.walk_node(
                        child_occ,
                        child_src,
                        parent_ts,
                        parent_origin,
                        None,
                        canvas_reach_2x,
                        in_layer_blur,
                        depth,
                    )
                };
                let mut group_canvas_reach_2x = canvas_reach_2x;
                let mut group_produced_2x: f64 = mask_reach_2x;
                idx += 1;
                while idx < ordered.len() {
                    let (ref next_occ, ref next_src) = ordered[idx];
                    let next_is_mask =
                        resolve_occurrence(self.doc, self.resolved, next_occ, next_src)
                            .is_some_and(|o| is_active_sibling_mask(&o.node));
                    if next_is_mask {
                        break;
                    }
                    let next_out = self.walk_node(
                        next_occ,
                        next_src,
                        parent_ts,
                        parent_origin,
                        None,
                        group_canvas_reach_2x,
                        in_layer_blur,
                        depth,
                    );
                    group_canvas_reach_2x = group_canvas_reach_2x.max(next_out);
                    group_produced_2x = group_produced_2x.max(next_out);
                    idx += 1;
                }
                self.max_reach_2x = self.max_reach_2x.max(group_produced_2x);
                canvas_reach_2x = canvas_reach_2x.max(group_produced_2x);
                produced_reach_2x = produced_reach_2x.max(group_produced_2x);
                continue;
            }
            if child_node.opacity <= 0.0 {
                idx += 1;
                continue;
            }
            let child_out = self.walk_node(
                child_occ,
                child_src,
                parent_ts,
                parent_origin,
                None,
                canvas_reach_2x,
                in_layer_blur,
                depth,
            );
            canvas_reach_2x = canvas_reach_2x.max(child_out);
            produced_reach_2x = produced_reach_2x.max(child_out);
            idx += 1;
        }
        produced_reach_2x
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_node(
        &mut self,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        parent_ts: Transform2D,
        parent_origin: Option<(f32, f32)>,
        override_world_ts: Option<Transform2D>,
        canvas_reach_2x: f64,
        in_layer_blur: bool,
        depth: usize,
    ) -> f64 {
        if depth >= MAX_HALO_WALK_DEPTH || !self.visiting.insert(occ_id.clone()) {
            return 0.0;
        }
        let Some(resolved_occ) = resolve_occurrence(self.doc, self.resolved, occ_id, source_id)
        else {
            self.visiting.remove(occ_id);
            return 0.0;
        };
        let node = resolved_occ.node.as_ref();
        if !node.visible || node.opacity <= 0.0 {
            self.visiting.remove(occ_id);
            return 0.0;
        }
        let (world_ts, abs_origin) = resolve_node_world_transform(
            node,
            override_world_ts.or_else(|| self.resolved.world_transforms.get(occ_id).copied()),
            lookup_layout_box(self.resolved, occ_id, node),
            parent_ts,
            parent_origin,
        );

        let mut has_layer_blur = false;
        let mut own_layer_blur_2x: f64 = 0.0;
        let mut own_tex_2x: f64 = 0.0;
        let mut own_bg_blur_2x: f64 = 0.0;
        let mut own_glass_2x: f64 = 0.0;
        let mut own_shadow_2x: f64 = 0.0;
        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            match effect.kind {
                EffectKind::LayerBlur { radius } => {
                    if radius.is_finite() && radius > 0.0 {
                        has_layer_blur = true;
                    }
                    own_layer_blur_2x = own_layer_blur_2x.max(self.blur_2x(radius).into());
                }
                EffectKind::BackgroundBlur { radius } => {
                    own_bg_blur_2x += f64::from(self.blur_2x(radius));
                }
                EffectKind::DropShadow {
                    offset_y,
                    radius,
                    spread,
                    ..
                }
                | EffectKind::InnerShadow {
                    offset_y,
                    radius,
                    spread,
                    ..
                } => {
                    own_shadow_2x = own_shadow_2x.max(shadow_reach_2x(
                        self.blur_2x(radius),
                        offset_y,
                        spread,
                        self.eff_scale,
                    ));
                }
                EffectKind::Exotic { ref kind, ref raw } if kind == "GLASS" => {
                    if let Some(glass) = decode_glass_for_halo(self.doc, &mut self.wire_schema, raw)
                    {
                        let params = GlassParams {
                            size: [node.width, node.height],
                            corner_radii: [0.0; 4],
                            depth: glass.depth,
                            refraction: glass.refraction,
                            dispersion: glass.dispersion,
                            light: glass.light,
                            angle_deg: glass.angle_deg,
                            frost: glass.frost,
                            bevel: glass.bevel,
                            reflection: glass.reflection,
                        };
                        let vp = Transform2D {
                            m00: self.eff_scale,
                            m11: self.eff_scale,
                            ..Transform2D::identity()
                        };
                        own_glass_2x = own_glass_2x.max(
                            params.backdrop_reach_canvas_axes(self.eff_scale, vp, world_ts)[1],
                        );
                    }
                }
                EffectKind::Exotic { .. } => {
                    if let Some(pb) = ProgressiveBlur::of(&effect.kind) {
                        let max_r = pb.max_radius();
                        let reach =
                            f64::from(progressive_max_reach_px(self.kernel, max_r, self.eff_scale));
                        if pb.is_background {
                            own_bg_blur_2x += reach;
                        } else {
                            if max_r.is_finite() && max_r > 0.0 {
                                has_layer_blur = true;
                            }
                            own_layer_blur_2x = own_layer_blur_2x.max(reach);
                        }
                    } else {
                        let [tx, ty] =
                            crate::ir::active_texture_read_reach_xy(&effect.kind, world_ts);
                        let tex_reach = tx.max(ty);
                        if tex_reach > 0.0 {
                            has_layer_blur = true;
                            own_tex_2x += (tex_reach * f64::from(self.eff_scale)).ceil() + 2.0;
                        }
                    }
                }
            }
        }
        own_layer_blur_2x += own_tex_2x;
        // Redrawn glass reads from its own display list; only glass inside a blurred layer reads the band surface.
        if in_layer_blur || has_layer_blur {
            own_bg_blur_2x += own_glass_2x;
        }

        let bg_dep_2x = if own_bg_blur_2x > 0.0 {
            canvas_reach_2x + own_bg_blur_2x
        } else {
            0.0
        };
        let has_children = !resolved_occ.children.is_empty();
        let is_passthrough_branch = node.blend_mode == BlendMode::PassThrough
            && (has_layer_blur || (node.opacity - 1.0).abs() > 1e-4);
        let is_isolated_layer = !is_passthrough_branch
            && (has_layer_blur
                || (node.opacity - 1.0).abs() > 1e-4
                || match node.blend_mode {
                    BlendMode::PassThrough => false,
                    BlendMode::Normal => has_children,
                    _ => true,
                });
        let is_boolean_op = node.kind == NodeKind::BooleanOperation;
        let reverse = node
            .auto_layout
            .as_ref()
            .is_some_and(|al| al.reverse_z_index);

        let mut children = resolved_occ.children;
        let mut children_produced_2x: f64 = 0.0;
        if !is_boolean_op && !children.is_empty() {
            if reverse {
                children.reverse();
            }
            // Background blurs see through isolated layers as well.
            let child_canvas_in_2x = canvas_reach_2x.max(bg_dep_2x).max(own_shadow_2x);
            children_produced_2x = self.walk_children(
                &children,
                world_ts,
                Some(abs_origin),
                child_canvas_in_2x,
                in_layer_blur || has_layer_blur,
                depth + 1,
            );
        }

        let node_out_reach_2x = if is_isolated_layer {
            let layer_reach_2x = own_shadow_2x.max(children_produced_2x) + own_layer_blur_2x;
            bg_dep_2x.max(layer_reach_2x)
        } else {
            let content_produced_2x = bg_dep_2x.max(own_shadow_2x).max(children_produced_2x);
            content_produced_2x + own_layer_blur_2x
        };
        self.max_reach_2x = self.max_reach_2x.max(node_out_reach_2x);
        self.visiting.remove(occ_id);
        node_out_reach_2x
    }
}

fn decode_glass_for_halo(
    doc: &AkDesignDocument,
    wire_schema: &mut Option<Option<KiwiSchema>>,
    raw: &crate::ir::UnknownEffectRaw,
) -> Option<GlassEffect> {
    if let Some(glass) = GlassEffect::from_metadata(raw) {
        return Some(glass);
    }
    let blob = doc.preserved.as_deref().map(|p| &p.schema_blob);
    match blob.filter(|b| !b.is_empty()) {
        None => {
            let schema = try_default_fig_schema().ok()?;
            GlassEffect::from_raw(schema, raw).ok().flatten()
        }
        Some(blob) => {
            let schema = wire_schema.get_or_insert_with(|| {
                let budget = RequestMemoryBudget::default();
                let limits = DesignLimits::default();
                decode_binary_schema_with_limits(blob, &budget, &limits)
                    .ok()
                    .map(|(s, _)| s)
            });
            schema
                .as_ref()
                .and_then(|s| GlassEffect::from_raw(s, raw).ok().flatten())
        }
    }
}

fn discover_effective_scene_roots(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> Vec<(OccurrenceId, NodeId)> {
    let mut roots = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push_root = |occ_id: OccurrenceId, source_id: NodeId| {
        if seen.insert(occ_id.clone()) {
            roots.push((occ_id, source_id));
        }
    };

    for page in &doc.pages {
        for child_id in &page.root_children {
            if let Some(occ) = resolve_root_occurrence(doc, resolved, child_id) {
                push_root(occ.occ_id, occ.source_id);
            }
        }
    }

    for (occ_id, inst) in &resolved.instances {
        let has_known_parent = inst
            .parent
            .as_ref()
            .is_some_and(|pid| resolved.instances.contains_key(pid));
        if !has_known_parent {
            push_root(occ_id.clone(), inst.source_node_id.clone());
        }
    }

    let mut referenced_children: BTreeSet<&NodeId> = BTreeSet::new();
    for node in doc.nodes.values() {
        for cid in &node.children {
            referenced_children.insert(cid);
        }
    }
    for (node_id, node) in &doc.nodes {
        let has_known_parent = node
            .parent
            .as_ref()
            .is_some_and(|pid| doc.nodes.contains_key(pid));
        if !has_known_parent
            && !referenced_children.contains(node_id)
            && let Some(occ) = resolve_root_occurrence(doc, resolved, node_id)
        {
            push_root(occ.occ_id, occ.source_id);
        }
    }

    drop(push_root);
    if roots.is_empty() {
        for node_id in doc.nodes.keys() {
            if let Some(occ) = resolve_root_occurrence(doc, resolved, node_id)
                && seen.insert(occ.occ_id.clone())
            {
                roots.push((occ.occ_id, occ.source_id));
            }
        }
    }

    roots
}

#[cfg(test)]
pub(crate) fn compute_supersample_halo_pad(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    roots: Option<&[(OccurrenceId, NodeId)]>,
    (scale, kernel): (f32, BlurKernel),
) -> u32 {
    compute_supersample_halo_pad_seeded(doc, resolved, roots, None, (scale, kernel))
}

/// Computes the supersample halo pad, optionally seeding a standalone root with the recorder's world transform.
pub(crate) fn compute_supersample_halo_pad_seeded(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    roots: Option<&[(OccurrenceId, NodeId)]>,
    root_seed: Option<(Transform2D, Option<(f32, f32)>)>,
    (scale, kernel): (f32, BlurKernel),
) -> u32 {
    if !scale.is_finite() || scale <= 0.0 {
        return 0;
    }
    let eff_scale = scale * 2.0;
    if !eff_scale.is_finite() || eff_scale <= 0.0 {
        return 0;
    }
    let mut walker = HaloWalker::new(doc, resolved, (eff_scale, kernel));
    match roots {
        Some([(occ_id, source_id)]) => {
            let (override_ts, parent_origin) = match root_seed {
                Some((ts, origin)) => (Some(ts), origin),
                None => (None, None),
            };
            walker.walk_node(
                occ_id,
                source_id,
                Transform2D::identity(),
                parent_origin,
                override_ts,
                0.0,
                false,
                0,
            );
        }
        Some(slice) => {
            walker.walk_children(slice, Transform2D::identity(), None, 0.0, false, 0);
        }
        None => {
            let discovered = discover_effective_scene_roots(doc, resolved);
            walker.walk_children(&discovered, Transform2D::identity(), None, 0.0, false, 0);
        }
    }
    (walker.max_reach_2x / 2.0)
        .ceil()
        .clamp(0.0, f64::from(u32::MAX)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Effect, PropertyValue, UnknownEffectRaw};
    use crate::raster::exact::noise_field::with_noise_and_texture_enabled;
    use std::collections::BTreeMap;

    #[test]
    fn blurs_reach_as_far_as_the_cells_that_they_read() {
        let reach = |radius| layer_blur_px(BlurKernel::Tent, radius, 2.0);
        assert_eq!([0.0, f32::NAN, 4.0, 128.0].map(reach), [0, 0, 17, 288]);
    }

    #[test]
    fn texture_halo_pad_includes_node_rotation_without_cached_world_transforms() {
        let mut size_map = BTreeMap::new();
        size_map.insert("x".to_owned(), PropertyValue::Float(4.0));
        size_map.insert("y".to_owned(), PropertyValue::Float(4.0));
        let mut fields = BTreeMap::new();
        fields.insert("noiseSize".to_owned(), PropertyValue::Object(size_map));
        fields.insert("radius".to_owned(), PropertyValue::Float(10.0));
        fields.insert("clipToShape".to_owned(), PropertyValue::Bool(false));
        let tex = Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::Exotic {
                kind: "GRAIN".to_owned(),
                raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
            },
            color_token: None,
        };

        let mut node = crate::ir::NodeRecord {
            id: NodeId::new("rot"),
            kind: NodeKind::Rectangle,
            name: "rot".to_owned(),
            width: 40.0,
            height: 40.0,
            rotation: 45.0,
            ..crate::ir::NodeRecord::default()
        };
        node.effects.push(tex);
        let mut doc = AkDesignDocument::default();
        doc.nodes.insert(node.id.clone(), node);
        let resolved = ResolvedView::default();
        let root = [(OccurrenceId::new("rot"), NodeId::new("rot"))];

        with_noise_and_texture_enabled(true, || {
            let pad =
                compute_supersample_halo_pad(&doc, &resolved, Some(&root), (1.0, BlurKernel::Tent));
            // Under 45 deg rotation: |cos|+|sin| = sqrt(2), so 1.24*10*sqrt(2)*2 = 35.07 -> ceil+2 = 38 -> /2 = 19.
            assert!(
                pad >= 19,
                "expected rotated texture halo pad >= 19 (accounting for 45 deg rotation), got {pad}"
            );
        });
    }

    #[test]
    fn halo_pad_matches_cached_and_uncached_world_transforms_under_nested_rotation() {
        let mut size_map = BTreeMap::new();
        size_map.insert("x".to_owned(), PropertyValue::Float(4.0));
        size_map.insert("y".to_owned(), PropertyValue::Float(4.0));
        let mut fields = BTreeMap::new();
        fields.insert("noiseSize".to_owned(), PropertyValue::Object(size_map));
        fields.insert("radius".to_owned(), PropertyValue::Float(10.0));
        fields.insert("clipToShape".to_owned(), PropertyValue::Bool(false));
        let tex = Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::Exotic {
                kind: "GRAIN".to_owned(),
                raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
            },
            color_token: None,
        };

        let mut child = crate::ir::NodeRecord {
            id: NodeId::new("child"),
            parent: Some(NodeId::new("parent")),
            kind: NodeKind::Rectangle,
            name: "child".to_owned(),
            width: 30.0,
            height: 20.0,
            rotation: 15.0,
            ..crate::ir::NodeRecord::default()
        };
        child.effects.push(tex);
        let parent = crate::ir::NodeRecord {
            id: NodeId::new("parent"),
            kind: NodeKind::Frame,
            name: "parent".to_owned(),
            width: 100.0,
            height: 100.0,
            rotation: 30.0,
            transform: Transform2D {
                m00: 1.5,
                m11: 1.5,
                ..Transform2D::identity()
            },
            children: vec![NodeId::new("child")],
            ..crate::ir::NodeRecord::default()
        };
        let mut doc = AkDesignDocument::default();
        doc.pages.push(crate::ir::PageMeta {
            id: NodeId::new("page"),
            name: "page".to_owned(),
            background_token: None,
            root_children: vec![NodeId::new("parent")],
            ..crate::ir::PageMeta::default()
        });
        doc.nodes.insert(parent.id.clone(), parent);
        doc.nodes.insert(child.id.clone(), child);

        let uncached = ResolvedView::default();
        let cached = ResolvedView {
            world_transforms: crate::layout::compute_world_transforms(
                &doc,
                &NodeId::new("page"),
                &uncached,
                &BTreeMap::new(),
            )
            .expect("compute_world_transforms"),
            ..ResolvedView::default()
        };

        let root = [(OccurrenceId::new("parent"), NodeId::new("parent"))];
        with_noise_and_texture_enabled(true, || {
            let pad_uncached =
                compute_supersample_halo_pad(&doc, &uncached, Some(&root), (1.0, BlurKernel::Tent));
            let pad_cached =
                compute_supersample_halo_pad(&doc, &cached, Some(&root), (1.0, BlurKernel::Tent));
            assert_eq!(pad_uncached, pad_cached);
            assert!(
                pad_uncached >= 28,
                "expected scaled+rotated pad >= 28, got {pad_uncached}"
            );
        });
    }

    #[test]
    fn standalone_child_of_scaled_frame_gets_scaled_texture_halo_pad() {
        let mut size_map = BTreeMap::new();
        size_map.insert("x".to_owned(), PropertyValue::Float(4.0));
        size_map.insert("y".to_owned(), PropertyValue::Float(4.0));
        let mut fields = BTreeMap::new();
        fields.insert("noiseSize".to_owned(), PropertyValue::Object(size_map));
        fields.insert("radius".to_owned(), PropertyValue::Float(10.0));
        fields.insert("clipToShape".to_owned(), PropertyValue::Bool(false));
        let tex = Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::Exotic {
                kind: "GRAIN".to_owned(),
                raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
            },
            color_token: None,
        };

        let mut child = crate::ir::NodeRecord {
            id: NodeId::new("child"),
            parent: Some(NodeId::new("frame")),
            kind: NodeKind::Rectangle,
            name: "child".to_owned(),
            width: 40.0,
            height: 40.0,
            ..crate::ir::NodeRecord::default()
        };
        child.effects.push(tex);
        let frame = crate::ir::NodeRecord {
            id: NodeId::new("frame"),
            kind: NodeKind::Frame,
            name: "frame".to_owned(),
            width: 100.0,
            height: 100.0,
            transform: Transform2D {
                m00: 4.0,
                m11: 4.0,
                ..Transform2D::identity()
            },
            children: vec![NodeId::new("child")],
            ..crate::ir::NodeRecord::default()
        };
        let mut doc = AkDesignDocument::default();
        doc.pages.push(crate::ir::PageMeta {
            id: NodeId::new("page"),
            name: "page".to_owned(),
            background_token: None,
            root_children: vec![NodeId::new("frame")],
            ..crate::ir::PageMeta::default()
        });
        doc.nodes.insert(frame.id.clone(), frame);
        doc.nodes.insert(child.id.clone(), child);

        let resolved = ResolvedView::default();
        let target = crate::raster::transforms::resolve_standalone_target(
            &doc,
            &resolved,
            &NodeId::new("child"),
        )
        .expect("standalone target");
        let root = [(target.occ.occ_id.clone(), target.occ.source_id.clone())];
        with_noise_and_texture_enabled(true, || {
            let pad = compute_supersample_halo_pad_seeded(
                &doc,
                &resolved,
                Some(&root),
                Some((target.root_world_ts, target.parent_origin)),
                (1.0, BlurKernel::Tent),
            );
            // 4x parent scale * 1.24 * 10 * 2x supersample = 99.2 -> ceil + 2 = 102 -> /2 = 51 px.
            assert!(
                pad >= 51,
                "expected standalone child of 4x frame halo pad >= 51, got {pad}"
            );
        });
    }
}
