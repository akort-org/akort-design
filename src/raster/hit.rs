//! Which nodes of a display list cover a pixel.

use tiny_skia::Transform;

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
use super::transforms::skia_to_transform2d;

#[path = "hit_replay.rs"]
mod replay;
#[path = "hit_window.rs"]
mod window;

use replay::{analyze_commands, or_unproven};

/// Bit `4 * texel + pass` of the 16 samples of one pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SampleSet(u16);

/// How much of each sample is covered, in the order of the bits of [`SampleSet`].
type SampleAlphas = [u8; 16];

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

    fn covered(alphas: SampleAlphas) -> Self {
        let bits = alphas.iter().enumerate();
        Self(bits.fold(0, |set, (bit, alpha)| set | u16::from(*alpha > 0) << bit))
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

/// Why the samples of a node or a mask are not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnprovenReason {
    /// Drawing what they depend on takes more than one surface or the budget holds.
    Limit {
        limit: &'static str,
        actual: u64,
        max: u64,
    },
    /// The mask reads the backdrop inside a layer with a blur or a texture, which the replay draws in a picture of its own.
    InEffectLayer,
    /// The replay cuts its work area at the edge of the canvas, and the window does not span the canvas.
    DependsOnCanvasEdge,
}

impl std::fmt::Display for UnprovenReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Limit { limit, actual, max } => {
                write!(f, "drawing it for this pixel exceeds {limit} ({actual} > {max})")
            }
            Self::InEffectLayer => f.write_str(
                "it reads the backdrop inside a layer with a blur, a progressive blur or a texture",
            ),
            Self::DependsOnCanvasEdge => f.write_str(
                "a stroke or an inner shadow is so large that its shape depends on the edge of the picture",
            ),
        }
    }
}

/// What could not be checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnprovenPart {
    /// A hit that counts because its bounds cover the pixel.
    Node(ProvenanceId),
    /// A clip or a mask that counts as open.
    Scope(ClipScopeId),
}

/// Outcome of [`hits_at`]: hits front-to-back, and the parts that were not checked exactly, each once.
#[derive(Debug, Default)]
pub(crate) struct HitResult {
    pub(crate) hits: Vec<ProvenanceId>,
    #[cfg(test)]
    pub(crate) work: HitWork,
    pub(crate) unproven: Vec<(UnprovenPart, UnprovenReason)>,
}

/// Front-to-back nodes covering one pixel of `list` on the 16-sample 2x CPU grid, up to `limit`.
///
/// What cannot be checked exactly never hides a node: it counts as covering, and is listed in [`HitResult::unproven`].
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
    let mut toucher = Toucher::new(
        list,
        skia_to_transform2d(whole_ts),
        (eff_scale, grid.look.kernel),
        target_2x,
        pixel_area,
    );

    let mut state = HitState {
        list,
        grid,
        whole_ts,
        eff_scale,
        canvas_scene,
        budget,
        backend: &mut backend,
        scope_cache: vec![None; list.clip_scopes().len()],
        unproven: Vec::new(),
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
            if state.is_hit(Probe::Box(owner), owner, row.clip)? {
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
        if state.is_hit(Probe::Command(idx as u32), target_node, info.scope)? {
            hit_nodes[target_node.0 as usize] = true;
            hits.push(target_node);
        }
    }

    Ok(HitResult {
        hits,
        unproven: state.unproven,
        #[cfg(test)]
        work,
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
    scope_cache: Vec<Option<SampleSet>>,
    unproven: Vec<(UnprovenPart, UnprovenReason)>,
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

    /// Whether `part` of `node` covers a sample that `scope` lets through. Its bounds are known to cover the pixel.
    fn is_hit(
        &mut self,
        part: Probe,
        node: ProvenanceId,
        scope: Option<ClipScopeId>,
    ) -> DesignResult<bool> {
        let own = match or_unproven(self.list.probe(part, self.budget))? {
            Ok(ProbeOutcome::List(probe)) => {
                #[cfg(test)]
                {
                    self.work.candidates += 1;
                    self.work.drawn += probe.commands.len() * PASS_COUNT;
                }
                self.probe_list(&probe)?.map(SampleSet::covered)
            }
            Ok(ProbeOutcome::NoSurface) => return Ok(false),
            Ok(ProbeOutcome::BackdropMask { .. }) => {
                return Err(DesignError::Internal(
                    "the probe of a node unexpectedly returned a mask".to_owned(),
                ));
            }
            Err(reason) => Err(reason),
        };
        let samples = own.unwrap_or(SampleSet::ALL);
        if samples.is_empty() || !samples.intersects(self.eval_scope(scope)?) {
            return Ok(false);
        }
        if let Err(reason) = own {
            self.unproven.push((UnprovenPart::Node(node), reason));
        }
        Ok(true)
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
            let part = Probe::Scope {
                scope: id,
                canvas: self.canvas_scene,
            };
            let own = match or_unproven(self.list.probe(part, self.budget))? {
                Ok(ProbeOutcome::NoSurface) => Ok(SampleSet::EMPTY),
                Ok(ProbeOutcome::List(probe)) => {
                    #[cfg(test)]
                    {
                        self.work.mask_drawn += probe.commands.len() * PASS_COUNT;
                    }
                    self.probe_list(&probe)?.map(SampleSet::covered)
                }
                Ok(ProbeOutcome::BackdropMask { prefix }) => {
                    #[cfg(test)]
                    {
                        self.work.mask_drawn += prefix.len() * PASS_COUNT;
                    }
                    self.probe_backdrop_mask(prefix.end as usize)?
                        .map(SampleSet::covered)
                }
                Err(reason) => Err(reason),
            };
            let own = own.unwrap_or_else(|reason| {
                self.unproven.push((UnprovenPart::Scope(id), reason));
                SampleSet::ALL
            });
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
#[cfg(test)]
pub(crate) use window_tests::{PartCounts, check_against_full_picture};
