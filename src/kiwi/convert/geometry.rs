use std::fmt::Write as _;

use tiny_skia::{LineCap, LineJoin, PathSegment, Stroke as SkiaStroke, StrokeDash};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    CornerRadii, NodeRecord, OccurrenceId, PreparedRenderData, Stroke, StrokeCap, StrokeJoin,
    Transform2D, normalize_f32,
};
use crate::kiwi::schema_table::KiwiValue;
use crate::kiwi::wire::reserve_additional;
use crate::layout::{build_local_transform2d, compose_transform2d};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

pub(super) use super::path_encode::encode_commands_blob;
use super::path_encode::{parse_svg_path_strict, push_path_segments};

// With independent corners Figma omits a zero corner; `cornerRadius` then only holds the last uniform value.
pub(super) fn corner_radii_from_kiwi(nc: &KiwiValue) -> CornerRadii {
    let read = |key: &str| {
        nc.field(key)
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
    };
    let independent = nc
        .field("rectangleCornerRadiiIndependent")
        .and_then(KiwiValue::as_bool)
        .unwrap_or(false);
    let unset = if independent {
        0.0
    } else {
        read("cornerRadius").unwrap_or(0.0)
    };
    CornerRadii {
        top_left: read("rectangleTopLeftCornerRadius").unwrap_or(unset),
        top_right: read("rectangleTopRightCornerRadius").unwrap_or(unset),
        bottom_right: read("rectangleBottomRightCornerRadius").unwrap_or(unset),
        bottom_left: read("rectangleBottomLeftCornerRadius").unwrap_or(unset),
    }
}

pub fn decode_commands_blob(blob: &[u8]) -> Option<String> {
    let budget = RequestMemoryBudget::default();
    let mut retained_res = budget.try_reserve(0).ok()?;
    decode_commands_blob_with_budget(blob, &budget, &mut retained_res)
        .ok()
        .flatten()
}

pub fn decode_commands_blob_with_budget(
    blob: &[u8],
    budget: &RequestMemoryBudget,
    retained_res: &mut MemoryReservation,
) -> DesignResult<Option<String>> {
    let initial_retained = retained_res.bytes();
    let result = decode_commands_blob_inner(blob, budget, retained_res);
    if !matches!(result, Ok(Some(_))) {
        let _ = retained_res.resize(initial_retained);
    }
    result
}

fn decode_commands_blob_inner(
    blob: &[u8],
    budget: &RequestMemoryBudget,
    retained_res: &mut MemoryReservation,
) -> DesignResult<Option<String>> {
    let limit_overflow = || DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: u64::MAX,
        max: budget.limit_bytes() as u64,
    };
    let mut pos = 0_usize;
    let mut cmd_count = 0_usize;
    let mut float_count = 0_usize;
    while pos < blob.len() {
        let cmd = blob[pos];
        pos += 1;
        let floats = match cmd {
            0 => 0_usize,
            1 | 2 => 2_usize,
            3 => 4_usize,
            4 => 6_usize,
            _ => return Ok(None),
        };
        let Some(end) = floats.checked_mul(4).and_then(|n| pos.checked_add(n)) else {
            return Ok(None);
        };
        if end > blob.len() {
            return Ok(None);
        }
        pos = end;
        cmd_count = cmd_count.checked_add(1).ok_or_else(limit_overflow)?;
        float_count = float_count.checked_add(floats).ok_or_else(limit_overflow)?;
    }
    if cmd_count == 0 {
        return Ok(None);
    }

    let initial_retained = retained_res.bytes();
    let est_bytes = cmd_count
        .checked_mul(2)
        .and_then(|c| float_count.checked_mul(16).and_then(|f| c.checked_add(f)))
        .ok_or_else(limit_overflow)?;
    reserve_additional(budget, retained_res, est_bytes)?;
    let mut out = String::with_capacity(est_bytes);
    let mut cmd_buf = String::with_capacity(64);
    let read_f32 = |buf: &[u8], off: &mut usize| -> f32 {
        let slice = &buf[*off..(*off + 4)];
        *off += 4;
        f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]])
    };

    pos = 0;
    while pos < blob.len() {
        let cmd = blob[pos];
        pos += 1;
        cmd_buf.clear();
        match cmd {
            0 => cmd_buf.push('Z'),
            1 => {
                let x = read_f32(blob, &mut pos);
                let y = read_f32(blob, &mut pos);
                let _ = write!(&mut cmd_buf, "M {x} {y}");
            }
            2 => {
                let x = read_f32(blob, &mut pos);
                let y = read_f32(blob, &mut pos);
                let _ = write!(&mut cmd_buf, "L {x} {y}");
            }
            3 => {
                let x1 = read_f32(blob, &mut pos);
                let y1 = read_f32(blob, &mut pos);
                let x = read_f32(blob, &mut pos);
                let y = read_f32(blob, &mut pos);
                let _ = write!(&mut cmd_buf, "Q {x1} {y1} {x} {y}");
            }
            4 => {
                let x1 = read_f32(blob, &mut pos);
                let y1 = read_f32(blob, &mut pos);
                let x2 = read_f32(blob, &mut pos);
                let y2 = read_f32(blob, &mut pos);
                let x = read_f32(blob, &mut pos);
                let y = read_f32(blob, &mut pos);
                let _ = write!(&mut cmd_buf, "C {x1} {y1} {x2} {y2} {x} {y}");
            }
            _ => return Ok(None),
        }
        let sep = usize::from(!out.is_empty());
        let needed = out
            .len()
            .checked_add(sep)
            .and_then(|n| n.checked_add(cmd_buf.len()))
            .ok_or_else(limit_overflow)?;
        if needed > out.capacity() {
            let next_cap = out
                .capacity()
                .checked_mul(2)
                .map_or(needed, |dbl| dbl.max(needed));
            let target_retained = initial_retained
                .checked_add(next_cap)
                .ok_or_else(limit_overflow)?;
            if target_retained > retained_res.bytes() {
                reserve_additional(budget, retained_res, target_retained - retained_res.bytes())?;
            }
            out.reserve_exact(next_cap - out.len());
        }
        if sep != 0 {
            out.push(' ');
        }
        out.push_str(&cmd_buf);
    }

    out.shrink_to_fit();
    let final_retained = initial_retained
        .checked_add(out.capacity())
        .ok_or_else(limit_overflow)?;
    retained_res.resize(final_retained)?;
    Ok(Some(out))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedVectorNetwork {
    pub fill_regions: Vec<(String, String)>,
    pub stroke_paths: Vec<String>,
}

pub fn decode_vector_network_blob(
    blob: &[u8],
    scale_x: f32,
    scale_y: f32,
) -> Option<(Option<String>, Vec<String>)> {
    let budget = RequestMemoryBudget::default();
    let decoded = decode_vector_network_blob_with_budget(blob, scale_x, scale_y, &budget)
        .ok()
        .flatten()?;
    if !decoded.fill_regions.is_empty() {
        let winding_rule = decoded.fill_regions.first().map(|(w, _)| w.clone());
        let paths = decoded.fill_regions.into_iter().map(|(_, p)| p).collect();
        Some((winding_rule, paths))
    } else if !decoded.stroke_paths.is_empty() {
        Some((None, decoded.stroke_paths))
    } else {
        None
    }
}

pub fn decode_vector_network_blob_with_budget(
    blob: &[u8],
    scale_x: f32,
    scale_y: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<DecodedVectorNetwork>> {
    let mut retained_res = budget.try_reserve(0)?;
    decode_vector_network_blob_into_reservation(blob, scale_x, scale_y, budget, &mut retained_res)
}

pub(super) fn decode_vector_network_blob_into_reservation(
    blob: &[u8],
    scale_x: f32,
    scale_y: f32,
    budget: &RequestMemoryBudget,
    retained_res: &mut MemoryReservation,
) -> DesignResult<Option<DecodedVectorNetwork>> {
    let initial_retained = retained_res.bytes();
    let result = decode_vector_network_blob_inner(blob, scale_x, scale_y, budget, retained_res);
    if !matches!(result, Ok(Some(_))) {
        let _ = retained_res.resize(initial_retained);
    }
    result
}

fn decode_vector_network_blob_inner(
    blob: &[u8],
    scale_x: f32,
    scale_y: f32,
    budget: &RequestMemoryBudget,
    retained_res: &mut MemoryReservation,
) -> DesignResult<Option<DecodedVectorNetwork>> {
    let limit_overflow = || DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: u64::MAX,
        max: budget.limit_bytes() as u64,
    };
    let mut pos = 0_usize;
    let read_u32 = |buf: &[u8], off: &mut usize| -> Option<u32> {
        let end = off.checked_add(4)?;
        let s = buf.get(*off..end)?;
        *off = end;
        Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };
    let read_f32 = |buf: &[u8], off: &mut usize| -> Option<f32> {
        let end = off.checked_add(4)?;
        let s = buf.get(*off..end)?;
        *off = end;
        let v = f32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        v.is_finite().then_some(v)
    };

    let Some(num_vertices) = read_u32(blob, &mut pos).map(|v| v as usize) else {
        return Ok(None);
    };
    let Some(num_segments) = read_u32(blob, &mut pos).map(|v| v as usize) else {
        return Ok(None);
    };
    let Some(num_regions) = read_u32(blob, &mut pos).map(|v| v as usize) else {
        return Ok(None);
    };
    if num_vertices == 0 || num_segments == 0 {
        return Ok(None);
    }
    let Some(min_bytes) = num_vertices
        .checked_mul(12)
        .and_then(|v| num_segments.checked_mul(28).and_then(|s| v.checked_add(s)))
        .and_then(|vs| num_regions.checked_mul(8).and_then(|r| vs.checked_add(r)))
    else {
        return Ok(None);
    };
    if pos
        .checked_add(min_bytes)
        .is_none_or(|end| end > blob.len())
    {
        return Ok(None);
    }

    #[derive(Clone, Copy)]
    struct NetSeg {
        start: usize,
        ts: (f32, f32),
        end: usize,
        te: (f32, f32),
    }

    let verts_bytes = num_vertices
        .checked_mul(std::mem::size_of::<(f32, f32)>())
        .ok_or_else(limit_overflow)?;
    let segs_bytes = num_segments
        .checked_mul(std::mem::size_of::<NetSeg>())
        .ok_or_else(limit_overflow)?;
    let tables_bytes = verts_bytes
        .checked_add(segs_bytes)
        .and_then(|n| n.checked_add(num_segments))
        .ok_or_else(limit_overflow)?;
    let tables_res = budget.try_reserve(tables_bytes)?;

    let mut vertices = Vec::with_capacity(num_vertices);
    for _ in 0..num_vertices {
        let Some(_style_idx) = read_u32(blob, &mut pos) else {
            return Ok(None);
        };
        let Some(x) = read_f32(blob, &mut pos).map(|v| v * scale_x) else {
            return Ok(None);
        };
        let Some(y) = read_f32(blob, &mut pos).map(|v| v * scale_y) else {
            return Ok(None);
        };
        vertices.push((x, y));
    }

    let mut segments = Vec::with_capacity(num_segments);
    for _ in 0..num_segments {
        let Some(_style_idx) = read_u32(blob, &mut pos) else {
            return Ok(None);
        };
        let Some(start) = read_u32(blob, &mut pos).map(|v| v as usize) else {
            return Ok(None);
        };
        let Some(ts_x) = read_f32(blob, &mut pos).map(|v| v * scale_x) else {
            return Ok(None);
        };
        let Some(ts_y) = read_f32(blob, &mut pos).map(|v| v * scale_y) else {
            return Ok(None);
        };
        let Some(end) = read_u32(blob, &mut pos).map(|v| v as usize) else {
            return Ok(None);
        };
        let Some(te_x) = read_f32(blob, &mut pos).map(|v| v * scale_x) else {
            return Ok(None);
        };
        let Some(te_y) = read_f32(blob, &mut pos).map(|v| v * scale_y) else {
            return Ok(None);
        };
        if start >= vertices.len() || end >= vertices.len() {
            return Ok(None);
        }
        segments.push(NetSeg {
            start,
            ts: (ts_x, ts_y),
            end,
            te: (te_x, te_y),
        });
    }

    let emit_seg = |parts: &mut Vec<String>, seg: NetSeg, reversed: bool| {
        let (v0, t0, v1, t1) = if reversed {
            (vertices[seg.end], seg.te, vertices[seg.start], seg.ts)
        } else {
            (vertices[seg.start], seg.ts, vertices[seg.end], seg.te)
        };
        if t0.0.abs() < 1e-6 && t0.1.abs() < 1e-6 && t1.0.abs() < 1e-6 && t1.1.abs() < 1e-6 {
            parts.push(format!("L {} {}", v1.0, v1.1));
        } else {
            parts.push(format!(
                "C {} {} {} {} {} {}",
                v0.0 + t0.0,
                v0.1 + t0.1,
                v1.0 + t1.0,
                v1.1 + t1.1,
                v1.0,
                v1.1
            ));
        }
    };

    const PER_CMD_SCRATCH_BYTES: usize = 96;
    if num_regions
        .checked_mul(8)
        .and_then(|b| pos.checked_add(b))
        .is_none_or(|end| end > blob.len())
    {
        return Ok(None);
    }
    let fill_regions_backing = num_regions
        .checked_mul(std::mem::size_of::<(String, String)>())
        .ok_or_else(limit_overflow)?;
    reserve_additional(budget, retained_res, fill_regions_backing)?;
    let mut used_in_region = vec![false; segments.len()];
    let mut fill_regions = Vec::with_capacity(num_regions);
    if fill_regions.capacity() > num_regions {
        let extra = (fill_regions.capacity() - num_regions)
            .checked_mul(std::mem::size_of::<(String, String)>())
            .ok_or_else(limit_overflow)?;
        reserve_additional(budget, retained_res, extra)?;
    }
    for _ in 0..num_regions {
        let Some(wr) = read_u32(blob, &mut pos) else {
            return Ok(None);
        };
        let Some(num_loops) = read_u32(blob, &mut pos).map(|v| v as usize) else {
            return Ok(None);
        };
        let wr_lit = if wr == 0 { "ODD" } else { "NONZERO" };
        let mut region_scratch_res = budget.try_reserve(0)?;
        let mut parts = Vec::new();
        for _ in 0..num_loops {
            let Some(nseg) = read_u32(blob, &mut pos).map(|v| v as usize) else {
                return Ok(None);
            };
            if nseg
                .checked_mul(4)
                .and_then(|b| pos.checked_add(b))
                .is_none_or(|end| end > blob.len())
            {
                return Ok(None);
            }
            let loop_segs_bytes = nseg
                .checked_mul(std::mem::size_of::<usize>())
                .ok_or_else(limit_overflow)?;
            let loop_segs_res = budget.try_reserve(loop_segs_bytes)?;
            let mut loop_segs = Vec::with_capacity(nseg);
            for _ in 0..nseg {
                let Some(sidx) = read_u32(blob, &mut pos).map(|v| v as usize) else {
                    return Ok(None);
                };
                if sidx >= segments.len() {
                    return Ok(None);
                }
                loop_segs.push(sidx);
            }
            if loop_segs.is_empty() {
                drop(loop_segs);
                drop(loop_segs_res);
                continue;
            }
            let parts_est = nseg
                .checked_add(2)
                .and_then(|n| n.checked_mul(PER_CMD_SCRATCH_BYTES))
                .ok_or_else(limit_overflow)?;
            reserve_additional(budget, &mut region_scratch_res, parts_est)?;
            let first = segments[loop_segs[0]];
            let first_rev = if loop_segs.len() >= 2 {
                let next = segments[loop_segs[1]];
                first.end != next.start && first.end != next.end
            } else {
                false
            };
            let connects_from = |start: usize| {
                loop_segs
                    .iter()
                    .try_fold(start, |v, &sidx| {
                        let seg = segments[sidx];
                        if seg.start == v {
                            Some(seg.end)
                        } else {
                            (seg.end == v).then_some(seg.start)
                        }
                    })
                    .is_some()
            };
            // Parallel leading segments make the two-segment heuristic ambiguous; the full walk decides.
            let rev = first_rev || (!connects_from(first.start) && connects_from(first.end));
            let start_v = if rev { first.end } else { first.start };
            let (sx, sy) = vertices[start_v];
            parts.push(format!("M {sx} {sy}"));
            let mut cur_v = start_v;
            for sidx in loop_segs {
                used_in_region[sidx] = true;
                let seg = segments[sidx];
                let rev = seg.start != cur_v && seg.end == cur_v;
                emit_seg(&mut parts, seg, rev);
                cur_v = if rev { seg.start } else { seg.end };
            }
            if cur_v == start_v {
                parts.push("Z".to_owned());
            }
            drop(loop_segs_res);
        }
        if !parts.is_empty() {
            let joined_len = parts
                .iter()
                .map(String::len)
                .try_fold(0usize, usize::checked_add)
                .and_then(|n| n.checked_add(parts.len().saturating_sub(1)))
                .ok_or_else(limit_overflow)?;
            let pre_retained = joined_len
                .checked_add(wr_lit.len())
                .ok_or_else(limit_overflow)?;
            reserve_additional(budget, retained_res, pre_retained)?;
            let mut path_str = String::with_capacity(joined_len);
            for (i, part) in parts.iter().enumerate() {
                if i > 0 {
                    path_str.push(' ');
                }
                path_str.push_str(part);
            }
            let wr_str = String::from(wr_lit);
            let actual_retained = path_str
                .capacity()
                .checked_add(wr_str.capacity())
                .ok_or_else(limit_overflow)?;
            if actual_retained > pre_retained {
                reserve_additional(budget, retained_res, actual_retained - pre_retained)?;
            }
            fill_regions.push((wr_str, path_str));
        }
        drop(parts);
        drop(region_scratch_res);
    }

    let mut stroke_paths = Vec::new();
    if fill_regions.is_empty() || used_in_region.iter().any(|&u| !u) {
        let stroke_scratch_est = segments
            .len()
            .checked_mul(2)
            .and_then(|n| n.checked_mul(PER_CMD_SCRATCH_BYTES))
            .ok_or_else(limit_overflow)?;
        let stroke_scratch_res = budget.try_reserve(stroke_scratch_est)?;
        let mut parts = Vec::new();
        let mut cur_v: Option<usize> = None;
        for &seg in &segments {
            if cur_v != Some(seg.start) {
                let (sx, sy) = vertices[seg.start];
                parts.push(format!("M {sx} {sy}"));
            }
            emit_seg(&mut parts, seg, false);
            cur_v = Some(seg.end);
        }
        if !parts.is_empty() {
            let joined_len = parts
                .iter()
                .map(String::len)
                .try_fold(0usize, usize::checked_add)
                .and_then(|n| n.checked_add(parts.len().saturating_sub(1)))
                .ok_or_else(limit_overflow)?;
            let pre_retained = joined_len
                .checked_add(std::mem::size_of::<String>())
                .ok_or_else(limit_overflow)?;
            reserve_additional(budget, retained_res, pre_retained)?;
            let mut path_str = String::with_capacity(joined_len);
            for (i, part) in parts.iter().enumerate() {
                if i > 0 {
                    path_str.push(' ');
                }
                path_str.push_str(part);
            }
            let actual_retained = path_str
                .capacity()
                .checked_add(std::mem::size_of::<String>())
                .ok_or_else(limit_overflow)?;
            if actual_retained > pre_retained {
                reserve_additional(budget, retained_res, actual_retained - pre_retained)?;
            }
            stroke_paths = vec![path_str];
            if stroke_paths.capacity() > 1 {
                let extra = (stroke_paths.capacity() - 1)
                    .checked_mul(std::mem::size_of::<String>())
                    .ok_or_else(limit_overflow)?;
                reserve_additional(budget, retained_res, extra)?;
            }
        }
        drop(parts);
        drop(stroke_scratch_res);
    }
    drop(used_in_region);
    drop(segments);
    drop(vertices);
    drop(tables_res);

    if fill_regions.is_empty() && stroke_paths.is_empty() {
        Ok(None)
    } else {
        Ok(Some(DecodedVectorNetwork {
            fill_regions,
            stroke_paths,
        }))
    }
}

pub(super) fn build_skia_stroke_for_export(stroke: &Stroke) -> SkiaStroke {
    let line_cap = match stroke.cap {
        StrokeCap::None | StrokeCap::LineArrow | StrokeCap::TriangleArrow => LineCap::Butt,
        StrokeCap::Round => LineCap::Round,
        StrokeCap::Square => LineCap::Square,
    };
    let line_join = match stroke.join {
        StrokeJoin::Miter => LineJoin::Miter,
        StrokeJoin::Bevel => LineJoin::Bevel,
        StrokeJoin::Round => LineJoin::Round,
    };
    let dash = if !stroke.dash_pattern.is_empty() {
        let mut arr: Vec<f32> = stroke
            .dash_pattern
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .collect();
        if arr.len() & 1 == 1 {
            let copy = arr.clone();
            arr.extend(copy);
        }
        StrokeDash::new(arr, 0.0)
    } else {
        None
    };
    SkiaStroke {
        width: stroke.weight.max(0.0),
        miter_limit: stroke.miter_limit.max(1.0),
        line_cap,
        line_join,
        dash,
    }
}

pub(super) fn expand_stroke_centerline_to_commands_blob(
    cmd: &str,
    stroke: &Stroke,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<Vec<u8>>> {
    let Some(path) = parse_svg_path_strict(cmd)? else {
        return Ok(None);
    };
    let mut ts_stroke = build_skia_stroke_for_export(stroke);
    let stroked = crate::raster::paint::dash_and_stroke_budgeted(
        &path,
        &stroke.dash_pattern,
        &mut ts_stroke,
        1.0,
        budget,
    )?;
    let arrow = crate::raster::paint::build_arrow_caps_path_budgeted(&path, stroke, 1.0, budget)?;
    let count_bytes = |p: &tiny_skia::Path| -> DesignResult<usize> {
        let mut n = 0_usize;
        for seg in p.segments() {
            let seg_bytes = match seg {
                PathSegment::MoveTo(_) | PathSegment::LineTo(_) => 9,
                PathSegment::QuadTo(_, _) => 17,
                PathSegment::CubicTo(_, _, _) => 25,
                PathSegment::Close => 1,
            };
            n = n.checked_add(seg_bytes).ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
        }
        Ok(n)
    };
    let mut byte_len = 0_usize;
    if let Some((ref p, _)) = stroked {
        byte_len = byte_len
            .checked_add(count_bytes(p)?)
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
    }
    if let Some((ref p, _)) = arrow {
        byte_len = byte_len
            .checked_add(count_bytes(p)?)
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
    }
    if byte_len == 0 {
        return Ok(None);
    }
    let _blob_scratch_res = budget.try_reserve(byte_len)?;
    let mut out = Vec::with_capacity(byte_len);
    if let Some((ref p, _)) = stroked {
        push_path_segments(&mut out, p);
    }
    if let Some((ref p, _)) = arrow {
        push_path_segments(&mut out, p);
    }
    Ok(Some(out))
}

pub(super) fn normalize_angle_deg(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let r = normalize_f32(deg);
    if (r + 180.0).abs() < 1e-4 { 180.0 } else { r }
}

pub(super) fn decompose_wire_transform(
    t: Transform2D,
    width: f32,
    height: f32,
    force_flip_xy: bool,
) -> (Transform2D, f32, bool, bool) {
    let col0_len2 = t.m00 * t.m00 + t.m10 * t.m10;
    let col1_len2 = t.m01 * t.m01 + t.m11 * t.m11;
    let dot = t.m00 * t.m01 + t.m10 * t.m11;
    let is_orthogonal =
        (col0_len2 - 1.0).abs() < 1e-3 && (col1_len2 - 1.0).abs() < 1e-3 && dot.abs() < 1e-3;
    if !is_orthogonal {
        let mut clean = t;
        clean.normalize();
        return (clean, 0.0, false, false);
    }

    let det = t.m00 * t.m11 - t.m01 * t.m10;
    let (rotation, flip_x, flip_y) = if det < 0.0 {
        let rot_fx = normalize_angle_deg((-t.m10).atan2(-t.m00).to_degrees());
        let rot_fy = normalize_angle_deg(t.m10.atan2(t.m00).to_degrees());
        if rot_fy.abs() < rot_fx.abs() {
            (rot_fy, false, true)
        } else {
            (rot_fx, true, false)
        }
    } else if force_flip_xy {
        let base_rot = normalize_angle_deg(t.m10.atan2(t.m00).to_degrees());
        let shifted = normalize_angle_deg(if base_rot > 0.0 {
            base_rot - 180.0
        } else {
            base_rot + 180.0
        });
        (shifted, true, true)
    } else {
        (
            normalize_angle_deg(t.m10.atan2(t.m00).to_degrees()),
            false,
            false,
        )
    };

    let w = if width.is_finite() {
        width.max(0.0)
    } else {
        0.0
    };
    let h = if height.is_finite() {
        height.max(0.0)
    } else {
        0.0
    };
    let mut residual = Transform2D::identity();
    if rotation.abs() > 1e-4 {
        let cx = w * 0.5;
        let cy = h * 0.5;
        let (sin, cos) = rotation.to_radians().sin_cos();
        let rot = Transform2D {
            m00: cos,
            m01: -sin,
            m02: cx - cx * cos + cy * sin,
            m10: sin,
            m11: cos,
            m12: cy - cx * sin - cy * cos,
        };
        residual = compose_transform2d(residual, rot);
    }
    if flip_x || flip_y {
        let sx = if flip_x { -1.0 } else { 1.0 };
        let sy = if flip_y { -1.0 } else { 1.0 };
        let tx = if flip_x { w } else { 0.0 };
        let ty = if flip_y { h } else { 0.0 };
        let flip = Transform2D {
            m00: sx,
            m01: 0.0,
            m02: tx,
            m10: 0.0,
            m11: sy,
            m12: ty,
        };
        residual = compose_transform2d(residual, flip);
    }

    let lx = if t.m02.is_finite() {
        normalize_f32(t.m02 - residual.m02)
    } else {
        0.0
    };
    let ly = if t.m12.is_finite() {
        normalize_f32(t.m12 - residual.m12)
    } else {
        0.0
    };
    let base = Transform2D {
        m02: lx,
        m12: ly,
        ..Transform2D::identity()
    };
    (base, rotation, flip_x, flip_y)
}

pub(super) fn compose_export_transform(
    node: &NodeRecord,
    tx: f32,
    ty: f32,
    w: f32,
    h: f32,
) -> Transform2D {
    build_local_transform2d(tx, ty, w, h, node)
}

pub(super) fn transforms_approx_eq(a: Transform2D, b: Transform2D) -> bool {
    (a.m00 - b.m00).abs() < 1e-4
        && (a.m01 - b.m01).abs() < 1e-4
        && (a.m02 - b.m02).abs() < 1e-4
        && (a.m10 - b.m10).abs() < 1e-4
        && (a.m11 - b.m11).abs() < 1e-4
        && (a.m12 - b.m12).abs() < 1e-4
}

pub(super) fn find_compiled_geometry<'a>(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    prepared: Option<&'a PreparedRenderData>,
) -> Option<&'a crate::ir::CompiledGeometry> {
    let prep = prepared?;
    if let Some(geom) = prep.geometries.get(occ_id) {
        return Some(geom);
    }
    if let Some(geom) = prep.geometries.get(&OccurrenceId::new(node.id.as_str())) {
        return Some(geom);
    }
    if let Some(sid) = &node.source_id
        && let Some(geom) = prep.geometries.get(&OccurrenceId::from_source(sid))
    {
        return Some(geom);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::decode_vector_network_blob;

    fn region_path(verts: &[(f32, f32)], segs: &[(u32, u32)], lp: &[u32]) -> String {
        let mut b = Vec::new();
        let u = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
        let f = |b: &mut Vec<u8>, v: f32| b.extend_from_slice(&v.to_le_bytes());
        for n in [verts.len() as u32, segs.len() as u32, 1] {
            u(&mut b, n);
        }
        for &(x, y) in verts {
            u(&mut b, 0);
            f(&mut b, x);
            f(&mut b, y);
        }
        for &(start, end) in segs {
            for v in [0, start, 0, 0, end, 0, 0] {
                u(&mut b, v);
            }
        }
        for v in [1, 1, lp.len() as u32]
            .into_iter()
            .chain(lp.iter().copied())
        {
            u(&mut b, v);
        }
        let (_, mut paths) = decode_vector_network_blob(&b, 1.0, 1.0).unwrap();
        assert_eq!(paths.len(), 1);
        paths.remove(0)
    }

    #[test]
    fn network_region_closes_only_when_loop_returns_to_start() {
        let v = [(0.0, 0.0), (10.0, 10.0), (20.0, 0.0)];
        let path = |segs: &[(u32, u32)], lp: &[u32]| region_path(&v, segs, lp);

        assert_eq!(path(&[(0, 1), (1, 2)], &[0, 1]), "M 0 0 L 10 10 L 20 0");
        assert_eq!(path(&[(1, 0), (1, 2)], &[0, 1]), "M 0 0 L 10 10 L 20 0");
        assert_eq!(path(&[(0, 1)], &[0]), "M 0 0 L 10 10");

        let triangle = "M 0 0 L 10 10 L 20 0 L 0 0 Z";
        assert_eq!(path(&[(0, 1), (1, 2), (2, 0)], &[0, 1, 2]), triangle);
        assert_eq!(path(&[(1, 0), (1, 2), (0, 2)], &[0, 1, 2]), triangle);
        assert_eq!(path(&[(0, 1), (0, 1)], &[0, 1]), "M 0 0 L 10 10 L 0 0 Z");
        assert_eq!(path(&[(1, 1)], &[0]), "M 10 10 L 10 10 Z");
        assert_eq!(
            path(&[(0, 1), (1, 0), (1, 2), (2, 1)], &[0, 1, 2, 3]),
            "M 10 10 L 0 0 L 10 10 L 20 0 L 10 10 Z"
        );
    }
}
