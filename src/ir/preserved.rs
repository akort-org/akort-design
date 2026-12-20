use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::ir::node::Transform2D;
use crate::ir::{DocumentColorProfile, NodeId, WireGuid};
use crate::limits::ReservationHandle;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FieldPresenceMask {
    pub present_fields: BTreeSet<String>,
    pub omitted_fields: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DerivedTextSnapshot {
    pub raw_json: serde_json::Value,
    pub glyph_blobs: Vec<u32>,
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

// PreservedFigData is opaque wire-preserved data and MUST NOT be normalized.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PreservedFigData {
    #[serde(default)]
    pub schema_blob: Vec<u8>,
    #[serde(default)]
    pub container_version: u32,
    #[serde(default)]
    pub color_profile: DocumentColorProfile,
    #[serde(default, with = "wire_guid_map")]
    pub node_unmodeled_fields: BTreeMap<WireGuid, BTreeMap<String, serde_json::Value>>,
    #[serde(default, with = "wire_guid_map")]
    pub node_field_presence: BTreeMap<WireGuid, FieldPresenceMask>,
    #[serde(default, with = "wire_guid_map")]
    pub derived_text: BTreeMap<WireGuid, DerivedTextSnapshot>,
    #[serde(default, with = "wire_guid_map")]
    pub saved_geometry: BTreeMap<WireGuid, SavedLayoutGeometry>,
    #[serde(default)]
    pub blobs: BTreeMap<u32, RawBlobRef>,
    #[serde(default)]
    pub resource_guids: BTreeMap<String, WireGuid>,
    #[serde(default)]
    pub mode_order: BTreeMap<String, Vec<String>>,
    #[serde(default, with = "wire_guid_map")]
    pub plugin_data: BTreeMap<WireGuid, Vec<PluginDataRecord>>,
    #[serde(default, with = "wire_guid_map")]
    pub shared_plugin_data: BTreeMap<WireGuid, BTreeMap<String, BTreeMap<String, String>>>,
    #[serde(default, with = "wire_guid_map")]
    pub raw_node_changes: BTreeMap<WireGuid, serde_json::Value>,
    #[serde(default)]
    pub preserved_videos: BTreeMap<String, String>,
    #[serde(default)]
    pub asset_wire_to_sha256: BTreeMap<String, String>,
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
}

impl PreservedFigData {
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

        let mut total = self.schema_blob.capacity();

        total = total.saturating_add(btree_base(self.node_unmodeled_fields.is_empty()));
        for fields in self.node_unmodeled_fields.values() {
            total = total
                .saturating_add(btree_base(fields.is_empty()))
                .saturating_add(64);
            for (k, v) in fields {
                total = total
                    .saturating_add(k.capacity())
                    .saturating_add(96)
                    .saturating_add(estimate_json_value_bytes(v));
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
        for snapshot in self.derived_text.values() {
            total = total
                .saturating_add(64)
                .saturating_add(estimate_json_value_bytes(&snapshot.raw_json))
                .saturating_add(
                    snapshot
                        .glyph_blobs
                        .capacity()
                        .saturating_mul(std::mem::size_of::<u32>()),
                );
        }

        total = total
            .saturating_add(btree_base(self.saved_geometry.is_empty()))
            .saturating_add(self.saved_geometry.len().saturating_mul(64));

        total = total.saturating_add(btree_base(self.blobs.is_empty()));
        for blob in self.blobs.values() {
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

        total = total.saturating_add(btree_base(self.raw_node_changes.is_empty()));
        for value in self.raw_node_changes.values() {
            total = total
                .saturating_add(64)
                .saturating_add(estimate_json_value_bytes(value));
        }

        total = total.saturating_add(estimate_string_map_bytes(&self.preserved_videos));
        total = total.saturating_add(estimate_string_map_bytes(&self.asset_wire_to_sha256));

        total = total.saturating_add(btree_base(self.source_to_wire.is_empty()));
        for key in self.source_to_wire.keys() {
            total = total.saturating_add(key.as_str().len()).saturating_add(48);
        }

        total = total.saturating_add(btree_base(self.baseline_node_digests.is_empty()));

        for (k, v) in &self.baseline_node_digests {
            total = total
                .saturating_add(k.as_str().len())
                .saturating_add(v.capacity())
                .saturating_add(64);
        }

        total = total.saturating_add(estimate_string_map_bytes(&self.baseline_collection_digests));
        total = total.saturating_add(estimate_string_map_bytes(&self.baseline_variable_digests));
        total = total.saturating_add(estimate_string_map_bytes(&self.baseline_style_digests));

        total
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

fn estimate_json_value_bytes(value: &serde_json::Value) -> usize {
    const BTREE_FIRST_LEAF_BYTES: usize = 640;
    match value {
        serde_json::Value::Null | serde_json::Value::Bool(_) => 16,
        serde_json::Value::Number(_) => 24,
        serde_json::Value::String(s) => s.capacity().saturating_add(32),
        serde_json::Value::Array(items) => {
            let mut total = items
                .capacity()
                .saturating_mul(std::mem::size_of::<serde_json::Value>())
                .saturating_add(32);
            for item in items {
                total = total.saturating_add(estimate_json_value_bytes(item));
            }
            total
        }
        serde_json::Value::Object(map) => {
            let base = if map.is_empty() {
                32
            } else {
                BTREE_FIRST_LEAF_BYTES
            };
            let mut total = map.len().saturating_mul(96).saturating_add(base);
            for (k, v) in map {
                total = total
                    .saturating_add(k.capacity())
                    .saturating_add(estimate_json_value_bytes(v));
            }
            total
        }
    }
}

// Arc-backed CoW handle sharing preserved wire payloads and their RAII budget guard across clones.
#[derive(Debug, Clone, Default)]
pub struct SharedPreservedFigData {
    inner: Arc<PreservedFigData>,
    budget_guard: ReservationHandle,
}

impl SharedPreservedFigData {
    pub fn new(data: PreservedFigData) -> Self {
        Self {
            inner: Arc::new(data),
            budget_guard: ReservationHandle::empty(),
        }
    }

    pub fn with_budget_guard(data: PreservedFigData, budget_guard: ReservationHandle) -> Self {
        Self {
            inner: Arc::new(data),
            budget_guard,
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

// JSON requires string map keys; encode WireGuid keys as "session_id:local_id" in BTreeMap order.
mod wire_guid_map {
    use std::collections::BTreeMap;
    use std::fmt;
    use std::marker::PhantomData;

    use serde::de::{MapAccess, Visitor};
    use serde::ser::SerializeMap;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use crate::ir::WireGuid;

    pub fn serialize<S, V>(map: &BTreeMap<WireGuid, V>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        V: Serialize,
    {
        let mut out = serializer.serialize_map(Some(map.len()))?;
        for (k, v) in map {
            out.serialize_entry(&format!("{}:{}", k.session_id, k.local_id), v)?;
        }
        out.end()
    }

    pub fn deserialize<'de, D, V>(deserializer: D) -> Result<BTreeMap<WireGuid, V>, D::Error>
    where
        D: Deserializer<'de>,
        V: Deserialize<'de>,
    {
        struct WireGuidMapVisitor<V>(PhantomData<V>);

        impl<'de, V: Deserialize<'de>> Visitor<'de> for WireGuidMapVisitor<V> {
            type Value = BTreeMap<WireGuid, V>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map keyed by \"session_id:local_id\"")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut out = BTreeMap::new();
                while let Some((k, v)) = access.next_entry::<String, V>()? {
                    let (s, l) = k.split_once(':').ok_or_else(|| {
                        serde::de::Error::custom(format!("invalid WireGuid map key `{k}`"))
                    })?;
                    let session_id = s.parse::<u32>().map_err(serde::de::Error::custom)?;
                    let local_id = l.parse::<u32>().map_err(serde::de::Error::custom)?;
                    out.insert(
                        WireGuid {
                            session_id,
                            local_id,
                        },
                        v,
                    );
                }
                Ok(out)
            }
        }

        deserializer.deserialize_map(WireGuidMapVisitor(PhantomData))
    }
}
