//! Budgeted edge buffer for variable-width stroke outlines.

use kurbo::{CubicBez, Point};

use crate::error::{DesignError, DesignResult};
use crate::raster::{MemoryReservation, RequestMemoryBudget};

#[derive(Debug, Clone, Copy)]
pub(super) enum Edge {
    Line(Point, Point),
    Quad(Point, Point, Point),
    Cubic(CubicBez),
}

impl Edge {
    pub(super) fn start(self) -> Point {
        match self {
            Self::Line(p0, _) | Self::Quad(p0, _, _) => p0,
            Self::Cubic(c) => c.p0,
        }
    }

    pub(super) fn end(self) -> Point {
        match self {
            Self::Line(_, p1) | Self::Quad(_, _, p1) => p1,
            Self::Cubic(c) => c.p3,
        }
    }

    pub(super) fn reverse(self) -> Self {
        match self {
            Self::Line(p0, p1) => Self::Line(p1, p0),
            Self::Quad(p0, p1, p2) => Self::Quad(p2, p1, p0),
            Self::Cubic(c) => Self::Cubic(CubicBez::new(c.p3, c.p2, c.p1, c.p0)),
        }
    }

    pub(super) fn pb_points(self) -> usize {
        match self {
            Self::Line(..) => 1,
            Self::Quad(..) => 2,
            Self::Cubic(..) => 3,
        }
    }
}

pub(super) struct EdgeList {
    items: Vec<Edge>,
    res: MemoryReservation,
}

impl EdgeList {
    pub(super) fn new(budget: &RequestMemoryBudget) -> DesignResult<Self> {
        Ok(Self {
            items: Vec::new(),
            res: budget.try_reserve(0)?,
        })
    }

    pub(super) fn push(&mut self, edge: Edge, budget: &RequestMemoryBudget) -> DesignResult<()> {
        let cap = self.items.capacity();
        if self.items.len() == cap {
            let ovf = || DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            };
            let next = if cap == 0 {
                4
            } else {
                cap.checked_mul(2).ok_or_else(ovf)?
            };
            let next_bytes = next
                .checked_mul(std::mem::size_of::<Edge>())
                .ok_or_else(ovf)?;
            self.res.resize(next_bytes)?;
            self.items
                .try_reserve_exact(next - self.items.len())
                .map_err(|_| ovf())?;
            let actual_bytes = self
                .items
                .capacity()
                .checked_mul(std::mem::size_of::<Edge>())
                .ok_or_else(ovf)?;
            if actual_bytes > self.res.bytes() {
                self.res.resize(actual_bytes)?;
            }
        }
        self.items.push(edge);
        Ok(())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.items.clear();
    }

    pub(super) fn as_slice(&self) -> &[Edge] {
        &self.items
    }
}
