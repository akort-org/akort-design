//! Page layers below a render target that a scoped import did not load, as far as a background blur must know them.
use super::{float_bits, reserve_charged};
use crate::error::DesignResult;
use crate::ir::{NodeId, WireGuid};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

/// A layer that lies directly on a page; its bounds compare by their bits.
#[derive(Debug, Clone)]
pub struct UnloadedLayer {
    /// The page it lies on.
    pub page: NodeId,
    /// Its place among the layers of the page, before `guid`.
    pub order_key: String,
    /// Breaks ties of `order_key`.
    pub guid: WireGuid,
    /// The id a full import gives it.
    pub id: NodeId,
    /// Name of the layer.
    pub name: String,
    /// `[x0, y0, x1, y1]` on the page of all in it whose place is known, with strokes and effects.
    pub bounds: Option<[f32; 4]>,
    /// The stored values hide the layer, but a variable that may show it decides.
    pub may_be_hidden: bool,
    /// It has parts beyond `bounds`, such as the content of an instance, whose place was not read.
    pub may_reach_further: bool,
}

impl PartialEq for UnloadedLayer {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
            && self.page == other.page
            && self.id == other.id
            && self.name == other.name
            && self.bounds.map(float_bits) == other.bounds.map(float_bits)
            && self.may_be_hidden == other.may_be_hidden
            && self.may_reach_further == other.may_reach_further
    }
}

impl Eq for UnloadedLayer {}

impl UnloadedLayer {
    /// Sorts the layers of one page from bottom to top.
    pub fn key(&self) -> (&str, WireGuid) {
        (&self.order_key, self.guid)
    }

    fn heap_bytes(&self) -> usize {
        self.page.0.capacity()
            + self.order_key.capacity()
            + self.id.0.capacity()
            + self.name.capacity()
    }
}

/// The unloaded layers of every page, from bottom to top; empty unless a loaded node has a background blur.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnloadedLayers(Vec<UnloadedLayer>);

impl UnloadedLayers {
    /// Whether no layer is known to be missing.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Heap bytes allocated, used or not.
    pub fn heap_bytes(&self) -> usize {
        let texts: usize = self.0.iter().map(UnloadedLayer::heap_bytes).sum();
        self.0.capacity() * size_of::<UnloadedLayer>() + texts
    }

    /// Frees unused capacity; the caller shrinks the reservation to [`Self::heap_bytes`].
    pub fn shrink_to_fit(&mut self) {
        self.0.shrink_to_fit();
    }

    /// Adds a layer, charged to `reservation`; call [`Self::sort`] after the last one.
    pub fn push(
        &mut self,
        layer: UnloadedLayer,
        budget: &RequestMemoryBudget,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<()> {
        let texts = budget.try_reserve(layer.heap_bytes())?;
        reserve_charged(&mut self.0, 1, budget, reservation)?;
        reservation.absorb(texts);
        self.0.push(layer);
        Ok(())
    }

    /// Brings the layers of each page into their order.
    pub fn sort(&mut self) {
        self.0
            .sort_by(|a, b| (&a.page, a.key()).cmp(&(&b.page, b.key())));
    }

    /// The layers of `page` from bottom to top.
    pub fn on_page<'a>(&'a self, page: &'a NodeId) -> impl Iterator<Item = &'a UnloadedLayer> {
        self.0.iter().filter(move |layer| layer.page == *page)
    }
}
