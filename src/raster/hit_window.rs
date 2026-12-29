//! Exact 2D read-window calculation for windowed hit-test probes.

use std::collections::BTreeMap;
use std::ops::Range;

use tiny_skia::Transform;

use super::{HitGrid, UnresolvedMaskReason};
use crate::ir::{BlurKernel, Transform2D};
use crate::limits::{MAX_CPU_RENDER_PIXELS, MAX_RENDER_EDGE};
use crate::raster::display_list::{BgBlurSpec, DisplayList, EffectSource, PaintCmd, PathId};
use crate::raster::effects::{lattice_blur_px, layer_blur_px, progressive_blur_px};
use crate::raster::exact::lattice::Lattice;
use crate::raster::layer_bounds::{Extent, Scene};
use crate::raster::transforms::skia_to_transform2d;

/// 2x-texel rectangle on the full canvas to allocate and replay for a probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ProbeWindow {
    pub(super) x0: u32,
    pub(super) y0: u32,
    pub(super) width: u32,
    pub(super) height: u32,
}

impl ProbeWindow {
    pub(super) fn is_target_2x2(self, pixel: [u32; 2]) -> bool {
        self.width == 2
            && self.height == 2
            && self.x0 == pixel[0].saturating_mul(2)
            && self.y0 == pixel[1].saturating_mul(2)
    }
}

pub(super) fn check_window_surface_limits(win: ProbeWindow) -> Result<(), UnresolvedMaskReason> {
    let max_edge = win.width.max(win.height);
    if max_edge > MAX_RENDER_EDGE {
        return Err(UnresolvedMaskReason::LimitExceeded {
            limit: "MAX_RENDER_EDGE",
            actual: u64::from(max_edge),
            max: u64::from(MAX_RENDER_EDGE),
        });
    }
    let pixels = u64::from(win.width).saturating_mul(u64::from(win.height));
    if pixels > MAX_CPU_RENDER_PIXELS {
        return Err(UnresolvedMaskReason::LimitExceeded {
            limit: "MAX_CPU_RENDER_PIXELS",
            actual: pixels,
            max: MAX_CPU_RENDER_PIXELS,
        });
    }
    Ok(())
}

/// Computes the smallest 2x-aligned canvas window containing all texels read by `range` for `grid.pixel`.
pub(super) fn compute_probe_window(
    dl: &DisplayList,
    range: Range<usize>,
    grid: HitGrid,
    whole_ts: Transform,
    eff_scale: f32,
    stop_at_enclosing_effect: bool,
) -> ProbeWindow {
    let full_w = i64::from(grid.size[0]).saturating_mul(2);
    let full_h = i64::from(grid.size[1]).saturating_mul(2);
    let full_box = [0_i64, 0, full_w, full_h];
    let tx0 = i64::from(grid.pixel[0]).saturating_mul(2);
    let ty0 = i64::from(grid.pixel[1]).saturating_mul(2);
    let mut needed = clamp_box([tx0, ty0, tx0 + 2, ty0 + 2], full_box);

    let kernel = grid.look.kernel;
    let whole_vp = skia_to_transform2d(whole_ts);
    let mut layer_stack: Vec<usize> = Vec::new();
    let mut pop_pair: BTreeMap<usize, usize> = BTreeMap::new();
    for idx in range.clone() {
        match dl.commands.get(idx) {
            Some(PaintCmd::PushIsolatedLayer { .. }) => layer_stack.push(idx),
            Some(PaintCmd::PopIsolatedLayer) => {
                if let Some(push_idx) = layer_stack.pop() {
                    pop_pair.insert(idx, push_idx);
                }
            }
            _ => {}
        }
    }

    let mut effective_start = range.start;
    if stop_at_enclosing_effect {
        for &push_idx in layer_stack.iter().rev() {
            if is_isolated_effect_layer(dl, push_idx, kernel, eff_scale) {
                effective_start = push_idx + 1;
                break;
            }
        }
    }

    let mut scene_cache: Option<Option<Scene<'_>>> = None;

    for idx in (effective_start..range.end).rev() {
        let Some(cmd) = dl.commands.get(idx) else {
            continue;
        };
        match cmd {
            PaintCmd::BackgroundBlur { spec, .. } => {
                expand_for_bg_blur(
                    &mut needed,
                    dl,
                    idx,
                    0,
                    spec,
                    whole_vp,
                    eff_scale,
                    kernel,
                    full_box,
                );
            }
            PaintCmd::PopIsolatedLayer => {
                if let Some(&push_idx) = pop_pair.get(&idx)
                    && let Some(PaintCmd::PushIsolatedLayer { bg_blurs, .. }) =
                        dl.commands.get(push_idx)
                {
                    for (slot, spec) in bg_blurs.iter().enumerate() {
                        expand_for_bg_blur(
                            &mut needed,
                            dl,
                            push_idx,
                            slot,
                            spec,
                            whole_vp,
                            eff_scale,
                            kernel,
                            full_box,
                        );
                    }
                }
            }
            PaintCmd::Glass { spec, .. } => {
                let cmd_box = path_canvas_box(dl, spec.path, spec.transform, whole_vp, full_box);
                if let Some(overlap) = intersect_box(needed, cmd_box) {
                    let [rx, ry] =
                        spec.params
                            .backdrop_reach_canvas_axes(eff_scale, whole_vp, spec.transform);
                    let pad_x = rx.ceil().clamp(0.0, 1e9) as i64 + 8;
                    let pad_y = ry.ceil().clamp(0.0, 1e9) as i64 + 8;
                    needed = union_box(
                        needed,
                        clamp_box(expand_box(overlap, pad_x, pad_y), full_box),
                    );
                }
            }
            PaintCmd::DropShadow {
                source,
                offset,
                radius,
                spread,
                ..
            }
            | PaintCmd::InnerShadow {
                source,
                offset,
                radius,
                spread,
                ..
            } => {
                let may_use_surface_shadow = matches!(source, EffectSource::Boolean(_))
                    || !radius.is_finite()
                    || *radius <= 0.0
                    || kernel == BlurKernel::Gaussian;
                if !may_use_surface_shadow {
                    continue;
                }
                let scene = scene_cache.get_or_insert_with(|| {
                    Scene::new(dl, whole_vp, (eff_scale, kernel), [MAX_RENDER_EDGE; 2])
                });
                let shadow_extent = match scene.as_ref() {
                    Some(scene) => scene.shadow(source, *offset, *radius, *spread),
                    None => Extent::Unknown,
                };
                let cmd_box = match shadow_extent {
                    Extent::Empty => continue,
                    Extent::Unknown => full_box,
                    Extent::Known(scene_box) => match Extent::mapped(&whole_vp, scene_box) {
                        Extent::Empty => continue,
                        Extent::Unknown => full_box,
                        Extent::Known([x0, y0, x1, y1]) => [
                            x0.floor().clamp(-1e9, 1e9) as i64 - 2,
                            y0.floor().clamp(-1e9, 1e9) as i64 - 2,
                            x1.ceil().clamp(-1e9, 1e9) as i64 + 2,
                            y1.ceil().clamp(-1e9, 1e9) as i64 + 2,
                        ],
                    },
                };
                if let Some(overlap) = intersect_box(needed, cmd_box) {
                    let ox = (f64::from(offset[0]).abs() * f64::from(eff_scale))
                        .ceil()
                        .clamp(0.0, 1e9) as i64;
                    let oy = (f64::from(offset[1]).abs() * f64::from(eff_scale))
                        .ceil()
                        .clamp(0.0, 1e9) as i64;
                    let sp = (f64::from(spread.abs()) * f64::from(eff_scale))
                        .ceil()
                        .clamp(0.0, 1e9) as i64;
                    let br = if radius.is_finite() && *radius > 0.0 {
                        lattice_blur_px(kernel, *radius, eff_scale)
                            .ceil()
                            .clamp(0.0, 1e9) as i64
                    } else {
                        0
                    };
                    needed = union_box(
                        needed,
                        clamp_box(
                            expand_box(overlap, ox + sp + br + 4, oy + sp + br + 4),
                            full_box,
                        ),
                    );
                }
            }
            _ => {}
        }
    }

    // Align to whole 1x pixel (even 2x texel) boundaries so phase matches banded replay.
    let x0 = (needed[0] & !1).clamp(0, full_w.saturating_sub(2));
    let y0 = (needed[1] & !1).clamp(0, full_h.saturating_sub(2));
    let x1 = ((needed[2] + 1) & !1).clamp(x0 + 2, full_w);
    let y1 = ((needed[3] + 1) & !1).clamp(y0 + 2, full_h);
    ProbeWindow {
        x0: x0 as u32,
        y0: y0 as u32,
        width: (x1 - x0) as u32,
        height: (y1 - y0) as u32,
    }
}

fn is_isolated_effect_layer(
    dl: &DisplayList,
    idx: usize,
    kernel: BlurKernel,
    eff_scale: f32,
) -> bool {
    let Some(PaintCmd::PushIsolatedLayer {
        layer_blur_radius, ..
    }) = dl.commands.get(idx)
    else {
        return false;
    };
    dl.texture_layer(idx).is_some()
        || dl
            .progressive_layer_blur(idx)
            .is_some_and(|spec| progressive_blur_px(kernel, spec, eff_scale) > 0)
        || layer_blur_radius.is_some_and(|r| layer_blur_px(kernel, r, eff_scale) > 0)
}

#[allow(clippy::too_many_arguments)]
fn expand_for_bg_blur(
    needed: &mut [i64; 4],
    dl: &DisplayList,
    cmd_idx: usize,
    slot: usize,
    spec: &BgBlurSpec,
    whole_vp: Transform2D,
    eff_scale: f32,
    kernel: BlurKernel,
    full_box: [i64; 4],
) {
    let reach = if let Some(prog) = dl.progressive_bg_blur(cmd_idx, slot) {
        let px = progressive_blur_px(kernel, prog, eff_scale);
        if px == 0 {
            return;
        }
        i64::from(px) + 4
    } else if spec.radius.is_finite() && spec.radius > 0.0 {
        let rad = f64::from(spec.radius) * f64::from(eff_scale);
        let l1 = Lattice::of_glass(kernel, rad, false, spec.is_in_round_clip);
        let l2 = Lattice::of_glass(kernel, rad, spec.is_rect, spec.is_in_round_clip);
        let cell = l1.cell_texels().max(l2.cell_texels()).ceil() as i64;
        lattice_blur_px(kernel, spec.radius, eff_scale)
            .ceil()
            .clamp(0.0, 1e9) as i64
            + cell * 2
            + 4
    } else {
        return;
    };
    let cmd_box = path_canvas_box(dl, spec.path, spec.transform, whole_vp, full_box);
    if let Some(overlap) = intersect_box(*needed, cmd_box) {
        *needed = union_box(
            *needed,
            clamp_box(expand_box(overlap, reach, reach), full_box),
        );
    }
}

fn path_canvas_box(
    dl: &DisplayList,
    path_id: PathId,
    transform: Transform2D,
    whole_vp: Transform2D,
    full_box: [i64; 4],
) -> [i64; 4] {
    let Some(path) = dl.path(path_id) else {
        return full_box;
    };
    if path.is_empty() {
        return [0, 0, 0, 0];
    }
    let scene_box = path.bounds.map(f64::from);
    let combined = compose_transform2d(whole_vp, transform);
    match Extent::mapped(&combined, scene_box) {
        Extent::Empty => [0, 0, 0, 0],
        Extent::Unknown => full_box,
        Extent::Known([x0, y0, x1, y1]) => [
            x0.floor().clamp(-1e9, 1e9) as i64 - 2,
            y0.floor().clamp(-1e9, 1e9) as i64 - 2,
            x1.ceil().clamp(-1e9, 1e9) as i64 + 2,
            y1.ceil().clamp(-1e9, 1e9) as i64 + 2,
        ],
    }
}

fn compose_transform2d(a: Transform2D, b: Transform2D) -> Transform2D {
    Transform2D {
        m00: a.m00 * b.m00 + a.m01 * b.m10,
        m01: a.m00 * b.m01 + a.m01 * b.m11,
        m02: a.m00 * b.m02 + a.m01 * b.m12 + a.m02,
        m10: a.m10 * b.m00 + a.m11 * b.m10,
        m11: a.m10 * b.m01 + a.m11 * b.m11,
        m12: a.m10 * b.m02 + a.m11 * b.m12 + a.m12,
    }
}

fn intersect_box(a: [i64; 4], b: [i64; 4]) -> Option<[i64; 4]> {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = a[2].min(b[2]);
    let y1 = a[3].min(b[3]);
    (x0 < x1 && y0 < y1).then_some([x0, y0, x1, y1])
}

fn union_box(a: [i64; 4], b: [i64; 4]) -> [i64; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn expand_box(b: [i64; 4], rx: i64, ry: i64) -> [i64; 4] {
    [
        b[0].saturating_sub(rx),
        b[1].saturating_sub(ry),
        b[2].saturating_add(rx),
        b[3].saturating_add(ry),
    ]
}

fn clamp_box(b: [i64; 4], limit: [i64; 4]) -> [i64; 4] {
    [
        b[0].clamp(limit[0], limit[2]),
        b[1].clamp(limit[1], limit[3]),
        b[2].clamp(limit[0], limit[2]),
        b[3].clamp(limit[1], limit[3]),
    ]
}
