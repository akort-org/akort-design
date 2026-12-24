//! Cuts a 2x frame that does not fit the graphics memory into slices that do.

mod canvas;
mod loads;

pub(super) use canvas::Canvas;
use canvas::texels;
use loads::output_bytes;
pub(super) use loads::{FrameLoads, bare_frame_bytes, whole_frame_bound};

use super::EXACT_BLUR_SIGMA;
use super::replay_effects::blur_reach;
use super::replay_state::FrameArea;
use crate::raster::display_list::{DisplayList, PaintCmd};
use crate::raster::effects::clamp_effect_sigma;
use crate::raster::halo::BACKDROP_FILL_RADIUS;

/// Slices meet at multiples of this many canvas texels.
const TILE: u32 = 512;
/// Longest side of a slice in canvas texels, padding included, at which the shaders still place samples exactly.
const MAX_SLICE_SIDE: u32 = 8192;
const MAX_SLICES: u32 = 64;
/// Texels by which the filters of the deepest blur pyramid read beyond its kernel.
const PYRAMID_SLACK: u32 = 64;

/// Canvas texels around a slice in which a raster effect may see the cut: all kernels that can follow each other, wherever they lie, so often too many.
pub(super) fn safe_padding(dl: &DisplayList, canvas: &Canvas) -> u32 {
    let support = |radius: f32| {
        let sigma = clamp_effect_sigma(radius, canvas.eff_scale);
        let slack = if sigma > EXACT_BLUR_SIGMA {
            PYRAMID_SLACK
        } else {
            0
        };
        blur_reach(sigma) + slack
    };
    let backdrop = |radius: f32| support(radius).saturating_add(support(BACKDROP_FILL_RADIUS));
    // Blurs of what is already drawn follow each other; blurs of a layer add up only when nested.
    let (mut chained, mut own) = (0_u32, 0_u32);
    let (mut nested, mut deepest, mut open) = (0_u32, 0_u32, Vec::new());
    for cmd in &dl.commands {
        match cmd {
            PaintCmd::PushIsolatedLayer {
                layer_blur_radius,
                bg_blurs,
                ..
            } => {
                for spec in bg_blurs {
                    chained = chained.saturating_add(backdrop(spec.radius));
                }
                let blur = layer_blur_radius.map_or(0, support);
                nested = nested.saturating_add(blur);
                deepest = deepest.max(nested);
                open.push(blur);
            }
            PaintCmd::PopIsolatedLayer => {
                nested = nested.saturating_sub(open.pop().unwrap_or(0));
            }
            PaintCmd::PushPassThroughLayer {
                layer_blur_radius: Some(radius),
                ..
            } => chained = chained.saturating_add(support(*radius)),
            PaintCmd::BackgroundBlur { spec, .. } => {
                chained = chained.saturating_add(backdrop(spec.radius));
            }
            PaintCmd::DropShadow { offset, spread, .. }
            | PaintCmd::InnerShadow { offset, spread, .. } => {
                if let Some(radius) = canvas.raster_shadow_radius(cmd) {
                    let around = canvas.shadow_shift(*offset, *spread);
                    own = own.max(around.saturating_add(support(radius)));
                }
            }
            PaintCmd::StrokeBoolean { weight, .. } => own = own.max(canvas.length(*weight)),
            _ => {}
        }
    }
    let all = chained.saturating_add(deepest).saturating_add(own);
    // Region and mask edges are rounded outwards by up to two texels.
    let all = if all == 0 { 0 } else { all.saturating_add(2) };
    all.min(canvas.size[0].max(canvas.size[1]))
}

/// One part of the output and the window of the canvas that is drawn for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Slice {
    /// Canvas texel at the corner of the slice's root; even, like every edge of `core`.
    pub(super) origin: [u32; 2],
    /// Canvas texels that no other slice writes to the output.
    pub(super) core: FrameArea,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SlicePlan {
    /// Size of the root of every slice in canvas texels, padding included.
    pub(super) root: [u32; 2],
    /// Row by row; a single one is the whole frame.
    pub(super) slices: Vec<Slice>,
}

impl SlicePlan {
    pub(super) fn whole(size: [u32; 2]) -> Self {
        let slice = Slice {
            origin: [0; 2],
            core: FrameArea::full(size),
        };
        Self {
            root: size,
            slices: vec![slice],
        }
    }

    /// The part of the canvas that each root shows.
    fn windows(&self) -> impl Iterator<Item = FrameArea> {
        self.slices.iter().map(|slice| FrameArea {
            min: slice.origin,
            max: [0, 1].map(|axis: usize| slice.origin[axis] + self.root[axis]),
        })
    }

    /// Bytes of the output and of the slice that needs most.
    pub(super) fn bytes(&self, size: [u32; 2], loads: &FrameLoads) -> u64 {
        let peaks = self.windows().map(|window| loads.peak(window));
        let output = output_bytes(texels(FrameArea::full(size)));
        // A slice is resolved into pixels of its own, from which its core is copied.
        let resolved = if self.slices.len() > 1 {
            output_bytes(texels(FrameArea::full(self.root)))
        } else {
            0
        };
        let most = peaks.max().unwrap_or(0);
        most.saturating_add(output).saturating_add(resolved)
    }
}

/// What a plan has to keep to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SliceLimits {
    pub(super) max_texture_side: u32,
    pub(super) padding: u32,
    pub(super) bytes: u64,
}

impl SliceLimits {
    pub(super) fn allows_side(&self, side: u32) -> bool {
        side <= self.max_texture_side.min(MAX_SLICE_SIDE)
    }
}

/// The first grid that fits, trying more rows before more columns; `None` when none does.
pub(super) fn plan_slices(
    size: [u32; 2],
    limits: SliceLimits,
    loads: &FrameLoads,
) -> Option<SlicePlan> {
    let mut grids = grids(size, limits);
    grids.find(|plan| plan.bytes(size, loads) <= limits.bytes)
}

/// The grid that needs the least memory, whether or not that fits.
pub(super) fn smallest_slices(
    size: [u32; 2],
    limits: SliceLimits,
    loads: &FrameLoads,
) -> Option<SlicePlan> {
    grids(size, limits).min_by_key(|plan| plan.bytes(size, loads))
}

/// All grids of up to [`MAX_SLICES`] slices with roots of an allowed size.
fn grids(size: [u32; 2], limits: SliceLimits) -> impl Iterator<Item = SlicePlan> {
    let padding = limits.padding.next_multiple_of(2);
    let [across, down] = size.map(|side| {
        let mut cuts = Cut::finer_and_finer(side, padding);
        cuts.retain(|cut| limits.allows_side(cut.root));
        cuts
    });
    across.into_iter().flat_map(move |columns| {
        let most = MAX_SLICES as usize / columns.parts.len().max(1);
        let rows = down.iter().filter(|rows| rows.parts.len() <= most);
        let plans: Vec<_> = rows.map(|rows| SlicePlan::grid(&columns, rows)).collect();
        plans
    })
}

impl SlicePlan {
    fn grid(columns: &Cut, rows: &Cut) -> Self {
        let slices = rows.parts.iter().flat_map(|row| {
            columns.parts.iter().map(|column| Slice {
                origin: [column.origin, row.origin],
                core: FrameArea {
                    min: [column.core[0], row.core[0]],
                    max: [column.core[1], row.core[1]],
                },
            })
        });
        Self {
            root: [columns.root, rows.root],
            slices: slices.collect(),
        }
    }
}

/// One side of the canvas in parts of equal length, except for the last.
#[derive(Debug, PartialEq, Eq)]
struct Cut {
    /// Length of every root along this side.
    root: u32,
    parts: Vec<Part>,
}

#[derive(Debug, PartialEq, Eq)]
struct Part {
    origin: u32,
    core: [u32; 2],
}

impl Cut {
    fn finer_and_finer(side: u32, padding: u32) -> Vec<Self> {
        let tiles = side.div_ceil(TILE);
        let mut cuts: Vec<Self> = Vec::new();
        for count in 1..=tiles.min(MAX_SLICES) {
            let step = tiles.div_ceil(count).saturating_mul(TILE);
            // Whole tiles cannot be shared out into every number of parts.
            if side.div_ceil(step) == count {
                cuts.push(Self::every(step, side, padding));
            }
        }
        cuts
    }

    fn every(step: u32, side: u32, padding: u32) -> Self {
        let cores = (0..side)
            .step_by(step as usize)
            .map(|start| [start, start.saturating_add(step).min(side)]);
        let padded = |[start, end]: [u32; 2]| {
            let start = start.saturating_sub(padding);
            [start, end.saturating_add(padding).min(side)]
        };
        let lengths = cores.clone().map(padded).map(|[start, end]| end - start);
        let root = lengths.max().unwrap_or(side);
        let parts = cores.map(|core| Part {
            // Roots stay inside the canvas, so those at its end begin earlier.
            origin: padded(core)[0].min(side - root),
            core,
        });
        Self {
            root,
            parts: parts.collect(),
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "slices_tests.rs"]
mod tests;
