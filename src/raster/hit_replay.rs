//! Command-stack analysis and per-pass CPU replay helpers for [`super::hits_at`].

#[cfg(test)]
use std::ops::Range;

use tiny_skia::{Pixmap, Transform};

#[cfg(test)]
use super::HitGrid;
use super::window::{check_window_surface_limits, compute_probe_window};
use super::{HitState, SampleSet, UnresolvedMaskReason};
use crate::error::{DesignError, DesignResult};
use crate::ir::CapabilityDiagnostic;
use crate::raster::coverage::Passes;
use crate::raster::cpu::{CapturedMask, CpuReplayParams, TextureSourceMemo};
use crate::raster::display_list::{ClipScopeId, DisplayList, PaintCmd, ProvenanceId};
use crate::raster::exact::PASS_COUNT;
use crate::raster::paint::fill_background;
use crate::raster::surface::alloc_budgeted_pixmap;

#[derive(Debug, Clone, Copy)]
pub(super) struct CmdInfo {
    pub(super) node: Option<ProvenanceId>,
    pub(super) scope: Option<ClipScopeId>,
    pub(super) in_mask: bool,
}

#[derive(Debug, Clone, Copy)]
enum OpenKind {
    Subtree,
    Clip,
    Mask(Option<ClipScopeId>),
}

#[derive(Debug, Clone, Copy)]
struct OpenFrame {
    kind: OpenKind,
    node: Option<ProvenanceId>,
    scope: Option<ClipScopeId>,
    mask_depth: u32,
}

pub(super) struct AnalyzedList {
    pub(super) cmd_info: Vec<CmdInfo>,
    pub(super) inlined_child: Vec<Option<ProvenanceId>>,
}

#[cfg(test)]
struct BandLayout {
    band_w: u32,
    band_h: u32,
    pad_top: u32,
    shift_y: f32,
    kept_rows: Range<u32>,
    multi_band: bool,
    band_cull_pad_px: f32,
}

impl HitState<'_, '_> {
    pub(super) fn replay_mini_2x2(&mut self, probe_list: &DisplayList) -> DesignResult<SampleSet> {
        // Clear cached strokes so heap reuse across dropped probes cannot alias a prior probe.
        self.backend.clear_stroke_cache();
        let dx = -(f64::from(self.grid.pixel[0]) * 2.0) as f32;
        let dy = -(f64::from(self.grid.pixel[1]) * 2.0) as f32;
        let viewport_ts = Transform::from_translate(dx, dy).pre_concat(self.whole_ts);
        let mut diagnostics = Vec::new();
        let mut memo = TextureSourceMemo::new(probe_list);
        let mut samples = SampleSet::EMPTY;
        for pass in 0..PASS_COUNT {
            self.mini_2x2.data_mut().fill(0);
            let params = CpuReplayParams {
                viewport_ts,
                eff_scale: self.eff_scale,
                passes: Passes::One(pass),
                band_cull_active: false,
                band_cull_pad_px: 0.0,
            };
            self.backend.replay_into_pixmap_with_memo(
                probe_list,
                self.mini_2x2,
                params,
                &mut diagnostics,
                &mut memo,
            )?;
            samples = samples.union(sample_bits_from_pixmap(self.mini_2x2, [0, 0], pass));
        }
        Ok(samples)
    }

    pub(super) fn replay_standalone_window(
        &mut self,
        probe_list: &DisplayList,
    ) -> DesignResult<SampleSet> {
        let win = compute_probe_window(
            probe_list,
            0..probe_list.commands.len(),
            self.grid,
            self.whole_ts,
            self.eff_scale,
            false,
        );
        if win.is_target_2x2(self.grid.pixel) {
            return self.replay_mini_2x2(probe_list);
        }
        self.backend.clear_stroke_cache();
        let (mut surface, _res) = alloc_budgeted_pixmap(self.budget, win.width, win.height)?;
        let viewport_ts =
            Transform::from_translate(-(win.x0 as f32), -(win.y0 as f32)).pre_concat(self.whole_ts);
        let origin = [
            self.grid.pixel[0].saturating_mul(2) - win.x0,
            self.grid.pixel[1].saturating_mul(2) - win.y0,
        ];
        let mut diagnostics = Vec::new();
        let mut memo = TextureSourceMemo::new(probe_list);
        let mut samples = SampleSet::EMPTY;
        for pass in 0..PASS_COUNT {
            surface.data_mut().fill(0);
            let params = CpuReplayParams {
                viewport_ts,
                eff_scale: self.eff_scale,
                passes: Passes::One(pass),
                band_cull_active: false,
                band_cull_pad_px: 0.0,
            };
            self.backend.replay_into_pixmap_with_memo(
                probe_list,
                &mut surface,
                params,
                &mut diagnostics,
                &mut memo,
            )?;
            samples = samples.union(sample_bits_from_pixmap(&surface, origin, pass));
        }
        Ok(samples)
    }

    pub(super) fn replay_backdrop_mask_window(
        &mut self,
        prefix_end: usize,
    ) -> DesignResult<Result<SampleSet, UnresolvedMaskReason>> {
        let win = compute_probe_window(
            self.list,
            0..prefix_end,
            self.grid,
            self.whole_ts,
            self.eff_scale,
            true,
        );
        if let Err(reason) = check_window_surface_limits(win) {
            return Ok(Err(reason));
        }
        let (mut surface, _res) = match alloc_budgeted_pixmap(self.budget, win.width, win.height) {
            Ok(allocated) => allocated,
            Err(DesignError::LimitExceeded { limit, actual, max }) => {
                return Ok(Err(UnresolvedMaskReason::LimitExceeded {
                    limit,
                    actual,
                    max,
                }));
            }
            Err(err) => return Err(err),
        };
        let viewport_ts =
            Transform::from_translate(-(win.x0 as f32), -(win.y0 as f32)).pre_concat(self.whole_ts);
        let target_origin = [
            (self.grid.pixel[0].saturating_mul(2) - win.x0) as i32,
            (self.grid.pixel[1].saturating_mul(2) - win.y0) as i32,
        ];
        let mut diagnostics: Vec<CapabilityDiagnostic> = Vec::new();
        let mut memo = TextureSourceMemo::new(self.list);
        let mut samples = SampleSet::EMPTY;
        for pass in 0..PASS_COUNT {
            fill_background(&mut surface, self.list.background);
            let params = CpuReplayParams {
                viewport_ts,
                eff_scale: self.eff_scale,
                passes: Passes::One(pass),
                band_cull_active: false,
                band_cull_pad_px: 0.0,
            };
            let captured = match self.backend.replay_mask_prefix_window_with_memo(
                self.list,
                &mut surface,
                params,
                prefix_end,
                &mut diagnostics,
                &mut memo,
            ) {
                Ok(captured) => captured,
                Err(DesignError::LimitExceeded { limit, actual, max }) => {
                    return Ok(Err(UnresolvedMaskReason::LimitExceeded {
                        limit,
                        actual,
                        max,
                    }));
                }
                Err(err) => return Err(err),
            };
            if let Some(captured) = captured {
                samples = samples.union(sample_bits_from_captured(&captured, target_origin, pass));
            }
        }
        Ok(Ok(samples))
    }

    #[cfg(test)]
    pub(super) fn replay_standalone_band_for_test(
        &mut self,
        probe_list: &DisplayList,
        pad: u32,
    ) -> DesignResult<SampleSet> {
        self.backend.clear_stroke_cache();
        let layout = band_layout(self.grid, pad)?;
        let (mut band, _band_res) =
            alloc_budgeted_pixmap(self.budget, layout.band_w, layout.band_h)?;
        let viewport_ts = Transform::from_translate(0.0, layout.shift_y).pre_concat(self.whole_ts);
        let origin = [self.grid.pixel[0] * 2, layout.pad_top * 2];
        let mut diagnostics = Vec::new();
        let mut memo = TextureSourceMemo::new(probe_list);
        let mut samples = SampleSet::EMPTY;
        for pass in 0..PASS_COUNT {
            band.data_mut().fill(0);
            let params = CpuReplayParams {
                viewport_ts,
                eff_scale: self.eff_scale,
                passes: Passes::One(pass),
                band_cull_active: layout.multi_band,
                band_cull_pad_px: layout.band_cull_pad_px,
            };
            self.backend.replay_band_into_pixmap_with_memo(
                probe_list,
                &mut band,
                params,
                layout.kept_rows.clone(),
                &mut diagnostics,
                &mut memo,
            )?;
            samples = samples.union(sample_bits_from_pixmap(&band, origin, pass));
        }
        Ok(samples)
    }

    #[cfg(test)]
    pub(super) fn replay_backdrop_mask_band_for_test(
        &mut self,
        prefix_end: usize,
    ) -> DesignResult<SampleSet> {
        let layout = band_layout(self.grid, self.grid.halo_pad)?;
        let (mut band, _band_res) =
            alloc_budgeted_pixmap(self.budget, layout.band_w, layout.band_h)?;
        let viewport_ts = Transform::from_translate(0.0, layout.shift_y).pre_concat(self.whole_ts);
        let target_origin = [(self.grid.pixel[0] * 2) as i32, (layout.pad_top * 2) as i32];
        let mut diagnostics: Vec<CapabilityDiagnostic> = Vec::new();
        let mut memo = TextureSourceMemo::new(self.list);
        let mut samples = SampleSet::EMPTY;
        for pass in 0..PASS_COUNT {
            fill_background(&mut band, self.list.background);
            let params = CpuReplayParams {
                viewport_ts,
                eff_scale: self.eff_scale,
                passes: Passes::One(pass),
                band_cull_active: layout.multi_band,
                band_cull_pad_px: layout.band_cull_pad_px,
            };
            let captured = self.backend.replay_mask_prefix_band_with_memo(
                self.list,
                &mut band,
                params,
                layout.kept_rows.clone(),
                prefix_end,
                &mut diagnostics,
                &mut memo,
            )?;
            if let Some(captured) = captured {
                samples = samples.union(sample_bits_from_captured(&captured, target_origin, pass));
            }
        }
        Ok(samples)
    }
}

#[cfg(test)]
fn band_layout(grid: HitGrid, pad: u32) -> DesignResult<BandLayout> {
    let [px_w, px_h] = grid.size;
    let py = grid.pixel[1];
    let pad_top = pad.min(py);
    let pad_bottom = pad.min(px_h - 1 - py);
    let band_rows = pad_top.saturating_add(1).saturating_add(pad_bottom);
    let band_w = px_w
        .checked_mul(2)
        .ok_or_else(|| DesignError::Internal("2x band width overflow".to_owned()))?;
    let band_h = band_rows
        .checked_mul(2)
        .ok_or_else(|| DesignError::Internal("2x band height overflow".to_owned()))?;
    let shift_y = -((py - pad_top) as f32) * 2.0;
    let kept_rows = (pad_top * 2)..((pad_top + 1) * 2);
    let multi_band = band_rows < px_h;
    let band_cull_pad_px = if multi_band { (pad * 2) as f32 } else { 0.0 };
    Ok(BandLayout {
        band_w,
        band_h,
        pad_top,
        shift_y,
        kept_rows,
        multi_band,
        band_cull_pad_px,
    })
}

pub(super) fn analyze_commands(list: &DisplayList) -> DesignResult<AnalyzedList> {
    let cmd_len = list.commands.len();
    let mut node_at_begin = vec![None; cmd_len];
    let mut inlined_child = vec![None; list.nodes().len()];
    for (idx, row) in list.nodes().iter().enumerate() {
        let id = ProvenanceId(idx as u32);
        if row.is_inlined {
            if let Some(parent) = row.parent
                && let Some(slot) = inlined_child.get_mut(parent.0 as usize)
            {
                *slot = Some(id);
            }
        } else if let Some(slot) = node_at_begin.get_mut(row.commands.start as usize) {
            *slot = Some(id);
        }
    }

    let mut scope_at_cmd = vec![None; cmd_len];
    for (idx, scope) in list.clip_scopes().iter().enumerate() {
        if let Some(slot) = scope_at_cmd.get_mut(scope.command as usize) {
            *slot = Some(ClipScopeId(idx as u32));
        }
    }

    let mut cmd_info = Vec::with_capacity(cmd_len);
    let mut stack: Vec<OpenFrame> = Vec::new();
    let mut cur_node: Option<ProvenanceId> = None;
    let mut cur_scope: Option<ClipScopeId> = None;
    let mut mask_depth: u32 = 0;

    for (idx, cmd) in list.commands.iter().enumerate() {
        match cmd {
            PaintCmd::BeginSubtree { .. } => {
                stack.push(OpenFrame {
                    kind: OpenKind::Subtree,
                    node: cur_node,
                    scope: cur_scope,
                    mask_depth,
                });
                cur_node = node_at_begin[idx];
                cmd_info.push(CmdInfo {
                    node: cur_node,
                    scope: cur_scope,
                    in_mask: mask_depth > 0,
                });
            }
            PaintCmd::EndSubtree => {
                cmd_info.push(CmdInfo {
                    node: cur_node,
                    scope: cur_scope,
                    in_mask: mask_depth > 0,
                });
                let Some(OpenFrame {
                    kind: OpenKind::Subtree,
                    node,
                    scope,
                    mask_depth: saved,
                }) = stack.pop()
                else {
                    return Err(DesignError::Internal(format!(
                        "unmatched EndSubtree at command {idx}"
                    )));
                };
                (cur_node, cur_scope, mask_depth) = (node, scope, saved);
            }
            PaintCmd::PushClip { .. } => {
                stack.push(OpenFrame {
                    kind: OpenKind::Clip,
                    node: cur_node,
                    scope: cur_scope,
                    mask_depth,
                });
                cur_scope = scope_at_cmd[idx];
                cmd_info.push(CmdInfo {
                    node: cur_node,
                    scope: cur_scope,
                    in_mask: mask_depth > 0,
                });
            }
            PaintCmd::PopClip => {
                cmd_info.push(CmdInfo {
                    node: cur_node,
                    scope: cur_scope,
                    in_mask: mask_depth > 0,
                });
                let Some(OpenFrame {
                    kind: OpenKind::Clip,
                    node,
                    scope,
                    mask_depth: saved,
                }) = stack.pop()
                else {
                    return Err(DesignError::Internal(format!(
                        "unmatched PopClip at command {idx}"
                    )));
                };
                (cur_node, cur_scope, mask_depth) = (node, scope, saved);
            }
            PaintCmd::PushMaskGroup { .. } => {
                stack.push(OpenFrame {
                    kind: OpenKind::Mask(scope_at_cmd[idx]),
                    node: cur_node,
                    scope: cur_scope,
                    mask_depth,
                });
                mask_depth += 1;
                cmd_info.push(CmdInfo {
                    node: cur_node,
                    scope: cur_scope,
                    in_mask: true,
                });
            }
            PaintCmd::BeginMaskContent => {
                let Some(OpenFrame {
                    kind: OpenKind::Mask(scope_id),
                    node,
                    mask_depth: saved,
                    ..
                }) = stack.last()
                else {
                    return Err(DesignError::Internal(format!(
                        "unmatched BeginMaskContent at command {idx}"
                    )));
                };
                (cur_node, cur_scope, mask_depth) = (*node, *scope_id, *saved);
                cmd_info.push(CmdInfo {
                    node: cur_node,
                    scope: cur_scope,
                    in_mask: mask_depth > 0,
                });
            }
            PaintCmd::PopMaskGroup => {
                cmd_info.push(CmdInfo {
                    node: cur_node,
                    scope: cur_scope,
                    in_mask: mask_depth > 0,
                });
                let Some(OpenFrame {
                    kind: OpenKind::Mask(_),
                    node,
                    scope,
                    mask_depth: saved,
                }) = stack.pop()
                else {
                    return Err(DesignError::Internal(format!(
                        "unmatched PopMaskGroup at command {idx}"
                    )));
                };
                (cur_node, cur_scope, mask_depth) = (node, scope, saved);
            }
            _ => {
                cmd_info.push(CmdInfo {
                    node: cur_node,
                    scope: cur_scope,
                    in_mask: mask_depth > 0,
                });
            }
        }
    }

    if !stack.is_empty() {
        return Err(DesignError::Internal(
            "display list ended with unclosed subtree, clip, or mask".to_owned(),
        ));
    }

    Ok(AnalyzedList {
        cmd_info,
        inlined_child,
    })
}

fn sample_bits_from_pixmap(pixmap: &Pixmap, origin: [u32; 2], pass: usize) -> SampleSet {
    let mut set = SampleSet::EMPTY;
    for ly in 0..2_u32 {
        for lx in 0..2_u32 {
            if pixmap
                .pixel(origin[0] + lx, origin[1] + ly)
                .is_some_and(|px| px.alpha() > 0)
            {
                set.set((ly * 2 + lx) as usize, pass);
            }
        }
    }
    set
}

fn sample_bits_from_captured(
    captured: &CapturedMask,
    target_origin: [i32; 2],
    pass: usize,
) -> SampleSet {
    let mut set = SampleSet::EMPTY;
    let width = captured.mask.width();
    let height = captured.mask.height();
    let data = captured.mask.data();
    for ly in 0..2_i32 {
        let my = target_origin[1] + ly - captured.origin.1;
        if my < 0 || my as u32 >= height {
            continue;
        }
        let row = (my as usize) * (width as usize);
        for lx in 0..2_i32 {
            let mx = target_origin[0] + lx - captured.origin.0;
            if mx < 0 || mx as u32 >= width {
                continue;
            }
            if data[row + mx as usize] > 0 {
                set.set((ly * 2 + lx) as usize, pass);
            }
        }
    }
    set
}
