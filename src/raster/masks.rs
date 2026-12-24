use tiny_skia::{Mask, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{AkDesignDocument, BooleanOp, NodeKind, NodeRecord, ResolvedView};
use crate::layout::{ResolvedOccurrence, resolve_occurrence};
use crate::limits::{MAX_AST_DEPTH, MAX_RENDER_EDGE, MAX_RENDER_PIXELS};

use super::boolean_operands::operand;
use super::{
    MemoryReservation, RequestMemoryBudget, alloc_budgeted_mask, build_node_local_transform,
    build_node_path, resolve_fill_rule, resolve_occurrence_box,
};

pub(super) fn mask_nonzero_bounds(mask: &Mask) -> Option<(i32, i32, i32, i32)> {
    let w = mask.width() as usize;
    let h = mask.height() as usize;
    let data = mask.data();
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0_usize;
    let mut max_y = 0_usize;
    let mut found = false;
    for y in 0..h {
        let row = &data[y * w..(y + 1) * w];
        for (x, &a) in row.iter().enumerate() {
            if a != 0 {
                if !found {
                    min_x = x;
                    max_x = x;
                    min_y = y;
                    max_y = y;
                    found = true;
                } else {
                    if x < min_x {
                        min_x = x;
                    }
                    if x > max_x {
                        max_x = x;
                    }
                    if y > max_y {
                        max_y = y;
                    }
                }
            }
        }
    }
    if !found {
        return None;
    }
    Some((
        min_x as i32,
        min_y as i32,
        (max_x + 1) as i32,
        (max_y + 1) as i32,
    ))
}

pub(super) fn intersect_mask_in_place(dst: &mut Mask, other: &Mask) {
    if dst.width() != other.width() || dst.height() != other.height() {
        return;
    }
    multiply_coverage(dst.data_mut(), other.data());
}

/// `a * b` in coverage space: `b == 255` keeps `a`, and `a == 0` or `b == 0` gives 0.
fn multiply_coverage(dst: &mut [u8], other: &[u8]) {
    const CHUNK: usize = 64;
    let (zeros, full) = ([0_u8; CHUNK], [255_u8; CHUNK]);
    for (a, b) in dst.chunks_mut(CHUNK).zip(other.chunks(CHUNK)) {
        let (zeros, full) = (&zeros[..a.len()], &full[..a.len()]);
        if a == zeros || b == full {
            continue;
        }
        if b == zeros {
            a.fill(0);
            continue;
        }
        for (a, &b) in a.iter_mut().zip(b) {
            *a = ((u16::from(*a) * u16::from(b) + 127) / 255) as u8;
        }
    }
}

pub(crate) fn is_active_sibling_mask(node: &NodeRecord) -> bool {
    node.visible && node.is_mask
}

fn combine_boolean_masks_in_place(acc: &mut [u8], rhs: &[u8], op: BooleanOp) {
    for (a, &b) in acc.iter_mut().zip(rhs.iter()) {
        let av = u16::from(*a);
        let bv = u16::from(b);
        *a = match op {
            BooleanOp::Union => (255 - ((255 - av) * (255 - bv) + 127) / 255) as u8,
            BooleanOp::Subtract => ((av * (255 - bv) + 127) / 255) as u8,
            BooleanOp::Intersect => ((av * bv + 127) / 255) as u8,
            BooleanOp::Exclude => ((av * (255 - bv) + bv * (255 - av) + 127) / 255).min(255) as u8,
        };
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_boolean_mask_into(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    world_ts: Transform,
    abs_origin: (f32, f32),
    cw: u32,
    ch: u32,
    budget: &RequestMemoryBudget,
    bool_depth: usize,
) -> DesignResult<Option<(Mask, MemoryReservation)>> {
    if bool_depth > MAX_AST_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            actual: bool_depth as u64,
            max: MAX_AST_DEPTH as u64,
        });
    }
    if occ.children.is_empty() {
        return Ok(None);
    }
    let op = occ.node.boolean_op.unwrap_or(BooleanOp::Union);
    let (mut acc_mask, acc_res) = alloc_budgeted_mask(budget, cw, ch)?;
    let mut has_first = false;

    for (child_occ, child_src) in &occ.children {
        let Some(child_resolved) = resolve_occurrence(doc, resolved, child_occ, child_src) else {
            continue;
        };
        let child_node = child_resolved.node.as_ref();
        if !child_node.visible || child_node.opacity <= 0.0 {
            continue;
        }
        let (cx, cy, cw_node, ch_node) = resolve_occurrence_box(
            resolved,
            &child_resolved.occ_id,
            child_node,
            Some(abs_origin),
        );
        let local_ts = build_node_local_transform(
            cx - abs_origin.0,
            cy - abs_origin.1,
            cw_node,
            ch_node,
            child_node,
        );
        let child_ts = world_ts.pre_concat(local_ts);

        let rhs_opt = if child_node.kind == NodeKind::BooleanOperation {
            eval_boolean_mask_into(
                doc,
                resolved,
                &child_resolved,
                child_ts,
                (cx, cy),
                cw,
                ch,
                budget,
                bool_depth + 1,
            )?
        } else {
            let (operand, _) = operand(child_node, [cw_node, ch_node], budget)?;
            let Some(child_path) = build_node_path(&operand, cw_node, ch_node)? else {
                continue;
            };
            let (mut m, r) = alloc_budgeted_mask(budget, cw, ch)?;
            m.fill_path(&child_path, resolve_fill_rule(&operand), true, child_ts);
            Some((m, r))
        };
        let Some((rhs_mask, _rhs_res)) = rhs_opt else {
            continue;
        };

        if !has_first {
            acc_mask.data_mut().copy_from_slice(rhs_mask.data());
            has_first = true;
        } else {
            combine_boolean_masks_in_place(acc_mask.data_mut(), rhs_mask.data(), op);
        }
    }

    if !has_first {
        return Ok(None);
    }
    Ok(Some((acc_mask, acc_res)))
}

pub(crate) type BooleanMaskCoverage = (u32, u32, Vec<u8>, MemoryReservation);

pub(crate) fn rasterize_boolean_mask_coverage(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    abs_origin: (f32, f32),
    bounds: (f32, f32, f32, f32),
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<BooleanMaskCoverage>> {
    let (bx, by, raw_bw, raw_bh) = bounds;
    let bw = raw_bw.max(1.0);
    let bh = raw_bh.max(1.0);
    let max_edge_f = MAX_RENDER_EDGE as f32;
    let mut scale = 1.0_f32;
    if bw.max(bh) > max_edge_f {
        scale = max_edge_f / bw.max(bh);
    }
    let mut px_w = (bw * scale).ceil().clamp(1.0, max_edge_f) as u32;
    let mut px_h = (bh * scale).ceil().clamp(1.0, max_edge_f) as u32;
    let total_px = u64::from(px_w) * u64::from(px_h);
    if total_px > MAX_RENDER_PIXELS {
        let down = ((MAX_RENDER_PIXELS as f64) / (total_px as f64)).sqrt() as f32;
        px_w = ((px_w as f32) * down).floor().clamp(1.0, max_edge_f) as u32;
        px_h = ((px_h as f32) * down).floor().clamp(1.0, max_edge_f) as u32;
    }

    let sx = (px_w as f32) / bw;
    let sy = (px_h as f32) / bh;
    let world_ts = Transform::from_scale(sx, sy).pre_translate(-bx, -by);
    let Some((mask, mask_res)) = eval_boolean_mask_into(
        doc, resolved, occ, world_ts, abs_origin, px_w, px_h, budget, 0,
    )?
    else {
        return Ok(None);
    };
    let data = mask.take();
    Ok(Some((px_w, px_h, data, mask_res)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(dst: &mut [u8], other: &[u8]) {
        for (a, &b) in dst.iter_mut().zip(other.iter()) {
            *a = ((u16::from(*a) * u16::from(b) + 127) / 255) as u8;
        }
    }

    fn check(dst: &[u8], other: &[u8], case: &str) {
        let (mut got, mut want) = (dst.to_vec(), dst.to_vec());
        multiply_coverage(&mut got, other);
        reference(&mut want, other);
        assert_eq!(got, want, "{case}");
    }

    #[test]
    fn multiply_coverage_matches_the_formula_for_every_byte_pair() {
        let ramp: Vec<u8> = (0..=255).collect();
        for other in 0..=255_u8 {
            check(&ramp, &[other; 256], "uniform other");
            check(&[other; 256], &ramp, "uniform dst");
        }
    }

    #[test]
    fn multiply_coverage_matches_at_chunk_edges_and_odd_lengths() {
        for len in [0, 1, 31, 33, 63, 64, 65, 127, 129, 200] {
            for base in [0_u8, 7, 255] {
                for fill in [0_u8, 128, 255] {
                    check(&vec![base; len], &vec![fill; len], "flat");
                    for at in [0, 1, 62, 63, 64, 65, len.saturating_sub(1)] {
                        if at < len {
                            let mut other = vec![fill; len];
                            other[at] = 100;
                            check(&vec![base; len], &other, "odd byte in other");
                            let mut dst = vec![base; len];
                            dst[at] = 100;
                            check(&dst, &vec![fill; len], "odd byte in dst");
                        }
                    }
                }
            }
        }
    }
}
