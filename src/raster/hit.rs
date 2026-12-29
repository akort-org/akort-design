//! Which nodes of a display list cover a pixel.

use tiny_skia::{Pixmap, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{BlurLook, FigmaRounding, NodeKind};
use crate::limits::RequestMemoryBudget;
use crate::traits::AssetLookup;

use super::cpu::CpuTinySkiaBackend;
use super::display_list::{ClipScopeId, DisplayList, PaintCmd, Probe, ProbeOutcome, ProvenanceId};
#[cfg(test)]
use super::exact::PASS_COUNT;
use super::layer_bounds::{Extent, Toucher};
use super::supersample::set_up_replay;
use super::surface::alloc_budgeted_pixmap;
use super::transforms::skia_to_transform2d;

#[path = "hit_replay.rs"]
mod replay;
#[path = "hit_window.rs"]
mod window;

use replay::analyze_commands;

/// Bit `4 * texel + pass` of the 16 samples of one pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SampleSet(u16);

impl SampleSet {
    const EMPTY: Self = Self(0);
    const ALL: Self = Self(u16::MAX);

    fn is_empty(self) -> bool {
        self.0 == 0
    }

    fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    fn set(&mut self, texel: usize, pass: usize) {
        self.0 |= 1_u16 << (4 * texel + pass);
    }
}

/// The pixel, and the picture that `render` makes for the same request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct HitGrid {
    pub(crate) pixel: [u32; 2],
    pub(crate) size: [u32; 2],
    pub(crate) scale: f32,
    pub(crate) rounding: FigmaRounding,
    pub(crate) look: BlurLook,
    pub(crate) halo_pad: u32,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct HitWork {
    pub(crate) scanned: usize,
    pub(crate) candidates: usize,
    /// Commands replayed for the samples of candidates.
    pub(crate) drawn: usize,
    /// Commands replayed for the samples of masks, with those of the masks inside them, once for each pass.
    pub(crate) mask_drawn: usize,
}

/// Why a backdrop-dependent mask scope could not be evaluated on a single surface within budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnresolvedMaskReason {
    LimitExceeded {
        limit: &'static str,
        actual: u64,
        max: u64,
    },
}

/// Backdrop-dependent mask scope whose coverage was treated as open because its reads exceeded limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UnresolvedMask {
    pub(crate) scope: ClipScopeId,
    pub(crate) reason: UnresolvedMaskReason,
}

/// Outcome of [`hits_at`]: hits front-to-back and any unresolved backdrop masks.
#[derive(Debug, Default)]
pub(crate) struct HitResult {
    pub(crate) hits: Vec<ProvenanceId>,
    #[cfg(test)]
    pub(crate) work: HitWork,
    pub(crate) unresolved_masks: Vec<UnresolvedMask>,
}

/// Front-to-back nodes covering one pixel of `list` on the 16-sample 2x CPU grid, up to `limit`.
pub(crate) fn hits_at(
    list: &DisplayList,
    grid: HitGrid,
    limit: usize,
    assets: &dyn AssetLookup,
    budget: &RequestMemoryBudget,
) -> DesignResult<HitResult> {
    #[cfg(test)]
    let mut work = HitWork::default();
    if limit == 0
        || list.nodes().is_empty()
        || list.commands.is_empty()
        || !grid.scale.is_finite()
        || grid.scale <= 0.0
        || grid.size[0] == 0
        || grid.size[1] == 0
        || grid.pixel[0] >= grid.size[0]
        || grid.pixel[1] >= grid.size[1]
    {
        return Ok(HitResult::default());
    }

    let analyzed = analyze_commands(list)?;
    let mut backend = CpuTinySkiaBackend::new(assets, budget.clone());
    let (whole_ts, eff_scale) =
        set_up_replay(&mut backend, list, grid.scale, 2, grid.rounding, grid.look);

    let inv_scale = 1.0 / f64::from(grid.scale);
    // One 2x texel of slack prevents f32 boundary rounding from rejecting a touching command.
    let slack = 1.0 / f64::from(eff_scale);
    let [cx0, cy0, cx1, cy1] = list.crop_bounds;
    let pixel_area = [
        f64::from(cx0) + f64::from(grid.pixel[0]) * inv_scale - slack,
        f64::from(cy0) + f64::from(grid.pixel[1]) * inv_scale - slack,
        f64::from(cx0) + f64::from(grid.pixel[0] + 1) * inv_scale + slack,
        f64::from(cy0) + f64::from(grid.pixel[1] + 1) * inv_scale + slack,
    ];
    let canvas_scene = [
        cx0,
        cy0,
        cx1.max(cx0 + grid.size[0] as f32 / grid.scale),
        cy1.max(cy0 + grid.size[1] as f32 / grid.scale),
    ];

    let target_2x = [
        grid.size[0].saturating_mul(2),
        grid.size[1].saturating_mul(2),
    ];
    backend.hit_full_canvas = Some(target_2x);
    let mut toucher = Toucher::new(
        list,
        skia_to_transform2d(whole_ts),
        (eff_scale, grid.look.kernel),
        target_2x,
        pixel_area,
    );

    let (mut mini_2x2, _mini_res) = alloc_budgeted_pixmap(budget, 2, 2)?;
    let mut unresolved_masks = Vec::new();
    let mut state = HitState {
        list,
        grid,
        whole_ts,
        eff_scale,
        canvas_scene,
        budget,
        backend: &mut backend,
        mini_2x2: &mut mini_2x2,
        scope_cache: vec![None; list.clip_scopes().len()],
        unresolved_masks: &mut unresolved_masks,
        #[cfg(test)]
        work: &mut work,
    };

    let mut hit_nodes = vec![false; list.nodes().len()];
    let mut hits = Vec::new();

    for idx in (0..list.commands.len()).rev() {
        if hits.len() >= limit {
            break;
        }
        #[cfg(test)]
        {
            state.work.scanned += 1;
        }
        let info = analyzed.cmd_info[idx];
        if info.in_mask {
            continue;
        }
        let Some(owner) = info.node else {
            continue;
        };

        let cmd = &list.commands[idx];
        if matches!(cmd, PaintCmd::EndSubtree) {
            let row = &list.nodes()[owner.0 as usize];
            if !is_box_hit_kind(row.kind) || hit_nodes[owner.0 as usize] {
                continue;
            }
            if state.scope_known_empty(row.clip)
                || !box_may_touch_pixel(row.transform, row.size, pixel_area)
            {
                continue;
            }
            let ProbeOutcome::List(probe_list) = list.probe(Probe::Box(owner), budget)? else {
                continue;
            };
            #[cfg(test)]
            {
                state.work.candidates += 1;
            }
            let samples = state.eval_candidate(&probe_list)?;
            if samples.is_empty() {
                continue;
            }
            let allowed = state.eval_scope(row.clip)?;
            if samples.intersects(allowed) {
                hit_nodes[owner.0 as usize] = true;
                hits.push(owner);
            }
            continue;
        }

        if !may_have_hit_surface(cmd) {
            continue;
        }
        let target_node = if matches!(cmd, PaintCmd::DropShadow { .. }) {
            analyzed.inlined_child[owner.0 as usize].unwrap_or(owner)
        } else {
            owner
        };
        if hit_nodes[target_node.0 as usize]
            || state.scope_known_empty(info.scope)
            || !toucher.touches(cmd)
        {
            continue;
        }
        let probe_list = match list.probe(Probe::Command(idx as u32), budget)? {
            ProbeOutcome::List(probed) => probed,
            ProbeOutcome::NoSurface => continue,
            ProbeOutcome::BackdropMask { .. } => {
                return Err(DesignError::Internal(format!(
                    "command probe {idx} unexpectedly returned BackdropMask"
                )));
            }
        };
        #[cfg(test)]
        {
            state.work.candidates += 1;
        }
        let samples = state.eval_candidate(&probe_list)?;
        if samples.is_empty() {
            continue;
        }
        let allowed = state.eval_scope(info.scope)?;
        if samples.intersects(allowed) {
            hit_nodes[target_node.0 as usize] = true;
            hits.push(target_node);
        }
    }

    Ok(HitResult {
        hits,
        #[cfg(test)]
        work,
        unresolved_masks,
    })
}

struct HitState<'a, 'b> {
    list: &'a DisplayList,
    grid: HitGrid,
    whole_ts: Transform,
    eff_scale: f32,
    canvas_scene: [f32; 4],
    budget: &'a RequestMemoryBudget,
    backend: &'b mut CpuTinySkiaBackend<'a>,
    mini_2x2: &'b mut Pixmap,
    scope_cache: Vec<Option<SampleSet>>,
    unresolved_masks: &'b mut Vec<UnresolvedMask>,
    #[cfg(test)]
    work: &'b mut HitWork,
}

impl HitState<'_, '_> {
    fn scope_known_empty(&self, scope: Option<ClipScopeId>) -> bool {
        let Some(id) = scope else {
            return false;
        };
        self.scope_cache
            .get(id.0 as usize)
            .and_then(|cached| *cached)
            .is_some_and(SampleSet::is_empty)
    }

    fn eval_candidate(&mut self, probe_list: &DisplayList) -> DesignResult<SampleSet> {
        let samples = self.replay_mini_2x2(probe_list)?;
        #[cfg(test)]
        {
            self.work.drawn += probe_list.commands.len() * PASS_COUNT;
        }
        Ok(samples)
    }

    fn eval_scope(&mut self, scope: Option<ClipScopeId>) -> DesignResult<SampleSet> {
        let Some(innermost) = scope else {
            return Ok(SampleSet::ALL);
        };
        let scopes = self.list.clip_scopes();
        let mut pending = Vec::new();
        let mut cur = Some(innermost);
        let mut base = SampleSet::ALL;
        while let Some(id) = cur {
            let idx = id.0 as usize;
            let Some(row) = scopes.get(idx) else {
                return Err(DesignError::Internal(format!(
                    "display list has no clip scope {}",
                    id.0
                )));
            };
            if let Some(cached) = self.scope_cache[idx] {
                base = cached;
                break;
            }
            if pending.len() >= scopes.len() {
                return Err(DesignError::Internal(format!(
                    "cycle in clip_scopes at scope {}",
                    id.0
                )));
            }
            pending.push(id);
            cur = row.parent;
        }

        let mut allowed = base;
        for id in pending.into_iter().rev() {
            if allowed.is_empty() {
                self.scope_cache[id.0 as usize] = Some(SampleSet::EMPTY);
                continue;
            }
            let outcome = self.list.probe(
                Probe::Scope {
                    scope: id,
                    canvas: self.canvas_scene,
                },
                self.budget,
            )?;
            let own = match outcome {
                ProbeOutcome::NoSurface => SampleSet::EMPTY,
                ProbeOutcome::List(probe_list) => {
                    let samples = self.replay_standalone_window(&probe_list)?;
                    #[cfg(test)]
                    {
                        self.work.mask_drawn += probe_list.commands.len() * PASS_COUNT;
                    }
                    samples
                }
                ProbeOutcome::BackdropMask { prefix } => {
                    let prefix_end = usize::try_from(prefix.end).map_err(|_| {
                        DesignError::Internal(format!(
                            "backdrop mask prefix end {} does not fit usize",
                            prefix.end
                        ))
                    })?;
                    let samples = match self.replay_backdrop_mask_window(prefix_end)? {
                        Ok(samples) => samples,
                        Err(reason) => {
                            self.unresolved_masks
                                .push(UnresolvedMask { scope: id, reason });
                            SampleSet::ALL
                        }
                    };
                    #[cfg(test)]
                    {
                        self.work.mask_drawn += prefix.len() * PASS_COUNT;
                    }
                    samples
                }
            };
            allowed = allowed.intersect(own);
            self.scope_cache[id.0 as usize] = Some(allowed);
        }
        Ok(allowed)
    }
}

fn is_box_hit_kind(kind: NodeKind) -> bool {
    matches!(kind, NodeKind::Text | NodeKind::TextPath | NodeKind::Icon)
}

fn may_have_hit_surface(cmd: &PaintCmd) -> bool {
    matches!(
        cmd,
        PaintCmd::FillPath { .. }
            | PaintCmd::StrokePath { .. }
            | PaintCmd::FillBoolean { .. }
            | PaintCmd::StrokeBoolean { .. }
            | PaintCmd::DrawSvgIcon { .. }
            | PaintCmd::DrawInlineImage { .. }
            | PaintCmd::DropShadow { .. }
    )
}

fn box_may_touch_pixel(
    transform: crate::ir::Transform2D,
    size: [f32; 2],
    pixel_area: [f64; 4],
) -> bool {
    let [w, h] = size;
    if w.is_finite() && h.is_finite() && (w <= 0.0 || h <= 0.0) {
        return false;
    }
    match Extent::mapped(&transform, [0.0, 0.0, f64::from(w), f64::from(h)]) {
        Extent::Empty => false,
        Extent::Unknown => true,
        Extent::Known([x0, y0, x1, y1]) => {
            let [left, top, right, bottom] = pixel_area;
            x0 <= right && left <= x1 && y0 <= bottom && top <= y1
        }
    }
}

#[cfg(test)]
#[path = "hit_backdrop_tests.rs"]
mod backdrop_tests;
#[cfg(test)]
#[path = "hit_coverage_tests.rs"]
mod coverage_tests;
#[cfg(test)]
#[path = "hit_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "hit_window_tests.rs"]
mod window_tests;
