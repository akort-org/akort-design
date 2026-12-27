//! One backward walk per window: which texels of every frame reach the output there, and what drawing them takes.

use super::super::replay_state::FrameArea;
use super::canvas::{grown, hull, overlap, texels};
use super::frames::{
    Below, Frames, Layer, Spill, Step, frame_bytes, mask_bytes, pixel_bytes,
    progressive_cells_bytes,
};
use crate::error::DesignResult;
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::effects::sharp_surface_rect;

/// What a command means for the texels that are still needed; boxes are on the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::raster::gpu) enum Need {
    /// Nothing of the layer that opens here shows in the window.
    Skip,
    /// The layer that opens here needs these texels of its own.
    Layer(FrameArea),
    /// The masked content that starts here needs these.
    MaskContent(FrameArea),
    /// The background blur here and what follows it need these.
    BackgroundBlur(FrameArea),
    /// What closes here and what follows it need these of the frame below.
    Below(FrameArea),
}

/// What is known of an open frame while the walk goes back to where it opens.
#[derive(Debug, Clone, Copy)]
struct Open {
    /// All of its texels that anything reads or shows from here on.
    need: FrameArea,
    held: Held,
}

/// Most memory that what lies above a frame takes at a time.
#[derive(Debug, Clone, Copy, Default)]
struct Held {
    bytes: u64,
    /// The same for layers as large as the frame itself, whose size is not known yet: bytes per texel, and what these hold.
    same_size: Option<[u64; 2]>,
}

impl Held {
    fn add(&mut self, bytes: u64) {
        self.bytes = self.bytes.max(bytes);
    }

    fn add_same_size(&mut self, per_texel: u64, above: Held) {
        let [inner, bytes] = above.same_size.unwrap_or_default();
        let [most, held] = self.same_size.unwrap_or_default();
        let bytes = bytes.max(above.bytes);
        self.same_size = Some([most.max(per_texel + inner), held.max(bytes)]);
    }

    /// Together with a frame of so many texels.
    fn with(self, texels: u64, per_texel: u64) -> u64 {
        let own = texels.saturating_mul(per_texel);
        let [same, held] = self.same_size.unwrap_or_default();
        let same = texels.saturating_mul(same).saturating_add(held);
        own.saturating_add(self.bytes.max(same))
    }
}

/// What the replay of one window has to keep and may leave out; stays charged until drop.
#[derive(Debug)]
pub(in crate::raster::gpu) struct Needs {
    /// Texels of the root that reach the output of the window.
    pub(in crate::raster::gpu) root: FrameArea,
    held: Held,
    /// Longest side of a layer or of what an effect computes.
    pub(in crate::raster::gpu) longest: u32,
    /// Sorted by command.
    needs: Vec<(usize, Need)>,
    _reservation: MemoryReservation,
}

fn joined(a: FrameArea, b: FrameArea) -> FrameArea {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b,
        (_, true) => a,
        _ => hull(a, b),
    }
}

impl Needs {
    /// For drawing `core` of the canvas.
    pub(in crate::raster::gpu) fn of(
        frames: &Frames,
        core: FrameArea,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let count = frames.steps.len();
        let reservation = budget.try_reserve(count * size_of::<(usize, Need)>())?;
        let mut found = Self {
            root: core,
            held: Held::default(),
            longest: 0,
            needs: Vec::with_capacity(count),
            _reservation: reservation,
        };
        let mut open = vec![Open {
            need: core,
            held: Held::default(),
        }];
        for &(command, step) in frames.steps.iter().rev() {
            found.step_back(frames, &mut open, command, step);
        }
        if let [root] = open[..] {
            (found.root, found.held) = (root.need, root.held);
        }
        found.needs.reverse();
        Ok(found)
    }

    fn step_back(
        &mut self,
        frames: &Frames,
        open: &mut Vec<Open>,
        command: usize,
        step: Step,
    ) -> Option<()> {
        let top = open.last_mut()?;
        match step {
            Step::Shadow(spill) => {
                let seen = overlap(top.need, spill.region);
                let read = self.compute(spill.reach, seen, spill.region);
                top.held.add(texels(read).saturating_mul(mask_bytes()));
            }
            Step::Mask(area) => {
                let drawn = texels(overlap(top.need, area));
                top.held.add(drawn.saturating_mul(mask_bytes()));
            }
            Step::BackgroundBlur(spill) => {
                let need = top.need;
                self.read_canvas(open, spill, frames.backdrop);
                self.note(command, Need::BackgroundBlur(need));
            }
            Step::Glass {
                visible,
                tile_bytes,
                tile_side,
            } => {
                if !overlap(top.need, visible).is_empty() {
                    self.longest = self.longest.max(tile_side);
                    top.held.add(tile_bytes);
                }
            }
            Step::MaskContent => {
                let need = top.need;
                self.note(command, Need::MaskContent(need));
            }
            Step::Close(layer) => {
                let need = top.need;
                let Layer {
                    visible, region, ..
                } = frames.layers[layer];
                let seen = overlap(need, visible);
                open.push(Open {
                    need: overlap(seen, region),
                    held: Held::default(),
                });
                self.note(command, Need::Below(need));
            }
            Step::Open(layer) => {
                let closed = open.pop()?;
                self.open(frames.layers[layer], closed, open.last_mut()?, command);
            }
        }
        Some(())
    }

    fn open(&mut self, layer: Layer, closed: Open, below: &mut Open, command: usize) {
        let area = closed.need;
        let per_texel = frame_bytes()
            + if layer.is_progressive {
                progressive_cells_bytes()
            } else {
                0
            };
        if layer.below == Below::SameFrame {
            below.need = joined(below.need, area);
            below.held.add_same_size(per_texel, closed.held);
        } else {
            if layer.below == Below::Pixels {
                below.need = joined(below.need, area);
            }
            let sharp_size = if layer.is_progressive && !area.is_empty() {
                let seen_ranges = [
                    area.min[0] as i32..area.max[0] as i32,
                    area.min[1] as i32..area.max[1] as i32,
                ];
                sharp_surface_rect(&seen_ranges, layer.sharp_read_pad, layer.sharp_drawn)
                    .map(|(_, size)| size)
            } else {
                None
            };
            let side = if layer.is_progressive && !area.is_empty() {
                let cells_side = longest_side(area).saturating_mul(2).saturating_add(128);
                let sharp_side =
                    sharp_size.map_or(0, |[w, h]| w.max(h).min(u64::from(u32::MAX)) as u32);
                cells_side.max(sharp_side)
            } else if layer.texture_read_reach > 0 && !area.is_empty() {
                longest_side(area)
                    .saturating_add(layer.texture_read_reach.saturating_mul(2))
                    .saturating_add(4)
            } else {
                longest_side(area)
            };
            self.longest = self.longest.max(side);
            let mut held_bytes = closed.held.with(texels(area), per_texel);
            if layer.is_progressive
                && layer.sharp_read_pad != [0, 0]
                && let Some([sw, sh]) = sharp_size
            {
                let sharp_bytes = sw.saturating_mul(sh).saturating_mul(frame_bytes());
                held_bytes = held_bytes.saturating_add(sharp_bytes);
            }
            if layer.texture_read_reach > 0 && !area.is_empty() {
                let src_area = grown(area, layer.texture_read_reach + 2);
                let src_bytes = texels(src_area).saturating_mul(frame_bytes() + pixel_bytes());
                held_bytes = held_bytes.saturating_add(src_bytes);
            }
            below.held.add(held_bytes);
        }
        let need = if area.is_empty() {
            Need::Skip
        } else {
            Need::Layer(area)
        };
        self.needs.push((command, need));
    }

    /// Adds what `spill` reads to all open frames, because it sees through each of them.
    fn read_canvas(&mut self, open: &mut [Open], spill: Spill, per_texel: u64) {
        let Some(top) = open.last_mut() else {
            return;
        };
        let seen = overlap(top.need, spill.visible);
        let read = self.compute(spill.reach, seen, spill.region);
        if spill.is_progressive && !seen.is_empty() {
            let side = longest_side(seen).saturating_mul(2).saturating_add(128);
            self.longest = self.longest.max(side);
        }
        let mut bytes = texels(read).saturating_mul(per_texel);
        if spill.copy > 0 {
            let copied = texels(overlap(joined(top.need, read), spill.region));
            let layer = texels(top.need).saturating_mul(pixel_bytes());
            bytes = bytes.saturating_add(copied.saturating_mul(spill.copy) + layer);
        }
        top.held.add(bytes);
        for frame in open {
            frame.need = joined(frame.need, read);
        }
    }

    /// What has to be computed of `region` to show `seen`.
    fn compute(&mut self, reach: u32, seen: FrameArea, region: FrameArea) -> FrameArea {
        let read = read_for(seen, region, reach);
        self.longest = self.longest.max(longest_side(read));
        read
    }

    /// Several steps of one command are told as the first of them, before which the frame needs most.
    fn note(&mut self, command: usize, need: Need) {
        match self.needs.last_mut() {
            Some((last, known)) if *last == command => *known = need,
            _ => self.needs.push((command, need)),
        }
    }

    pub(in crate::raster::gpu) fn at(&self, command: usize) -> Option<Need> {
        let found = self.needs.binary_search_by_key(&command, |(at, _)| *at);
        self.needs.get(found.ok()?).map(|(_, need)| *need)
    }

    /// Bytes of all frames that are open at the same time, at most, over a root of `size`.
    pub(in crate::raster::gpu) fn bytes(&self, size: [u32; 2]) -> u64 {
        self.held.with(texels(FrameArea::full(size)), frame_bytes())
    }
}

fn longest_side(area: FrameArea) -> u32 {
    let [width, height] = area.size();
    width.max(height)
}

/// Texels of `region` from which an effect that reads so many around each computes `seen`.
fn read_for(seen: FrameArea, region: FrameArea, reach: u32) -> FrameArea {
    if seen.is_empty() {
        return seen;
    }
    overlap(grown(seen, reach), region)
}
