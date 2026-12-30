//! Import of variable collections, variables and shared styles, and the names later passes look up.
use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, AssetStore, ImportDiagnostics, PreservedFigData, SharedStyle,
    SharedStyleKind, TextStyle, VariableCollection, VariableDef, VariableMode, VariableType,
    WireGuid, WireNodeSlice, token_name_from_fig,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::asset_refs::{AssetIndex, AssetTarget};
use super::blob_table::{CaptureMode, capture_preserved_fields, push_budgeted_vec};
use super::documentation::{from_style, usage_from_kiwi};
use super::guides::{UNREADABLE, UNREADABLE_MESSAGE, layout_guides};
use super::import_pass::{ImportPurpose, capture_thumbnails};
use super::paints::{effect_for, paint_from_kiwi};
use super::scene_headers::NodeDecoder;
use super::text::text_style_from_nc;
use super::unsaid;
use super::utf::guid_from_kiwi;
use super::variables::import_variable_value;
use super::wire_names::{NamedRecord, unique_names};
use super::{faded_colors, opacity_units};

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
const NAME_RESERVED: (&str, &str) = (
    "VariableNameReserved",
    "the name of a variable ends like the alpha of a reference, so the source calls it by that name with a `_` at the end; an export takes the `_` away",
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
    pub(super) assets: &'a mut AssetStore,
    pub(super) media_reservation: &'a mut MemoryReservation,
}

/// Variable and style records found by pass 1, and what importing them yields.
pub(super) struct ImportResources {
    purpose: ImportPurpose,
    pub(super) names: ResourceNames,
    collections: Vec<PendingCollection>,
    variable_slices: Vec<(WireGuid, WireNodeSlice)>,
    style_slices: Vec<(WireGuid, WireNodeSlice)>,
    diagnostics: ImportDiagnostics,
    /// See [`opacity_units::is_plain_form`] and [`faded_colors::is_plain_form`].
    pub(super) plain_forms: BTreeSet<opacity_units::VarKey>,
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
            plain_forms: BTreeSet::new(),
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
        AssetIndex::build(
            self.purpose,
            sets,
            &self.variable_slices,
            &self.style_slices,
            decoder,
            budget,
        )
    }

    pub(super) fn import_variables_and_styles(
        &mut self,
        decoder: &NodeDecoder<'_>,
        ctx: ResourceCtx<'_>,
        sink: &mut ResourceSink<'_>,
    ) -> DesignResult<()> {
        let default_modes = self.name_collections(sink);
        let mut index_res = ctx.budget.try_reserve(0)?;
        let variables = self.index_variables(&default_modes, decoder, ctx, sink, &mut index_res)?;
        self.name_variables(&variables, sink);
        self.import_variables(variables, decoder, sink)?;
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
        ctx: ResourceCtx<'_>,
        sink: &mut ResourceSink<'_>,
        res: &mut MemoryReservation,
    ) -> DesignResult<Vec<VariableEntry>> {
        let mut entries = Vec::new();
        for (guid, slice) in std::mem::take(&mut self.variable_slices) {
            let (nc, _nc_res) = decoder.whole(slice)?;
            capture_preserved_fields(
                ctx.schema,
                &nc,
                guid,
                ctx.capture,
                sink.preserved,
                ctx.budget,
                sink.reservation,
            )?;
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
            let raw = raw_name(&nc, "variable");
            let name = token_name_from_fig(&raw).into_owned();
            if removed.is_none() && name != raw {
                let (code, message) = NAME_RESERVED;
                self.diagnostics
                    .record(code, message, Some(&guid.to_string()));
            }
            let entry = VariableEntry {
                guid,
                slice,
                set,
                name,
                rank: name_rank(&nc, slice.record_order),
                values,
                removed,
            };
            let alias_bytes = std::mem::size_of_val(entry.values.aliases.as_slice());
            let heap_bytes = entry.name.len().saturating_add(alias_bytes);
            reserve_additional(ctx.budget, res, heap_bytes)?;
            push_budgeted_vec(&mut entries, entry, ctx.budget, res)?;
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
        let lacks_value = lacks_required_value(default_mode, &valued_modes);
        if unsupported && (default_mode.is_some() || lacks_value) {
            return Err(VALUE_UNSUPPORTED);
        }
        if lacks_value {
            return Err(VALUE_MISSING);
        }
        let alias_losses_allowed = match default_mode {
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
            if self.purpose == ImportPurpose::Editable {
                unsaid::report(&nc, guid, &mut self.diagnostics);
            }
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
            if opacity_units::is_plain_form(&nc) || faded_colors::is_plain_form(&nc) {
                self.plain_forms
                    .insert((col_name.clone(), var_name.clone()));
            }
            if let Some(col) = sink.doc.collections.get_mut(&col_name) {
                col.variables.insert(
                    var_name.clone(),
                    VariableDef {
                        name: var_name,
                        var_type,
                        values_by_mode,
                        description,
                        semantic: None,
                        usage: usage_from_kiwi(&nc),
                    },
                );
            }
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
            if self.purpose == ImportPurpose::Editable {
                unsaid::report(&nc, guid, &mut self.diagnostics);
            }
            let kind = match st {
                "TEXT" => SharedStyleKind::Text,
                "EFFECT" => SharedStyleKind::Effect,
                "GRID" => SharedStyleKind::Grid,
                _ => SharedStyleKind::Paint,
            };
            // Styles of other kinds have a paint only for their picture in the list of styles.
            let paints = if kind != SharedStyleKind::Paint {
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
                let mut style = text_style_from_nc(
                    &nc,
                    &TextStyle::default(),
                    ctx.schema,
                    &self.names.tokens,
                    ctx.wire_to_sha256,
                );
                // The paint of a Figma text style is only its sample; it never colours the texts that use it.
                if self.purpose == ImportPurpose::RenderOnly {
                    style.color = None;
                    style.color_token = None;
                }
                Some(style)
            } else {
                None
            };
            let effects = nc
                .field("effects")
                .and_then(KiwiValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|e| effect_for(e, ctx.schema, &self.names.tokens, self.purpose))
                        .collect()
                })
                .unwrap_or_default();
            capture_thumbnails(
                &nc,
                ctx.wire_to_sha256,
                sink.assets,
                ctx.budget,
                sink.media_reservation,
            )?;
            let guides = layout_guides(&nc, &self.names.tokens);
            if guides.is_none() {
                let style = guid.to_string();
                self.diagnostics
                    .record(UNREADABLE, UNREADABLE_MESSAGE, Some(&style));
            }
            styles.push((
                guid,
                name_rank(&nc, slice.record_order),
                SharedStyle {
                    name: raw_name(&nc, "Style"),
                    kind,
                    paints,
                    text_style,
                    effects,
                    documentation: from_style(&nc),
                    guides: guides.unwrap_or_default(),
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

#[cfg(test)]
mod tests {
    use crate::fixtures::KIWI_SCHEMA_BIN;
    use crate::ir::{ColorRgba, NodeKind, TextPaintSource, text_paint_source};
    use crate::kiwi::convert::utf::{color_to_kiwi, guid_to_kiwi};
    use crate::kiwi::convert::variables::make_variable_alias_data;
    use crate::kiwi::convert::{FigImportSource, import_fig, import_fig_for_render};
    use crate::kiwi::render_scan::RenderScope;
    use crate::kiwi::{
        FIG_KIWI_DEFAULT_VERSION, FigContainerKind, encode_fig_container, encode_message,
        try_default_fig_schema,
    };
    use crate::limits::DesignLimits;

    use super::*;

    const DOCUMENT: WireGuid = wire_guid(0, 0);
    const PAGE: WireGuid = wire_guid(0, 1);
    const INTERNAL: WireGuid = wire_guid(0, 2);
    const STYLE: WireGuid = wire_guid(1, 2);
    const LABEL: WireGuid = wire_guid(1, 3);
    const SAMPLE_TOKEN: WireGuid = wire_guid(1, 50);

    const fn wire_guid(session_id: u32, local_id: u32) -> WireGuid {
        WireGuid {
            session_id,
            local_id,
        }
    }

    fn obj<const N: usize>(fields: [(&str, KiwiValue); N]) -> KiwiValue {
        KiwiValue::Object(fields.map(|(name, value)| (name.to_owned(), value)).into())
    }

    fn text(value: &str) -> KiwiValue {
        KiwiValue::String(value.to_owned())
    }

    fn record<const N: usize>(
        (guid, kind, name): (WireGuid, &str, &str),
        parent: Option<WireGuid>,
        extra: [(&str, KiwiValue); N],
    ) -> KiwiValue {
        let mut fields = BTreeMap::from([
            ("guid".to_owned(), guid_to_kiwi(guid)),
            ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
            ("type".to_owned(), KiwiValue::enum_named(kind)),
            ("name".to_owned(), text(name)),
        ]);
        if let Some(parent) = parent {
            let index = obj([("guid", guid_to_kiwi(parent)), ("position", text("!"))]);
            fields.insert("parentIndex".to_owned(), index);
        }
        fields.extend(extra.map(|(name, value)| (name.to_owned(), value)));
        KiwiValue::Object(fields)
    }

    /// A text without a paint whose text style has a black sample paint bound to a variable.
    fn fig_with_sampled_text_style() -> Vec<u8> {
        let sample = obj([
            ("type", KiwiValue::enum_named("SOLID")),
            ("color", color_to_kiwi(ColorRgba::default())),
            ("colorVar", make_variable_alias_data(SAMPLE_TOKEN, "COLOR")),
        ]);
        let style = [
            ("styleType", KiwiValue::enum_named("TEXT")),
            ("fontSize", KiwiValue::Float(20.0)),
            ("fillPaints", KiwiValue::Array(vec![sample])),
        ];
        let label = [
            ("styleIdForText", obj([("guid", guid_to_kiwi(STYLE))])),
            ("textData", obj([("characters", text("Label"))])),
        ];
        let internal = [("internalOnly", KiwiValue::Bool(true))];
        let records = vec![
            record((DOCUMENT, "DOCUMENT", "Document"), None, []),
            record((PAGE, "CANVAS", "Page"), Some(DOCUMENT), []),
            record((INTERNAL, "CANVAS", "Internal"), Some(DOCUMENT), internal),
            record((STYLE, "TEXT", "Body"), Some(INTERNAL), style),
            record((LABEL, "TEXT", "Label"), Some(PAGE), label),
        ];
        fig(records)
    }

    fn fig(records: Vec<KiwiValue>) -> Vec<u8> {
        let message = obj([
            ("type", KiwiValue::enum_named("NODE_CHANGES")),
            ("nodeChanges", KiwiValue::Array(records)),
        ]);
        let schema = try_default_fig_schema().expect("schema");
        let data = encode_message(schema, "Message", &message).expect("message");
        let kind = FigContainerKind::Design;
        encode_fig_container(kind, FIG_KIWI_DEFAULT_VERSION, KIWI_SCHEMA_BIN, &data).expect("fig")
    }

    #[test]
    fn the_thumbnail_of_a_picture_in_a_shared_fill_is_registered() {
        let image = |hash: u8| obj([("hash", KiwiValue::Bytes(vec![hash; 20]))]);
        let picture = obj([
            ("type", KiwiValue::enum_named("IMAGE")),
            ("image", image(0x11)),
            ("imageThumbnail", image(0x22)),
        ]);
        let style = [
            ("styleType", KiwiValue::enum_named("FILL")),
            ("fillPaints", KiwiValue::Array(vec![picture])),
        ];
        let internal = [("internalOnly", KiwiValue::Bool(true))];
        let bytes = fig(vec![
            record((DOCUMENT, "DOCUMENT", "Document"), None, []),
            record((PAGE, "CANVAS", "Page"), Some(DOCUMENT), []),
            record((INTERNAL, "CANVAS", "Internal"), Some(DOCUMENT), internal),
            record((STYLE, "ROUNDED_RECTANGLE", "Photo"), Some(INTERNAL), style),
        ]);
        let (_, assets) = import_fig(&bytes).expect("import");
        assert_eq!(
            assets.thumbnail_of(&"11".repeat(20)),
            Some(&*"22".repeat(20))
        );
    }

    fn body_style(doc: &AkDesignDocument) -> &TextStyle {
        let style = &doc.styles["Body"];
        assert_eq!(style.kind, SharedStyleKind::Text);
        style.text_style.as_ref().expect("text style")
    }

    #[test]
    fn render_only_text_style_drops_its_sample_paint_so_an_unfilled_text_stays_hidden() {
        let bytes = fig_with_sampled_text_style();
        let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
        let source = FigImportSource::Bytes(&bytes);
        let (doc, _) = import_fig_for_render(source, RenderScope::Document, &budget, &limits)
            .expect("render-only import");
        let style = body_style(&doc);
        assert_eq!(style.font_size, 20.0);
        assert_eq!(style.color, None);
        assert_eq!(style.color_token, None);

        let mut nodes = doc.nodes.values();
        let label = nodes
            .find(|node| node.wire_guid == Some(LABEL))
            .expect("label");
        assert_eq!(label.kind, NodeKind::Text);
        let style_ref = label.style_refs.get("text").map(String::as_str);
        assert_eq!(style_ref, Some("Body"));
        assert_eq!(text_paint_source(&doc, label), TextPaintSource::NoFill);
    }

    #[test]
    fn editable_text_style_keeps_its_sample_paint() {
        let (doc, _) = import_fig(&fig_with_sampled_text_style()).expect("editable import");
        let style = body_style(&doc);
        assert_eq!(style.font_size, 20.0);
        assert_eq!(style.color, Some(ColorRgba::default()));
        assert_eq!(style.color_token, Some(SAMPLE_TOKEN.to_string()));
    }
}
