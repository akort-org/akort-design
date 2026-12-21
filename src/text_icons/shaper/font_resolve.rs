use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::sync::Arc;

use cosmic_text::{
    Attrs, Family, FeatureTag, FontFeatures, FontSystem, Metrics, Style, UnderlineStyle, Weight,
    fontdb,
};

use crate::error::{DesignError, DesignResult};
use crate::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};
use crate::ir::{LetterSpacing, ListStyle, TextCase, TextData, TextDecoration, TextStyle};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::truncate::floor_char_boundary;

#[derive(Debug, Clone)]
pub(super) struct FaceEntry {
    pub(super) face_id: String,
    pub(super) family: String,
    pub(super) face_index: u32,
    pub(super) italic: bool,
}

pub(super) struct ShaperState {
    pub(super) font_system: FontSystem,
    pub(super) faces_by_db_id: HashMap<fontdb::ID, FaceEntry>,
    pub(super) db_id_by_face_id: HashMap<String, fontdb::ID>,
    pub(super) retained_font_bytes: usize,
    pub(super) budget: Option<RequestMemoryBudget>,
    pub(super) font_reservations: Vec<MemoryReservation>,
}

impl ShaperState {
    pub(super) fn from_db(
        db: fontdb::Database,
        retained_font_bytes: usize,
        budget: Option<RequestMemoryBudget>,
        font_reservations: Vec<MemoryReservation>,
    ) -> Self {
        let font_system = FontSystem::new_with_locale_and_db("en-US".to_owned(), db);
        let mut state = Self {
            font_system,
            faces_by_db_id: HashMap::new(),
            db_id_by_face_id: HashMap::new(),
            retained_font_bytes,
            budget,
            font_reservations,
        };
        state.register_all_faces();
        state
    }

    fn register_all_faces(&mut self) {
        let mut infos: Vec<(fontdb::ID, String, String, u32, bool, u16)> = self
            .font_system
            .db()
            .faces()
            .map(|face| {
                let family = face
                    .families
                    .first()
                    .map(|(name, _)| name.clone())
                    .unwrap_or_default();
                let italic = matches!(face.style, Style::Italic | Style::Oblique);
                (
                    face.id,
                    face.post_script_name.clone(),
                    family,
                    face.index,
                    italic,
                    face.weight.0,
                )
            })
            .collect();

        infos.sort_by(|a, b| {
            a.2.cmp(&b.2)
                .then_with(|| a.3.cmp(&b.3))
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.5.cmp(&b.5))
                .then_with(|| a.4.cmp(&b.4))
                .then_with(|| a.0.cmp(&b.0))
        });

        for (id, ps_name, family, index, italic, _) in infos {
            self.register_face_meta(id, &ps_name, family, index, italic);
        }
    }

    pub(super) fn register_face_by_id(&mut self, id: fontdb::ID) -> Option<String> {
        if let Some(existing) = self.faces_by_db_id.get(&id) {
            return Some(existing.face_id.clone());
        }
        let (ps_name, family, index, italic) = {
            let face = self.font_system.db().face(id)?;
            let family = face
                .families
                .first()
                .map(|(name, _)| name.clone())
                .unwrap_or_default();
            let italic = matches!(face.style, Style::Italic | Style::Oblique);
            (face.post_script_name.clone(), family, face.index, italic)
        };
        Some(self.register_face_meta(id, &ps_name, family, index, italic))
    }

    fn register_face_meta(
        &mut self,
        id: fontdb::ID,
        ps_name: &str,
        family: String,
        face_index: u32,
        italic: bool,
    ) -> String {
        if let Some(existing) = self.faces_by_db_id.get(&id) {
            return existing.face_id.clone();
        }
        let base_slug = if ps_name.trim().is_empty() {
            slugify(&family)
        } else {
            slugify(ps_name)
        };
        let mut candidate = format!("{base_slug}#{face_index}");
        let mut suffix = 2usize;
        while self.db_id_by_face_id.contains_key(&candidate) {
            candidate = format!("{base_slug}-{suffix}#{face_index}");
            suffix += 1;
        }
        let entry = FaceEntry {
            face_id: candidate.clone(),
            family,
            face_index,
            italic,
        };
        self.db_id_by_face_id.insert(candidate.clone(), id);
        self.faces_by_db_id.insert(id, entry);
        candidate
    }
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

pub(super) fn build_db_from_font_bytes(fonts: Vec<Vec<u8>>) -> (fontdb::Database, usize) {
    let mut db = fontdb::Database::new();
    let mut retained_bytes = 0usize;
    for bytes in fonts {
        let byte_len = bytes.len();
        let ids = db.load_font_source(fontdb::Source::Binary(Arc::new(bytes)));
        if !ids.is_empty() {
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
    (db, retained_bytes)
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

pub(super) struct ParagraphSlice {
    pub(super) start: usize,
    pub(super) end: usize,
}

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
) -> Option<(ParagraphSlice, bool)> {
    if *done {
        return None;
    }
    let start = *cursor;
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let end = if i > start && bytes[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            *cursor = i + 1;
            return Some((ParagraphSlice { start, end }, true));
        }
        i += 1;
    }
    *cursor = bytes.len();
    *done = true;
    Some((
        ParagraphSlice {
            start,
            end: bytes.len(),
        },
        false,
    ))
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
    para_idx: usize,
    para: &ParagraphSlice,
    all_styles: &[&TextStyle],
    disjoint_spans: &[DisjointStyleSpan],
    span_cursor: &mut usize,
) -> TransformedParagraph {
    let content = &text.content;
    let mut out_text = String::new();
    let mut byte_map = Vec::new();
    let mut spans = Vec::new();

    let prefix = match text.list_style {
        ListStyle::None => None,
        ListStyle::Ordered => Some(format!("{}. ", para_idx + 1)),
        ListStyle::Unordered => Some("• ".to_owned()),
    };
    if let Some(pfx) = prefix {
        let pfx_start = out_text.len();
        out_text.push_str(&pfx);
        byte_map.extend(std::iter::repeat_n(para.start, pfx.len()));
        spans.push((pfx_start..out_text.len(), 0));
    }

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

pub(super) fn build_attrs<'a>(
    style: &'a TextStyle,
    span_index: usize,
    font_size: f32,
    line_height: f32,
) -> Attrs<'a> {
    let family = if style.font.family.trim().is_empty() {
        Family::SansSerif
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

pub(super) fn normalize_font_features(
    map: &BTreeMap<String, u32>,
    text_case: TextCase,
) -> Vec<([u8; 4], u32)> {
    let mut normalized = BTreeMap::new();
    match text_case {
        TextCase::SmallCaps => {
            normalized.insert(*b"smcp", 1);
        }
        TextCase::SmallCapsForced => {
            normalized.insert(*b"smcp", 1);
            normalized.insert(*b"c2sc", 1);
        }
        TextCase::Original | TextCase::Upper | TextCase::Lower | TextCase::Title => {}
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
