//! Geometry a render-only import takes from the file as stored, keyed by wire GUID path.
//!
//! A path of one GUID is a node's own record. A longer path is an instance followed by the GUIDs that lead to a layer inside it.
use std::ops::Range;

mod unloaded_layers;

pub use unloaded_layers::{UnloadedLayer, UnloadedLayers};

use super::wire_render_only::reserve_charged;
use crate::error::{DesignError, DesignResult};
use crate::ir::WireGuid;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

const _: () = assert!(size_of::<StoredBox>() <= 48);

/// Everything a render-only import keeps besides records and blobs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenderFacts {
    /// Stored sizes and transforms.
    pub boxes: StoredBoxTable,
    /// Stored text decoration rectangles.
    pub decorations: DecorationTable,
    /// Stored stroke outlines.
    pub derived_strokes: DerivedStrokeTable,
    /// Page layers a scoped import left out below its targets.
    pub unloaded_layers: UnloadedLayers,
    /// Which instances state what their components give them.
    pub instances: InstanceRecords,
}

/// Tells the records of Figma, which are complete, from those that we write, which leave out what the source does not state.
///
/// Figma stores `derivedSymbolData` for every instance, even without a layer; we never do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstanceRecords {
    bare: Vec<WireGuid>,
    complete: usize,
}

impl InstanceRecords {
    pub(crate) fn push(
        &mut self,
        guid: WireGuid,
        is_complete: bool,
        budget: &RequestMemoryBudget,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<()> {
        if is_complete {
            self.complete += 1;
            return Ok(());
        }
        reserve_charged(&mut self.bare, 1, budget, reservation)?;
        self.bare.push(guid);
        Ok(())
    }

    /// Makes [`Self::is_bare`] usable once all are added.
    pub(crate) fn sort(&mut self) {
        self.bare.sort_unstable();
    }

    /// Whether the record of this instance leaves out what it takes from its component.
    pub fn is_bare(&self, guid: WireGuid) -> bool {
        self.bare.binary_search(&guid).is_ok()
    }

    /// Whether there are instances and none of them comes from Figma.
    pub fn are_all_bare(&self) -> bool {
        self.complete == 0 && !self.bare.is_empty()
    }
}

impl RenderFacts {
    /// Whether no table has an entry.
    pub fn is_empty(&self) -> bool {
        self.boxes.is_empty()
            && self.decorations.is_empty()
            && self.derived_strokes.is_empty()
            && self.unloaded_layers.is_empty()
            && self.instances.bare.is_empty()
    }

    /// Heap bytes allocated by all tables.
    pub fn heap_bytes(&self) -> usize {
        self.boxes.heap_bytes()
            + self.decorations.heap_bytes()
            + self.derived_strokes.heap_bytes()
            + self.unloaded_layers.heap_bytes()
            + vec_bytes(&self.instances.bare)
    }

    /// Frees the unused capacity of all tables.
    pub fn shrink_to_fit(&mut self) {
        self.boxes.shrink_to_fit();
        self.decorations.shrink_to_fit();
        self.derived_strokes.shrink_to_fit();
        self.unloaded_layers.shrink_to_fit();
        self.instances.bare.shrink_to_fit();
    }
}

/// The stored size and transform of one path; floats compare by their bits.
#[derive(Debug, Clone)]
pub struct StoredBox {
    /// Where the path is in its table.
    pub path: Range<u32>,
    /// Width and height, if stated.
    pub size: Option<[f32; 2]>,
    /// `m00, m01, m02, m10, m11, m12` relative to the parent, if stated.
    pub transform: Option<[f32; 6]>,
}

impl PartialEq for StoredBox {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
            && self.size.map(float_bits) == other.size.map(float_bits)
            && self.transform.map(float_bits) == other.transform.map(float_bits)
    }
}

impl Eq for StoredBox {}

/// How much larger an instance shows the layers of its component; the factor compares by its bits.
#[derive(Debug, Clone, Copy)]
pub struct InstanceScale {
    /// The instance itself.
    pub instance: WireGuid,
    /// The factor as stored, usable or not.
    pub factor: f32,
}

impl InstanceScale {
    /// Whether the factor can scale a layer; [`StoredBoxTable::scale_of`] ignores any other.
    pub fn is_usable(&self) -> bool {
        self.factor.is_finite() && self.factor > 0.0
    }
}

impl PartialEq for InstanceScale {
    fn eq(&self, other: &Self) -> bool {
        self.instance == other.instance && self.factor.to_bits() == other.factor.to_bits()
    }
}

impl Eq for InstanceScale {}

/// Stored boxes by path, and the scales of the instances they are in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoredBoxTable {
    paths: Vec<WireGuid>,
    entries: Vec<StoredBox>,
    scales: Vec<InstanceScale>,
}

impl StoredBoxTable {
    /// Number of entries, without scales.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there is neither an entry nor a scale.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.scales.is_empty()
    }

    /// Heap bytes allocated, used or not.
    pub fn heap_bytes(&self) -> usize {
        vec_bytes(&self.paths) + vec_bytes(&self.entries) + vec_bytes(&self.scales)
    }

    /// Frees unused capacity; the caller shrinks the reservation to [`Self::heap_bytes`].
    pub fn shrink_to_fit(&mut self) {
        self.paths.shrink_to_fit();
        self.entries.shrink_to_fit();
        self.scales.shrink_to_fit();
    }

    /// Adds an entry, charging every growth to `reservation`; an error adds nothing.
    pub fn push(
        &mut self,
        path: &[WireGuid],
        size: Option<[f32; 2]>,
        transform: Option<[f32; 6]>,
        budget: &RequestMemoryBudget,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<()> {
        let range = path_range(&self.paths, path)?;
        reserve_charged(&mut self.paths, path.len(), budget, reservation)?;
        reserve_charged(&mut self.entries, 1, budget, reservation)?;
        self.paths.extend_from_slice(path);
        self.entries.push(StoredBox {
            path: range,
            size,
            transform,
        });
        Ok(())
    }

    /// Adds the scale of `instance`, charged like [`Self::push`]; an error adds nothing.
    pub fn push_scale(
        &mut self,
        instance: WireGuid,
        factor: f32,
        budget: &RequestMemoryBudget,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<()> {
        reserve_charged(&mut self.scales, 1, budget, reservation)?;
        self.scales.push(InstanceScale { instance, factor });
        Ok(())
    }

    /// Every scale, also those that are not usable.
    pub fn scales(&self) -> &[InstanceScale] {
        &self.scales
    }

    /// The product of the usable factors of `instances`; needs [`Self::sort_and_dedup`] first.
    pub fn scale_of(&self, instances: &[WireGuid]) -> f32 {
        if self.scales.is_empty() {
            return 1.0;
        }
        let scales = instances.iter().filter_map(|guid| {
            let found = self.scales.binary_search_by_key(guid, |s| s.instance);
            found.ok().map(|index| &self.scales[index])
        });
        scales
            .filter(|scale| scale.is_usable())
            .map(|scale| scale.factor)
            .product()
    }

    /// Lets `f` rewrite the path of each entry in place; call [`Self::sort_and_dedup`] afterwards.
    ///
    /// A scale belongs to the instance's own GUID, which needs no rewriting.
    pub fn remap_paths(&mut self, f: impl FnMut(&mut [WireGuid])) {
        remap(&mut self.paths, &self.entries, f);
    }

    /// Sorts by path or instance and keeps the entry and the scale pushed first of equal ones.
    ///
    /// Returns the first GUID of every dropped entry's path and the instance of every dropped scale.
    pub fn sort_and_dedup(&mut self) -> Vec<WireGuid> {
        let mut dropped = sort_and_dedup(&self.paths, &mut self.entries);
        self.scales.sort_by_key(|scale| scale.instance);
        self.scales.dedup_by(|later, first| {
            let same = later.instance == first.instance;
            if same {
                dropped.push(later.instance);
            }
            same
        });
        dropped
    }

    /// The entry of exactly `path`; needs [`Self::sort_and_dedup`] first.
    pub fn get(&self, path: &[WireGuid]) -> Option<&StoredBox> {
        find(&self.paths, &self.entries, path)
    }

    /// Size and transform of the last node of `trail`, which starts at the outermost instance.
    ///
    /// The outermost path that states a value wins, for size and transform separately. A stated value is final
    /// for the instance its path starts at, so only the instances around that one scale it. Needs
    /// [`Self::sort_and_dedup`] first.
    pub fn lookup(&self, trail: &[WireGuid]) -> (Option<[f32; 2]>, Option<[f32; 6]>) {
        let (mut size, mut transform) = (None, None);
        for start in 0..trail.len() {
            let Some(entry) = find(&self.paths, &self.entries, &trail[start..]) else {
                continue;
            };
            let scale = self.scale_of(&trail[..start]);
            let scaled = |value: f32| if scale == 1.0 { value } else { value * scale };
            size = size.or(entry.size.map(|size| size.map(scaled)));
            transform = transform.or(entry.transform.map(|[m00, m01, m02, m10, m11, m12]| {
                [m00, m01, scaled(m02), m10, m11, scaled(m12)]
            }));
            if size.is_some() && transform.is_some() {
                break;
            }
        }
        (size, transform)
    }

    /// Every entry with its path.
    pub fn entries(&self) -> impl Iterator<Item = (&[WireGuid], &StoredBox)> {
        with_paths(&self.paths, &self.entries)
    }
}

/// The decoration rectangles of one path; no rectangle means the text is known to have no decoration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecorationRun {
    /// Where the path is in its table.
    pub path: Range<u32>,
    /// Where the rectangles are in the table; [`DecorationTable::rects`] reads them.
    pub rects: Range<u32>,
}

/// One underline or strikethrough rectangle; floats compare by their bits.
#[derive(Debug, Clone, Copy)]
pub struct DecorationRect {
    /// The entry of the text's style override table that paints it.
    pub style_id: u32,
    /// `x, y, width, height` in node space.
    pub rect: [f32; 4],
}

impl PartialEq for DecorationRect {
    fn eq(&self, other: &Self) -> bool {
        self.style_id == other.style_id && float_bits(self.rect) == float_bits(other.rect)
    }
}

impl Eq for DecorationRect {}

/// Stored text decorations by path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DecorationTable {
    paths: Vec<WireGuid>,
    entries: Vec<DecorationRun>,
    rects: Vec<DecorationRect>,
}

impl DecorationTable {
    /// Number of entries, including those without rectangles.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there is no entry.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Heap bytes allocated, used or not.
    pub fn heap_bytes(&self) -> usize {
        vec_bytes(&self.paths) + vec_bytes(&self.entries) + vec_bytes(&self.rects)
    }

    /// Frees unused capacity; the caller shrinks the reservation to [`Self::heap_bytes`].
    pub fn shrink_to_fit(&mut self) {
        self.paths.shrink_to_fit();
        self.entries.shrink_to_fit();
        self.rects.shrink_to_fit();
    }

    /// Adds an entry, charging every growth to `reservation`; an error adds nothing.
    pub fn push(
        &mut self,
        path: &[WireGuid],
        rects: &[DecorationRect],
        budget: &RequestMemoryBudget,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<()> {
        let path_range = path_range(&self.paths, path)?;
        let rect_range = next_range(self.rects.len(), rects.len())?;
        reserve_charged(&mut self.paths, path.len(), budget, reservation)?;
        reserve_charged(&mut self.entries, 1, budget, reservation)?;
        reserve_charged(&mut self.rects, rects.len(), budget, reservation)?;
        self.paths.extend_from_slice(path);
        self.rects.extend_from_slice(rects);
        self.entries.push(DecorationRun {
            path: path_range,
            rects: rect_range,
        });
        Ok(())
    }

    /// Lets `f` rewrite the path of each entry in place; call [`Self::sort_and_dedup`] afterwards.
    pub fn remap_paths(&mut self, f: impl FnMut(&mut [WireGuid])) {
        remap(&mut self.paths, &self.entries, f);
    }

    /// Sorts by path and keeps the entry pushed first of equal paths.
    ///
    /// Returns the first GUID of every dropped entry's path.
    pub fn sort_and_dedup(&mut self) -> Vec<WireGuid> {
        sort_and_dedup(&self.paths, &mut self.entries)
    }

    /// The entry of exactly `path`; needs [`Self::sort_and_dedup`] first.
    pub fn get(&self, path: &[WireGuid]) -> Option<&DecorationRun> {
        find(&self.paths, &self.entries, path)
    }

    /// The rectangles of `run`, which is an entry of this table.
    pub fn rects(&self, run: &DecorationRun) -> &[DecorationRect] {
        slice_of(&self.rects, &run.rects)
    }

    /// The rectangles of the last node of `trail`, which starts at the outermost instance.
    ///
    /// The outermost path with an entry wins, even one without rectangles. Needs [`Self::sort_and_dedup`] first.
    pub fn lookup(&self, trail: &[WireGuid]) -> Option<&[DecorationRect]> {
        find_suffixes(&self.paths, &self.entries, trail)
            .next()
            .map(|run| self.rects(run))
    }

    /// Every entry with its path.
    pub fn entries(&self) -> impl Iterator<Item = (&[WireGuid], &DecorationRun)> {
        with_paths(&self.paths, &self.entries)
    }
}

/// The stored stroke outlines of one path; no outline means the stroke is known to cover nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedStrokeRun {
    /// Where the path is in its table.
    pub path: Range<u32>,
    /// Where the outlines are in the table; [`DerivedStrokeTable::outlines`] reads them.
    pub outlines: Range<u32>,
}

/// One filled outline of a stroke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DerivedStrokeOutline {
    /// Index of the path commands in the message's blobs.
    pub commands_blob: u32,
    /// Whether the wire winding rule is `ODD`.
    pub even_odd: bool,
}

/// Stored stroke outlines by path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DerivedStrokeTable {
    paths: Vec<WireGuid>,
    entries: Vec<DerivedStrokeRun>,
    outlines: Vec<DerivedStrokeOutline>,
}

impl DerivedStrokeTable {
    /// Number of entries, including those without outlines.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there is no entry.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Heap bytes allocated, used or not.
    pub fn heap_bytes(&self) -> usize {
        vec_bytes(&self.paths) + vec_bytes(&self.entries) + vec_bytes(&self.outlines)
    }

    /// Frees unused capacity; the caller shrinks the reservation to [`Self::heap_bytes`].
    pub fn shrink_to_fit(&mut self) {
        self.paths.shrink_to_fit();
        self.entries.shrink_to_fit();
        self.outlines.shrink_to_fit();
    }

    /// Adds an entry, charging every growth to `reservation`; an error adds nothing.
    pub fn push(
        &mut self,
        path: &[WireGuid],
        outlines: &[DerivedStrokeOutline],
        budget: &RequestMemoryBudget,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<()> {
        let path_range = path_range(&self.paths, path)?;
        let outline_range = next_range(self.outlines.len(), outlines.len())?;
        reserve_charged(&mut self.paths, path.len(), budget, reservation)?;
        reserve_charged(&mut self.entries, 1, budget, reservation)?;
        reserve_charged(&mut self.outlines, outlines.len(), budget, reservation)?;
        self.paths.extend_from_slice(path);
        self.outlines.extend_from_slice(outlines);
        self.entries.push(DerivedStrokeRun {
            path: path_range,
            outlines: outline_range,
        });
        Ok(())
    }

    /// Lets `f` rewrite the path of each entry in place; call [`Self::sort_and_dedup`] afterwards.
    pub fn remap_paths(&mut self, f: impl FnMut(&mut [WireGuid])) {
        remap(&mut self.paths, &self.entries, f);
    }

    /// Sorts by path and keeps the entry pushed first of equal paths.
    ///
    /// Returns the first GUID of every dropped entry's path.
    pub fn sort_and_dedup(&mut self) -> Vec<WireGuid> {
        sort_and_dedup(&self.paths, &mut self.entries)
    }

    /// The entry of exactly `path`; needs [`Self::sort_and_dedup`] first.
    pub fn get(&self, path: &[WireGuid]) -> Option<&DerivedStrokeRun> {
        find(&self.paths, &self.entries, path)
    }

    /// The outlines of `run`, which is an entry of this table.
    pub fn outlines(&self, run: &DerivedStrokeRun) -> &[DerivedStrokeOutline] {
        slice_of(&self.outlines, &run.outlines)
    }

    /// The outlines of the last node of `trail`, which starts at the outermost instance.
    ///
    /// The outermost path with an entry wins, even one without outlines. Needs [`Self::sort_and_dedup`] first.
    pub fn lookup(&self, trail: &[WireGuid]) -> Option<&[DerivedStrokeOutline]> {
        find_suffixes(&self.paths, &self.entries, trail)
            .next()
            .map(|run| self.outlines(run))
    }

    /// Every entry with its path.
    pub fn entries(&self) -> impl Iterator<Item = (&[WireGuid], &DerivedStrokeRun)> {
        with_paths(&self.paths, &self.entries)
    }
}

/// An entry whose path is a range of its table's `paths`.
trait PathEntry {
    fn path(&self) -> &Range<u32>;
}

impl PathEntry for StoredBox {
    fn path(&self) -> &Range<u32> {
        &self.path
    }
}

impl PathEntry for DecorationRun {
    fn path(&self) -> &Range<u32> {
        &self.path
    }
}

impl PathEntry for DerivedStrokeRun {
    fn path(&self) -> &Range<u32> {
        &self.path
    }
}

fn slice_of<'a, T>(items: &'a [T], range: &Range<u32>) -> &'a [T] {
    &items[range.start as usize..range.end as usize]
}

fn find<'a, E: PathEntry>(
    paths: &[WireGuid],
    entries: &'a [E],
    path: &[WireGuid],
) -> Option<&'a E> {
    entries
        .binary_search_by(|entry| slice_of(paths, entry.path()).cmp(path))
        .ok()
        .map(|index| &entries[index])
}

/// The entries of `trail`, then of `trail` without its first GUID, down to its last GUID alone.
fn find_suffixes<'a, E: PathEntry>(
    paths: &'a [WireGuid],
    entries: &'a [E],
    trail: &[WireGuid],
) -> impl Iterator<Item = &'a E> {
    (0..trail.len()).filter_map(move |start| find(paths, entries, &trail[start..]))
}

fn with_paths<'a, E: PathEntry>(
    paths: &'a [WireGuid],
    entries: &'a [E],
) -> impl Iterator<Item = (&'a [WireGuid], &'a E)> {
    entries
        .iter()
        .map(move |entry| (slice_of(paths, entry.path()), entry))
}

fn remap<E: PathEntry>(paths: &mut [WireGuid], entries: &[E], mut f: impl FnMut(&mut [WireGuid])) {
    for entry in entries {
        let Range { start, end } = *entry.path();
        f(&mut paths[start as usize..end as usize]);
    }
}

fn sort_and_dedup<E: PathEntry>(paths: &[WireGuid], entries: &mut Vec<E>) -> Vec<WireGuid> {
    let path_of = |entry: &E| slice_of(paths, entry.path());
    // Paths are never empty, so their starts follow push order and make this sort stable without a buffer.
    entries.sort_unstable_by(|a, b| {
        path_of(a)
            .cmp(path_of(b))
            .then_with(|| a.path().start.cmp(&b.path().start))
    });
    let mut dropped = Vec::new();
    entries.dedup_by(|later, first| {
        let same = path_of(later) == path_of(first);
        if same {
            dropped.push(path_of(later)[0]);
        }
        same
    });
    dropped
}

fn path_range(paths: &[WireGuid], path: &[WireGuid]) -> DesignResult<Range<u32>> {
    if path.is_empty() {
        return Err(DesignError::Internal(
            "a render fact needs a path of at least one GUID".to_owned(),
        ));
    }
    next_range(paths.len(), path.len())
}

fn next_range(start: usize, len: usize) -> DesignResult<Range<u32>> {
    let end = start.saturating_add(len);
    match (u32::try_from(start), u32::try_from(end)) {
        (Ok(start), Ok(end)) => Ok(start..end),
        _ => Err(DesignError::Codec(
            "render facts exceed u32 indices".to_owned(),
        )),
    }
}

fn vec_bytes<T>(items: &Vec<T>) -> usize {
    items.capacity() * size_of::<T>()
}

fn float_bits<const N: usize>(values: [f32; N]) -> [u32; N] {
    values.map(f32::to_bits)
}

#[cfg(test)]
mod tests;
