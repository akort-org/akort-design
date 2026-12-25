use std::collections::BTreeSet;

use crate::ir::{
    AkDesignDocument, BlendMode, BlurKernel, EffectKind, MaskKind, NodeId, NodeKind, OccurrenceId,
    ResolvedView,
};
use crate::layout::{resolve_occurrence, resolve_root_occurrence};

use super::effects::{clamp_effect_sigma, lattice_blur_px, layer_blur_px};
use super::is_active_sibling_mask;

const MAX_HALO_WALK_DEPTH: usize = 512;
/// Reach in pixels at which every Gaussian kernel is cut off.
const MAX_BLUR_REACH: f64 = 256.0;
/// Blur radius in scene units with which the holes behind a background blur are filled.
///
/// Its reach has to close the 16 unit gaps that Figma's exports show opaque under glass.
pub(crate) const BACKDROP_FILL_RADIUS: f32 = 8.0;
/// The fill is laid over itself this many times, which turns an alpha of 2 % opaque.
pub(crate) const BACKDROP_FILL_DOUBLINGS: u32 = 8;

fn blur_reach_2x(radius: f32, eff_scale: f32) -> f64 {
    let sigma = clamp_effect_sigma(radius, eff_scale);
    if sigma > 0.05 {
        (f64::from(sigma) * 3.0).ceil().clamp(0.0, MAX_BLUR_REACH)
    } else {
        0.0
    }
}

/// A background blur also reads what fills the holes in its backdrop.
fn background_blur_reach_2x(kernel: BlurKernel, radius: f32, eff_scale: f32) -> f64 {
    if blur_reach_2x(radius, eff_scale) <= 0.0 {
        return 0.0;
    }
    lattice_blur_px(kernel, radius, eff_scale).ceil()
        + blur_reach_2x(BACKDROP_FILL_RADIUS, eff_scale)
}

fn shadow_reach_2x(offset_y: f32, radius: f32, spread: f32, eff_scale: f32) -> f64 {
    let blur = blur_reach_2x(radius, eff_scale);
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
    blur + off + spr
}

struct HaloWalker<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    eff_scale: f32,
    kernel: BlurKernel,
    visiting: BTreeSet<OccurrenceId>,
    max_reach_2x: f64,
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
        }
    }

    fn walk_children(
        &mut self,
        ordered: &[(OccurrenceId, NodeId)],
        mut canvas_reach_2x: f64,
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
                    self.walk_node(child_occ, child_src, canvas_reach_2x, depth)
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
                    let next_out = self.walk_node(next_occ, next_src, group_canvas_reach_2x, depth);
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
            let child_out = self.walk_node(child_occ, child_src, canvas_reach_2x, depth);
            canvas_reach_2x = canvas_reach_2x.max(child_out);
            produced_reach_2x = produced_reach_2x.max(child_out);
            idx += 1;
        }
        produced_reach_2x
    }

    fn walk_node(
        &mut self,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        canvas_reach_2x: f64,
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

        let mut has_layer_blur = false;
        let mut own_layer_blur_2x: f64 = 0.0;
        let mut own_bg_blur_2x: f64 = 0.0;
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
                    own_layer_blur_2x = own_layer_blur_2x
                        .max(blur_reach_2x(radius, self.eff_scale))
                        .max(layer_blur_px(self.kernel, radius, self.eff_scale).into());
                }
                EffectKind::BackgroundBlur { radius } => {
                    own_bg_blur_2x += background_blur_reach_2x(self.kernel, radius, self.eff_scale);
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
                        offset_y,
                        radius,
                        spread,
                        self.eff_scale,
                    ));
                }
                EffectKind::Exotic { .. } => {}
            }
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
            children_produced_2x = self.walk_children(&children, child_canvas_in_2x, depth + 1);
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

pub(crate) fn compute_supersample_halo_pad(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    roots: Option<&[(OccurrenceId, NodeId)]>,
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
            walker.walk_node(occ_id, source_id, 0.0, 0);
        }
        Some(slice) => {
            walker.walk_children(slice, 0.0, 0);
        }
        None => {
            let discovered = discover_effective_scene_roots(doc, resolved);
            walker.walk_children(&discovered, 0.0, 0);
        }
    }
    (walker.max_reach_2x / 2.0)
        .ceil()
        .clamp(0.0, f64::from(u32::MAX)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_blurs_reach_as_far_as_their_blur_and_the_fill_together() {
        assert_eq!(background_blur_reach_2x(BlurKernel::Tent, 0.0, 2.0), 0.0);
        assert_eq!(
            background_blur_reach_2x(BlurKernel::Tent, f32::NAN, 2.0),
            0.0
        );
        // Sigma 4 reaches 12 px and the fill's sigma 8 another 24.
        assert_eq!(background_blur_reach_2x(BlurKernel::Tent, 4.0, 2.0), 41.0);
        assert_eq!(
            background_blur_reach_2x(BlurKernel::Tent, 128.0, 2.0),
            312.0
        );
    }
}
