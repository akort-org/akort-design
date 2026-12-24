//! Winding bound of many contours: only those whose boxes share a point can add up there.

use crate::error::DesignResult;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

/// Boxes grow by this many pixels, far more than rasterizers move a vertex when snapping it.
pub(in crate::raster::gpu) const SNAP_PX: f32 = 1.0 / 16.0;
/// Heap bytes per box of [`max_overlap`]: two events, two sorted edges and the tree over both.
const SWEEP_BYTES: usize = 2 * size_of::<Event>() + 2 * size_of::<f32>() + 8 * size_of::<Node>();

/// Box around the fan of one contour and the most often it winds around any point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ContourBox {
    pub(super) min: [f32; 2],
    pub(super) max: [f32; 2],
    pub(super) winding: u32,
}

/// Start or end of a box on the sweep along y; `from..=to` are its edges among the sorted x.
#[derive(Debug, Clone, Copy)]
struct Event {
    y: f32,
    opens: bool,
    from: u32,
    to: u32,
    winding: u32,
}

#[derive(Debug, Clone, Copy, Default)]
struct Node {
    /// Winding of the boxes that span this node but not its parent.
    whole: u32,
    /// Largest winding below this node, `whole` included.
    max: u32,
}

/// Largest total winding of closed boxes that share a point, in `O(n log n)`.
pub(super) fn max_overlap(boxes: &[ContourBox], budget: &RequestMemoryBudget) -> DesignResult<u32> {
    let _scratch: MemoryReservation = budget.try_reserve(boxes.len() * SWEEP_BYTES)?;
    let mut edges = Vec::with_capacity(2 * boxes.len());
    for b in boxes {
        edges.extend([b.min[0] - SNAP_PX, b.max[0] + SNAP_PX]);
    }
    edges.sort_unstable_by(f32::total_cmp);
    let index = |x: f32| edges.partition_point(|edge| edge.total_cmp(&x).is_lt()) as u32;

    let mut events = Vec::with_capacity(2 * boxes.len());
    for b in boxes {
        let open = Event {
            y: b.min[1] - SNAP_PX,
            opens: true,
            from: index(b.min[0] - SNAP_PX),
            to: index(b.max[0] + SNAP_PX),
            winding: b.winding,
        };
        let close = Event {
            y: b.max[1] + SNAP_PX,
            opens: false,
            ..open
        };
        events.extend([open, close]);
    }
    // Boxes are closed, so on one line everything opens before anything closes.
    events.sort_unstable_by(|a, b| a.y.total_cmp(&b.y).then(b.opens.cmp(&a.opens)));

    let leaves = edges.len().next_power_of_two();
    let mut tree = vec![Node::default(); 2 * leaves];
    let mut largest = 0;
    for event in &events {
        update(&mut tree, 1, [0, leaves as u32 - 1], event);
        largest = largest.max(tree[1].max);
    }
    Ok(largest)
}

/// Adds or removes the winding of `event` below `node`, which covers the edges `low..=high`.
fn update(tree: &mut [Node], node: usize, [low, high]: [u32; 2], event: &Event) {
    if event.to < low || high < event.from {
        return;
    }
    if event.from <= low && high <= event.to {
        let changed = |v: u32| match event.opens {
            true => v.saturating_add(event.winding),
            false => v.saturating_sub(event.winding),
        };
        let Node { whole, max } = tree[node];
        tree[node] = Node {
            whole: changed(whole),
            max: changed(max),
        };
        return;
    }
    let middle = low + (high - low) / 2;
    update(tree, 2 * node, [low, middle], event);
    update(tree, 2 * node + 1, [middle + 1, high], event);
    let below = tree[2 * node].max.max(tree[2 * node + 1].max);
    tree[node].max = tree[node].whole.saturating_add(below);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contour([x0, y0, x1, y1]: [f32; 4], winding: u32) -> ContourBox {
        ContourBox {
            min: [x0, y0],
            max: [x1, y1],
            winding,
        }
    }

    fn overlap(boxes: &[ContourBox]) -> u32 {
        let budget = RequestMemoryBudget::default();
        let largest = max_overlap(boxes, &budget).unwrap();
        assert_eq!(budget.current_bytes(), 0);
        largest
    }

    #[test]
    fn only_boxes_that_share_a_point_add_up() {
        assert_eq!(overlap(&[]), 0);
        assert_eq!(overlap(&[contour([0.0, 0.0, 4.0, 4.0], 7)]), 7);
        let nested = [
            contour([0.0, 0.0, 9.0, 9.0], 1),
            contour([2.0, 2.0, 5.0, 5.0], 2),
            contour([4.0, 4.0, 8.0, 8.0], 4),
        ];
        assert_eq!(overlap(&nested), 7);
        // All three share a row and a column in pairs, but no point.
        let apart = [
            contour([0.0, 0.0, 3.0, 9.0], 1),
            contour([5.0, 0.0, 9.0, 3.0], 2),
            contour([5.0, 5.0, 9.0, 9.0], 4),
        ];
        assert_eq!(overlap(&apart), 4);
    }

    #[test]
    fn touching_boxes_count_as_overlapping() {
        let right = |x: f32| {
            [
                contour([0.0, 0.0, 2.0, 2.0], 1),
                contour([x, 2.0, 9.0, 4.0], 1),
            ]
        };
        assert_eq!(overlap(&right(2.0)), 2);
        assert_eq!(overlap(&right(2.1)), 2);
        assert_eq!(overlap(&right(2.5)), 1);
    }

    #[test]
    fn the_sweep_agrees_with_counting_at_every_corner() {
        let mut state = 0x2545_F491_u32;
        let mut random = |below: u32| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state % below
        };
        for count in 1..60 {
            let boxes: Vec<_> = (0..count)
                .map(|_| {
                    let [x, y] = [random(40), random(40)].map(|v| v as f32);
                    let [w, h] = [random(12), random(12)].map(|v| v as f32);
                    contour([x, y, x + w, y + h], 1 + random(3))
                })
                .collect();
            // Some deepest point lies on the left edge of one box and the top edge of another.
            let corners = boxes
                .iter()
                .flat_map(|a| boxes.iter().map(|b| [a.min[0], b.min[1]]));
            let deepest = corners.map(|[x, y]| {
                let inside = boxes.iter().filter(|b| {
                    (b.min[0]..=b.max[0]).contains(&x) && (b.min[1]..=b.max[1]).contains(&y)
                });
                inside.map(|b| b.winding).sum::<u32>()
            });
            assert_eq!(overlap(&boxes), deepest.max().unwrap(), "{boxes:?}");
        }
    }

    #[test]
    fn the_sweep_reserves_its_scratch_first() {
        let boxes = [contour([0.0; 4], 1); 100];
        let budget = RequestMemoryBudget::new(100 * SWEEP_BYTES - 1);
        assert!(max_overlap(&boxes, &budget).is_err());
    }
}
