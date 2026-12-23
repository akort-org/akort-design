//! Instance override path handling.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::error::DesignResult;
use crate::ir::{
    DerivedSymbolText, IMPORT_DIAGNOSTIC_MAX_SAMPLES, ImportDiagnostics, NodeId, NodeKind,
    PreservedFigData, RenderFacts, WireGuid,
};
use crate::kiwi::schema_table::KiwiValue;
use crate::kiwi::wire::reserve_additional;
use crate::limits::{
    HARD_MAX_AST_DEPTH, HARD_MAX_INSTANCE_DEPTH, MemoryReservation, RequestMemoryBudget,
};

use super::blob_table::{
    DERIVED_SYMBOL_TEXT_ENTRY_BYTES, count_non_finite, finite_transform, is_finite_vector,
    push_budgeted_vec, rows_of,
};
use super::compile_pass::WireCtx;
use super::component_props::{parse_wire_guid_str, vguid};
use super::utf::{guid_from_kiwi, matrix_from_kiwi, vector_from_kiwi};

const NODE_ENTRY_BYTES: usize = std::mem::size_of::<(WireGuid, NodeFacts)>() + 48;
const KEYED_ENTRY_BYTES: usize = std::mem::size_of::<KeyedNode>();
const INSTANCE_ENTRY_BYTES: usize = std::mem::size_of::<(WireGuid, InstanceFacts)>() + 48;
const GUID_SET_ENTRY_BYTES: usize = std::mem::size_of::<WireGuid>() + 16;
const COUNTED_PATH_BYTES: usize = std::mem::size_of::<Vec<WireGuid>>() + 16;

/// Override key, nearest enclosing symbol, and the node carrying the key.
type KeyedNode = (WireGuid, Option<WireGuid>, WireGuid);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Symbol,
    Instance,
    Other,
}

#[derive(Debug, Clone, Copy)]
struct NodeFacts {
    parent: Option<WireGuid>,
    override_key: Option<WireGuid>,
    stack_mode: Option<&'static str>,
    role: Role,
}

/// Raw `guidPath` and new symbol of each nested swap, sorted by path with unique paths.
#[derive(Debug, Default)]
struct SwapRows(Vec<(Vec<WireGuid>, WireGuid)>);

#[derive(Debug, Default)]
struct InstanceFacts {
    symbol: Option<WireGuid>,
    swaps: SwapRows,
}

/// The current master plus the nested symbol swaps of one instance.
#[derive(Debug, Default)]
pub(super) struct InstanceOverrideScope {
    owner: Option<WireGuid>,
    facts: InstanceFacts,
}

/// A resolved path segment and the master it was resolved in.
#[derive(Debug, Clone, Copy)]
struct Step {
    node: WireGuid,
    master: Option<WireGuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Found,
    Ambiguous,
    Unresolved,
}

#[derive(Debug, Clone, Copy)]
struct Hit {
    guid: WireGuid,
    outcome: Outcome,
}

/// Occurrence count of one finding with the first nodes it was seen on.
#[derive(Debug, Default)]
struct Tally {
    count: Cell<u64>,
    samples: RefCell<Vec<WireGuid>>,
}

impl Tally {
    fn note(&self, node: Option<WireGuid>) {
        self.count.set(self.count.get().saturating_add(1));
        let mut samples = self.samples.borrow_mut();
        if let Some(guid) = node
            && samples.len() < IMPORT_DIAGNOSTIC_MAX_SAMPLES
            && !samples.contains(&guid)
        {
            samples.push(guid);
        }
    }

    fn report(
        &self,
        code: &str,
        message: &str,
        guid_to_node_id: &BTreeMap<WireGuid, NodeId>,
        out: &mut ImportDiagnostics,
    ) {
        let samples = self.samples.borrow();
        let mut ids = samples.iter().map(|g| node_id_of(*g, guid_to_node_id));
        for _ in 0..self.count.get() {
            out.record(code, message, ids.next().as_ref().map(NodeId::as_str));
        }
    }
}

/// Raw paths whose findings are counted; the text, box and decorations of one layer share a path.
struct CountedPaths<'a> {
    paths: BTreeSet<Vec<WireGuid>>,
    budget: &'a RequestMemoryBudget,
    charge: MemoryReservation,
}

impl<'a> CountedPaths<'a> {
    fn new(budget: &'a RequestMemoryBudget) -> DesignResult<Self> {
        Ok(Self {
            paths: BTreeSet::new(),
            budget,
            charge: budget.try_reserve(0)?,
        })
    }

    /// Whether `path` is new.
    fn insert(&mut self, path: &[WireGuid]) -> DesignResult<bool> {
        if self.paths.contains(path) {
            return Ok(false);
        }
        let bytes = COUNTED_PATH_BYTES + std::mem::size_of_val(path);
        reserve_additional(self.budget, &mut self.charge, bytes)?;
        Ok(self.paths.insert(path.to_vec()))
    }
}

/// Sizes and transforms of `derivedSymbolData` that are ignored and that `count_non_finite` leaves out.
fn count_non_finite_boxes(nc: &KiwiValue) -> usize {
    let bad = |row: &KiwiValue| {
        let text = row.field("derivedTextData");
        let size = row.field("size").and_then(vector_from_kiwi);
        // Without a layout size, the size of the row stands for the text and is counted there.
        let size_counted = text.is_some_and(|text| text.field("layoutSize").is_none());
        let bad_size = !size_counted && size.is_some_and(|size| !is_finite_vector(&size));
        let transform = row.field("transform").and_then(matrix_from_kiwi);
        let bad_transform = transform.is_some_and(|t| {
            let offset_counted = text.is_some() && !is_finite_vector(&(t.m02, t.m12));
            !offset_counted && finite_transform(t) != t
        });
        usize::from(bad_size) + usize::from(bad_transform)
    };
    rows_of(Some(nc), "derivedSymbolData").iter().map(bad).sum()
}

fn node_id_of(guid: WireGuid, guid_to_node_id: &BTreeMap<WireGuid, NodeId>) -> NodeId {
    guid_to_node_id
        .get(&guid)
        .cloned()
        .unwrap_or_else(|| NodeId::new(guid.to_string()))
}

impl SwapRows {
    fn from_symbol_data(symbol_data: Option<&KiwiValue>) -> Self {
        let mut rows: Vec<(Vec<WireGuid>, WireGuid)> = Vec::new();
        for row in rows_of(symbol_data, "symbolOverrides") {
            let Some(symbol) = row.field("overriddenSymbolID").and_then(vguid) else {
                continue;
            };
            let path: Vec<WireGuid> = rows_of(row.field("guidPath"), "guids")
                .iter()
                .filter_map(vguid)
                .collect();
            if !path.is_empty() {
                rows.push((path, symbol));
            }
        }
        // The sort is stable, so the last wire row of a repeated path wins.
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let mut unique: Vec<(Vec<WireGuid>, WireGuid)> = Vec::with_capacity(rows.len());
        for row in rows {
            if unique.last().is_some_and(|prev| prev.0 == row.0) {
                unique.pop();
            }
            unique.push(row);
        }
        Self(unique)
    }

    fn heap_bytes(&self) -> usize {
        let rows = self.0.capacity() * std::mem::size_of::<(Vec<WireGuid>, WireGuid)>();
        self.0.iter().fold(rows, |total, (path, _)| {
            total.saturating_add(path.capacity() * std::mem::size_of::<WireGuid>())
        })
    }

    /// The symbol swapped in at `trail`; every raw segment must denote the step it is matched with.
    fn target(&self, index: &OverridePathIndex, trail: &[Step]) -> Option<WireGuid> {
        if self.0.is_empty() {
            return None;
        }
        let mut stack = vec![(self.0.as_slice(), 0_usize, 0_usize)];
        while let Some((rows, depth, matched)) = stack.pop() {
            let Some(step) = trail.get(matched) else {
                if let Some((path, symbol)) = rows.first()
                    && path.len() == depth
                {
                    return Some(*symbol);
                }
                continue;
            };
            // Pushed in reverse preference: skipping the master root, then the key, then the GUID.
            let root = step.master;
            let root_key = root.and_then(|r| index.key_within(root, r));
            let node_key = index.key_within(root, step.node);
            for (segment, next) in [
                (root_key, matched),
                (root, matched),
                (node_key, matched + 1),
                (Some(step.node), matched + 1),
            ] {
                let Some(segment) = segment else {
                    continue;
                };
                let narrowed = narrow(rows, depth, segment);
                if !narrowed.is_empty() {
                    stack.push((narrowed, depth + 1, next));
                }
            }
        }
        None
    }
}

/// The rows whose segment at `depth` is `segment`; all `rows` share their first `depth` segments.
fn narrow(
    rows: &[(Vec<WireGuid>, WireGuid)],
    depth: usize,
    segment: WireGuid,
) -> &[(Vec<WireGuid>, WireGuid)] {
    let start = rows.partition_point(|(path, _)| path.get(depth) < Some(&segment));
    let rest = &rows[start..];
    let len = rest.partition_point(|(path, _)| path.get(depth) == Some(&segment));
    &rest[..len]
}

impl InstanceFacts {
    fn from_nc(nc: &KiwiValue) -> Self {
        let symbol_data = nc.field("symbolData");
        Self {
            symbol: symbol_data
                .and_then(|sd| sd.field("symbolID"))
                .and_then(vguid),
            swaps: SwapRows::from_symbol_data(symbol_data),
        }
    }
}

/// Index that resolves instance override and derived-data paths to nodes.
#[derive(Debug, Default)]
pub(super) struct OverridePathIndex {
    nodes: BTreeMap<WireGuid, NodeFacts>,
    instances: BTreeMap<WireGuid, InstanceFacts>,
    keyed_count: usize,
    /// Built on first use, once every master is recorded; sorted for range lookups.
    keyed: OnceCell<Vec<KeyedNode>>,
    unresolved: Tally,
    ambiguous: Tally,
    collisions: Tally,
    non_finite: Tally,
    duplicate_facts: Tally,
    reservation: Option<MemoryReservation>,
}

impl OverridePathIndex {
    /// Indexes one scene node so that override paths can later be resolved through it.
    pub(super) fn record_node(
        &mut self,
        nc: &KiwiValue,
        guid: WireGuid,
        parent: Option<WireGuid>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<()> {
        let role = match nc.field("type").and_then(KiwiValue::as_str) {
            Some("SYMBOL") => Role::Symbol,
            Some("INSTANCE") => Role::Instance,
            _ => Role::Other,
        };
        let facts = NodeFacts {
            parent,
            override_key: nc.field("overrideKey").and_then(vguid),
            stack_mode: match nc.field("stackMode").and_then(KiwiValue::as_str) {
                Some("NONE") => Some("NONE"),
                Some("HORIZONTAL") => Some("HORIZONTAL"),
                Some("VERTICAL") => Some("VERTICAL"),
                Some("GRID") => Some("GRID"),
                _ => None,
            },
            role,
        };
        let instance = (role == Role::Instance).then(|| InstanceFacts::from_nc(nc));
        let mut bytes = NODE_ENTRY_BYTES;
        if facts.override_key.is_some() {
            bytes += KEYED_ENTRY_BYTES;
        }
        if let Some(instance) = &instance {
            bytes = bytes.saturating_add(INSTANCE_ENTRY_BYTES + instance.swaps.heap_bytes());
        }
        self.charge(bytes, budget)?;

        self.keyed.take();
        self.keyed_count += usize::from(facts.override_key.is_some());
        self.nodes.insert(guid, facts);
        if let Some(instance) = instance {
            self.instances.insert(guid, instance);
        }
        for _ in 0..count_non_finite(nc) + count_non_finite_boxes(nc) {
            self.non_finite.note(Some(guid));
        }
        Ok(())
    }

    fn charge(&mut self, bytes: usize, budget: &RequestMemoryBudget) -> DesignResult<()> {
        if let Some(reservation) = &mut self.reservation {
            return reserve_additional(budget, reservation, bytes);
        }
        self.reservation = Some(budget.try_reserve(bytes)?);
        Ok(())
    }

    /// Rebuilds the import-side index from preserved wire data, so re-projected raw nodes compare equal.
    pub(super) fn for_export(
        wire: &WireCtx<'_>,
        node_guids: &BTreeMap<NodeId, WireGuid>,
    ) -> DesignResult<Self> {
        let mut index = Self::default();
        let Some(preserved) = wire.preserved.filter(|_| wire.reader.is_some()) else {
            return Ok(index);
        };
        // Only instances carry override paths, so other documents skip the extra decode pass.
        let mut nodes = wire.doc.nodes.values();
        if !nodes.any(|n| n.kind == NodeKind::Instance || !n.instance_overrides.is_empty()) {
            return Ok(index);
        }
        // Imported nodes that were deleted since still take part in how raw paths resolve.
        let imported = preserved.source_to_wire.values();
        let max_guids = node_guids.len().saturating_add(imported.len());
        let _guids_res = wire
            .budget
            .try_reserve(max_guids.saturating_mul(GUID_SET_ENTRY_BYTES))?;
        let guids: BTreeSet<WireGuid> = node_guids.values().chain(imported).copied().collect();
        for guid in guids {
            let Some((nc, _nc_res)) = wire.decode(guid)? else {
                continue;
            };
            let parent = nc
                .field("parentIndex")
                .and_then(|pi| pi.field("guid"))
                .and_then(guid_from_kiwi);
            index.record_node(&nc, guid, parent, wire.budget)?;
        }
        Ok(index)
    }

    /// Scope from an INSTANCE nodeChange: its symbol plus every override row that swaps a nested one.
    pub(super) fn instance_scope(
        &self,
        nc: &KiwiValue,
        _guid_to_node_id: &BTreeMap<WireGuid, NodeId>,
    ) -> InstanceOverrideScope {
        InstanceOverrideScope {
            owner: nc.field("guid").and_then(vguid),
            facts: InstanceFacts::from_nc(nc),
        }
    }

    /// Real node GUID per segment; an unresolved segment is returned unchanged.
    pub(super) fn resolve_guids(
        &self,
        scope: &InstanceOverrideScope,
        guids: &[WireGuid],
        guid_to_node_id: &BTreeMap<WireGuid, NodeId>,
    ) -> Vec<WireGuid> {
        let hits = self.walk(&scope.facts, guids, guid_to_node_id);
        hits.into_iter().map(|hit| hit.guid).collect()
    }

    /// Like `resolve_guids` but as node ids, counting unresolved segments for the import report.
    pub(super) fn resolve_path(
        &self,
        scope: &InstanceOverrideScope,
        guids: &[WireGuid],
        guid_to_node_id: &BTreeMap<WireGuid, NodeId>,
    ) -> Vec<NodeId> {
        let hits = self.walk(&scope.facts, guids, guid_to_node_id);
        self.tally(scope.owner, &hits);
        hits.into_iter()
            .map(|hit| node_id_of(hit.guid, guid_to_node_id))
            .collect()
    }

    /// Replaces each node GUID by the override key of that node, if it has one.
    pub(super) fn wire_path(&self, guids: &[WireGuid]) -> Vec<WireGuid> {
        guids
            .iter()
            .map(|guid| self.override_key(*guid).unwrap_or(*guid))
            .collect()
    }

    /// Wire `stackMode` of a node and of its parent; an instance parent has none, as its children sit in slots.
    pub(super) fn stack_modes(&self, guid: WireGuid) -> (Option<&str>, Option<&str>) {
        let facts = self.nodes.get(&guid);
        let parent = facts
            .and_then(|f| f.parent)
            .and_then(|p| self.nodes.get(&p));
        (
            facts.and_then(|f| f.stack_mode),
            parent
                .filter(|f| f.role != Role::Instance)
                .and_then(|f| f.stack_mode),
        )
    }

    /// Writes resolved paths into the preserved data and `facts`, and reports the paths that did not resolve.
    pub(super) fn finish(
        &self,
        preserved: &mut PreservedFigData,
        facts: &mut RenderFacts,
        guid_to_node_id: &BTreeMap<WireGuid, NodeId>,
        budget: &RequestMemoryBudget,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<ImportDiagnostics> {
        let mut counted = CountedPaths::new(budget)?;
        self.rekey_derived_text(preserved, guid_to_node_id, &mut counted, reservation)?;
        self.rekey_facts(facts, guid_to_node_id, &mut counted)?;
        drop(counted);
        let mut out = ImportDiagnostics::default();
        for (tally, code, message) in [
            (
                &self.unresolved,
                "UnresolvedOverridePath",
                "an instance override path names a layer that is not in the file",
            ),
            (
                &self.ambiguous,
                "AmbiguousOverrideKey",
                "several layers of one component share an override key; the lowest GUID was used",
            ),
            (
                &self.collisions,
                "DuplicateDerivedTextPath",
                "two derived texts of an instance name the same layer; only one was kept",
            ),
            (
                &self.non_finite,
                "NonFiniteSizeSanitized",
                "a size or geometry value is NaN or infinite and was replaced or ignored",
            ),
            (
                &self.duplicate_facts,
                "DuplicateStoredGeometryPath",
                "two stored boxes or text decorations name the same layer; only the first was kept",
            ),
        ] {
            tally.report(code, message, guid_to_node_id, &mut out);
        }
        Ok(out)
    }

    /// Moves derived texts from raw wire paths to the real node paths that lookups use.
    fn rekey_derived_text(
        &self,
        preserved: &mut PreservedFigData,
        guid_to_node_id: &BTreeMap<WireGuid, NodeId>,
        counted: &mut CountedPaths<'_>,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<()> {
        let budget = counted.budget;
        let map = &mut preserved.derived_symbol_text;
        let mut scratch = budget.try_reserve(0)?;
        let mut renames: Vec<(String, WireGuid, String)> = Vec::new();
        for raw_key in map.keys() {
            let resolved = self.resolved_text_key(raw_key, guid_to_node_id, counted)?;
            let Some((owner, key)) = resolved else {
                continue;
            };
            reserve_additional(budget, &mut scratch, raw_key.len() + key.capacity())?;
            let rename = (raw_key.clone(), owner, key);
            push_budgeted_vec(&mut renames, rename, budget, &mut scratch)?;
        }

        // All renamed entries leave the map first, so a new key never meets another entry's stale key.
        let mut moved: Vec<(String, WireGuid, String, DerivedSymbolText)> = Vec::new();
        for (stale_key, owner, key) in renames {
            if let Some((raw_key, text)) = map.remove_entry(&stale_key) {
                let entry = (raw_key, owner, key, text);
                push_budgeted_vec(&mut moved, entry, budget, &mut scratch)?;
            }
        }
        for (raw_key, owner, key, text) in moved {
            let charged = reservation.bytes();
            match map.entry(key) {
                Entry::Vacant(slot) => {
                    let grown = charged.saturating_add(slot.key().capacity());
                    reservation.resize(grown.saturating_sub(raw_key.capacity()))?;
                    slot.insert(text);
                }
                Entry::Occupied(_) => {
                    self.collisions.note(Some(owner));
                    let freed = DERIVED_SYMBOL_TEXT_ENTRY_BYTES
                        .saturating_add(raw_key.capacity())
                        .saturating_add(text.estimated_heap_bytes());
                    reservation.resize(charged.saturating_sub(freed))?;
                }
            }
        }
        Ok(())
    }

    /// Moves stored boxes, decorations and stroke outlines to the real node paths that lookups use, and sorts them.
    fn rekey_facts(
        &self,
        facts: &mut RenderFacts,
        guid_to_node_id: &BTreeMap<WireGuid, NodeId>,
        counted: &mut CountedPaths<'_>,
    ) -> DesignResult<()> {
        let mut result = Ok(());
        let mut rekey = |path: &mut [WireGuid]| {
            if result.is_ok() {
                result = self.rekey_path(path, guid_to_node_id, counted);
            }
        };
        facts.boxes.remap_paths(&mut rekey);
        facts.decorations.remap_paths(&mut rekey);
        facts.derived_strokes.remap_paths(&mut rekey);
        result?;
        for dropped in [
            facts.boxes.sort_and_dedup(),
            facts.decorations.sort_and_dedup(),
            facts.derived_strokes.sort_and_dedup(),
        ] {
            for owner in dropped {
                self.duplicate_facts.note(Some(owner));
            }
        }
        Ok(())
    }

    /// Resolves `[instance, ..guidPath]` in place; the path of a node's own record has nothing to resolve.
    fn rekey_path(
        &self,
        path: &mut [WireGuid],
        guid_to_node_id: &BTreeMap<WireGuid, NodeId>,
        counted: &mut CountedPaths<'_>,
    ) -> DesignResult<()> {
        let Some((&owner, segments)) = path.split_first() else {
            return Ok(());
        };
        let hits = self.walk_from(owner, segments, guid_to_node_id);
        self.tally_once(path, &hits, counted)?;
        for (segment, hit) in path.iter_mut().skip(1).zip(&hits) {
            *segment = hit.guid;
        }
        Ok(())
    }

    /// The owning instance and the resolved key of a derived text, if the key has to change.
    fn resolved_text_key(
        &self,
        raw_key: &str,
        guid_to_node_id: &BTreeMap<WireGuid, NodeId>,
        counted: &mut CountedPaths<'_>,
    ) -> DesignResult<Option<(WireGuid, String)>> {
        let guids: Option<Vec<WireGuid>> = raw_key.split('/').map(parse_wire_guid_str).collect();
        let guids = guids.unwrap_or_default();
        let Some((&owner, path)) = guids.split_first() else {
            self.unresolved.note(None);
            return Ok(None);
        };
        let hits = self.walk_from(owner, path, guid_to_node_id);
        self.tally_once(&guids, &hits, counted)?;
        if hits.iter().map(|hit| hit.guid).eq(path.iter().copied()) {
            return Ok(None);
        }
        let mut key = owner.to_string();
        for hit in &hits {
            let _ = write!(&mut key, "/{}", hit.guid);
        }
        Ok(Some((owner, key)))
    }

    /// Counts the findings of the raw path `[instance, ..guidPath]`, unless another value of the layer did.
    fn tally_once(
        &self,
        path: &[WireGuid],
        hits: &[Hit],
        counted: &mut CountedPaths<'_>,
    ) -> DesignResult<()> {
        if hits.iter().any(|hit| hit.outcome != Outcome::Found) && counted.insert(path)? {
            self.tally(path.first().copied(), hits);
        }
        Ok(())
    }

    fn tally(&self, owner: Option<WireGuid>, hits: &[Hit]) {
        for hit in hits {
            match hit.outcome {
                Outcome::Found => {}
                Outcome::Ambiguous => self.ambiguous.note(owner),
                Outcome::Unresolved => self.unresolved.note(owner),
            }
        }
    }

    /// `walk` through the recorded facts of instance `owner`.
    fn walk_from(
        &self,
        owner: WireGuid,
        guids: &[WireGuid],
        guid_to_node_id: &BTreeMap<WireGuid, NodeId>,
    ) -> Vec<Hit> {
        let no_facts = InstanceFacts::default();
        let facts = self.instances.get(&owner).unwrap_or(&no_facts);
        self.walk(facts, guids, guid_to_node_id)
    }

    /// Resolves `guids` left to right, entering the master of every instance on the way.
    fn walk(
        &self,
        outer: &InstanceFacts,
        guids: &[WireGuid],
        guid_to_node_id: &BTreeMap<WireGuid, NodeId>,
    ) -> Vec<Hit> {
        let mut master = outer.symbol;
        let mut trail: Vec<Step> = Vec::with_capacity(guids.len());
        let mut enclosing: Vec<(usize, &SwapRows)> = vec![(0, &outer.swaps)];
        let mut hits = Vec::with_capacity(guids.len());
        for &segment in guids {
            let hit = self.resolve_segment(master, segment, guid_to_node_id);
            hits.push(hit);
            if Some(hit.guid) == master {
                continue;
            }
            trail.push(Step {
                node: hit.guid,
                master,
            });
            let Some(facts) = self.nodes.get(&hit.guid) else {
                master = None;
                continue;
            };
            if facts.role != Role::Instance {
                continue;
            }
            // Past the nesting limit only the document-wide lookup is left, so cyclic masters end.
            if enclosing.len() > HARD_MAX_INSTANCE_DEPTH {
                master = None;
                continue;
            }
            let swapped = enclosing
                .iter()
                .find_map(|(start, rows)| rows.target(self, &trail[*start..]));
            let own = self.instances.get(&hit.guid);
            master = swapped.or_else(|| own.and_then(|facts| facts.symbol));
            if let Some(facts) = own {
                enclosing.push((trail.len(), &facts.swaps));
            }
        }
        hits
    }

    fn resolve_segment(
        &self,
        master: Option<WireGuid>,
        segment: WireGuid,
        guid_to_node_id: &BTreeMap<WireGuid, NodeId>,
    ) -> Hit {
        if let Some(hit) = master.and_then(|m| self.resolve_in_master(m, segment)) {
            return hit;
        }
        let outcome = if guid_to_node_id.contains_key(&segment) {
            Outcome::Found
        } else {
            Outcome::Unresolved
        };
        Hit {
            guid: segment,
            outcome,
        }
    }

    fn resolve_in_master(&self, master: WireGuid, segment: WireGuid) -> Option<Hit> {
        if self.is_inside(segment, master) {
            return Some(Hit {
                guid: segment,
                outcome: Outcome::Found,
            });
        }
        let keyed = self.keyed_nodes();
        let group = (segment, self.enclosing_symbol(master));
        let start = keyed.partition_point(|&(key, symbol, _)| (key, symbol) < group);
        let mut candidates = keyed[start..]
            .iter()
            .take_while(|&&(key, symbol, _)| (key, symbol) == group)
            .map(|&(_, _, node)| node)
            .filter(|&node| self.is_inside(node, master));
        let guid = candidates.next()?;
        let outcome = if candidates.next().is_some() {
            Outcome::Ambiguous
        } else {
            Outcome::Found
        };
        Some(Hit { guid, outcome })
    }

    fn keyed_nodes(&self) -> &[KeyedNode] {
        self.keyed.get_or_init(|| {
            let mut keyed = Vec::with_capacity(self.keyed_count);
            keyed.extend(self.nodes.iter().filter_map(|(&guid, facts)| {
                let key = facts.override_key?;
                Some((key, self.enclosing_symbol(guid), guid))
            }));
            keyed.sort_unstable();
            keyed
        })
    }

    fn override_key(&self, guid: WireGuid) -> Option<WireGuid> {
        self.nodes.get(&guid)?.override_key
    }

    /// The override key of `node`, if that key really resolves to `node` in `master`.
    fn key_within(&self, master: Option<WireGuid>, node: WireGuid) -> Option<WireGuid> {
        let key = self.override_key(node)?;
        let hit = self.resolve_in_master(master?, key)?;
        (hit.guid == node && key != node).then_some(key)
    }

    fn is_inside(&self, node: WireGuid, master: WireGuid) -> bool {
        self.lineage(node).any(|(guid, _)| guid == master)
    }

    fn enclosing_symbol(&self, node: WireGuid) -> Option<WireGuid> {
        self.lineage(node)
            .find(|(_, facts)| facts.role == Role::Symbol)
            .map(|(guid, _)| guid)
    }

    /// `node` and its raw ancestors below the nearest instance, bounded so parent cycles end.
    fn lineage(&self, node: WireGuid) -> impl Iterator<Item = (WireGuid, &NodeFacts)> {
        let nodes = &self.nodes;
        let entry = move |guid: WireGuid| nodes.get(&guid).map(|facts| (guid, facts));
        std::iter::successors(entry(node), move |(_, facts)| {
            let ancestor = facts.parent.and_then(entry);
            ancestor.filter(|(_, facts)| facts.role != Role::Instance)
        })
        .take(HARD_MAX_AST_DEPTH)
    }
}

#[cfg(test)]
mod tests;
