//! Geometry a render-only import takes from the file as stored, keyed by wire GUID path.
//!
//! A path of one GUID is a node's own record. A longer path is an instance followed by the GUIDs that lead to a layer inside it.
use std::ops::Range;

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
}

impl RenderFacts {
    /// Whether no table has an entry.
    pub fn is_empty(&self) -> bool {
        self.boxes.is_empty() && self.decorations.is_empty() && self.derived_strokes.is_empty()
    }

    /// Heap bytes allocated by all tables.
    pub fn heap_bytes(&self) -> usize {
        self.boxes.heap_bytes() + self.decorations.heap_bytes() + self.derived_strokes.heap_bytes()
    }

    /// Frees the unused capacity of all tables.
    pub fn shrink_to_fit(&mut self) {
        self.boxes.shrink_to_fit();
        self.decorations.shrink_to_fit();
        self.derived_strokes.shrink_to_fit();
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
mod tests {
    use super::*;
    use crate::ir::wire_render_only::{RetainedMessage, RetainedMessageBuilder};

    const MIB: usize = 1024 * 1024;
    const MOVE: [f32; 6] = [1.0, 0.0, 5.0, 0.0, 1.0, 6.0];

    fn path(ids: &[u32]) -> Vec<WireGuid> {
        ids.iter().map(|&id| WireGuid::new(1, id)).collect()
    }

    fn rect(style_id: u32, x: f32) -> DecorationRect {
        DecorationRect {
            style_id,
            rect: [x, 1.0, 2.0, 3.0],
        }
    }

    fn outline(commands_blob: u32) -> DerivedStrokeOutline {
        DerivedStrokeOutline {
            commands_blob,
            even_odd: commands_blob % 2 == 1,
        }
    }

    struct Fixture {
        budget: RequestMemoryBudget,
        reservation: MemoryReservation,
        facts: RenderFacts,
    }

    impl Fixture {
        fn new(limit: usize) -> Self {
            let budget = RequestMemoryBudget::new(limit);
            Self {
                reservation: budget.try_reserve(0).unwrap(),
                budget,
                facts: RenderFacts::default(),
            }
        }

        fn push_box(
            &mut self,
            ids: &[u32],
            size: Option<[f32; 2]>,
            transform: Option<[f32; 6]>,
        ) -> DesignResult<()> {
            let (budget, reservation) = (&self.budget, &mut self.reservation);
            let boxes = &mut self.facts.boxes;
            boxes.push(&path(ids), size, transform, budget, reservation)
        }

        fn push_scale(&mut self, id: u32, factor: f32) -> DesignResult<()> {
            let (budget, reservation) = (&self.budget, &mut self.reservation);
            let boxes = &mut self.facts.boxes;
            boxes.push_scale(WireGuid::new(1, id), factor, budget, reservation)
        }

        fn push_rects(&mut self, ids: &[u32], rects: &[DecorationRect]) -> DesignResult<()> {
            let (budget, reservation) = (&self.budget, &mut self.reservation);
            let decorations = &mut self.facts.decorations;
            decorations.push(&path(ids), rects, budget, reservation)
        }

        fn push_outlines(
            &mut self,
            ids: &[u32],
            outlines: &[DerivedStrokeOutline],
        ) -> DesignResult<()> {
            let (budget, reservation) = (&self.budget, &mut self.reservation);
            let strokes = &mut self.facts.derived_strokes;
            strokes.push(&path(ids), outlines, budget, reservation)
        }
    }

    fn message(budget: &RequestMemoryBudget) -> RetainedMessage {
        let mut builder = RetainedMessageBuilder::new(budget).unwrap();
        builder.push_record(b"first").unwrap();
        builder.push_record(b"second").unwrap();
        builder.finish().unwrap()
    }

    #[test]
    fn lookup_goes_from_the_outermost_path_to_the_leaf() {
        let mut fixture = Fixture::new(MIB);
        for ids in [&[3][..], &[1, 2, 3], &[2, 3]] {
            let size = Some([ids.len() as f32, 0.0]);
            fixture.push_box(ids, size, Some(MOVE)).unwrap();
            fixture
                .push_rects(ids, &[rect(ids.len() as u32, 0.0)])
                .unwrap();
            fixture
                .push_outlines(ids, &[outline(ids.len() as u32)])
                .unwrap();
        }
        let RenderFacts {
            boxes,
            decorations,
            derived_strokes,
        } = &mut fixture.facts;
        assert_eq!(DerivedStrokeTable::default().lookup(&path(&[3])), None);
        assert!(derived_strokes.sort_and_dedup().is_empty());
        assert_eq!(derived_strokes.len(), 3);
        assert!(boxes.sort_and_dedup().is_empty());
        assert!(decorations.sort_and_dedup().is_empty());
        assert_eq!((boxes.len(), decorations.len()), (3, 3));
        for (trail, found) in [
            (&[1, 2, 3][..], 3),
            (&[9, 2, 3], 2),
            (&[2, 3], 2),
            (&[1, 3], 1),
            (&[3], 1),
        ] {
            let trail = path(trail);
            let size = Some([found as f32, 0.0]);
            assert_eq!(boxes.lookup(&trail), (size, Some(MOVE)));
            let rects = decorations.lookup(&trail);
            assert_eq!(rects, Some(&[rect(found, 0.0)][..]));
            let outlines = derived_strokes.lookup(&trail);
            assert_eq!(outlines, Some(&[outline(found)][..]));
        }
        for missing in [&[][..], &[1], &[1, 2], &[3, 4]] {
            let trail = path(missing);
            assert_eq!(boxes.lookup(&trail), (None, None));
            assert_eq!(decorations.lookup(&trail), None);
            assert_eq!(derived_strokes.lookup(&trail), None);
        }
        assert!(boxes.get(&path(&[2, 3])).is_some());
        assert!(boxes.get(&path(&[1, 3])).is_none());
        assert!(decorations.get(&path(&[1, 3])).is_none());
        let sorted: Vec<_> = boxes.entries().map(|(path, _)| path.to_vec()).collect();
        assert_eq!(sorted, [path(&[1, 2, 3]), path(&[2, 3]), path(&[3])]);
        assert_eq!(decorations.entries().count(), 3);
        assert_eq!(derived_strokes.entries().count(), 3);
    }

    #[test]
    fn size_and_transform_fall_back_separately() {
        let mut fixture = Fixture::new(MIB);
        fixture.push_box(&[1, 2], Some([4.0, 5.0]), None).unwrap();
        fixture
            .push_box(&[2], Some([1.0, 1.0]), Some(MOVE))
            .unwrap();
        let boxes = &mut fixture.facts.boxes;
        boxes.sort_and_dedup();
        let both = (Some([4.0, 5.0]), Some(MOVE));
        assert_eq!(boxes.lookup(&path(&[1, 2])), both);
    }

    #[test]
    fn only_the_instances_around_the_one_that_states_a_value_scale_it() {
        let mut fixture = Fixture::new(MIB);
        fixture.push_scale(2, 2.0).unwrap();
        fixture.push_scale(1, 1.25).unwrap();
        let (size, turned) = ([4.0, 8.0], [0.0, -1.0, 4.0, 1.0, 0.0, 8.0]);
        for ids in [&[1, 2, 3][..], &[2, 4], &[5], &[6]] {
            fixture.push_box(ids, Some(size), Some(turned)).unwrap();
        }
        fixture.push_box(&[1, 2, 6], Some(size), None).unwrap();
        let boxes = &mut fixture.facts.boxes;
        assert!(boxes.sort_and_dedup().is_empty());
        for (layer, size_scale, offset_scale) in
            [(3, 1.0, 1.0), (4, 1.25, 1.25), (5, 2.5, 2.5), (6, 1.0, 2.5)]
        {
            let size = size.map(|side| side * size_scale);
            let (x, y) = (4.0 * offset_scale, 8.0 * offset_scale);
            let expected = (Some(size), Some([0.0, -1.0, x, 1.0, 0.0, y]));
            assert_eq!(boxes.lookup(&path(&[1, 2, layer])), expected, "{layer}");
        }
        assert_eq!(boxes.lookup(&path(&[1, 2, 7])), (None, None));
    }

    #[test]
    fn unusable_scales_are_ignored_and_repeated_ones_reported() {
        let mut fixture = Fixture::new(MIB);
        assert_eq!(fixture.facts.boxes.scale_of(&path(&[1])), 1.0);
        let unusable = [(5, 0.0), (3, f32::NAN), (4, -2.0), (2, f32::INFINITY)];
        for (id, factor) in [(1, 0.5)].into_iter().chain(unusable).chain([(1, 3.0)]) {
            fixture.push_scale(id, factor).unwrap();
        }
        assert!(!fixture.facts.is_empty());
        let boxes = &mut fixture.facts.boxes;
        assert_eq!(boxes.sort_and_dedup(), path(&[1]));
        assert_eq!((boxes.len(), boxes.scales().len()), (0, 5));
        assert_eq!(*boxes, boxes.clone(), "NaN equals itself");
        let usable = boxes.scales().iter().map(InstanceScale::is_usable);
        assert!(usable.eq([true, false, false, false, false]));
        assert_eq!(boxes.scale_of(&path(&[1, 2, 3, 4, 5, 6])), 0.5);
    }

    #[test]
    fn an_empty_entry_hides_the_inner_one() {
        let mut fixture = Fixture::new(MIB);
        fixture.push_rects(&[2], &[rect(7, 0.0)]).unwrap();
        fixture.push_rects(&[1, 2], &[]).unwrap();
        let decorations = &mut fixture.facts.decorations;
        decorations.sort_and_dedup();
        assert_eq!(decorations.lookup(&path(&[1, 2])), Some(&[][..]));
        let own = decorations.lookup(&path(&[2]));
        assert_eq!(own, Some(&[rect(7, 0.0)][..]));
        assert_eq!(decorations.lookup(&path(&[3])), None);

        fixture.push_outlines(&[2], &[outline(7)]).unwrap();
        fixture.push_outlines(&[1, 2], &[]).unwrap();
        let strokes = &mut fixture.facts.derived_strokes;
        strokes.sort_and_dedup();
        assert_eq!(strokes.lookup(&path(&[1, 2])), Some(&[][..]));
        assert_eq!(strokes.lookup(&path(&[2])), Some(&[outline(7)][..]));
    }

    #[test]
    fn remapped_duplicates_keep_the_first_and_report_the_owner() {
        let mut fixture = Fixture::new(MIB);
        for (ids, value) in [(&[5, 30][..], 1.0), (&[4], 2.0), (&[5, 20], 3.0)] {
            fixture.push_box(ids, Some([value, value]), None).unwrap();
            fixture.push_rects(ids, &[rect(1, value)]).unwrap();
            fixture
                .push_outlines(ids, &[outline(value as u32)])
                .unwrap();
        }
        let to_real = |path: &mut [WireGuid]| {
            if let [_, layer] = path {
                *layer = WireGuid::new(1, 9);
            }
        };
        let RenderFacts {
            boxes,
            decorations,
            derived_strokes,
        } = &mut fixture.facts;
        boxes.remap_paths(to_real);
        decorations.remap_paths(to_real);
        derived_strokes.remap_paths(to_real);
        assert_eq!(derived_strokes.sort_and_dedup(), path(&[5]));
        assert_eq!(derived_strokes.len(), 2);
        let kept = derived_strokes.get(&path(&[5, 9])).unwrap();
        assert_eq!(derived_strokes.outlines(kept), [outline(1)]);
        assert_eq!(boxes.sort_and_dedup(), path(&[5]));
        assert_eq!(decorations.sort_and_dedup(), path(&[5]));
        assert_eq!((boxes.len(), decorations.len()), (2, 2));
        let kept = boxes.get(&path(&[5, 9])).unwrap();
        assert_eq!(kept.size, Some([1.0, 1.0]));
        let kept = decorations.get(&path(&[5, 9])).unwrap();
        assert_eq!(decorations.rects(kept), [rect(1, 1.0)]);
        assert!(boxes.get(&path(&[4])).is_some());
    }

    #[test]
    fn a_stroke_run_keeps_its_outlines_when_remapping_reorders_the_entries() {
        let mut fixture = Fixture::new(MIB);
        let (first, second) = ([7, 4, 9].map(outline), [2, 3].map(outline));
        fixture.push_outlines(&[5, 10], &first).unwrap();
        fixture.push_outlines(&[5, 20], &second).unwrap();
        let strokes = &mut fixture.facts.derived_strokes;
        strokes.remap_paths(|path| path[1].local_id = 50 - path[1].local_id);
        assert!(strokes.sort_and_dedup().is_empty());
        let entries = strokes.entries();
        let runs: Vec<_> = entries.map(|(p, run)| (p, strokes.outlines(run))).collect();
        let (low, high) = (path(&[5, 30]), path(&[5, 40]));
        assert_eq!(runs, [(&low[..], &second[..]), (&high[..], &first[..])]);
        assert!(runs[1].1[0].even_odd && !runs[1].1[1].even_odd);
    }

    #[test]
    fn an_empty_path_and_an_index_past_u32_are_errors() {
        let mut fixture = Fixture::new(MIB);
        for result in [
            fixture.push_box(&[], None, None),
            fixture.push_rects(&[], &[]),
            fixture.push_outlines(&[], &[]),
        ] {
            assert!(matches!(result, Err(DesignError::Internal(_))));
        }
        assert!(fixture.facts.is_empty());
        let max = u32::MAX as usize;
        assert_eq!(next_range(max - 1, 1).unwrap(), u32::MAX - 1..u32::MAX);
        for (start, len) in [(max, 1), (usize::MAX, 1)] {
            let result = next_range(start, len);
            assert!(matches!(result, Err(DesignError::Codec(_))));
        }
    }

    #[test]
    fn a_full_budget_leaves_the_tables_unchanged() {
        type Push = fn(&mut Fixture, u32) -> DesignResult<()>;
        let pushes: [Push; 4] = [
            |fixture, id| fixture.push_scale(id, 2.0),
            |fixture, id| fixture.push_box(&[1, id], Some([1.0, 2.0]), None),
            |fixture, id| fixture.push_rects(&[1, id], &[rect(id, 0.0); 3]),
            |fixture, id| fixture.push_outlines(&[1, id], &[outline(id); 3]),
        ];
        for push in pushes {
            let mut fixture = Fixture::new(1_000);
            let mut pushed = 0;
            let error = loop {
                let before = fixture.facts.clone();
                match push(&mut fixture, pushed) {
                    Ok(()) => pushed += 1,
                    Err(error) => {
                        assert_eq!(fixture.facts, before);
                        break error;
                    }
                }
                assert!(pushed < 1_000);
                assert!(fixture.reservation.bytes() >= fixture.facts.heap_bytes());
            };
            assert!(matches!(error, DesignError::LimitExceeded { .. }));
            assert!(pushed > 0);
            assert!(fixture.reservation.bytes() >= fixture.facts.heap_bytes());
            assert!(fixture.budget.peak_bytes() <= 1_000);
        }
    }

    #[test]
    fn floats_compare_by_their_bits() {
        let stored = |x: f32| StoredBox {
            path: 0..1,
            size: Some([x, 0.0]),
            transform: None,
        };
        assert_eq!(stored(f32::NAN), stored(f32::NAN));
        assert_ne!(stored(0.0), stored(-0.0));
        assert_eq!(rect(1, f32::NAN), rect(1, f32::NAN));
        assert_ne!(rect(1, 0.0), rect(1, -0.0));
        assert_ne!(rect(1, 0.0), rect(2, 0.0));
    }

    #[test]
    fn attached_facts_are_charged_and_survive_dropping_records() {
        let mut fixture = Fixture::new(MIB);
        for id in 0..5 {
            fixture.push_box(&[id], Some([1.0, 2.0]), None).unwrap();
        }
        let expected = fixture.facts.clone();
        let Fixture {
            budget,
            reservation: charge,
            facts,
        } = fixture;
        let mut retained = message(&budget);
        let plain = retained.message.clone();
        assert!(plain.render_facts().is_empty());
        drop(plain);
        let text = format!("{:?}", retained.message);
        let before = (
            retained.message.retained_bytes(),
            retained.reservation.bytes(),
        );

        let RetainedMessage {
            message,
            reservation,
            ..
        } = &mut retained;
        message
            .attach_render_facts(facts, charge, reservation)
            .unwrap();
        assert_eq!(message.render_facts(), &expected);
        assert_eq!(format!("{message:?}"), text);
        let facts_bytes = message.render_facts().heap_bytes();
        assert!(facts_bytes > 0);
        assert_eq!(message.retained_bytes(), before.0 + facts_bytes);
        assert_eq!(reservation.bytes(), before.1 + facts_bytes);
        assert_eq!(budget.current_bytes(), reservation.bytes());

        let slices = reservation.bytes() - message.retained_bytes();
        message.retain_records(&[], reservation).unwrap();
        assert_eq!(message.render_facts(), &expected);
        assert_eq!(message.retained_bytes(), facts_bytes);
        assert_eq!(reservation.bytes(), facts_bytes + slices);
        assert_eq!(budget.current_bytes(), reservation.bytes());
        drop(retained);
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn messages_with_different_facts_differ() {
        let mut fixture = Fixture::new(MIB);
        fixture.push_rects(&[1], &[]).unwrap();
        let (plain, mut other) = (message(&fixture.budget), message(&fixture.budget));
        assert_eq!(plain.message, other.message);
        other
            .message
            .attach_render_facts(fixture.facts, fixture.reservation, &mut other.reservation)
            .unwrap();
        assert_ne!(plain.message, other.message);
    }

    #[test]
    fn a_refused_attach_changes_nothing() {
        let budget = RequestMemoryBudget::new(MIB);
        let facts = || {
            let mut charge = budget.try_reserve(0).unwrap();
            let mut facts = RenderFacts::default();
            let boxes = &mut facts.boxes;
            boxes
                .push(&path(&[1]), None, Some(MOVE), &budget, &mut charge)
                .unwrap();
            (facts, charge)
        };
        let RetainedMessage {
            mut message,
            mut reservation,
            ..
        } = message(&budget);
        let held = reservation.bytes();

        let clone = message.clone();
        let (shared, charge) = facts();
        let result = message.attach_render_facts(shared, charge, &mut reservation);
        assert!(matches!(result, Err(DesignError::Internal(_))));
        drop(clone);
        let (uncharged, _) = facts();
        let nothing = budget.try_reserve(0).unwrap();
        let result = message.attach_render_facts(uncharged, nothing, &mut reservation);
        assert!(matches!(result, Err(DesignError::Internal(_))));
        assert!(message.render_facts().is_empty());
        assert_eq!((reservation.bytes(), budget.current_bytes()), (held, held));

        let (first, charge) = facts();
        message
            .attach_render_facts(first, charge, &mut reservation)
            .unwrap();
        let held = reservation.bytes();
        let (second, charge) = facts();
        let result = message.attach_render_facts(second, charge, &mut reservation);
        assert!(matches!(result, Err(DesignError::Internal(_))));
        assert_eq!((reservation.bytes(), budget.current_bytes()), (held, held));
    }
}
