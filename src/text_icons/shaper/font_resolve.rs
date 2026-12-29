use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::sync::Arc;

use cosmic_text::{
    Attrs, Family, FeatureTag, FontFeatures, FontSystem, Metrics, Style, UnderlineStyle, Weight,
    fontdb,
    skrifa::{FontRef, MetadataProvider, Tag, raw::TableProvider},
};
use sha2::{Digest as _, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};
use crate::ir::{
    CapabilityDiagnostic, LetterSpacing, TextCase, TextData, TextDecoration, TextStyle, WEIGHT_AXIS,
};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::font_metrics::{FontHeights, UNKNOWN_LINE_HEIGHT};
use super::truncate::floor_char_boundary;

pub(super) fn push_diagnostic_dedup(
    out: &mut Vec<CapabilityDiagnostic>,
    code: &str,
    message: String,
) {
    if out
        .iter()
        .any(|diag| diag.code == code && diag.message == message)
    {
        return;
    }
    out.push(CapabilityDiagnostic {
        code: code.to_owned(),
        node_id: None,
        message,
    });
}

#[derive(Default)]
pub(super) struct ShapingDiagnostics {
    pub(super) entries: Vec<CapabilityDiagnostic>,
    reported_family_fallbacks: BTreeSet<String>,
}

impl ShapingDiagnostics {
    pub(super) fn push(&mut self, code: &str, message: String) {
        push_diagnostic_dedup(&mut self.entries, code, message);
    }

    pub(super) fn record_family_fallback(&mut self, requested_family: &str, resolved_family: &str) {
        self.reported_family_fallbacks
            .insert(requested_family.to_ascii_lowercase());
        self.push(
            "FontFamilyFallback",
            format!(
                "requested font family '{requested_family}' resolved to fallback family '{resolved_family}'"
            ),
        );
    }

    pub(super) fn has_reported_family_fallback(&self, requested_family: &str) -> bool {
        self.reported_family_fallbacks
            .contains(&requested_family.to_ascii_lowercase())
    }
}

#[derive(Debug, Clone)]
pub(super) struct FaceEntry {
    pub(super) face_id: String,
    pub(super) family: String,
    pub(super) families: Vec<String>,
    pub(super) face_index: u32,
    pub(super) weight: u16,
    pub(super) weight_range: Option<(u16, u16)>,
    pub(super) italic: bool,
    pub(super) supports_italic: bool,
    /// The substitutions the face has among `smcp` and `c2sc`.
    small_caps: Vec<[u8; 4]>,
    axes_probed: bool,
}

impl FaceEntry {
    pub(super) fn matches_family(&self, requested: &str) -> bool {
        self.families
            .iter()
            .any(|name| name.eq_ignore_ascii_case(requested))
    }

    pub(super) fn resolved_weight(&self, requested_weight: u16) -> u16 {
        match self.weight_range {
            Some((min_w, max_w)) => requested_weight.clamp(min_w, max_w),
            None => self.weight,
        }
    }

    pub(super) fn italic_mismatch(&self, requested_italic: bool) -> bool {
        requested_italic != self.italic && !(requested_italic && self.supports_italic)
    }

    /// Whether `case` asks for small capitals that the face does not have.
    pub(super) fn lacks_small_caps(&self, case: TextCase) -> bool {
        small_caps_features(case)
            .iter()
            .any(|tag| !self.small_caps.contains(tag))
    }
}

struct FaceRegistrationMeta {
    id: fontdb::ID,
    ps_name: String,
    family: String,
    families: Vec<String>,
    face_index: u32,
    weight: u16,
    italic: bool,
}

/// Styles whose line height is kept.
const MAX_LINE_HEIGHTS: usize = 1024;

/// `source` tells kinds of shapers apart; `fingerprint` covers the font directories.
pub(super) fn initial_font_hasher(source: &[u8], fingerprint: Option<&str>) -> Sha256 {
    let mut hasher = Sha256::new();
    hasher.update(b"font_state:v1\0");
    hasher.update(source);
    hasher.update(b"\0");
    if let Some(fingerprint) = fingerprint {
        hasher.update((fingerprint.len() as u64).to_le_bytes());
        hasher.update(fingerprint.as_bytes());
    }
    hasher
}

pub(super) struct ShaperState {
    pub(super) font_system: FontSystem,
    pub(super) faces_by_db_id: HashMap<fontdb::ID, FaceEntry>,
    pub(super) db_id_by_face_id: HashMap<String, fontdb::ID>,
    pub(super) retained_font_bytes: usize,
    pub(super) budget: Option<RequestMemoryBudget>,
    pub(super) font_reservations: Vec<MemoryReservation>,
    font_generation: u64,
    font_hasher: Sha256,
    /// Natural line heights by family, weight and italic.
    line_heights: HashMap<(String, u16, bool), f32>,
}

impl ShaperState {
    /// The height of a line of the font of `style` in font sizes, before anyone sets another.
    pub(super) fn natural_line_height(&mut self, style: &TextStyle) -> f32 {
        let font = &style.font;
        let key = (font.family.clone(), font.weight, font.italic);
        if let Some(height) = self.line_heights.get(&key) {
            return *height;
        }
        let db = self.font_system.db();
        let attrs = build_attrs(db, style, 0, 1.0, 1.0);
        let families = [attrs.family, Family::SansSerif];
        let query = fontdb::Query {
            families: &families,
            weight: attrs.weight,
            stretch: attrs.stretch,
            style: attrs.style,
        };
        let heights = db.query(&query).and_then(|id| {
            let of_font = |bytes: &[u8], index| {
                FontHeights::of(&FontRef::from_index(bytes, index).ok()?, font.weight)
            };
            db.with_face_data(id, of_font).flatten()
        });
        let height = heights.map_or(UNKNOWN_LINE_HEIGHT, |heights| heights.line);
        if self.line_heights.len() >= MAX_LINE_HEIGHTS {
            self.line_heights.clear();
        }
        self.line_heights.insert(key, height);
        height
    }

    pub(super) fn from_db(
        db: fontdb::Database,
        retained_font_bytes: usize,
        budget: Option<RequestMemoryBudget>,
        font_reservations: Vec<MemoryReservation>,
        font_hasher: Sha256,
    ) -> Self {
        let font_system = FontSystem::new_with_locale_and_db("en-US".to_owned(), db);
        let mut state = Self {
            font_system,
            faces_by_db_id: HashMap::new(),
            db_id_by_face_id: HashMap::new(),
            retained_font_bytes,
            budget,
            font_reservations,
            font_generation: 0,
            font_hasher,
            line_heights: HashMap::new(),
        };
        state.register_all_faces();
        state
    }

    pub(super) fn font_state(&self) -> super::FontState {
        super::FontState {
            generation: self.font_generation,
            digest: hex::encode(self.font_hasher.clone().finalize()),
        }
    }

    pub(super) fn next_font_generation(&self) -> DesignResult<u64> {
        self.font_generation
            .checked_add(1)
            .ok_or_else(|| DesignError::Internal("font generation overflow".to_owned()))
    }

    pub(super) fn record_runtime_font(&mut self, bytes: &[u8], next_generation: u64) {
        self.font_hasher.update(b"runtime\0");
        self.font_hasher.update((bytes.len() as u64).to_le_bytes());
        self.font_hasher.update(bytes);
        self.font_generation = next_generation;
        // A style may have been measured with the face that stood in for this one.
        self.line_heights.clear();
        // Rebuild FontSystem over the updated DB so its monospace index and internal caches stay current.
        let placeholder =
            FontSystem::new_with_locale_and_db(String::new(), fontdb::Database::new());
        let (locale, db) =
            std::mem::replace(&mut self.font_system, placeholder).into_locale_and_db();
        self.font_system = FontSystem::new_with_locale_and_db(locale, db);
    }

    fn register_all_faces(&mut self) {
        let mut infos: Vec<FaceRegistrationMeta> = self
            .font_system
            .db()
            .faces()
            .map(|face| {
                let families: Vec<String> =
                    face.families.iter().map(|(name, _)| name.clone()).collect();
                let family = families.first().cloned().unwrap_or_default();
                let italic = matches!(face.style, Style::Italic | Style::Oblique);
                FaceRegistrationMeta {
                    id: face.id,
                    ps_name: face.post_script_name.clone(),
                    family,
                    families,
                    face_index: face.index,
                    weight: face.weight.0,
                    italic,
                }
            })
            .collect();

        infos.sort_by(|a, b| {
            a.family
                .cmp(&b.family)
                .then_with(|| a.face_index.cmp(&b.face_index))
                .then_with(|| a.ps_name.cmp(&b.ps_name))
                .then_with(|| a.weight.cmp(&b.weight))
                .then_with(|| a.italic.cmp(&b.italic))
                .then_with(|| a.id.cmp(&b.id))
        });

        for meta in infos {
            self.register_face_meta(meta);
        }
    }

    pub(super) fn register_face_by_id(&mut self, id: fontdb::ID) -> Option<String> {
        if let Some(existing) = self.faces_by_db_id.get(&id) {
            return Some(existing.face_id.clone());
        }
        let meta = {
            let face = self.font_system.db().face(id)?;
            let families: Vec<String> =
                face.families.iter().map(|(name, _)| name.clone()).collect();
            let family = families.first().cloned().unwrap_or_default();
            let italic = matches!(face.style, Style::Italic | Style::Oblique);
            FaceRegistrationMeta {
                id,
                ps_name: face.post_script_name.clone(),
                family,
                families,
                face_index: face.index,
                weight: face.weight.0,
                italic,
            }
        };
        Some(self.register_face_meta(meta))
    }

    pub(super) fn ensure_face_axes(&mut self, id: fontdb::ID) {
        if self
            .faces_by_db_id
            .get(&id)
            .is_none_or(|entry| entry.axes_probed)
        {
            return;
        }
        let (weight_range, has_italic_axis) =
            inspect_face_variation_axes(self.font_system.db(), id);
        let small_caps = face_small_caps(self.font_system.db(), id);
        if let Some(entry) = self.faces_by_db_id.get_mut(&id) {
            entry.small_caps = small_caps;
            entry.weight_range = weight_range;
            entry.supports_italic = entry.italic || has_italic_axis;
            entry.axes_probed = true;
        }
    }

    fn register_face_meta(&mut self, meta: FaceRegistrationMeta) -> String {
        if let Some(existing) = self.faces_by_db_id.get(&meta.id) {
            return existing.face_id.clone();
        }
        let base_slug = if meta.ps_name.trim().is_empty() {
            slugify(&meta.family)
        } else {
            slugify(&meta.ps_name)
        };
        let mut candidate = format!("{base_slug}#{}", meta.face_index);
        let mut suffix = 2usize;
        while self.db_id_by_face_id.contains_key(&candidate) {
            candidate = format!("{base_slug}-{suffix}#{}", meta.face_index);
            suffix += 1;
        }
        let entry = FaceEntry {
            face_id: candidate.clone(),
            family: meta.family,
            families: meta.families,
            face_index: meta.face_index,
            weight: meta.weight,
            weight_range: None,
            italic: meta.italic,
            supports_italic: meta.italic,
            small_caps: Vec::new(),
            axes_probed: false,
        };
        self.db_id_by_face_id.insert(candidate.clone(), meta.id);
        self.faces_by_db_id.insert(meta.id, entry);
        candidate
    }
}

fn inspect_face_variation_axes(
    db: &fontdb::Database,
    id: fontdb::ID,
) -> (Option<(u16, u16)>, bool) {
    db.with_face_data(id, |bytes, face_index| {
        let Ok(font_ref) = FontRef::from_index(bytes, face_index) else {
            return (None, false);
        };
        let axes = font_ref.axes();
        let weight_range = axes.get_by_tag(Tag::new(b"wght")).and_then(|axis| {
            let min_v = axis.min_value();
            let max_v = axis.max_value();
            if !min_v.is_finite() || !max_v.is_finite() {
                return None;
            }
            let min_w = min_v.clamp(0.0, f32::from(u16::MAX)).round() as u16;
            let max_w = max_v.clamp(0.0, f32::from(u16::MAX)).round() as u16;
            Some((min_w.min(max_w), min_w.max(max_w)))
        });
        let has_italic_axis = [Tag::new(b"ital"), Tag::new(b"slnt")]
            .into_iter()
            .any(|tag| {
                axes.get_by_tag(tag).is_some_and(|axis| {
                    let min_v = axis.min_value();
                    let max_v = axis.max_value();
                    min_v.is_finite() && max_v.is_finite() && max_v > min_v
                })
            });
        (weight_range, has_italic_axis)
    })
    .unwrap_or((None, false))
}

/// The axes that `style` moves away from where the font `id` is drawn: at its defaults, but for weight and optical size.
pub(super) fn undrawn_axes<'s>(
    db: &fontdb::Database,
    id: fontdb::ID,
    style: &'s TextStyle,
) -> Vec<(&'s str, f32)> {
    if style.font_axes.is_empty() {
        return Vec::new();
    }
    let differs = |font: &FontRef<'_>, tag: &str, value: f32| {
        let axis = Tag::new_checked(tag.as_bytes()).ok();
        let axis = axis.and_then(|tag| font.axes().get_by_tag(tag));
        axis.is_some_and(|axis| {
            let drawn = match tag {
                WEIGHT_AXIS => f32::from(style.font.weight),
                "opsz" => style.font_size.clamp(axis.min_value(), axis.max_value()),
                _ => axis.default_value(),
            };
            value != drawn
        })
    };
    db.with_face_data(id, |bytes, face_index| {
        let Ok(font) = FontRef::from_index(bytes, face_index) else {
            return Vec::new();
        };
        let axes = style.font_axes.iter();
        axes.filter(|(tag, value)| differs(&font, tag, **value))
            .map(|(tag, value)| (tag.as_str(), *value))
            .collect()
    })
    .unwrap_or_default()
}

fn face_small_caps(db: &fontdb::Database, id: fontdb::ID) -> Vec<[u8; 4]> {
    db.with_face_data(id, |bytes, face_index| {
        let features = FontRef::from_index(bytes, face_index)
            .and_then(|font| font.gsub())
            .and_then(|gsub| gsub.feature_list());
        let Ok(features) = features else {
            return Vec::new();
        };
        let has = |tag: &[u8; 4]| {
            let mut records = features.feature_records().iter();
            records.any(|record| record.feature_tag() == Tag::new(tag))
        };
        let wanted = small_caps_features(TextCase::SmallCapsForced);
        wanted.iter().copied().filter(has).collect()
    })
    .unwrap_or_default()
}

pub(super) fn embedded_font_bytes_len() -> usize {
    INTER_FONT_TTF.len() + JETBRAINS_MONO_FONT_TTF.len()
}

pub(super) fn build_embedded_db() -> fontdb::Database {
    let mut db = fontdb::Database::new();
    db.load_font_data(INTER_FONT_TTF.to_vec());
    db.load_font_data(JETBRAINS_MONO_FONT_TTF.to_vec());
    db.set_sans_serif_family("Inter");
    db.set_serif_family("Inter");
    db.set_monospace_family("JetBrains Mono");
    db
}

pub(super) fn build_db_from_font_bytes(fonts: Vec<Vec<u8>>) -> (fontdb::Database, usize, Sha256) {
    let mut db = fontdb::Database::new();
    let mut retained_bytes = 0usize;
    let mut hasher = Sha256::new();
    hasher.update(b"font_state:v1\0bytes_only\0");
    for bytes in fonts {
        let byte_len = bytes.len();
        let source = Arc::new(bytes);
        let ids = db.load_font_source(fontdb::Source::Binary(
            Arc::clone(&source) as Arc<dyn AsRef<[u8]> + Sync + Send>
        ));
        if !ids.is_empty() {
            hasher.update((byte_len as u64).to_le_bytes());
            hasher.update(source.as_slice());
            retained_bytes = retained_bytes.saturating_add(byte_len);
        }
    }
    let mut first_family = None;
    for face in db.faces() {
        if let Some((name, _)) = face.families.first() {
            first_family = Some(name.clone());
            break;
        }
    }
    if let Some(family) = first_family {
        db.set_sans_serif_family(family.clone());
        db.set_serif_family(family.clone());
        db.set_monospace_family(family);
    }
    (db, retained_bytes, hasher)
}

fn slugify(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "font".to_owned()
    } else {
        out
    }
}

/// A paragraph, or the part of it up to a line separator.
pub(super) struct ParagraphSlice {
    pub(super) start: usize,
    pub(super) end: usize,
    /// False behind a line separator, which goes on in the same paragraph.
    pub(super) starts_paragraph: bool,
}

/// What ends a [`ParagraphSlice`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SliceEnd {
    Text,
    /// U+2028, a new line without the spacing, indent and list mark of a new paragraph.
    Line,
    Paragraph,
}

const LINE_SEPARATOR: &[u8] = "\u{2028}".as_bytes();

pub(super) struct TransformedParagraph {
    pub(super) text: String,
    pub(super) byte_map: Vec<usize>,
    pub(super) spans: Vec<(Range<usize>, usize)>,
    pub(super) fallback_cluster: usize,
}

pub(super) type DisjointStyleSpan = (usize, usize, usize);

pub(super) fn next_paragraph(
    bytes: &[u8],
    cursor: &mut usize,
    done: &mut bool,
) -> Option<(ParagraphSlice, SliceEnd)> {
    if *done {
        return None;
    }
    let start = *cursor;
    let slice = |end| ParagraphSlice {
        start,
        end,
        starts_paragraph: !bytes[..start].ends_with(LINE_SEPARATOR),
    };
    for i in start..bytes.len() {
        if bytes[i] == b'\n' {
            let is_crlf = i > start && bytes[i - 1] == b'\r';
            *cursor = i + 1;
            return Some((slice(i - usize::from(is_crlf)), SliceEnd::Paragraph));
        }
        if bytes[i..].starts_with(LINE_SEPARATOR) {
            *cursor = i + LINE_SEPARATOR.len();
            return Some((slice(i), SliceEnd::Line));
        }
    }
    *cursor = bytes.len();
    *done = true;
    Some((slice(bytes.len()), SliceEnd::Text))
}

pub(super) fn flatten_style_runs<'a>(
    text: &'a TextData,
    budget: &RequestMemoryBudget,
) -> DesignResult<(
    Vec<&'a TextStyle>,
    Vec<DisjointStyleSpan>,
    MemoryReservation,
)> {
    if text.runs.is_empty() {
        return Ok((
            vec![&text.default_style],
            Vec::new(),
            budget.try_reserve(0)?,
        ));
    }

    let run_count = text.runs.len();
    let overflow = || DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: u64::MAX,
        max: budget.limit_bytes() as u64,
    };
    let styles_bytes = run_count
        .checked_add(1)
        .and_then(|n| n.checked_mul(std::mem::size_of::<&TextStyle>()))
        .ok_or_else(overflow)?;
    let max_spans = run_count.checked_mul(2).ok_or_else(overflow)?;
    let spans_bytes = max_spans
        .checked_mul(std::mem::size_of::<DisjointStyleSpan>())
        .ok_or_else(overflow)?;
    let retained_estimate = styles_bytes.checked_add(spans_bytes).ok_or_else(overflow)?;

    let temp_per_run = std::mem::size_of::<usize>()
        .saturating_mul(2)
        .saturating_add(std::mem::size_of::<(usize, usize)>().saturating_mul(2))
        .saturating_add(32);
    let temp_bytes = run_count.checked_mul(temp_per_run).ok_or_else(overflow)?;

    let mut retained_res = budget.try_reserve(retained_estimate)?;
    let temp_res = budget.try_reserve(temp_bytes)?;

    let content = &text.content;
    let mut all_styles: Vec<&'a TextStyle> = Vec::with_capacity(run_count + 1);
    all_styles.push(&text.default_style);
    let mut boundaries: Vec<usize> = Vec::with_capacity(max_spans);
    let mut starts: Vec<(usize, usize)> = Vec::with_capacity(run_count);
    let mut ends: Vec<(usize, usize)> = Vec::with_capacity(run_count);

    for run in &text.runs {
        let rs = floor_char_boundary(content, run.start);
        let re = floor_char_boundary(content, run.end);
        if rs >= re {
            continue;
        }
        let style_idx = all_styles.len();
        all_styles.push(&run.style);
        boundaries.push(rs);
        boundaries.push(re);
        starts.push((rs, style_idx));
        ends.push((re, style_idx));
    }

    boundaries.sort_unstable();
    boundaries.dedup();
    starts.sort_unstable_by_key(|&(offset, _)| offset);
    ends.sort_unstable_by_key(|&(offset, _)| offset);

    let mut disjoint_spans: Vec<DisjointStyleSpan> =
        Vec::with_capacity(boundaries.len().saturating_sub(1));
    let mut active: BTreeSet<usize> = BTreeSet::new();
    let mut start_pos = 0usize;
    let mut end_pos = 0usize;

    for pair in boundaries.windows(2) {
        let b0 = pair[0];
        let b1 = pair[1];
        if b0 >= b1 {
            continue;
        }
        while start_pos < starts.len() && starts[start_pos].0 <= b0 {
            active.insert(starts[start_pos].1);
            start_pos += 1;
        }
        while end_pos < ends.len() && ends[end_pos].0 <= b0 {
            active.remove(&ends[end_pos].1);
            end_pos += 1;
        }
        if let Some(&winning_style) = active.iter().next_back() {
            if let Some(last) = disjoint_spans.last_mut()
                && last.1 == b0
                && last.2 == winning_style
            {
                last.1 = b1;
            } else {
                disjoint_spans.push((b0, b1, winning_style));
            }
        }
    }

    drop(boundaries);
    drop(starts);
    drop(ends);
    drop(active);
    drop(temp_res);

    let actual_retained = all_styles
        .capacity()
        .checked_mul(std::mem::size_of::<&TextStyle>())
        .and_then(|b| {
            disjoint_spans
                .capacity()
                .checked_mul(std::mem::size_of::<DisjointStyleSpan>())
                .and_then(|s| b.checked_add(s))
        })
        .ok_or_else(overflow)?;
    retained_res.resize(actual_retained)?;
    Ok((all_styles, disjoint_spans, retained_res))
}

pub(super) fn build_paragraph(
    text: &TextData,
    para: &ParagraphSlice,
    all_styles: &[&TextStyle],
    disjoint_spans: &[DisjointStyleSpan],
    span_cursor: &mut usize,
) -> TransformedParagraph {
    let content = &text.content;
    let mut out_text = String::new();
    let mut byte_map = Vec::new();
    let mut spans = Vec::new();

    while *span_cursor < disjoint_spans.len() && disjoint_spans[*span_cursor].1 <= para.start {
        *span_cursor += 1;
    }

    let mut prev_is_word_char = false;
    let mut emit_segment = |seg_start: usize, seg_end: usize, style_idx: usize| {
        if seg_start >= seg_end {
            return;
        }
        let style_ref = all_styles
            .get(style_idx)
            .copied()
            .unwrap_or(&text.default_style);
        let span_start = out_text.len();
        for (rel_idx, ch) in content[seg_start..seg_end].char_indices() {
            let src_byte = seg_start + rel_idx;
            let before_len = out_text.len();
            match style_ref.text_case {
                TextCase::Original | TextCase::SmallCaps | TextCase::SmallCapsForced => {
                    out_text.push(ch);
                }
                TextCase::Upper => {
                    for mapped in ch.to_uppercase() {
                        out_text.push(mapped);
                    }
                }
                TextCase::Lower => {
                    for mapped in ch.to_lowercase() {
                        out_text.push(mapped);
                    }
                }
                TextCase::Title => {
                    if !prev_is_word_char && ch.is_alphabetic() {
                        for mapped in ch.to_uppercase() {
                            out_text.push(mapped);
                        }
                    } else {
                        out_text.push(ch);
                    }
                    prev_is_word_char = ch.is_alphanumeric();
                }
            }
            let added = out_text.len() - before_len;
            byte_map.extend(std::iter::repeat_n(src_byte, added));
        }
        let span_end = out_text.len();
        if span_start < span_end {
            spans.push((span_start..span_end, style_idx));
        }
    };

    let mut pos = para.start;
    let mut idx = *span_cursor;
    while idx < disjoint_spans.len() && disjoint_spans[idx].0 < para.end {
        let (rs, re, style_idx) = disjoint_spans[idx];
        let s = rs.max(para.start);
        let e = re.min(para.end);
        if s > pos {
            emit_segment(pos, s, 0);
        }
        if s < e {
            emit_segment(s, e, style_idx);
            pos = e;
        }
        if re <= para.end {
            idx += 1;
            *span_cursor = idx;
        } else {
            break;
        }
    }
    if pos < para.end {
        emit_segment(pos, para.end, 0);
    }

    byte_map.push(floor_char_boundary(content, para.end));
    TransformedParagraph {
        text: out_text,
        byte_map,
        spans,
        fallback_cluster: floor_char_boundary(content, para.end),
    }
}

pub(super) fn font_family_loaded(db: &fontdb::Database, family: &str) -> bool {
    db.faces().any(|face| {
        face.families
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(family))
    })
}

fn is_monospace_family_name(family: &str) -> bool {
    let lower = family.to_ascii_lowercase();
    const MONO_HINTS: &[&str] = &[
        "mono",
        "code",
        "consolas",
        "courier",
        "menlo",
        "source code",
        "jetbrains",
        "sf mono",
        "ibm plex mono",
    ];
    MONO_HINTS.iter().any(|hint| lower.contains(hint))
        || (lower.contains("fira") && !lower.contains("sans"))
}

pub(super) fn build_attrs<'a>(
    db: &fontdb::Database,
    style: &'a TextStyle,
    span_index: usize,
    font_size: f32,
    line_height: f32,
) -> Attrs<'a> {
    let trimmed = style.font.family.trim();
    let family = if trimmed.is_empty() {
        Family::SansSerif
    } else if !font_family_loaded(db, trimmed) && is_monospace_family_name(trimmed) {
        Family::Monospace
    } else {
        Family::Name(style.font.family.as_str())
    };
    let font_style = if style.font.italic {
        Style::Italic
    } else {
        Style::Normal
    };
    let letter_spacing_em = effective_letter_spacing_em(style, font_size);
    let features = build_font_features(&style.opentype_features, style.text_case);

    let mut attrs = Attrs::new()
        .family(family)
        .weight(Weight(style.font.weight))
        .style(font_style)
        .metrics(Metrics::new(font_size, line_height))
        .font_features(features)
        .metadata(span_index);

    if letter_spacing_em != 0.0 {
        attrs = attrs.letter_spacing(letter_spacing_em);
    }

    match style.decoration {
        TextDecoration::None => {}
        TextDecoration::Underline => {
            attrs = attrs.underline(UnderlineStyle::Single);
        }
        TextDecoration::Strikethrough => {
            attrs = attrs.strikethrough();
        }
    }

    attrs
}

fn effective_letter_spacing_em(style: &TextStyle, font_size: f32) -> f32 {
    match style.letter_spacing {
        LetterSpacing::Pixels(px) => {
            if px.is_finite() && font_size > 0.0 {
                px / font_size
            } else {
                0.0
            }
        }
        LetterSpacing::Percent(pct) => {
            if pct.is_finite() {
                pct / 100.0
            } else {
                0.0
            }
        }
    }
}

/// The OpenType features that draw `case`.
fn small_caps_features(case: TextCase) -> &'static [[u8; 4]] {
    const FORCED: [[u8; 4]; 2] = [*b"smcp", *b"c2sc"];
    match case {
        TextCase::SmallCaps => &FORCED[..1],
        TextCase::SmallCapsForced => &FORCED,
        TextCase::Original | TextCase::Upper | TextCase::Lower | TextCase::Title => &[],
    }
}

pub(super) fn normalize_font_features(
    map: &BTreeMap<String, u32>,
    text_case: TextCase,
) -> Vec<([u8; 4], u32)> {
    let mut normalized = BTreeMap::new();
    for &tag in small_caps_features(text_case) {
        normalized.insert(tag, 1);
    }
    for (tag, &value) in map {
        let bytes = tag.as_bytes();
        if bytes.len() == 4 {
            normalized.insert([bytes[0], bytes[1], bytes[2], bytes[3]], value);
        }
    }
    normalized.into_iter().collect()
}

fn build_font_features(map: &BTreeMap<String, u32>, text_case: TextCase) -> FontFeatures {
    let mut features = FontFeatures::new();
    for (tag, value) in normalize_font_features(map, text_case) {
        features.set(FeatureTag::new(&tag), value);
    }
    features
}
