use std::collections::{BTreeMap, BTreeSet};

use cosmic_text::skrifa::{FontRef, outline::OutlinePen};
use sha2::{Digest, Sha256};

use crate::error::DesignResult;
use crate::ir::{
    DerivedTextData, DerivedTextGlyph, FontFaceData, FontSpec, LetterSpacing, PositionedGlyph,
    ShapedGlyphRun, ShapedText, TextData, TextDecoration, TextGrowth, TextStyle, normalize_f32,
};
use crate::kiwi::schema_table::{KiwiFieldType, KiwiSchema, KiwiValue, encode_message_with_budget};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::record_text::{EmOutlines, decoration_metrics, snap_baseline};
use crate::raster::run_style_for_cluster;
use crate::text_icons::{FontHeights, grid_advance, line_pitch};

use super::blob_table::{BlobTable, push_budgeted_vec, rows_of};
use super::text::font_name_to_kiwi;
use super::text::link_boxes::LinkBoxes;
use super::utf::{utf8_offset_to_utf16, vector_to_kiwi};

fn kv_map<const N: usize>(entries: [(&str, KiwiValue); N]) -> BTreeMap<String, KiwiValue> {
    entries
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
}

pub(super) struct ExtractedDerivedText {
    pub(super) glyphs: Vec<DerivedTextGlyph>,
    pub(super) glyph_blobs: Vec<u32>,
    pub(super) truncation_start_index: Option<u32>,
    pub(super) is_blank_layout: bool,
}

pub(super) fn extract_derived_glyphs_and_truncation(
    dt_val: &KiwiValue,
    collect_blobs: bool,
    budget: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<ExtractedDerivedText> {
    let (mut glyphs, mut glyph_blobs, mut seen) = (Vec::new(), Vec::new(), BTreeSet::new());
    let glyph_arr = rows_of(Some(dt_val), "glyphs");
    // Uses the raw rows: a glyph without `commandsBlob` is dropped below but is no blank layout.
    let is_blank_layout = glyph_arr.is_empty() && !rows_of(Some(dt_val), "baselines").is_empty();
    for g in glyph_arr {
        let Some(commands_blob) = g.field("commandsBlob").and_then(KiwiValue::as_u32) else {
            continue;
        };
        if collect_blobs && seen.insert(commands_blob) {
            push_budgeted_vec(&mut glyph_blobs, commands_blob, budget, res)?;
        }
        // JSON stores a non-finite float as null, so drop it here as a reload would.
        let finite = |v: Option<&KiwiValue>| {
            v.and_then(KiwiValue::as_f32)
                .filter(|value| value.is_finite())
        };
        let axis = |k| finite(g.field("position").and_then(|p| p.field(k)));
        let code_points = g.field("emojiCodePoints").and_then(KiwiValue::as_array);
        let mut emoji_code_points = Vec::new();
        for code_point in code_points
            .unwrap_or_default()
            .iter()
            .filter_map(KiwiValue::as_u32)
        {
            push_budgeted_vec(&mut emoji_code_points, code_point, budget, res)?;
        }
        let glyph = DerivedTextGlyph {
            commands_blob,
            position_x: axis("x"),
            position_y: axis("y"),
            rotation: finite(g.field("rotation")).unwrap_or(0.0),
            font_size: finite(g.field("fontSize")).unwrap_or(0.0),
            first_character: g.field("firstCharacter").and_then(KiwiValue::as_u32),
            style_id: g
                .field("styleID")
                .and_then(KiwiValue::as_u32)
                .filter(|&id| id != 0),
            emoji_code_points,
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
    Ok(ExtractedDerivedText {
        glyphs,
        glyph_blobs,
        truncation_start_index,
        is_blank_layout,
    })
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
    let extracted = extract_derived_glyphs_and_truncation(dt_val, true, budget, &mut res)?;
    let dt = DerivedTextData {
        glyphs: extracted.glyphs,
        glyph_blobs: extracted.glyph_blobs,
        raw_kiwi_bytes,
        truncation_start_index: extracted.truncation_start_index,
        is_blank_layout: extracted.is_blank_layout,
        style_overrides: BTreeMap::new(),
    };
    Ok((dt, res))
}

struct KiwiGlyphOutlinePen {
    buf: Vec<u8>,
    has_drawing_cmd: bool,
}

impl KiwiGlyphOutlinePen {
    fn push_cmd(&mut self, cmd: u8, drawing: bool, pts: &[(f32, f32)]) {
        self.has_drawing_cmd |= drawing;
        self.buf.push(cmd);
        // Font outlines and Figma glyph blobs are both Y-up, so coordinates pass through.
        for &(x, y) in pts {
            self.buf.extend_from_slice(&normalize_f32(x).to_le_bytes());
            self.buf.extend_from_slice(&normalize_f32(y).to_le_bytes());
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

fn font_meta_entry(
    spec: &FontSpec,
    face_opt: Option<&FontFaceData>,
    font_faces: &BTreeMap<String, FontFaceData>,
    line: f32,
) -> KiwiValue {
    let style_name = if spec.italic { "ITALIC" } else { "NORMAL" };
    let mut fm = kv_map([
        ("key", font_name_to_kiwi(spec, font_faces)),
        ("fontLineHeight", KiwiValue::Float(line)),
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

/// The font of a run without a face, whose heights nobody can read.
const UNKNOWN_FONT: FontHeights = FontHeights {
    ascent: 1.0,
    line: 1.2,
};

/// The line of a text as Figma stores it, from the baseline that all its runs share.
#[derive(Default)]
struct LineHeights {
    pitch: f32,
    font: f32,
    ascent: f32,
}

impl LineHeights {
    fn add(&mut self, style: &TextStyle, font_size: f32, font: FontHeights) {
        let pitch = line_pitch(style.line_height, font_size, font.line);
        self.pitch = self.pitch.max(pitch);
        self.font = self.font.max(font.line * font_size);
        self.ascent = self.ascent.max(font.ascent * font_size);
    }

    /// The font sits in the middle of the pitch, also where it is higher.
    fn top(&self, baseline: f32) -> f32 {
        baseline - self.ascent - (self.pitch - self.font) * 0.5
    }

    fn height(&self) -> f32 {
        self.pitch.max(self.font)
    }

    fn whole_ascent(&self) -> f32 {
        // A whole ascent may fall just short of itself in f32.
        (self.ascent + 1e-3).floor()
    }
}

fn intern_glyph_outline(
    outlines: Option<&EmOutlines<'_>>,
    glyph_id: u16,
    blobs: &mut BlobTable<'_>,
) -> DesignResult<Option<u32>> {
    let Some(outlines) = outlines else {
        return Ok(None);
    };
    let mut pen = KiwiGlyphOutlinePen {
        buf: Vec::new(),
        has_drawing_cmd: false,
    };
    if outlines.draw(glyph_id, &mut pen) && pen.has_drawing_cmd && !pen.buf.is_empty() {
        Ok(Some(blobs.intern(pen.buf)?))
    } else {
        Ok(None)
    }
}

struct DecorationSegment {
    style_id: u32,
    decoration: TextDecoration,
    x: f32,
    right: f32,
    y: f32,
    h: f32,
}

#[derive(Default)]
struct DecorationRects {
    open: Option<DecorationSegment>,
    by_style: BTreeMap<u32, Vec<KiwiValue>>,
}

impl DecorationRects {
    fn push(
        &mut self,
        style_id: u32,
        style: &TextStyle,
        font_size: f32,
        g: &PositionedGlyph,
        // Where the glyph itself ends, without letter spacing.
        glyph_end: f32,
        is_space: bool,
    ) {
        let metrics = decoration_metrics(style, font_size).filter(|_| font_size > 0.0);
        let Some((top, h)) = metrics else {
            self.end_segment();
            return;
        };
        let continues = self
            .open
            .as_ref()
            .is_some_and(|s| s.style_id == style_id && s.decoration == style.decoration);
        if !continues {
            self.end_segment();
        }
        let segment = self.open.get_or_insert_with(|| DecorationSegment {
            style_id,
            decoration: style.decoration,
            x: g.x,
            right: f32::NEG_INFINITY,
            y: snap_baseline(g.y) + top,
            h,
        });
        segment.x = segment.x.min(g.x);
        if !is_space {
            segment.right = segment.right.max(glyph_end);
        }
    }

    fn end_segment(&mut self) {
        let Some(s) = self.open.take() else {
            return;
        };
        let w = s.right - s.x;
        if w <= 0.0 {
            return;
        }
        let rect = kv_map([
            ("x", KiwiValue::Float(s.x)),
            ("y", KiwiValue::Float(s.y)),
            ("w", KiwiValue::Float(w)),
            ("h", KiwiValue::Float(s.h)),
        ]);
        let rects = self.by_style.entry(s.style_id).or_default();
        rects.push(KiwiValue::Object(rect));
    }

    fn into_kiwi(mut self) -> Option<KiwiValue> {
        self.end_segment();
        let decorations: Vec<KiwiValue> = self
            .by_style
            .into_iter()
            .map(|(style_id, rects)| {
                KiwiValue::Object(kv_map([
                    ("rects", KiwiValue::Array(rects)),
                    ("styleID", KiwiValue::Uint(style_id)),
                ]))
            })
            .collect();
        (!decorations.is_empty()).then_some(KiwiValue::Array(decorations))
    }
}

fn is_whitespace_at(content: &str, cluster: usize) -> bool {
    content
        .get(cluster..)
        .and_then(|rest| rest.chars().next())
        .is_some_and(char::is_whitespace)
}

/// The spaces that the shaper leaves out where a line wraps; Figma stores them behind the last letter.
struct SpacesAtWrap<'a> {
    /// The run that holds the last letter.
    run: &'a ShapedGlyphRun,
    x: f32,
    y: f32,
    /// Their places in the text.
    at: std::ops::Range<usize>,
}

/// The spaces between the last letter of a line in `runs` and the next line, which starts at byte `next`. Nothing for
/// a line that does not end with its rightmost letter: no file shows where Figma puts the spaces of such a line.
fn spaces_at_wrap<'a>(
    content: &str,
    runs: &[&'a ShapedGlyphRun],
    next: usize,
) -> Option<SpacesAtWrap<'a>> {
    let glyphs = || {
        let glyphs = |run: &'a ShapedGlyphRun| run.glyphs.iter().map(move |glyph| (run, glyph));
        let runs = runs.iter().copied().filter(|run| !run.is_marker);
        runs.flat_map(glyphs)
    };
    let (run, last) = glyphs().max_by_key(|(_, glyph)| glyph.cluster)?;
    if glyphs().any(|(_, glyph)| glyph.x > last.x) {
        return None;
    }
    let before = content.get(..next)?;
    let start = before.trim_end_matches(' ').len();
    let start = start.max(last.cluster as usize + 1);
    (start < next).then_some(SpacesAtWrap {
        run,
        x: last.x + last.x_advance,
        y: last.y,
        at: start..next,
    })
}

pub(super) fn build_derived_text_from_shaped(
    text: &TextData,
    char_style_ids: &[u32],
    shaped: &ShapedText,
    (box_width, box_height): (f32, f32),
    font_faces: &BTreeMap<String, FontFaceData>,
    blobs: &mut BlobTable<'_>,
) -> DesignResult<KiwiValue> {
    let u16_len = text.content.encode_utf16().count();
    let mut logical_offsets = vec![0.0_f32; u16_len];
    let mut glyph_cache: BTreeMap<_, (Option<u32>, Option<f32>)> = BTreeMap::new();
    let (mut baselines, mut glyphs, mut derived_lines, mut font_meta) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut seen_fonts = BTreeSet::new();
    let mut decorations = DecorationRects::default();
    let mut link_boxes = LinkBoxes::default();
    let emoji_spans = crate::text_icons::emoji_seq::find_emoji_sequences(&text.content);
    let mut emitted_emoji_spans = BTreeSet::new();
    let mut empty_emoji_blob: Option<u32> = None;

    // Group shaped runs by quantized line_y so multi-run lines share one Baseline.
    let mut line_groups: BTreeMap<i64, Vec<&ShapedGlyphRun>> = BTreeMap::new();
    // The letters behind the dots of a cut text follow them, and then the lines that do not show.
    let hidden = shaped.cut.iter().flat_map(|cut| &cut.hidden);
    for run in shaped.runs.iter().chain(hidden) {
        line_groups
            .entry((run.line_y * 100.0).round() as i64)
            .or_default()
            .push(run);
    }
    let shown: usize = shaped.runs.iter().map(|run| run.glyphs.len()).sum();
    let dots = shaped.cut.as_ref().map_or(0, |cut| cut.dots);
    let dots = shown.saturating_sub(dots)..shown;
    let (mut placed, mut dots_end) = (0_usize, shown);
    let first_cluster = |runs: &[&ShapedGlyphRun]| {
        let glyphs = runs.iter().flat_map(|run| &run.glyphs);
        glyphs.map(|g| g.cluster as usize).min()
    };
    let first_clusters: Vec<_> = line_groups
        .values()
        .map(|runs| first_cluster(runs))
        .collect();
    let u16_at = |cluster: usize| utf8_offset_to_utf16(&text.content, cluster) as u32;
    let starts: Vec<_> = first_clusters
        .iter()
        .map(|cluster| cluster.map(u16_at))
        .collect();

    for (line, runs) in line_groups.values().enumerate() {
        let baseline = runs[0].line_y;
        let own_runs = runs.iter().filter(|run| !run.is_marker);
        let line_x = own_runs.map(|run| run.x).fold(f32::INFINITY, f32::min);
        let line_x = if line_x.is_finite() { line_x } else { 0.0 };
        let mut line_end = line_x;
        let next = first_clusters.get(line + 1).copied().flatten();
        let mut left_out = next.and_then(|next| spaces_at_wrap(&text.content, runs, next));
        let mut heights = LineHeights::default();

        for run in runs {
            let face = font_faces.get(&run.face_id);
            let fidx = face
                .filter(|f| f.face_index != 0)
                .map_or(run.face_index, |f| f.face_index);
            let is_color_face =
                face.is_some_and(|f| crate::text_icons::emoji::has_color_glyphs(&f.bytes, fidx));
            let font = face.and_then(|f| FontRef::from_index(&f.bytes, fidx).ok());
            let outlines = font
                .as_ref()
                .map(|font| EmOutlines::new(font, run.font_weight, run.font_size));
            let font = font.and_then(|font| FontHeights::of(&font, run.font_weight));
            let font = font.unwrap_or(UNKNOWN_FONT);
            let style = run
                .glyphs
                .first()
                .and_then(|g| run_style_for_cluster(text, g.cluster as usize));
            heights.add(style.unwrap_or(&text.default_style), run.font_size, font);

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
                font_meta.push(font_meta_entry(&spec, face, font_faces, font.line));
            }

            for g in &run.glyphs {
                let cluster = g.cluster as usize;
                let u16_i = utf8_offset_to_utf16(&text.content, cluster);
                let is_sign = run.is_marker || dots.contains(&placed);
                let emoji_cp = if !is_sign {
                    if let Some(span_idx) =
                        crate::text_icons::emoji_seq::emoji_span_at(&emoji_spans, cluster)
                    {
                        if !emitted_emoji_spans.insert(span_idx) {
                            placed += 1;
                            if placed == shown {
                                dots_end = glyphs.len();
                            }
                            continue;
                        }
                        Some(emoji_spans[span_idx].code_points.clone())
                    } else if is_color_face {
                        let cp = crate::text_icons::emoji_seq::cluster_code_points(
                            &text.content,
                            cluster,
                        );
                        (!cp.is_empty()).then_some(cp)
                    } else {
                        None
                    }
                } else {
                    None
                };
                if u16_i < logical_offsets.len() && !is_sign {
                    logical_offsets[u16_i] = (g.x - line_x).max(0.0);
                }
                let (bidx, own_advance) = if emoji_cp.is_some() {
                    let blob = match empty_emoji_blob {
                        Some(b) => b,
                        None => {
                            let b = blobs.intern(Vec::new())?;
                            empty_emoji_blob = Some(b);
                            b
                        }
                    };
                    (Some(blob), None)
                } else {
                    // The optical size axis makes the outline depend on the font size too.
                    let ckey = (
                        run.face_id.clone(),
                        fidx,
                        run.font_weight,
                        run.font_size.to_bits(),
                        g.glyph_id,
                    );
                    match glyph_cache.get(&ckey) {
                        Some(&known) => known,
                        None => {
                            let outline =
                                intern_glyph_outline(outlines.as_ref(), g.glyph_id, blobs)?;
                            let advance =
                                outlines.as_ref().and_then(|font| font.advance(g.glyph_id));
                            glyph_cache.insert(ckey, (outline, advance));
                            (outline, advance)
                        }
                    }
                };
                let adv = match own_advance {
                    Some(advance) => advance,
                    None if run.font_size > 0.0 => g.x_advance / run.font_size,
                    None => 0.0,
                };
                if !is_sign {
                    line_end = line_end.max(g.x + grid_advance(adv) * run.font_size);
                }
                if !is_sign {
                    let style = run_style_for_cluster(text, cluster);
                    let link = style.unwrap_or(&text.default_style).link.as_ref();
                    let top = g.y - font.ascent * run.font_size;
                    let across = [g.x, g.x + adv * run.font_size];
                    link_boxes.push(link, line, across, [top, top + font.line * run.font_size]);
                }
                if placed < shown && !run.is_marker {
                    decorations.push(
                        char_style_ids.get(u16_i).copied().unwrap_or(0),
                        run_style_for_cluster(text, cluster).unwrap_or(&text.default_style),
                        run.font_size,
                        g,
                        g.x + adv * run.font_size,
                        bidx.is_none() && is_whitespace_at(&text.content, cluster),
                    );
                }
                let mut gm = kv_map([
                    ("position", vector_to_kiwi(g.x, g.y)),
                    ("fontSize", KiwiValue::Float(run.font_size)),
                    ("advance", KiwiValue::Float(adv)),
                    ("rotation", KiwiValue::Float(0.0)),
                ]);
                if !is_sign {
                    let character = KiwiValue::Uint(u16_i as u32);
                    gm.insert("firstCharacter".to_owned(), character);
                } else if run.is_marker {
                    let style_id = char_style_ids.get(u16_i).copied().unwrap_or(0);
                    gm.insert("styleID".to_owned(), KiwiValue::Uint(style_id));
                }
                if let Some(b) = bidx {
                    gm.insert("commandsBlob".to_owned(), KiwiValue::Uint(b));
                }
                if let Some(cp) = emoji_cp {
                    gm.insert(
                        "emojiCodePoints".to_owned(),
                        KiwiValue::Array(cp.into_iter().map(KiwiValue::Uint).collect()),
                    );
                }
                glyphs.push(KiwiValue::Object(gm));
                placed += 1;
                if placed == shown {
                    dots_end = glyphs.len();
                }
            }

            let spaces = left_out.take_if(|spaces| std::ptr::eq(spaces.run, *run));
            let advance = outlines.as_ref().and_then(EmOutlines::space_advance);
            let Some((spaces, advance)) = spaces.zip(advance) else {
                continue;
            };
            let mut x = spaces.x;
            for at in spaces.at {
                let style = run_style_for_cluster(text, at).unwrap_or(&text.default_style);
                let end = x + grid_advance(advance) * run.font_size;
                line_end = line_end.max(end);
                let top = spaces.y - font.ascent * run.font_size;
                let across = [x, x + advance * run.font_size];
                let down = [top, top + font.line * run.font_size];
                link_boxes.push(style.link.as_ref(), line, across, down);
                let character = u16_at(at);
                if let Some(offset) = logical_offsets.get_mut(character as usize) {
                    *offset = (x - line_x).max(0.0);
                }
                glyphs.push(KiwiValue::Object(kv_map([
                    ("position", vector_to_kiwi(x, spaces.y)),
                    ("fontSize", KiwiValue::Float(run.font_size)),
                    ("firstCharacter", KiwiValue::Uint(character)),
                    ("advance", KiwiValue::Float(advance)),
                    ("rotation", KiwiValue::Float(0.0)),
                ])));
                x = end
                    + match style.letter_spacing {
                        LetterSpacing::Pixels(spacing) => spacing,
                        LetterSpacing::Percent(spacing) => spacing * 0.01 * run.font_size,
                    };
            }
        }

        decorations.end_segment();

        let fc = starts[line].unwrap_or(0);
        // A line also holds the space or the break that ends it.
        let ec = starts.get(line + 1).copied().flatten();
        let ec = ec.unwrap_or(u16_len as u32);
        baselines.push(KiwiValue::Object(kv_map([
            ("position", vector_to_kiwi(line_x, baseline)),
            ("width", KiwiValue::Float(line_end - line_x)),
            ("lineY", KiwiValue::Float(heights.top(baseline))),
            ("lineHeight", KiwiValue::Float(heights.height())),
            ("lineAscent", KiwiValue::Float(heights.whole_ascent())),
            ("firstCharacter", KiwiValue::Uint(fc)),
            ("endCharacter", KiwiValue::Uint(ec)),
        ])));
    }
    if u16_len > 0 {
        // One for each paragraph, however many lines it wraps to.
        for _ in text.content.split(['\n', '\u{2028}']) {
            let dl = kv_map([("directionality", KiwiValue::enum_named("LTR"))]);
            derived_lines.push(KiwiValue::Object(dl));
        }
    }

    if font_meta.is_empty() {
        font_meta.push(font_meta_entry(
            &text.default_style.font,
            None,
            font_faces,
            UNKNOWN_FONT.line,
        ));
    }

    // Figma says how wide the box is, not how wide its lines are. A box that grows is as high as all lines would be.
    let height = match &shaped.cut {
        _ if text.auto_resize.growth() == TextGrowth::None => box_height,
        Some(cut) => cut.height,
        None => shaped.metrics.height,
    };
    let layout_sz = vector_to_kiwi(box_width, height);
    let trunc_i = match (&shaped.cut, shaped.truncated) {
        (Some(_), _) => dots_end as i32,
        (None, true) => u16_len as i32,
        (None, false) => -1,
    };
    let trunc_h = if shaped.truncated {
        shaped.metrics.height
    } else {
        -1.0
    };
    let offsets = KiwiValue::Array(logical_offsets.into_iter().map(KiwiValue::Float).collect());
    let mut derived = kv_map([
        ("layoutSize", layout_sz),
        ("baselines", KiwiValue::Array(baselines)),
        ("glyphs", KiwiValue::Array(glyphs)),
        ("fontMetaData", KiwiValue::Array(font_meta)),
        ("truncationStartIndex", KiwiValue::Int(trunc_i)),
        ("truncatedHeight", KiwiValue::Float(trunc_h)),
        ("logicalIndexToCharacterOffsetMap", offsets),
        ("derivedLines", KiwiValue::Array(derived_lines)),
    ]);
    if let Some(value) = link_boxes.into_kiwi()? {
        derived.insert("hyperlinkBoxes".to_owned(), value);
    }
    if let Some(value) = decorations.into_kiwi() {
        derived.insert("decorations".to_owned(), value);
    }
    Ok(KiwiValue::Object(derived))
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
    fn spaces_at_a_wrap_follow_the_last_letter() {
        let glyph = |cluster, x| PositionedGlyph {
            cluster,
            x,
            x_advance: 7.0,
            ..PositionedGlyph::default()
        };
        let run = |glyphs| ShapedGlyphRun {
            glyphs,
            ..ShapedGlyphRun::default()
        };
        let line = run(vec![glyph(0, 0.0), glyph(1, 7.0)]);
        let found = |content, next| {
            spaces_at_wrap(content, &[&line], next).map(|spaces| (spaces.x, spaces.at))
        };
        assert_eq!(found("ab  cd", 4), Some((14.0, 2..4)));
        assert_eq!(found("abcd", 2), None, "wrapped between letters");
        assert_eq!(found("ab \ncd", 4), None, "a line break is no space");
        let from_right = run(vec![glyph(1, 0.0), glyph(0, 7.0)]);
        assert!(spaces_at_wrap("ab cd", &[&from_right], 3).is_none());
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

    #[test]
    fn extract_reads_emoji_code_points_and_charges_them() {
        let emoji = KiwiValue::Array(vec![KiwiValue::Uint(9654), KiwiValue::Uint(65039)]);
        let with_glyph = |extra: Option<KiwiValue>| {
            let mut glyph = kv_map([("commandsBlob", KiwiValue::Uint(1658))]);
            glyph.extend(extra.map(|v| ("emojiCodePoints".to_owned(), v)));
            let glyphs = KiwiValue::Array(vec![KiwiValue::Object(glyph)]);
            let value = KiwiValue::Object(kv_map([("glyphs", glyphs)]));
            let budget = RequestMemoryBudget::default();
            let mut res = budget.try_reserve(0).expect("empty reservation");
            let extracted = extract_derived_glyphs_and_truncation(&value, true, &budget, &mut res)
                .expect("extract glyphs");
            (extracted.glyphs[0].emoji_code_points.clone(), res.bytes())
        };
        let (plain, plain_bytes) = with_glyph(None);
        assert_eq!((plain.len(), plain.capacity()), (0, 0));
        let (code_points, bytes) = with_glyph(Some(emoji));
        assert_eq!(code_points, [9654, 65039]);
        assert!(bytes >= plain_bytes + 2 * size_of::<u32>());
    }

    #[test]
    fn blank_layout_needs_baselines_and_no_raw_glyphs() {
        let extract = |baselines: Option<Vec<KiwiValue>>, glyphs: Option<Vec<KiwiValue>>| {
            let rows = [("baselines", baselines), ("glyphs", glyphs)];
            let fields = rows
                .into_iter()
                .filter_map(|(k, v)| Some((k.to_owned(), KiwiValue::Array(v?))));
            let value = KiwiValue::Object(fields.collect());
            let budget = RequestMemoryBudget::default();
            let mut res = budget.try_reserve(0).expect("empty reservation");
            let extracted = extract_derived_glyphs_and_truncation(&value, true, &budget, &mut res)
                .expect("extract glyphs");
            (extracted.is_blank_layout, extracted.glyphs.len())
        };
        let line = || Some(vec![KiwiValue::Object(BTreeMap::new())]);
        assert_eq!(extract(line(), None), (true, 0));
        assert_eq!(extract(line(), Some(vec![])), (true, 0));
        let inkless = vec![glyph_kv(None, Some(0))];
        assert_eq!(extract(line(), Some(inkless)), (false, 0));
        let inked = vec![glyph_kv(Some(1), Some(0))];
        assert_eq!(extract(line(), Some(inked)), (false, 1));
        assert_eq!(extract(None, None), (false, 0));
        assert_eq!(extract(Some(vec![]), Some(vec![])), (false, 0));
    }

    #[test]
    fn non_finite_glyph_floats_import_as_their_json_reload() {
        let position = KiwiValue::Object(kv_map([
            ("x", KiwiValue::Float(f32::NAN)),
            ("y", KiwiValue::Float(20.264)),
        ]));
        let glyph = KiwiValue::Object(kv_map([
            ("commandsBlob", KiwiValue::Uint(1)),
            ("position", position),
            ("fontSize", KiwiValue::Float(f32::INFINITY)),
            ("rotation", KiwiValue::Float(f32::NAN)),
        ]));
        let value = KiwiValue::Object(kv_map([("glyphs", KiwiValue::Array(vec![glyph]))]));
        let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
        let budget = RequestMemoryBudget::default();
        let (dt, _res) =
            extract_derived_text_data(schema, &value, &budget).expect("extract non-finite glyph");
        let expected = DerivedTextGlyph {
            commands_blob: 1,
            position_y: Some(20.264),
            ..DerivedTextGlyph::default()
        };
        assert_eq!(dt.glyphs, [expected]);
        let (raw, _raw_res) =
            encode_message_with_budget(schema, "DerivedTextData", &value, &budget)
                .expect("encode raw value");
        assert_eq!(
            dt.raw_kiwi_bytes, raw,
            "wire bytes keep the original floats"
        );
    }

    #[test]
    fn exported_glyph_outlines_keep_font_unit_precision() {
        let bytes = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
        let font = FontRef::new(bytes).expect("Inter");
        let budget = RequestMemoryBudget::default();
        let mut blobs = BlobTable::new(None, None, &budget, 16).expect("blob table");
        let mut intern = |size: f32| {
            let outlines = EmOutlines::new(&font, 400, size);
            intern_glyph_outline(Some(&outlines), 36, &mut blobs).expect("intern")
        };
        assert_eq!(intern(14.0), intern(14.0));
        assert_ne!(intern(14.0), intern(32.0), "Inter has an optical size axis");

        let mut pen = KiwiGlyphOutlinePen {
            buf: Vec::new(),
            has_drawing_cmd: false,
        };
        assert!(EmOutlines::new(&font, 400, 14.0).draw(36, &mut pen));
        // One command byte precedes the first point.
        let coord = |at: usize| f32::from_le_bytes(pen.buf[at..at + 4].try_into().expect("f32"));
        let on_64th = |v: f32| (v * 64.0).fract() == 0.0;
        assert!(
            !on_64th(coord(1)) || !on_64th(coord(5)),
            "rounded to 1/64 em"
        );
    }

    #[test]
    fn extract_keeps_non_zero_marker_style_id_and_omits_zero() {
        let mk = |extra: Option<(&str, u32)>| {
            let mut g = kv_map([("commandsBlob", KiwiValue::Uint(1))]);
            if let Some((k, v)) = extra {
                g.insert(k.to_owned(), KiwiValue::Uint(v));
            }
            KiwiValue::Object(g)
        };
        let value = KiwiValue::Object(kv_map([(
            "glyphs",
            KiwiValue::Array(vec![
                mk(Some(("styleID", 2))),
                mk(Some(("styleID", 0))),
                mk(Some(("firstCharacter", 0))),
            ]),
        )]));
        let budget = RequestMemoryBudget::default();
        let mut res = budget.try_reserve(0).expect("empty reservation");
        let extracted =
            extract_derived_glyphs_and_truncation(&value, true, &budget, &mut res).unwrap();
        let ids: Vec<_> = extracted.glyphs.iter().map(|g| g.style_id).collect();
        assert_eq!(ids, [Some(2), None, None]);
    }
}
