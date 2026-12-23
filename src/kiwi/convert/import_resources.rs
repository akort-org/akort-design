//! Import of variable collections, variables and shared styles, and the names later passes look up.
use std::collections::BTreeMap;

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, ImportDiagnostics, PreservedFigData, SharedStyle, SharedStyleKind, TextStyle,
    VariableCollection, VariableDef, VariableMode, VariableType, WireGuid, WireNodeSlice,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::asset_refs::{AssetIndex, AssetTarget};
use super::blob_table::{CaptureMode, capture_preserved_fields, push_budgeted_vec};
use super::import_pass::ImportPurpose;
use super::paints::{effect_from_kiwi, paint_from_kiwi};
use super::scene_headers::NodeDecoder;
use super::text::text_style_from_nc;
use super::utf::guid_from_kiwi;
use super::variables::import_variable_value;
use super::wire_names::{NamedRecord, unique_names};

/// Code and message of the diagnostic that says why a variable was left out.
type Removal = (&'static str, &'static str);

const LIBRARY_VARIABLE: Removal = (
    "LibraryVariableSkipped",
    "a variable belongs to a library collection and was left out of the editable document",
);
const SET_MISSING: Removal = (
    "VariableSetMissing",
    "a variable belongs to a collection that was not found in the file and was left out",
);
const VALUE_UNSUPPORTED: Removal = (
    "VariableValueUnsupported",
    "a variable has a value of an unsupported kind and was left out",
);
const VALUE_MISSING: Removal = (
    "VariableValueMissing",
    "a variable has no value for the default mode of its collection and was left out",
);
const ALIAS_MISSING: Removal = (
    "VariableAliasMissing",
    "a variable is an alias of a variable that is absent or was left out, so it was left out too",
);

/// Orders records that share a name, as `NamedRecord::rank` does.
type NameRank = (bool, bool, u32);

fn name_rank(nc: &KiwiValue, record_order: u32) -> NameRank {
    let flag = |field| nc.field(field).and_then(KiwiValue::as_bool) == Some(true);
    let has_key = nc
        .field("key")
        .and_then(KiwiValue::as_str)
        .is_some_and(|key| !key.is_empty());
    (
        flag("isSoftDeleted") || flag("isSoftDeletedStyle"),
        has_key,
        record_order,
    )
}

fn raw_name(nc: &KiwiValue, default: &str) -> String {
    nc.field("name")
        .and_then(KiwiValue::as_str)
        .unwrap_or(default)
        .to_owned()
}

/// A collection read by pass 1, which cannot be named before every collection is known.
struct PendingCollection {
    guid: WireGuid,
    name: String,
    rank: NameRank,
    modes: Vec<(WireGuid, String)>,
    asset: Option<AssetTarget>,
}

/// What the index pass keeps of a variable.
struct VariableEntry {
    guid: WireGuid,
    slice: WireNodeSlice,
    set: Option<WireGuid>,
    name: String,
    rank: NameRank,
    values: ModeValues,
    removed: Option<Removal>,
}

#[derive(Default)]
struct ModeValues {
    /// Alias targets; `None` when the alias names no GUID.
    aliases: Vec<Option<WireGuid>>,
    /// How many of `aliases` may turn out unusable before the variable is.
    alias_losses_allowed: usize,
}

fn variable_set_guid(nc: &KiwiValue) -> Option<WireGuid> {
    nc.field("variableSetID")
        .and_then(|vs| vs.field("guid"))
        .and_then(guid_from_kiwi)
        .or_else(|| {
            nc.field("parentIndex")
                .and_then(|pi| pi.field("guid"))
                .and_then(guid_from_kiwi)
        })
}

fn mode_values(nc: &KiwiValue) -> impl Iterator<Item = (WireGuid, &KiwiValue)> {
    nc.field("variableDataValues")
        .and_then(|v| v.field("entries"))
        .and_then(KiwiValue::as_array)
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| {
            let mode = entry.field("modeID").and_then(guid_from_kiwi)?;
            Some((mode, entry.field("variableData")?))
        })
}

/// Only the default mode needs a value: `lookup_mode_value` falls back to it and reports the fallback.
fn lacks_required_value(default_mode: Option<WireGuid>, valued_modes: &[WireGuid]) -> bool {
    default_mode.map_or(valued_modes.is_empty(), |mode| {
        !valued_modes.contains(&mode)
    })
}

/// Marks variables whose aliases lead to nothing usable; alias cycles stay.
fn mark_missing_aliases(entries: &mut [VariableEntry]) {
    let by_guid: BTreeMap<WireGuid, usize> = entries
        .iter()
        .enumerate()
        .map(|(idx, entry)| (entry.guid, idx))
        .collect();
    let mut users: Vec<Vec<usize>> = vec![Vec::new(); entries.len()];
    // Holds the user once per alias it loses.
    let mut losses: Vec<usize> = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        for target in &entry.values.aliases {
            match target.and_then(|guid| by_guid.get(&guid)) {
                Some(&target) if entries[target].removed.is_none() => users[target].push(idx),
                _ => losses.push(idx),
            }
        }
    }
    while let Some(idx) = losses.pop() {
        let entry = &mut entries[idx];
        if entry.removed.is_some() {
            continue;
        }
        if entry.values.alias_losses_allowed > 0 {
            entry.values.alias_losses_allowed -= 1;
            continue;
        }
        entry.removed = Some(ALIAS_MISSING);
        losses.append(&mut users[idx]);
    }
}

/// Names of the imported resources by the GUIDs nodes refer to them with.
#[derive(Debug, Default)]
pub(super) struct ResourceNames {
    pub(super) collections: BTreeMap<WireGuid, String>,
    pub(super) modes: BTreeMap<(WireGuid, WireGuid), String>,
    pub(super) variables: BTreeMap<WireGuid, (String, String)>,
    pub(super) tokens: BTreeMap<WireGuid, String>,
    pub(super) styles: BTreeMap<WireGuid, String>,
}

/// What every resource import reads.
#[derive(Clone, Copy)]
pub(super) struct ResourceCtx<'a> {
    pub(super) schema: &'a KiwiSchema,
    pub(super) budget: &'a RequestMemoryBudget,
    pub(super) wire_to_sha256: &'a BTreeMap<String, String>,
    pub(super) capture: CaptureMode,
}

/// What every resource import writes to.
pub(super) struct ResourceSink<'a> {
    pub(super) doc: &'a mut AkDesignDocument,
    pub(super) preserved: &'a mut PreservedFigData,
    pub(super) reservation: &'a mut MemoryReservation,
}

/// Variable and style records found by pass 1, and what importing them yields.
pub(super) struct ImportResources {
    purpose: ImportPurpose,
    pub(super) names: ResourceNames,
    collections: Vec<PendingCollection>,
    variable_slices: Vec<(WireGuid, WireNodeSlice)>,
    style_slices: Vec<(WireGuid, WireNodeSlice)>,
    diagnostics: ImportDiagnostics,
}

impl ImportResources {
    pub(super) fn new(purpose: ImportPurpose) -> Self {
        Self {
            purpose,
            names: ResourceNames::default(),
            collections: Vec::new(),
            variable_slices: Vec::new(),
            style_slices: Vec::new(),
            diagnostics: ImportDiagnostics::default(),
        }
    }

    pub(super) fn add_collection(
        &mut self,
        (guid, slice): (WireGuid, WireNodeSlice),
        nc: &KiwiValue,
        ctx: ResourceCtx<'_>,
        sink: &mut ResourceSink<'_>,
    ) -> DesignResult<()> {
        let mut raw_modes: Vec<(usize, String, WireGuid, String)> = Vec::new();
        if let Some(modes_arr) = nc.field("variableSetModes").and_then(KiwiValue::as_array) {
            for (idx, m) in modes_arr.iter().enumerate() {
                let Some(mid) = m.field("id").and_then(guid_from_kiwi) else {
                    continue;
                };
                let mname = m
                    .field("name")
                    .and_then(KiwiValue::as_str)
                    .unwrap_or("Mode")
                    .to_owned();
                let sort_pos = m
                    .field("sortPosition")
                    .and_then(KiwiValue::as_str)
                    .unwrap_or("")
                    .to_owned();
                raw_modes.push((idx, sort_pos, mid, mname));
            }
        }
        raw_modes.sort_by(|a, b| {
            let a_empty = a.1.is_empty();
            let b_empty = b.1.is_empty();
            a_empty
                .cmp(&b_empty)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.0.cmp(&b.0))
        });
        let modes: Vec<(WireGuid, String)> = raw_modes
            .into_iter()
            .map(|(_, _, mid, mname)| (mid, mname))
            .collect();
        for (mid, mname) in &modes {
            self.names.modes.insert((guid, *mid), mname.clone());
        }
        self.collections.push(PendingCollection {
            guid,
            name: raw_name(nc, "Variables"),
            rank: name_rank(nc, slice.record_order),
            modes,
            asset: AssetTarget::from_nc(nc, guid, slice.record_order),
        });
        capture_preserved_fields(
            ctx.schema,
            nc,
            guid,
            ctx.capture,
            sink.preserved,
            ctx.budget,
            sink.reservation,
        )
    }

    pub(super) fn push_variable(
        &mut self,
        record: (WireGuid, WireNodeSlice),
        budget: &RequestMemoryBudget,
        res: &mut MemoryReservation,
    ) -> DesignResult<()> {
        push_budgeted_vec(&mut self.variable_slices, record, budget, res)
    }

    pub(super) fn push_style(
        &mut self,
        record: (WireGuid, WireNodeSlice),
        budget: &RequestMemoryBudget,
        res: &mut MemoryReservation,
    ) -> DesignResult<()> {
        push_budgeted_vec(&mut self.style_slices, record, budget, res)
    }

    pub(super) fn asset_index(
        &self,
        decoder: &NodeDecoder<'_>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<AssetIndex> {
        let sets = self.collections.iter().filter_map(|c| c.asset.as_ref());
        AssetIndex::build(self.purpose, sets, &self.variable_slices, decoder, budget)
    }

    pub(super) fn import_variables_and_styles(
        &mut self,
        decoder: &NodeDecoder<'_>,
        ctx: ResourceCtx<'_>,
        sink: &mut ResourceSink<'_>,
    ) -> DesignResult<()> {
        let default_modes = self.name_collections(sink);
        let mut index_res = ctx.budget.try_reserve(0)?;
        let variables =
            self.index_variables(&default_modes, decoder, ctx.budget, &mut index_res)?;
        self.name_variables(&variables, sink);
        self.import_variables(variables, decoder, ctx, sink)?;
        drop(index_res);
        self.import_styles(decoder, ctx, sink)
    }

    pub(super) fn into_diagnostics(self) -> ImportDiagnostics {
        self.diagnostics
    }

    /// Writes the collections under unique names and returns the default mode of each.
    fn name_collections(
        &mut self,
        sink: &mut ResourceSink<'_>,
    ) -> BTreeMap<WireGuid, Option<WireGuid>> {
        let collections = std::mem::take(&mut self.collections);
        let records: Vec<NamedRecord<'_>> = collections
            .iter()
            .map(|c| NamedRecord {
                name: &c.name,
                guid: c.guid,
                rank: c.rank,
            })
            .collect();
        let names = unique_names(&records);
        let mut default_modes = BTreeMap::new();
        for (collection, name) in collections.into_iter().zip(names) {
            let guid = collection.guid;
            default_modes.insert(guid, collection.modes.first().map(|(mid, _)| *mid));
            let mut modes = Vec::with_capacity(collection.modes.len());
            let mut mode_ids = Vec::with_capacity(collection.modes.len());
            for (mid, mname) in collection.modes {
                sink.preserved
                    .resource_guids
                    .insert(format!("mode:{name}:{mname}"), mid);
                mode_ids.push(mname.clone());
                modes.push(VariableMode {
                    id: mname.clone(),
                    name: mname,
                });
            }
            let default_mode = modes
                .first()
                .map(|m| m.id.clone())
                .unwrap_or_else(|| "default".to_owned());
            sink.preserved.mode_order.insert(name.clone(), mode_ids);
            sink.preserved
                .resource_guids
                .insert(format!("collection:{name}"), guid);
            self.names.collections.insert(guid, name.clone());
            sink.doc.collections.insert(
                name.clone(),
                VariableCollection {
                    name,
                    default_mode,
                    modes,
                    variables: BTreeMap::new(),
                },
            );
        }
        default_modes
    }

    /// Pass 2: the usable variables; every other one is reported once and left out.
    fn index_variables(
        &mut self,
        default_modes: &BTreeMap<WireGuid, Option<WireGuid>>,
        decoder: &NodeDecoder<'_>,
        budget: &RequestMemoryBudget,
        res: &mut MemoryReservation,
    ) -> DesignResult<Vec<VariableEntry>> {
        let mut entries = Vec::new();
        for (guid, slice) in std::mem::take(&mut self.variable_slices) {
            let (nc, _nc_res) = decoder.whole(slice)?;
            let set = variable_set_guid(&nc);
            let known_set = set.and_then(|set| Some((set, *default_modes.get(&set)?)));
            let values = match known_set {
                Some((set, default_mode)) => self.usable_values(&nc, set, default_mode),
                None => Err(self.missing_set(&nc)),
            };
            let (values, removed) = match values {
                Ok(values) => (values, None),
                Err(removal) => (ModeValues::default(), Some(removal)),
            };
            let entry = VariableEntry {
                guid,
                slice,
                set,
                name: raw_name(&nc, "variable"),
                rank: name_rank(&nc, slice.record_order),
                values,
                removed,
            };
            let alias_bytes = std::mem::size_of_val(entry.values.aliases.as_slice());
            let heap_bytes = entry.name.len().saturating_add(alias_bytes);
            reserve_additional(budget, res, heap_bytes)?;
            push_budgeted_vec(&mut entries, entry, budget, res)?;
        }
        mark_missing_aliases(&mut entries);
        entries.retain(|entry| {
            let Some((code, message)) = entry.removed else {
                return true;
            };
            self.diagnostics
                .record(code, message, Some(&entry.guid.to_string()));
            false
        });
        Ok(entries)
    }

    fn missing_set(&self, nc: &KiwiValue) -> Removal {
        let from_library = nc
            .field("variableSetID")
            .is_some_and(|vs| vs.field("assetRef").is_some());
        if self.purpose == ImportPurpose::Editable && from_library {
            LIBRARY_VARIABLE
        } else {
            SET_MISSING
        }
    }

    /// Checks the values for the modes of `set`; a set without modes keeps whatever is usable.
    fn usable_values(
        &self,
        nc: &KiwiValue,
        set: WireGuid,
        default_mode: Option<WireGuid>,
    ) -> Result<ModeValues, Removal> {
        let no_variables = BTreeMap::new();
        let mut valued_modes = Vec::new();
        let mut aliases = Vec::new();
        let mut unsupported = false;
        for (mode, data) in mode_values(nc) {
            if default_mode.is_some() && !self.names.modes.contains_key(&(set, mode)) {
                continue;
            }
            if data.field("dataType").and_then(KiwiValue::as_str) == Some("ALIAS") {
                aliases.push(
                    data.field("value")
                        .and_then(|v| v.field("alias"))
                        .and_then(|a| a.field("guid"))
                        .and_then(guid_from_kiwi),
                );
            } else if import_variable_value(data, &no_variables).is_none() {
                unsupported = true;
                continue;
            }
            valued_modes.push(mode);
        }
        let required_mode = if self.purpose == ImportPurpose::RenderOnly {
            default_mode
        } else {
            None
        };
        let lacks_value = lacks_required_value(required_mode, &valued_modes);
        if unsupported && (default_mode.is_some() || lacks_value) {
            return Err(VALUE_UNSUPPORTED);
        }
        if lacks_value {
            return Err(VALUE_MISSING);
        }
        let alias_losses_allowed = match required_mode {
            Some(_) => 0,
            None => valued_modes.len() - 1,
        };
        Ok(ModeValues {
            aliases,
            alias_losses_allowed,
        })
    }

    fn name_variables(&mut self, variables: &[VariableEntry], sink: &mut ResourceSink<'_>) {
        let mut by_set: BTreeMap<WireGuid, Vec<NamedRecord<'_>>> = BTreeMap::new();
        for entry in variables {
            if let Some(set) = entry.set {
                by_set.entry(set).or_default().push(NamedRecord {
                    name: &entry.name,
                    guid: entry.guid,
                    rank: entry.rank,
                });
            }
        }
        for (set, records) in by_set {
            let Some(col_name) = self.names.collections.get(&set) else {
                continue;
            };
            for (record, name) in records.iter().zip(unique_names(&records)) {
                let guid = record.guid;
                sink.preserved
                    .resource_guids
                    .insert(format!("variable:{col_name}:{name}"), guid);
                self.names.tokens.insert(guid, format!("{col_name}/{name}"));
                self.names.variables.insert(guid, (col_name.clone(), name));
            }
        }
    }

    /// Pass 3, first half: materialize VARIABLE values.
    fn import_variables(
        &mut self,
        variables: Vec<VariableEntry>,
        decoder: &NodeDecoder<'_>,
        ctx: ResourceCtx<'_>,
        sink: &mut ResourceSink<'_>,
    ) -> DesignResult<()> {
        for VariableEntry {
            guid, slice, set, ..
        } in variables
        {
            let Some((col_name, var_name)) = self.names.variables.get(&guid).cloned() else {
                continue;
            };
            let (nc, _nc_res) = decoder.whole(slice)?;
            let var_type = match nc.field("variableResolvedType").and_then(KiwiValue::as_str) {
                Some("FLOAT") => VariableType::Float,
                Some("STRING") => VariableType::String,
                Some("BOOLEAN") => VariableType::Boolean,
                _ => VariableType::Color,
            };
            let mut values_by_mode = BTreeMap::new();
            for (mode, data) in mode_values(&nc) {
                let mode_key = set
                    .and_then(|set| self.names.modes.get(&(set, mode)).cloned())
                    .unwrap_or_else(|| mode.to_string());
                if let Some(val) = import_variable_value(data, &self.names.variables) {
                    values_by_mode.insert(mode_key, val);
                }
            }
            let description = nc
                .field("description")
                .and_then(KiwiValue::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Some(col) = sink.doc.collections.get_mut(&col_name) {
                col.variables.insert(
                    var_name.clone(),
                    VariableDef {
                        name: var_name,
                        var_type,
                        values_by_mode,
                        description,
                        semantic: None,
                    },
                );
            }
            capture_preserved_fields(
                ctx.schema,
                &nc,
                guid,
                ctx.capture,
                sink.preserved,
                ctx.budget,
                sink.reservation,
            )?;
        }
        Ok(())
    }

    /// Pass 3, second half: materialize shared styles.
    fn import_styles(
        &mut self,
        decoder: &NodeDecoder<'_>,
        ctx: ResourceCtx<'_>,
        sink: &mut ResourceSink<'_>,
    ) -> DesignResult<()> {
        let mut styles: Vec<(WireGuid, NameRank, SharedStyle)> = Vec::new();
        for (guid, slice) in std::mem::take(&mut self.style_slices) {
            let (nc, _nc_res) = decoder.whole(slice)?;
            let Some(st) = nc.field("styleType").and_then(KiwiValue::as_str) else {
                continue;
            };
            let kind = match st {
                "TEXT" => SharedStyleKind::Text,
                "EFFECT" => SharedStyleKind::Effect,
                "GRID" => SharedStyleKind::Grid,
                _ => SharedStyleKind::Paint,
            };
            let paints = if kind == SharedStyleKind::Text {
                Vec::new()
            } else {
                nc.field("fillPaints")
                    .and_then(KiwiValue::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|p| {
                                paint_from_kiwi(
                                    p,
                                    ctx.schema,
                                    &self.names.tokens,
                                    ctx.wire_to_sha256,
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let text_style = if kind == SharedStyleKind::Text {
                Some(text_style_from_nc(
                    &nc,
                    &TextStyle::default(),
                    ctx.schema,
                    &self.names.tokens,
                    ctx.wire_to_sha256,
                ))
            } else {
                None
            };
            let effects = nc
                .field("effects")
                .and_then(KiwiValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|e| effect_from_kiwi(e, ctx.schema))
                        .collect()
                })
                .unwrap_or_default();
            styles.push((
                guid,
                name_rank(&nc, slice.record_order),
                SharedStyle {
                    name: raw_name(&nc, "Style"),
                    kind,
                    paints,
                    text_style,
                    effects,
                },
            ));
            capture_preserved_fields(
                ctx.schema,
                &nc,
                guid,
                ctx.capture,
                sink.preserved,
                ctx.budget,
                sink.reservation,
            )?;
        }
        let records: Vec<NamedRecord<'_>> = styles
            .iter()
            .map(|(guid, rank, style)| NamedRecord {
                name: &style.name,
                guid: *guid,
                rank: *rank,
            })
            .collect();
        let names = unique_names(&records);
        for ((guid, _, style), name) in styles.into_iter().zip(names) {
            sink.preserved
                .resource_guids
                .insert(format!("style:{name}"), guid);
            self.names.styles.insert(guid, name.clone());
            sink.doc
                .styles
                .insert(name.clone(), SharedStyle { name, ..style });
        }
        Ok(())
    }
}
