use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use cosmic_text::skrifa::{
    FontRef, GlyphId, MetadataProvider, Tag,
    instance::Size as SkrifaSize,
    outline::{DrawSettings, OutlinePen},
};
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    DerivedSymbolText, DerivedTextData, DerivedTextGlyph, FontFaceData, FontSpec, LineHeight,
    PluginDataRecord, PreservedFigData, SavedLayoutGeometry, ShapedGlyphRun, ShapedText, TextData,
    WireBlobSlice, WireGuid, normalize_f32,
};
use crate::kiwi::schema_table::{
    KiwiFieldType, KiwiSchema, KiwiValue, decode_field_exact_with_limits,
    encode_message_with_budget,
};
use crate::kiwi::stream::{WireMessageSplicer, WireStoreReader};
use crate::kiwi::wire::reserve_additional;
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::text::font_name_to_kiwi;
use super::utf::{
    extract_plugin_and_shared_data, guid_from_kiwi, matrix_from_kiwi, sha256_hex,
    utf8_offset_to_utf16, vector_from_kiwi, vector_to_kiwi,
};
use super::{INVALIDATED_STALE_UNMODELED_FIELDS, MODELED_NODE_CHANGE_FIELDS};

fn codec(msg: impl Into<String>) -> DesignError {
    DesignError::Codec(msg.into())
}

fn limit_err(limit: &'static str, actual: u64, max: u64) -> DesignError {
    DesignError::LimitExceeded { limit, actual, max }
}

fn to_blob_u32(idx: usize) -> DesignResult<u32> {
    u32::try_from(idx).map_err(|_| codec("blob index exceeds u32::MAX"))
}

fn kv_map<const N: usize>(entries: [(&str, KiwiValue); N]) -> BTreeMap<String, KiwiValue> {
    entries
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
}

pub(super) fn push_budgeted_vec<T>(
    vec: &mut Vec<T>,
    value: T,
    b: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    let ovf = || limit_err("MAX_PEAK_REQUEST_BYTES", u64::MAX, b.limit_bytes() as u64);
    let old = vec.capacity();
    if vec.len() == old {
        let next = if old == 0 {
            4
        } else {
            old.checked_mul(2).ok_or_else(ovf)?
        };
        let elem = std::mem::size_of::<T>();
        let delta = (next - old).checked_mul(elem).ok_or_else(ovf)?;
        reserve_additional(b, res, delta)?;
        vec.reserve_exact(next - vec.len());
        if vec.capacity() > next {
            let extra = (vec.capacity() - next).checked_mul(elem).ok_or_else(ovf)?;
            reserve_additional(b, res, extra)?;
        }
    }
    vec.push(value);
    Ok(())
}

fn alloc_str(s: &str, b: &RequestMemoryBudget, r: &mut MemoryReservation) -> DesignResult<String> {
    reserve_additional(b, r, s.len())?;
    let mut out = String::with_capacity(s.len());
    out.push_str(s);
    if out.capacity() > s.len() {
        reserve_additional(b, r, out.capacity() - s.len())?;
    }
    Ok(out)
}

pub(super) fn push_budgeted_rule(
    vec: &mut Vec<String>,
    rule: &str,
    b: &RequestMemoryBudget,
    r: &mut MemoryReservation,
) -> DesignResult<()> {
    let owned = alloc_str(rule, b, r)?;
    push_budgeted_vec(vec, owned, b, r)
}

pub(super) fn push_budgeted_string_pair(
    vec: &mut Vec<(String, u32)>,
    rule: &str,
    bidx: u32,
    b: &RequestMemoryBudget,
    r: &mut MemoryReservation,
) -> DesignResult<()> {
    let owned = alloc_str(rule, b, r)?;
    push_budgeted_vec(vec, (owned, bidx), b, r)
}

fn decode_base64_budgeted(
    b64: &str,
    budget: &RequestMemoryBudget,
    idx: u32,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let est = (b64.len() / 4).saturating_mul(3).saturating_add(3);
    let mut res = budget.try_reserve(est)?;
    let bytes = BASE64_STANDARD
        .decode(b64)
        .map_err(|e| codec(format!("invalid preserved extra blob {idx} base64: {e}")))?;
    if bytes.capacity() > est {
        reserve_additional(budget, &mut res, bytes.capacity() - est)?;
    } else {
        res.resize(bytes.capacity())?;
    }
    Ok((bytes, res))
}

pub(crate) fn resolve_preserved_blob_payload<'a>(
    reader: Option<&'a WireStoreReader>,
    preserved: &'a PreservedFigData,
    idx: u32,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(Cow<'a, [u8]>, MemoryReservation)>> {
    if let Some(r) = reader
        && let Some(bytes) = r.blob_payload(&preserved.wire_store, idx)?
    {
        return Ok(Some((Cow::Borrowed(bytes), budget.try_reserve(0)?)));
    }
    let Some(raw_ref) = preserved.extra_blobs.get(&idx) else {
        return Ok(None);
    };
    let (bytes, res) = decode_base64_budgeted(&raw_ref.bytes_b64, budget, idx)?;
    Ok(Some((Cow::Owned(bytes), res)))
}

fn extract_derived_glyphs_and_truncation(
    dt_val: &KiwiValue,
    collect_blobs: bool,
    budget: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<(Vec<DerivedTextGlyph>, Vec<u32>, Option<u32>)> {
    let (mut glyphs, mut glyph_blobs, mut seen) = (Vec::new(), Vec::new(), BTreeSet::new());
    let glyph_arr = dt_val.field("glyphs").and_then(KiwiValue::as_array);
    for g in glyph_arr.unwrap_or_default() {
        let Some(commands_blob) = g.field("commandsBlob").and_then(KiwiValue::as_u32) else {
            continue;
        };
        if collect_blobs && seen.insert(commands_blob) {
            push_budgeted_vec(&mut glyph_blobs, commands_blob, budget, res)?;
        }
        let pos = g.field("position");
        let f32_f = |k| g.field(k).and_then(KiwiValue::as_f32).unwrap_or(0.0);
        let glyph = DerivedTextGlyph {
            commands_blob,
            position_x: pos.and_then(|p| p.field("x")).and_then(KiwiValue::as_f32),
            position_y: pos.and_then(|p| p.field("y")).and_then(KiwiValue::as_f32),
            rotation: f32_f("rotation"),
            font_size: f32_f("fontSize"),
            first_character: g.field("firstCharacter").and_then(KiwiValue::as_u32),
        };
        push_budgeted_vec(&mut glyphs, glyph, budget, res)?;
    }
    let truncation_start_index = match dt_val.field("truncationStartIndex") {
        Some(KiwiValue::Int(v)) => u32::try_from(*v).ok(),
        Some(KiwiValue::Uint(v)) => Some(*v),
        Some(KiwiValue::Int64(v)) => u32::try_from(*v).ok(),
        Some(KiwiValue::Uint64(v)) => u32::try_from(*v).ok(),
        Some(KiwiValue::Byte(v)) => Some(u32::from(*v)),
        _ => None,
    };
    Ok((glyphs, glyph_blobs, truncation_start_index))
}

pub(super) fn extract_derived_text_data(
    schema: &KiwiSchema,
    dt_val: &KiwiValue,
    budget: &RequestMemoryBudget,
) -> DesignResult<(DerivedTextData, MemoryReservation)> {
    let field = schema.field_of("NodeChange", "derivedTextData");
    let type_name = match field.and_then(|f| f.field_type.as_ref()) {
        Some(KiwiFieldType::Named(name)) => name.as_str(),
        _ => "DerivedTextData",
    };
    let (raw_kiwi_bytes, mut res) = encode_message_with_budget(schema, type_name, dt_val, budget)?;
    let (glyphs, glyph_blobs, truncation_start_index) =
        extract_derived_glyphs_and_truncation(dt_val, true, budget, &mut res)?;
    let dt = DerivedTextData {
        glyphs,
        glyph_blobs,
        raw_kiwi_bytes,
        truncation_start_index,
    };
    Ok((dt, res))
}

fn capture_derived_symbol_text(
    entries: &[KiwiValue],
    guid: WireGuid,
    preserved: &mut PreservedFigData,
    budget: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    for entry in entries {
        let gp = entry.field("guidPath").and_then(|g| g.field("guids"));
        let guids = gp.and_then(KiwiValue::as_array).filter(|g| !g.is_empty());
        let (Some(dt_val), Some(guids)) = (entry.field("derivedTextData"), guids) else {
            continue;
        };
        let Some(key) = guids.iter().try_fold(format!("{guid}"), |mut acc, g| {
            let _ = write!(&mut acc, "/{}", guid_from_kiwi(g)?);
            Some(acc)
        }) else {
            continue;
        };
        let mut entry_res = budget.try_reserve(0)?;
        let (glyphs, _, truncation_start_index) =
            extract_derived_glyphs_and_truncation(dt_val, false, budget, &mut entry_res)?;
        if glyphs.is_empty() {
            continue;
        }
        let dt_sz = dt_val.field("layoutSize").and_then(vector_from_kiwi);
        let layout = dt_sz.or_else(|| entry.field("size").and_then(vector_from_kiwi));
        let trunc_h = dt_val.field("truncatedHeight").and_then(KiwiValue::as_f32);
        let truncated_height = trunc_h.filter(|v| v.is_finite() && *v > 0.0);
        let map = &mut preserved.derived_symbol_text;
        let base: usize = if map.is_empty() { 640 + 96 } else { 96 };
        reserve_additional(budget, &mut entry_res, base.saturating_add(key.capacity()))?;
        res.absorb(entry_res);
        let item = DerivedSymbolText {
            layout_width: layout.map(|(w, _)| w),
            layout_height: layout.map(|(_, h)| h),
            truncated_height,
            glyphs,
            truncation_start_index,
        };
        map.insert(key, item);
    }
    Ok(())
}

pub(super) fn capture_preserved_fields(
    schema: &KiwiSchema,
    nc: &KiwiValue,
    guid: WireGuid,
    preserved: &mut PreservedFigData,
    budget: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    let Some(obj) = nc.as_object() else {
        return Ok(());
    };
    if let Some(dt) = obj.get("derivedTextData") {
        let (dt_data, dt_res) = extract_derived_text_data(schema, dt, budget)?;
        res.absorb(dt_res);
        reserve_additional(budget, res, 128)?;
        preserved.derived_text.insert(guid, dt_data);
    }
    if let Some(sym_entries) = obj.get("derivedSymbolData").and_then(KiwiValue::as_array) {
        capture_derived_symbol_text(sym_entries, guid, preserved, budget, res)?;
    }
    if obj.contains_key("size") || obj.contains_key("transform") {
        let (size_x, size_y) = obj
            .get("size")
            .and_then(vector_from_kiwi)
            .unwrap_or((0.0, 0.0));
        let transform = obj
            .get("transform")
            .and_then(matrix_from_kiwi)
            .unwrap_or_default();
        reserve_additional(budget, res, 64)?;
        let geom = SavedLayoutGeometry {
            size_x,
            size_y,
            transform,
        };
        preserved.saved_geometry.insert(guid, geom);
    }
    let (plugins, shared) = extract_plugin_and_shared_data(nc);
    if !plugins.is_empty() {
        let base = 48 + plugins.capacity() * std::mem::size_of::<PluginDataRecord>();
        let est = plugins.iter().fold(base, |a, r| {
            a + r.plugin_id.capacity() + r.key.capacity() + r.value.capacity() + 72
        });
        reserve_additional(budget, res, est)?;
        preserved.plugin_data.insert(guid, plugins);
    }
    if !shared.is_empty() {
        let est = shared.iter().fold(64_usize, |acc, (ns, entries)| {
            let e = entries
                .iter()
                .fold(64, |a, (k, v)| a + k.capacity() + v.capacity() + 96);
            acc + ns.capacity() + 64 + e
        });
        reserve_additional(budget, res, est)?;
        preserved.shared_plugin_data.insert(guid, shared);
    }
    Ok(())
}

pub(super) fn estimate_kiwi_value_bytes(val: &KiwiValue) -> usize {
    match val {
        KiwiValue::Null
        | KiwiValue::Bool(_)
        | KiwiValue::Byte(_)
        | KiwiValue::Int(_)
        | KiwiValue::Uint(_)
        | KiwiValue::Int64(_)
        | KiwiValue::Uint64(_)
        | KiwiValue::Float(_) => 0,
        KiwiValue::String(s) | KiwiValue::Enum(s, _) => s.len(),
        KiwiValue::Bytes(b) => b.len(),
        KiwiValue::Array(items) => items.iter().fold(
            items.len().saturating_mul(std::mem::size_of::<KiwiValue>()),
            |acc, item| acc.saturating_add(estimate_kiwi_value_bytes(item)),
        ),
        KiwiValue::Object(map) => {
            let entry = std::mem::size_of::<String>()
                .saturating_add(std::mem::size_of::<KiwiValue>())
                .saturating_add(32);
            map.iter().fold(0_usize, |acc, (k, v)| {
                acc.saturating_add(entry)
                    .saturating_add(k.len())
                    .saturating_add(estimate_kiwi_value_bytes(v))
            })
        }
    }
}

pub(super) fn reserve_kiwi_entry(
    field_name: &str,
    val: &KiwiValue,
    budget: &RequestMemoryBudget,
    nc_res: &mut MemoryReservation,
) -> DesignResult<()> {
    let entry_base = std::mem::size_of::<String>()
        .saturating_add(std::mem::size_of::<KiwiValue>())
        .saturating_add(32);
    let bytes = entry_base
        .saturating_add(field_name.len())
        .saturating_add(estimate_kiwi_value_bytes(val));
    reserve_additional(budget, nc_res, bytes)
}

pub(super) fn apply_raw_unmodeled_fields(
    raw_nc: Option<&KiwiValue>,
    invalidated: bool,
    nc_obj: &mut BTreeMap<String, KiwiValue>,
    budget: &RequestMemoryBudget,
    nc_res: &mut MemoryReservation,
) -> DesignResult<()> {
    let Some(raw_obj) = raw_nc.and_then(KiwiValue::as_object) else {
        return Ok(());
    };
    for (field_name, val) in raw_obj {
        if MODELED_NODE_CHANGE_FIELDS.contains(&field_name.as_str())
            || nc_obj.contains_key(field_name)
            || (invalidated && INVALIDATED_STALE_UNMODELED_FIELDS.contains(&field_name.as_str()))
        {
            continue;
        }
        reserve_kiwi_entry(field_name, val, budget, nc_res)?;
        nc_obj.insert(field_name.clone(), val.clone());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_preserved_unmodeled(
    schema: &KiwiSchema,
    preserved: Option<&PreservedFigData>,
    guid: WireGuid,
    invalidated: bool,
    nc_obj: &mut BTreeMap<String, KiwiValue>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
    nc_res: &mut MemoryReservation,
) -> DesignResult<()> {
    let Some(unmodeled) = preserved.and_then(|p| p.node_unmodeled_fields.get(&guid)) else {
        return Ok(());
    };
    let entry_base = std::mem::size_of::<String>()
        .saturating_add(std::mem::size_of::<KiwiValue>())
        .saturating_add(32);
    for (field_name, raw_field) in unmodeled {
        if nc_obj.contains_key(field_name)
            || (invalidated && INVALIDATED_STALE_UNMODELED_FIELDS.contains(&field_name.as_str()))
        {
            continue;
        }
        if let Some(field) = schema.field_of("NodeChange", field_name) {
            let (val, field_res) = decode_field_exact_with_limits(
                schema,
                field,
                &raw_field.kiwi_bytes,
                budget,
                limits,
            )?;
            nc_res.absorb(field_res);
            reserve_additional(budget, nc_res, entry_base.saturating_add(field_name.len()))?;
            nc_obj.insert(field_name.clone(), val);
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum BlobBytesLookup<'a> {
    WireSlices {
        raw: &'a [u8],
        blob_slices: &'a [WireBlobSlice],
    },
    Reader {
        reader: Option<&'a WireStoreReader>,
        preserved: &'a PreservedFigData,
    },
    Table(&'a BlobTable<'a>),
}

impl<'a> BlobBytesLookup<'a> {
    pub(super) fn get_payload(
        &self,
        idx: u32,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Option<(Cow<'a, [u8]>, MemoryReservation)>> {
        match *self {
            Self::WireSlices { raw, blob_slices } => {
                let Some(s) = usize::try_from(idx).ok().and_then(|i| blob_slices.get(i)) else {
                    return Ok(None);
                };
                let r = s
                    .payload_range
                    .as_range()
                    .ok_or_else(|| codec("wire blob payload range overflow"))?;
                let bytes = raw
                    .get(r)
                    .ok_or_else(|| codec("wire blob payload range out of bounds"))?;
                Ok(Some((Cow::Borrowed(bytes), budget.try_reserve(0)?)))
            }
            Self::Reader { reader, preserved } => {
                resolve_preserved_blob_payload(reader, preserved, idx, budget)
            }
            Self::Table(table) => table.get_payload_with_reservation(idx, budget),
        }
    }
}

#[derive(Default)]
pub(super) struct GuidAllocator {
    used: BTreeSet<WireGuid>,
}

impl GuidAllocator {
    pub(super) fn new() -> Self {
        Self::default()
    }
    pub(super) fn reserve(&mut self, guid: WireGuid) {
        self.used.insert(guid);
    }
    pub(super) fn alloc_deterministic(&mut self, key: &str, session_id: u32) -> WireGuid {
        let d = Sha256::digest(key.as_bytes());
        let mut local_id = (u32::from_le_bytes([d[0], d[1], d[2], d[3]]) & 0x7fff_ffff).max(1);
        loop {
            let candidate = WireGuid::new(session_id, local_id);
            if self.used.insert(candidate) {
                return candidate;
            }
            local_id = local_id.wrapping_add(1);
            if local_id == 0 || local_id == u32::MAX {
                local_id = 1;
            }
        }
    }
}

pub(super) struct BlobTable<'a> {
    preserved: Option<&'a PreservedFigData>,
    reader: Option<&'a WireStoreReader>,
    preserved_count: usize,
    base_count: usize,
    appended_blobs: Vec<Vec<u8>>,
    by_hash: BTreeMap<String, u32>,
    budget: &'a RequestMemoryBudget,
    reservation: MemoryReservation,
    max_blobs: usize,
}

impl<'a> BlobTable<'a> {
    pub(super) fn new(
        preserved: Option<&'a PreservedFigData>,
        reader: Option<&'a WireStoreReader>,
        budget: &'a RequestMemoryBudget,
        max_blobs: usize,
    ) -> DesignResult<Self> {
        let (mut reservation, mut by_hash) = (budget.try_reserve(0)?, BTreeMap::new());
        let preserved_count = preserved.map_or(0, |p| p.wire_store.blob_count());
        if preserved_count > 0 && reader.is_none() {
            return Err(codec("missing WireStoreReader for wire_store blobs"));
        }
        let extra_end = match preserved.and_then(|p| p.extra_blobs.keys().next_back()) {
            Some(&m) => (m as usize)
                .checked_add(1)
                .ok_or_else(|| limit_err("MAX_NODE_CHANGES", u64::MAX, max_blobs as u64))?,
            None => 0,
        };
        let base_count = preserved_count.max(extra_end);
        if base_count > max_blobs {
            return Err(limit_err(
                "MAX_NODE_CHANGES",
                base_count as u64,
                max_blobs as u64,
            ));
        }
        if let Some(p) = preserved {
            if let Some(r) = reader {
                for idx in 0..preserved_count {
                    let u = to_blob_u32(idx)?;
                    let bytes = r
                        .blob_payload(&p.wire_store, u)?
                        .ok_or_else(|| codec(format!("missing blob payload {u}")))?;
                    insert_hash(&mut by_hash, sha256_hex(bytes), u, budget, &mut reservation)?;
                }
            }
            for (&idx, raw) in &p.extra_blobs {
                if (idx as usize) < preserved_count {
                    continue;
                }
                let hash = if !raw.sha256.is_empty() {
                    raw.sha256.to_ascii_lowercase()
                } else {
                    let (dec, tmp) = decode_base64_budgeted(&raw.bytes_b64, budget, idx)?;
                    let h = sha256_hex(&dec);
                    drop((dec, tmp));
                    h
                };
                insert_hash(&mut by_hash, hash, idx, budget, &mut reservation)?;
            }
        }
        Ok(Self {
            preserved,
            reader,
            preserved_count,
            base_count,
            appended_blobs: Vec::new(),
            by_hash,
            budget,
            reservation,
            max_blobs,
        })
    }

    pub(super) fn len(&self) -> usize {
        self.base_count.saturating_add(self.appended_blobs.len())
    }
    pub(super) fn intern(&mut self, bytes: Vec<u8>) -> DesignResult<u32> {
        let hash = sha256_hex(&bytes);
        if let Some(&idx) = self.by_hash.get(&hash) {
            return Ok(idx);
        }
        let total = self.len();
        if total >= self.max_blobs {
            return Err(limit_err(
                "MAX_NODE_CHANGES",
                (total + 1) as u64,
                self.max_blobs as u64,
            ));
        }
        let idx = to_blob_u32(total)?;
        let delta = bytes
            .capacity()
            .saturating_add(std::mem::size_of::<Vec<u8>>());
        reserve_additional(self.budget, &mut self.reservation, delta)?;
        insert_hash(
            &mut self.by_hash,
            hash,
            idx,
            self.budget,
            &mut self.reservation,
        )?;
        self.appended_blobs.push(bytes);
        Ok(idx)
    }
    pub(super) fn get_payload_with_reservation(
        &self,
        idx: u32,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Option<(Cow<'_, [u8]>, MemoryReservation)>> {
        let i = idx as usize;
        if i < self.preserved_count {
            let Some((p, r)) = self.preserved.zip(self.reader) else {
                return Ok(None);
            };
            return r
                .blob_payload(&p.wire_store, idx)?
                .map(|b| Ok((Cow::Borrowed(b), budget.try_reserve(0)?)))
                .transpose();
        }
        if i < self.base_count {
            return match self.preserved.and_then(|p| p.extra_blobs.get(&idx)) {
                Some(raw) => {
                    let (bytes, res) = decode_base64_budgeted(&raw.bytes_b64, budget, idx)?;
                    Ok(Some((Cow::Owned(bytes), res)))
                }
                None => Ok(Some((Cow::Borrowed(&[]), budget.try_reserve(0)?))),
            };
        }
        self.appended_blobs
            .get(i - self.base_count)
            .map(|b| Ok((Cow::Borrowed(b.as_slice()), budget.try_reserve(0)?)))
            .transpose()
    }

    pub(super) fn splice_into(
        &self,
        schema: &KiwiSchema,
        splicer: &mut WireMessageSplicer<'_>,
    ) -> DesignResult<()> {
        if let Some(p) = self.preserved {
            if self.preserved_count > 0 {
                let r = self
                    .reader
                    .ok_or_else(|| codec("missing WireStoreReader for wire_store blobs"))?;
                for idx in 0..self.preserved_count {
                    let u = to_blob_u32(idx)?;
                    let e = r
                        .blob_entry_bytes(&p.wire_store, u)?
                        .ok_or_else(|| codec(format!("missing blob entry {u}")))?;
                    splicer.push_blob_entry_raw(e)?;
                }
            }
            for idx in self.preserved_count..self.base_count {
                let u = to_blob_u32(idx)?;
                if let Some(raw) = p.extra_blobs.get(&u) {
                    let (dec, tmp) = decode_base64_budgeted(&raw.bytes_b64, self.budget, u)?;
                    splicer.push_blob_payload(schema, &dec)?;
                    drop((dec, tmp));
                } else {
                    splicer.push_blob_payload(schema, &[])?;
                }
            }
        }
        for bytes in &self.appended_blobs {
            splicer.push_blob_payload(schema, bytes)?;
        }
        Ok(())
    }
}

fn insert_hash(
    by_hash: &mut BTreeMap<String, u32>,
    hash: String,
    idx: u32,
    b: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    if by_hash.contains_key(&hash) {
        return Ok(());
    }
    let base: usize = if by_hash.is_empty() { 736 } else { 96 };
    reserve_additional(b, res, base.saturating_add(hash.capacity()))?;
    by_hash.insert(hash, idx);
    Ok(())
}

struct KiwiGlyphOutlinePen {
    buf: Vec<u8>,
    has_drawing_cmd: bool,
}

impl KiwiGlyphOutlinePen {
    fn push_cmd(&mut self, cmd: u8, drawing: bool, pts: &[(f32, f32)]) {
        self.has_drawing_cmd |= drawing;
        self.buf.push(cmd);
        for &(x, y) in pts {
            self.buf.extend_from_slice(&normalize_f32(x).to_le_bytes());
            self.buf.extend_from_slice(&normalize_f32(-y).to_le_bytes());
        }
    }
}

impl OutlinePen for KiwiGlyphOutlinePen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.push_cmd(1, false, &[(x, y)]);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.push_cmd(2, true, &[(x, y)]);
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.push_cmd(3, true, &[(cx0, cy0), (x, y)]);
    }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.push_cmd(4, true, &[(cx0, cy0), (cx1, cy1), (x, y)]);
    }
    fn close(&mut self) {
        self.buf.push(0);
    }
}

fn match_run_font_style(text: &TextData, run: &ShapedGlyphRun) -> String {
    let matches = |f: &FontSpec| {
        f.family == run.font_family
            && f.weight == run.font_weight
            && f.italic == run.font_italic
            && !f.style.is_empty()
    };
    if matches(&text.default_style.font) {
        return text.default_style.font.style.clone();
    }
    text.runs
        .iter()
        .find(|r| matches(&r.style.font))
        .map(|r| r.style.font.style.clone())
        .unwrap_or_default()
}

fn font_meta_entry(spec: &FontSpec, face_opt: Option<&FontFaceData>) -> KiwiValue {
    let style_name = if spec.italic { "ITALIC" } else { "NORMAL" };
    let mut fm = kv_map([
        ("key", font_name_to_kiwi(spec)),
        ("fontLineHeight", KiwiValue::Float(1.2)),
        ("fontStyle", KiwiValue::enum_named(style_name)),
        ("fontWeight", KiwiValue::Int(i32::from(spec.weight))),
    ]);
    if let Some(face) = face_opt {
        fm.insert(
            "fontDigest".to_owned(),
            KiwiValue::Bytes(Sha256::digest(&face.bytes)[..20].to_vec()),
        );
    }
    KiwiValue::Object(fm)
}

fn intern_glyph_outline(
    font_ref: Option<&FontRef<'_>>,
    weight: u16,
    font_size: f32,
    glyph_id: u16,
    blobs: &mut BlobTable<'_>,
) -> DesignResult<Option<u32>> {
    let Some(fr) = font_ref else { return Ok(None) };
    let Some(outline) = fr.outline_glyphs().get(GlyphId::from(glyph_id)) else {
        return Ok(None);
    };
    let loc = fr.axes().location([
        (Tag::new(b"wght"), f32::from(weight)),
        (Tag::new(b"opsz"), font_size),
    ]);
    let mut pen = KiwiGlyphOutlinePen {
        buf: Vec::new(),
        has_drawing_cmd: false,
    };
    let settings = DrawSettings::unhinted(SkrifaSize::new(1.0), &loc);
    if outline.draw(settings, &mut pen).is_ok() && pen.has_drawing_cmd && !pen.buf.is_empty() {
        Ok(Some(blobs.intern(pen.buf)?))
    } else {
        Ok(None)
    }
}

pub(super) fn build_derived_text_from_shaped(
    text: &TextData,
    shaped: &ShapedText,
    font_faces: &BTreeMap<String, FontFaceData>,
    blobs: &mut BlobTable<'_>,
) -> DesignResult<KiwiValue> {
    let u16_len = text.content.encode_utf16().count();
    let mut logical_offsets = vec![0.0_f32; u16_len];
    let mut glyph_cache: BTreeMap<(String, u32, u16, u16), Option<u32>> = BTreeMap::new();
    let (mut baselines, mut glyphs, mut derived_lines, mut font_meta) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut seen_fonts = BTreeSet::new();

    // Group shaped runs by quantized line_y so multi-run lines share one Baseline.
    let mut line_groups: BTreeMap<i64, Vec<&ShapedGlyphRun>> = BTreeMap::new();
    for run in &shaped.runs {
        line_groups
            .entry((run.line_y * 100.0).round() as i64)
            .or_default()
            .push(run);
    }
    let default_lh = match text.default_style.line_height {
        LineHeight::Pixels(px) => px,
        LineHeight::Percent(pct) => text.default_style.font_size * (pct / 100.0),
        LineHeight::Auto => (text.default_style.font_size * 1.2).max(1.0),
    };

    for runs in line_groups.values() {
        let first_run = runs[0];
        let (mut first_c, mut end_c) = (u32::MAX, 0_u32);
        let (mut line_x, mut line_w) = (f32::INFINITY, 0.0_f32);

        for run in runs {
            line_x = line_x.min(run.x);
            line_w += run.width;
            let face = font_faces.get(&run.face_id);
            let fidx = face
                .filter(|f| f.face_index != 0)
                .map_or(run.face_index, |f| f.face_index);
            let fref = face.and_then(|f| FontRef::from_index(&f.bytes, fidx).ok());

            let fkey = (
                run.font_family.clone(),
                run.font_weight,
                run.font_italic,
                run.face_id.clone(),
            );
            if seen_fonts.insert(fkey) {
                let spec = FontSpec {
                    family: run.font_family.clone(),
                    style: match_run_font_style(text, run),
                    weight: run.font_weight,
                    italic: run.font_italic,
                };
                font_meta.push(font_meta_entry(&spec, face));
            }

            for g in &run.glyphs {
                let u16_i = utf8_offset_to_utf16(&text.content, g.cluster as usize);
                first_c = first_c.min(u16_i as u32);
                end_c = end_c.max((u16_i + 1) as u32);
                if u16_i < logical_offsets.len() {
                    logical_offsets[u16_i] = (g.x - run.x).max(0.0);
                }
                let adv = if run.font_size > 0.0 {
                    g.x_advance / run.font_size
                } else {
                    0.0
                };
                let ckey = (run.face_id.clone(), fidx, run.font_weight, g.glyph_id);
                let bidx = match glyph_cache.get(&ckey) {
                    Some(&c) => c,
                    None => {
                        let i = intern_glyph_outline(
                            fref.as_ref(),
                            run.font_weight,
                            run.font_size,
                            g.glyph_id,
                            blobs,
                        )?;
                        glyph_cache.insert(ckey, i);
                        i
                    }
                };
                let mut gm = kv_map([
                    ("position", vector_to_kiwi(g.x, g.y)),
                    ("fontSize", KiwiValue::Float(run.font_size)),
                    ("firstCharacter", KiwiValue::Uint(u16_i as u32)),
                    ("advance", KiwiValue::Float(adv)),
                    ("rotation", KiwiValue::Float(0.0)),
                ]);
                if let Some(b) = bidx {
                    gm.insert("commandsBlob".to_owned(), KiwiValue::Uint(b));
                }
                glyphs.push(KiwiValue::Object(gm));
            }
        }

        let fc = if first_c == u32::MAX { 0 } else { first_c };
        let lx = if line_x.is_finite() { line_x } else { 0.0 };
        let ascent = shaped
            .metrics
            .baseline
            .max(default_lh - first_run.font_size * 0.2)
            .max(0.0);
        let ec = end_c.min(u16_len as u32);
        baselines.push(KiwiValue::Object(kv_map([
            ("position", vector_to_kiwi(lx, first_run.line_y + ascent)),
            ("width", KiwiValue::Float(line_w)),
            ("lineY", KiwiValue::Float(first_run.line_y)),
            ("lineHeight", KiwiValue::Float(default_lh)),
            ("lineAscent", KiwiValue::Float(ascent)),
            ("firstCharacter", KiwiValue::Uint(fc)),
            ("endCharacter", KiwiValue::Uint(ec)),
        ])));
        let dl = kv_map([("directionality", KiwiValue::enum_named("LTR"))]);
        derived_lines.push(KiwiValue::Object(dl));
    }

    if font_meta.is_empty() {
        font_meta.push(font_meta_entry(&text.default_style.font, None));
    }

    let layout_sz = vector_to_kiwi(shaped.metrics.width, shaped.metrics.height);
    let trunc_i = if shaped.truncated { u16_len as i32 } else { -1 };
    let trunc_h = if shaped.truncated {
        shaped.metrics.height
    } else {
        -1.0
    };
    let offsets = KiwiValue::Array(logical_offsets.into_iter().map(KiwiValue::Float).collect());
    Ok(KiwiValue::Object(kv_map([
        ("layoutSize", layout_sz),
        ("baselines", KiwiValue::Array(baselines)),
        ("glyphs", KiwiValue::Array(glyphs)),
        ("fontMetaData", KiwiValue::Array(font_meta)),
        ("truncationStartIndex", KiwiValue::Int(trunc_i)),
        ("truncatedHeight", KiwiValue::Float(trunc_h)),
        ("logicalIndexToCharacterOffsetMap", offsets),
        ("derivedLines", KiwiValue::Array(derived_lines)),
    ])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kiwi::schema_table::try_default_fig_schema;

    fn glyph_kv(commands_blob: Option<u32>, first_char: Option<u32>) -> KiwiValue {
        let mut map = BTreeMap::new();
        if let Some(blob) = commands_blob {
            map.insert("commandsBlob".to_owned(), KiwiValue::Uint(blob));
        }
        if let Some(fc) = first_char {
            map.insert("firstCharacter".to_owned(), KiwiValue::Uint(fc));
        }
        KiwiValue::Object(map)
    }

    #[test]
    fn extract_derived_text_data_handles_truncation_start_index() {
        let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
        let budget = RequestMemoryBudget::default();

        let truncated_val = KiwiValue::Object(kv_map([
            ("truncationStartIndex", KiwiValue::Int(5)),
            (
                "glyphs",
                KiwiValue::Array(vec![
                    glyph_kv(Some(1), Some(0)),
                    glyph_kv(Some(2), Some(1)),
                    glyph_kv(None, Some(2)),
                    glyph_kv(Some(3), Some(3)),
                    glyph_kv(Some(4), Some(4)),
                    glyph_kv(Some(9), None),
                    glyph_kv(Some(5), Some(5)),
                    glyph_kv(Some(6), Some(6)),
                    glyph_kv(Some(5), Some(7)),
                    glyph_kv(Some(7), Some(8)),
                ]),
            ),
        ]));
        let (dt, _res) = extract_derived_text_data(schema, &truncated_val, &budget)
            .expect("extract truncated derived text data");
        assert_eq!(dt.truncation_start_index, Some(5));
        assert_eq!(dt.glyphs.len(), 9);
        let trunc_idx = dt.truncation_start_index.expect("truncation index");
        let kept_blobs: Vec<u32> = dt
            .glyphs
            .iter()
            .filter(|g| !matches!(g.first_character, Some(fc) if fc >= trunc_idx))
            .map(|g| g.commands_blob)
            .collect();
        assert_eq!(kept_blobs, vec![1, 2, 3, 4, 9]);

        let non_truncated_val =
            KiwiValue::Object(kv_map([("truncationStartIndex", KiwiValue::Int(-1))]));
        let (dt_none, _res) = extract_derived_text_data(schema, &non_truncated_val, &budget)
            .expect("extract non-truncated derived text data");
        assert_eq!(dt_none.truncation_start_index, None);

        let uint_val = KiwiValue::Object(kv_map([("truncationStartIndex", KiwiValue::Uint(3))]));
        let (dt_uint, _res) = extract_derived_text_data(schema, &uint_val, &budget)
            .expect("extract uint truncation index derived text data");
        assert_eq!(dt_uint.truncation_start_index, Some(3));
    }
}
