//! One backward walk per window: which texels of every frame reach the output there, and what drawing them takes.

use super::super::replay_state::FrameArea;
use super::canvas::{Blur, grown, hull, overlap, texels};
use super::frames::{
    Below, Frames, Layer, Spill, Step, frame_bytes, layer_bytes, mask_bytes, pixel_bytes,
};
use crate::error::DesignResult;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

/// What a command means for the texels that are still needed; boxes are on the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::raster::gpu) enum Need {
    /// The layer that opens here lies outside of the window, although another one shows it.
    Skip,
    /// The layer that opens here needs these texels of its own; none when clips hide all of it.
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
    /// Those that show once `closing` is done, the command that closes it.
    seen: FrameArea,
    closing: usize,
    held: Held,
}

/// Most memory that what lies above a frame takes at a time.
#[derive(Debug, Clone, Copy, Default)]
struct Held {
    bytes: u64,
    /// The same for layers as large as the frame itself, whose size is not known yet: bytes per texel, and what these hold.
    same_size: Option<[u64; 2]>,
    /// Whether something reads the average of the frame itself, which then stays.
    averaged: bool,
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
        let average = if self.averaged { pixel_bytes() } else { 0 };
        let own = texels.saturating_mul(per_texel + average);
        let [same, held] = self.same_size.unwrap_or_default();
        let same = texels.saturating_mul(same).saturating_add(held);
        own.saturating_add(self.bytes.max(same))
    }
}

/// What the replay of one window has to keep and may leave out; stays charged until drop.
#[derive(Debug)]
pub(in crate::raster::gpu) struct Needs {
    /// Texels of the root that reach the output of the window.
    pub(super) root: FrameArea,
    held: Held,
    /// Longest side of a layer or of what an effect computes.
    pub(super) longest: u32,
    /// Texel reads of every large blur, by its command.
    pub(super) large_blurs: Vec<(usize, u64)>,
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

/// Texel reads of a blur that shows `seen` and computes `read`: along the rows of both, then along its columns.
fn blur_reads(seen: FrameArea, read: FrameArea, taps: u64) -> u64 {
    let ([width, height], [_, rows]) = (seen.size(), read.size());
    let pixels = u64::from(width) * (u64::from(rows) + u64::from(height));
    pixels.saturating_mul(taps)
}

impl Needs {
    /// For drawing `core` of the canvas.
    pub(in crate::raster::gpu) fn of(
        frames: &Frames,
        core: FrameArea,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let count = frames.steps.len();
        let entry = size_of::<(usize, Need)>() + size_of::<(usize, u64)>();
        let reservation = budget.try_reserve(count * entry)?;
        let mut found = Self {
            root: core,
            held: Held::default(),
            longest: 0,
            large_blurs: Vec::with_capacity(count),
            needs: Vec::with_capacity(count),
            _reservation: reservation,
        };
        let mut open = vec![Open {
            need: core,
            seen: core,
            closing: usize::MAX,
            held: Held::default(),
        }];
        for &(command, step) in frames.steps.iter().rev() {
            found.step_back(frames, &mut open, command, step);
        }
        if let [root] = open[..] {
            (found.root, found.held) = (root.need, root.held);
        }
        found.needs.reverse();
        // Layers are blurred where they close, but what that takes is known only where they open.
        found.large_blurs.reverse();
        found.large_blurs.sort_by_key(|(command, _)| *command);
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
                let read = self.compute(command, spill.blur, seen, spill.region);
                top.held.add(texels(read).saturating_mul(mask_bytes()));
            }
            Step::Mask(area) => {
                let drawn = texels(overlap(top.need, area));
                top.held.add(drawn.saturating_mul(mask_bytes()));
            }
            Step::BackgroundBlur(spill) => {
                let need = top.need;
                self.read_canvas(open, command, spill, frames.backdrop);
                self.note(command, Need::BackgroundBlur(need));
            }
            Step::MaskContent => {
                let need = top.need;
                self.note(command, Need::MaskContent(need));
            }
            Step::Close(layer) => {
                let need = top.need;
                let Layer {
                    visible,
                    region,
                    blur,
                    ..
                } = frames.layers[layer];
                let seen = overlap(need, visible);
                open.push(Open {
                    need: read_for(seen, region, blur),
                    seen,
                    closing: command,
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
        if let Some(blur) = layer.blur {
            self.charge(closed.closing, blur, closed.seen, area);
        }
        let per_texel = layer_bytes(layer.below == Below::Pixels);
        if layer.below == Below::SameFrame {
            below.need = joined(below.need, area);
            below.held.add_same_size(per_texel, closed.held);
        } else {
            if layer.below == Below::Pixels {
                below.need = joined(below.need, area);
                below.held.averaged = true;
            }
            self.longest = self.longest.max(longest_side(area));
            below.held.add(closed.held.with(texels(area), per_texel));
        }
        let need = if area.is_empty() && layer.is_shown {
            Need::Skip
        } else {
            Need::Layer(area)
        };
        self.needs.push((command, need));
    }

    /// Adds what `spill` reads to all open frames, because it sees through each of them.
    fn read_canvas(&mut self, open: &mut [Open], command: usize, spill: Spill, per_texel: u64) {
        let Some(top) = open.last_mut() else {
            return;
        };
        let seen = overlap(top.need, spill.visible);
        let read = self.compute(command, spill.blur, seen, spill.region);
        let mut bytes = texels(read).saturating_mul(per_texel);
        if spill.copy > 0 {
            let copied = texels(overlap(joined(top.need, read), spill.region));
            let layer = texels(top.need).saturating_mul(pixel_bytes());
            bytes = bytes.saturating_add(copied.saturating_mul(spill.copy) + layer);
            top.held.averaged = true;
        }
        top.held.add(bytes);
        for frame in open {
            frame.need = joined(frame.need, read);
        }
    }

    /// What has to be computed of `region` to show `seen`.
    fn compute(
        &mut self,
        command: usize,
        blur: Blur,
        seen: FrameArea,
        region: FrameArea,
    ) -> FrameArea {
        let read = read_for(seen, region, Some(blur));
        self.longest = self.longest.max(longest_side(read));
        self.charge(command, blur, seen, read);
        read
    }

    fn charge(&mut self, command: usize, blur: Blur, seen: FrameArea, read: FrameArea) {
        if let Some(taps) = blur.large_taps {
            self.large_blurs
                .push((command, blur_reads(seen, read, taps)));
        }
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
    pub(super) fn bytes(&self, size: [u32; 2]) -> u64 {
        self.held.with(texels(FrameArea::full(size)), frame_bytes())
    }
}

fn longest_side(area: FrameArea) -> u32 {
    let [width, height] = area.size();
    width.max(height)
}

/// Texels of `region` from which a blur computes `seen`.
fn read_for(seen: FrameArea, region: FrameArea, blur: Option<Blur>) -> FrameArea {
    if seen.is_empty() {
        return seen;
    }
    overlap(grown(seen, blur.map_or(0, |blur| blur.reach)), region)
}
