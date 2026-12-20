use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::sync::{Arc, Mutex};

use cosmic_text::{
    Align, Attrs, AttrsList, Family, FeatureTag, FontFeatures, FontSystem, Hinting, LayoutGlyph,
    LayoutLine, Metrics, ShapeLine, ShapeWord, Shaping, Style, UnderlineStyle, Weight, Wrap,
    fontdb,
    skrifa::{FontRef, GlyphId, MetadataProvider, Tag, instance::Size as SkrifaSize},
};

use crate::error::{DesignError, DesignResult};
use crate::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};
use crate::ir::{
    FontFaceData, LetterSpacing, LineHeight, ListStyle, PositionedGlyph, ShapedGlyphRun,
    ShapedText, TextAlign, TextAlignVertical, TextAutoResize, TextCase, TextData, TextDecoration,
    TextMetrics, TextStyle,
};
use crate::limits::{MemoryReservation, RequestMemoryBudget, ReservationHandle};
use crate::traits::TextShaper;

#[derive(Debug, Clone)]
struct FaceEntry {
    face_id: String,
    family: String,
    face_index: u32,
    italic: bool,
}

struct ShaperState {
    font_system: FontSystem,
    faces_by_db_id: HashMap<fontdb::ID, FaceEntry>,
    db_id_by_face_id: HashMap<String, fontdb::ID>,
    retained_font_bytes: usize,
    budget: Option<RequestMemoryBudget>,
    font_reservations: Vec<MemoryReservation>,
}

impl ShaperState {
    fn from_db(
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

    fn register_face_by_id(&mut self, id: fontdb::ID) -> Option<String> {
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

pub struct CosmicTextShaper {
    state: Mutex<ShaperState>,
}

impl Default for CosmicTextShaper {
    fn default() -> Self {
        Self::new()
    }
}

fn embedded_font_bytes_len() -> usize {
    INTER_FONT_TTF.len() + JETBRAINS_MONO_FONT_TTF.len()
}

fn build_embedded_db() -> fontdb::Database {
    let mut db = fontdb::Database::new();
    db.load_font_data(INTER_FONT_TTF.to_vec());
    db.load_font_data(JETBRAINS_MONO_FONT_TTF.to_vec());
    db.set_sans_serif_family("Inter");
    db.set_serif_family("Inter");
    db.set_monospace_family("JetBrains Mono");
    db
}

fn build_db_from_font_bytes(fonts: Vec<Vec<u8>>) -> (fontdb::Database, usize) {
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

impl CosmicTextShaper {
    pub fn new() -> Self {
        let embedded_bytes = embedded_font_bytes_len();
        Self {
            state: Mutex::new(ShaperState::from_db(
                build_embedded_db(),
                embedded_bytes,
                None,
                Vec::new(),
            )),
        }
    }

    pub fn new_with_budget(budget: RequestMemoryBudget) -> DesignResult<Self> {
        let embedded_bytes = embedded_font_bytes_len();
        let reservation = budget.try_reserve(embedded_bytes)?;
        let db = build_embedded_db();
        Ok(Self {
            state: Mutex::new(ShaperState::from_db(
                db,
                embedded_bytes,
                Some(budget),
                vec![reservation],
            )),
        })
    }

    pub fn with_system_fonts() -> Self {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        db.load_font_data(INTER_FONT_TTF.to_vec());
        db.load_font_data(JETBRAINS_MONO_FONT_TTF.to_vec());
        db.set_sans_serif_family("Inter");
        db.set_serif_family("Inter");
        db.set_monospace_family("JetBrains Mono");
        let embedded_bytes = embedded_font_bytes_len();
        Self {
            state: Mutex::new(ShaperState::from_db(db, embedded_bytes, None, Vec::new())),
        }
    }

    pub fn from_font_bytes_only(fonts: Vec<Vec<u8>>) -> Self {
        let (db, retained_bytes) = build_db_from_font_bytes(fonts);
        Self {
            state: Mutex::new(ShaperState::from_db(db, retained_bytes, None, Vec::new())),
        }
    }

    pub fn from_font_bytes_only_budgeted(
        fonts: Vec<Vec<u8>>,
        budget: RequestMemoryBudget,
    ) -> DesignResult<Self> {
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
        let (db, retained_bytes) = build_db_from_font_bytes(fonts);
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
            )),
        })
    }

    pub fn try_load_font_bytes(&self, bytes: Vec<u8>) -> DesignResult<Vec<String>> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| DesignError::Internal("text shaper mutex poisoned".to_owned()))?;
        let byte_len = bytes.len();
        let reservation = match state.budget.clone() {
            Some(budget) => Some(budget.try_reserve(byte_len)?),
            None => None,
        };
        let ids: Vec<fontdb::ID> = state
            .font_system
            .db_mut()
            .load_font_source(fontdb::Source::Binary(Arc::new(bytes)))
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
        self.shape_text(text, max_width, max_height)
            .map(|shaped| shaped.metrics)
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

struct ParagraphSlice {
    start: usize,
    end: usize,
}

struct TransformedParagraph {
    text: String,
    byte_map: Vec<usize>,
    spans: Vec<(Range<usize>, usize)>,
    fallback_cluster: usize,
}

struct LineGlyphItem {
    font_id: fontdb::ID,
    font_weight: u16,
    font_size: f32,
    font_italic: bool,
    glyph_id: u16,
    x: f32,
    y: f32,
    x_advance: f32,
    cluster: u32,
    style_idx: usize,
    src_start: usize,
    src_end: usize,
    is_ellipsis: bool,
}

struct BudgetTracker<'a> {
    budget: &'a RequestMemoryBudget,
    reservation: MemoryReservation,
}

impl<'a> BudgetTracker<'a> {
    fn new(budget: &'a RequestMemoryBudget, initial_bytes: usize) -> DesignResult<Self> {
        Ok(Self {
            budget,
            reservation: budget.try_reserve(initial_bytes)?,
        })
    }

    fn overflow_err(&self) -> DesignError {
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: self.budget.limit_bytes() as u64,
        }
    }

    fn checked_mul(&self, count: usize, elem_bytes: usize) -> DesignResult<usize> {
        count
            .checked_mul(elem_bytes)
            .ok_or_else(|| self.overflow_err())
    }

    fn reserve_additional(&mut self, additional: usize) -> DesignResult<()> {
        if additional == 0 {
            return Ok(());
        }
        let next = self
            .reservation
            .bytes()
            .checked_add(additional)
            .ok_or_else(|| self.overflow_err())?;
        self.reservation.resize(next)
    }

    fn into_reservation(self) -> MemoryReservation {
        self.reservation
    }
}

type DisjointStyleSpan = (usize, usize, usize);

fn layout_scratch_estimate(
    budget: &RequestMemoryBudget,
    slice_bytes: usize,
) -> DesignResult<usize> {
    let per_byte = std::mem::size_of::<LayoutGlyph>()
        .saturating_add(160)
        .max(256);
    slice_bytes
        .checked_mul(per_byte)
        .and_then(|b| b.checked_add(16 * 1024))
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })
}

fn reserve_vec_push<T>(vec: &mut Vec<T>, tracker: &mut BudgetTracker<'_>) -> DesignResult<()> {
    if vec.len() < vec.capacity() {
        return Ok(());
    }
    let old_cap = vec.capacity();
    let elem_size = std::mem::size_of::<T>();
    let planned_new_cap = if old_cap == 0 {
        4
    } else {
        old_cap
            .checked_mul(2)
            .ok_or_else(|| tracker.overflow_err())?
    };
    let base_bytes = tracker.reservation.bytes();
    let planned_delta = tracker.checked_mul(planned_new_cap - old_cap, elem_size)?;
    let overlap_bytes = tracker.checked_mul(old_cap, elem_size)?;

    tracker.reserve_additional(planned_delta)?;
    let overlap_res = match tracker.budget.try_reserve(overlap_bytes) {
        Ok(res) => res,
        Err(err) => {
            let _ = tracker.reservation.resize(base_bytes);
            return Err(err);
        }
    };

    vec.reserve(1);

    let actual_new_cap = vec.capacity();
    let actual_delta = tracker.checked_mul(actual_new_cap.saturating_sub(old_cap), elem_size)?;
    let target_bytes = base_bytes
        .checked_add(actual_delta)
        .ok_or_else(|| tracker.overflow_err())?;
    drop(overlap_res);
    tracker.reservation.resize(target_bytes)?;
    Ok(())
}

struct KeptVisualLine<'a> {
    para_idx: usize,
    is_rtl: bool,
    line_y: f32,
    line_top: f32,
    line_height: f32,
    line_w: f32,
    first_line_indent: f32,
    glyphs: Vec<LineGlyphItem>,
    last_cluster: usize,
    last_style: &'a TextStyle,
}

struct ParagraphLayoutCtx<'a, 'b> {
    text: &'a TextData,
    byte_map: &'b [usize],
    styles: &'b [&'a TextStyle],
    fallback_cluster: usize,
    para_text_idx: usize,
    para_str: &'b str,
}

#[derive(Clone, Copy)]
struct ParagraphLayoutOpts {
    font_size: f32,
    width_opt: Option<f32>,
    wrap: Wrap,
    align: Align,
}

#[derive(Clone, Copy)]
struct LineVerticalMetrics {
    line_top: f32,
    line_y: f32,
    line_height: f32,
}

struct VisualLinePlacement<'b> {
    layout_line: &'b LayoutLine,
    vmetrics: LineVerticalMetrics,
    is_rtl: bool,
    y_base: f32,
    indent: f32,
    src_offset: usize,
    max_width: Option<f32>,
    is_last_line_of_para: bool,
}

fn layout_line_vertical_metrics(
    layout_line: &LayoutLine,
    local_line_top: &mut f32,
    default_line_height: f32,
) -> Option<LineVerticalMetrics> {
    let line_height = layout_line.line_height_opt.unwrap_or(default_line_height);
    let line_top = *local_line_top;
    let glyph_height = layout_line.max_ascent + layout_line.max_descent;
    let centering_offset = (line_height - glyph_height) * 0.5;
    let line_y = line_top + centering_offset + layout_line.max_ascent;
    *local_line_top += line_height;
    if line_y + layout_line.max_descent < 0.0 {
        return None;
    }
    Some(LineVerticalMetrics {
        line_top,
        line_y,
        line_height,
    })
}

fn build_kept_visual_line<'a>(
    state: &ShaperState,
    para: &ParagraphLayoutCtx<'a, '_>,
    placement: VisualLinePlacement<'_>,
    kept_tracker: &mut BudgetTracker<'_>,
) -> DesignResult<KeptVisualLine<'a>> {
    let layout_line = placement.layout_line;
    let glyphs_bytes = kept_tracker.checked_mul(
        layout_line.glyphs.len(),
        std::mem::size_of::<LineGlyphItem>(),
    )?;
    kept_tracker.reserve_additional(glyphs_bytes)?;

    let line_top = placement.y_base + placement.vmetrics.line_top;
    let line_height = placement.vmetrics.line_height;
    let line_y = placement.y_base + placement.vmetrics.line_y;
    let mut glyphs = Vec::with_capacity(layout_line.glyphs.len());
    let mut last_cluster = para.fallback_cluster;
    let mut last_style_idx = 0usize;

    for g in &layout_line.glyphs {
        let style_idx = g.metadata;
        let span_style = para
            .styles
            .get(style_idx)
            .copied()
            .unwrap_or(&para.text.default_style);
        let entry_italic = state
            .faces_by_db_id
            .get(&g.font_id)
            .is_some_and(|e| e.italic);
        let src_start = g.start + placement.src_offset;
        let src_end = g.end + placement.src_offset;
        let cluster = map_cluster(para.byte_map, src_start, para.fallback_cluster);
        last_cluster = cluster;
        last_style_idx = style_idx;

        let gx = g.x + placement.indent + g.font_size * g.x_offset;
        let gy = line_y - g.font_size * g.y_offset;
        glyphs.push(LineGlyphItem {
            font_id: g.font_id,
            font_weight: g.font_weight.0,
            font_size: g.font_size,
            font_italic: span_style.font.italic || entry_italic,
            glyph_id: g.glyph_id,
            x: gx,
            y: gy,
            x_advance: g.w,
            cluster: cluster as u32,
            style_idx,
            src_start,
            src_end,
            is_ellipsis: false,
        });
    }

    let last_style = para
        .styles
        .get(last_style_idx)
        .copied()
        .unwrap_or(&para.text.default_style);
    let opsz_dx = apply_opsz_advance_deltas(
        state.font_system.db(),
        &mut glyphs,
        para.para_str,
        para.text.align,
        placement.is_rtl,
        placement.max_width,
        placement.is_last_line_of_para,
    );
    let line_w = (layout_line.w + opsz_dx + placement.indent.max(0.0)).max(0.0);

    Ok(KeptVisualLine {
        para_idx: para.para_text_idx,
        is_rtl: placement.is_rtl,
        line_y,
        line_top,
        line_height,
        line_w,
        first_line_indent: placement.indent,
        glyphs,
        last_cluster,
        last_style,
    })
}

fn apply_opsz_advance_deltas(
    db: &fontdb::Database,
    glyphs: &mut [LineGlyphItem],
    para_str: &str,
    align: TextAlign,
    is_rtl: bool,
    max_width: Option<f32>,
    is_last_line_of_para: bool,
) -> f32 {
    if glyphs.is_empty() {
        return 0.0;
    }

    let mut deltas = vec![0.0_f32; glyphs.len()];
    let mut any_delta = false;
    let mut i = 0;
    while i < glyphs.len() {
        let font_id = glyphs[i].font_id;
        let font_weight = glyphs[i].font_weight;
        let font_size = glyphs[i].font_size;
        let fs_bits = font_size.to_bits();
        let mut j = i + 1;
        while j < glyphs.len()
            && glyphs[j].font_id == font_id
            && glyphs[j].font_weight == font_weight
            && glyphs[j].font_size.to_bits() == fs_bits
        {
            j += 1;
        }
        let _ = db.with_face_data(font_id, |bytes, face_index| {
            let Ok(font_ref) = FontRef::from_index(bytes, face_index) else {
                return;
            };
            let axes = font_ref.axes();
            let Some(opsz_axis) = axes.get_by_tag(Tag::new(b"opsz")) else {
                return;
            };
            let clamped = font_size.clamp(opsz_axis.min_value(), opsz_axis.max_value());
            if (clamped - opsz_axis.default_value()).abs() < 1e-3 {
                return;
            }
            let loc_base = axes.location([(Tag::new(b"wght"), f32::from(font_weight))]);
            let loc_opsz = axes.location([
                (Tag::new(b"wght"), f32::from(font_weight)),
                (Tag::new(b"opsz"), font_size),
            ]);
            let sk_size = SkrifaSize::new(font_size);
            let gm_base = font_ref.glyph_metrics(sk_size, &loc_base);
            let gm_opsz = font_ref.glyph_metrics(sk_size, &loc_opsz);
            for (g, delta_slot) in glyphs[i..j].iter().zip(&mut deltas[i..j]) {
                let gid = GlyphId::from(g.glyph_id);
                if let (Some(a_base), Some(a_opsz)) =
                    (gm_base.advance_width(gid), gm_opsz.advance_width(gid))
                {
                    let raw_delta = a_opsz - a_base;
                    if raw_delta.is_finite() {
                        let new_adv = (g.x_advance + raw_delta).max(0.0);
                        let eff_delta = new_adv - g.x_advance;
                        if eff_delta.abs() > 1e-6 {
                            *delta_slot = eff_delta;
                            any_delta = true;
                        }
                    }
                }
            }
        });
        i = j;
    }

    if !any_delta {
        return 0.0;
    }

    let (orig_min_x, orig_max_x) = glyphs_x_bounds(glyphs);

    // Accumulate horizontal shifts in visual left-to-right order so RTL runs never overlap.
    let mut visual_order: Vec<usize> = (0..glyphs.len()).collect();
    visual_order.sort_by(|&a, &b| {
        glyphs[a]
            .x
            .total_cmp(&glyphs[b].x)
            .then_with(|| glyphs[a].x_advance.total_cmp(&glyphs[b].x_advance))
            .then_with(|| a.cmp(&b))
    });

    let mut total_dx = 0.0_f32;
    for &idx in &visual_order {
        glyphs[idx].x += total_dx;
        let d = deltas[idx];
        if d != 0.0 {
            glyphs[idx].x_advance = (glyphs[idx].x_advance + d).max(0.0);
            total_dx += d;
        }
    }

    if align == TextAlign::Justified
        && !is_last_line_of_para
        && let Some(mw) = max_width
        && mw.is_finite()
        && mw > 0.0
    {
        let is_ws_glyph = |g: &LineGlyphItem| -> bool {
            para_str
                .get(g.src_start..g.src_end)
                .is_some_and(|s| !s.is_empty() && s.chars().all(char::is_whitespace))
        };
        if let (Some(first_non_ws), Some(last_non_ws)) = (
            visual_order
                .iter()
                .position(|&idx| !is_ws_glyph(&glyphs[idx])),
            visual_order
                .iter()
                .rposition(|&idx| !is_ws_glyph(&glyphs[idx])),
        ) && first_non_ws < last_non_ws
        {
            let mut content_max_x = f32::NEG_INFINITY;
            for &idx in &visual_order[first_non_ws..=last_non_ws] {
                content_max_x = content_max_x.max(glyphs[idx].x + glyphs[idx].x_advance);
            }
            let mut gaps: Vec<(usize, bool, f32, f32, f32)> = Vec::new();
            for pos in first_non_ws..last_non_ws {
                let cur = &glyphs[visual_order[pos]];
                let nxt = &glyphs[visual_order[pos + 1]];
                let cur_is_ws = is_ws_glyph(cur);
                let raw_gap = (nxt.x - (cur.x + cur.x_advance)).max(0.0);
                if cur_is_ws {
                    gaps.push((pos, true, cur.x_advance, raw_gap, cur.font_size));
                } else if !is_ws_glyph(nxt) && raw_gap > 0.5 {
                    gaps.push((pos, false, 0.0, raw_gap, cur.font_size));
                }
            }
            let slack = mw - content_max_x;
            if !gaps.is_empty() && slack > 1e-4 {
                let extra = slack / (gaps.len() as f32);
                let mut gap_cursor = 0usize;
                let mut cum_shift = 0.0_f32;
                for (pos, &idx) in visual_order.iter().enumerate() {
                    glyphs[idx].x += cum_shift;
                    if gap_cursor < gaps.len() && gaps[gap_cursor].0 == pos {
                        if gaps[gap_cursor].1 {
                            glyphs[idx].x_advance += extra;
                        }
                        cum_shift += extra;
                        gap_cursor += 1;
                    }
                }
                return total_dx + cum_shift;
            } else if !gaps.is_empty() && slack < -1e-4 {
                let excess = -slack;
                let avails: Vec<f32> = gaps
                    .iter()
                    .map(|&(_, is_ws, adv, raw_gap, fs)| {
                        let min_space = (fs * 0.25).max(1.0);
                        if is_ws {
                            (adv + raw_gap - min_space).max(0.0)
                        } else {
                            (raw_gap - min_space).max(0.0)
                        }
                    })
                    .collect();
                let total_avail: f32 = avails.iter().copied().sum();
                if total_avail > 1e-4 {
                    let factor = (excess / total_avail).min(1.0);
                    let mut gap_cursor = 0usize;
                    let mut cum_shrink = 0.0_f32;
                    for (pos, &idx) in visual_order.iter().enumerate() {
                        glyphs[idx].x -= cum_shrink;
                        if gap_cursor < gaps.len() && gaps[gap_cursor].0 == pos {
                            let shrink = avails[gap_cursor] * factor;
                            if gaps[gap_cursor].1 {
                                let adv_shrink = (shrink - gaps[gap_cursor].3).max(0.0);
                                glyphs[idx].x_advance =
                                    (glyphs[idx].x_advance - adv_shrink).max(0.0);
                            }
                            cum_shrink += shrink;
                            gap_cursor += 1;
                        }
                    }
                    return total_dx - cum_shrink;
                }
            }
        }
        return total_dx;
    }

    if total_dx.abs() > 1e-5 {
        let align_shift = match align {
            TextAlign::Center => -total_dx * 0.5,
            TextAlign::Right => -total_dx,
            TextAlign::Justified if is_rtl => -total_dx,
            TextAlign::Left
                if is_rtl
                    && max_width.is_some_and(|mw| {
                        mw.is_finite() && (mw - orig_max_x).abs() <= 1.0 && orig_min_x > 1.0
                    }) =>
            {
                -total_dx
            }
            TextAlign::Left | TextAlign::Justified => 0.0,
        };
        if align_shift != 0.0 {
            for g in glyphs.iter_mut() {
                g.x += align_shift;
            }
        }
    }
    total_dx
}

fn shape_with_state(
    state: &mut ShaperState,
    text: &TextData,
    max_width: Option<f32>,
    max_height: Option<f32>,
    budget: &RequestMemoryBudget,
) -> DesignResult<ShapedText> {
    let default_font_size = sanitize_font_size(text.default_style.font_size);
    let default_line_height = effective_line_height(&text.default_style, default_font_size);
    let align = map_align(text.align);
    let width_opt = max_width.filter(|w| w.is_finite()).map(|w| w.max(0.0));
    let height_opt = max_height.filter(|h| h.is_finite()).map(|h| h.max(0.0));
    let wrap = match text.auto_resize {
        TextAutoResize::WidthAndHeight => Wrap::None,
        TextAutoResize::None | TextAutoResize::Height | TextAutoResize::Truncate => {
            if width_opt.is_some() {
                Wrap::WordOrGlyph
            } else {
                Wrap::None
            }
        }
    };
    let paragraph_spacing = if text.paragraph_spacing.is_finite() {
        text.paragraph_spacing.max(0.0)
    } else {
        0.0
    };
    let paragraph_indent = if text.paragraph_indent.is_finite() {
        text.paragraph_indent
    } else {
        0.0
    };

    if text.max_lines == Some(0) {
        return Ok(ShapedText {
            metrics: TextMetrics {
                width: 0.0,
                height: 0.0,
                baseline: 0.0,
                line_count: 0,
            },
            runs: Vec::new(),
            truncated: !text.content.is_empty(),
            budget_guard: ReservationHandle::default(),
        });
    }

    let max_lines = text.max_lines.map(|n| n as usize);
    let height_truncates = text.auto_resize == TextAutoResize::Truncate && height_opt.is_some();

    let mut kept_tracker = BudgetTracker::new(budget, 0)?;
    let mut para_texts: Vec<String> = Vec::new();
    let mut kept_lines: Vec<KeptVisualLine<'_>> = Vec::new();
    let mut truncated = false;
    let mut y_cursor = 0.0_f32;
    let mut last_kept_para_idx: Option<usize> = None;

    let content_bytes = text.content.as_bytes();
    let mut para_cursor = 0usize;
    let mut para_done = false;
    let mut para_idx = 0usize;

    {
        let (all_styles, disjoint_spans, _style_spans_res) = flatten_style_runs(text, budget)?;
        let mut span_cursor = 0usize;

        'outer: while let Some((para_slice, has_next_para)) =
            next_paragraph(content_bytes, &mut para_cursor, &mut para_done)
        {
            let raw_para_len = para_slice.end.saturating_sub(para_slice.start);
            let scratch_per_byte = std::mem::size_of::<usize>().saturating_add(3);
            let initial_scratch =
                kept_tracker.checked_mul(raw_para_len.saturating_add(1), scratch_per_byte)?;
            let mut para_scratch = BudgetTracker::new(budget, initial_scratch)?;

            let TransformedParagraph {
                text: para_text,
                byte_map,
                spans,
                fallback_cluster,
            } = build_paragraph(
                text,
                para_idx,
                &para_slice,
                &all_styles,
                &disjoint_spans,
                &mut span_cursor,
            );

            let spans_bytes = para_scratch.checked_mul(
                spans.capacity(),
                std::mem::size_of::<(Range<usize>, usize)>(),
            )?;
            para_scratch.reserve_additional(spans_bytes)?;
            if para_text.len() > raw_para_len {
                let extra =
                    para_scratch.checked_mul(para_text.len() - raw_para_len, scratch_per_byte)?;
                para_scratch.reserve_additional(extra)?;
            }
            reserve_vec_push(&mut para_texts, &mut kept_tracker)?;
            kept_tracker.reserve_additional(para_text.capacity())?;
            let para_text_idx = para_texts.len();
            para_texts.push(para_text);

            let default_attrs = build_attrs(
                &text.default_style,
                0,
                default_font_size,
                default_line_height,
            );
            let mut attrs_list = AttrsList::new(&default_attrs);

            for (range, style_idx) in &spans {
                if *style_idx == 0 || range.is_empty() {
                    continue;
                }
                if let Some(style) = all_styles.get(*style_idx) {
                    let fs = sanitize_font_size(style.font_size);
                    let lh = effective_line_height(style, fs);
                    let attrs = build_attrs(style, *style_idx, fs, lh);
                    attrs_list.add_span(range.clone(), &attrs);
                }
            }

            let para_ctx = ParagraphLayoutCtx {
                text,
                byte_map: &byte_map,
                styles: &all_styles,
                fallback_cluster,
                para_text_idx,
                para_str: para_texts[para_text_idx].as_str(),
            };
            let para_feature_boundaries = collect_feature_boundaries(
                &spans,
                0,
                para_texts[para_text_idx].len(),
                &all_styles,
                &text.default_style,
            );

            if paragraph_indent != 0.0
                && let Some(max_w) = width_opt
                && wrap != Wrap::None
                && !para_texts[para_text_idx].is_empty()
            {
                let first_line_w = (max_w - paragraph_indent).max(1.0);
                let first_outcome = {
                    let first_scratch_bytes =
                        layout_scratch_estimate(budget, para_texts[para_text_idx].len())?;
                    let _first_layout_scratch = budget.try_reserve(first_scratch_bytes)?;
                    let (first_rtl, first_layout_lines) = shape_and_layout_paragraph(
                        &mut state.font_system,
                        para_texts[para_text_idx].as_str(),
                        &attrs_list,
                        &para_feature_boundaries,
                        ParagraphLayoutOpts {
                            font_size: default_font_size,
                            width_opt: Some(first_line_w),
                            wrap,
                            align,
                        },
                    );

                    let mut local_line_top = 0.0_f32;
                    let mut runs_iter = first_layout_lines.iter().filter_map(|layout_line| {
                        layout_line_vertical_metrics(
                            layout_line,
                            &mut local_line_top,
                            default_line_height,
                        )
                        .map(|vmetrics| (layout_line, vmetrics))
                    });
                    if let Some((first_line, first_vmetrics)) = runs_iter.next() {
                        if let Some(limit) = max_lines
                            && kept_lines.len() >= limit
                        {
                            truncated = true;
                            break 'outer;
                        }
                        let line_top = y_cursor + first_vmetrics.line_top;
                        let line_height = first_vmetrics.line_height;
                        if height_truncates
                            && let Some(max_h) = height_opt
                            && !kept_lines.is_empty()
                            && line_top + line_height > max_h
                        {
                            truncated = true;
                            break 'outer;
                        }

                        let para_str = para_texts[para_text_idx].as_str();
                        let end_byte = first_line.glyphs.iter().map(|g| g.end).max().unwrap_or(0);
                        let end_byte = floor_char_boundary(para_str, end_byte);
                        let next_run_opt = runs_iter.next().map(|(line, _)| line);

                        let tail_start_opt = if next_run_opt.is_some() || end_byte < para_str.len()
                        {
                            let mut ts = if end_byte > 0 {
                                let mut cur = end_byte;
                                while cur < para_str.len()
                                    && matches!(para_str.as_bytes()[cur], b' ' | b'\t')
                                {
                                    cur += 1;
                                }
                                cur
                            } else if let Some(next_run) = next_run_opt {
                                next_run
                                    .glyphs
                                    .iter()
                                    .map(|g| g.start)
                                    .min()
                                    .map(|s| floor_char_boundary(para_str, s))
                                    .unwrap_or(para_str.len())
                            } else {
                                para_str.len()
                            };
                            ts = floor_char_boundary(para_str, ts);
                            (ts < para_str.len()).then_some(ts)
                        } else {
                            None
                        };

                        reserve_vec_push(&mut kept_lines, &mut kept_tracker)?;
                        let kept0 = build_kept_visual_line(
                            state,
                            &para_ctx,
                            VisualLinePlacement {
                                layout_line: first_line,
                                vmetrics: first_vmetrics,
                                is_rtl: first_rtl,
                                y_base: y_cursor,
                                indent: paragraph_indent,
                                src_offset: 0,
                                max_width: Some(max_w),
                                is_last_line_of_para: tail_start_opt.is_none(),
                            },
                            &mut kept_tracker,
                        )?;
                        let tail_y_cursor = kept0.line_top + kept0.line_height;
                        kept_lines.push(kept0);
                        last_kept_para_idx = Some(para_idx);

                        Some((tail_y_cursor, tail_start_opt))
                    } else {
                        None
                    }
                };

                if let Some((tail_y_cursor, Some(tail_start))) = first_outcome {
                    if let Some(limit) = max_lines
                        && kept_lines.len() >= limit
                    {
                        truncated = true;
                        break 'outer;
                    }
                    let tail_str = &para_texts[para_text_idx][tail_start..];
                    let tail_scratch_bytes = layout_scratch_estimate(budget, tail_str.len())?;
                    let _tail_layout_scratch = budget.try_reserve(tail_scratch_bytes)?;

                    let mut tail_attrs = AttrsList::new(&default_attrs);
                    for (range, style_idx) in &spans {
                        if *style_idx == 0 || range.end <= tail_start {
                            continue;
                        }
                        let s = range.start.saturating_sub(tail_start).min(tail_str.len());
                        let e = range.end.saturating_sub(tail_start).min(tail_str.len());
                        if s < e
                            && let Some(style) = all_styles.get(*style_idx)
                        {
                            let fs = sanitize_font_size(style.font_size);
                            let lh = effective_line_height(style, fs);
                            let attrs = build_attrs(style, *style_idx, fs, lh);
                            tail_attrs.add_span(s..e, &attrs);
                        }
                    }

                    let tail_feature_boundaries = collect_feature_boundaries(
                        &spans,
                        tail_start,
                        tail_str.len(),
                        &all_styles,
                        &text.default_style,
                    );
                    let (tail_rtl, tail_layout_lines) = shape_and_layout_paragraph(
                        &mut state.font_system,
                        tail_str,
                        &tail_attrs,
                        &tail_feature_boundaries,
                        ParagraphLayoutOpts {
                            font_size: default_font_size,
                            width_opt: Some(max_w),
                            wrap,
                            align,
                        },
                    );

                    let mut local_line_top = 0.0_f32;
                    let tail_total = tail_layout_lines.len();
                    for (tail_idx, tail_line) in tail_layout_lines.iter().enumerate() {
                        let Some(tail_vmetrics) = layout_line_vertical_metrics(
                            tail_line,
                            &mut local_line_top,
                            default_line_height,
                        ) else {
                            continue;
                        };
                        if let Some(limit) = max_lines
                            && kept_lines.len() >= limit
                        {
                            truncated = true;
                            break 'outer;
                        }
                        let t_line_top = tail_y_cursor + tail_vmetrics.line_top;
                        let t_line_height = tail_vmetrics.line_height;
                        if height_truncates
                            && let Some(max_h) = height_opt
                            && !kept_lines.is_empty()
                            && t_line_top + t_line_height > max_h
                        {
                            truncated = true;
                            break 'outer;
                        }

                        reserve_vec_push(&mut kept_lines, &mut kept_tracker)?;
                        let kept_tail = build_kept_visual_line(
                            state,
                            &para_ctx,
                            VisualLinePlacement {
                                layout_line: tail_line,
                                vmetrics: tail_vmetrics,
                                is_rtl: tail_rtl,
                                y_base: tail_y_cursor,
                                indent: 0.0,
                                src_offset: tail_start,
                                max_width: Some(max_w),
                                is_last_line_of_para: tail_idx + 1 == tail_total,
                            },
                            &mut kept_tracker,
                        )?;
                        kept_lines.push(kept_tail);
                        last_kept_para_idx = Some(para_idx);
                    }
                }
            } else {
                let layout_scratch_bytes =
                    layout_scratch_estimate(budget, para_texts[para_text_idx].len())?;
                let _layout_scratch = budget.try_reserve(layout_scratch_bytes)?;
                let (para_rtl, layout_lines) = shape_and_layout_paragraph(
                    &mut state.font_system,
                    para_texts[para_text_idx].as_str(),
                    &attrs_list,
                    &para_feature_boundaries,
                    ParagraphLayoutOpts {
                        font_size: default_font_size,
                        width_opt,
                        wrap,
                        align,
                    },
                );

                let mut local_line_top = 0.0_f32;
                let mut local_line_idx = 0usize;
                let total_lines = layout_lines.len();
                for (line_idx, layout_line) in layout_lines.iter().enumerate() {
                    let Some(vmetrics) = layout_line_vertical_metrics(
                        layout_line,
                        &mut local_line_top,
                        default_line_height,
                    ) else {
                        continue;
                    };
                    if let Some(limit) = max_lines
                        && kept_lines.len() >= limit
                    {
                        truncated = true;
                        break 'outer;
                    }

                    let line_top = y_cursor + vmetrics.line_top;
                    let line_height = vmetrics.line_height;
                    if height_truncates
                        && let Some(max_h) = height_opt
                        && !kept_lines.is_empty()
                        && line_top + line_height > max_h
                    {
                        truncated = true;
                        break 'outer;
                    }

                    let indent = if local_line_idx == 0 && paragraph_indent != 0.0 {
                        paragraph_indent
                    } else {
                        0.0
                    };
                    local_line_idx += 1;
                    reserve_vec_push(&mut kept_lines, &mut kept_tracker)?;
                    let kept = build_kept_visual_line(
                        state,
                        &para_ctx,
                        VisualLinePlacement {
                            layout_line,
                            vmetrics,
                            is_rtl: para_rtl,
                            y_base: y_cursor,
                            indent,
                            src_offset: 0,
                            max_width: width_opt,
                            is_last_line_of_para: line_idx + 1 == total_lines,
                        },
                        &mut kept_tracker,
                    )?;
                    kept_lines.push(kept);
                    last_kept_para_idx = Some(para_idx);
                }
            }

            if let Some(last) = kept_lines.last()
                && last_kept_para_idx == Some(para_idx)
            {
                y_cursor = last.line_top + last.line_height;
                if has_next_para {
                    y_cursor += paragraph_spacing;
                }
            }
            para_idx += 1;
        }
    }

    if truncated && let Some(last_line) = kept_lines.last_mut() {
        let first_line_indent = last_line.first_line_indent;
        append_ellipsis(
            state,
            last_line,
            width_opt,
            text.align,
            first_line_indent,
            &text.content,
            &mut kept_tracker,
        )?;
    }

    let total_height = kept_lines
        .last()
        .map_or(0.0, |line| (line.line_top + line.line_height).max(0.0));
    let v_offset = match (height_opt, text.align_vertical) {
        (Some(max_h), TextAlignVertical::Center) if total_height < max_h => {
            (max_h - total_height) * 0.5
        }
        (Some(max_h), TextAlignVertical::Bottom) if total_height < max_h => max_h - total_height,
        _ => 0.0,
    };

    let mut output_tracker = BudgetTracker::new(budget, 0)?;
    let mut runs = Vec::new();
    let mut max_line_width = 0.0_f32;
    for line in &kept_lines {
        if line.line_w > max_line_width {
            max_line_width = line.line_w;
        }
        let shifted_line_y = line.line_y + v_offset;
        push_grouped_runs(
            state,
            &para_texts,
            line,
            shifted_line_y,
            v_offset,
            &mut output_tracker,
            &mut runs,
        )?;
    }

    let baseline = kept_lines
        .first()
        .map_or(0.0, |line| line.line_y + v_offset);
    let mut shaped = ShapedText {
        metrics: TextMetrics {
            width: max_line_width,
            height: total_height,
            baseline,
            line_count: kept_lines.len(),
        },
        runs,
        truncated,
        budget_guard: ReservationHandle::default(),
    };
    shaped.budget_guard.push(output_tracker.into_reservation());
    shaped.normalize();
    Ok(shaped)
}

struct LogicalCluster {
    glyph_indices: Vec<usize>,
    min_src_start: usize,
    max_src_end: usize,
    cluster: usize,
}

fn detect_line_is_rtl(line: &KeptVisualLine<'_>) -> bool {
    if line.is_rtl {
        return true;
    }
    let mut leftmost: Option<(f32, usize)> = None;
    let mut rightmost: Option<(f32, usize)> = None;
    for g in &line.glyphs {
        if g.is_ellipsis {
            continue;
        }
        let lx = g.x;
        let rx = g.x + g.x_advance;
        if leftmost.is_none_or(|(best_x, _)| lx < best_x) {
            leftmost = Some((lx, g.src_start));
        }
        if rightmost.is_none_or(|(best_x, _)| rx > best_x) {
            rightmost = Some((rx, g.src_start));
        }
    }
    matches!((leftmost, rightmost), (Some((_, l_src)), Some((_, r_src))) if l_src > r_src)
}

fn group_logical_clusters(glyphs: &[LineGlyphItem]) -> Vec<LogicalCluster> {
    if glyphs.is_empty() {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..glyphs.len()).collect();
    order.sort_by_key(|&idx| {
        let g = &glyphs[idx];
        (g.src_start, g.cluster, g.src_end, idx)
    });

    let mut clusters: Vec<LogicalCluster> = Vec::new();
    for idx in order {
        let g = &glyphs[idx];
        let g_cluster = g.cluster as usize;
        let joins_prev = clusters.last().is_some_and(|prev| {
            g.src_start < prev.max_src_end
                || (g.src_start == prev.min_src_start && g.src_end == prev.max_src_end)
        });
        if joins_prev && let Some(prev) = clusters.last_mut() {
            prev.glyph_indices.push(idx);
            prev.min_src_start = prev.min_src_start.min(g.src_start);
            prev.max_src_end = prev.max_src_end.max(g.src_end);
            prev.cluster = prev.cluster.min(g_cluster);
        } else {
            clusters.push(LogicalCluster {
                glyph_indices: vec![idx],
                min_src_start: g.src_start,
                max_src_end: g.src_end,
                cluster: g_cluster,
            });
        }
    }
    clusters
}

fn kept_glyphs_x_bounds(glyphs: &[LineGlyphItem], kept: &[bool]) -> (f32, f32, bool) {
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut any = false;
    for (g, &is_kept) in glyphs.iter().zip(kept.iter()) {
        if !is_kept {
            continue;
        }
        any = true;
        min_x = min_x.min(g.x);
        max_x = max_x.max(g.x + g.x_advance);
    }
    if any && min_x.is_finite() && max_x.is_finite() {
        (min_x, max_x, true)
    } else {
        (0.0, 0.0, false)
    }
}

fn append_ellipsis(
    state: &mut ShaperState,
    line: &mut KeptVisualLine<'_>,
    width_opt: Option<f32>,
    align: TextAlign,
    first_line_indent: f32,
    full_content: &str,
    kept_tracker: &mut BudgetTracker<'_>,
) -> DesignResult<()> {
    let ell_scratch_bytes = layout_scratch_estimate(kept_tracker.budget, "…".len())?;
    let _ell_layout_scratch = kept_tracker.budget.try_reserve(ell_scratch_bytes)?;
    let fs = sanitize_font_size(line.last_style.font_size);
    let lh = effective_line_height(line.last_style, fs);
    let attrs = build_attrs(line.last_style, 0, fs, lh);
    let ell_attrs = AttrsList::new(&attrs);
    let ell_shape = ShapeLine::new(
        &mut state.font_system,
        "…",
        &ell_attrs,
        Shaping::Advanced,
        8,
    );
    let ell_lines = ell_shape.layout(fs, None, Wrap::None, None, None, Hinting::Disabled);

    let Some(ell_run) = ell_lines.first() else {
        return Ok(());
    };
    let ell_glyphs: &[LayoutGlyph] = &ell_run.glyphs;
    if ell_glyphs.is_empty() {
        return Ok(());
    }
    let ell_w = ell_run.w.max(0.0);
    let line_is_rtl = detect_line_is_rtl(line);
    let content_left = first_line_indent;

    // Omit content and ellipsis when even "…" exceeds the available line width.
    if let Some(max_w) = width_opt {
        let avail_w = (max_w - content_left).max(0.0);
        if avail_w <= 0.0 || ell_w > avail_w {
            line.glyphs.clear();
            line.line_w = 0.0;
            return Ok(());
        }
    }

    let mut trunc_cluster = floor_char_boundary(full_content, line.last_cluster);
    if let Some(max_w) = width_opt {
        let avail_w = (max_w - content_left).max(0.0);
        let mut clusters = group_logical_clusters(&line.glyphs);
        let mut kept = vec![true; line.glyphs.len()];

        loop {
            let (min_x, max_x, any_kept) = kept_glyphs_x_bounds(&line.glyphs, &kept);
            if !any_kept {
                break;
            }
            let used_w = (max_x - min_x).max(0.0);
            if used_w + ell_w <= avail_w {
                break;
            }
            let Some(popped) = clusters.pop() else {
                break;
            };
            trunc_cluster = floor_char_boundary(full_content, popped.cluster);

            let mut rem_min = f32::INFINITY;
            let mut rem_max = f32::NEG_INFINITY;
            let mut rem_adv = 0.0_f32;
            for &gi in &popped.glyph_indices {
                kept[gi] = false;
                let g = &line.glyphs[gi];
                rem_min = rem_min.min(g.x);
                rem_max = rem_max.max(g.x + g.x_advance);
                rem_adv += g.x_advance;
            }
            if rem_min.is_finite()
                && rem_max.is_finite()
                && rem_adv > 0.0
                && rem_min > min_x
                && rem_max < max_x
            {
                for (gi, g) in line.glyphs.iter_mut().enumerate() {
                    if kept[gi] && g.x >= rem_max - 1e-4 {
                        g.x -= rem_adv;
                    }
                }
            }
        }

        let mut keep_iter = kept.into_iter();
        line.glyphs.retain(|_| keep_iter.next().unwrap_or(false));
    }

    let ell_bytes =
        kept_tracker.checked_mul(ell_glyphs.len(), std::mem::size_of::<LineGlyphItem>())?;
    kept_tracker.reserve_additional(ell_bytes)?;

    let insert_x = if line.glyphs.is_empty() {
        if matches!(align, TextAlign::Left | TextAlign::Justified) {
            content_left
        } else {
            0.0
        }
    } else {
        let (rem_min_x, rem_max_x) = glyphs_x_bounds(&line.glyphs);
        if line_is_rtl {
            rem_min_x - ell_w
        } else {
            rem_max_x
        }
    };

    for g in ell_glyphs {
        let entry_italic = state
            .faces_by_db_id
            .get(&g.font_id)
            .is_some_and(|e| e.italic);
        line.glyphs.push(LineGlyphItem {
            font_id: g.font_id,
            font_weight: g.font_weight.0,
            font_size: g.font_size,
            font_italic: line.last_style.font.italic || entry_italic,
            glyph_id: g.glyph_id,
            x: insert_x + g.x + g.font_size * g.x_offset,
            y: line.line_y - g.font_size * g.y_offset,
            x_advance: g.w,
            cluster: trunc_cluster as u32,
            style_idx: usize::MAX,
            src_start: 0,
            src_end: 0,
            is_ellipsis: true,
        });
    }

    let (cur_min_x, cur_max_x) = glyphs_x_bounds(&line.glyphs);
    let new_w = (cur_max_x - cur_min_x).max(0.0);
    if !line.glyphs.is_empty() {
        let desired_min_x = if let Some(max_w) = width_opt {
            let avail_w = (max_w - content_left).max(0.0);
            match align {
                TextAlign::Center => Some(content_left + ((avail_w - new_w) * 0.5).max(0.0)),
                TextAlign::Right => Some(content_left + (avail_w - new_w).max(0.0)),
                TextAlign::Left | TextAlign::Justified => line_is_rtl.then_some(content_left),
            }
        } else if line_is_rtl && cur_min_x < content_left {
            Some(content_left)
        } else {
            None
        };
        if let Some(target_min_x) = desired_min_x {
            let dx = target_min_x - cur_min_x;
            if dx != 0.0 {
                for g in &mut line.glyphs {
                    g.x += dx;
                }
            }
        }
    }

    line.line_w = if matches!(align, TextAlign::Left | TextAlign::Justified) {
        new_w + first_line_indent.max(0.0)
    } else {
        new_w
    };
    Ok(())
}

fn push_grouped_runs(
    state: &mut ShaperState,
    para_texts: &[String],
    line: &KeptVisualLine<'_>,
    line_y: f32,
    v_offset: f32,
    output_tracker: &mut BudgetTracker<'_>,
    out: &mut Vec<ShapedGlyphRun>,
) -> DesignResult<()> {
    let para_text = para_texts
        .get(line.para_idx)
        .map(String::as_str)
        .unwrap_or("");
    let mut i = 0usize;
    while i < line.glyphs.len() {
        let first = &line.glyphs[i];
        let key = (
            first.font_id,
            first.font_weight,
            first.font_size.to_bits(),
            first.font_italic,
            first.is_ellipsis,
            first.style_idx,
        );
        let mut j = i + 1;
        while j < line.glyphs.len() {
            let g = &line.glyphs[j];
            let next_key = (
                g.font_id,
                g.font_weight,
                g.font_size.to_bits(),
                g.font_italic,
                g.is_ellipsis,
                g.style_idx,
            );
            if next_key != key {
                break;
            }
            j += 1;
        }

        let group = &line.glyphs[i..j];
        let _ = state.register_face_by_id(first.font_id);
        let (face_id, font_family, face_index) = state
            .faces_by_db_id
            .get(&first.font_id)
            .map(|entry| {
                (
                    entry.face_id.clone(),
                    entry.family.clone(),
                    entry.face_index,
                )
            })
            .unwrap_or_else(|| (format!("unknown-{}#0", first.font_id), String::new(), 0));

        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_src = usize::MAX;
        let mut max_src = 0usize;
        for g in group {
            min_x = min_x.min(g.x);
            max_x = max_x.max(g.x + g.x_advance);
            if !g.is_ellipsis {
                min_src = min_src.min(g.src_start);
                max_src = max_src.max(g.src_end);
            }
        }

        let run_text_slice = if first.is_ellipsis {
            "…"
        } else if min_src <= max_src && min_src <= para_text.len() {
            let s = floor_char_boundary(para_text, min_src);
            let e = floor_char_boundary(para_text, max_src.min(para_text.len()));
            if s <= e { &para_text[s..e] } else { "" }
        } else {
            ""
        };

        reserve_vec_push(out, output_tracker)?;
        let glyphs_bytes =
            output_tracker.checked_mul(group.len(), std::mem::size_of::<PositionedGlyph>())?;
        let run_bytes = glyphs_bytes
            .checked_add(run_text_slice.len())
            .and_then(|b| b.checked_add(face_id.len()))
            .and_then(|b| b.checked_add(font_family.len()))
            .ok_or_else(|| output_tracker.overflow_err())?;
        output_tracker.reserve_additional(run_bytes)?;

        let mut positioned = Vec::with_capacity(group.len());
        for g in group {
            positioned.push(PositionedGlyph {
                glyph_id: g.glyph_id,
                x: g.x,
                y: g.y + v_offset,
                x_advance: g.x_advance,
                cluster: g.cluster,
            });
        }

        let x = if min_x.is_finite() { min_x } else { 0.0 };
        let width = if min_x.is_finite() && max_x.is_finite() {
            (max_x - min_x).max(0.0)
        } else {
            0.0
        };

        out.push(ShapedGlyphRun {
            font_family,
            font_weight: first.font_weight,
            font_italic: first.font_italic,
            font_size: first.font_size,
            face_id,
            face_index,
            line_y,
            text: run_text_slice.to_owned(),
            x,
            width,
            glyphs: positioned,
        });

        i = j;
    }
    Ok(())
}

fn glyphs_x_bounds(glyphs: &[LineGlyphItem]) -> (f32, f32) {
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    for g in glyphs {
        min_x = min_x.min(g.x);
        max_x = max_x.max(g.x + g.x_advance);
    }
    if min_x.is_finite() && max_x.is_finite() {
        (min_x, max_x)
    } else {
        (0.0, 0.0)
    }
}

fn next_paragraph(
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

fn flatten_style_runs<'a>(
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

fn build_paragraph(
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

fn build_attrs<'a>(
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

fn normalize_font_features(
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

fn estimate_layout_line_opsz_delta(db: &fontdb::Database, glyphs: &[LayoutGlyph]) -> f32 {
    let mut total_delta = 0.0_f32;
    let mut i = 0;
    while i < glyphs.len() {
        let font_id = glyphs[i].font_id;
        let font_weight = glyphs[i].font_weight.0;
        let font_size = glyphs[i].font_size;
        let fs_bits = font_size.to_bits();
        let mut j = i + 1;
        while j < glyphs.len()
            && glyphs[j].font_id == font_id
            && glyphs[j].font_weight.0 == font_weight
            && glyphs[j].font_size.to_bits() == fs_bits
        {
            j += 1;
        }
        if let Some(run_delta) = db
            .with_face_data(font_id, |bytes, face_index| -> Option<f32> {
                let font_ref = FontRef::from_index(bytes, face_index).ok()?;
                let axes = font_ref.axes();
                let opsz_axis = axes.get_by_tag(Tag::new(b"opsz"))?;
                let clamped = font_size.clamp(opsz_axis.min_value(), opsz_axis.max_value());
                if (clamped - opsz_axis.default_value()).abs() < 1e-3 {
                    return None;
                }
                let loc_base = axes.location([(Tag::new(b"wght"), f32::from(font_weight))]);
                let loc_opsz = axes.location([
                    (Tag::new(b"wght"), f32::from(font_weight)),
                    (Tag::new(b"opsz"), font_size),
                ]);
                let sk_size = SkrifaSize::new(font_size);
                let gm_base = font_ref.glyph_metrics(sk_size, &loc_base);
                let gm_opsz = font_ref.glyph_metrics(sk_size, &loc_opsz);
                let mut local = 0.0_f32;
                for g in &glyphs[i..j] {
                    let gid = GlyphId::from(g.glyph_id);
                    if let (Some(a_base), Some(a_opsz)) =
                        (gm_base.advance_width(gid), gm_opsz.advance_width(gid))
                    {
                        let raw_delta = a_opsz - a_base;
                        if raw_delta.is_finite() {
                            let new_adv = (g.w + raw_delta).max(0.0);
                            local += new_adv - g.w;
                        }
                    }
                }
                Some(local)
            })
            .flatten()
        {
            total_delta += run_delta;
        }
        i = j;
    }
    total_delta
}

fn line_has_wrappable_breakpoint(line_str: &str, glyphs: &[LayoutGlyph]) -> bool {
    if glyphs.len() <= 1 {
        return false;
    }
    let mut min_start = usize::MAX;
    let mut max_end = 0usize;
    let first_start = glyphs[0].start;
    let mut multiple_clusters = false;
    for g in glyphs {
        min_start = min_start.min(g.start);
        max_end = max_end.max(g.end);
        if g.start != first_start {
            multiple_clusters = true;
        }
    }
    if min_start < max_end
        && let Some(slice) = line_str.get(min_start..max_end)
        && slice.chars().any(char::is_whitespace)
    {
        return true;
    }
    multiple_clusters
}

fn shape_and_layout_paragraph(
    font_system: &mut FontSystem,
    line_str: &str,
    attrs_list: &AttrsList,
    feature_boundaries: &[usize],
    opts: ParagraphLayoutOpts,
) -> (bool, Vec<LayoutLine>) {
    let mut shape_line = ShapeLine::new(font_system, line_str, attrs_list, Shaping::Advanced, 8);
    // Split runs across OpenType feature changes since cosmic-text 0.19 ignores font_features in Attrs::compatible.
    split_shape_line_on_feature_boundaries(
        font_system,
        line_str,
        attrs_list,
        &mut shape_line,
        feature_boundaries,
    );
    let rtl = shape_line.rtl;
    let mut layout_lines = shape_line.layout(
        opts.font_size,
        opts.width_opt,
        opts.wrap,
        Some(opts.align),
        None,
        Hinting::Disabled,
    );
    if opts.wrap != Wrap::None
        && let Some(mw) = opts.width_opt
        && mw.is_finite()
        && mw > 0.0
    {
        let db = font_system.db();
        let mut wrap_w = mw;
        let mut low_w: Option<f32> = None;
        let mut high_w: Option<f32> = None;
        let mut best: Option<(f32, Vec<LayoutLine>)> = None;
        let mut current_overflows = false;
        for iter in 0..=4 {
            let mut worst_overflow_w: Option<f32> = None;
            let mut base_w_sum = 0.0_f32;
            let mut opsz_w_sum = 0.0_f32;
            for line in &layout_lines {
                let opsz_dx = estimate_layout_line_opsz_delta(db, &line.glyphs);
                let adjusted_w = (line.w + opsz_dx).max(0.0);
                base_w_sum += line.w.max(0.0);
                opsz_w_sum += adjusted_w;
                if adjusted_w > mw + 0.5 && line_has_wrappable_breakpoint(line_str, &line.glyphs) {
                    worst_overflow_w =
                        Some(worst_overflow_w.map_or(adjusted_w, |w| w.max(adjusted_w)));
                }
            }
            if let Some(worst_w) = worst_overflow_w {
                current_overflows = true;
                high_w = Some(high_w.map_or(wrap_w, |h| h.min(wrap_w)));
                if iter == 4 {
                    break;
                }
                let ratio = (mw / worst_w).clamp(0.5, 0.995);
                let next_w = if let Some(lo) = low_w {
                    (lo + wrap_w) * 0.5
                } else {
                    (wrap_w * ratio).max(1.0)
                };
                if (next_w - wrap_w).abs() < 0.25 {
                    break;
                }
                wrap_w = next_w;
                layout_lines = shape_line.layout(
                    opts.font_size,
                    Some(wrap_w),
                    opts.wrap,
                    Some(opts.align),
                    None,
                    Hinting::Disabled,
                );
                continue;
            }
            current_overflows = false;
            low_w = Some(low_w.map_or(wrap_w, |l| l.max(wrap_w)));
            if iter == 4 {
                break;
            }
            if layout_lines.len() > 1 && base_w_sum > 1.0 && opsz_w_sum < base_w_sum - 0.25 {
                let scale = (opsz_w_sum / base_w_sum).clamp(0.5, 0.999);
                let target_w = (mw / scale).min(mw * 2.0);
                let next_w = if let Some(hi) = high_w {
                    (wrap_w + hi) * 0.5
                } else {
                    target_w
                };
                if next_w <= wrap_w + 0.25 {
                    break;
                }
                best = Some((wrap_w, layout_lines));
                wrap_w = next_w;
                layout_lines = shape_line.layout(
                    opts.font_size,
                    Some(wrap_w),
                    opts.wrap,
                    Some(opts.align),
                    None,
                    Hinting::Disabled,
                );
                continue;
            }
            break;
        }
        if current_overflows && let Some((best_w, best_lines)) = best {
            wrap_w = best_w;
            layout_lines = best_lines;
        }
        let width_diff = mw - wrap_w;
        if width_diff.abs() > 1e-5 {
            let line_count = layout_lines.len();
            for (li, line) in layout_lines.iter_mut().enumerate() {
                let is_last = li + 1 == line_count;
                let align_shift = match opts.align {
                    Align::Right => width_diff,
                    Align::Center => width_diff * 0.5,
                    Align::Justified if is_last && rtl => width_diff,
                    _ => 0.0,
                };
                if align_shift != 0.0 {
                    for g in &mut line.glyphs {
                        g.x += align_shift;
                    }
                }
            }
        }
    }
    (rtl, layout_lines)
}

fn map_align(align: TextAlign) -> Align {
    match align {
        TextAlign::Left => Align::Left,
        TextAlign::Center => Align::Center,
        TextAlign::Right => Align::Right,
        TextAlign::Justified => Align::Justified,
    }
}

fn sanitize_font_size(font_size: f32) -> f32 {
    if font_size.is_finite() && font_size > 0.0 {
        font_size
    } else {
        14.0
    }
}

fn effective_line_height(style: &TextStyle, font_size: f32) -> f32 {
    match style.line_height {
        LineHeight::Auto => font_size * 1.2,
        LineHeight::Pixels(px) => {
            if px.is_finite() && px > 0.0 {
                px
            } else {
                font_size * 1.2
            }
        }
        LineHeight::Percent(pct) => {
            let lh = font_size * (pct / 100.0);
            if lh.is_finite() && lh > 0.0 {
                lh
            } else {
                font_size * 1.2
            }
        }
    }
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

fn map_cluster(byte_map: &[usize], local_byte: usize, fallback: usize) -> usize {
    byte_map.get(local_byte).copied().unwrap_or(fallback)
}

fn floor_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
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
