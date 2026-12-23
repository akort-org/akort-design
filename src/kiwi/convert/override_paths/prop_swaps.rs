//! Component swaps of nested instances, stated on an override row or assigned through a component property.

use std::collections::BTreeMap;

use crate::ir::WireGuid;
use crate::kiwi::convert::blob_table::rows_of;
use crate::kiwi::convert::component_props::vguid;
use crate::kiwi::schema_table::KiwiValue;

use super::{InstanceFacts, OverridePathIndex, Step};

/// Covers a list of its own for every definition; a shared one costs less per owner.
const PROP_DEF_ENTRY_BYTES: usize =
    std::mem::size_of::<(WireGuid, Vec<PropDef>)>() + std::mem::size_of::<PropDef>() + 48;
/// Parent links followed from one property definition, as in `resolve_prop_def_canonical_chains`.
const MAX_PROP_DEF_CHAIN: usize = 16;

/// A swap and its place among the overrides of one instance; the highest `order` wins.
#[derive(Debug, Clone, Copy)]
pub(super) struct Swap {
    order: usize,
    symbol: WireGuid,
}

/// A swap assigned to the property with the raw definition GUID `def`.
#[derive(Debug, Clone, Copy)]
pub(super) struct PropSwap {
    def: WireGuid,
    swap: Swap,
}

/// Values by raw `guidPath`, sorted by path with unique paths.
#[derive(Debug)]
pub(super) struct PathRows<T>(Vec<(Vec<WireGuid>, T)>);

impl<T> Default for PathRows<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

/// The swaps that one instance states for the instances inside it.
#[derive(Debug, Default)]
pub(super) struct InstanceSwaps {
    /// `overriddenSymbolID` by the path of the swapped instance.
    rows: PathRows<Swap>,
    /// Swap properties by the path of the instance they are assigned on, which is empty for the outer one.
    props: PathRows<Vec<PropSwap>>,
}

/// The nearest instance around the current path segment.
#[derive(Debug)]
pub(super) struct Host {
    /// Length of the trail up to and including this instance.
    pub(super) end: usize,
    /// Every symbol that this instance or an outer one selects for it; the one in effect is first.
    pub(super) symbols: Vec<WireGuid>,
}

#[derive(Debug, Clone, Copy)]
struct PropDef {
    owner: WireGuid,
    parent: Option<WireGuid>,
}

/// Property definitions by GUID, one per owner in recording order, as components may share a GUID.
///
/// A variant's definition names the one of its component set as parent.
#[derive(Debug, Default)]
pub(super) struct PropDefs(BTreeMap<WireGuid, Vec<PropDef>>);

impl<T> PathRows<T> {
    /// `merge` joins the value of a repeated path with that of the later wire row.
    fn new(mut rows: Vec<(Vec<WireGuid>, T)>, merge: impl Fn(&mut T, T)) -> Self {
        // The sort is stable, so rows of one path stay in wire order.
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let mut unique: Vec<(Vec<WireGuid>, T)> = Vec::with_capacity(rows.len());
        for (path, value) in rows {
            match unique.last_mut() {
                Some((prev, merged)) if *prev == path => merge(merged, value),
                _ => unique.push((path, value)),
            }
        }
        Self(unique)
    }

    fn heap_bytes(&self, value_bytes: impl Fn(&T) -> usize) -> usize {
        let rows = self.0.capacity() * std::mem::size_of::<(Vec<WireGuid>, T)>();
        self.0.iter().fold(rows, |total, (path, value)| {
            total
                .saturating_add(path.capacity() * std::mem::size_of::<WireGuid>())
                .saturating_add(value_bytes(value))
        })
    }

    /// The first value at `trail` that `pick` accepts; every raw segment must denote the step it is matched with.
    fn find<R>(
        &self,
        index: &OverridePathIndex,
        trail: &[Step],
        pick: impl Fn(&T) -> Option<R>,
    ) -> Option<R> {
        if self.0.is_empty() {
            return None;
        }
        let mut stack = vec![(self.0.as_slice(), 0_usize, 0_usize)];
        while let Some((rows, depth, matched)) = stack.pop() {
            let Some(step) = trail.get(matched) else {
                if let Some((path, value)) = rows.first()
                    && path.len() == depth
                    && let Some(found) = pick(value)
                {
                    return Some(found);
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
fn narrow<T>(
    rows: &[(Vec<WireGuid>, T)],
    depth: usize,
    segment: WireGuid,
) -> &[(Vec<WireGuid>, T)] {
    let start = rows.partition_point(|(path, _)| path.get(depth) < Some(&segment));
    let rest = &rows[start..];
    let len = rest.partition_point(|(path, _)| path.get(depth) == Some(&segment));
    &rest[..len]
}

/// The component that a property assignment selects.
fn assigned_symbol(assignment: &KiwiValue) -> Option<WireGuid> {
    let legacy = assignment.field("value").and_then(|v| v.field("guidValue"));
    legacy.and_then(vguid).or_else(|| {
        let value = assignment.field("varValue")?.field("value")?;
        vguid(value.field("symbolIdValue")?.field("guid")?)
    })
}

/// The assignments on `source` that select a component.
fn prop_swaps(source: &KiwiValue, order: usize) -> Vec<PropSwap> {
    let assignments = rows_of(Some(source), "componentPropAssignments").iter();
    let swaps = assignments.filter_map(|assignment| {
        let def = assignment.field("defID").and_then(vguid)?;
        let symbol = assigned_symbol(assignment)?;
        let swap = Swap { order, symbol };
        Some(PropSwap { def, swap })
    });
    swaps.collect()
}

impl InstanceSwaps {
    pub(super) fn from_nc(nc: &KiwiValue) -> Self {
        let mut rows = Vec::new();
        let mut props = Vec::new();
        // The assignments of the instance itself are imported before its rows.
        let own = prop_swaps(nc, 0);
        if !own.is_empty() {
            props.push((Vec::new(), own));
        }
        let wire_rows = rows_of(nc.field("symbolData"), "symbolOverrides");
        for (index, row) in wire_rows.iter().enumerate() {
            let order = index + 1;
            let path: Vec<WireGuid> = rows_of(row.field("guidPath"), "guids")
                .iter()
                .filter_map(vguid)
                .collect();
            let assigned = prop_swaps(row, order);
            if !assigned.is_empty() {
                props.push((path.clone(), assigned));
            }
            if let Some(symbol) = row.field("overriddenSymbolID").and_then(vguid)
                && !path.is_empty()
            {
                rows.push((path, Swap { order, symbol }));
            }
        }
        Self {
            rows: PathRows::new(rows, |swap, later| *swap = later),
            props: PathRows::new(props, |swaps, later| swaps.extend(later)),
        }
    }

    pub(super) fn heap_bytes(&self) -> usize {
        let list = |swaps: &Vec<PropSwap>| swaps.capacity() * std::mem::size_of::<PropSwap>();
        let rows = self.rows.heap_bytes(|_| 0);
        rows.saturating_add(self.props.heap_bytes(list))
    }
}

fn live_defs(nc: &KiwiValue) -> impl Iterator<Item = (WireGuid, Option<WireGuid>)> + '_ {
    let defs = rows_of(Some(nc), "componentPropDefs").iter();
    let live = defs.filter(|def| def.field("isDeleted") != Some(&KiwiValue::Bool(true)));
    live.filter_map(|def| {
        let id = def.field("id").and_then(vguid)?;
        Some((id, def.field("parentPropDefId").and_then(vguid)))
    })
}

impl PropDefs {
    /// Bytes that `record` keeps for the definitions on `nc`.
    pub(super) fn bytes_of(nc: &KiwiValue) -> usize {
        live_defs(nc).count().saturating_mul(PROP_DEF_ENTRY_BYTES)
    }

    pub(super) fn record(&mut self, nc: &KiwiValue, owner: WireGuid) {
        for (id, parent) in live_defs(nc) {
            let def = PropDef { owner, parent };
            match self.0.get_mut(&id) {
                Some(shared) => match shared.last_mut() {
                    // A node is recorded once, so its repeated definitions are adjacent.
                    Some(last) if last.owner == owner => *last = def,
                    _ => shared.push(def),
                },
                None => {
                    self.0.insert(id, vec![def]);
                }
            }
        }
    }

    /// Every definition recorded under `def`, the latest last.
    fn entries(&self, def: WireGuid) -> &[PropDef] {
        self.0.get(&def).map_or(&[], Vec::as_slice)
    }

    /// The definition on the component set that `def` stands for, or `def` itself.
    fn canonical(&self, def: WireGuid) -> WireGuid {
        let mut current = def;
        for _ in 0..MAX_PROP_DEF_CHAIN {
            let parent = self.entries(current).last().and_then(|def| def.parent);
            let Some(parent) = parent.filter(|parent| *parent != current) else {
                break;
            };
            current = parent;
        }
        current
    }
}

impl OverridePathIndex {
    /// Whether `def` belongs only to variants beside `symbols`, the ones an instance uses.
    ///
    /// Such an assignment is left over from another variant and has no effect.
    pub(in crate::kiwi::convert) fn is_sibling_variant_def(
        &self,
        def: WireGuid,
        symbols: &[WireGuid],
    ) -> bool {
        let entries = self.prop_defs.entries(def);
        if entries.iter().any(|d| symbols.contains(&d.owner)) {
            return false;
        }
        let parent_of = |node: &WireGuid| self.nodes.get(node).and_then(|facts| facts.parent);
        entries.iter().any(|d| {
            let (Some(set), Some(set_def)) = (parent_of(&d.owner), d.parent) else {
                return false;
            };
            let set_defs = self.prop_defs.entries(set_def);
            symbols.iter().any(|symbol| parent_of(symbol) == Some(set))
                && set_defs.iter().any(|p| p.owner == set)
        })
    }

    /// The symbols selected for the instance at the end of `trail`, that of the outermost instance first.
    ///
    /// `levels` holds the instances entered so far with the trail length at which each one starts.
    pub(super) fn swapped_symbols(
        &self,
        levels: &[(usize, &InstanceFacts)],
        trail: &[Step],
        host: &Host,
    ) -> Vec<WireGuid> {
        let node = trail.last().and_then(|step| self.nodes.get(&step.node));
        let prop = node.and_then(|facts| facts.swap_prop);
        let prop = prop.map(|def| self.prop_defs.canonical(def));
        let assigned = |swaps: &Vec<PropSwap>| {
            let mut last_first = swaps.iter().rev();
            let found = last_first.find(|swap| {
                // A target that is not in the file is dropped by the import, so the default stays.
                Some(self.prop_defs.canonical(swap.def)) == prop
                    && self.nodes.contains_key(&swap.swap.symbol)
                    && !self.is_sibling_variant_def(swap.def, &host.symbols)
            });
            found.map(|swap| swap.swap)
        };
        let by_level = levels.iter().filter_map(|(start, facts)| {
            let rows = &facts.swaps.rows;
            let by_row = rows.find(self, &trail[*start..], |swap| Some(*swap));
            // A property drives only the layers directly inside the instance it is assigned on.
            let to_host = trail.get(*start..host.end).filter(|_| prop.is_some());
            let by_prop = to_host.and_then(|path| facts.swaps.props.find(self, path, assigned));
            let last = by_row.into_iter().chain(by_prop).max_by_key(|s| s.order);
            last.map(|swap| swap.symbol)
        });
        by_level.collect()
    }
}
