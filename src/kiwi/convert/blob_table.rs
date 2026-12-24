use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    DerivedSymbolText, DerivedTextData, PluginDataRecord, PreservedFigData, RenderOnlyMessage,
    SavedLayoutGeometry, Transform2D, WireBlobSlice, WireGuid,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue, decode_field_exact_with_limits};
use crate::kiwi::stream::{WireMessageSplicer, WireStoreReader};
use crate::kiwi::wire::reserve_additional;
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::component_props::parse_wire_guid_str;
pub(super) use super::derived_text::extract_derived_text_data;
use super::derived_text::{ExtractedDerivedText, extract_derived_glyphs_and_truncation};
use super::import_pass::ImportPurpose;
use super::utf::{
    extract_plugin_and_shared_data, guid_from_kiwi, matrix_from_kiwi, sha256_hex, vector_from_kiwi,
};
use super::{INVALIDATED_STALE_UNMODELED_FIELDS, MODELED_NODE_CHANGE_FIELDS, TEXT_STYLE_FIELDS};

fn codec(msg: impl Into<String>) -> DesignError {
    DesignError::Codec(msg.into())
}

fn limit_err(limit: &'static str, actual: u64, max: u64) -> DesignError {
    DesignError::LimitExceeded { limit, actual, max }
}

fn to_blob_u32(idx: usize) -> DesignResult<u32> {
    u32::try_from(idx).map_err(|_| codec("blob index exceeds u32::MAX"))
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

/// Gives back the room that [`push_budgeted_vec`] left over in a list that is complete.
pub(super) fn shrink_budgeted<T>(
    vec: &mut Vec<T>,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    let before = vec.capacity();
    vec.shrink_to_fit();
    let freed = (before - vec.capacity()).saturating_mul(std::mem::size_of::<T>());
    res.resize(res.bytes().saturating_sub(freed))
}

pub(super) fn alloc_str(
    s: &str,
    b: &RequestMemoryBudget,
    r: &mut MemoryReservation,
) -> DesignResult<String> {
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

pub(super) fn finite(v: f32) -> Option<f32> {
    v.is_finite().then_some(v)
}

pub(super) fn is_finite_vector((x, y): &(f32, f32)) -> bool {
    x.is_finite() && y.is_finite()
}

/// Replaces every non-finite component with its identity value.
pub(super) fn finite_transform(t: Transform2D) -> Transform2D {
    let id = Transform2D::identity();
    Transform2D {
        m00: finite(t.m00).unwrap_or(id.m00),
        m01: finite(t.m01).unwrap_or(id.m01),
        m02: finite(t.m02).unwrap_or(id.m02),
        m10: finite(t.m10).unwrap_or(id.m10),
        m11: finite(t.m11).unwrap_or(id.m11),
        m12: finite(t.m12).unwrap_or(id.m12),
    }
}

/// The text layout size of a `derivedSymbolData` entry; a fully finite source wins over a broken one.
fn derived_layout_size(entry: &KiwiValue, dt_val: &KiwiValue) -> Option<(f32, f32)> {
    let text = dt_val.field("layoutSize").and_then(vector_from_kiwi);
    let own = entry.field("size").and_then(vector_from_kiwi);
    text.filter(is_finite_vector)
        .or(own.filter(is_finite_vector))
        .or(text)
        .or(own)
}

/// Absolute position of the text in its parent, read directly so only m02 and m12 decide presence.
fn derived_transform_offset(entry: &KiwiValue) -> Option<[f32; 2]> {
    let transform = entry.field("transform")?;
    let part = |name| {
        transform
            .field(name)
            .and_then(KiwiValue::as_f32)
            .and_then(finite)
    };
    Some([part("m02")?, part("m12")?])
}

/// The array field `name` of `value`, or no rows.
pub(super) fn rows_of<'a>(value: Option<&'a KiwiValue>, name: &str) -> &'a [KiwiValue] {
    value
        .and_then(|v| v.field(name))
        .and_then(KiwiValue::as_array)
        .unwrap_or_default()
}

/// How many size and geometry fields of a node are replaced or dropped because they are not finite.
pub(super) fn count_non_finite(nc: &KiwiValue) -> usize {
    let bad_scalar = |owner: Option<&KiwiValue>, name: &str| {
        owner
            .and_then(|o| o.field(name))
            .and_then(KiwiValue::as_f32)
            .is_some_and(|v| finite(v).is_none())
    };
    let bad_vector = |owner: Option<&KiwiValue>, name: &str| {
        owner
            .and_then(|o| o.field(name))
            .and_then(vector_from_kiwi)
            .is_some_and(|v| !is_finite_vector(&v))
    };
    let (node, arc) = (Some(nc), nc.field("arcData"));
    let bad_transform = nc
        .field("transform")
        .and_then(matrix_from_kiwi)
        .is_some_and(|t| finite_transform(t) != t);
    let mut total = [
        bad_vector(node, "size"),
        bad_transform,
        bad_scalar(node, "borderTopWeight"),
        bad_scalar(node, "borderRightWeight"),
        bad_scalar(node, "borderBottomWeight"),
        bad_scalar(node, "borderLeftWeight"),
        bad_scalar(arc, "startingAngle"),
        bad_scalar(arc, "endingAngle"),
        bad_scalar(arc, "innerRadius"),
        bad_vector(nc.field("vectorData"), "normalizedSize"),
    ]
    .into_iter()
    .filter(|bad| *bad)
    .count();
    for row in rows_of(nc.field("symbolData"), "symbolOverrides") {
        total += usize::from(bad_vector(Some(row), "size"));
    }
    for row in rows_of(node, "derivedSymbolData") {
        let Some(text) = row.field("derivedTextData") else {
            continue;
        };
        let bad_size = if text.field("layoutSize").is_some() {
            bad_vector(Some(text), "layoutSize")
        } else {
            bad_vector(Some(row), "size")
        };
        let offset = row.field("transform");
        total += usize::from(bad_size);
        total += usize::from(bad_scalar(offset, "m02") || bad_scalar(offset, "m12"));
    }
    total
}

/// Memory charged per derived symbol text entry besides its key and glyphs.
pub(super) const DERIVED_SYMBOL_TEXT_ENTRY_BYTES: usize = 96;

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
        let ExtractedDerivedText {
            mut glyphs,
            truncation_start_index,
            is_blank_layout,
            ..
        } = extract_derived_glyphs_and_truncation(dt_val, false, budget, &mut entry_res)?;
        if glyphs.is_empty() && !is_blank_layout {
            continue;
        }
        shrink_budgeted(&mut glyphs, &mut entry_res)?;
        let layout = derived_layout_size(entry, dt_val);
        let trunc_h = dt_val.field("truncatedHeight").and_then(KiwiValue::as_f32);
        let truncated_height = trunc_h.filter(|v| v.is_finite() && *v > 0.0);
        let map = &mut preserved.derived_symbol_text;
        let first_leaf: usize = if map.is_empty() { 640 } else { 0 };
        let base = first_leaf + DERIVED_SYMBOL_TEXT_ENTRY_BYTES;
        reserve_additional(budget, &mut entry_res, base.saturating_add(key.capacity()))?;
        res.absorb(entry_res);
        let item = DerivedSymbolText {
            layout_width: layout.and_then(|(w, _)| finite(w)),
            layout_height: layout.and_then(|(_, h)| finite(h)),
            truncated_height,
            glyphs,
            truncation_start_index,
            transform_offset: derived_transform_offset(entry),
            is_blank_layout,
        };
        map.insert(key, item);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CaptureMode {
    Full,
    RenderOnly,
}

impl From<ImportPurpose> for CaptureMode {
    fn from(purpose: ImportPurpose) -> Self {
        match purpose {
            ImportPurpose::Editable => Self::Full,
            ImportPurpose::RenderOnly => Self::RenderOnly,
        }
    }
}

impl CaptureMode {
    /// Raw wire bytes, plugin data and the like, which only an export reads.
    pub(super) fn keeps_export_data(self) -> bool {
        match self {
            Self::Full => true,
            Self::RenderOnly => false,
        }
    }
}

pub(super) fn capture_preserved_fields(
    schema: &KiwiSchema,
    nc: &KiwiValue,
    guid: WireGuid,
    mode: CaptureMode,
    preserved: &mut PreservedFigData,
    budget: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    let Some(obj) = nc.as_object() else {
        return Ok(());
    };
    if let Some(dt) = obj.get("derivedTextData") {
        let (dt_data, dt_res) = if mode.keeps_export_data() {
            extract_derived_text_data(schema, dt, budget)?
        } else {
            let mut dt_res = budget.try_reserve(0)?;
            // `glyph_blobs` only repeats the blob indices of `glyphs`.
            let mut extracted =
                extract_derived_glyphs_and_truncation(dt, false, budget, &mut dt_res)?;
            shrink_budgeted(&mut extracted.glyphs, &mut dt_res)?;
            let dt_data = DerivedTextData {
                glyphs: extracted.glyphs,
                glyph_blobs: extracted.glyph_blobs,
                raw_kiwi_bytes: Vec::new(),
                truncation_start_index: extracted.truncation_start_index,
                is_blank_layout: extracted.is_blank_layout,
            };
            (dt_data, dt_res)
        };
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
            size_x: finite(size_x).unwrap_or(0.0),
            size_y: finite(size_y).unwrap_or(0.0),
            transform: finite_transform(transform),
        };
        preserved.saved_geometry.insert(guid, geom);
    }
    if !mode.keeps_export_data() {
        return Ok(());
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
    let has_font = nc_obj.contains_key("fontName");
    for (field_name, val) in raw_obj {
        let field = field_name.as_str();
        let is_modeled = MODELED_NODE_CHANGE_FIELDS.contains(&field)
            && (has_font || !TEXT_STYLE_FIELDS.contains(&field));
        if is_modeled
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
    /// The blobs a render-only import kept; a pruned one is an error.
    Retained {
        message: &'a RenderOnlyMessage,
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
            Self::Retained {
                message,
                blob_slices,
            } => {
                let Some(&slice) = usize::try_from(idx).ok().and_then(|i| blob_slices.get(i))
                else {
                    return Ok(None);
                };
                let bytes = message.blob_payload(slice)?;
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

    /// The GUID that `id` itself is, as the text of an import names it, else one made from `key`.
    pub(super) fn alloc_named(&mut self, id: &str, key: &str) -> WireGuid {
        let own = parse_wire_guid_str(id).filter(|guid| guid.to_string() == id);
        match own {
            Some(guid) if self.used.insert(guid) => guid,
            _ => self.alloc_deterministic(key, 1),
        }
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

    /// Whether the envelope holds a blob with this number.
    pub(super) fn holds(&self, number: u32) -> bool {
        self.preserved.is_some_and(|p| p.has_blob(number))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kiwi::convert::utf::{guid_to_kiwi, matrix_to_kiwi, vector_to_kiwi};
    use crate::kiwi::schema_table::try_default_fig_schema;

    fn obj<const N: usize>(entries: [(&str, KiwiValue); N]) -> KiwiValue {
        let owned = entries.map(|(k, v)| (k.to_owned(), v));
        KiwiValue::Object(BTreeMap::from(owned))
    }

    fn derived_entry(layout_size: (f32, f32), extra: Vec<(&str, KiwiValue)>) -> KiwiValue {
        let leaf = guid_to_kiwi(WireGuid::new(1, 11));
        let glyph = obj([("commandsBlob", KiwiValue::Uint(0))]);
        let text = obj([
            ("layoutSize", vector_to_kiwi(layout_size.0, layout_size.1)),
            ("glyphs", KiwiValue::Array(vec![glyph])),
        ]);
        let mut fields = BTreeMap::from([
            (
                "guidPath".to_owned(),
                obj([("guids", KiwiValue::Array(vec![leaf]))]),
            ),
            ("derivedTextData".to_owned(), text),
        ]);
        fields.extend(extra.into_iter().map(|(k, v)| (k.to_owned(), v)));
        KiwiValue::Object(fields)
    }

    fn capture(fields: BTreeMap<String, KiwiValue>) -> PreservedFigData {
        capture_as(CaptureMode::Full, fields)
    }

    fn capture_as(mode: CaptureMode, fields: BTreeMap<String, KiwiValue>) -> PreservedFigData {
        let schema = try_default_fig_schema().expect("schema");
        let budget = RequestMemoryBudget::default();
        let mut res = budget.try_reserve(0).expect("reservation");
        let mut preserved = PreservedFigData::default();
        capture_preserved_fields(
            schema,
            &KiwiValue::Object(fields),
            WireGuid::new(1, 20),
            mode,
            &mut preserved,
            &budget,
            &mut res,
        )
        .expect("capture");
        assert_eq!(res.bytes(), budget.current_bytes());
        preserved
    }

    fn captured_text(entry: KiwiValue) -> DerivedSymbolText {
        let entries = KiwiValue::Array(vec![entry]);
        let preserved = capture(BTreeMap::from([("derivedSymbolData".to_owned(), entries)]));
        preserved.derived_symbol_text["1:20/1:11"].clone()
    }

    fn moved_to(m02: f32, m12: f32) -> Transform2D {
        Transform2D {
            m02,
            m12,
            ..Transform2D::identity()
        }
    }

    #[test]
    fn derived_text_offset_is_the_entry_translation() {
        let offset = |t: Transform2D| {
            let entry = derived_entry((10.0, 5.0), vec![("transform", matrix_to_kiwi(t))]);
            captured_text(entry).transform_offset
        };
        assert_eq!(offset(moved_to(12.5, -3.0)), Some([12.5, -3.0]));
        assert_eq!(offset(moved_to(f32::NAN, 4.0)), None);
        assert_eq!(offset(moved_to(4.0, f32::INFINITY)), None);
        let broken_scale = Transform2D {
            m00: f32::NAN,
            ..moved_to(7.0, 8.0)
        };
        assert_eq!(offset(broken_scale), Some([7.0, 8.0]));
    }

    #[test]
    fn derived_text_offset_is_absent_without_a_translation() {
        let bare = captured_text(derived_entry((10.0, 5.0), vec![]));
        assert_eq!(bare.transform_offset, None);
        let partial = obj([("m12", KiwiValue::Float(3.0))]);
        let entry = derived_entry((10.0, 5.0), vec![("transform", partial)]);
        assert_eq!(captured_text(entry).transform_offset, None);
    }

    #[test]
    fn non_finite_derived_layout_size_is_absent_or_taken_from_the_entry() {
        let broken = captured_text(derived_entry((f32::NAN, 20.0), vec![]));
        assert_eq!(broken.layout_width, None);
        assert_eq!(broken.layout_height, Some(20.0));

        let size = vec![("size", vector_to_kiwi(30.0, 40.0))];
        let from_entry = captured_text(derived_entry((f32::NAN, 20.0), size));
        assert_eq!(from_entry.layout_width, Some(30.0));
        assert_eq!(from_entry.layout_height, Some(40.0));
    }

    #[test]
    fn a_render_only_capture_leaves_out_only_what_an_export_reads() {
        let text = |value: &str| KiwiValue::String(value.to_owned());
        let glyph = |blob| obj([("commandsBlob", KiwiValue::Uint(blob))]);
        let glyphs = KiwiValue::Array([4, 2, 4].map(glyph).into());
        let plugin = obj([
            ("pluginID", text("other")),
            ("key", text("k")),
            ("value", text("v")),
        ]);
        let fields = BTreeMap::from([
            ("size".to_owned(), vector_to_kiwi(8.0, 9.0)),
            (
                "derivedTextData".to_owned(),
                obj([
                    ("glyphs", glyphs),
                    ("truncationStartIndex", KiwiValue::Int(2)),
                ]),
            ),
            ("pluginData".to_owned(), KiwiValue::Array(vec![plugin])),
        ]);
        let mut full = capture_as(CaptureMode::Full, fields.clone());
        let render_only = capture_as(CaptureMode::RenderOnly, fields);
        let derived = full.derived_text.values_mut().next().expect("derived text");
        assert_eq!((derived.glyphs.len(), derived.glyph_blobs.len()), (3, 2));
        assert!(!std::mem::take(&mut derived.raw_kiwi_bytes).is_empty());
        derived.glyph_blobs.clear();
        assert_eq!(std::mem::take(&mut full.plugin_data).len(), 1);
        assert_eq!(render_only, full);
    }

    #[test]
    fn a_blank_layout_is_captured_in_both_modes() {
        let line = obj([
            ("position", vector_to_kiwi(0.0, 12.0)),
            ("width", KiwiValue::Float(0.0)),
            ("lineY", KiwiValue::Float(0.0)),
            ("lineHeight", KiwiValue::Float(16.0)),
            ("lineAscent", KiwiValue::Float(12.0)),
            ("firstCharacter", KiwiValue::Uint(0)),
            ("endCharacter", KiwiValue::Uint(1)),
        ]);
        let size = ("layoutSize", vector_to_kiwi(30.0, 16.0));
        let lines = ("baselines", KiwiValue::Array(vec![line]));
        let inkless = obj([("firstCharacter", KiwiValue::Uint(0))]);
        let glyphs = ("glyphs", KiwiValue::Array(vec![inkless]));
        let blank = obj([size.clone(), lines.clone()]);
        let no_lines = obj([size.clone()]);
        let blobless = obj([size, lines, glyphs]);
        for mode in [CaptureMode::Full, CaptureMode::RenderOnly] {
            for (text, is_blank) in [(&blank, true), (&no_lines, false), (&blobless, false)] {
                let entry = derived_entry((1.0, 1.0), vec![("derivedTextData", text.clone())]);
                let entries = KiwiValue::Array(vec![entry]);
                let fields = BTreeMap::from([
                    ("derivedTextData".to_owned(), text.clone()),
                    ("derivedSymbolData".to_owned(), entries),
                ]);
                let preserved = capture_as(mode, fields);
                let own = &preserved.derived_text[&WireGuid::new(1, 20)];
                assert_eq!((own.is_blank_layout, own.glyphs.len()), (is_blank, 0));
                let expected = is_blank.then(|| DerivedSymbolText {
                    layout_width: Some(30.0),
                    layout_height: Some(16.0),
                    is_blank_layout: true,
                    ..DerivedSymbolText::default()
                });
                let symbol = preserved.derived_symbol_text.get("1:20/1:11");
                assert_eq!(symbol, expected.as_ref());
            }
        }
    }

    #[test]
    fn saved_geometry_is_always_finite() {
        let transform = Transform2D {
            m00: f32::NAN,
            ..moved_to(f32::NEG_INFINITY, 9.0)
        };
        let preserved = capture(BTreeMap::from([
            ("size".to_owned(), vector_to_kiwi(f32::NAN, 24.0)),
            ("transform".to_owned(), matrix_to_kiwi(transform)),
        ]));
        let saved = preserved.saved_geometry[&WireGuid::new(1, 20)];
        assert_eq!((saved.size_x, saved.size_y), (0.0, 24.0));
        assert_eq!(saved.transform, moved_to(0.0, 9.0));
    }
}
