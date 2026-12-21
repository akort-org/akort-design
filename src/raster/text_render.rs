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
    AkDesignDocument, BlendMode, ColorRgba, DerivedTextGlyph, FontFaceData, NodeId, NodeKind,
    NodeRecord, OccurrenceId, PaintKind, PreservedFigData, ResolvedView, ShapedText,
    TextAutoResize, TextData, TextDecoration, TextStyle, VariableValue,
};

use super::geometry::{DecodedGlyphBlob, decode_glyph_blob_path};
use super::{
    RenderSession, emit_raster_diag_into, estimate_shaped_text_bytes, first_solid_fill_color,
    paint, resolve_default_text_color, run_style_for_cluster, utf16_offset_to_utf8,
};

pub(super) struct PreservedTextDraw<'a> {
    pub(super) occ_id: &'a OccurrenceId,
    pub(super) source_id: &'a NodeId,
    pub(super) node: &'a NodeRecord,
    pub(super) w: f32,
    pub(super) h: f32,
    pub(super) world_ts: Transform,
    pub(super) clip_mask: Option<&'a Mask>,
}

#[derive(Clone, Copy)]
struct PreservedFillStyle {
    default_color: ColorRgba,
    use_node_fills_pipeline: bool,
    all_fills_hidden: bool,
}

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
        !has_text_altering_binding(
            self.rasterizer.doc,
            self.rasterizer.resolved,
            occ_id,
            source_id,
            node,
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
        self.extend_diagnostics_dedup(&shaped.diagnostics, Some(node.id.as_str()));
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
                    self.emit_raster_diag(
                        "TextFontUnavailable",
                        node.id.as_str(),
                        format!("font face `{}` unavailable for text rendering", run.face_id),
                    );
                    continue;
                }
                let Some((retained, _)) = self.retained_fonts.get(&run.face_id) else {
                    emit_raster_diag_into(
                        &mut self.diagnostics,
                        "TextFontUnavailable",
                        node.id.as_str(),
                        format!("font face `{}` unavailable for text rendering", run.face_id),
                    );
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
                emit_raster_diag_into(
                    &mut self.diagnostics,
                    "TextFontUnavailable",
                    node.id.as_str(),
                    format!(
                        "failed to parse font face `{}` (index {face_index}) for text rendering",
                        run.face_id
                    ),
                );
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
                        let skia_paint = solid_text_paint(glyph_color);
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
                        let skia_paint = solid_text_paint(glyph_color);
                        target.fill_rect(rect, &skia_paint, world_ts, clip_mask);
                    }
                }
            }
        }
        Ok(drew_any_outline)
    }

    fn decode_preserved_glyph_path(
        &mut self,
        preserved: &PreservedFigData,
        blob_idx: u32,
    ) -> DesignResult<DecodedGlyphBlob> {
        let budget = self.budget.clone();
        let reader_opt = self.wire_reader.as_ref().map(|(_, r)| r);
        match crate::kiwi::convert::resolve_preserved_blob_payload(
            reader_opt, preserved, blob_idx, &budget,
        ) {
            Ok(Some((raw_bytes, _blob_res))) => Ok(decode_glyph_blob_path(raw_bytes.as_ref())),
            Ok(None) => Ok(DecodedGlyphBlob::Invalid),
            Err(DesignError::LimitExceeded { .. }) if !self.decoded_images.is_empty() => {
                self.evict_decoded_images_until(usize::MAX, None, None);
                let reader_opt = self.wire_reader.as_ref().map(|(_, r)| r);
                Ok(
                    match crate::kiwi::convert::resolve_preserved_blob_payload(
                        reader_opt, preserved, blob_idx, &budget,
                    )? {
                        Some((raw_bytes, _blob_res)) => decode_glyph_blob_path(raw_bytes.as_ref()),
                        None => DecodedGlyphBlob::Invalid,
                    },
                )
            }
            Err(err) => Err(err),
        }
    }

    fn paint_preserved_local_path(
        &mut self,
        target: &mut Pixmap,
        ctx: &PreservedTextDraw<'_>,
        local_path: &Path,
        run_color: Option<ColorRgba>,
        fill_style: PreservedFillStyle,
    ) -> DesignResult<()> {
        if let Some(c) = run_color {
            if c.a > 0.0 {
                let skia_paint = solid_text_paint(c);
                target.fill_path(
                    local_path,
                    &skia_paint,
                    FillRule::Winding,
                    ctx.world_ts,
                    ctx.clip_mask,
                );
            }
        } else if !fill_style.all_fills_hidden {
            if fill_style.use_node_fills_pipeline {
                for fill in &ctx.node.fills {
                    self.dispatch_paint_fill(
                        target,
                        local_path,
                        FillRule::Winding,
                        ctx.world_ts,
                        ctx.w,
                        ctx.h,
                        ctx.clip_mask,
                        fill,
                        ctx.node.id.as_str(),
                    )?;
                }
            } else if fill_style.default_color.a > 0.0 {
                let skia_paint = solid_text_paint(fill_style.default_color);
                target.fill_path(
                    local_path,
                    &skia_paint,
                    FillRule::Winding,
                    ctx.world_ts,
                    ctx.clip_mask,
                );
            }
        }
        Ok(())
    }

    pub(super) fn render_preserved_derived_text_glyphs(
        &mut self,
        target: &mut Pixmap,
        ctx: &PreservedTextDraw<'_>,
    ) -> DesignResult<bool> {
        let doc = self.rasterizer.doc;
        let Some(preserved) = doc.preserved.as_deref() else {
            return Ok(false);
        };
        let sym_dt = if !preserved.derived_symbol_text.is_empty() {
            let invalidated = self.preserved_invalidated_nodes();
            preserved
                .lookup_derived_symbol_text(doc, ctx.occ_id, invalidated)
                .filter(|dt| {
                    !dt.glyphs.is_empty()
                        && dt.effective_layout_size().is_none_or(|(ew, eh)| {
                            (ew - ctx.w).abs() <= 1.5 && (eh - ctx.h).abs() <= 1.5
                        })
                })
        } else {
            None
        };
        let (glyphs, glyph_blobs, truncation_start_index): (
            &[DerivedTextGlyph],
            &[u32],
            Option<u32>,
        ) = if let Some(sym_dt) = sym_dt {
            (sym_dt.glyphs.as_slice(), &[], sym_dt.truncation_start_index)
        } else {
            let Some(guid) = ctx
                .node
                .wire_guid
                .or_else(|| preserved.source_to_wire.get(&ctx.node.id).copied())
                .or_else(|| preserved.source_to_wire.get(ctx.source_id).copied())
            else {
                return Ok(false);
            };
            let Some(snap) = preserved.derived_text.get(&guid) else {
                return Ok(false);
            };
            if snap.glyphs.is_empty() && snap.glyph_blobs.is_empty() {
                return Ok(false);
            }
            if let Some(saved) = preserved.saved_geometry.get(&guid)
                && saved.size_x.is_finite()
                && saved.size_y.is_finite()
                && saved.size_x > 0.0
                && saved.size_y > 0.0
                && ((saved.size_x - ctx.w).abs() > 1.0 || (saved.size_y - ctx.h).abs() > 1.0)
            {
                return Ok(false);
            }
            if !preserved_text_matches_baseline(doc, ctx.source_id, ctx.node, &snap.glyphs) {
                return Ok(false);
            }
            (
                snap.glyphs.as_slice(),
                snap.glyph_blobs.as_slice(),
                snap.truncation_start_index,
            )
        };

        let visible_fill_count = ctx
            .node
            .fills
            .iter()
            .filter(|f| f.visible && f.opacity > 0.0)
            .count();
        let all_fills_hidden = !ctx.node.fills.is_empty() && visible_fill_count == 0;
        let use_node_fills_pipeline = visible_fill_count > 1
            || ctx.node.fills.iter().any(|f| {
                f.visible
                    && f.opacity > 0.0
                    && (!matches!(f.kind, PaintKind::Solid { .. })
                        || !matches!(f.blend_mode, BlendMode::Normal | BlendMode::PassThrough))
            });
        let default_color = if !ctx.node.fills.is_empty() {
            first_solid_fill_color(ctx.node).unwrap_or(ColorRgba::new(0.0, 0.0, 0.0, 0.0))
        } else {
            ctx.node
                .text
                .as_ref()
                .and_then(|t| t.default_style.color)
                .unwrap_or_default()
        };

        let fill_style = PreservedFillStyle {
            default_color,
            use_node_fills_pipeline,
            all_fills_hidden,
        };

        let _ = self.ensure_wire_reader()?;
        let snap_baselines = !glyphs
            .iter()
            .any(|g| g.rotation.is_finite() && g.rotation.abs() > 1e-5);
        let stop_on_ell = truncation_start_index.is_some()
            || ctx.node.text.as_ref().map(|t| t.auto_resize) == Some(TextAutoResize::Truncate);
        let mut drawn = 0_usize;

        for (idx, glyph) in glyphs.iter().enumerate() {
            if let Some(trunc_idx) = truncation_start_index
                && matches!(glyph.first_character, Some(fc) if fc >= trunc_idx)
            {
                continue;
            }
            let path = match self.decode_preserved_glyph_path(preserved, glyph.commands_blob)? {
                DecodedGlyphBlob::Path(p) => p,
                DecodedGlyphBlob::Empty => continue,
                DecodedGlyphBlob::Invalid => {
                    self.emit_raster_diag(
                        "PreservedGlyphDecodeFallback",
                        ctx.node.id.as_str(),
                        format!(
                            "failed to decode preserved glyph path from blob {}",
                            glyph.commands_blob
                        ),
                    );
                    continue;
                }
            };

            let has_pos = glyph.position_x.is_some() || glyph.position_y.is_some();
            let px = glyph.position_x.filter(|v| v.is_finite()).unwrap_or(0.0);
            let py = glyph.position_y.filter(|v| v.is_finite()).unwrap_or(0.0);
            let rot_rad = if glyph.rotation.is_finite() {
                glyph.rotation
            } else {
                0.0
            };
            let font_size = glyph.font_size;

            let b = path.bounds();
            let max_abs = b
                .left()
                .abs()
                .max(b.right().abs())
                .max(b.top().abs())
                .max(b.bottom().abs());
            let is_em_normalized =
                has_pos && font_size.is_finite() && font_size > 0.0 && max_abs <= 4.0;
            let glyph_y = if is_em_normalized && snap_baselines {
                (py + 0.5).floor()
            } else {
                py
            };
            // Figma derived glyph blobs use em-normalized Y-UP font coordinates; negate rotation and flip Y for canvas Y-DOWN.
            let mut glyph_ts = Transform::from_translate(px, glyph_y);
            if rot_rad.abs() > 1e-5 {
                glyph_ts = glyph_ts.pre_rotate(-rot_rad.to_degrees());
            }
            if is_em_normalized {
                glyph_ts = glyph_ts.pre_scale(font_size, -font_size);
            }

            let run_style = glyph.first_character.and_then(|fc| {
                let text = ctx.node.text.as_ref()?;
                let byte_idx = utf16_offset_to_utf8(&text.content, fc as usize);
                run_style_for_cluster(text, byte_idx)
            });
            let run_color = run_style.and_then(|s| s.color).filter(|&rc| {
                ctx.node
                    .text
                    .as_ref()
                    .and_then(|t| t.default_style.color)
                    .is_none_or(|dc| dc != rc)
            });

            if let Some(c) = run_color {
                if c.a > 0.0 {
                    let skia_paint = solid_text_paint(c);
                    target.fill_path(
                        &path,
                        &skia_paint,
                        FillRule::Winding,
                        ctx.world_ts.pre_concat(glyph_ts),
                        ctx.clip_mask,
                    );
                }
            } else if !all_fills_hidden {
                if use_node_fills_pipeline {
                    if let Some(local_path) = path.transform(glyph_ts) {
                        self.paint_preserved_local_path(
                            target,
                            ctx,
                            &local_path,
                            None,
                            fill_style,
                        )?;
                    }
                } else if default_color.a > 0.0 {
                    let skia_paint = solid_text_paint(default_color);
                    target.fill_path(
                        &path,
                        &skia_paint,
                        FillRule::Winding,
                        ctx.world_ts.pre_concat(glyph_ts),
                        ctx.clip_mask,
                    );
                }
            }

            if ctx.node.kind == NodeKind::Text
                && is_em_normalized
                && snap_baselines
                && !all_fills_hidden
            {
                let deco = run_style.map_or_else(
                    || {
                        ctx.node
                            .text
                            .as_ref()
                            .map_or(TextDecoration::None, |t| t.default_style.decoration)
                    },
                    |s| s.decoration,
                );
                if deco != TextDecoration::None {
                    let next_same_line = glyphs.get(idx + 1).and_then(|ng| {
                        let npx = ng.position_x.filter(|v| v.is_finite())?;
                        let npy = ng.position_y.filter(|v| v.is_finite())?;
                        ((npy - py).abs() <= 1e-2 && npx > px).then_some(npx - px)
                    });
                    let span_w = next_same_line.unwrap_or_else(|| (b.right() * font_size).max(0.0));
                    if span_w > 0.0 {
                        let thickness = (font_size * 0.068_18).max(1.0);
                        let deco_y = match deco {
                            TextDecoration::Underline => glyph_y + font_size * 0.198_87,
                            TextDecoration::Strikethrough => glyph_y - font_size * 0.327_42,
                            TextDecoration::None => glyph_y,
                        };
                        if let Some(rect) = Rect::from_xywh(px, deco_y, span_w, thickness) {
                            let deco_path = PathBuilder::from_rect(rect);
                            self.paint_preserved_local_path(
                                target, ctx, &deco_path, run_color, fill_style,
                            )?;
                        }
                    }
                }
            }
            drawn += 1;
            if stop_on_ell && glyph.first_character.is_none() {
                break;
            }
        }

        if drawn == 0 {
            for &blob_idx in glyph_blobs {
                let path = match self.decode_preserved_glyph_path(preserved, blob_idx)? {
                    DecodedGlyphBlob::Path(p) => p,
                    DecodedGlyphBlob::Empty => continue,
                    DecodedGlyphBlob::Invalid => {
                        self.emit_raster_diag(
                            "PreservedGlyphDecodeFallback",
                            ctx.node.id.as_str(),
                            format!("failed to decode preserved glyph path from blob {blob_idx}"),
                        );
                        continue;
                    }
                };
                self.paint_preserved_local_path(target, ctx, &path, None, fill_style)?;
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
        self.extend_diagnostics_dedup(&shaped.diagnostics, Some(node.id.as_str()));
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

fn lookup_raw_text_node<'a>(
    doc: &'a AkDesignDocument,
    source_id: &NodeId,
    node: &NodeRecord,
) -> Option<&'a NodeRecord> {
    doc.nodes
        .get(source_id)
        .or_else(|| doc.nodes.get(&node.id))
        .or_else(|| {
            node.source_id.as_ref().and_then(|src| {
                doc.nodes
                    .values()
                    .find(|n| n.source_id.as_ref() == Some(src))
            })
        })
}

fn baseline_text_style_from_doc<'a>(
    doc: &'a AkDesignDocument,
    raw_node: &NodeRecord,
) -> Option<&'a TextStyle> {
    let find_in_doc = |style_ref: &str| -> Option<&'a TextStyle> {
        let style = doc
            .styles
            .get(style_ref)
            .or_else(|| doc.styles.values().find(|s| s.name == style_ref))?;
        style.text_style.as_ref()
    };
    ["text", "text_style", "textStyle", "style"]
        .into_iter()
        .find_map(|k| raw_node.style_refs.get(k).and_then(|r| find_in_doc(r)))
        .or_else(|| raw_node.style_refs.values().find_map(|r| find_in_doc(r)))
}

fn apply_text_style_overlay(base: &TextStyle, ts: &TextStyle) -> TextStyle {
    let mut out = base.clone();
    if !ts.font.family.is_empty() {
        out.font = ts.font.clone();
    }
    if ts.font_size.is_finite() && ts.font_size > 0.0 {
        out.font_size = ts.font_size;
    }
    out.line_height = ts.line_height;
    out.letter_spacing = ts.letter_spacing;
    out.text_case = ts.text_case;
    out.decoration = ts.decoration;
    if !ts.opentype_features.is_empty() {
        out.opentype_features = ts.opentype_features.clone();
    }
    out
}

fn expected_baseline_text_style(
    doc: &AkDesignDocument,
    raw_node: &NodeRecord,
) -> Option<TextStyle> {
    let raw_text = raw_node.text.as_ref()?;
    Some(match baseline_text_style_from_doc(doc, raw_node) {
        Some(doc_ts) => apply_text_style_overlay(&raw_text.default_style, doc_ts),
        None => raw_text.default_style.clone(),
    })
}

fn text_shaping_style_matches(a: &TextStyle, b: &TextStyle) -> bool {
    a.font.family.eq_ignore_ascii_case(&b.font.family)
        && a.font.style.eq_ignore_ascii_case(&b.font.style)
        && a.font.weight == b.font.weight
        && a.font.italic == b.font.italic
        && (a.font_size - b.font_size).abs() <= 1e-3
        && a.line_height == b.line_height
        && a.letter_spacing == b.letter_spacing
        && a.text_case == b.text_case
        && a.decoration == b.decoration
        && a.opentype_features == b.opentype_features
}

fn preserved_text_matches_baseline(
    doc: &AkDesignDocument,
    source_id: &NodeId,
    node: &NodeRecord,
    glyphs: &[DerivedTextGlyph],
) -> bool {
    if let Some(raw) = lookup_raw_text_node(doc, source_id, node) {
        match (node.text.as_ref(), raw.text.as_ref()) {
            (Some(cur), Some(orig)) => {
                if cur.content != orig.content
                    || cur.align != orig.align
                    || cur.align_vertical != orig.align_vertical
                    || cur.auto_resize != orig.auto_resize
                    || (cur.paragraph_spacing - orig.paragraph_spacing).abs() > 1e-3
                    || (cur.paragraph_indent - orig.paragraph_indent).abs() > 1e-3
                    || cur.list_style != orig.list_style
                    || cur.max_lines != orig.max_lines
                {
                    return false;
                }
                let expected_default = expected_baseline_text_style(doc, raw)
                    .unwrap_or_else(|| orig.default_style.clone());
                if !text_shaping_style_matches(&cur.default_style, &expected_default)
                    && !text_shaping_style_matches(&cur.default_style, &orig.default_style)
                {
                    return false;
                }
                if cur.runs.len() != orig.runs.len() {
                    return false;
                }
                for (cr, or) in cur.runs.iter().zip(orig.runs.iter()) {
                    if cr.start != or.start
                        || cr.end != or.end
                        || !text_shaping_style_matches(&cr.style, &or.style)
                    {
                        return false;
                    }
                }
            }
            (None, Some(_)) | (Some(_), None) => return false,
            (None, None) => {}
        }
    }
    if node.kind == NodeKind::Text
        && let Some(cur) = node.text.as_ref()
        && cur.runs.is_empty()
        && let Some(first_g) = glyphs.first()
        && first_g.font_size.is_finite()
        && first_g.font_size > 0.0
        && (first_g.font_size - cur.default_style.font_size).abs() > 1e-2
    {
        return false;
    }
    true
}

fn has_text_altering_binding_for_key(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    raw_node: Option<&NodeRecord>,
    key: &OccurrenceId,
) -> bool {
    if let Some(props) = resolved.bindings.node_values.get(key) {
        for (prop_key, val) in props {
            match prop_key.as_str() {
                "text" | "text.content" | "characters" => {
                    let matches_raw = matches!(val, VariableValue::String(s)
                        if raw_node.and_then(|n| n.text.as_ref()).is_some_and(|t| t.content == *s));
                    if !matches_raw {
                        return true;
                    }
                }
                "text.font_size" | "font_size" | "fontSize" => {
                    let baseline_fs = raw_node
                        .and_then(|n| expected_baseline_text_style(doc, n))
                        .map(|s| s.font_size);
                    let matches_raw = matches!(val, VariableValue::Float(v)
                        if v.is_finite() && baseline_fs.is_some_and(|bfs| (bfs - *v).abs() <= 1e-3));
                    if !matches_raw {
                        return true;
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(styles) = resolved.bindings.resolved_styles.get(key) {
        for (slot, snap) in styles {
            if !(matches!(slot.as_str(), "text" | "text_style" | "textStyle" | "style")
                || snap.text_style.is_some())
            {
                continue;
            }
            let Some(resolved_ts) = snap.text_style.as_ref() else {
                continue;
            };
            let Some(raw) = raw_node else {
                return true;
            };
            let Some(raw_text) = raw.text.as_ref() else {
                return true;
            };
            let expected = expected_baseline_text_style(doc, raw)
                .unwrap_or_else(|| raw_text.default_style.clone());
            let materialized = apply_text_style_overlay(&raw_text.default_style, resolved_ts);
            if !text_shaping_style_matches(&materialized, &expected) {
                return true;
            }
        }
    }
    false
}

fn solid_text_paint(color: ColorRgba) -> SkiaPaint<'static> {
    SkiaPaint {
        shader: Shader::SolidColor(paint::color_to_skia(color, 1.0)),
        blend_mode: SkiaBlendMode::SourceOver,
        anti_alias: true,
        ..SkiaPaint::default()
    }
}

pub(super) fn has_text_altering_binding(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
    node: &NodeRecord,
) -> bool {
    if resolved.bindings.node_values.is_empty() && resolved.bindings.resolved_styles.is_empty() {
        return false;
    }
    let raw_node = lookup_raw_text_node(doc, source_id, node);
    let direct_occ = OccurrenceId::new(node.id.as_str());
    let source_occ = node.source_id.as_ref().map(OccurrenceId::from_source);
    let check = |k: &OccurrenceId| has_text_altering_binding_for_key(doc, resolved, raw_node, k);
    if check(occ_id) || check(&direct_occ) || source_occ.as_ref().is_some_and(check) {
        return true;
    }
    if source_id.as_str() != node.id.as_str() && check(&OccurrenceId::new(source_id.as_str())) {
        return true;
    }
    if let Some((prefix, _)) = occ_id.as_str().rsplit_once('/') {
        if check(&OccurrenceId::new(format!("{prefix}/{}", node.id.as_str()))) {
            return true;
        }
        if source_id.as_str() != node.id.as_str()
            && check(&OccurrenceId::new(format!(
                "{prefix}/{}",
                source_id.as_str()
            )))
        {
            return true;
        }
        if let Some(src_id) = &node.source_id
            && check(&OccurrenceId::new(format!("{prefix}/{}", src_id.as_str())))
        {
            return true;
        }
    }
    false
}
