use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::ir::node::Transform2D;
use crate::ir::{DocumentColorProfile, NodeId, WireGuid};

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
