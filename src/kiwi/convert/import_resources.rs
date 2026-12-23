//! Import of variable collections, variables and shared styles, and the names later passes look up.
use std::collections::BTreeMap;

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, ImportDiagnostics, PreservedFigData, SharedStyle, SharedStyleKind, TextStyle,
    VariableCollection, VariableDef, VariableMode, VariableType, WireGuid, WireNodeSlice,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::asset_refs::AssetIndex;
use super::blob_table::{CaptureMode, capture_preserved_fields, push_budgeted_vec};
use super::import_pass::ImportPurpose;
use super::paints::{effect_from_kiwi, paint_from_kiwi};
use super::scene_headers::NodeDecoder;
use super::text::text_style_from_nc;
use super::utf::guid_from_kiwi;
use super::variables::import_variable_value;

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
    variable_slices: Vec<(WireGuid, WireNodeSlice)>,
    style_slices: Vec<(WireGuid, WireNodeSlice)>,
    diagnostics: ImportDiagnostics,
}

impl ImportResources {
    pub(super) fn new(purpose: ImportPurpose) -> Self {
        Self {
            purpose,
            names: ResourceNames::default(),
            variable_slices: Vec::new(),
            style_slices: Vec::new(),
            diagnostics: ImportDiagnostics::default(),
        }
    }

    pub(super) fn add_collection(
        &mut self,
        (guid, _): (WireGuid, WireNodeSlice),
        nc: &KiwiValue,
        ctx: ResourceCtx<'_>,
        sink: &mut ResourceSink<'_>,
    ) -> DesignResult<()> {
        let name = nc
            .field("name")
            .and_then(KiwiValue::as_str)
            .unwrap_or("Variables")
            .to_owned();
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
        let mut modes = Vec::with_capacity(raw_modes.len());
        let mut mode_ids = Vec::with_capacity(raw_modes.len());
        for (_, _, mid, mname) in raw_modes {
            let id_str = mname.clone();
            self.names.modes.insert((guid, mid), id_str.clone());
            sink.preserved
                .resource_guids
                .insert(format!("mode:{name}:{id_str}"), mid);
            mode_ids.push(id_str.clone());
            modes.push(VariableMode {
                id: id_str,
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
        AssetIndex::build(self.purpose, &self.variable_slices, decoder, budget)
    }

    pub(super) fn import_variables_and_styles(
        &mut self,
        decoder: &NodeDecoder<'_>,
        ctx: ResourceCtx<'_>,
        sink: &mut ResourceSink<'_>,
    ) -> DesignResult<()> {
        self.index_variables(decoder, sink)?;
        self.import_variables(decoder, ctx, sink)?;
        self.import_styles(decoder, ctx, sink)
    }

    pub(super) fn into_diagnostics(self) -> ImportDiagnostics {
        self.diagnostics
    }

    /// Pass 2: index VARIABLE GUIDs so aliases resolve regardless of declaration order.
    fn index_variables(
        &mut self,
        decoder: &NodeDecoder<'_>,
        sink: &mut ResourceSink<'_>,
    ) -> DesignResult<()> {
        for &(guid, slice) in &self.variable_slices {
            let (nc, _nc_res) = decoder.whole(slice)?;
            let col_guid = nc
                .field("variableSetID")
                .and_then(|vs| vs.field("guid"))
                .and_then(guid_from_kiwi)
                .or_else(|| {
                    nc.field("parentIndex")
                        .and_then(|pi| pi.field("guid"))
                        .and_then(guid_from_kiwi)
                });
            let Some(col_name) = col_guid
                .and_then(|cg| self.names.collections.get(&cg))
                .cloned()
            else {
                continue;
            };
            let name = nc
                .field("name")
                .and_then(KiwiValue::as_str)
                .unwrap_or("variable")
                .to_owned();
            let token = format!("{col_name}/{name}");
            sink.preserved
                .resource_guids
                .insert(format!("variable:{col_name}:{name}"), guid);
            self.names.variables.insert(guid, (col_name, name));
            self.names.tokens.insert(guid, token);
        }
        Ok(())
    }

    /// Pass 3, first half: materialize VARIABLE values.
    fn import_variables(
        &mut self,
        decoder: &NodeDecoder<'_>,
        ctx: ResourceCtx<'_>,
        sink: &mut ResourceSink<'_>,
    ) -> DesignResult<()> {
        for (guid, slice) in std::mem::take(&mut self.variable_slices) {
            let Some((col_name, var_name)) = self.names.variables.get(&guid).cloned() else {
                continue;
            };
            let (nc, _nc_res) = decoder.whole(slice)?;
            let col_guid = nc
                .field("variableSetID")
                .and_then(|vs| vs.field("guid"))
                .and_then(guid_from_kiwi)
                .or_else(|| {
                    nc.field("parentIndex")
                        .and_then(|pi| pi.field("guid"))
                        .and_then(guid_from_kiwi)
                });
            let var_type = match nc.field("variableResolvedType").and_then(KiwiValue::as_str) {
                Some("FLOAT") => VariableType::Float,
                Some("STRING") => VariableType::String,
                Some("BOOLEAN") => VariableType::Boolean,
                _ => VariableType::Color,
            };
            let mut values_by_mode = BTreeMap::new();
            if let Some(entries) = nc
                .field("variableDataValues")
                .and_then(|v| v.field("entries"))
                .and_then(KiwiValue::as_array)
            {
                for entry in entries {
                    let Some(mode_guid) = entry.field("modeID").and_then(guid_from_kiwi) else {
                        continue;
                    };
                    let mode_key = col_guid
                        .and_then(|cg| self.names.modes.get(&(cg, mode_guid)).cloned())
                        .unwrap_or_else(|| mode_guid.to_string());
                    if let Some(vd) = entry.field("variableData")
                        && let Some(val) = import_variable_value(vd, &self.names.variables)
                    {
                        values_by_mode.insert(mode_key, val);
                    }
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
        for (guid, slice) in std::mem::take(&mut self.style_slices) {
            let (nc, _nc_res) = decoder.whole(slice)?;
            let Some(st) = nc.field("styleType").and_then(KiwiValue::as_str) else {
                continue;
            };
            let name = nc
                .field("name")
                .and_then(KiwiValue::as_str)
                .unwrap_or("Style")
                .to_owned();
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
            sink.preserved
                .resource_guids
                .insert(format!("style:{name}"), guid);
            self.names.styles.insert(guid, name.clone());
            sink.doc.styles.insert(
                name.clone(),
                SharedStyle {
                    name,
                    kind,
                    paints,
                    text_style,
                    effects,
                },
            );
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
}
