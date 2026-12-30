mod advances;
mod cut;
#[cfg(not(target_arch = "wasm32"))]
mod font_dirs;
mod font_metrics;
mod font_resolve;
mod layout;
mod line_end;
mod list;
mod metrics;
mod truncate;

pub(crate) use advances::grid_advance;
pub(crate) use font_metrics::{FontHeights, line_pitch};

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use cosmic_text::{AttrsList, FontSystem, ShapeLine, ShapeWord, Shaping, fontdb};

use crate::error::{DesignError, DesignResult};
#[cfg(not(target_arch = "wasm32"))]
use crate::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};
use crate::ir::{
    CapabilityDiagnostic, FontFaceData, ShapedText, TextCase, TextData, TextMetrics, TextStyle,
};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::traits::TextShaper;

#[cfg(not(target_arch = "wasm32"))]
use self::font_dirs::{FONT_DIRS_VAR, FontDirs};
use self::font_resolve::{
    ShaperState, build_db_from_font_bytes, build_embedded_db, embedded_font_bytes_len,
    initial_font_hasher, normalize_font_features,
};
use self::layout::{shape_lines, shape_with_state};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FontState {
    pub(crate) generation: u64,
    pub(crate) digest: String,
}

pub struct CosmicTextShaper {
    state: Mutex<ShaperState>,
    font_diagnostics: Vec<CapabilityDiagnostic>,
    font_fingerprint: Option<String>,
    extra_font_dirs: Vec<PathBuf>,
}

impl Default for CosmicTextShaper {
    fn default() -> Self {
        Self::new()
    }
}

impl CosmicTextShaper {
    pub fn new() -> Self {
        let _span = crate::perf::span(crate::perf::Stage::FontDbInit);
        let embedded_bytes = embedded_font_bytes_len();
        Self {
            state: Mutex::new(ShaperState::from_db(
                build_embedded_db(),
                embedded_bytes,
                None,
                Vec::new(),
                initial_font_hasher(b"embedded", None),
            )),
            font_diagnostics: Vec::new(),
            font_fingerprint: None,
            extra_font_dirs: Vec::new(),
        }
    }

    /// The built-in fonts and those of the directories in `OPENPENCIL_FONT_DIRS`.
    pub fn with_font_dirs() -> Self {
        Self::with_extra_font_dirs(&[])
    }

    /// The built-in fonts, `extra_dirs` first, then the directories in `OPENPENCIL_FONT_DIRS`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn with_extra_font_dirs(extra_dirs: &[PathBuf]) -> Self {
        let env_dirs = std::env::var_os(FONT_DIRS_VAR);
        if extra_dirs.is_empty() && env_dirs.is_none() {
            return Self::new();
        }
        let _span = crate::perf::span(crate::perf::Stage::FontDbInit);
        let mut db = build_embedded_db();
        let fonts = FontDirs::load_with_extra(extra_dirs, env_dirs.as_deref(), &mut db);
        let bytes = embedded_font_bytes_len() + fonts.loaded_bytes;
        let hasher = match fonts.fingerprint.as_deref() {
            Some(fingerprint) => initial_font_hasher(b"dirs", Some(fingerprint)),
            None => initial_font_hasher(b"embedded", None),
        };
        Self {
            state: Mutex::new(ShaperState::from_db(db, bytes, None, Vec::new(), hasher)),
            font_diagnostics: fonts.diagnostics,
            font_fingerprint: fonts.fingerprint,
            extra_font_dirs: extra_dirs.to_vec(),
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn with_extra_font_dirs(extra_dirs: &[PathBuf]) -> Self {
        let mut shaper = Self::new();
        shaper.extra_font_dirs = extra_dirs.to_vec();
        shaper
    }

    /// Additional font directories passed explicitly ahead of `OPENPENCIL_FONT_DIRS`.
    pub fn extra_font_dirs(&self) -> &[PathBuf] {
        &self.extra_font_dirs
    }

    /// What the font directories replace and what in them cannot be used.
    pub fn font_diagnostics(&self) -> &[CapabilityDiagnostic] {
        &self.font_diagnostics
    }

    /// Tells results apart that were laid out with other fonts; `None` with the built-in ones alone.
    pub fn font_fingerprint(&self) -> Option<&str> {
        self.font_fingerprint.as_deref()
    }

    /// Content digest and generation read atomically with the font set.
    pub(crate) fn font_state(&self) -> DesignResult<FontState> {
        let state = self
            .state
            .lock()
            .map_err(|_| DesignError::Internal("text shaper mutex poisoned".to_owned()))?;
        Ok(state.font_state())
    }

    pub fn new_with_budget(budget: RequestMemoryBudget) -> DesignResult<Self> {
        let _span = crate::perf::span(crate::perf::Stage::FontDbInit);
        let embedded_bytes = embedded_font_bytes_len();
        let reservation = budget.try_reserve(embedded_bytes)?;
        let db = build_embedded_db();
        Ok(Self {
            state: Mutex::new(ShaperState::from_db(
                db,
                embedded_bytes,
                Some(budget),
                vec![reservation],
                initial_font_hasher(b"embedded", None),
            )),
            font_diagnostics: Vec::new(),
            font_fingerprint: None,
            extra_font_dirs: Vec::new(),
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn with_system_fonts() -> Self {
        let _span = crate::perf::span(crate::perf::Stage::FontDbInit);
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        db.load_font_data(INTER_FONT_TTF.to_vec());
        db.load_font_data(JETBRAINS_MONO_FONT_TTF.to_vec());
        db.set_sans_serif_family("Inter");
        db.set_serif_family("Inter");
        db.set_monospace_family("JetBrains Mono");
        let embedded_bytes = embedded_font_bytes_len();
        Self {
            state: Mutex::new(ShaperState::from_db(
                db,
                embedded_bytes,
                None,
                Vec::new(),
                initial_font_hasher(b"system", None),
            )),
            font_diagnostics: Vec::new(),
            font_fingerprint: None,
            extra_font_dirs: Vec::new(),
        }
    }

    pub fn from_font_bytes_only(fonts: Vec<Vec<u8>>) -> Self {
        let _span = crate::perf::span(crate::perf::Stage::FontDbInit);
        let (db, retained_bytes, hasher) = build_db_from_font_bytes(fonts);
        Self {
            state: Mutex::new(ShaperState::from_db(
                db,
                retained_bytes,
                None,
                Vec::new(),
                hasher,
            )),
            font_diagnostics: Vec::new(),
            font_fingerprint: None,
            extra_font_dirs: Vec::new(),
        }
    }

    pub fn from_font_bytes_only_budgeted(
        fonts: Vec<Vec<u8>>,
        budget: RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let _span = crate::perf::span(crate::perf::Stage::FontDbInit);
        let mut total_bytes = 0usize;
        for bytes in &fonts {
            total_bytes =
                total_bytes
                    .checked_add(bytes.len())
                    .ok_or(DesignError::LimitExceeded {
                        limit: "MAX_PEAK_REQUEST_BYTES",
                        actual: u64::MAX,
                        max: budget.limit_bytes() as u64,
                    })?;
        }
        let mut reservation = budget.try_reserve(total_bytes)?;
        let (db, retained_bytes, hasher) = build_db_from_font_bytes(fonts);
        if retained_bytes < total_bytes {
            reservation.resize(retained_bytes)?;
        }
        let reservations = if retained_bytes > 0 {
            vec![reservation]
        } else {
            drop(reservation);
            Vec::new()
        };
        Ok(Self {
            state: Mutex::new(ShaperState::from_db(
                db,
                retained_bytes,
                Some(budget),
                reservations,
                hasher,
            )),
            font_diagnostics: Vec::new(),
            font_fingerprint: None,
            extra_font_dirs: Vec::new(),
        })
    }

    pub fn try_load_font_bytes(&self, bytes: Vec<u8>) -> DesignResult<Vec<String>> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| DesignError::Internal("text shaper mutex poisoned".to_owned()))?;
        let _span = crate::perf::span(crate::perf::Stage::FontDbInit);
        let byte_len = bytes.len();
        let next_generation = state.next_font_generation()?;
        let reservation = match state.budget.clone() {
            Some(budget) => Some(budget.try_reserve(byte_len)?),
            None => None,
        };
        let source = Arc::new(bytes);
        let ids: Vec<fontdb::ID> = state
            .font_system
            .db_mut()
            .load_font_source(fontdb::Source::Binary(
                Arc::clone(&source) as Arc<dyn AsRef<[u8]> + Sync + Send>
            ))
            .into_iter()
            .collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(res) = reservation {
            state.font_reservations.push(res);
        }
        state.retained_font_bytes = state.retained_font_bytes.saturating_add(byte_len);
        let mut registered = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(face_id) = state.register_face_by_id(id) {
                registered.push(face_id);
            }
        }
        state.record_runtime_font(source.as_slice(), next_generation);
        Ok(registered)
    }

    pub fn load_font_bytes(&self, bytes: Vec<u8>) -> Vec<String> {
        self.try_load_font_bytes(bytes).unwrap_or_default()
    }

    pub fn retained_font_bytes(&self) -> usize {
        self.state
            .lock()
            .map(|state| state.retained_font_bytes)
            .unwrap_or(0)
    }

    pub fn shape_text_with_budget(
        &self,
        text: &TextData,
        max_width: Option<f32>,
        max_height: Option<f32>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<ShapedText> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| DesignError::Internal("text shaper mutex poisoned".to_owned()))?;
        let _span = crate::perf::span(crate::perf::Stage::TextShape);
        shape_with_state(&mut state, text, max_width, max_height, budget)
    }

    pub fn font_face_with_budget(
        &self,
        face_id: &str,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Option<(FontFaceData, MemoryReservation)>> {
        let state = self
            .state
            .lock()
            .map_err(|_| DesignError::Internal("text shaper mutex poisoned".to_owned()))?;
        let Some(&db_id) = state.db_id_by_face_id.get(face_id) else {
            return Ok(None);
        };
        let Some(entry) = state.faces_by_db_id.get(&db_id) else {
            return Ok(None);
        };
        let Some(face_res) = state.font_system.db().with_face_data(
            db_id,
            |data, index| -> DesignResult<(Vec<u8>, u32, MemoryReservation)> {
                let reservation = budget.try_reserve(data.len())?;
                Ok((data.to_vec(), index, reservation))
            },
        ) else {
            return Ok(None);
        };
        let (bytes, face_index, reservation) = face_res?;
        Ok(Some((
            FontFaceData {
                face_id: entry.face_id.clone(),
                family: entry.family.clone(),
                face_index,
                bytes,
            },
            reservation,
        )))
    }
}

impl TextShaper for CosmicTextShaper {
    fn measure_text(
        &self,
        text: &TextData,
        max_width: Option<f32>,
        max_height: Option<f32>,
    ) -> DesignResult<TextMetrics> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| DesignError::Internal("text shaper mutex poisoned".to_owned()))?;
        let _span = crate::perf::span(crate::perf::Stage::TextShape);
        let budget = state.budget.clone().unwrap_or_default();
        let shaped = shape_lines(&mut state, text, max_width, max_height, &budget, None)?;
        Ok(shaped.metrics)
    }

    fn shape_text(
        &self,
        text: &TextData,
        max_width: Option<f32>,
        max_height: Option<f32>,
    ) -> DesignResult<ShapedText> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| DesignError::Internal("text shaper mutex poisoned".to_owned()))?;
        let _span = crate::perf::span(crate::perf::Stage::TextShape);
        let budget = state.budget.clone().unwrap_or_default();
        shape_with_state(&mut state, text, max_width, max_height, &budget)
    }

    fn font_face(&self, face_id: &str) -> Option<FontFaceData> {
        let state = self.state.lock().ok()?;
        let &db_id = state.db_id_by_face_id.get(face_id)?;
        let entry = state.faces_by_db_id.get(&db_id)?;
        let (bytes, face_index) = state
            .font_system
            .db()
            .with_face_data(db_id, |data, index| (data.to_vec(), index))?;
        Some(FontFaceData {
            face_id: entry.face_id.clone(),
            family: entry.family.clone(),
            face_index,
            bytes,
        })
    }

    fn available_fonts(&self) -> Vec<String> {
        let Ok(state) = self.state.lock() else {
            return Vec::new();
        };
        let mut families = BTreeSet::new();
        for face in state.font_system.db().faces() {
            if let Some((name, _)) = face.families.first() {
                families.insert(name.clone());
            }
        }
        families.into_iter().collect()
    }
}

fn style_has_explicit_features(style: &TextStyle) -> bool {
    !style.opentype_features.is_empty()
        || matches!(
            style.text_case,
            TextCase::SmallCaps | TextCase::SmallCapsForced
        )
}

fn style_features_equal(a: &TextStyle, b: &TextStyle) -> bool {
    if !style_has_explicit_features(a) && !style_has_explicit_features(b) {
        return true;
    }
    normalize_font_features(&a.opentype_features, a.text_case)
        == normalize_font_features(&b.opentype_features, b.text_case)
}

fn collect_feature_boundaries(
    spans: &[(Range<usize>, usize)],
    slice_offset: usize,
    slice_len: usize,
    all_styles: &[&TextStyle],
    default_style: &TextStyle,
) -> Vec<usize> {
    if slice_len <= 1 || all_styles.len() <= 1 {
        return Vec::new();
    }
    let mut boundaries = Vec::new();
    let mut prev_end = 0usize;
    let mut prev_style: Option<&TextStyle> = None;

    for (range, style_idx) in spans {
        let s = range.start.saturating_sub(slice_offset).min(slice_len);
        let e = range.end.saturating_sub(slice_offset).min(slice_len);
        if s >= e {
            continue;
        }
        if prev_end < s {
            if let Some(prev) = prev_style
                && prev_end > 0
                && !style_features_equal(prev, default_style)
            {
                boundaries.push(prev_end);
            }
            prev_style = Some(default_style);
        }
        let style = all_styles.get(*style_idx).copied().unwrap_or(default_style);
        if let Some(prev) = prev_style
            && s > 0
            && !style_features_equal(prev, style)
        {
            boundaries.push(s);
        }
        prev_style = Some(style);
        prev_end = e;
    }
    if prev_end < slice_len
        && let Some(prev) = prev_style
        && prev_end > 0
        && !style_features_equal(prev, default_style)
    {
        boundaries.push(prev_end);
    }
    boundaries
}

fn word_byte_range(word: &ShapeWord) -> Option<Range<usize>> {
    if word.blank || word.glyphs.is_empty() {
        return None;
    }
    let mut start = usize::MAX;
    let mut end = 0usize;
    for g in &word.glyphs {
        start = start.min(g.start);
        end = end.max(g.end);
    }
    (start < end).then_some(start..end)
}

fn split_shape_line_on_feature_boundaries(
    font_system: &mut FontSystem,
    line_str: &str,
    attrs_list: &AttrsList,
    shape_line: &mut ShapeLine,
    feature_boundaries: &[usize],
) {
    if feature_boundaries.is_empty() || line_str.is_empty() {
        return;
    }
    let line_rtl = shape_line.rtl;
    let first_features = attrs_list.get_span(0).font_features;

    for span in &mut shape_line.spans {
        let level = span.level;
        let span_rtl = level.is_rtl();
        let words_reversed = line_rtl != span_rtl;
        if words_reversed {
            span.words.reverse();
        }

        let mut merged_words = Vec::with_capacity(span.words.len());
        let mut idx = 0usize;
        while idx < span.words.len() {
            let mut word = std::mem::replace(
                &mut span.words[idx],
                ShapeWord {
                    blank: true,
                    glyphs: Vec::new(),
                },
            );
            if let Some(mut cur_range) = word_byte_range(&word) {
                let mut merged = false;
                while idx + 1 < span.words.len() {
                    let Some(next_range) = word_byte_range(&span.words[idx + 1]) else {
                        break;
                    };
                    if cur_range.end != next_range.start
                        || feature_boundaries.binary_search(&next_range.start).is_ok()
                    {
                        break;
                    }
                    let join = next_range.start;
                    let pre_char = line_str.get(..join).and_then(|s| s.chars().next_back());
                    let post_char = line_str.get(join..).and_then(|s| s.chars().next());
                    let Some((c1, c2)) = pre_char.zip(post_char) else {
                        break;
                    };
                    if !c1.is_ascii_punctuation() || !c2.is_ascii_punctuation() {
                        break;
                    }
                    let join_attrs = attrs_list.get_span(join);
                    if join_attrs.font_features == first_features {
                        break;
                    }
                    let probe_text = format!("{c1}{c2}");
                    let probe_attrs = AttrsList::new(&join_attrs);
                    let combined = ShapeWord::new(
                        font_system,
                        &probe_text,
                        &probe_attrs,
                        0..probe_text.len(),
                        level,
                        false,
                        Shaping::Advanced,
                    );
                    let should_merge = if combined.glyphs.len() < 2 {
                        true
                    } else if combined.glyphs.len() == 2 {
                        let g1 = ShapeWord::new(
                            font_system,
                            &probe_text,
                            &probe_attrs,
                            0..1,
                            level,
                            false,
                            Shaping::Advanced,
                        );
                        let g2 = ShapeWord::new(
                            font_system,
                            &probe_text,
                            &probe_attrs,
                            1..2,
                            level,
                            false,
                            Shaping::Advanced,
                        );
                        g1.glyphs.len() == 1
                            && g2.glyphs.len() == 1
                            && if span_rtl {
                                combined.glyphs[0].glyph_id != g2.glyphs[0].glyph_id
                                    || combined.glyphs[1].glyph_id != g1.glyphs[0].glyph_id
                            } else {
                                combined.glyphs[0].glyph_id != g1.glyphs[0].glyph_id
                                    || combined.glyphs[1].glyph_id != g2.glyphs[0].glyph_id
                            }
                    } else {
                        false
                    };
                    if !should_merge {
                        break;
                    }
                    cur_range.end = next_range.end;
                    merged = true;
                    idx += 1;
                }

                let first_b = feature_boundaries.partition_point(|&b| b <= cur_range.start);
                let end_b = feature_boundaries.partition_point(|&b| b < cur_range.end);
                if merged || first_b < end_b {
                    let mut segments = Vec::with_capacity(end_b.saturating_sub(first_b) + 1);
                    let mut cursor = cur_range.start;
                    for &b in &feature_boundaries[first_b..end_b] {
                        if cursor < b {
                            segments.push(cursor..b);
                            cursor = b;
                        }
                    }
                    if cursor < cur_range.end {
                        segments.push(cursor..cur_range.end);
                    }

                    let mut rebuilt = Vec::new();
                    if span_rtl {
                        for seg in segments.into_iter().rev() {
                            let shaped = ShapeWord::new(
                                font_system,
                                line_str,
                                attrs_list,
                                seg,
                                level,
                                false,
                                Shaping::Advanced,
                            );
                            rebuilt.extend(shaped.glyphs);
                        }
                    } else {
                        for seg in segments {
                            let shaped = ShapeWord::new(
                                font_system,
                                line_str,
                                attrs_list,
                                seg,
                                level,
                                false,
                                Shaping::Advanced,
                            );
                            rebuilt.extend(shaped.glyphs);
                        }
                    }
                    if line_rtl {
                        rebuilt.reverse();
                    }
                    word.glyphs = rebuilt;
                }
            }
            merged_words.push(word);
            idx += 1;
        }
        span.words = merged_words;

        if words_reversed {
            span.words.reverse();
        }
    }
}

#[cfg(test)]
mod font_state_tests;
