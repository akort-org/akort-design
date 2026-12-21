use base64::Engine as _;
use cosmic_text::skrifa::{
    FontRef, GlyphId, MetadataProvider, Tag,
    instance::Size as SkrifaSize,
    outline::{DrawSettings, OutlinePen},
};
use tiny_skia::{
    BlendMode as SkiaBlendMode, FillRule, Mask, Paint as SkiaPaint, Path, PathBuilder, Pixmap,
    Rect, Shader, Transform,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    ColorRgba, FontFaceData, NodeId, NodeKind, NodeRecord, OccurrenceId, PositionedGlyph,
    ResolvedView, ShapedGlyphRun, ShapedText, TextData, TextDecoration, TextStyle,
};

use super::{RenderSession, build_vector_path, first_solid_fill_color, paint};

impl<'a> RenderSession<'a> {
    pub(super) fn is_saved_text_glyphs_valid(
        &self,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        node: &NodeRecord,
    ) -> bool {
        if let Some(prepared) = self.rasterizer.prepared {
            if prepared.invalidated_nodes.contains(&node.id)
                || prepared.invalidated_nodes.contains(source_id)
                || prepared
                    .invalidated_nodes
                    .contains(&NodeId::new(occ_id.as_str()))
            {
                return false;
            }
            if let Some(src_id) = &node.source_id
                && prepared
                    .invalidated_nodes
                    .contains(&NodeId::new(src_id.as_str()))
            {
                return false;
            }
        }
        let direct_occ = OccurrenceId::new(node.id.as_str());
        let source_occ = node.source_id.as_ref().map(OccurrenceId::from_source);
        !has_text_altering_binding(
            self.rasterizer.resolved,
            occ_id,
            source_id,
            node,
            &direct_occ,
            source_occ.as_ref(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_text(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        text: &TextData,
        w: f32,
        h: f32,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let max_w = (w > 0.0).then_some(w);
        let max_h = (h > 0.0).then_some(h);
        let shaped = if let Some(cs) = self.rasterizer.cosmic_shaper {
            match cs.shape_text_with_budget(text, max_w, max_h, &self.budget) {
                Ok(s) => s,
                Err(DesignError::LimitExceeded { .. }) if !self.decoded_images.is_empty() => {
                    self.evict_decoded_images_until(usize::MAX, None, None);
                    cs.shape_text_with_budget(text, max_w, max_h, &self.budget)?
                }
                Err(err) => return Err(err),
            }
        } else {
            self.rasterizer.shaper.shape_text(text, max_w, max_h)?
        };
        let _shaped_res = if shaped.budget_guard.is_empty() {
            let bytes = estimate_shaped_text_bytes(&shaped);
            if bytes > 0 {
                Some(self.try_reserve_evicting(bytes)?)
            } else {
                None
            }
        } else {
            None
        };
        let _ = self.render_shaped_text(target, node, Some(text), &shaped, world_ts, clip_mask)?;
        Ok(())
    }

    pub(super) fn render_shaped_text(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        text: Option<&TextData>,
        shaped: &ShapedText,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<bool> {
        let default_color = text
            .map(|t| resolve_default_text_color(node, t))
            .or_else(|| first_solid_fill_color(node))
            .unwrap_or_default();
        let mut drew_any_outline = false;
        let prepared_opt = self.rasterizer.prepared;

        for run in &shaped.runs {
            if run.glyphs.is_empty() || run.font_size <= 0.0 {
                continue;
            }
            let face_data: &FontFaceData = if let Some(prepared) = prepared_opt
                && let Some(prepared_face) = prepared.font_faces.get(&run.face_id)
            {
                if prepared.budget_guard.is_empty()
                    && !self.prepared_font_reservations.contains_key(&run.face_id)
                {
                    let res = self.try_reserve_evicting(prepared_face.bytes.len())?;
                    self.prepared_font_reservations
                        .insert(run.face_id.clone(), res);
                }
                prepared_face
            } else {
                if !self.ensure_font_retained(&run.face_id)? {
                    continue;
                }
                let Some((retained, _)) = self.retained_fonts.get(&run.face_id) else {
                    continue;
                };
                retained
            };
            let face_bytes = face_data.bytes.as_slice();
            let face_index = if face_data.face_index != 0 {
                face_data.face_index
            } else {
                run.face_index
            };
            let Ok(font_ref) = FontRef::from_index(face_bytes, face_index) else {
                continue;
            };
            let location = font_ref.axes().location([
                (Tag::new(b"wght"), f32::from(run.font_weight)),
                (Tag::new(b"opsz"), run.font_size),
            ]);
            let outlines = font_ref.outline_glyphs();
            let size = SkrifaSize::new(run.font_size);

            for glyph in &run.glyphs {
                let run_style = text.and_then(|t| run_style_for_cluster(t, glyph.cluster as usize));
                let glyph_color = run_style.and_then(|s| s.color).unwrap_or(default_color);
                if let Some(outline_glyph) = outlines.get(GlyphId::from(glyph.glyph_id)) {
                    let mut pen = TinySkiaOutlinePen {
                        builder: PathBuilder::new(),
                        origin_x: glyph.x,
                        origin_y: glyph.y,
                    };
                    if outline_glyph
                        .draw(DrawSettings::unhinted(size, &location), &mut pen)
                        .is_ok()
                        && let Some(glyph_path) = pen.builder.finish()
                    {
                        let skia_paint = SkiaPaint {
                            shader: Shader::SolidColor(paint::color_to_skia(glyph_color, 1.0)),
                            blend_mode: SkiaBlendMode::SourceOver,
                            anti_alias: true,
                            ..SkiaPaint::default()
                        };
                        target.fill_path(
                            &glyph_path,
                            &skia_paint,
                            FillRule::Winding,
                            world_ts,
                            clip_mask,
                        );
                        drew_any_outline = true;
                    }
                }

                let deco = run_style.map_or_else(
                    || text.map_or(TextDecoration::None, |t| t.default_style.decoration),
                    |s| s.decoration,
                );
                if deco != TextDecoration::None && glyph.x_advance > 0.0 {
                    let thickness = (run.font_size * 0.075).max(1.0);
                    let deco_y = match deco {
                        TextDecoration::Underline => glyph.y + (run.font_size * 0.12).max(1.0),
                        TextDecoration::Strikethrough => glyph.y - run.font_size * 0.30,
                        TextDecoration::None => glyph.y,
                    };
                    if let Some(rect) = Rect::from_xywh(glyph.x, deco_y, glyph.x_advance, thickness)
                    {
                        let skia_paint = SkiaPaint {
                            shader: Shader::SolidColor(paint::color_to_skia(glyph_color, 1.0)),
                            blend_mode: SkiaBlendMode::SourceOver,
                            anti_alias: true,
                            ..SkiaPaint::default()
                        };
                        target.fill_rect(rect, &skia_paint, world_ts, clip_mask);
                    }
                }
            }
        }
        Ok(drew_any_outline)
    }

    pub(super) fn render_preserved_text_path_glyphs(
        &self,
        target: &mut Pixmap,
        node: &NodeRecord,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<bool> {
        let Some(preserved) = self.rasterizer.doc.preserved.as_ref() else {
            return Ok(false);
        };
        let Some(guid) = node
            .wire_guid
            .or_else(|| preserved.source_to_wire.get(&node.id).copied())
        else {
            return Ok(false);
        };
        let Some(snap) = preserved.derived_text.get(&guid) else {
            return Ok(false);
        };
        let default_color = node
            .text
            .as_ref()
            .map(|t| resolve_default_text_color(node, t))
            .or_else(|| first_solid_fill_color(node))
            .unwrap_or_default();

        let mut drawn = 0_usize;
        if let Some(glyphs) = snap
            .raw_json
            .get("glyphs")
            .and_then(serde_json::Value::as_array)
        {
            for glyph_val in glyphs {
                let Some(blob_idx) = glyph_val
                    .get("commandsBlob")
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                else {
                    continue;
                };
                let Some(raw_blob) = preserved.blobs.get(&blob_idx) else {
                    continue;
                };
                let Ok(raw_bytes) =
                    base64::engine::general_purpose::STANDARD.decode(&raw_blob.bytes_b64)
                else {
                    continue;
                };
                let Some(path) = decode_glyph_blob_path(&raw_bytes) else {
                    continue;
                };

                let pos_obj = glyph_val.get("position");
                let has_pos = pos_obj.is_some();
                let px = pos_obj
                    .and_then(|p| p.get("x"))
                    .and_then(serde_json::Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or(0.0);
                let py = pos_obj
                    .and_then(|p| p.get("y"))
                    .and_then(serde_json::Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or(0.0);
                let rot_rad = glyph_val
                    .get("rotation")
                    .and_then(serde_json::Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or(0.0);
                let font_size = glyph_val
                    .get("fontSize")
                    .and_then(serde_json::Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or(0.0);

                let b = path.bounds();
                let max_abs = b
                    .left()
                    .abs()
                    .max(b.right().abs())
                    .max(b.top().abs())
                    .max(b.bottom().abs());
                let mut glyph_ts = Transform::from_translate(
                    if px.is_finite() { px } else { 0.0 },
                    if py.is_finite() { py } else { 0.0 },
                );
                if rot_rad.is_finite() && rot_rad.abs() > 1e-5 {
                    glyph_ts = glyph_ts.pre_rotate(rot_rad.to_degrees());
                }
                if has_pos && font_size.is_finite() && font_size > 0.0 && max_abs <= 4.0 {
                    glyph_ts = glyph_ts.pre_scale(font_size, font_size);
                }

                let glyph_color = glyph_val
                    .get("firstCharacter")
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|fc| {
                        let text = node.text.as_ref()?;
                        let byte_idx = utf16_offset_to_utf8(&text.content, fc as usize);
                        run_style_for_cluster(text, byte_idx).and_then(|s| s.color)
                    })
                    .unwrap_or(default_color);

                let skia_paint = SkiaPaint {
                    shader: Shader::SolidColor(paint::color_to_skia(glyph_color, 1.0)),
                    blend_mode: SkiaBlendMode::SourceOver,
                    anti_alias: true,
                    ..SkiaPaint::default()
                };
                target.fill_path(
                    &path,
                    &skia_paint,
                    FillRule::Winding,
                    world_ts.pre_concat(glyph_ts),
                    clip_mask,
                );
                drawn += 1;
            }
        }

        if drawn == 0 {
            for &blob_idx in &snap.glyph_blobs {
                let Some(raw_blob) = preserved.blobs.get(&blob_idx) else {
                    continue;
                };
                let Ok(raw_bytes) =
                    base64::engine::general_purpose::STANDARD.decode(&raw_blob.bytes_b64)
                else {
                    continue;
                };
                let Some(path) = decode_glyph_blob_path(&raw_bytes) else {
                    continue;
                };
                let skia_paint = SkiaPaint {
                    shader: Shader::SolidColor(paint::color_to_skia(default_color, 1.0)),
                    blend_mode: SkiaBlendMode::SourceOver,
                    anti_alias: true,
                    ..SkiaPaint::default()
                };
                target.fill_path(&path, &skia_paint, FillRule::Winding, world_ts, clip_mask);
                drawn += 1;
            }
        }

        Ok(drawn > 0)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_prepared_text_glyphs(
        &mut self,
        target: &mut Pixmap,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        node: &NodeRecord,
        w: f32,
        h: f32,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<bool> {
        let Some(prepared) = self.rasterizer.prepared else {
            return Ok(false);
        };
        if !self.is_saved_text_glyphs_valid(occ_id, source_id, node) {
            return Ok(false);
        }
        let direct_occ = OccurrenceId::new(node.id.as_str());
        let source_occ = node.source_id.as_ref().map(OccurrenceId::from_source);
        let geom = prepared
            .geometries
            .get(occ_id)
            .filter(|g| g.node_id == *occ_id)
            .or_else(|| {
                prepared
                    .geometries
                    .get(&direct_occ)
                    .filter(|g| g.node_id == *occ_id || g.node_id == direct_occ)
            })
            .or_else(|| {
                source_occ.as_ref().and_then(|so| {
                    prepared
                        .geometries
                        .get(so)
                        .filter(|g| g.node_id == *occ_id || g.node_id == *so)
                })
            });
        let Some(geom) = geom else {
            return Ok(false);
        };
        if node.kind == NodeKind::Text
            && ((geom.layout.width - w).abs() > 1e-2 || (geom.layout.height - h).abs() > 1e-2)
        {
            return Ok(false);
        }
        let Some(shaped) = geom.derived_text.as_ref() else {
            return Ok(false);
        };
        if shaped.runs.is_empty() || !shaped.runs.iter().any(|r| !r.glyphs.is_empty()) {
            return Ok(false);
        }
        if node.kind == NodeKind::Text
            && let Some(text) = &node.text
            && text.runs.is_empty()
            && shaped.runs.first().is_some_and(|r| {
                (r.font_size - text.default_style.font_size).abs() > 1e-3
                    || !r
                        .font_family
                        .eq_ignore_ascii_case(&text.default_style.font.family)
                    || r.font_weight != text.default_style.font.weight
                    || r.font_italic != text.default_style.font.italic
            })
        {
            return Ok(false);
        }
        let _derived_res = if prepared.budget_guard.is_empty() && shaped.budget_guard.is_empty() {
            let bytes = estimate_shaped_text_bytes(shaped);
            if bytes > 0 {
                Some(self.try_reserve_evicting(bytes)?)
            } else {
                None
            }
        } else {
            None
        };
        self.render_shaped_text(
            target,
            node,
            node.text.as_ref(),
            shaped,
            world_ts,
            clip_mask,
        )
    }
}

struct TinySkiaOutlinePen {
    builder: PathBuilder,
    origin_x: f32,
    origin_y: f32,
}

impl OutlinePen for TinySkiaOutlinePen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.builder.move_to(self.origin_x + x, self.origin_y - y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.builder.line_to(self.origin_x + x, self.origin_y - y);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.builder.quad_to(
            self.origin_x + cx0,
            self.origin_y - cy0,
            self.origin_x + x,
            self.origin_y - y,
        );
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.builder.cubic_to(
            self.origin_x + cx0,
            self.origin_y - cy0,
            self.origin_x + cx1,
            self.origin_y - cy1,
            self.origin_x + x,
            self.origin_y - y,
        );
    }

    fn close(&mut self) {
        self.builder.close();
    }
}

pub(super) fn estimate_shaped_text_bytes(shaped: &ShapedText) -> usize {
    let mut bytes = shaped
        .runs
        .len()
        .saturating_mul(std::mem::size_of::<ShapedGlyphRun>());
    for run in &shaped.runs {
        bytes = bytes
            .saturating_add(run.font_family.len())
            .saturating_add(run.face_id.len())
            .saturating_add(run.text.len())
            .saturating_add(
                run.glyphs
                    .len()
                    .saturating_mul(std::mem::size_of::<PositionedGlyph>()),
            );
    }
    bytes
}

fn has_text_altering_binding_for_key(resolved: &ResolvedView, key: &OccurrenceId) -> bool {
    if let Some(props) = resolved.bindings.node_values.get(key)
        && props.keys().any(|k| {
            matches!(
                k.as_str(),
                "text"
                    | "text.content"
                    | "characters"
                    | "text.font_size"
                    | "font_size"
                    | "fontSize"
            )
        })
    {
        return true;
    }
    if let Some(styles) = resolved.bindings.resolved_styles.get(key)
        && styles.iter().any(|(k, s)| {
            matches!(k.as_str(), "text" | "text_style" | "textStyle" | "style")
                || s.text_style.is_some()
        })
    {
        return true;
    }
    false
}

pub(super) fn has_text_altering_binding(
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
    node: &NodeRecord,
    direct_occ: &OccurrenceId,
    source_occ: Option<&OccurrenceId>,
) -> bool {
    if resolved.bindings.node_values.is_empty() && resolved.bindings.resolved_styles.is_empty() {
        return false;
    }
    if has_text_altering_binding_for_key(resolved, occ_id)
        || has_text_altering_binding_for_key(resolved, direct_occ)
        || source_occ.is_some_and(|so| has_text_altering_binding_for_key(resolved, so))
    {
        return true;
    }
    if source_id.as_str() != node.id.as_str()
        && has_text_altering_binding_for_key(resolved, &OccurrenceId::new(source_id.as_str()))
    {
        return true;
    }
    if let Some((prefix, _)) = occ_id.as_str().rsplit_once('/') {
        if has_text_altering_binding_for_key(
            resolved,
            &OccurrenceId::new(format!("{prefix}/{}", node.id.as_str())),
        ) {
            return true;
        }
        if source_id.as_str() != node.id.as_str()
            && has_text_altering_binding_for_key(
                resolved,
                &OccurrenceId::new(format!("{prefix}/{}", source_id.as_str())),
            )
        {
            return true;
        }
        if let Some(src_id) = &node.source_id
            && has_text_altering_binding_for_key(
                resolved,
                &OccurrenceId::new(format!("{prefix}/{}", src_id.as_str())),
            )
        {
            return true;
        }
    }
    false
}

pub(super) fn resolve_default_text_color(node: &NodeRecord, text: &TextData) -> ColorRgba {
    text.default_style
        .color
        .or_else(|| first_solid_fill_color(node))
        .unwrap_or_default()
}

pub(super) fn run_style_for_cluster(text: &TextData, cluster: usize) -> Option<&TextStyle> {
    text.runs
        .iter()
        .rfind(|r| cluster >= r.start && cluster < r.end)
        .map(|r| &r.style)
}

pub(super) fn utf16_offset_to_utf8(s: &str, u16_offset: usize) -> usize {
    let mut u16_pos = 0_usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_pos >= u16_offset {
            return byte_idx;
        }
        u16_pos += ch.len_utf16();
    }
    s.len()
}

pub(super) fn decode_glyph_blob_path(raw: &[u8]) -> Option<Path> {
    if raw.is_empty() {
        return None;
    }
    let mut pos = 0_usize;
    let mut pb = PathBuilder::new();
    let mut valid_binary = true;
    let read_f32 = |buf: &[u8], off: &mut usize| -> Option<f32> {
        let slice = buf.get(*off..(*off + 4))?;
        *off += 4;
        let v = f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
        v.is_finite().then_some(v)
    };
    while pos < raw.len() {
        let cmd = raw[pos];
        pos += 1;
        match cmd {
            0 => pb.close(),
            1 => {
                let (Some(x), Some(y)) = (read_f32(raw, &mut pos), read_f32(raw, &mut pos)) else {
                    valid_binary = false;
                    break;
                };
                pb.move_to(x, y);
            }
            2 => {
                let (Some(x), Some(y)) = (read_f32(raw, &mut pos), read_f32(raw, &mut pos)) else {
                    valid_binary = false;
                    break;
                };
                pb.line_to(x, y);
            }
            3 => {
                let (Some(x1), Some(y1), Some(x), Some(y)) = (
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                ) else {
                    valid_binary = false;
                    break;
                };
                pb.quad_to(x1, y1, x, y);
            }
            4 => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x), Some(y)) = (
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                ) else {
                    valid_binary = false;
                    break;
                };
                pb.cubic_to(x1, y1, x2, y2, x, y);
            }
            _ => {
                valid_binary = false;
                break;
            }
        }
    }
    if valid_binary {
        return pb.finish();
    }
    let svg_str = std::str::from_utf8(raw).ok()?;
    build_vector_path(&[svg_str.to_owned()])
}
