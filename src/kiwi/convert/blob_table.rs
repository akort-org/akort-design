use std::collections::{BTreeMap, BTreeSet};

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
    DerivedTextSnapshot, FieldPresenceMask, FontFaceData, FontSpec, LineHeight, PreservedFigData,
    SavedLayoutGeometry, ShapedText, TextData, WireGuid, normalize_f32,
};
use crate::kiwi::schema_table::{
    KiwiFieldType, KiwiSchema, KiwiValue, json_to_kiwi_for_field, json_to_kiwi_for_type,
    kiwi_to_json,
};
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::text::font_name_to_kiwi;
use super::utf::{
    extract_plugin_and_shared_data, matrix_from_kiwi, sha256_hex, utf8_offset_to_utf16,
    vector_from_kiwi, vector_to_kiwi,
};
use super::{INVALIDATED_STALE_UNMODELED_FIELDS, MODELED_NODE_CHANGE_FIELDS};

pub(super) fn push_budgeted_vec<T>(
    vec: &mut Vec<T>,
    value: T,
    budget: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    let limit_overflow = || DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: u64::MAX,
        max: budget.limit_bytes() as u64,
    };
    let old_cap = vec.capacity();
    if vec.len() == old_cap {
        let next_cap = if old_cap == 0 {
            4
        } else {
            old_cap.checked_mul(2).ok_or_else(limit_overflow)?
        };
        let delta = (next_cap - old_cap)
            .checked_mul(std::mem::size_of::<T>())
            .ok_or_else(limit_overflow)?;
        reserve_additional(budget, res, delta)?;
        vec.reserve_exact(next_cap - vec.len());
        if vec.capacity() > next_cap {
            let extra = (vec.capacity() - next_cap)
                .checked_mul(std::mem::size_of::<T>())
                .ok_or_else(limit_overflow)?;
            reserve_additional(budget, res, extra)?;
        }
    }
    vec.push(value);
    Ok(())
}

pub(super) fn push_budgeted_rule(
    vec: &mut Vec<String>,
    rule: &str,
    budget: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    reserve_additional(budget, res, rule.len())?;
    let mut owned = String::with_capacity(rule.len());
    owned.push_str(rule);
    if owned.capacity() > rule.len() {
        reserve_additional(budget, res, owned.capacity() - rule.len())?;
    }
    push_budgeted_vec(vec, owned, budget, res)
}

pub(super) fn push_budgeted_string_pair(
    vec: &mut Vec<(String, u32)>,
    rule: &str,
    bidx: u32,
    budget: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    reserve_additional(budget, res, rule.len())?;
    let mut owned = String::with_capacity(rule.len());
    owned.push_str(rule);
    if owned.capacity() > rule.len() {
        reserve_additional(budget, res, owned.capacity() - rule.len())?;
    }
    push_budgeted_vec(vec, (owned, bidx), budget, res)
}

pub(super) fn estimate_json_bytes(val: &serde_json::Value) -> usize {
    match val {
        serde_json::Value::Null | serde_json::Value::Bool(_) => 8,
        serde_json::Value::Number(_) => 16,
        serde_json::Value::String(s) => std::mem::size_of::<String>().saturating_add(s.len()),
        serde_json::Value::Array(items) => std::mem::size_of::<Vec<serde_json::Value>>()
            .saturating_add(
                items
                    .iter()
                    .map(estimate_json_bytes)
                    .fold(0_usize, usize::saturating_add),
            ),
        serde_json::Value::Object(map) => map.iter().fold(32_usize, |acc, (k, v)| {
            acc.saturating_add(std::mem::size_of::<String>())
                .saturating_add(k.len())
                .saturating_add(estimate_json_bytes(v))
        }),
    }
}

pub(super) fn estimate_kiwi_json_bytes(val: &KiwiValue) -> usize {
    match val {
        KiwiValue::Null | KiwiValue::Bool(_) | KiwiValue::Byte(_) => 8,
        KiwiValue::Int(_)
        | KiwiValue::Uint(_)
        | KiwiValue::Int64(_)
        | KiwiValue::Uint64(_)
        | KiwiValue::Float(_) => 16,
        KiwiValue::String(s) => std::mem::size_of::<String>().saturating_add(s.len()),
        KiwiValue::Bytes(bytes) => {
            64_usize.saturating_add(bytes.len().div_ceil(3).saturating_mul(4))
        }
        KiwiValue::Enum(name, _) => std::mem::size_of::<String>()
            .saturating_add(name.len())
            .saturating_add(16),
        KiwiValue::Array(items) => std::mem::size_of::<Vec<serde_json::Value>>().saturating_add(
            items
                .iter()
                .map(estimate_kiwi_json_bytes)
                .fold(0_usize, usize::saturating_add),
        ),
        KiwiValue::Object(map) => map.iter().fold(32_usize, |acc, (k, v)| {
            acc.saturating_add(std::mem::size_of::<String>())
                .saturating_add(k.len())
                .saturating_add(estimate_kiwi_json_bytes(v))
        }),
    }
}

pub(super) fn estimate_kiwi_encoded_bytes(val: &KiwiValue) -> usize {
    match val {
        KiwiValue::Null => 0,
        KiwiValue::Bool(_) | KiwiValue::Byte(_) => 1,
        KiwiValue::Int(_) | KiwiValue::Uint(_) | KiwiValue::Float(_) | KiwiValue::Enum(_, _) => 5,
        KiwiValue::Int64(_) | KiwiValue::Uint64(_) => 10,
        KiwiValue::String(s) => s.len().saturating_add(1),
        KiwiValue::Bytes(bytes) => bytes.len().saturating_add(5),
        KiwiValue::Array(items) => 5_usize.saturating_add(
            items
                .iter()
                .map(estimate_kiwi_encoded_bytes)
                .fold(0_usize, usize::saturating_add),
        ),
        KiwiValue::Object(map) => 1_usize.saturating_add(map.values().fold(0_usize, |acc, v| {
            acc.saturating_add(2)
                .saturating_add(estimate_kiwi_encoded_bytes(v))
        })),
    }
}

pub(super) fn push_raw_node_change(
    map: &mut BTreeMap<WireGuid, serde_json::Value>,
    guid: WireGuid,
    raw_json: serde_json::Value,
) {
    match map.entry(guid) {
        std::collections::btree_map::Entry::Vacant(e) => {
            e.insert(raw_json);
        }
        std::collections::btree_map::Entry::Occupied(mut e) => {
            let slot = e.get_mut();
            if let serde_json::Value::Array(arr) = slot {
                arr.push(raw_json);
            } else {
                let first = std::mem::replace(slot, serde_json::Value::Null);
                *slot = serde_json::Value::Array(vec![first, raw_json]);
            }
        }
    }
}

pub(super) fn raw_nc_records(val: &serde_json::Value) -> Vec<&serde_json::Value> {
    match val {
        serde_json::Value::Array(arr) => arr.iter().collect(),
        serde_json::Value::Object(_) => vec![val],
        _ => Vec::new(),
    }
}

pub(super) fn primary_raw_nc(val: &serde_json::Value) -> Option<&serde_json::Value> {
    match val {
        serde_json::Value::Object(_) => Some(val),
        serde_json::Value::Array(arr) => arr
            .iter()
            .rev()
            .find(|v| v.get("phase").and_then(serde_json::Value::as_str) != Some("REMOVED"))
            .or_else(|| arr.last()),
        _ => None,
    }
}

pub(super) fn emit_raw_records_for_guid(
    schema: &KiwiSchema,
    preserved: Option<&PreservedFigData>,
    guid: WireGuid,
    primary_nc: KiwiValue,
    out: &mut Vec<KiwiValue>,
) {
    let Some(serde_json::Value::Array(arr)) = preserved.and_then(|p| p.raw_node_changes.get(&guid))
    else {
        out.push(primary_nc);
        return;
    };
    if arr.is_empty() {
        out.push(primary_nc);
        return;
    }
    let primary_idx = arr
        .iter()
        .rposition(|v| v.get("phase").and_then(serde_json::Value::as_str) != Some("REMOVED"))
        .unwrap_or(arr.len() - 1);
    let mut primary_slot = Some(primary_nc);
    for (idx, rec_json) in arr.iter().enumerate() {
        if idx == primary_idx {
            if let Some(pnc) = primary_slot.take() {
                out.push(pnc);
            }
        } else if let Ok(companion) = json_to_kiwi_for_type(
            schema,
            &KiwiFieldType::Named("NodeChange".to_owned()),
            rec_json,
            0,
        ) {
            out.push(companion);
        }
    }
    if let Some(pnc) = primary_slot {
        out.push(pnc);
    }
}

pub(super) fn capture_preserved_fields(
    nc: &KiwiValue,
    guid: WireGuid,
    preserved: &mut PreservedFigData,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    let Some(obj) = nc.as_object() else {
        return Ok(());
    };
    if !preserved.raw_node_changes.contains_key(&guid) {
        let pre_est = estimate_kiwi_json_bytes(nc);
        reserve_additional(budget, reservation, pre_est)?;
        let raw_json = kiwi_to_json(nc);
        let actual = estimate_json_bytes(&raw_json);
        if actual > pre_est {
            reserve_additional(budget, reservation, actual - pre_est)?;
        }
        push_raw_node_change(&mut preserved.raw_node_changes, guid, raw_json);
    }
    let modeled_set: BTreeSet<&str> = MODELED_NODE_CHANGE_FIELDS.iter().copied().collect();
    let mut present_fields = BTreeSet::new();
    let mut unmodeled = BTreeMap::new();
    for (k, v) in obj {
        present_fields.insert(k.clone());
        if !modeled_set.contains(k.as_str()) {
            let pre_est = k.len().saturating_add(estimate_kiwi_json_bytes(v));
            reserve_additional(budget, reservation, pre_est)?;
            let jv = kiwi_to_json(v);
            let actual = k.len().saturating_add(estimate_json_bytes(&jv));
            if actual > pre_est {
                reserve_additional(budget, reservation, actual - pre_est)?;
            }
            unmodeled.insert(k.clone(), jv);
        }
    }
    let mut omitted_fields = BTreeSet::new();
    for &field in MODELED_NODE_CHANGE_FIELDS {
        if !present_fields.contains(field) {
            omitted_fields.insert(field.to_owned());
        }
    }
    preserved.node_field_presence.insert(
        guid,
        FieldPresenceMask {
            present_fields,
            omitted_fields,
        },
    );
    if !unmodeled.is_empty() {
        preserved.node_unmodeled_fields.insert(guid, unmodeled);
    }
    if let Some(dt) = obj.get("derivedTextData") {
        let mut glyph_blobs = Vec::new();
        if let Some(glyphs) = dt.field("glyphs").and_then(KiwiValue::as_array) {
            for g in glyphs {
                if let Some(idx) = g.field("commandsBlob").and_then(KiwiValue::as_u32) {
                    glyph_blobs.push(idx);
                }
            }
        }
        let pre_est = estimate_kiwi_json_bytes(dt);
        reserve_additional(budget, reservation, pre_est)?;
        let dt_json = kiwi_to_json(dt);
        let actual = estimate_json_bytes(&dt_json);
        if actual > pre_est {
            reserve_additional(budget, reservation, actual - pre_est)?;
        }
        preserved.derived_text.insert(
            guid,
            DerivedTextSnapshot {
                raw_json: dt_json,
                glyph_blobs,
            },
        );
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
        preserved.saved_geometry.insert(
            guid,
            SavedLayoutGeometry {
                size_x,
                size_y,
                transform,
            },
        );
    }
    let (plugins, shared) = extract_plugin_and_shared_data(nc);
    if !plugins.is_empty() {
        preserved.plugin_data.insert(guid, plugins);
    }
    if !shared.is_empty() {
        preserved.shared_plugin_data.insert(guid, shared);
    }
    Ok(())
}

pub(super) fn apply_preserved_unmodeled(
    map: &mut BTreeMap<String, KiwiValue>,
    preserved: Option<&PreservedFigData>,
    guid: WireGuid,
    invalidated: bool,
    schema: &KiwiSchema,
) {
    let Some(unmodeled) = preserved.and_then(|p| p.node_unmodeled_fields.get(&guid)) else {
        return;
    };
    for (field_name, json_val) in unmodeled {
        if map.contains_key(field_name)
            || (invalidated && INVALIDATED_STALE_UNMODELED_FIELDS.contains(&field_name.as_str()))
        {
            continue;
        }
        if let Some(field) = schema.field_of("NodeChange", field_name)
            && let Ok(val) = json_to_kiwi_for_field(schema, field, json_val)
        {
            map.insert(field_name.clone(), val);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum BlobBytesLookup<'b> {
    Raw(&'b [&'b [u8]]),
    Owned(&'b [Vec<u8>]),
}

impl<'b> BlobBytesLookup<'b> {
    pub(super) fn get(&self, idx: usize) -> Option<&'b [u8]> {
        match self {
            Self::Raw(slice) => slice.get(idx).copied(),
            Self::Owned(slice) => slice.get(idx).map(Vec::as_slice),
        }
    }
}

pub(super) struct GuidAllocator {
    used: BTreeSet<WireGuid>,
}

impl GuidAllocator {
    pub(super) fn new() -> Self {
        Self {
            used: BTreeSet::new(),
        }
    }

    pub(super) fn reserve(&mut self, guid: WireGuid) {
        self.used.insert(guid);
    }

    pub(super) fn alloc_deterministic(&mut self, key: &str, session_id: u32) -> WireGuid {
        let digest = Sha256::digest(key.as_bytes());
        let mut local_id =
            u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]) & 0x7fff_ffff;
        if local_id == 0 {
            local_id = 1;
        }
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

pub(super) struct BlobTable {
    pub(super) blobs: Vec<Vec<u8>>,
    by_hash: BTreeMap<String, u32>,
    max_node_changes: usize,
}

impl BlobTable {
    pub(super) fn new(
        preserved: Option<&PreservedFigData>,
        budget: &RequestMemoryBudget,
        max_node_changes: usize,
    ) -> DesignResult<(Self, MemoryReservation)> {
        let mut blobs = Vec::new();
        let mut by_hash = BTreeMap::new();
        let mut reservation = budget.try_reserve(0)?;
        if let Some(p) = preserved
            && !p.blobs.is_empty()
        {
            let max_idx = *p.blobs.keys().next_back().unwrap_or(&0) as usize;
            let len = max_idx.checked_add(1).ok_or(DesignError::LimitExceeded {
                limit: "MAX_NODE_CHANGES",
                actual: u64::MAX,
                max: max_node_changes as u64,
            })?;
            if len > max_node_changes {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_NODE_CHANGES",
                    actual: len as u64,
                    max: max_node_changes as u64,
                });
            }
            let table_bytes = len.checked_mul(std::mem::size_of::<Vec<u8>>()).ok_or(
                DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    actual: u64::MAX,
                    max: budget.limit_bytes() as u64,
                },
            )?;
            reserve_additional(budget, &mut reservation, table_bytes)?;
            blobs.resize_with(len, Vec::new);
            for (&idx, raw_ref) in &p.blobs {
                let est_decoded = (raw_ref.bytes_b64.len() / 4)
                    .saturating_mul(3)
                    .saturating_add(3);
                if est_decoded > budget.remaining_bytes() {
                    return Err(DesignError::LimitExceeded {
                        limit: "MAX_PEAK_REQUEST_BYTES",
                        actual: budget.current_bytes().saturating_add(est_decoded) as u64,
                        max: budget.limit_bytes() as u64,
                    });
                }
                let bytes = BASE64_STANDARD.decode(&raw_ref.bytes_b64).map_err(|err| {
                    DesignError::Codec(format!("invalid preserved blob base64: {err}"))
                })?;
                reserve_additional(budget, &mut reservation, bytes.len())?;
                let hash = sha256_hex(&bytes);
                by_hash.entry(hash).or_insert(idx);
                blobs[idx as usize] = bytes;
            }
        }
        Ok((
            Self {
                blobs,
                by_hash,
                max_node_changes,
            },
            reservation,
        ))
    }

    pub(super) fn add(
        &mut self,
        bytes: Vec<u8>,
        budget: &RequestMemoryBudget,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<u32> {
        let hash = sha256_hex(&bytes);
        if let Some(&idx) = self.by_hash.get(&hash) {
            return Ok(idx);
        }
        if self.blobs.len() >= self.max_node_changes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_NODE_CHANGES",
                actual: self.blobs.len().saturating_add(1) as u64,
                max: self.max_node_changes as u64,
            });
        }
        reserve_additional(
            budget,
            reservation,
            bytes.len().saturating_add(std::mem::size_of::<Vec<u8>>()),
        )?;
        let idx = u32::try_from(self.blobs.len())
            .map_err(|_| DesignError::Codec("blob table index exceeds u32::MAX".to_owned()))?;
        self.by_hash.insert(hash, idx);
        self.blobs.push(bytes);
        Ok(idx)
    }

    pub(super) fn into_kiwi_array(self) -> KiwiValue {
        let items = self
            .blobs
            .into_iter()
            .map(|bytes| {
                let mut obj = BTreeMap::new();
                obj.insert("bytes".to_owned(), KiwiValue::Bytes(bytes));
                KiwiValue::Object(obj)
            })
            .collect();
        KiwiValue::Array(items)
    }
}

struct KiwiGlyphOutlinePen {
    buf: Vec<u8>,
    has_drawing_cmd: bool,
}

impl OutlinePen for KiwiGlyphOutlinePen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.buf.push(1);
        self.buf.extend_from_slice(&normalize_f32(x).to_le_bytes());
        self.buf.extend_from_slice(&normalize_f32(-y).to_le_bytes());
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.has_drawing_cmd = true;
        self.buf.push(2);
        self.buf.extend_from_slice(&normalize_f32(x).to_le_bytes());
        self.buf.extend_from_slice(&normalize_f32(-y).to_le_bytes());
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.has_drawing_cmd = true;
        self.buf.push(3);
        self.buf
            .extend_from_slice(&normalize_f32(cx0).to_le_bytes());
        self.buf
            .extend_from_slice(&normalize_f32(-cy0).to_le_bytes());
        self.buf.extend_from_slice(&normalize_f32(x).to_le_bytes());
        self.buf.extend_from_slice(&normalize_f32(-y).to_le_bytes());
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.has_drawing_cmd = true;
        self.buf.push(4);
        self.buf
            .extend_from_slice(&normalize_f32(cx0).to_le_bytes());
        self.buf
            .extend_from_slice(&normalize_f32(-cy0).to_le_bytes());
        self.buf
            .extend_from_slice(&normalize_f32(cx1).to_le_bytes());
        self.buf
            .extend_from_slice(&normalize_f32(-cy1).to_le_bytes());
        self.buf.extend_from_slice(&normalize_f32(x).to_le_bytes());
        self.buf.extend_from_slice(&normalize_f32(-y).to_le_bytes());
    }

    fn close(&mut self) {
        self.buf.push(0);
    }
}

pub(super) fn build_derived_text_from_shaped(
    text: &TextData,
    shaped: &ShapedText,
    font_faces: &BTreeMap<String, FontFaceData>,
    blobs: &mut BlobTable,
    budget: &RequestMemoryBudget,
    blobs_reservation: &mut MemoryReservation,
) -> DesignResult<KiwiValue> {
    let mut dt = BTreeMap::new();
    dt.insert(
        "layoutSize".to_owned(),
        vector_to_kiwi(shaped.metrics.width, shaped.metrics.height),
    );

    let u16_len = text.content.encode_utf16().count();
    let mut logical_offsets = vec![0.0_f32; u16_len];
    let mut glyph_blob_cache: BTreeMap<(String, u32, u16, u16), Option<u32>> = BTreeMap::new();

    let mut baselines = Vec::new();
    let mut glyphs = Vec::new();
    let mut derived_lines = Vec::new();
    let mut seen_fonts = BTreeSet::new();
    let mut font_meta = Vec::new();

    // Group shaped runs by quantized line_y so multi-run lines share one Baseline.
    let mut line_groups: BTreeMap<i64, Vec<&crate::ir::ShapedGlyphRun>> = BTreeMap::new();
    for run in &shaped.runs {
        let key = (run.line_y * 100.0).round() as i64;
        line_groups.entry(key).or_default().push(run);
    }

    let default_line_height = match text.default_style.line_height {
        LineHeight::Pixels(px) => px,
        LineHeight::Percent(pct) => text.default_style.font_size * (pct / 100.0),
        LineHeight::Auto => (text.default_style.font_size * 1.2).max(1.0),
    };

    for runs in line_groups.values() {
        let first_run = runs[0];
        let mut first_char_u16 = u32::MAX;
        let mut end_char_u16 = 0_u32;
        let mut line_x = f32::INFINITY;
        let mut line_width = 0.0_f32;

        for run in runs {
            line_x = line_x.min(run.x);
            line_width += run.width;

            let face_opt = font_faces.get(&run.face_id);
            let face_index = face_opt.map_or(run.face_index, |f| {
                if f.face_index != 0 {
                    f.face_index
                } else {
                    run.face_index
                }
            });
            let font_ref = face_opt.and_then(|f| FontRef::from_index(&f.bytes, face_index).ok());
            let location_opt = font_ref.as_ref().map(|fr| {
                fr.axes().location([
                    (Tag::new(b"wght"), f32::from(run.font_weight)),
                    (Tag::new(b"opsz"), run.font_size),
                ])
            });
            let outlines_opt = font_ref.as_ref().map(|fr| fr.outline_glyphs());

            let font_key = (
                run.font_family.clone(),
                run.font_weight,
                run.font_italic,
                run.face_id.clone(),
            );
            if seen_fonts.insert(font_key) {
                let matched_style = if run.font_family == text.default_style.font.family
                    && run.font_weight == text.default_style.font.weight
                    && run.font_italic == text.default_style.font.italic
                    && !text.default_style.font.style.is_empty()
                {
                    text.default_style.font.style.clone()
                } else {
                    text.runs
                        .iter()
                        .find(|r| {
                            r.style.font.family == run.font_family
                                && r.style.font.weight == run.font_weight
                                && r.style.font.italic == run.font_italic
                                && !r.style.font.style.is_empty()
                        })
                        .map(|r| r.style.font.style.clone())
                        .unwrap_or_default()
                };
                let spec = FontSpec {
                    family: run.font_family.clone(),
                    style: matched_style,
                    weight: run.font_weight,
                    italic: run.font_italic,
                };
                let mut fm = BTreeMap::new();
                fm.insert("key".to_owned(), font_name_to_kiwi(&spec));
                fm.insert("fontLineHeight".to_owned(), KiwiValue::Float(1.2));
                if let Some(face) = face_opt {
                    let digest = Sha256::digest(&face.bytes);
                    fm.insert(
                        "fontDigest".to_owned(),
                        KiwiValue::Bytes(digest[..20].to_vec()),
                    );
                }
                fm.insert(
                    "fontStyle".to_owned(),
                    KiwiValue::enum_named(if run.font_italic { "ITALIC" } else { "NORMAL" }),
                );
                fm.insert(
                    "fontWeight".to_owned(),
                    KiwiValue::Int(i32::from(run.font_weight)),
                );
                font_meta.push(KiwiValue::Object(fm));
            }

            for g in &run.glyphs {
                let u16_idx = utf8_offset_to_utf16(&text.content, g.cluster as usize);
                first_char_u16 = first_char_u16.min(u16_idx as u32);
                end_char_u16 = end_char_u16.max((u16_idx + 1) as u32);
                if u16_idx < logical_offsets.len() {
                    logical_offsets[u16_idx] = (g.x - run.x).max(0.0);
                }
                let advance_em = if run.font_size > 0.0 {
                    g.x_advance / run.font_size
                } else {
                    0.0
                };
                let cache_key = (run.face_id.clone(), face_index, run.font_weight, g.glyph_id);
                let blob_idx_opt = if let Some(&cached) = glyph_blob_cache.get(&cache_key) {
                    cached
                } else {
                    let computed = if let (Some(outlines), Some(location)) =
                        (outlines_opt.as_ref(), location_opt.as_ref())
                        && let Some(outline_glyph) = outlines.get(GlyphId::from(g.glyph_id))
                    {
                        let mut pen = KiwiGlyphOutlinePen {
                            buf: Vec::new(),
                            has_drawing_cmd: false,
                        };
                        if outline_glyph
                            .draw(
                                DrawSettings::unhinted(SkrifaSize::new(1.0), location),
                                &mut pen,
                            )
                            .is_ok()
                            && pen.has_drawing_cmd
                            && !pen.buf.is_empty()
                        {
                            Some(blobs.add(pen.buf, budget, blobs_reservation)?)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    glyph_blob_cache.insert(cache_key, computed);
                    computed
                };
                let mut gm = BTreeMap::new();
                if let Some(blob_idx) = blob_idx_opt {
                    gm.insert("commandsBlob".to_owned(), KiwiValue::Uint(blob_idx));
                }
                gm.insert("position".to_owned(), vector_to_kiwi(g.x, g.y));
                gm.insert("fontSize".to_owned(), KiwiValue::Float(run.font_size));
                gm.insert("firstCharacter".to_owned(), KiwiValue::Uint(u16_idx as u32));
                gm.insert("advance".to_owned(), KiwiValue::Float(advance_em));
                gm.insert("rotation".to_owned(), KiwiValue::Float(0.0));
                glyphs.push(KiwiValue::Object(gm));
            }
        }

        if first_char_u16 == u32::MAX {
            first_char_u16 = 0;
        }
        if !line_x.is_finite() {
            line_x = 0.0;
        }
        let ascent = shaped
            .metrics
            .baseline
            .max(default_line_height - first_run.font_size * 0.2)
            .max(0.0);
        let mut bm = BTreeMap::new();
        bm.insert(
            "position".to_owned(),
            vector_to_kiwi(line_x, first_run.line_y + ascent),
        );
        bm.insert("width".to_owned(), KiwiValue::Float(line_width));
        bm.insert("lineY".to_owned(), KiwiValue::Float(first_run.line_y));
        bm.insert(
            "lineHeight".to_owned(),
            KiwiValue::Float(default_line_height),
        );
        bm.insert("lineAscent".to_owned(), KiwiValue::Float(ascent));
        bm.insert("firstCharacter".to_owned(), KiwiValue::Uint(first_char_u16));
        bm.insert(
            "endCharacter".to_owned(),
            KiwiValue::Uint(end_char_u16.min(u16_len as u32)),
        );
        baselines.push(KiwiValue::Object(bm));

        let mut dl = BTreeMap::new();
        dl.insert("directionality".to_owned(), KiwiValue::enum_named("LTR"));
        derived_lines.push(KiwiValue::Object(dl));
    }

    if font_meta.is_empty() {
        let mut fm = BTreeMap::new();
        fm.insert(
            "key".to_owned(),
            font_name_to_kiwi(&text.default_style.font),
        );
        fm.insert("fontLineHeight".to_owned(), KiwiValue::Float(1.2));
        fm.insert(
            "fontStyle".to_owned(),
            KiwiValue::enum_named(if text.default_style.font.italic {
                "ITALIC"
            } else {
                "NORMAL"
            }),
        );
        fm.insert(
            "fontWeight".to_owned(),
            KiwiValue::Int(i32::from(text.default_style.font.weight)),
        );
        font_meta.push(KiwiValue::Object(fm));
    }

    dt.insert("baselines".to_owned(), KiwiValue::Array(baselines));
    dt.insert("glyphs".to_owned(), KiwiValue::Array(glyphs));
    dt.insert("fontMetaData".to_owned(), KiwiValue::Array(font_meta));
    dt.insert(
        "truncationStartIndex".to_owned(),
        KiwiValue::Int(if shaped.truncated { u16_len as i32 } else { -1 }),
    );
    dt.insert(
        "truncatedHeight".to_owned(),
        KiwiValue::Float(if shaped.truncated {
            shaped.metrics.height
        } else {
            -1.0
        }),
    );
    dt.insert(
        "logicalIndexToCharacterOffsetMap".to_owned(),
        KiwiValue::Array(logical_offsets.into_iter().map(KiwiValue::Float).collect()),
    );
    dt.insert("derivedLines".to_owned(), KiwiValue::Array(derived_lines));
    Ok(KiwiValue::Object(dt))
}
