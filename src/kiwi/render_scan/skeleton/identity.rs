//! Gives every scene record the id a full import gives it, whatever a scoped import keeps later.
use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::SourceId;
use crate::kiwi::convert::internal_components::{MasterKind, semantic_id_from_nc};
use crate::kiwi::convert::utf::disambiguate_source_id;
use crate::kiwi::schema_table::{alloc_exact_vec_budgeted, decode_selected_exact, push_budgeted};
use crate::kiwi::wire::reserve_additional;
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::walk::Head;
use super::{RecordClass, Skeleton, SkeletonBuilder, SkeletonNode};

/// Where the scene plan of a full import puts a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// Not a scene record, or not the live one of its GUID.
    Absent,
    /// Under neither a page nor an internal canvas; imported in line with the visible ones.
    Detached,
    Visible,
    /// Under a master that exists only on an internal canvas; imported after all others.
    Unplaced,
    /// Under a hidden duplicate or another internal record; not imported.
    Skipped,
}

const MAP_ENTRY_BYTES: usize = 96;

/// What only the assignment of ids needs.
#[derive(Debug)]
pub(super) struct Identities {
    /// `semantic_id` as stored in the plugin data, by record.
    pub(super) raw_ids: BTreeMap<u32, SourceId>,
    /// In record order.
    pub(super) masters: Vec<(u32, MasterKind)>,
    pub(super) reservation: MemoryReservation,
}

impl Skeleton {
    /// Marks the still detached records of the subtree of `root`, as `SceneTree::mark` does.
    fn mark(
        &self,
        root: u32,
        place: Place,
        places: &mut [Place],
        budget: &RequestMemoryBudget,
    ) -> DesignResult<()> {
        let mut reservation = budget.try_reserve(0)?;
        let mut stack = vec![root];
        while let Some(record) = stack.pop() {
            if places[record as usize] != Place::Detached {
                continue;
            }
            places[record as usize] = place;
            for &child in self.children_of(record) {
                push_budgeted(&mut stack, child, usize::MAX, budget, &mut reservation)?;
            }
        }
        Ok(())
    }

    /// Assigns the ids of `SceneCandidates::plan` and pass 4, without holding a scene plan of the whole file.
    pub(super) fn identify(
        &mut self,
        identities: &Identities,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<()> {
        let mut scratch = budget.try_reserve(0)?;
        let mut places: Vec<Place> =
            alloc_exact_vec_budgeted(self.nodes.len(), budget, &mut scratch)?;
        places.resize(self.nodes.len(), Place::Absent);
        for &record in &self.live {
            if matches!(
                self.node(record).class,
                RecordClass::Canvas | RecordClass::Scene
            ) {
                places[record as usize] = Place::Detached;
            }
        }
        for node in &self.nodes {
            let record = node.record_order;
            if places[record as usize] == Place::Detached && self.is_page(record) {
                self.mark(record, Place::Visible, &mut places, budget)?;
            }
        }

        let mut visible_masters: BTreeMap<(MasterKind, &SourceId), u32> = BTreeMap::new();
        for &(record, kind) in &identities.masters {
            if places[record as usize] == Place::Visible
                && let Some(id) = identities.raw_ids.get(&record)
            {
                reserve_additional(budget, &mut scratch, MAP_ENTRY_BYTES)?;
                visible_masters.entry((kind, id)).or_insert(record);
            }
        }
        let mut twins = BTreeMap::new();
        for node in &self.nodes {
            let record = node.record_order;
            if places[record as usize] == Place::Absent || !self.is_on_internal_canvas(record) {
                continue;
            }
            let masters = &identities.masters;
            let kind = masters.binary_search_by_key(&record, |&(master, _)| master);
            let kind = kind.ok().map(|at| masters[at].1);
            let twin = kind
                .zip(identities.raw_ids.get(&record))
                .and_then(|key| visible_masters.get(&key).copied());
            if let Some(visible) = twin {
                reserve_additional(budget, &mut self.reservation, MAP_ENTRY_BYTES)?;
                twins.insert(record, visible);
            }
            let place = if kind.is_some() && twin.is_none() {
                Place::Unplaced
            } else {
                Place::Skipped
            };
            self.mark(record, place, &mut places, budget)?;
        }

        // A `SourceId` starts with a letter, so it never equals the GUID a node without one is named after.
        let no_node_ids = BTreeSet::new();
        let mut used: BTreeSet<SourceId> = BTreeSet::new();
        let mut semantic_ids = BTreeMap::new();
        for want_unplaced in [false, true] {
            for (&record, raw) in &identities.raw_ids {
                let place = places[record as usize];
                if matches!(place, Place::Absent | Place::Skipped)
                    || (place == Place::Unplaced) != want_unplaced
                {
                    continue;
                }
                let guid = self.node(record).guid;
                let id = if used.contains(raw) {
                    disambiguate_source_id(raw, guid, &used, &no_node_ids)
                } else {
                    raw.clone()
                };
                let bytes = MAP_ENTRY_BYTES + id.capacity();
                reserve_additional(budget, &mut scratch, bytes)?;
                reserve_additional(budget, &mut self.reservation, bytes)?;
                used.insert(id.clone());
                semantic_ids.insert(guid, id);
            }
        }
        self.semantic_ids = semantic_ids;
        self.twins = twins;
        Ok(())
    }
}

impl SkeletonBuilder<'_> {
    /// Notes what the semantic ids and hidden duplicates of the file depend on.
    pub(super) fn identify_record(
        &mut self,
        bytes: &[u8],
        head: &Head,
        node: &SkeletonNode,
    ) -> DesignResult<()> {
        if node.is_removed || !matches!(node.class, RecordClass::Canvas | RecordClass::Scene) {
            return Ok(());
        }
        let budget = self.budget;
        let identities = &mut self.identities;
        if let Some(kind) = self.plan.master_kind(head) {
            push_budgeted(
                &mut identities.masters,
                (node.record_order, kind),
                usize::MAX,
                budget,
                &mut identities.reservation,
            )?;
        }
        if head.has_plugin_data {
            let limits = DesignLimits::default();
            let (nc, _nc_res) = decode_selected_exact(
                &self.index,
                "NodeChange",
                &self.plugin_data,
                bytes,
                budget,
                &limits,
            )?;
            if let Some(id) = semantic_id_from_nc(&nc) {
                let bytes = MAP_ENTRY_BYTES + id.capacity();
                reserve_additional(budget, &mut identities.reservation, bytes)?;
                identities.raw_ids.insert(node.record_order, id);
            }
        }
        Ok(())
    }
}
