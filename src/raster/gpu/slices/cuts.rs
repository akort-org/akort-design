//! Where one side of the canvas is cut: into so many parts that the longest one, with what it draws beyond its cuts, is as short as possible.

use super::needs::Needs;
use super::{Frames, MAX_SLICES};
use crate::error::DesignResult;
use crate::limits::RequestMemoryBudget;

/// Slices meet at multiples of this many canvas texels.
const TILE: u32 = 512;

/// One side of the canvas and what the parts that end or begin at each of its tiles draw beyond that cut.
#[derive(Debug)]
pub(super) struct Side {
    /// Edges of the tiles, both ends of the side included.
    edges: Vec<u32>,
    before: Vec<u32>,
    after: Vec<u32>,
}

/// Parts of a side as `[start, end]`, without what they draw beyond their cuts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Cut {
    pub(super) parts: Vec<[u32; 2]>,
}

impl Cut {
    pub(super) fn longest_core(&self) -> u32 {
        let lengths = self.parts.iter().map(|[start, end]| end - start);
        lengths.max().unwrap_or(0)
    }
}

impl Side {
    pub(super) fn measured(
        frames: &Frames,
        axis: usize,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let whole = frames.canvas;
        let end = whole.max[axis];
        let edges: Vec<_> = (0..end).step_by(TILE as usize).chain([end]).collect();
        let (mut before, mut after) = (vec![0; edges.len()], vec![0; edges.len()]);
        for (index, &edge) in edges.iter().enumerate() {
            if edge == 0 || edge == end {
                continue;
            }
            let (mut low, mut high) = (whole, whole);
            (low.max[axis], high.min[axis]) = (edge, edge);
            // A part needs no more beyond a cut than all of the canvas on its side of it.
            after[index] = Needs::of(frames, low, budget)?.root.max[axis] - edge;
            before[index] = edge - Needs::of(frames, high, budget)?.root.min[axis];
        }
        Ok(Self {
            edges,
            before,
            after,
        })
    }

    fn drawn(&self, from: usize, to: usize) -> u32 {
        self.edges[to] - self.edges[from] + self.before[from] + self.after[to]
    }

    /// The best cut into 1, 2, 3 and more parts.
    pub(super) fn finer_and_finer(&self) -> Vec<Cut> {
        let ends = self.edges.len();
        let most = (ends - 1).min(MAX_SLICES as usize);
        // By the number of parts and the edge they end at: the longest part, the squares of all, and where the last begins.
        let mut best: Vec<Vec<Option<(u32, u64, usize)>>> = Vec::with_capacity(most);
        for count in 0..most {
            let ending = (0..ends).map(|to| {
                let from = if count == 0 { 0..1 } else { count..to };
                let ways = from.filter(|&from| from < to).filter_map(|from| {
                    let fewer = count
                        .checked_sub(1)
                        .map_or(Some((0, 0, 0)), |fewer| best[fewer][from]);
                    let (longest, squares, _) = fewer?;
                    let drawn = self.drawn(from, to);
                    let square = u64::from(drawn) * u64::from(drawn);
                    Some((longest.max(drawn), squares + square, from))
                });
                ways.min()
            });
            best.push(ending.collect());
        }
        let cut = |count: usize| {
            let (mut parts, mut to) = (Vec::with_capacity(count + 1), ends - 1);
            for ways in best[..=count].iter().rev() {
                let (.., from) = ways[to]?;
                parts.push([self.edges[from], self.edges[to]]);
                to = from;
            }
            parts.reverse();
            Some(Cut { parts })
        };
        (0..most).filter_map(cut).collect()
    }
}
