use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;

use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::ir::node::{NodeKind, NodeRecord};
use crate::ir::paint::ColorRgba;
use crate::ir::property::PropertyValue;
use crate::ir::{NodeId, SourceId, WireGuid, normalize_f32, normalize_f64};

/// Serde helper serializing `Vec<u8>` as compact standard base64 while deserializing BOTH
/// base64 strings and legacy JSON byte arrays (`[u8]`).
pub mod bytes_b64 {
    use std::fmt;

    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde::de::{SeqAccess, Visitor};
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        struct BytesB64Visitor;

        impl<'de> Visitor<'de> for BytesB64Visitor {
            type Value = Vec<u8>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a standard base64 string or a legacy JSON byte array")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                STANDARD.decode(v).map_err(serde::de::Error::custom)
            }

            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                self.visit_str(&v)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::with_capacity(access.size_hint().unwrap_or(0));
                while let Some(byte) = access.next_element::<u8>()? {
                    out.push(byte);
                }
                Ok(out)
            }
        }

        deserializer.deserialize_any(BytesB64Visitor)
    }
}

/// Serde helper encoding `BTreeMap<WireGuid, V>` keys as `"session_id:local_id"` in deterministic order.
pub mod wire_guid_map {
    use std::collections::BTreeMap;
    use std::fmt;
    use std::marker::PhantomData;

    use serde::de::{MapAccess, Visitor};
    use serde::ser::SerializeMap;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use crate::ir::WireGuid;

    pub fn serialize<S: Serializer, V: Serialize>(
        map: &BTreeMap<WireGuid, V>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_map(Some(map.len()))?;
        for (k, v) in map {
            out.serialize_entry(&format!("{}:{}", k.session_id, k.local_id), v)?;
        }
        out.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>, V: Deserialize<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<WireGuid, V>, D::Error> {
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

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub struct WireByteRange {
    pub offset: u32,
    pub len: u32,
}

impl WireByteRange {
    pub const fn new(offset: u32, len: u32) -> Self {
        Self { offset, len }
    }

    pub fn end(self) -> Option<usize> {
        usize::try_from(self.offset)
            .ok()?
            .checked_add(usize::try_from(self.len).ok()?)
    }

    pub fn as_range(self) -> Option<Range<usize>> {
        let start = usize::try_from(self.offset).ok()?;
        let end = self.end()?;
        Some(start..end)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WireNodeSlice {
    /// Exact byte range of the encoded Kiwi `NodeChange` message (including trailing `0` terminator).
    pub range: WireByteRange,
    /// Original global index inside the wire `nodeChanges` array (preserves global order & multi-record sequences).
    pub record_order: u32,
    /// True if `phase == REMOVED` (tombstone record).
    pub is_removed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WireBlobSlice {
    /// Exact byte range of the encoded Kiwi `Blob` message (including trailing `0` terminator).
    pub entry_range: WireByteRange,
    /// Exact byte range of raw payload bytes inside `Blob.bytes` (excluding varuint length prefix).
    pub payload_range: WireByteRange,
}

/// Unified compact binary Kiwi wire preservation store for all `.fig` files regardless of node count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CompactWireStore {
    /// Raw-deflated Kiwi `Message` wire bytes (serialized as base64; `bytes_b64` also accepts legacy `[u8]`).
    #[serde(default, with = "crate::ir::wire_types::bytes_b64")]
    pub message_deflated: Vec<u8>,
    /// Exact uncompressed length of `message_deflated` in bytes.
    #[serde(default)]
    pub message_uncompressed_len: u32,
    /// Lowercase 64-hex SHA-256 of uncompressed Kiwi `Message` bytes (empty iff `message_deflated` is empty).
    #[serde(default)]
    pub data_sha256: String,
    /// Per-WireGuid ordered list of `NodeChange` slices (preserves duplicate GUIDs, `record_order`, `REMOVED` tombstones).
    #[serde(default, with = "crate::ir::wire_types::wire_guid_map")]
    pub node_slices: BTreeMap<WireGuid, Vec<WireNodeSlice>>,
    /// Ordered list of `Blob` slices (index == Kiwi blob index).
    #[serde(default)]
    pub blob_slices: Vec<WireBlobSlice>,
    /// Verbatim byte ranges of top-level non-`nodeChanges`, non-`blobs` `Message` fields.
    #[serde(default)]
    pub header_field_ranges: Vec<WireByteRange>,
}

impl CompactWireStore {
    pub fn is_empty(&self) -> bool {
        self.message_deflated.is_empty()
            && self.node_slices.is_empty()
            && self.blob_slices.is_empty()
            && self.header_field_ranges.is_empty()
    }

    pub fn has_node(&self, guid: WireGuid) -> bool {
        self.node_slices.get(&guid).is_some_and(|v| !v.is_empty())
    }

    pub fn node_count(&self) -> usize {
        self.node_slices.len()
    }

    pub fn has_blob(&self, idx: u32) -> bool {
        usize::try_from(idx).is_ok_and(|i| i < self.blob_slices.len())
    }

    pub fn blob_count(&self) -> usize {
        self.blob_slices.len()
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        const BTREE_FIRST_LEAF_BYTES: usize = 640;
        let mut total = self
            .message_deflated
            .capacity()
            .saturating_add(self.data_sha256.capacity())
            .saturating_add(
                self.blob_slices
                    .capacity()
                    .saturating_mul(std::mem::size_of::<WireBlobSlice>()),
            )
            .saturating_add(
                self.header_field_ranges
                    .capacity()
                    .saturating_mul(std::mem::size_of::<WireByteRange>()),
            );
        if !self.node_slices.is_empty() {
            total = total.saturating_add(BTREE_FIRST_LEAF_BYTES);
            for slices in self.node_slices.values() {
                total = total.saturating_add(48).saturating_add(
                    slices
                        .capacity()
                        .saturating_mul(std::mem::size_of::<WireNodeSlice>()),
                );
            }
        }
        total
    }
}

/// Binary Kiwi wire bytes for an individual unmodeled overlay field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RawWireField {
    #[serde(default, with = "crate::ir::wire_types::bytes_b64")]
    pub kiwi_bytes: Vec<u8>,
}

impl RawWireField {
    pub fn is_empty(&self) -> bool {
        self.kiwi_bytes.is_empty()
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        self.kiwi_bytes.capacity()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct DerivedTextGlyph {
    pub commands_blob: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_x: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_y: Option<f32>,
    #[serde(default)]
    pub rotation: f32,
    #[serde(default)]
    pub font_size: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_character: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DerivedTextData {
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

impl DerivedTextData {
    pub fn is_empty(&self) -> bool {
        self.glyphs.is_empty() && self.glyph_blobs.is_empty() && self.raw_kiwi_bytes.is_empty()
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        self.glyphs
            .capacity()
            .saturating_mul(std::mem::size_of::<DerivedTextGlyph>())
            .saturating_add(
                self.glyph_blobs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(self.raw_kiwi_bytes.capacity())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct FigThumbnailSize {
    #[serde(default)]
    pub width: f64,
    #[serde(default)]
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct FigRenderCoordinates {
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default)]
    pub width: f64,
    #[serde(default)]
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct FigClientMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_color: Option<ColorRgba>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_size: Option<FigThumbnailSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_coordinates: Option<FigRenderCoordinates>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct FigMetaJson {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_meta: Option<FigClientMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default)]
    pub developer_related_links: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exported_at: Option<String>,
}

fn deserialize_optional_metadata<'de, D>(deserializer: D) -> Result<Option<PropertyValue>, D::Error>
where
    D: Deserializer<'de>,
{
    PropertyValue::deserialize(deserializer).map(Some)
}

/// Binary Kiwi bytes (and optional legacy metadata) for unmodeled/pattern/custom paints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct UnknownPaintRaw {
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        with = "crate::ir::wire_types::bytes_b64"
    )]
    pub kiwi_bytes: Vec<u8>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_metadata",
        skip_serializing_if = "Option::is_none"
    )]
    pub metadata: Option<PropertyValue>,
}

impl UnknownPaintRaw {
    pub fn from_kiwi_bytes(kiwi_bytes: Vec<u8>) -> Self {
        Self {
            kiwi_bytes,
            metadata: None,
        }
    }

    pub fn from_metadata(metadata: PropertyValue) -> Self {
        Self {
            kiwi_bytes: Vec::new(),
            metadata: Some(metadata),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.kiwi_bytes.is_empty() && self.metadata.is_none()
    }

    pub fn normalize(&mut self) {
        if let Some(meta) = &mut self.metadata {
            meta.normalize();
        }
    }
}

/// Binary Kiwi bytes (and optional legacy metadata) for exotic effects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct UnknownEffectRaw {
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        with = "crate::ir::wire_types::bytes_b64"
    )]
    pub kiwi_bytes: Vec<u8>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_metadata",
        skip_serializing_if = "Option::is_none"
    )]
    pub metadata: Option<PropertyValue>,
}

impl UnknownEffectRaw {
    pub fn from_kiwi_bytes(kiwi_bytes: Vec<u8>) -> Self {
        Self {
            kiwi_bytes,
            metadata: None,
        }
    }

    pub fn from_metadata(metadata: PropertyValue) -> Self {
        Self {
            kiwi_bytes: Vec::new(),
            metadata: Some(metadata),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.kiwi_bytes.is_empty() && self.metadata.is_none()
    }

    pub fn normalize(&mut self) {
        if let Some(meta) = &mut self.metadata {
            meta.normalize();
        }
    }
}

/// Concrete replacement value for a lint autofix operation.
#[derive(Debug, Clone, PartialEq)]
pub enum FixReplacement {
    String(String),
    Float(f32),
    Bool(bool),
}

impl FixReplacement {
    pub fn normalize(&mut self) {
        if let Self::Float(v) = self {
            *v = normalize_f32(*v);
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_f32(&self) -> Option<f32> {
        match self {
            Self::Float(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

impl Serialize for FixReplacement {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::String(s) => serializer.serialize_str(s),
            Self::Float(v) => {
                if !v.is_finite() {
                    return Err(serde::ser::Error::custom(
                        "non-finite f32 cannot be serialized in FixReplacement",
                    ));
                }
                serializer.serialize_f64(f64::from(normalize_f32(*v)))
            }
            Self::Bool(b) => serializer.serialize_bool(*b),
        }
    }
}

impl<'de> Deserialize<'de> for FixReplacement {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl V {
            fn float<E: de::Error>(v: f64) -> Result<FixReplacement, E> {
                let f = normalize_f32(v as f32);
                (v.is_finite() && f.is_finite())
                    .then_some(FixReplacement::Float(f))
                    .ok_or_else(|| {
                        E::custom("FixReplacement float must be finite and within f32 range")
                    })
            }
        }
        impl<'de> Visitor<'de> for V {
            type Value = FixReplacement;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string, finite f32 number, or boolean")
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(FixReplacement::Bool(v))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(FixReplacement::String(v.to_owned()))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(FixReplacement::String(v))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Self::float(v)
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Self::float(v as f64)
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Self::float(v as f64)
            }
        }
        deserializer.deserialize_any(V)
    }
}

macro_rules! impl_fix_from {
    ($($src:ty => |$v:ident| $body:expr),+ $(,)?) => {
        $(impl From<$src> for FixReplacement {
            fn from($v: $src) -> Self { $body }
        })+
    };
}

impl_fix_from!(
    String => |v| FixReplacement::String(v),
    &str => |v| FixReplacement::String(v.to_owned()),
    f32 => |v| FixReplacement::Float(normalize_f32(v)),
    bool => |v| FixReplacement::Bool(v),
);

fn set_once<T, E: de::Error>(slot: &mut Option<T>, field: &'static str, v: T) -> Result<(), E> {
    if slot.replace(v).is_some() {
        return Err(E::duplicate_field(field));
    }
    Ok(())
}

fn req<T, E: de::Error>(slot: Option<T>, field: &'static str) -> Result<T, E> {
    slot.ok_or_else(|| E::missing_field(field))
}

fn json_f64_step(y: f64) -> Option<f64> {
    let s = serde_json::to_string(&y).ok()?;
    serde_json::from_str::<f64>(&s).ok()
}

pub(crate) fn f32_wire_fixed_point(v: f32) -> f64 {
    if v == 0.0 || !v.is_finite() {
        return f64::from(v);
    }
    let y0 = f64::from(v);
    let mut y = y0;
    for _ in 0..4 {
        let Some(next) = json_f64_step(y) else {
            return y;
        };
        if next.to_bits() == y.to_bits() {
            return y;
        }
        y = next;
    }
    // Rare 2-cycle under non-roundtrip serde_json parser (e.g. f32::MAX): pick nearest
    // f64 fixed point that still casts back to the exact same f32.
    let base_bits = y0.to_bits();
    for delta in 1u64..=64 {
        for cand_bits in [base_bits.wrapping_sub(delta), base_bits.wrapping_add(delta)] {
            let cand = f64::from_bits(cand_bits);
            if cand.is_finite()
                && (cand as f32).to_bits() == v.to_bits()
                && json_f64_step(cand).is_some_and(|next| next.to_bits() == cand_bits)
            {
                return cand;
            }
        }
    }
    y
}

struct StrictF32(f32);

impl<'de> Deserialize<'de> for StrictF32 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StrictF32;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a finite lossless f32 number")
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                if !v.is_finite() {
                    return Err(E::custom("non-finite f32"));
                }
                let f = v as f32;
                let candidate = if f.is_finite() {
                    f
                } else if v > 0.0 && v.to_bits() == f32_wire_fixed_point(f32::MAX).to_bits() {
                    f32::MAX
                } else if v < 0.0 && v.to_bits() == f32_wire_fixed_point(f32::MIN).to_bits() {
                    f32::MIN
                } else {
                    return Err(E::custom("f32 out of range"));
                };
                if v.to_bits() == f32_wire_fixed_point(candidate).to_bits() {
                    Ok(StrictF32(candidate))
                } else {
                    Err(E::custom("f64 loses precision as f32"))
                }
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                let f = v as f32;
                (f.is_finite() && (f as i128) == i128::from(v) && f64::from(f) == (v as f64))
                    .then_some(StrictF32(f))
                    .ok_or_else(|| E::custom("i64 loses precision as f32"))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                let f = v as f32;
                (f.is_finite() && (f as u128) == u128::from(v) && f64::from(f) == (v as f64))
                    .then_some(StrictF32(f))
                    .ok_or_else(|| E::custom("u64 loses precision as f32"))
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct WidenedSortedColor(ColorRgba);

impl Serialize for WidenedSortedColor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("ColorRgba", 4)?;
        s.serialize_field("a", &f32_wire_fixed_point(self.0.a))?;
        s.serialize_field("b", &f32_wire_fixed_point(self.0.b))?;
        s.serialize_field("g", &f32_wire_fixed_point(self.0.g))?;
        s.serialize_field("r", &f32_wire_fixed_point(self.0.r))?;
        s.end()
    }
}

impl<'de> Deserialize<'de> for WidenedSortedColor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WidenedSortedColor;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a ColorRgba JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let (mut r, mut g, mut b, mut a) = (None, None, None, None);
                while let Some(k) = map.next_key::<String>()? {
                    match k.as_str() {
                        "r" => set_once(&mut r, "r", map.next_value::<StrictF32>()?.0)?,
                        "g" => set_once(&mut g, "g", map.next_value::<StrictF32>()?.0)?,
                        "b" => set_once(&mut b, "b", map.next_value::<StrictF32>()?.0)?,
                        "a" => set_once(&mut a, "a", map.next_value::<StrictF32>()?.0)?,
                        other => {
                            return Err(de::Error::unknown_field(other, &["a", "b", "g", "r"]));
                        }
                    }
                }
                Ok(WidenedSortedColor(ColorRgba {
                    r: req(r, "r")?,
                    g: req(g, "g")?,
                    b: req(b, "b")?,
                    a: req(a, "a")?,
                }))
            }
        }
        deserializer.deserialize_map(V)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodeSummary {
    pub id: String,
    pub source_id: Option<String>,
    pub kind: NodeKind,
    pub is_artboard: bool,
    pub name: String,
    pub parent: Option<String>,
    pub width: f32,
    pub height: f32,
}

impl NodeSummary {
    pub fn from_node(node: &NodeRecord) -> Self {
        Self {
            id: node.id.as_str().to_owned(),
            source_id: node.source_id.as_ref().map(|s| s.as_str().to_owned()),
            kind: node.kind,
            is_artboard: node.is_artboard,
            name: node.name.clone(),
            parent: node.parent.as_ref().map(|p| p.as_str().to_owned()),
            width: normalize_f32(node.width),
            height: normalize_f32(node.height),
        }
    }

    pub fn normalize(&mut self) {
        self.width = normalize_f32(self.width);
        self.height = normalize_f32(self.height);
    }
}

impl Serialize for NodeSummary {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("NodeSummary", 8)?;
        s.serialize_field("height", &f32_wire_fixed_point(self.height))?;
        s.serialize_field("id", &self.id)?;
        s.serialize_field("is_artboard", &self.is_artboard)?;
        s.serialize_field("kind", &self.kind)?;
        s.serialize_field("name", &self.name)?;
        s.serialize_field("parent", &self.parent)?;
        s.serialize_field("source_id", &self.source_id)?;
        s.serialize_field("width", &f32_wire_fixed_point(self.width))?;
        s.end()
    }
}

impl<'de> Deserialize<'de> for NodeSummary {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        const FIELDS: &[&str] = &[
            "height",
            "id",
            "is_artboard",
            "kind",
            "name",
            "parent",
            "source_id",
            "width",
        ];
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = NodeSummary;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a NodeSummary JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let (mut id, mut source_id, mut kind, mut artboard) = (None, None, None, None);
                let (mut name, mut parent, mut w, mut h) = (None, None, None, None);
                while let Some(k) = map.next_key::<String>()? {
                    match k.as_str() {
                        "id" => set_once(&mut id, "id", map.next_value()?)?,
                        "source_id" => set_once(&mut source_id, "source_id", map.next_value()?)?,
                        "kind" => set_once(&mut kind, "kind", map.next_value()?)?,
                        "is_artboard" => set_once(&mut artboard, "is_artboard", map.next_value()?)?,
                        "name" => set_once(&mut name, "name", map.next_value()?)?,
                        "parent" => set_once(&mut parent, "parent", map.next_value()?)?,
                        "width" => set_once(&mut w, "width", map.next_value::<StrictF32>()?.0)?,
                        "height" => set_once(&mut h, "height", map.next_value::<StrictF32>()?.0)?,
                        other => return Err(de::Error::unknown_field(other, FIELDS)),
                    }
                }
                Ok(NodeSummary {
                    id: req(id, "id")?,
                    source_id: req(source_id, "source_id")?,
                    kind: req(kind, "kind")?,
                    is_artboard: req(artboard, "is_artboard")?,
                    name: req(name, "name")?,
                    parent: req(parent, "parent")?,
                    width: req(w, "width")?,
                    height: req(h, "height")?,
                })
            }
        }
        deserializer.deserialize_map(V)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PageSummary {
    pub id: String,
    pub name: String,
    pub background: Option<ColorRgba>,
    pub root_children: Vec<String>,
}

impl PageSummary {
    pub fn normalize(&mut self) {
        if let Some(bg) = &mut self.background {
            bg.normalize();
        }
    }
}

impl Serialize for PageSummary {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("PageSummary", 4)?;
        s.serialize_field("background", &self.background.map(WidenedSortedColor))?;
        s.serialize_field("id", &self.id)?;
        s.serialize_field("name", &self.name)?;
        s.serialize_field("root_children", &self.root_children)?;
        s.end()
    }
}

impl<'de> Deserialize<'de> for PageSummary {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        const FIELDS: &[&str] = &["background", "id", "name", "root_children"];
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = PageSummary;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a PageSummary JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let (mut id, mut name, mut bg, mut kids) = (None, None, None, None);
                while let Some(k) = map.next_key::<String>()? {
                    match k.as_str() {
                        "id" => set_once(&mut id, "id", map.next_value()?)?,
                        "name" => set_once(&mut name, "name", map.next_value()?)?,
                        "background" => {
                            let c = map.next_value::<Option<WidenedSortedColor>>()?.map(|c| c.0);
                            set_once(&mut bg, "background", c)?;
                        }
                        "root_children" => set_once(&mut kids, "root_children", map.next_value()?)?,
                        other => return Err(de::Error::unknown_field(other, FIELDS)),
                    }
                }
                Ok(PageSummary {
                    id: req(id, "id")?,
                    name: req(name, "name")?,
                    background: req(bg, "background")?,
                    root_children: req(kids, "root_children")?,
                })
            }
        }
        deserializer.deserialize_map(V)
    }
}

/// Typed value representation for VCS semantic diff and 3-way merge conflict records.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(untagged)]
pub enum DiffValue {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    String(String),
    NodeSummary(Box<NodeSummary>),
    PageSummary(Box<PageSummary>),
    Property(PropertyValue),
}

impl DiffValue {
    pub fn from_serializable<T: Serialize + ?Sized>(value: &T) -> Self {
        let mut prop = serde_json::to_string(value)
            .and_then(|s| serde_json::from_str::<PropertyValue>(&s))
            .unwrap_or(PropertyValue::Null);
        prop.normalize();
        Self::from(prop)
    }

    pub fn normalize(&mut self) {
        match self {
            Self::Float(v) => *v = normalize_f64(*v),
            Self::NodeSummary(node) => node.normalize(),
            Self::PageSummary(page) => page.normalize(),
            Self::Property(prop) => prop.normalize(),
            Self::Null | Self::Bool(_) | Self::Int(_) | Self::Uint(_) | Self::String(_) => {}
        }
    }

    pub fn to_compact_string(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "null".to_owned())
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            Self::Property(prop) => prop.as_str(),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            Self::Property(prop) => prop.as_bool(),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(i) => Some(*i),
            Self::Uint(u) => i64::try_from(*u).ok(),
            Self::Property(prop) => prop.as_i64(),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Uint(u) => Some(*u),
            Self::Int(i) => u64::try_from(*i).ok(),
            Self::Property(prop) => prop.as_u64(),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(f) => Some(*f),
            Self::Int(i) => Some(*i as f64),
            Self::Uint(u) => Some(*u as f64),
            Self::Property(prop) => prop.as_f64(),
            _ => None,
        }
    }
}

impl fmt::Display for DiffValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_compact_string())
    }
}

impl From<PropertyValue> for DiffValue {
    fn from(v: PropertyValue) -> Self {
        match v {
            PropertyValue::Null => Self::Null,
            PropertyValue::Bool(b) => Self::Bool(b),
            PropertyValue::Int(i) => Self::Int(i),
            PropertyValue::Uint(u) => match i64::try_from(u) {
                Ok(i) => Self::Int(i),
                Err(_) => Self::Uint(u),
            },
            PropertyValue::Float(f) => Self::Float(normalize_f64(f)),
            PropertyValue::String(s) => Self::String(s),
            other @ (PropertyValue::Array(_) | PropertyValue::Object(_)) => Self::Property(other),
        }
    }
}

macro_rules! impl_diff_from {
    ($($src:ty => |$v:ident| $body:expr),+ $(,)?) => {
        $(impl From<$src> for DiffValue {
            fn from($v: $src) -> Self { $body }
        })+
    };
}

impl_diff_from!(
    NodeSummary => |v| DiffValue::NodeSummary(Box::new(v)),
    PageSummary => |v| DiffValue::PageSummary(Box::new(v)),
    bool => |v| DiffValue::Bool(v),
    i64 => |v| DiffValue::Int(v),
    u64 => |v| DiffValue::Uint(v),
    f64 => |v| DiffValue::Float(normalize_f64(v)),
    f32 => |v| DiffValue::Float(normalize_f64(f64::from(v))),
    String => |v| DiffValue::String(v),
    &str => |v| DiffValue::String(v.to_owned()),
    &NodeId => |v| DiffValue::String(v.as_str().to_owned()),
    &SourceId => |v| DiffValue::String(v.as_str().to_owned()),
);
