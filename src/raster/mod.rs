pub mod paint;
pub mod pixel_diff;
pub mod svg_export;

mod effects;
mod geometry;
mod images;
mod masks;
mod node_render;
mod surface;
mod text_render;
mod transforms;

pub use crate::limits::{MemoryReservation, RequestMemoryBudget};
pub(crate) use geometry::{
    build_node_path, build_rounded_rect_path, build_vector_path, path_to_svg_d,
};
pub(crate) use masks::{is_active_sibling_mask, rasterize_boolean_mask_coverage};
pub use pixel_diff::{
    DefaultPixelComparator, DiffBounds, diff_rgba_with_bounds, diff_rgba_with_bounds_precharged,
    diff_rgba_with_budget,
};
pub use surface::{
    MAX_DECODED_IMAGE_BUFFER_BYTES, MAX_SURFACE_BYTES, encode_rgba_png_deterministic,
    encode_rgba_png_deterministic_budgeted,
};
pub(crate) use surface::{alloc_budgeted_mask, alloc_budgeted_pixmap};
pub use svg_export::{SvgExportOutput, export_svg, export_svg_with_assets, export_svg_with_budget};
pub(crate) use transforms::{
    build_node_local_transform, compute_page_crop_bounds, resolve_occurrence_box,
    resolve_standalone_target, transform2d_to_skia,
};

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use tiny_skia::{
    BlendMode as SkiaBlendMode, FillRule, FilterQuality, Mask, Path, Pixmap, PixmapPaint, Transform,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, EffectKind, FontFaceData, NodeId,
    NodeRecord, OccurrenceId, PageMeta, Paint, PaintKind, PositionedGlyph, PreparedRenderData,
    ResolvedView, RgbaImage, ShapedGlyphRun, ShapedText, Stroke, TextData, TextStyle, Transform2D,
};
use crate::kiwi::{
    KiwiSchema, WireStoreReader, decode_binary_schema_with_limits, try_default_fig_schema,
};
use crate::layout::resolve_root_occurrence;
use crate::limits::DesignLimits;
use crate::traits::{AssetLookup, IconResolver, TextShaper};

use images::{emit_unsupported_paint_diagnostic, paint_image_asset_hash};
use surface::{
    SS_MAX_PAD_PX, SupersamplePlan, compute_surface_size, downsample_2x_band_into_canvas,
    finalize_raster_output, plan_banded_supersample,
};

#[derive(Debug, Clone)]
pub struct RasterOptions {
    pub scale: f32,
    pub max_edge: Option<u32>,
    pub background: Option<ColorRgba>,
    pub budget: RequestMemoryBudget,
}

impl Default for RasterOptions {
    fn default() -> Self {
        Self {
            scale: 1.0,
            max_edge: None,
            background: None,
            budget: RequestMemoryBudget::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RasterOutput {
    pub image: RgbaImage,
    pub png_bytes: Vec<u8>,
    pub png_sha256: String,
    pub scale_applied: f32,
    pub diagnostics: Vec<CapabilityDiagnostic>,
    pub budget_guard: crate::limits::ReservationHandle,
}

#[derive(Debug)]
pub struct ArtboardRender {
    node_id: NodeId,
    output: RasterOutput,
}

impl ArtboardRender {
    pub fn node_id(&self) -> &NodeId {
        &self.node_id
    }

    pub fn output(&self) -> &RasterOutput {
        &self.output
    }

    pub(crate) fn into_parts(self) -> (NodeId, RasterOutput) {
        (self.node_id, self.output)
    }
}

pub struct Rasterizer<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    assets: &'a dyn AssetLookup,
    shaper: &'a dyn TextShaper,
    icons: &'a dyn IconResolver,
    prepared: Option<&'a PreparedRenderData>,
    cosmic_shaper: Option<&'a crate::text_icons::CosmicTextShaper>,
    limits: DesignLimits,
}

impl<'a> Rasterizer<'a> {
    pub fn new(
        doc: &'a AkDesignDocument,
        resolved: &'a ResolvedView,
        assets: &'a dyn AssetLookup,
        shaper: &'a dyn TextShaper,
        icons: &'a dyn IconResolver,
    ) -> Self {
        Self {
            doc,
            resolved,
            assets,
            shaper,
            icons,
            prepared: None,
            cosmic_shaper: None,
            limits: DesignLimits::default(),
        }
    }

    pub fn new_with_cosmic_shaper(
        doc: &'a AkDesignDocument,
        resolved: &'a ResolvedView,
        assets: &'a dyn AssetLookup,
        shaper: &'a crate::text_icons::CosmicTextShaper,
        icons: &'a dyn IconResolver,
    ) -> Self {
        Self {
            doc,
            resolved,
            assets,
            shaper,
            icons,
            prepared: None,
            cosmic_shaper: Some(shaper),
            limits: DesignLimits::default(),
        }
    }

    pub fn with_prepared(mut self, prepared: &'a PreparedRenderData) -> Self {
        self.prepared = Some(prepared);
        self
    }

    pub fn with_cosmic_shaper(mut self, shaper: &'a crate::text_icons::CosmicTextShaper) -> Self {
        self.cosmic_shaper = Some(shaper);
        self
    }

    pub fn with_limits(mut self, limits: DesignLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn render_node(
        &self,
        node_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<RasterOutput> {
        if let Some(page) = self.doc.pages.iter().find(|p| &p.id == node_id) {
            return self.render_page_inner(page, opts);
        }

        let target = resolve_standalone_target(self.doc, self.resolved, node_id)
            .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;
        let root_world_skia = transform2d_to_skia(target.root_world_ts);
        self.render_surface_with_banded_supersample(
            target.crop_bounds,
            opts.background,
            opts,
            |session, surface, viewport_ts| {
                let override_world_ts = viewport_ts.pre_concat(root_world_skia);
                session.render_occurrence(
                    surface,
                    &target.occ.occ_id,
                    &target.occ.source_id,
                    viewport_ts,
                    target.parent_origin,
                    Some(override_world_ts),
                    None,
                )
            },
        )
    }

    pub fn render_page(
        &self,
        page_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<RasterOutput> {
        let page = self
            .doc
            .pages
            .iter()
            .find(|p| &p.id == page_id)
            .ok_or_else(|| DesignError::NotFound(format!("page `{page_id}` not found")))?;
        self.render_page_inner(page, opts)
    }

    pub fn render_artboards_streaming<F>(
        &self,
        page_id: &NodeId,
        opts: &RasterOptions,
        mut on_artboard: F,
    ) -> DesignResult<()>
    where
        F: FnMut(ArtboardRender) -> DesignResult<()>,
    {
        let page = self
            .doc
            .pages
            .iter()
            .find(|p| &p.id == page_id)
            .ok_or_else(|| DesignError::NotFound(format!("page `{page_id}` not found")))?;
        for child_id in &page.root_children {
            let output = self.render_node(child_id, opts)?;
            on_artboard(ArtboardRender {
                node_id: child_id.clone(),
                output,
            })?;
        }
        Ok(())
    }

    pub fn render_artboards(
        &self,
        page_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<Vec<(NodeId, RasterOutput)>> {
        let mut results = Vec::new();
        self.render_artboards_streaming(page_id, opts, |artboard| {
            results.push(artboard.into_parts());
            Ok(())
        })?;
        Ok(results)
    }

    fn render_page_inner(
        &self,
        page: &PageMeta,
        opts: &RasterOptions,
    ) -> DesignResult<RasterOutput> {
        let crop_bounds = compute_page_crop_bounds(self.doc, self.resolved, page);
        let ordered: Vec<(OccurrenceId, NodeId)> = page
            .root_children
            .iter()
            .filter_map(|child_id| {
                resolve_root_occurrence(self.doc, self.resolved, child_id)
                    .map(|occ| (occ.occ_id, occ.source_id))
            })
            .collect();

        self.render_surface_with_banded_supersample(
            crop_bounds,
            opts.background.or(page.background),
            opts,
            |session, surface, viewport_ts| {
                session.render_children_with_masks(surface, &ordered, viewport_ts, None, None)
            },
        )
    }

    fn render_surface_with_banded_supersample<F>(
        &self,
        crop_bounds: (f32, f32, f32, f32),
        background: Option<ColorRgba>,
        opts: &RasterOptions,
        mut render_pass: F,
    ) -> DesignResult<RasterOutput>
    where
        F: FnMut(&mut RenderSession<'_>, &mut Pixmap, Transform) -> DesignResult<()>,
    {
        let (crop_x, crop_y, base_w, base_h) = crop_bounds;
        let (px_w, px_h, scale) = compute_surface_size(base_w.max(1.0), base_h.max(1.0), opts)?;
        let (mut canvas, canvas_res) = alloc_budgeted_pixmap(&opts.budget, px_w, px_h)?;
        let bg_skia = background.map(|bg| paint::color_to_skia(bg, 1.0));
        let base_viewport_ts = Transform::from_scale(scale, scale).pre_translate(-crop_x, -crop_y);

        let mut session = RenderSession::new(self, opts.budget.clone(), scale, base_viewport_ts);
        let plan = plan_banded_supersample(self.doc, &opts.budget, px_w, px_h, scale);

        let mut use_1x = false;
        match plan {
            SupersamplePlan::Active {
                ss_w,
                scratch_h,
                band_h,
                pad,
                multi_band,
            } => match alloc_budgeted_pixmap(&opts.budget, ss_w, scratch_h) {
                Ok((mut band_pixmap, band_res)) => {
                    let eff_scale = scale * 2.0;
                    let ss_base_ts =
                        Transform::from_scale(eff_scale, eff_scale).pre_translate(-crop_x, -crop_y);
                    let clear_color = bg_skia.unwrap_or(tiny_skia::Color::TRANSPARENT);
                    session.scale = eff_scale;
                    session.band_cull_active = multi_band;

                    let mut y0: u32 = 0;
                    while y0 < px_h {
                        let y1 = y0.saturating_add(band_h).min(px_h);
                        let pad_top = if y0 == 0 { 0 } else { pad.min(y0) };
                        let src_y0 = y0 - pad_top;
                        band_pixmap.fill(clear_color);
                        let band_viewport_ts =
                            Transform::from_translate(0.0, -(src_y0 as f32) * 2.0)
                                .pre_concat(ss_base_ts);
                        session.viewport_ts = band_viewport_ts;
                        render_pass(&mut session, &mut band_pixmap, band_viewport_ts)?;
                        downsample_2x_band_into_canvas(
                            &band_pixmap,
                            &mut canvas,
                            pad_top,
                            y0,
                            y1 - y0,
                        );
                        y0 = y1;
                    }

                    drop(band_pixmap);
                    drop(band_res);
                    if multi_band {
                        let raw_diags = std::mem::take(&mut session.diagnostics);
                        for diag in raw_diags {
                            session.push_diagnostic_dedup(diag);
                        }
                    }
                }
                Err(DesignError::LimitExceeded { .. }) => {
                    session.push_diagnostic_dedup(CapabilityDiagnostic {
                        code: "SupersampleBudgetFallback".to_owned(),
                        node_id: None,
                        message: format!(
                            "insufficient memory budget for 2x supersample band ({ss_w}x{scratch_h}); falling back to 1x rendering"
                        ),
                    });
                    use_1x = true;
                }
                Err(err) => return Err(err),
            },
            SupersamplePlan::BudgetFallback {
                available_bytes,
                required_bytes,
            } => {
                session.push_diagnostic_dedup(CapabilityDiagnostic {
                    code: "SupersampleBudgetFallback".to_owned(),
                    node_id: None,
                    message: format!(
                        "available supersample budget ({available_bytes} bytes) below minimum 2x band requirement ({required_bytes} bytes); falling back to 1x rendering"
                    ),
                });
                use_1x = true;
            }
            SupersamplePlan::Inactive => {
                use_1x = true;
            }
        }

        if use_1x {
            if let Some(bg) = bg_skia {
                canvas.fill(bg);
            }
            session.scale = scale;
            session.viewport_ts = base_viewport_ts;
            session.band_cull_active = false;
            render_pass(&mut session, &mut canvas, base_viewport_ts)?;
        }

        let diagnostics = std::mem::take(&mut session.diagnostics);
        drop(session);

        finalize_raster_output(canvas, canvas_res, scale, diagnostics, &opts.budget)
    }
}

enum SessionWireSchema {
    Static(&'static KiwiSchema),
    Owned {
        schema: KiwiSchema,
        _reservation: MemoryReservation,
    },
}

impl SessionWireSchema {
    fn as_schema(&self) -> &KiwiSchema {
        match self {
            Self::Static(schema) => schema,
            Self::Owned { schema, .. } => schema,
        }
    }
}

struct RenderSession<'a> {
    rasterizer: &'a Rasterizer<'a>,
    budget: RequestMemoryBudget,
    scale: f32,
    viewport_ts: Transform,
    band_cull_active: bool,
    retained_fonts: BTreeMap<String, (FontFaceData, MemoryReservation)>,
    prepared_font_reservations: BTreeMap<String, MemoryReservation>,
    decoded_images: BTreeMap<String, (Pixmap, MemoryReservation)>,
    decoded_image_lru: VecDeque<String>,
    decoded_images_total_bytes: usize,
    wire_reader: Option<(SessionWireSchema, WireStoreReader)>,
    lazy_invalidated_nodes: Option<BTreeSet<NodeId>>,
    diagnostics: Vec<CapabilityDiagnostic>,
}

impl<'a> RenderSession<'a> {
    fn new(
        rasterizer: &'a Rasterizer<'a>,
        budget: RequestMemoryBudget,
        scale: f32,
        viewport_ts: Transform,
    ) -> Self {
        let mut session = Self {
            rasterizer,
            budget,
            scale,
            viewport_ts,
            band_cull_active: false,
            retained_fonts: BTreeMap::new(),
            prepared_font_reservations: BTreeMap::new(),
            decoded_images: BTreeMap::new(),
            decoded_image_lru: VecDeque::new(),
            decoded_images_total_bytes: 0,
            wire_reader: None,
            lazy_invalidated_nodes: None,
            diagnostics: Vec::new(),
        };
        session.extend_diagnostics_dedup(&rasterizer.resolved.diagnostics, None);
        session
    }

    pub(super) fn push_diagnostic_dedup(&mut self, diag: CapabilityDiagnostic) {
        push_diagnostic_dedup_into(&mut self.diagnostics, diag);
    }

    pub(super) fn extend_diagnostics_dedup(
        &mut self,
        diags: &[CapabilityDiagnostic],
        fallback_node_id: Option<&str>,
    ) {
        for diag in diags {
            let mut cloned = diag.clone();
            if cloned.node_id.is_none() {
                cloned.node_id = fallback_node_id.map(str::to_owned);
            }
            self.push_diagnostic_dedup(cloned);
        }
    }

    pub(super) fn emit_raster_diag(&mut self, code: &str, node_id: &str, message: String) {
        emit_raster_diag_into(&mut self.diagnostics, code, node_id, message);
    }

    pub(super) fn build_vector_path_for_node(
        &mut self,
        commands: &[String],
        node_id: &str,
    ) -> Option<Path> {
        let (path, truncated) = geometry::build_vector_path_checked(commands);
        if truncated {
            self.emit_raster_diag(
                "InvalidVectorPathTruncated",
                node_id,
                "vector path command failed to parse and was truncated".to_owned(),
            );
        }
        path
    }

    pub(super) fn build_node_path_for_session(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
    ) -> DesignResult<Option<Path>> {
        let (path, truncated) = geometry::build_node_path_checked(node, w, h)?;
        if truncated {
            self.emit_raster_diag(
                "InvalidVectorPathTruncated",
                node.id.as_str(),
                "vector path command failed to parse and was truncated".to_owned(),
            );
        }
        Ok(path)
    }

    pub(super) fn preserved_invalidated_nodes(&mut self) -> &BTreeSet<NodeId> {
        if let Some(prepared) = self.rasterizer.prepared {
            return &prepared.invalidated_nodes;
        }
        let doc = self.rasterizer.doc;
        self.lazy_invalidated_nodes.get_or_insert_with(|| {
            if doc
                .preserved
                .as_deref()
                .is_some_and(|p| !p.baseline_node_digests.is_empty())
            {
                crate::engine::cache::compute_invalidation_closure(doc, None, None)
                    .invalidated_nodes
            } else {
                BTreeSet::new()
            }
        })
    }

    pub(super) fn ensure_wire_reader(
        &mut self,
    ) -> DesignResult<Option<(&WireStoreReader, &KiwiSchema)>> {
        if self.wire_reader.is_none() {
            let Some(preserved) = self.rasterizer.doc.preserved.as_deref() else {
                return Ok(None);
            };
            if preserved.wire_store.is_empty() {
                return Ok(None);
            }
            let limits = self.rasterizer.limits;
            let (schema, reader) = self.run_with_image_eviction_retry(|budget| {
                let schema = if preserved.schema_blob.is_empty() {
                    SessionWireSchema::Static(try_default_fig_schema()?)
                } else {
                    let (schema, reservation) =
                        decode_binary_schema_with_limits(&preserved.schema_blob, budget, &limits)?;
                    SessionWireSchema::Owned {
                        schema,
                        _reservation: reservation,
                    }
                };
                let reader = WireStoreReader::open(
                    schema.as_schema(),
                    &preserved.wire_store,
                    budget,
                    &limits,
                )?;
                Ok((schema, reader))
            })?;
            self.wire_reader = Some((schema, reader));
        }
        Ok(self
            .wire_reader
            .as_ref()
            .map(|(schema, reader)| (reader, schema.as_schema())))
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_paint_fill(
        &mut self,
        target: &mut Pixmap,
        path: &Path,
        fill_rule: FillRule,
        transform: Transform,
        node_w: f32,
        node_h: f32,
        clip_mask: Option<&Mask>,
        paint: &Paint,
        node_id: &str,
    ) -> DesignResult<()> {
        if !paint.visible || paint.opacity <= 0.0 {
            return Ok(());
        }
        let asset_hash = paint_image_asset_hash(paint);
        if let Some(hash) = asset_hash {
            self.ensure_image_decoded(hash, node_id)?;
        }
        let needed_scratch = match &paint.kind {
            PaintKind::Image {
                scale_mode,
                filters,
                ..
            } => {
                let img_bytes = asset_hash
                    .and_then(|h| self.decoded_images.get(h))
                    .map_or(0, |(_, r)| r.bytes());
                let filter_bytes = if filters.is_some() { img_bytes } else { 0 };
                let fit_bytes = if *scale_mode == crate::ir::ImageScaleMode::Fit {
                    (target.width() as usize).saturating_mul(target.height() as usize)
                } else {
                    0
                };
                filter_bytes.saturating_add(fit_bytes)
            }
            PaintKind::GradientAngular { .. } | PaintKind::GradientDiamond { .. } => {
                (target.width() as usize)
                    .saturating_mul(target.height() as usize)
                    .saturating_mul(5)
            }
            _ if paint::is_custom_blend_mode(paint.blend_mode) => target.data().len(),
            _ => 0,
        };
        if needed_scratch > 0 && self.budget.remaining_bytes() < needed_scratch {
            self.evict_decoded_images_until(needed_scratch, None, asset_hash);
        }
        let img_ref = asset_hash.and_then(|h| self.decoded_images.get(h).map(|(p, _)| p));
        if matches!(paint.kind, PaintKind::Video { .. }) && img_ref.is_none() {
            self.diagnostics.push(CapabilityDiagnostic {
                code: "UnsupportedPaintDiagnostic".to_owned(),
                node_id: Some(node_id.to_owned()),
                message: "video paint has no decodable poster; skipped".to_owned(),
            });
            return Ok(());
        }
        let mut fill_target = paint::FillTarget {
            pixmap: target,
            path,
            fill_rule,
            transform,
            node_w,
            node_h,
            clip_mask,
            budget: &self.budget,
        };
        paint::paint_fill(
            &mut fill_target,
            paint,
            node_id,
            img_ref,
            &mut self.diagnostics,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_paint_stroke(
        &mut self,
        target: &mut Pixmap,
        path: &Path,
        fill_rule: FillRule,
        transform: Transform,
        node_w: f32,
        node_h: f32,
        clip_mask: Option<&Mask>,
        node: &NodeRecord,
        stroke: &Stroke,
    ) -> DesignResult<()> {
        if !stroke.paint.visible || stroke.paint.opacity <= 0.0 {
            return Ok(());
        }
        let has_per_side = node.stroke_weights.is_some_and(|sw| {
            let eps = 1e-4;
            (sw.top - stroke.weight).abs() > eps
                || (sw.right - stroke.weight).abs() > eps
                || (sw.bottom - stroke.weight).abs() > eps
                || (sw.left - stroke.weight).abs() > eps
        });
        if stroke.weight <= 0.0 && !has_per_side {
            emit_unsupported_paint_diagnostic(
                &stroke.paint,
                node.id.as_str(),
                false,
                &mut self.diagnostics,
            );
            return Ok(());
        }
        let asset_hash = paint_image_asset_hash(&stroke.paint);
        if let Some(hash) = asset_hash {
            self.ensure_image_decoded(hash, node.id.as_str())?;
        }
        let mask_scratch = (target.width() as usize).saturating_mul(target.height() as usize);
        if self.budget.remaining_bytes() < mask_scratch {
            self.evict_decoded_images_until(mask_scratch, None, asset_hash);
        }
        let img_ref = asset_hash.and_then(|h| self.decoded_images.get(h).map(|(p, _)| p));
        if matches!(stroke.paint.kind, PaintKind::Video { .. }) && img_ref.is_none() {
            self.diagnostics.push(CapabilityDiagnostic {
                code: "UnsupportedPaintDiagnostic".to_owned(),
                node_id: Some(node.id.as_str().to_owned()),
                message: "video paint has no decodable poster; skipped".to_owned(),
            });
            return Ok(());
        }
        let mut stroke_target = paint::FillTarget {
            pixmap: target,
            path,
            fill_rule,
            transform,
            node_w,
            node_h,
            clip_mask,
            budget: &self.budget,
        };
        paint::paint_single_stroke(
            &mut stroke_target,
            node,
            stroke,
            img_ref,
            &mut self.diagnostics,
        )
    }

    fn render_icon(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        w: f32,
        h: f32,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let name = match node.icon_name.as_deref() {
            Some(n) if !n.is_empty() => n,
            _ => {
                self.emit_raster_diag(
                    "UnknownIconName",
                    node.id.as_str(),
                    "icon node has no icon_name".to_owned(),
                );
                return Ok(());
            }
        };
        let Some(raw_svg) = self.rasterizer.icons.resolve_svg(name) else {
            self.emit_raster_diag(
                "UnknownIconName",
                node.id.as_str(),
                format!("unknown icon `{name}`"),
            );
            return Ok(());
        };
        let tint = first_solid_fill_color(node).unwrap_or_default();
        let tinted = tint_svg_current_color(raw_svg, tint);
        let usvg_opts = usvg::Options::default();
        let tree = match usvg::Tree::from_str(&tinted, &usvg_opts) {
            Ok(tree) => tree,
            Err(err) => {
                self.emit_raster_diag(
                    "IconRenderFallback",
                    node.id.as_str(),
                    format!("failed to parse SVG for icon `{name}`: {err}"),
                );
                return Ok(());
            }
        };
        let svg_size = tree.size();
        if svg_size.width() <= 0.0 || svg_size.height() <= 0.0 {
            self.emit_raster_diag(
                "IconRenderFallback",
                node.id.as_str(),
                format!(
                    "icon `{name}` SVG has non-positive dimensions ({}x{})",
                    svg_size.width(),
                    svg_size.height()
                ),
            );
            return Ok(());
        }

        let scale_to_box = Transform::from_scale(
            w.max(1.0) / svg_size.width(),
            h.max(1.0) / svg_size.height(),
        );
        let full_ts = world_ts.pre_concat(scale_to_box);

        if clip_mask.is_none() {
            resvg::render(&tree, full_ts, &mut target.as_mut());
            return Ok(());
        }

        let (mut scratch, _res) = self.alloc_pixmap_evicting(target.width(), target.height())?;
        resvg::render(&tree, full_ts, &mut scratch.as_mut());
        let pp = PixmapPaint {
            opacity: 1.0,
            blend_mode: SkiaBlendMode::SourceOver,
            quality: FilterQuality::Nearest,
        };
        target.draw_pixmap(
            0,
            0,
            scratch.as_ref(),
            &pp,
            Transform::identity(),
            clip_mask,
        );
        Ok(())
    }
}

pub(super) fn compute_supersample_halo_pad(doc: &AkDesignDocument, scale: f32) -> u32 {
    if !scale.is_finite() || scale <= 0.0 {
        return 0;
    }
    let s = f64::from(scale);
    let scaled_abs = |v: f32| {
        if v.is_finite() {
            (f64::from(v) * s).abs()
        } else {
            0.0
        }
    };
    let mut max_halo: u32 = 0;
    for effect in doc
        .nodes
        .values()
        .flat_map(|n| &n.effects)
        .filter(|e| e.visible)
    {
        let raw = match effect.kind {
            EffectKind::DropShadow {
                offset_y,
                radius,
                spread,
                ..
            }
            | EffectKind::InnerShadow {
                offset_y,
                radius,
                spread,
                ..
            } => {
                f64::from(effects::clamp_effect_sigma(radius, scale)) * 3.0
                    + scaled_abs(offset_y)
                    + scaled_abs(spread)
            }
            EffectKind::LayerBlur { radius } | EffectKind::BackgroundBlur { radius } => {
                f64::from(effects::clamp_effect_sigma(radius, scale)) * 3.0
            }
            EffectKind::Exotic { .. } => 0.0,
        };
        max_halo = max_halo.max(raw.ceil().clamp(0.0, f64::from(SS_MAX_PAD_PX)) as u32);
        if max_halo >= SS_MAX_PAD_PX {
            return SS_MAX_PAD_PX;
        }
    }
    max_halo
}

pub(super) fn push_diagnostic_dedup_into(
    diagnostics: &mut Vec<CapabilityDiagnostic>,
    diag: CapabilityDiagnostic,
) {
    if !diagnostics.iter().any(|existing| {
        existing.code == diag.code
            && existing.node_id == diag.node_id
            && existing.message == diag.message
    }) {
        diagnostics.push(diag);
    }
}

pub(super) fn emit_raster_diag_into(
    diagnostics: &mut Vec<CapabilityDiagnostic>,
    code: &str,
    node_id: &str,
    message: String,
) {
    push_diagnostic_dedup_into(
        diagnostics,
        CapabilityDiagnostic {
            code: code.to_owned(),
            node_id: Some(node_id.to_owned()),
            message,
        },
    );
}

pub(crate) fn is_identity_transform2d(t: Transform2D) -> bool {
    (t.m00 - 1.0).abs() <= 1e-4
        && t.m01.abs() <= 1e-4
        && t.m02.abs() <= 1e-4
        && t.m10.abs() <= 1e-4
        && (t.m11 - 1.0).abs() <= 1e-4
        && t.m12.abs() <= 1e-4
}

pub(crate) fn fill_rule_from_str(rule: &str) -> FillRule {
    if rule.eq_ignore_ascii_case("evenodd") || rule.eq_ignore_ascii_case("odd") {
        FillRule::EvenOdd
    } else {
        FillRule::Winding
    }
}

pub(crate) fn resolve_fill_rule(node: &NodeRecord) -> FillRule {
    if let Some(rule) = node.vector.as_ref().and_then(|v| v.winding_rule.as_deref()) {
        return fill_rule_from_str(rule);
    }
    FillRule::Winding
}

fn first_solid_fill_color(node: &NodeRecord) -> Option<ColorRgba> {
    for fill in &node.fills {
        if !fill.visible {
            continue;
        }
        if let PaintKind::Solid { color, .. } = fill.kind {
            let mut c = color;
            c.a = (c.a * fill.opacity).clamp(0.0, 1.0);
            return Some(c);
        }
    }
    None
}

pub(crate) fn tint_svg_current_color(svg: &str, color: ColorRgba) -> String {
    let hex = color.to_hex_string();
    svg.replace("currentColor", &hex)
}

fn estimate_shaped_text_bytes(shaped: &ShapedText) -> usize {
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

fn resolve_default_text_color(node: &NodeRecord, text: &TextData) -> ColorRgba {
    text.default_style
        .color
        .or_else(|| first_solid_fill_color(node))
        .unwrap_or_default()
}

fn run_style_for_cluster(text: &TextData, cluster: usize) -> Option<&TextStyle> {
    text.runs
        .iter()
        .rfind(|r| cluster >= r.start && cluster < r.end)
        .map(|r| &r.style)
}

fn utf16_offset_to_utf8(s: &str, u16_offset: usize) -> usize {
    let mut u16_pos = 0_usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_pos >= u16_offset {
            return byte_idx;
        }
        u16_pos += ch.len_utf16();
    }
    s.len()
}
