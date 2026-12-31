//! The laid-out layers in paint order, indexed by the area that each subtree paints.

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap};

use crate::ir::{
    AkDesignDocument, ExpandedInstance, NodeId, NodeKind, OccurrenceId, ResolvedView, Transform2D,
};
use crate::layout::{
    compute_transformed_render_bounds, resolve_node_world_transform, resolve_occurrence,
};
use crate::raster::is_active_sibling_mask;

use super::compose::{Group, Item};
use super::drawn_node;
use super::look::Look;
use super::shape::{Edges, Shape, is_disjoint};

/// Children per leaf and nodes per parent in a [`PaintTree`].
const FANOUT: usize = 8;

/// Where a layer lies on the page.
#[derive(Debug, Clone, Copy)]
pub(super) struct Place {
    pub world: Transform2D,
    pub size: [f32; 2],
    /// Whether layout placed it, not only what the node states.
    pub has_box: bool,
}

/// Bounds of runs of siblings in paint order, so that a query skips whole runs.
#[derive(Debug, Default)]
struct PaintTree {
    /// `levels[0]` bounds `FANOUT` children each, every further level `FANOUT` entries of the one before.
    levels: Vec<Vec<Edges>>,
}

fn union(edges: &[Edges]) -> Edges {
    edges.iter().fold(
        [
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ],
        |a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        },
    )
}

impl PaintTree {
    fn new(bounds: &[Edges]) -> Self {
        let mut levels: Vec<Vec<Edges>> = Vec::new();
        let mut below = bounds;
        while below.len() > FANOUT {
            levels.push(below.chunks(FANOUT).map(union).collect());
            below = levels.last().map_or(&[], Vec::as_slice);
        }
        Self { levels }
    }

    /// Positions of the children whose run touches `area`, in paint order.
    fn query(&self, count: usize, area: Edges, found: &mut Vec<usize>) {
        self.descend(self.levels.len(), 0..count, area, found);
    }

    fn descend(
        &self,
        level: usize,
        entries: std::ops::Range<usize>,
        area: Edges,
        found: &mut Vec<usize>,
    ) {
        let Some(below) = level.checked_sub(1) else {
            found.extend(entries);
            return;
        };
        let bounds = &self.levels[below];
        let entries = if level == self.levels.len() {
            0..bounds.len()
        } else {
            entries.start..entries.end.min(bounds.len())
        };
        for at in entries {
            if !is_disjoint(bounds[at], area) {
                self.descend(below, at * FANOUT..(at + 1) * FANOUT, area, found);
            }
        }
    }
}

#[derive(Debug)]
struct Layer<'a> {
    occ: &'a OccurrenceId,
    inst: &'a ExpandedInstance,
    parent: Option<usize>,
    /// Position among the siblings in paint order.
    position: usize,
    place: Place,
    /// Everything that the subtree paints.
    bounds: Edges,
    children: Siblings,
    look: OnceCell<Look>,
}

/// Layers with one parent, in paint order.
#[derive(Debug, Default)]
struct Siblings {
    order: Vec<usize>,
    /// Positions of the masks.
    masks: Vec<usize>,
    tree: PaintTree,
}

/// Every layer of a view. Building it takes one pass over all N layers; a text then only visits the layers that touch it.
pub(super) struct Scene<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    layers: Vec<Layer<'a>>,
    by_occurrence: HashMap<&'a str, usize>,
    /// Roots by page.
    pages: Vec<Siblings>,
    page_of_root: HashMap<usize, usize>,
}

impl<'a> Scene<'a> {
    pub(super) fn new(doc: &'a AkDesignDocument, resolved: &'a ResolvedView) -> Self {
        let mut layers: Vec<Layer<'a>> = resolved
            .instances
            .iter()
            .map(|(occ, inst)| Layer {
                occ,
                inst,
                parent: None,
                position: 0,
                place: Place {
                    world: Transform2D::identity(),
                    size: [0.0; 2],
                    has_box: false,
                },
                bounds: [0.0; 4],
                children: Siblings::default(),
                look: OnceCell::new(),
            })
            .collect();
        let by_occurrence: HashMap<&str, usize> = layers
            .iter()
            .enumerate()
            .map(|(at, layer)| (layer.occ.as_str(), at))
            .collect();

        for at in 0..layers.len() {
            let inst = layers[at].inst;
            let mut order: Vec<usize> = Vec::with_capacity(inst.children.len());
            for child in &inst.children {
                if let Some(&child) = by_occurrence.get(child.as_str())
                    && child != at
                    && layers[child].parent.is_none()
                {
                    layers[child].parent = Some(at);
                    order.push(child);
                }
            }
            let reverses = inst.effective_node.auto_layout.as_ref();
            if reverses.is_some_and(|layout| layout.reverse_z_index) {
                order.reverse();
            }
            layers[at].children.order = order;
        }
        let mut scene = Self {
            doc,
            resolved,
            layers,
            by_occurrence,
            pages: Vec::new(),
            page_of_root: HashMap::new(),
        };
        scene.place_layers();
        scene.collect_pages();
        scene
    }

    fn place_layers(&mut self) {
        let is_root = |at: &usize| self.layers[*at].parent.is_none();
        let mut order: Vec<usize> = (0..self.layers.len()).filter(is_root).collect();
        let mut next = 0;
        while let Some(&at) = order.get(next) {
            next += 1;
            let Layer { occ, inst, .. } = self.layers[at];
            let node = &inst.effective_node;
            let parent = self.layers[at].parent.map(|parent| {
                let world = self.layers[parent].place.world;
                let bx = self.resolved.layout.get(self.layers[parent].occ);
                (world, bx.map(|bx| (bx.x, bx.y)))
            });
            let (parent_world, parent_origin) = parent.unwrap_or_default();
            let bx = self.resolved.layout.get(occ).copied();
            let (world, _) = resolve_node_world_transform(
                node,
                self.resolved.world_transforms.get(occ).copied(),
                bx,
                parent_world,
                parent_origin,
            );
            let size = bx.map_or([node.width, node.height], |bx| [bx.width, bx.height]);
            self.layers[at].place = Place {
                world,
                size: size.map(|side| if side.is_finite() { side.max(0.0) } else { 0.0 }),
                has_box: bx.is_some(),
            };
            order.extend_from_slice(&self.layers[at].children.order);
        }
        for &at in order.iter().rev() {
            let children = std::mem::take(&mut self.layers[at].children.order);
            let children = self.siblings(children);
            let below: Vec<(f32, f32, f32, f32)> = children
                .order
                .iter()
                .map(|&child| self.layers[child].bounds)
                .map(|[x0, y0, x1, y1]| (x0, y0, x1 - x0, y1 - y0))
                .collect();
            for (position, &child) in children.order.iter().enumerate() {
                self.layers[child].position = position;
            }
            let Layer {
                occ, inst, place, ..
            } = &self.layers[at];
            let [w, h] = place.size;
            let node = drawn_node(occ, &inst.effective_node, self.resolved);
            let (x, y, w, h) = compute_transformed_render_bounds(&node, place.world, w, h, &below);
            self.layers[at].bounds = [x, y, x + w, y + h];
            self.layers[at].children = children;
        }
    }

    fn siblings(&self, order: Vec<usize>) -> Siblings {
        let bounds: Vec<Edges> = order.iter().map(|&at| self.layers[at].bounds).collect();
        let is_mask = |at: usize| {
            let Layer { occ, inst, .. } = &self.layers[at];
            let node = &inst.effective_node;
            node.is_mask && is_active_sibling_mask(&drawn_node(occ, node, self.resolved))
        };
        Siblings {
            masks: (0..order.len()).filter(|&p| is_mask(order[p])).collect(),
            tree: PaintTree::new(&bounds),
            order,
        }
    }

    fn collect_pages(&mut self) {
        let roots: BTreeMap<&NodeId, usize> = (0..self.layers.len())
            .filter(|&at| self.layers[at].parent.is_none())
            .map(|at| (&self.layers[at].inst.source_node_id, at))
            .collect();
        for page in &self.doc.pages {
            let ids = page.root_children.iter();
            let order: Vec<usize> = ids.filter_map(|id| roots.get(id).copied()).collect();
            for (position, &root) in order.iter().enumerate() {
                self.layers[root].position = position;
                self.page_of_root.insert(root, self.pages.len());
            }
            let siblings = self.siblings(order);
            self.pages.push(siblings);
        }
    }

    pub(super) fn find(&self, occ: &OccurrenceId) -> Option<usize> {
        self.by_occurrence.get(occ.as_str()).copied()
    }

    pub(super) fn place(&self, at: usize) -> &Place {
        &self.layers[at].place
    }

    pub(super) fn parent(&self, at: usize) -> Option<usize> {
        self.layers[at].parent
    }

    pub(super) fn name(&self, at: usize) -> &'a str {
        let node = &self.layers[at].inst.effective_node;
        if node.name.is_empty() {
            node.id.as_str()
        } else {
            &node.name
        }
    }

    pub(super) fn look(&self, at: usize) -> &Look {
        let layer = &self.layers[at];
        layer.look.get_or_init(|| {
            let source = &layer.inst.source_node_id;
            let occ = resolve_occurrence(self.doc, self.resolved, layer.occ, source);
            let Some(occ) = occ else {
                return Look::unresolved(at);
            };
            let is_raw = matches!(occ.node, std::borrow::Cow::Borrowed(_));
            let tokens = is_raw.then_some(self.resolved);
            Look::of(&occ, at, &layer.place, self.resolved, tokens)
        })
    }

    /// The siblings of a layer that count for it, itself included.
    ///
    /// An artboard and a component are pictures of their own, wherever they lie on the page.
    fn siblings_of(&self, at: usize) -> Option<&Siblings> {
        let is_page = |parent: usize| {
            let kind = self.layers[parent].inst.effective_node.kind;
            matches!(kind, NodeKind::Document | NodeKind::Canvas)
        };
        let parent = self.layers[at].parent;
        if let Some(parent) = parent.filter(|&parent| !is_page(parent)) {
            return Some(&self.layers[parent].children);
        }
        let node = &self.layers[at].inst.effective_node;
        if node.is_artboard || is_definition(node.kind) {
            return None;
        }
        match parent {
            Some(parent) => Some(&self.layers[parent].children),
            None => Some(&self.pages[*self.page_of_root.get(&at)?]),
        }
    }

    /// The mask that cuts the sibling at `position`.
    fn mask_of(&self, siblings: &Siblings, position: usize) -> Option<usize> {
        let before = siblings.masks.partition_point(|&mask| mask < position);
        let mask = siblings.masks[..before].last()?;
        Some(siblings.order[*mask])
    }

    /// The mask over a layer of the chain of a text.
    pub(super) fn mask_over(&self, at: usize) -> Option<usize> {
        self.mask_of(self.siblings_of(at)?, self.layers[at].position)
    }

    /// Everything beside the layer `at` that touches `area`, below and above it.
    pub(super) fn around(&self, at: usize, area: Edges) -> [Vec<Item>; 2] {
        let mut around = [Vec::new(), Vec::new()];
        let Some(siblings) = self.siblings_of(at) else {
            return around;
        };
        let own = self.layers[at].position;
        let is_loose = self.layers[at].parent.is_none();
        for position in self.touching(siblings, area) {
            let sibling = siblings.order[position];
            let kind = self.layers[sibling].inst.effective_node.kind;
            if position == own || (is_loose && is_definition(kind)) {
                continue;
            }
            let side = &mut around[usize::from(position > own)];
            self.collect_masked(siblings, position, area, side);
        }
        around
    }

    fn touching(&self, siblings: &Siblings, area: Edges) -> Vec<usize> {
        let mut found = Vec::new();
        let tree = &siblings.tree;
        tree.query(siblings.order.len(), area, &mut found);
        found.retain(|&position| {
            siblings
                .order
                .get(position)
                .is_some_and(|&at| !is_disjoint(self.layers[at].bounds, area))
        });
        found
    }

    fn collect_masked(
        &self,
        siblings: &Siblings,
        position: usize,
        area: Edges,
        out: &mut Vec<Item>,
    ) {
        let at = siblings.order[position];
        if siblings.masks.binary_search(&position).is_ok() {
            return;
        }
        let Some(mask) = self.mask_of(siblings, position) else {
            self.collect(at, area, out);
            return;
        };
        let mut items = Vec::new();
        self.collect(at, area, &mut items);
        if !items.is_empty() {
            out.push(masked(items, mask, self.look(mask)));
        }
    }

    /// The layer `at` with its subtree, as far as it touches `area`.
    fn collect(&self, at: usize, area: Edges, out: &mut Vec<Item>) {
        let look = self.look(at);
        if !look.is_visible {
            return;
        }
        let mut children = Vec::new();
        if look.draws_children {
            let siblings = &self.layers[at].children;
            for position in self.touching(siblings, area) {
                self.collect_masked(siblings, position, area, &mut children);
            }
        }
        out.extend(composited(at, look, children, look.clip.clone()));
    }
}

fn is_definition(kind: NodeKind) -> bool {
    matches!(kind, NodeKind::Component | NodeKind::ComponentSet)
}

pub(super) fn masked(items: Vec<Item>, mask: usize, look: &Look) -> Item {
    Item::Group(Group {
        layer: mask,
        opacity: 1.0,
        spoiled: look.mask.is_none().then_some("mask"),
        cover: look.mask.clone().unwrap_or(Shape::Everywhere),
        items,
    })
}

/// A layer around the items of its children, which `clip` cuts.
pub(super) fn composited(
    layer: usize,
    look: &Look,
    children: Vec<Item>,
    clip: Option<Shape>,
) -> Vec<Item> {
    let mut items = look.under_children.clone();
    match clip {
        Some(cover) if !children.is_empty() => items.push(Item::Group(Group {
            layer,
            opacity: 1.0,
            spoiled: None,
            cover,
            items: children,
        })),
        _ => items.extend(children),
    }
    items.extend(look.over_children.iter().cloned());
    if items.is_empty() || (look.opacity >= 1.0 && look.spoiled.is_none()) {
        return items;
    }
    vec![Item::Group(Group {
        layer,
        opacity: look.opacity,
        spoiled: look.spoiled,
        cover: Shape::Everywhere,
        items,
    })]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_finds_every_run_that_touches_the_area_in_paint_order() {
        let cell = |at: usize| {
            let (x, y) = ((at % 10) as f32 * 10.0, (at / 10) as f32 * 10.0);
            [x, y, x + 9.0, y + 9.0]
        };
        for count in [0, 1, 8, 9, 64, 65, 700] {
            let bounds: Vec<Edges> = (0..count).map(cell).collect();
            let tree = PaintTree::new(&bounds);
            let area = [35.0, 35.0, 55.0, 55.0];
            let mut found = Vec::new();
            tree.query(count, area, &mut found);
            assert!(found.is_sorted(), "{count}: {found:?}");
            assert!(count < 700 || found.len() < 80, "{count}: {found:?}");
            found.retain(|&at| at < count && !is_disjoint(bounds[at], area));
            let all: Vec<usize> = (0..count)
                .filter(|&at| !is_disjoint(bounds[at], area))
                .collect();
            assert_eq!(found, all, "{count}");
        }
    }
}
