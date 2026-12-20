use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::sync::{Arc, Mutex};

use cosmic_text::{
    Align, Attrs, AttrsList, BufferLine, Ellipsize, Family, FeatureTag, FontFeatures, FontSystem,
    Hinting, LayoutGlyph, LineEnding, Metrics, Shaping, Style, UnderlineStyle, Weight, Wrap,
    fontdb,
};

use crate::error::{DesignError, DesignResult};
use crate::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};
use crate::ir::{
    FontFaceData, LetterSpacing, LineHeight, ListStyle, PositionedGlyph, ShapedGlyphRun,
    ShapedText, TextAlign, TextAlignVertical, TextAutoResize, TextCase, TextData, TextDecoration,
    TextMetrics, TextStyle,
};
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
}

impl ShaperState {
    fn from_db(db: fontdb::Database) -> Self {
        let font_system = FontSystem::new_with_locale_and_db("en-US".to_owned(), db);
        let mut state = Self {
            font_system,
            faces_by_db_id: HashMap::new(),
            db_id_by_face_id: HashMap::new(),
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

impl CosmicTextShaper {
    pub fn new() -> Self {
        let mut db = fontdb::Database::new();
        db.load_font_data(INTER_FONT_TTF.to_vec());
        db.load_font_data(JETBRAINS_MONO_FONT_TTF.to_vec());
        db.set_sans_serif_family("Inter");
        db.set_serif_family("Inter");
        db.set_monospace_family("JetBrains Mono");
        Self {
            state: Mutex::new(ShaperState::from_db(db)),
        }
    }

    pub fn with_system_fonts() -> Self {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        db.load_font_data(INTER_FONT_TTF.to_vec());
        db.load_font_data(JETBRAINS_MONO_FONT_TTF.to_vec());
        db.set_sans_serif_family("Inter");
        db.set_serif_family("Inter");
        db.set_monospace_family("JetBrains Mono");
        Self {
            state: Mutex::new(ShaperState::from_db(db)),
        }
    }

    pub fn from_font_bytes_only(fonts: Vec<Vec<u8>>) -> Self {
        let mut db = fontdb::Database::new();
        for bytes in fonts {
            db.load_font_data(bytes);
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
        Self {
            state: Mutex::new(ShaperState::from_db(db)),
        }
    }

    pub fn load_font_bytes(&self, bytes: Vec<u8>) -> Vec<String> {
        let Ok(mut state) = self.state.lock() else {
            return Vec::new();
        };
        let ids: Vec<fontdb::ID> = state
            .font_system
            .db_mut()
            .load_font_source(fontdb::Source::Binary(Arc::new(bytes)))
            .into_iter()
            .collect();
        let mut registered = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(face_id) = state.register_face_by_id(id) {
                registered.push(face_id);
            }
        }
        registered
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
        Ok(shape_with_state(&mut state, text, max_width, max_height))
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

struct TransformedParagraph<'a> {
    text: String,
    byte_map: Vec<usize>,
    styles: Vec<&'a TextStyle>,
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

struct KeptVisualLine {
    text: String,
    line_y: f32,
    line_top: f32,
    line_height: f32,
    line_w: f32,
    glyphs: Vec<LineGlyphItem>,
    last_cluster: usize,
    last_style: TextStyle,
}

fn shape_with_state(
    state: &mut ShaperState,
    text: &TextData,
    max_width: Option<f32>,
    max_height: Option<f32>,
) -> ShapedText {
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
        return ShapedText {
            metrics: TextMetrics {
                width: 0.0,
                height: 0.0,
                baseline: 0.0,
                line_count: 0,
            },
            runs: Vec::new(),
            truncated: !text.content.is_empty(),
        };
    }

    let paragraphs = split_paragraphs(&text.content);
    let max_lines = text.max_lines.map(|n| n as usize);
    let height_truncates = text.auto_resize == TextAutoResize::Truncate && height_opt.is_some();

    let mut kept_lines: Vec<KeptVisualLine> = Vec::new();
    let mut truncated = false;
    let mut y_cursor = 0.0_f32;
    let mut last_kept_para_idx: Option<usize> = None;

    'outer: for (para_idx, para_slice) in paragraphs.iter().enumerate() {
        let para = build_paragraph(text, para_idx, para_slice);
        let default_attrs = build_attrs(
            &text.default_style,
            0,
            default_font_size,
            default_line_height,
        );
        let mut attrs_list = AttrsList::new(&default_attrs);

        for (range, style_idx) in &para.spans {
            if *style_idx == 0 || range.is_empty() {
                continue;
            }
            if let Some(style) = para.styles.get(*style_idx) {
                let fs = sanitize_font_size(style.font_size);
                let lh = effective_line_height(style, fs);
                let attrs = build_attrs(style, *style_idx, fs, lh);
                attrs_list.add_span(range.clone(), &attrs);
            }
        }

        let mut buffer_line = BufferLine::new(
            para.text.clone(),
            LineEnding::None,
            attrs_list,
            Shaping::Advanced,
        );
        buffer_line.set_align(Some(align));
        let _ = buffer_line.layout(
            &mut state.font_system,
            default_font_size,
            width_opt,
            wrap,
            Ellipsize::None,
            None,
            8,
            Hinting::Disabled,
        );

        for (local_line_idx, layout_run) in buffer_line
            .layout_runs(None, default_line_height)
            .enumerate()
        {
            if let Some(limit) = max_lines
                && kept_lines.len() >= limit
            {
                truncated = true;
                break 'outer;
            }

            let line_top = y_cursor + layout_run.line_top;
            let line_height = layout_run.line_height;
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
            let line_y = y_cursor + layout_run.line_y;
            let mut glyphs = Vec::with_capacity(layout_run.glyphs.len());
            let mut last_cluster = para.fallback_cluster;
            let mut last_style_idx = 0usize;

            for g in layout_run.glyphs {
                let style_idx = g.metadata;
                let span_style = para
                    .styles
                    .get(style_idx)
                    .copied()
                    .unwrap_or(&text.default_style);
                let entry_italic = state
                    .faces_by_db_id
                    .get(&g.font_id)
                    .is_some_and(|e| e.italic);
                let cluster = map_cluster(&para.byte_map, g.start, para.fallback_cluster);
                last_cluster = cluster;
                last_style_idx = style_idx;

                let gx = g.x + indent + g.font_size * g.x_offset;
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
                    src_start: g.start,
                    src_end: g.end,
                    is_ellipsis: false,
                });
            }

            let last_style = para
                .styles
                .get(last_style_idx)
                .copied()
                .unwrap_or(&text.default_style)
                .clone();

            let line_w = (layout_run.line_w + indent.max(0.0)).max(0.0);
            kept_lines.push(KeptVisualLine {
                text: para.text.clone(),
                line_y,
                line_top,
                line_height,
                line_w,
                glyphs,
                last_cluster,
                last_style,
            });
            last_kept_para_idx = Some(para_idx);
        }

        if let Some(last) = kept_lines.last()
            && last_kept_para_idx == Some(para_idx)
        {
            y_cursor = last.line_top + last.line_height;
            if para_idx + 1 < paragraphs.len() {
                y_cursor += paragraph_spacing;
            }
        }
    }

    if truncated && let Some(last_line) = kept_lines.last_mut() {
        append_ellipsis(state, last_line, width_opt, &text.content);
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

    let mut runs = Vec::new();
    let mut max_line_width = 0.0_f32;
    for line in &kept_lines {
        if line.line_w > max_line_width {
            max_line_width = line.line_w;
        }
        let shifted_line_y = line.line_y + v_offset;
        push_grouped_runs(state, line, shifted_line_y, v_offset, &mut runs);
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
    };
    shaped.normalize();
    shaped
}

fn append_ellipsis(
    state: &mut ShaperState,
    line: &mut KeptVisualLine,
    width_opt: Option<f32>,
    full_content: &str,
) {
    let fs = sanitize_font_size(line.last_style.font_size);
    let lh = effective_line_height(&line.last_style, fs);
    let attrs = build_attrs(&line.last_style, 0, fs, lh);
    let mut ell_line = BufferLine::new(
        "…",
        LineEnding::None,
        AttrsList::new(&attrs),
        Shaping::Advanced,
    );
    let _ = ell_line.layout(
        &mut state.font_system,
        fs,
        None,
        Wrap::None,
        Ellipsize::None,
        None,
        8,
        Hinting::Disabled,
    );

    let Some(ell_run) = ell_line.layout_runs(None, lh).next() else {
        return;
    };
    let ell_glyphs: Vec<LayoutGlyph> = ell_run.glyphs.to_vec();
    if ell_glyphs.is_empty() {
        return;
    }
    let ell_w = ell_run.line_w.max(0.0);

    let mut trunc_cluster = floor_char_boundary(full_content, line.last_cluster);
    if let Some(max_w) = width_opt {
        while let Some(last) = line.glyphs.last() {
            let right_edge = last.x + last.x_advance;
            if right_edge + ell_w <= max_w {
                break;
            }
            trunc_cluster = floor_char_boundary(full_content, last.cluster as usize);
            line.glyphs.pop();
        }
    }

    let insert_x = line
        .glyphs
        .last()
        .map_or(0.0, |last| last.x + last.x_advance);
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

    line.line_w = compute_glyphs_width(&line.glyphs);
}

fn push_grouped_runs(
    state: &mut ShaperState,
    line: &KeptVisualLine,
    line_y: f32,
    v_offset: f32,
    out: &mut Vec<ShapedGlyphRun>,
) {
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
        let mut positioned = Vec::with_capacity(group.len());
        for g in group {
            min_x = min_x.min(g.x);
            max_x = max_x.max(g.x + g.x_advance);
            if !g.is_ellipsis {
                min_src = min_src.min(g.src_start);
                max_src = max_src.max(g.src_end);
            }
            positioned.push(PositionedGlyph {
                glyph_id: g.glyph_id,
                x: g.x,
                y: g.y + v_offset,
                x_advance: g.x_advance,
                cluster: g.cluster,
            });
        }

        let run_text = if first.is_ellipsis {
            "…".to_owned()
        } else if min_src <= max_src && min_src <= line.text.len() {
            let s = floor_char_boundary(&line.text, min_src);
            let e = floor_char_boundary(&line.text, max_src.min(line.text.len()));
            if s <= e {
                line.text[s..e].to_owned()
            } else {
                String::new()
            }
        } else {
            String::new()
        };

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
            text: run_text,
            x,
            width,
            glyphs: positioned,
        });

        i = j;
    }
}

fn compute_glyphs_width(glyphs: &[LineGlyphItem]) -> f32 {
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    for g in glyphs {
        min_x = min_x.min(g.x);
        max_x = max_x.max(g.x + g.x_advance);
    }
    if min_x.is_finite() && max_x.is_finite() {
        (max_x - min_x).max(0.0)
    } else {
        0.0
    }
}

fn split_paragraphs(content: &str) -> Vec<ParagraphSlice> {
    let bytes = content.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let end = if i > start && bytes[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            out.push(ParagraphSlice { start, end });
            start = i + 1;
        }
        i += 1;
    }
    out.push(ParagraphSlice {
        start,
        end: bytes.len(),
    });
    out
}

fn build_paragraph<'a>(
    text: &'a TextData,
    para_idx: usize,
    para: &ParagraphSlice,
) -> TransformedParagraph<'a> {
    let content = &text.content;
    let mut styles: Vec<&'a TextStyle> = vec![&text.default_style];
    let mut boundaries = vec![para.start, para.end];

    let clamped_runs: Vec<(usize, usize, &'a TextStyle)> = text
        .runs
        .iter()
        .filter_map(|run| {
            let rs = floor_char_boundary(content, run.start);
            let re = floor_char_boundary(content, run.end);
            if rs >= re {
                return None;
            }
            let s = rs.max(para.start);
            let e = re.min(para.end);
            if s < e {
                boundaries.push(s);
                boundaries.push(e);
            }
            Some((rs, re, &run.style))
        })
        .collect();

    boundaries.sort_unstable();
    boundaries.dedup();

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

    let mut prev_is_word_char = false;
    for pair in boundaries.windows(2) {
        let b0 = pair[0];
        let b1 = pair[1];
        if b0 >= b1 {
            continue;
        }
        let mut style_idx = 0usize;
        let mut style_ref: &'a TextStyle = &text.default_style;
        for &(rs, re, run_style) in &clamped_runs {
            if rs <= b0 && b0 < re {
                style_ref = run_style;
                style_idx = styles.len();
            }
        }
        if style_idx > 0 {
            styles.push(style_ref);
        }

        let span_start = out_text.len();
        for (rel_idx, ch) in content[b0..b1].char_indices() {
            let src_byte = b0 + rel_idx;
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
    }

    byte_map.push(floor_char_boundary(content, para.end));
    TransformedParagraph {
        text: out_text,
        byte_map,
        styles,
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

fn build_font_features(map: &BTreeMap<String, u32>, text_case: TextCase) -> FontFeatures {
    let mut features = FontFeatures::new();
    match text_case {
        TextCase::SmallCaps => {
            features.enable(FeatureTag::SMALL_CAPS);
        }
        TextCase::SmallCapsForced => {
            features.enable(FeatureTag::SMALL_CAPS);
            features.enable(FeatureTag::ALL_SMALL_CAPS);
        }
        TextCase::Original | TextCase::Upper | TextCase::Lower | TextCase::Title => {}
    }
    for (tag, &value) in map {
        let bytes = tag.as_bytes();
        if bytes.len() == 4 {
            features.set(
                FeatureTag::new(&[bytes[0], bytes[1], bytes[2], bytes[3]]),
                value,
            );
        }
    }
    features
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
