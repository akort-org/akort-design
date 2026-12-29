//! Command-stack analysis and per-pass CPU replay helpers for [`super::hits_at`].

use std::ops::Range;

use tiny_skia::Transform;

use super::window::{ProbeWindow, is_in_effect_layer, probe_window};
use super::{HitState, SampleAlphas, UnprovenReason};
use crate::error::{DesignError, DesignResult};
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

/// What a probe draws.
#[derive(Debug, Clone)]
pub(super) enum ProbeSource<'d> {
    /// All of a list made for the probe.
    List(&'d DisplayList),
    /// The recorded list up to the end of a mask's source, with `kept` the rows of the window that must be exact.
    MaskPrefix { end: usize, kept: Range<u32> },
}

impl<'d> HitState<'d, '_> {
    /// The samples of a list made for a probe, or why they cannot be known.
    pub(super) fn probe_list(
        &mut self,
        probe: &DisplayList,
    ) -> DesignResult<Result<SampleAlphas, UnprovenReason>> {
        let all = 0..probe.commands.len();
        match probe_window(probe, all, self.grid, self.whole_ts, self.eff_scale) {
            Ok(window) => or_unproven(self.samples(ProbeSource::List(probe), window)),
            Err(reason) => Ok(Err(reason)),
        }
    }

    /// The samples that a mask over the backdrop lets through, or why they cannot be known.
    pub(super) fn probe_backdrop_mask(
        &mut self,
        end: usize,
    ) -> DesignResult<Result<SampleAlphas, UnprovenReason>> {
        if is_in_effect_layer(self.list, end, self.grid.look.kernel, self.eff_scale) {
            return Ok(Err(UnprovenReason::InEffectLayer));
        }
        let window = match probe_window(self.list, 0..end, self.grid, self.whole_ts, self.eff_scale)
        {
            Ok(window) => window,
            Err(reason) => return Ok(Err(reason)),
        };
        let first = self.grid.pixel[1] * 2 - window.origin[1];
        let kept = first..first + 2;
        or_unproven(self.samples(ProbeSource::MaskPrefix { end, kept }, window))
    }

    fn samples(
        &mut self,
        source: ProbeSource<'_>,
        window: ProbeWindow,
    ) -> DesignResult<SampleAlphas> {
        let [x, y] = self.grid.pixel.map(|at| at * 2);
        let mut samples = SampleAlphas::default();
        self.draw(source, window, |pass, alpha_at| {
            for texel in 0..4_u32 {
                samples[4 * texel as usize + pass] = alpha_at([x + texel % 2, y + texel / 2]);
            }
        })?;
        Ok(samples)
    }

    /// Draws `source` on `window` once for each pass. `read` gets the pass and the alpha of any texel of the canvas in the window.
    pub(super) fn draw(
        &mut self,
        source: ProbeSource<'_>,
        window: ProbeWindow,
        mut read: impl FnMut(usize, &dyn Fn([u32; 2]) -> u8),
    ) -> DesignResult<()> {
        // Another probe may have had its paths at the same address.
        self.backend.clear_stroke_cache();
        let ([x, y], [width, height]) = (window.origin, window.size);
        let (mut surface, _res) = alloc_budgeted_pixmap(self.budget, width, height)?;
        let viewport_ts =
            Transform::from_translate(-(x as f32), -(y as f32)).pre_concat(self.whole_ts);
        let mut diagnostics = Vec::new();
        let mut memo = TextureSourceMemo::new(match &source {
            ProbeSource::List(probe) => probe,
            ProbeSource::MaskPrefix { .. } => self.list,
        });
        for pass in 0..PASS_COUNT {
            let params = CpuReplayParams {
                viewport_ts,
                eff_scale: self.eff_scale,
                passes: Passes::One(pass),
                band_cull_active: false,
                band_cull_pad_px: 0.0,
            };
            match &source {
                ProbeSource::List(probe) => {
                    surface.data_mut().fill(0);
                    self.backend.replay_into_pixmap_with_memo(
                        probe,
                        &mut surface,
                        params,
                        &mut diagnostics,
                        &mut memo,
                    )?;
                    read(pass, &|[at_x, at_y]| {
                        surface
                            .pixel(at_x - x, at_y - y)
                            .map_or(0, |found| found.alpha())
                    });
                }
                ProbeSource::MaskPrefix { end, kept } => {
                    fill_background(&mut surface, self.list.background);
                    let captured = self.backend.replay_mask_prefix_band_with_memo(
                        self.list,
                        &mut surface,
                        params,
                        kept.clone(),
                        *end,
                        &mut diagnostics,
                        &mut memo,
                    )?;
                    read(pass, &|[at_x, at_y]| {
                        let captured = captured.as_ref();
                        captured.map_or(0, |mask| alpha_of(mask, [at_x - x, at_y - y]))
                    });
                }
            }
        }
        Ok(())
    }
}

/// Turns a limit into the reason why there is no exact answer; every other error stays one.
pub(super) fn or_unproven<T>(found: DesignResult<T>) -> DesignResult<Result<T, UnprovenReason>> {
    match found {
        Ok(found) => Ok(Ok(found)),
        Err(DesignError::LimitExceeded { limit, actual, max }) => {
            Ok(Err(UnprovenReason::Limit { limit, actual, max }))
        }
        Err(error) => Err(error),
    }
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

fn alpha_of(captured: &CapturedMask, at: [u32; 2]) -> u8 {
    let (width, height) = (captured.mask.width(), captured.mask.height());
    let (x, y) = (
        at[0] as i32 - captured.origin.0,
        at[1] as i32 - captured.origin.1,
    );
    // Nothing of the mask lies outside its surface.
    if !(0..width as i32).contains(&x) || !(0..height as i32).contains(&y) {
        return 0;
    }
    captured.mask.data()[y as usize * width as usize + x as usize]
}
