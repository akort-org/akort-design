//! A bounded list of boxes that a frame remembers.

use super::clips::FrameArea;
use super::msaa_samples;

/// More boxes than this are kept as their union, which bounds what following them takes.
const MAX_BOXES: usize = 32;

/// Pixels of a frame, at least those that were added and not removed since.
#[derive(Debug, Default)]
pub(super) struct DirtyBoxes {
    boxes: Vec<FrameArea>,
}

impl DirtyBoxes {
    pub(super) fn add(&mut self, area: FrameArea) {
        if self.boxes.iter().any(|known| known.contains(area)) {
            return;
        }
        self.boxes.retain(|known| !area.contains(*known));
        self.boxes.push(area);
        self.bound();
    }

    /// Boxes that hold every remembered pixel of `area`, together never larger than `area` itself.
    pub(super) fn within(&self, area: FrameArea) -> Vec<FrameArea> {
        let cut = self.boxes.iter().map(|known| known.intersect(area));
        let cut: Vec<_> = cut.filter(|cut| !cut.is_empty()).collect();
        let samples = |boxes: &[FrameArea]| -> u64 {
            boxes.iter().map(|area| msaa_samples(area.size())).sum()
        };
        if samples(&cut) > samples(&[area]) {
            vec![area]
        } else {
            cut
        }
    }

    /// Forgets the boxes that lie wholly in `area`.
    pub(super) fn drop_inside(&mut self, area: FrameArea) {
        self.boxes.retain(|known| !area.contains(*known));
    }

    /// Forgets every pixel of `area`, except where that would take too many boxes.
    pub(super) fn remove(&mut self, area: FrameArea) {
        let left = self.boxes.iter().flat_map(|known| {
            let common = known.intersect(area);
            if common.is_empty() {
                vec![*known]
            } else {
                known.around(common)
            }
        });
        self.boxes = left.collect();
        self.bound();
    }

    fn bound(&mut self) {
        if self.boxes.len() > MAX_BOXES {
            let all = self.boxes.drain(..).reduce(FrameArea::union);
            self.boxes.extend(all);
        }
    }
}
