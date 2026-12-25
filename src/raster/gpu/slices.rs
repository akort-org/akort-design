//! Cuts a 2x frame that does not fit the graphics memory into slices that do.

mod boxes;
mod canvas;
mod cuts;
mod frames;
mod needs;

pub(super) use boxes::{CommandBoxes, is_draw};
pub(super) use canvas::Canvas;
use canvas::texels;
use cuts::{Cut, Side};
use frames::output_bytes;
pub(super) use frames::{Frames, bare_frame_bytes, whole_frame_bound};
pub(super) use needs::{Need, Needs};

use super::replay_state::FrameArea;
#[cfg(not(target_arch = "wasm32"))]
use crate::error::DesignError;
use crate::error::DesignResult;
use crate::ir::CapabilityDiagnostic;
use crate::limits::RequestMemoryBudget;

/// Longest side of a slice in canvas texels at which the shaders still place samples exactly.
const MAX_SLICE_SIDE: u32 = 8192;
const MAX_SLICES: u32 = 64;

/// A way to cut every 2x frame, for tests and measurements only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForcedSlices {
    /// Most bytes of one slice, below the budget that it gets otherwise.
    Bytes(u64),
    /// So many columns and rows, whatever they take.
    Grid([u32; 2]),
}

/// TEST HOOK, not a setting: cuts every 2x frame of the process into slices of at most so many bytes, to compare them with whole frames.
///
/// It only costs time, so no command line option or document leads here; a value that is no such number fails every GPU frame, and a valid one is reported with every frame.
#[cfg(not(target_arch = "wasm32"))]
const FORCED_BYTES_VARIABLE: &str = "AKORT_TEST_GPU_SLICE_BYTES";

impl ForcedSlices {
    #[cfg(target_arch = "wasm32")]
    pub(super) fn from_environment() -> DesignResult<Option<Self>> {
        Ok(None)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn from_environment() -> DesignResult<Option<Self>> {
        let Some(value) = std::env::var_os(FORCED_BYTES_VARIABLE) else {
            return Ok(None);
        };
        Self::parse(&value).map(Some)
    }

    /// Every frame says that it was cut on purpose.
    pub(super) fn diagnostic(self) -> CapabilityDiagnostic {
        CapabilityDiagnostic {
            code: "GpuTestSlices".to_owned(),
            node_id: None,
            message: format!("a test hook decides how 2x frames are sliced: {self:?}"),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn parse(value: &std::ffi::OsStr) -> DesignResult<Self> {
        let bytes = value.to_str().and_then(|value| value.parse().ok());
        match bytes.filter(|bytes| *bytes > 0) {
            Some(bytes) => Ok(Self::Bytes(bytes)),
            None => Err(DesignError::InvalidParams(format!(
                "test hook {FORCED_BYTES_VARIABLE} is not a number of bytes above 0: {value:?}"
            ))),
        }
    }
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
    /// Size of the root of every slice in canvas texels, with what its effects read beyond its core.
    pub(super) root: [u32; 2],
    /// Row by row; a single one is the whole frame.
    pub(super) slices: Vec<Slice>,
    /// Bytes of the output and of the slice that needs most, if they were added up.
    pub(super) bytes: Option<u64>,
    /// Whether every slice has the texel cap for itself.
    pub(super) splits_work: bool,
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
            bytes: None,
            splits_work: false,
        }
    }

    /// Says that a canvas is drawn in one piece although it is longer than the shaders place samples exactly on.
    pub(super) fn inexact_diagnostic(&self) -> Option<CapabilityDiagnostic> {
        let [width, height] = self.root;
        (width.max(height) > MAX_SLICE_SIDE).then(|| CapabilityDiagnostic {
            code: "GpuInexactSamples".to_owned(),
            node_id: None,
            message: format!(
                "a canvas of {width}x{height} texels is drawn in one piece, but the places of samples are exact only up to {MAX_SLICE_SIDE} texels a side, so edges may be slightly off"
            ),
        })
    }
}

/// What a plan has to keep to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SliceLimits {
    pub(super) max_texture_side: u32,
    pub(super) bytes: u64,
}

impl SliceLimits {
    pub(super) fn allows_side(&self, side: u32) -> bool {
        side <= self.max_texture_side.min(MAX_SLICE_SIDE)
    }
}

/// Finds the cuts of one canvas.
pub(super) struct Slicer<'a> {
    pub(super) frames: &'a Frames,
    pub(super) budget: &'a RequestMemoryBudget,
}

impl Slicer<'_> {
    /// Bytes of the canvas in one piece.
    pub(super) fn whole_bytes(&self) -> DesignResult<u64> {
        let whole = self.frames.canvas;
        let held = Needs::of(self.frames, whole, self.budget)?.bytes(whole.max);
        Ok(held.saturating_add(output_bytes(texels(whole))))
    }

    /// The first grid that fits, trying more rows before more columns; `None` when none does.
    pub(super) fn first(&self, limits: SliceLimits) -> DesignResult<Option<SlicePlan>> {
        let cuts = self.cuts()?;
        for (columns, rows) in grids(&cuts, limits) {
            // What the largest core alone takes rules most grids out at once.
            if bare_frame_bytes([columns, rows].map(Cut::longest_core)) > limits.bytes {
                continue;
            }
            let plan = self.grid(columns, rows, limits)?;
            if let Some((plan, bytes)) = plan
                && bytes <= limits.bytes
            {
                return Ok(Some(plan));
            }
        }
        Ok(None)
    }

    /// The grid that needs the least memory, whether or not that fits.
    pub(super) fn smallest(&self, limits: SliceLimits) -> DesignResult<Option<SlicePlan>> {
        let (cuts, mut smallest) = (self.cuts()?, None::<(SlicePlan, u64)>);
        for (columns, rows) in grids(&cuts, limits) {
            if let Some((plan, bytes)) = self.grid(columns, rows, limits)?
                && smallest.as_ref().is_none_or(|(_, least)| bytes < *least)
            {
                smallest = Some((plan, bytes));
            }
        }
        Ok(smallest.map(|(plan, _)| plan))
    }

    /// So many columns and rows, or as many as there are tiles.
    pub(super) fn forced(
        &self,
        grid: [u32; 2],
        limits: SliceLimits,
    ) -> DesignResult<Option<SlicePlan>> {
        let cuts = self.cuts()?;
        let [columns, rows] = [0, 1].map(|axis: usize| {
            let wanted = grid[axis].max(1) as usize;
            cuts[axis].get(wanted - 1).or(cuts[axis].last())
        });
        let (Some(columns), Some(rows)) = (columns, rows) else {
            return Ok(None);
        };
        Ok(self.grid(columns, rows, limits)?.map(|(plan, _)| plan))
    }

    /// The best cuts across and down, by the number of parts.
    fn cuts(&self) -> DesignResult<[Vec<Cut>; 2]> {
        let cuts = |axis| -> DesignResult<_> {
            let side = Side::measured(self.frames, axis, self.budget)?;
            Ok(side.finer_and_finer())
        };
        Ok([cuts(0)?, cuts(1)?])
    }

    /// `None` when a side of it would be too long.
    fn grid(
        &self,
        columns: &Cut,
        rows: &Cut,
        limits: SliceLimits,
    ) -> DesignResult<Option<(SlicePlan, u64)>> {
        let size = self.frames.canvas.max;
        let cores = rows.parts.iter().flat_map(|row| {
            columns.parts.iter().map(|column| FrameArea {
                min: [column[0], row[0]],
                max: [column[1], row[1]],
            })
        });
        let cores: Vec<_> = cores.collect();
        let needs = cores
            .iter()
            .map(|core| Needs::of(self.frames, *core, self.budget));
        let needs = needs.collect::<DesignResult<Vec<_>>>()?;
        // Slices are copied by whole output pixels.
        let windows = needs.iter().map(|needs| FrameArea {
            min: needs.root.min.map(|v| v & !1),
            max: [0, 1].map(|axis: usize| needs.root.max[axis].next_multiple_of(2).min(size[axis])),
        });
        let windows: Vec<_> = windows.collect();
        let root = [0, 1].map(|axis: usize| {
            let sides = windows.iter().map(|window| window.size()[axis]);
            sides.max().unwrap_or(0)
        });
        let longest = needs.iter().map(|needs| needs.longest).max().unwrap_or(0);
        if ![root[0], root[1], longest]
            .into_iter()
            .all(|side| limits.allows_side(side))
        {
            return Ok(None);
        }
        let slices = cores.into_iter().zip(&windows).map(|(core, window)| Slice {
            // Roots stay inside the canvas, so those at its end begin earlier.
            origin: [0, 1].map(|axis: usize| window.min[axis].min(size[axis] - root[axis])),
            core,
        });
        let slices: Vec<_> = slices.collect();
        // A slice is resolved into pixels of its own, from which its core is copied.
        let resolved = if slices.len() > 1 {
            output_bytes(texels(FrameArea::full(root)))
        } else {
            0
        };
        let output = output_bytes(texels(FrameArea::full(size)));
        let most = needs
            .iter()
            .map(|needs| needs.bytes(root))
            .max()
            .unwrap_or(0);
        let bytes = most.saturating_add(output).saturating_add(resolved);
        let plan = SlicePlan {
            root,
            slices,
            bytes: Some(bytes),
            splits_work: false,
        };
        Ok(Some((plan, bytes)))
    }
}

/// All grids of up to [`MAX_SLICES`] slices, fewer columns first and then fewer rows.
fn grids(
    [across, down]: &[Vec<Cut>; 2],
    limits: SliceLimits,
) -> impl Iterator<Item = (&Cut, &Cut)> {
    // What a part draws may still turn out shorter than its cuts alone tell.
    let usable = move |cut: &&Cut| limits.allows_side(cut.longest_core());
    across.iter().filter(usable).flat_map(move |columns| {
        let most = MAX_SLICES as usize / columns.parts.len().max(1);
        let rows = down.iter().filter(usable);
        let rows = rows.filter(move |rows| rows.parts.len() <= most);
        rows.map(move |rows| (columns, rows))
    })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "slices_tests.rs"]
mod tests;
