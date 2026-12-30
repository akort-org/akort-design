use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::ir::node::Transform2D;
use crate::ir::wire_types::{CompactWireStore, DerivedTextData, DerivedTextGlyph, RawWireField};
use crate::ir::wire_types_derived::glyphs_heap_bytes;
use crate::ir::{
    AkDesignDocument, DocumentColorProfile, NodeId, NodeKind, NodeRecord, OccurrenceId,
    PropertyValue, WireGuid,
};
use crate::limits::ReservationHandle;

pub use crate::ir::wire_types_derived::{
    IMPORT_DIAGNOSTIC_MAX_SAMPLES, ImportDiagnosticSummary, ImportDiagnostics,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FieldPresenceMask {
    pub present_fields: BTreeSet<String>,
    pub omitted_fields: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct SavedLayoutGeometry {
    pub size_x: f32,
    pub size_y: f32,
    pub transform: Transform2D,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RawBlobRef {
    pub index: u32,
    pub sha256: String,
    pub bytes_b64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PluginDataRecord {
    pub plugin_id: String,
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DerivedSymbolText {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout_width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout_height: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_height: Option<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub glyphs: Vec<DerivedTextGlyph>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncation_start_index: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform_offset: Option<[f32; 2]>,
    /// Figma laid this text out and it has no ink, so nothing is drawn or shaped.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_blank_layout: bool,
}

impl DerivedSymbolText {
    pub fn estimated_heap_bytes(&self) -> usize {
        glyphs_heap_bytes(&self.glyphs)
    }

    pub fn effective_layout_size(&self) -> Option<(f32, f32)> {
        let pos = |v: &f32| v.is_finite() && *v > 0.0;
        let w = self.layout_width.filter(pos)?;
        let h = if self.truncation_start_index.is_some() {
            self.truncated_height
                .filter(pos)
                .or_else(|| self.layout_height.filter(pos))?
        } else {
            self.layout_height.filter(pos)?
        };
        Some((w, h))
    }
}

// PreservedFigData is opaque wire-preserved data and MUST NOT be normalized.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PreservedFigData {
    #[serde(default, with = "crate::ir::wire_types::bytes_b64")]
    pub schema_blob: Vec<u8>,
    #[serde(default)]
    pub container_version: u32,
    #[serde(default)]
    pub color_profile: DocumentColorProfile,
    #[serde(default)]
    pub wire_store: CompactWireStore,
    #[serde(default, with = "crate::ir::wire_types::wire_guid_map")]
    pub node_unmodeled_fields: BTreeMap<WireGuid, BTreeMap<String, RawWireField>>,
    #[serde(default, with = "crate::ir::wire_types::wire_guid_map")]
    pub node_field_presence: BTreeMap<WireGuid, FieldPresenceMask>,
    #[serde(default, with = "crate::ir::wire_types::wire_guid_map")]
    pub derived_text: BTreeMap<WireGuid, DerivedTextData>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub derived_symbol_text: BTreeMap<String, DerivedSymbolText>,
    #[serde(default, with = "crate::ir::wire_types::wire_guid_map")]
    pub saved_geometry: BTreeMap<WireGuid, SavedLayoutGeometry>,
    #[serde(default)]
    pub extra_blobs: BTreeMap<u32, RawBlobRef>,
    #[serde(default)]
    pub resource_guids: BTreeMap<String, WireGuid>,
    #[serde(default)]
    pub mode_order: BTreeMap<String, Vec<String>>,
    #[serde(default, with = "crate::ir::wire_types::wire_guid_map")]
    pub plugin_data: BTreeMap<WireGuid, Vec<PluginDataRecord>>,
    #[serde(default, with = "crate::ir::wire_types::wire_guid_map")]
    pub shared_plugin_data: BTreeMap<WireGuid, BTreeMap<String, BTreeMap<String, String>>>,
    #[serde(default)]
    pub preserved_videos: BTreeMap<String, String>,
    #[serde(default)]
    pub asset_wire_to_sha256: BTreeMap<String, String>,
    /// SHA-256 of an image to that of the reduced image the file holds beside it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub image_thumbnails: BTreeMap<String, String>,
    #[serde(default)]
    pub source_to_wire: BTreeMap<NodeId, WireGuid>,
    #[serde(default)]
    pub baseline_node_digests: BTreeMap<NodeId, String>,
    #[serde(default)]
    pub baseline_collection_digests: BTreeMap<String, String>,
    #[serde(default)]
    pub baseline_variable_digests: BTreeMap<String, String>,
    #[serde(default)]
    pub baseline_style_digests: BTreeMap<String, String>,
    /// How much the text beside this data could say when it was written, up to [`TEXT_LEVEL`].
    #[serde(default)]
    pub text_level: u32,
}

/// The level of the texts that this version writes.
pub const TEXT_LEVEL: u32 = 14;

impl PreservedFigData {
    pub fn has_wire_node(&self, guid: WireGuid) -> bool {
        self.wire_store.has_node(guid)
    }

    pub fn wire_node_count(&self) -> usize {
        self.wire_store.node_count()
    }

    pub fn has_blob(&self, idx: u32) -> bool {
        self.wire_store.has_blob(idx) || self.extra_blobs.contains_key(&idx)
    }

    pub fn blob_count(&self) -> usize {
        self.wire_store.blob_count().saturating_add(
            self.extra_blobs
                .keys()
                .filter(|&&idx| !self.wire_store.has_blob(idx))
                .count(),
        )
    }

    pub fn has_any_wire_records(&self) -> bool {
        !self.wire_store.node_slices.is_empty()
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        const BTREE_FIRST_LEAF_BYTES: usize = 640;
        const BTREE_SET_FIRST_LEAF_BYTES: usize = 320;
        let btree_base = |is_empty: bool| if is_empty { 0 } else { BTREE_FIRST_LEAF_BYTES };
        let btree_set_base = |is_empty: bool| {
            if is_empty {
                0
            } else {
                BTREE_SET_FIRST_LEAF_BYTES
            }
        };

        let mut total = self
            .schema_blob
            .capacity()
            .saturating_add(self.wire_store.estimated_heap_bytes());

        total = total.saturating_add(btree_base(self.node_unmodeled_fields.is_empty()));
        for fields in self.node_unmodeled_fields.values() {
            total = total
                .saturating_add(btree_base(fields.is_empty()))
                .saturating_add(64);
            for (k, v) in fields {
                total = total
                    .saturating_add(k.capacity())
                    .saturating_add(96)
                    .saturating_add(v.estimated_heap_bytes());
            }
        }

        total = total.saturating_add(btree_base(self.node_field_presence.is_empty()));
        for mask in self.node_field_presence.values() {
            total = total
                .saturating_add(64)
                .saturating_add(btree_set_base(mask.present_fields.is_empty()))
                .saturating_add(btree_set_base(mask.omitted_fields.is_empty()));
            for field in &mask.present_fields {
                total = total.saturating_add(field.capacity()).saturating_add(48);
            }
            for field in &mask.omitted_fields {
                total = total.saturating_add(field.capacity()).saturating_add(48);
            }
        }

        total = total.saturating_add(btree_base(self.derived_text.is_empty()));
        for data in self.derived_text.values() {
            total = total
                .saturating_add(128)
                .saturating_add(data.estimated_heap_bytes());
        }

        total = total.saturating_add(btree_base(self.derived_symbol_text.is_empty()));
        for (key, data) in &self.derived_symbol_text {
            total = total
                .saturating_add(key.capacity())
                .saturating_add(96)
                .saturating_add(data.estimated_heap_bytes());
        }

        total = total
            .saturating_add(btree_base(self.saved_geometry.is_empty()))
            .saturating_add(self.saved_geometry.len().saturating_mul(64));

        total = total.saturating_add(btree_base(self.extra_blobs.is_empty()));
        for blob in self.extra_blobs.values() {
            total = total
                .saturating_add(blob.sha256.capacity())
                .saturating_add(blob.bytes_b64.capacity())
                .saturating_add(64);
        }

        total = total.saturating_add(btree_base(self.resource_guids.is_empty()));
        for key in self.resource_guids.keys() {
            total = total.saturating_add(key.capacity()).saturating_add(48);
        }

        total = total.saturating_add(btree_base(self.mode_order.is_empty()));
        for (k, modes) in &self.mode_order {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(64)
                .saturating_add(
                    modes
                        .capacity()
                        .saturating_mul(std::mem::size_of::<String>()),
                );
            for mode in modes {
                total = total.saturating_add(mode.capacity()).saturating_add(32);
            }
        }

        total = total.saturating_add(btree_base(self.plugin_data.is_empty()));
        for records in self.plugin_data.values() {
            total = total.saturating_add(48).saturating_add(
                records
                    .capacity()
                    .saturating_mul(std::mem::size_of::<PluginDataRecord>()),
            );
            for rec in records {
                total = total
                    .saturating_add(rec.plugin_id.capacity())
                    .saturating_add(rec.key.capacity())
                    .saturating_add(rec.value.capacity())
                    .saturating_add(72);
            }
        }

        total = total.saturating_add(btree_base(self.shared_plugin_data.is_empty()));
        for namespaces in self.shared_plugin_data.values() {
            total = total
                .saturating_add(btree_base(namespaces.is_empty()))
                .saturating_add(64);
            for (ns, entries) in namespaces {
                total = total
                    .saturating_add(ns.capacity())
                    .saturating_add(64)
                    .saturating_add(estimate_string_map_bytes(entries));
            }
        }

        total = total.saturating_add(estimate_string_map_bytes(&self.preserved_videos));
        total = total.saturating_add(estimate_string_map_bytes(&self.asset_wire_to_sha256));
        total = total.saturating_add(estimate_string_map_bytes(&self.image_thumbnails));

        total = total.saturating_add(btree_base(self.source_to_wire.is_empty()));
        for key in self.source_to_wire.keys() {
            total = total.saturating_add(key.capacity()).saturating_add(48);
        }

        total = total.saturating_add(btree_base(self.baseline_node_digests.is_empty()));
        for (k, v) in &self.baseline_node_digests {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(v.capacity())
                .saturating_add(64);
        }

        total = total.saturating_add(estimate_string_map_bytes(&self.baseline_collection_digests));
        total = total.saturating_add(estimate_string_map_bytes(&self.baseline_variable_digests));
        total = total.saturating_add(estimate_string_map_bytes(&self.baseline_style_digests));

        total
    }

    pub fn lookup_derived_symbol_text(
        &self,
        doc: &AkDesignDocument,
        occ_id: &OccurrenceId,
        invalidated: &BTreeSet<NodeId>,
    ) -> Option<&DerivedSymbolText> {
        struct RawSeg<'a> {
            raw_idx: usize,
            node_opt: Option<&'a NodeRecord>,
            guid_opt: Option<WireGuid>,
            invalidated: bool,
        }
        if self.derived_symbol_text.is_empty() {
            return None;
        }
        if invalidated.contains(&NodeId::new(occ_id.as_str())) {
            return None;
        }
        let segs: Vec<&str> = occ_id.as_str().split('/').collect();
        if segs.len() < 2 {
            return None;
        }
        let raw: Vec<RawSeg<'_>> = segs
            .iter()
            .enumerate()
            .map(|(raw_idx, &seg)| {
                let base = seg.split_once('#').map_or(seg, |(b, _)| b);
                let nid = NodeId::new(base);
                let node_opt = doc.nodes.get(&nid);
                let is_invalidated = invalidated.contains(&nid)
                    || (seg != base && invalidated.contains(&NodeId::new(seg)))
                    || node_opt
                        .and_then(|n| n.source_id.as_ref())
                        .is_some_and(|src| invalidated.contains(&NodeId::new(src.as_str())));
                let guid_opt = node_opt
                    .and_then(|n| n.wire_guid)
                    .or_else(|| self.source_to_wire.get(&nid).copied())
                    .or_else(|| {
                        let (s, l) = base.split_once(':')?;
                        Some(WireGuid::new(
                            s.parse::<u32>().ok()?,
                            l.parse::<u32>().ok()?,
                        ))
                    });
                RawSeg {
                    raw_idx,
                    node_opt,
                    guid_opt,
                    invalidated: is_invalidated,
                }
            })
            .collect();

        // Figma derivedSymbolData.guidPath lists only Instance ancestors plus the leaf node.
        let last_idx = raw.len() - 1;
        let filtered: Vec<&RawSeg<'_>> = raw
            .iter()
            .filter(|seg| {
                seg.raw_idx == last_idx
                    || seg.node_opt.is_some_and(|n| n.kind == NodeKind::Instance)
            })
            .collect();
        if filtered.len() < 2 {
            return None;
        }

        let mut key = String::new();
        for start in 0..filtered.len() - 1 {
            let raw_start = filtered[start].raw_idx;
            if raw[raw_start..].iter().any(|seg| seg.invalidated) {
                continue;
            }
            let slice = &filtered[start..];
            if slice.iter().any(|seg| seg.guid_opt.is_none()) {
                continue;
            }
            key.clear();
            for (idx, guid) in slice.iter().filter_map(|seg| seg.guid_opt).enumerate() {
                if idx > 0 {
                    key.push('/');
                }
                let _ = write!(&mut key, "{guid}");
            }
            if let Some(dt) = self.derived_symbol_text.get(&key) {
                return Some(dt);
            }
        }
        None
    }
}

fn estimate_string_map_bytes(map: &BTreeMap<String, String>) -> usize {
    const BTREE_FIRST_LEAF_BYTES: usize = 640;
    if map.is_empty() {
        return 0;
    }
    let mut total: usize = BTREE_FIRST_LEAF_BYTES;
    for (k, v) in map {
        total = total
            .saturating_add(k.capacity())
            .saturating_add(v.capacity())
            .saturating_add(96);
    }
    total
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LegacyDerivedTextEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_json: Option<PropertyValue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub glyphs: Vec<DerivedTextGlyph>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub glyph_blobs: Vec<u32>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        with = "crate::ir::wire_types::bytes_b64"
    )]
    pub raw_kiwi_bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LegacyPreservedEnvelope {
    #[serde(default, with = "crate::ir::wire_types::bytes_b64")]
    pub schema_blob: Vec<u8>,
    #[serde(default)]
    pub container_version: u32,
    #[serde(default)]
    pub color_profile: DocumentColorProfile,
    #[serde(default)]
    pub wire_store: CompactWireStore,
    #[serde(default, with = "crate::ir::wire_types::wire_guid_map")]
    pub node_unmodeled_fields: BTreeMap<WireGuid, BTreeMap<String, PropertyValue>>,
    #[serde(default, with = "crate::ir::wire_types::wire_guid_map")]
    pub node_field_presence: BTreeMap<WireGuid, FieldPresenceMask>,
    #[serde(default, with = "crate::ir::wire_types::wire_guid_map")]
    pub derived_text: BTreeMap<WireGuid, LegacyDerivedTextEntry>,
    #[serde(default, with = "crate::ir::wire_types::wire_guid_map")]
    pub saved_geometry: BTreeMap<WireGuid, SavedLayoutGeometry>,
    #[serde(default)]
    pub blobs: BTreeMap<u32, RawBlobRef>,
    #[serde(default)]
    pub extra_blobs: BTreeMap<u32, RawBlobRef>,
    #[serde(default)]
    pub resource_guids: BTreeMap<String, WireGuid>,
    #[serde(default)]
    pub mode_order: BTreeMap<String, Vec<String>>,
    #[serde(default, with = "crate::ir::wire_types::wire_guid_map")]
    pub plugin_data: BTreeMap<WireGuid, Vec<PluginDataRecord>>,
    #[serde(default, with = "crate::ir::wire_types::wire_guid_map")]
    pub shared_plugin_data: BTreeMap<WireGuid, BTreeMap<String, BTreeMap<String, String>>>,
    #[serde(default, with = "crate::ir::wire_types::wire_guid_map")]
    pub raw_node_changes: BTreeMap<WireGuid, PropertyValue>,
    #[serde(default)]
    pub preserved_videos: BTreeMap<String, String>,
    #[serde(default)]
    pub asset_wire_to_sha256: BTreeMap<String, String>,
    /// SHA-256 of an image to that of the reduced image the file holds beside it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub image_thumbnails: BTreeMap<String, String>,
    #[serde(default)]
    pub source_to_wire: BTreeMap<NodeId, WireGuid>,
    #[serde(default)]
    pub baseline_node_digests: BTreeMap<NodeId, String>,
    #[serde(default)]
    pub baseline_collection_digests: BTreeMap<String, String>,
    #[serde(default)]
    pub baseline_variable_digests: BTreeMap<String, String>,
    #[serde(default)]
    pub baseline_style_digests: BTreeMap<String, String>,
    #[serde(default)]
    pub text_level: u32,
}

impl LegacyPreservedEnvelope {
    pub fn needs_legacy_upgrade(&self) -> bool {
        if self.wire_store.is_empty()
            && (!self.raw_node_changes.is_empty() || !self.blobs.is_empty())
        {
            return true;
        }
        if self.derived_text.values().any(|e| e.raw_json.is_some()) {
            return true;
        }
        self.node_unmodeled_fields.values().any(|fields| {
            fields.values().any(|val| {
                !matches!(
                    val,
                    PropertyValue::Object(map)
                        if map.len() == 1
                            && matches!(map.get("kiwi_bytes"), Some(PropertyValue::String(_)))
                )
            })
        })
    }
}

// Arc-backed CoW handle sharing preserved wire payloads and their RAII budget guard across clones.
#[derive(Debug, Clone, Default)]
pub struct SharedPreservedFigData {
    inner: Arc<PreservedFigData>,
    budget_guard: ReservationHandle,
    import_diagnostics: ImportDiagnostics,
    module_text_levels: Option<Arc<BTreeMap<String, u32>>>,
}

impl SharedPreservedFigData {
    pub fn new(data: PreservedFigData) -> Self {
        Self {
            inner: Arc::new(data),
            budget_guard: ReservationHandle::empty(),
            import_diagnostics: ImportDiagnostics::default(),
            module_text_levels: None,
        }
    }

    pub fn with_budget_guard(data: PreservedFigData, budget_guard: ReservationHandle) -> Self {
        Self {
            inner: Arc::new(data),
            budget_guard,
            import_diagnostics: ImportDiagnostics::default(),
            module_text_levels: None,
        }
    }

    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        Arc::ptr_eq(&a.inner, &b.inner)
    }

    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.inner)
    }

    pub fn budget_guard(&self) -> &ReservationHandle {
        &self.budget_guard
    }

    pub fn extend_budget_guard(&mut self, other: ReservationHandle) {
        self.budget_guard.extend(other);
    }

    pub fn import_diagnostics(&self) -> &ImportDiagnostics {
        &self.import_diagnostics
    }

    pub fn set_import_diagnostics(&mut self, diagnostics: ImportDiagnostics) {
        self.import_diagnostics = diagnostics;
    }

    /// The level of each module with an older text than [`TEXT_LEVEL`]; `None` if all have the `text_level` of the data.
    ///
    /// Data composed of several envelopes has the lowest of their levels, which is not that of every text.
    pub(crate) fn module_text_levels(&self) -> Option<&BTreeMap<String, u32>> {
        self.module_text_levels.as_deref()
    }

    pub(crate) fn set_module_text_levels(&mut self, levels: BTreeMap<String, u32>) {
        self.module_text_levels = Some(Arc::new(levels));
    }

    pub fn into_inner(self) -> PreservedFigData {
        Arc::unwrap_or_clone(self.inner)
    }

    pub fn into_parts(self) -> (PreservedFigData, ReservationHandle) {
        (Arc::unwrap_or_clone(self.inner), self.budget_guard)
    }
}

impl Deref for SharedPreservedFigData {
    type Target = PreservedFigData;

    fn deref(&self) -> &PreservedFigData {
        &self.inner
    }
}

impl DerefMut for SharedPreservedFigData {
    fn deref_mut(&mut self) -> &mut PreservedFigData {
        Arc::make_mut(&mut self.inner)
    }
}

impl AsRef<PreservedFigData> for SharedPreservedFigData {
    fn as_ref(&self) -> &PreservedFigData {
        &self.inner
    }
}

impl From<PreservedFigData> for SharedPreservedFigData {
    fn from(data: PreservedFigData) -> Self {
        Self::new(data)
    }
}

impl PartialEq for SharedPreservedFigData {
    fn eq(&self, other: &Self) -> bool {
        *self.inner == *other.inner
    }
}

impl PartialEq<PreservedFigData> for SharedPreservedFigData {
    fn eq(&self, other: &PreservedFigData) -> bool {
        *self.inner == *other
    }
}

impl Serialize for SharedPreservedFigData {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.inner.as_ref().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SharedPreservedFigData {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        PreservedFigData::deserialize(deserializer).map(Self::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_derived_symbol_text_skips_intermediate_non_instance_frames_and_invalidates() {
        let mut doc = AkDesignDocument::default();
        let make_node = |id: &str, kind: NodeKind, guid: WireGuid| NodeRecord {
            id: NodeId::new(id),
            kind,
            wire_guid: Some(guid),
            ..NodeRecord::default()
        };
        doc.nodes.insert(
            NodeId::new("artboard"),
            make_node("artboard", NodeKind::Frame, WireGuid::new(1, 1)),
        );
        doc.nodes.insert(
            NodeId::new("inst_outer"),
            make_node("inst_outer", NodeKind::Instance, WireGuid::new(22, 3760)),
        );
        doc.nodes.insert(
            NodeId::new("inst_inner"),
            make_node("inst_inner", NodeKind::Instance, WireGuid::new(16, 219)),
        );
        doc.nodes.insert(
            NodeId::new("wrapper_frame"),
            make_node("wrapper_frame", NodeKind::Frame, WireGuid::new(12, 74)),
        );
        doc.nodes.insert(
            NodeId::new("leaf_text"),
            make_node("leaf_text", NodeKind::Text, WireGuid::new(12, 75)),
        );

        let expected = DerivedSymbolText {
            layout_width: Some(120.0),
            layout_height: Some(20.0),
            truncated_height: None,
            glyphs: Vec::new(),
            truncation_start_index: None,
            transform_offset: None,
            is_blank_layout: false,
        };
        let mut preserved = PreservedFigData::default();
        preserved
            .derived_symbol_text
            .insert("22:3760/16:219/12:75".to_owned(), expected.clone());

        let occ_id = OccurrenceId::new("artboard/inst_outer/inst_inner/wrapper_frame/leaf_text");
        let empty_invalidated = BTreeSet::new();
        assert_eq!(
            preserved.lookup_derived_symbol_text(&doc, &occ_id, &empty_invalidated),
            Some(&expected)
        );

        let mut invalidated_wrapper = BTreeSet::new();
        invalidated_wrapper.insert(NodeId::new("wrapper_frame"));
        assert_eq!(
            preserved.lookup_derived_symbol_text(&doc, &occ_id, &invalidated_wrapper),
            None
        );

        let mut invalidated_artboard = BTreeSet::new();
        invalidated_artboard.insert(NodeId::new("artboard"));
        assert_eq!(
            preserved.lookup_derived_symbol_text(&doc, &occ_id, &invalidated_artboard),
            Some(&expected)
        );
    }

    #[test]
    fn import_diagnostics_survive_clone_and_never_serialize() {
        let data = PreservedFigData {
            container_version: 7,
            ..PreservedFigData::default()
        };
        let plain = SharedPreservedFigData::new(data);
        let mut diagnostics = ImportDiagnostics::default();
        diagnostics.record("SampleCode", "sample message", Some("1:2"));
        let mut annotated = plain.clone();
        annotated.set_import_diagnostics(diagnostics.clone());

        assert_eq!(annotated.clone().import_diagnostics(), &diagnostics);
        assert!(plain.import_diagnostics().is_empty());
        assert_eq!(annotated, plain);
        assert_eq!(
            serde_json::to_vec(&annotated).unwrap(),
            serde_json::to_vec(&plain).unwrap()
        );
    }

    #[test]
    fn derived_symbol_text_heap_counts_emoji_code_points() {
        let base = DerivedSymbolText {
            glyphs: vec![DerivedTextGlyph::default()],
            ..DerivedSymbolText::default()
        };
        let mut with_emoji = base.clone();
        with_emoji.glyphs[0].emoji_code_points = Vec::with_capacity(16);
        let extra = with_emoji.glyphs[0].emoji_code_points.capacity() * std::mem::size_of::<u32>();
        assert_eq!(
            with_emoji.estimated_heap_bytes(),
            base.estimated_heap_bytes() + extra
        );
    }
}
