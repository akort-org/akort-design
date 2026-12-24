use std::collections::{BTreeMap, BTreeSet, HashMap};

use tiny_skia::Path;

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, BlendMode, CapabilityDiagnostic, ColorRgba, FontFaceData, GradientStop,
    ImageScaleMode, NodeId, NodeRecord, OccurrenceId, Paint, PaintKind, PatternPaint,
    PreparedRenderData, PreservedFigData, ResolvedView, Transform2D, UnknownPaintRaw, WireGuid,
};
use crate::kiwi::{
    KiwiSchema, WireStoreReader, decode_binary_schema_with_limits, try_default_fig_schema,
};
use crate::layout::{build_local_transform2d, compose_transform2d};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};
use crate::raster::geometry::{
    DecodedGlyphBlob, build_node_path_checked, build_vector_path_checked, decode_glyph_blob_path,
    resized_radius_problem,
};
use crate::raster::paint::undrawn::paint_approximation;
use crate::raster::transforms::{derive_local_origin_2d, transform2d_to_skia};
use crate::traits::{IconResolver, TextShaper};

use super::{
    DisplayList, DisplayListBuilder, PackedGradientStop, PathData, PathId, PathVerb, ResolvedPaint,
    StopRange,
};

pub(crate) struct RecordInputs<'a> {
    pub(crate) doc: &'a AkDesignDocument,
    pub(crate) resolved: &'a ResolvedView,
    pub(crate) shaper: &'a dyn TextShaper,
    pub(crate) icons: &'a dyn IconResolver,
    pub(crate) prepared: Option<&'a PreparedRenderData>,
    pub(crate) cosmic_shaper: Option<&'a crate::text_icons::CosmicTextShaper>,
    pub(crate) limits: DesignLimits,
    pub(crate) budget: RequestMemoryBudget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CachedGlyphBlob {
    Path(PathId),
    Empty,
    Invalid,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ResolvedPaintCmd {
    pub(crate) paint: ResolvedPaint,
    pub(crate) blend_mode: BlendMode,
    pub(crate) opacity: f32,
}

/// The colour of a gradient whose stops are all the same: Figma draws it flat, without dither.
pub(super) fn constant_color(stops: impl IntoIterator<Item = ColorRgba>) -> Option<ColorRgba> {
    let mut stops = stops.into_iter();
    let first = stops.next()?;
    stops.all(|color| color == first).then_some(first)
}

enum WireSchemaHolder {
    Static(&'static KiwiSchema),
    Owned {
        schema: KiwiSchema,
        _reservation: MemoryReservation,
    },
}

impl WireSchemaHolder {
    fn as_schema(&self) -> &KiwiSchema {
        match self {
            Self::Static(schema) => schema,
            Self::Owned { schema, .. } => schema,
        }
    }
}

/// Moves what the view stored in page space to the scene that is being recorded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SceneRemap {
    to_tile: Transform2D,
    to_stored: Transform2D,
}

impl SceneRemap {
    /// `None` when either transform has no inverse.
    pub(crate) fn between(stored: Transform2D, tile: Transform2D) -> Option<Self> {
        Some(Self {
            to_tile: compose_transform2d(tile, inverse(stored)?),
            to_stored: compose_transform2d(stored, inverse(tile)?),
        })
    }

    /// The scene whose origin lies at `[x, y]` on the page.
    fn with_origin([x, y]: [f32; 2]) -> Self {
        let translation = |m02, m12| Transform2D {
            m02,
            m12,
            ..Transform2D::identity()
        };
        Self {
            to_tile: translation(-x, -y),
            to_stored: translation(x, y),
        }
    }
}

fn inverse(transform: Transform2D) -> Option<Transform2D> {
    let inv = transform2d_to_skia(transform).invert()?;
    Some(Transform2D {
        m00: inv.sx,
        m01: inv.kx,
        m02: inv.tx,
        m10: inv.ky,
        m11: inv.sy,
        m12: inv.ty,
    })
}

pub(crate) struct RecordContext<'a> {
    pub(crate) doc: &'a AkDesignDocument,
    pub(crate) resolved: &'a ResolvedView,
    pub(crate) shaper: &'a dyn TextShaper,
    pub(crate) icons: &'a dyn IconResolver,
    pub(crate) prepared: Option<&'a PreparedRenderData>,
    pub(crate) cosmic_shaper: Option<&'a crate::text_icons::CosmicTextShaper>,
    pub(crate) limits: DesignLimits,
    pub(crate) budget: RequestMemoryBudget,
    pub(crate) builder: DisplayListBuilder,
    /// The sources of the patterns being recorded, outermost first.
    pub(super) pattern_sources: Vec<NodeId>,
    /// That of the page, or of the tile being recorded if its source lies on a resolved page.
    pub(super) scene_remap: Option<SceneRemap>,
    /// Set when the origin of the scene is not that of the page.
    pub(super) page_remap: Option<SceneRemap>,
    nodes_by_guid: BTreeMap<WireGuid, Option<NodeId>>,
    wire_schema: Option<WireSchemaHolder>,
    wire_reader: Option<WireStoreReader>,
    lazy_invalidated_nodes: Option<BTreeSet<NodeId>>,
    retained_fonts: BTreeMap<String, (FontFaceData, MemoryReservation)>,
    prepared_font_reservations: BTreeMap<String, MemoryReservation>,
    glyph_blob_index_cache: HashMap<u32, CachedGlyphBlob>,
    glyph_path_hash_cache: HashMap<u64, Vec<PathId>>,
}

impl<'a> RecordContext<'a> {
    pub(crate) fn new(
        inputs: RecordInputs<'a>,
        crop_bounds: [f32; 4],
        background: Option<ColorRgba>,
    ) -> DesignResult<Self> {
        let builder = DisplayListBuilder::new(crop_bounds, background, inputs.budget.clone())?;
        let mut ctx = Self {
            doc: inputs.doc,
            resolved: inputs.resolved,
            shaper: inputs.shaper,
            icons: inputs.icons,
            prepared: inputs.prepared,
            cosmic_shaper: inputs.cosmic_shaper,
            limits: inputs.limits,
            budget: inputs.budget,
            builder,
            pattern_sources: Vec::new(),
            scene_remap: None,
            page_remap: None,
            nodes_by_guid: BTreeMap::new(),
            wire_schema: None,
            wire_reader: None,
            lazy_invalidated_nodes: None,
            retained_fonts: BTreeMap::new(),
            prepared_font_reservations: BTreeMap::new(),
            glyph_blob_index_cache: HashMap::new(),
            glyph_path_hash_cache: HashMap::new(),
        };
        ctx.extend_diagnostics_dedup(&inputs.resolved.diagnostics, None)?;
        Ok(ctx)
    }

    /// What this context was made from, for a second list of the same document.
    pub(super) fn inputs(&self) -> RecordInputs<'a> {
        RecordInputs {
            doc: self.doc,
            resolved: self.resolved,
            shaper: self.shaper,
            icons: self.icons,
            prepared: self.prepared,
            cosmic_shaper: self.cosmic_shaper,
            limits: self.limits,
            budget: self.budget.clone(),
        }
    }

    /// Records relative to `origin` on the page; the caller moves the root and the crop along.
    pub(super) fn set_scene_origin(&mut self, origin: [f32; 2]) {
        self.page_remap = (origin != [0.0; 2]).then(|| SceneRemap::with_origin(origin));
        self.scene_remap = self.page_remap;
    }

    /// Where `scene_ts` lies on the page, whose stored transforms and boxes are absolute.
    pub(super) fn to_page_space(&self, scene_ts: Transform2D) -> Transform2D {
        self.page_remap.map_or(scene_ts, |remap| {
            compose_transform2d(remap.to_stored, scene_ts)
        })
    }

    #[cfg(test)]
    pub(crate) fn finish(self) -> DisplayList {
        self.builder.finish()
    }

    pub(crate) fn finish_with_diagnostics(mut self) -> (DisplayList, Vec<CapabilityDiagnostic>) {
        self.builder.mark_direct_images();
        let dl = self.builder.finish();
        let diags = dl.diagnostics.clone();
        (dl, diags)
    }

    pub(crate) fn push_diagnostic_dedup(&mut self, diag: CapabilityDiagnostic) -> DesignResult<()> {
        self.builder.push_diagnostic_dedup(diag)
    }

    pub(crate) fn extend_diagnostics_dedup(
        &mut self,
        diags: &[CapabilityDiagnostic],
        fallback_node_id: Option<&str>,
    ) -> DesignResult<()> {
        for diag in diags {
            let mut cloned = diag.clone();
            if cloned.node_id.is_none() {
                cloned.node_id = fallback_node_id.map(str::to_owned);
            }
            self.push_diagnostic_dedup(cloned)?;
        }
        Ok(())
    }

    pub(crate) fn emit_diag(
        &mut self,
        code: &str,
        node_id: &str,
        message: String,
    ) -> DesignResult<()> {
        self.push_diagnostic_dedup(CapabilityDiagnostic {
            code: code.to_owned(),
            node_id: Some(node_id.to_owned()),
            message,
        })
    }

    pub(crate) fn build_vector_path_for_node(
        &mut self,
        commands: &[String],
        node_id: &str,
    ) -> DesignResult<Option<Path>> {
        let (path, truncated) = build_vector_path_checked(commands);
        if truncated {
            self.emit_diag(
                "InvalidVectorPathTruncated",
                node_id,
                "vector path command failed to parse and was truncated".to_owned(),
            )?;
        }
        Ok(path)
    }

    pub(crate) fn build_node_path_for_ctx(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
    ) -> DesignResult<Option<Path>> {
        let (path, truncated) = build_node_path_checked(node, w, h)?;
        if let Some(problem) = resized_radius_problem(node, w, h) {
            self.emit_diag("VectorRadiusIgnored", node.id.as_str(), problem)?;
        }
        if truncated {
            self.emit_diag(
                "InvalidVectorPathTruncated",
                node.id.as_str(),
                "vector path command failed to parse and was truncated".to_owned(),
            )?;
        }
        Ok(path)
    }

    pub(crate) fn push_skia_path(&mut self, path: &Path) -> DesignResult<PathId> {
        self.builder.push_tiny_skia_path(path)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_occurrence_scene_transform(
        &self,
        occ_id: &OccurrenceId,
        node: &NodeRecord,
        parent_world_ts: Transform2D,
        parent_origin: Option<(f32, f32)>,
        override_world_ts: Option<Transform2D>,
        abs_x: f32,
        abs_y: f32,
        w: f32,
        h: f32,
    ) -> Transform2D {
        if let Some(forced) = override_world_ts {
            return forced;
        }
        let to_scene = |transform| match self.scene_remap {
            Some(remap) => compose_transform2d(remap.to_tile, transform),
            None => transform,
        };
        if let Some(&stored) = self.resolved.world_transforms.get(occ_id) {
            return to_scene(stored);
        }
        // Layout boxes are absolute where the source lies, so the parent has to be there too.
        let parent_world_ts = match self.scene_remap {
            Some(remap) => compose_transform2d(remap.to_stored, parent_world_ts),
            None => parent_world_ts,
        };
        let has_layout_box = self.resolved.layout.contains_key(occ_id)
            || self
                .resolved
                .layout
                .contains_key(&OccurrenceId::new(node.id.as_str()))
            || node.source_id.as_ref().is_some_and(|src| {
                self.resolved
                    .layout
                    .contains_key(&OccurrenceId::from_source(src))
            });
        let (local_x, local_y) = derive_local_origin_2d(
            abs_x,
            abs_y,
            has_layout_box,
            Some(parent_world_ts),
            parent_origin,
        );
        to_scene(compose_transform2d(
            parent_world_ts,
            build_local_transform2d(local_x, local_y, w, h, node),
        ))
    }

    /// The node that a full record of `guid` became; `None` when the import left it out.
    pub(super) fn node_of_wire_guid(&mut self, guid: WireGuid) -> Option<NodeId> {
        let doc = self.doc;
        let find = || {
            let wire_ids = doc.preserved.as_deref().map(|p| &p.source_to_wire);
            let named = NodeId::new(guid.to_string());
            // A node without a semantic id is named after its GUID.
            if doc.nodes.contains_key(&named)
                && wire_ids
                    .and_then(|ids| ids.get(&named))
                    .is_none_or(|&wire| wire == guid)
            {
                return Some(named);
            }
            wire_ids?
                .iter()
                .find(|&(id, &wire)| wire == guid && doc.nodes.contains_key(id))
                .map(|(id, _)| id.clone())
        };
        self.nodes_by_guid.entry(guid).or_insert_with(find).clone()
    }

    /// `None` when the raw paint is empty.
    pub(super) fn decode_pattern(
        &mut self,
        raw: &UnknownPaintRaw,
    ) -> DesignResult<Option<PatternPaint>> {
        self.ensure_wire_schema()?;
        match &self.wire_schema {
            Some(schema) => PatternPaint::from_raw(schema.as_schema(), raw),
            None => Ok(None),
        }
    }

    pub(crate) fn preserved_invalidated_nodes(&mut self) -> &BTreeSet<NodeId> {
        if let Some(prepared) = self.prepared {
            return &prepared.invalidated_nodes;
        }
        let doc = self.doc;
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

    /// Loads the schema that encoded the raw records and paints of the document.
    fn ensure_wire_schema(&mut self) -> DesignResult<()> {
        if self.wire_schema.is_some() {
            return Ok(());
        }
        let blob = self.doc.preserved.as_deref().map(|p| &p.schema_blob);
        let schema = match blob.filter(|blob| !blob.is_empty()) {
            None => WireSchemaHolder::Static(try_default_fig_schema()?),
            Some(blob) => {
                let (schema, reservation) =
                    decode_binary_schema_with_limits(blob, &self.budget, &self.limits)?;
                WireSchemaHolder::Owned {
                    schema,
                    _reservation: reservation,
                }
            }
        };
        self.wire_schema = Some(schema);
        Ok(())
    }

    pub(crate) fn ensure_wire_reader(
        &mut self,
    ) -> DesignResult<Option<(&WireStoreReader, &KiwiSchema)>> {
        if self.wire_reader.is_none() {
            let Some(preserved) = self.doc.preserved.as_deref() else {
                return Ok(None);
            };
            if preserved.wire_store.is_empty() {
                return Ok(None);
            }
            self.ensure_wire_schema()?;
            if let Some(schema) = &self.wire_schema {
                self.wire_reader = Some(WireStoreReader::open_for_render(
                    schema.as_schema(),
                    &preserved.wire_store,
                    &self.budget,
                    &self.limits,
                )?);
            }
        }
        Ok(self.wire_reader())
    }

    pub(crate) fn wire_reader(&self) -> Option<(&WireStoreReader, &KiwiSchema)> {
        let schema = self.wire_schema.as_ref()?.as_schema();
        self.wire_reader.as_ref().map(|reader| (reader, schema))
    }

    pub(crate) fn ensure_font_retained(&mut self, face_id: &str) -> DesignResult<bool> {
        if self.retained_fonts.contains_key(face_id) {
            return Ok(true);
        }
        if let Some(cs) = self.cosmic_shaper {
            let Some((face, res)) = cs.font_face_with_budget(face_id, &self.budget)? else {
                return Ok(false);
            };
            self.retained_fonts.insert(face_id.to_owned(), (face, res));
            return Ok(true);
        }
        let Some(face) = self.shaper.font_face(face_id) else {
            return Ok(false);
        };
        let res = self.budget.try_reserve(face.bytes.len())?;
        self.retained_fonts.insert(face_id.to_owned(), (face, res));
        Ok(true)
    }

    pub(crate) fn retained_font(&self, face_id: &str) -> Option<&FontFaceData> {
        self.retained_fonts.get(face_id).map(|(face, _)| face)
    }

    pub(crate) fn reserve_prepared_font_if_needed(
        &mut self,
        face_id: &str,
        bytes_len: usize,
    ) -> DesignResult<()> {
        if self.prepared.is_some_and(|p| p.budget_guard.is_empty())
            && !self.prepared_font_reservations.contains_key(face_id)
        {
            let res = self.budget.try_reserve(bytes_len)?;
            self.prepared_font_reservations
                .insert(face_id.to_owned(), res);
        }
        Ok(())
    }

    pub(crate) fn get_or_retain_font_face(
        &mut self,
        face_id: &str,
    ) -> DesignResult<Option<&FontFaceData>> {
        if let Some(prepared) = self.prepared
            && let Some(prepared_face) = prepared.font_faces.get(face_id)
        {
            if prepared.budget_guard.is_empty() {
                self.reserve_prepared_font_if_needed(face_id, prepared_face.bytes.len())?;
            }
            return Ok(Some(prepared_face));
        }
        if !self.ensure_font_retained(face_id)? {
            return Ok(None);
        }
        Ok(self.retained_font(face_id))
    }

    pub(crate) fn decode_and_cache_glyph_blob(
        &mut self,
        preserved: &PreservedFigData,
        blob_idx: u32,
    ) -> DesignResult<CachedGlyphBlob> {
        if let Some(&cached) = self.glyph_blob_index_cache.get(&blob_idx) {
            return Ok(cached);
        }
        let _ = self.ensure_wire_reader()?;
        let decoded = {
            let reader_opt = self.wire_reader.as_ref();
            match crate::kiwi::convert::resolve_preserved_blob_payload(
                reader_opt,
                preserved,
                blob_idx,
                &self.budget,
            )? {
                Some((raw_bytes, _blob_res)) => decode_glyph_blob_path(raw_bytes.as_ref()),
                None => DecodedGlyphBlob::Invalid,
            }
        };
        let cached = match decoded {
            DecodedGlyphBlob::Path(skia_path) => CachedGlyphBlob::Path(
                self.dedup_or_push_glyph_path(PathData::from_tiny_skia_path(&skia_path))?,
            ),
            DecodedGlyphBlob::Empty => CachedGlyphBlob::Empty,
            DecodedGlyphBlob::Invalid => CachedGlyphBlob::Invalid,
        };
        self.glyph_blob_index_cache.insert(blob_idx, cached);
        Ok(cached)
    }

    pub(crate) fn dedup_or_push_glyph_path(&mut self, path_data: PathData) -> DesignResult<PathId> {
        let hash = hash_path_data_fnv1a(&path_data);
        if let Some(candidates) = self.glyph_path_hash_cache.get(&hash) {
            for &pid in candidates {
                if self.builder.path(pid) == Some(&path_data) {
                    return Ok(pid);
                }
            }
        }
        let pid = self.builder.push_path(path_data)?;
        self.glyph_path_hash_cache
            .entry(hash)
            .or_default()
            .push(pid);
        Ok(pid)
    }

    fn push_gradient_stops(&mut self, stops: &[GradientStop]) -> DesignResult<Option<StopRange>> {
        if stops.is_empty() {
            return Ok(None);
        }
        let packed = stops
            .iter()
            .map(|s| PackedGradientStop {
                position: s.position,
                color: s.color,
            })
            .collect();
        self.builder.push_stops(packed).map(Some)
    }

    pub(crate) fn resolve_paint(
        &mut self,
        paint: &Paint,
        node_id: &str,
    ) -> DesignResult<Option<ResolvedPaintCmd>> {
        if !paint.visible || paint.opacity.is_nan() || paint.opacity <= 0.0 {
            return Ok(None);
        }
        if let Some(missing) = paint_approximation(paint, node_id) {
            self.push_diagnostic_dedup(missing)?;
        }
        let opacity = paint.opacity.clamp(0.0, 1.0);
        let resolved_paint = match &paint.kind {
            PaintKind::Solid { color, .. } => ResolvedPaint::Solid(*color),
            PaintKind::GradientLinear {
                stops, transform, ..
            }
            | PaintKind::GradientRadial {
                stops, transform, ..
            }
            | PaintKind::GradientAngular {
                stops, transform, ..
            }
            | PaintKind::GradientDiamond {
                stops, transform, ..
            } => {
                let colors = stops.iter().map(|stop| stop.color);
                if let Some(color) = constant_color(colors) {
                    return Ok(Some(ResolvedPaintCmd {
                        paint: ResolvedPaint::Solid(color),
                        blend_mode: paint.blend_mode,
                        opacity,
                    }));
                }
                let Some(range) = self.push_gradient_stops(stops)? else {
                    return Ok(None);
                };
                match paint.kind {
                    PaintKind::GradientLinear { .. } => ResolvedPaint::LinearGradient {
                        stops: range,
                        transform: *transform,
                    },
                    PaintKind::GradientRadial { .. } => ResolvedPaint::RadialGradient {
                        stops: range,
                        transform: *transform,
                    },
                    PaintKind::GradientAngular { .. } => ResolvedPaint::AngularGradient {
                        stops: range,
                        transform: *transform,
                    },
                    _ => ResolvedPaint::DiamondGradient {
                        stops: range,
                        transform: *transform,
                    },
                }
            }
            PaintKind::Image {
                asset_hash,
                scale_mode,
                image_transform,
                scaling_factor,
                filters,
                ..
            } => ResolvedPaint::Image {
                asset_hash: asset_hash.clone(),
                node_id: node_id.to_owned(),
                scale_mode: *scale_mode,
                image_transform: *image_transform,
                scaling_factor: *scaling_factor,
                filters: *filters,
                is_video_poster: false,
                is_direct: false,
            },
            PaintKind::Video {
                poster_hash: Some(hash),
                ..
            } => ResolvedPaint::Image {
                asset_hash: hash.clone(),
                node_id: node_id.to_owned(),
                scale_mode: ImageScaleMode::Fill,
                image_transform: None,
                scaling_factor: 1.0,
                filters: None,
                is_video_poster: true,
                is_direct: false,
            },
            PaintKind::Video {
                poster_hash: None, ..
            }
            | PaintKind::Pattern { .. }
            | PaintKind::Custom { .. } => {
                self.emit_unsupported_paint_diagnostic(paint, node_id, false)?;
                return Ok(None);
            }
        };
        Ok(Some(ResolvedPaintCmd {
            paint: resolved_paint,
            blend_mode: paint.blend_mode,
            opacity,
        }))
    }

    pub(crate) fn emit_unsupported_paint_diagnostic(
        &mut self,
        paint: &Paint,
        node_id: &str,
        has_drawn_path: bool,
    ) -> DesignResult<()> {
        if !paint.visible || paint.opacity.is_nan() || paint.opacity <= 0.0 {
            return Ok(());
        }
        let message = match &paint.kind {
            PaintKind::Pattern { .. } => {
                "pattern paint is unsupported during rasterization".to_owned()
            }
            PaintKind::Video { .. } if has_drawn_path => {
                "video paint rendered via static poster fallback".to_owned()
            }
            PaintKind::Video { .. } => "video paint has no decodable poster; skipped".to_owned(),
            PaintKind::Custom { kind, .. } => {
                format!("custom paint `{kind}` is unsupported during rasterization")
            }
            _ => return Ok(()),
        };
        self.push_diagnostic_dedup(CapabilityDiagnostic {
            code: "UnsupportedPaintDiagnostic".to_owned(),
            node_id: Some(node_id.to_owned()),
            message,
        })
    }

    pub(crate) fn collect_node_paint_diagnostics(
        &mut self,
        node: &NodeRecord,
        include_fills: bool,
        include_strokes: bool,
    ) -> DesignResult<()> {
        if include_fills {
            for fill in &node.fills {
                self.emit_unsupported_paint_diagnostic(fill, node.id.as_str(), false)?;
            }
        }
        if include_strokes {
            for stroke in &node.strokes {
                self.emit_unsupported_paint_diagnostic(&stroke.paint, node.id.as_str(), false)?;
            }
        }
        Ok(())
    }
}

fn hash_path_data_fnv1a(path: &PathData) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, b: u8| {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    for verb in &path.verbs {
        let tag = match verb {
            PathVerb::MoveTo => 0_u8,
            PathVerb::LineTo => 1_u8,
            PathVerb::QuadTo => 2_u8,
            PathVerb::CubicTo => 3_u8,
            PathVerb::Close => 4_u8,
        };
        mix(&mut h, tag);
    }
    mix(&mut h, 0xff);
    for &[x, y] in &path.points {
        for b in x
            .to_bits()
            .to_le_bytes()
            .into_iter()
            .chain(y.to_bits().to_le_bytes())
        {
            mix(&mut h, b);
        }
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{ImageFilters, ShapedText, TextData, TextMetrics};
    use crate::raster::display_list::Placement;

    struct NoopServices;
    impl TextShaper for NoopServices {
        fn measure_text(
            &self,
            _: &TextData,
            _: Option<f32>,
            _: Option<f32>,
        ) -> DesignResult<TextMetrics> {
            Ok(TextMetrics::default())
        }
        fn shape_text(
            &self,
            _: &TextData,
            _: Option<f32>,
            _: Option<f32>,
        ) -> DesignResult<ShapedText> {
            Ok(ShapedText::default())
        }
        fn font_face(&self, _: &str) -> Option<FontFaceData> {
            None
        }
        fn available_fonts(&self) -> Vec<String> {
            Vec::new()
        }
    }
    impl IconResolver for NoopServices {
        fn resolve_svg(&self, _: &str) -> Option<&'static str> {
            None
        }
        fn list_icons(&self) -> Vec<&'static str> {
            Vec::new()
        }
    }

    fn make_ctx<'a>(
        doc: &'a AkDesignDocument,
        resolved: &'a ResolvedView,
        svc: &'a NoopServices,
    ) -> RecordContext<'a> {
        let inputs = RecordInputs {
            doc,
            resolved,
            shaper: svc,
            icons: svc,
            prepared: None,
            cosmic_shaper: None,
            limits: DesignLimits::default(),
            budget: RequestMemoryBudget::new(1024 * 1024),
        };
        RecordContext::new(inputs, [0.0, 0.0, 100.0, 100.0], None).unwrap()
    }

    fn mk_paint(kind: PaintKind, opacity: f32, blend_mode: BlendMode) -> Paint {
        Paint {
            visible: true,
            opacity,
            blend_mode,
            kind,
        }
    }

    fn stop(position: f32, color: ColorRgba) -> GradientStop {
        GradientStop {
            position,
            color,
            token_ref: None,
        }
    }

    #[test]
    fn resolve_paint_handles_all_variants_and_diagnostics() {
        let (doc, resolved, svc) = (
            AkDesignDocument::default(),
            ResolvedView::default(),
            NoopServices,
        );
        let mut ctx = make_ctx(&doc, &resolved, &svc);

        let solid = mk_paint(
            PaintKind::Solid {
                color: ColorRgba::new(0.2, 0.4, 0.6, 1.0),
                token_ref: None,
            },
            1.5,
            BlendMode::Multiply,
        );
        let solid_cmd = ctx.resolve_paint(&solid, "n1").unwrap().unwrap();
        assert_eq!(
            (solid_cmd.opacity, solid_cmd.blend_mode),
            (1.0, BlendMode::Multiply)
        );
        assert_eq!(
            solid_cmd.paint,
            ResolvedPaint::Solid(ColorRgba::new(0.2, 0.4, 0.6, 1.0))
        );

        let empty_grad = mk_paint(
            PaintKind::GradientLinear {
                stops: Vec::new(),
                transform: Transform2D::identity(),
                interpolation: Default::default(),
            },
            1.0,
            BlendMode::Normal,
        );
        assert!(ctx.resolve_paint(&empty_grad, "n1").unwrap().is_none());

        let grad = mk_paint(
            PaintKind::GradientRadial {
                stops: vec![
                    stop(1.4, ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
                    stop(-0.2, ColorRgba::new(0.0, 1.0, 0.0, 1.0)),
                    stop(0.5, ColorRgba::new(0.0, 0.0, 1.0, 1.0)),
                ],
                transform: Transform2D::identity(),
                interpolation: Default::default(),
            },
            0.75,
            BlendMode::Normal,
        );
        let ResolvedPaint::RadialGradient { stops: range, .. } =
            ctx.resolve_paint(&grad, "n2").unwrap().unwrap().paint
        else {
            panic!("expected RadialGradient");
        };

        let img = mk_paint(
            PaintKind::Image {
                asset_hash: "img-hash".to_owned(),
                scale_mode: ImageScaleMode::Crop,
                image_transform: Some(Transform2D::identity()),
                scaling_factor: 2.0,
                filters: Some(ImageFilters::default()),
                rotation: 0.0,
            },
            0.8,
            BlendMode::Screen,
        );
        assert_eq!(
            ctx.resolve_paint(&img, "n3").unwrap().unwrap().paint,
            ResolvedPaint::Image {
                asset_hash: "img-hash".to_owned(),
                node_id: "n3".to_owned(),
                scale_mode: ImageScaleMode::Crop,
                image_transform: Some(Transform2D::identity()),
                scaling_factor: 2.0,
                filters: Some(ImageFilters::default()),
                is_video_poster: false,
                is_direct: false,
            }
        );

        let video_poster = mk_paint(
            PaintKind::Video {
                video_hash: "vid".to_owned(),
                poster_hash: Some("poster-1".to_owned()),
            },
            0.5,
            BlendMode::Normal,
        );
        assert_eq!(
            ctx.resolve_paint(&video_poster, "n4")
                .unwrap()
                .unwrap()
                .paint,
            ResolvedPaint::Image {
                asset_hash: "poster-1".to_owned(),
                node_id: "n4".to_owned(),
                scale_mode: ImageScaleMode::Fill,
                image_transform: None,
                scaling_factor: 1.0,
                filters: None,
                is_video_poster: true,
                is_direct: false,
            }
        );

        let no_poster = mk_paint(
            PaintKind::Video {
                video_hash: "vid".to_owned(),
                poster_hash: None,
            },
            1.0,
            BlendMode::Normal,
        );
        let pattern = mk_paint(
            PaintKind::Pattern {
                raw: UnknownPaintRaw::default(),
            },
            1.0,
            BlendMode::Normal,
        );
        let custom = mk_paint(
            PaintKind::Custom {
                kind: "SHADER_X".to_owned(),
                raw: UnknownPaintRaw::default(),
            },
            1.0,
            BlendMode::Normal,
        );
        assert!(ctx.resolve_paint(&no_poster, "n5").unwrap().is_none());
        assert!(ctx.resolve_paint(&pattern, "n6").unwrap().is_none());
        assert!(ctx.resolve_paint(&custom, "n7").unwrap().is_none());

        let (dl, diags) = ctx.finish_with_diagnostics();
        let positions: Vec<f32> = dl.stops(range).iter().map(|s| s.position).collect();
        assert_eq!(positions, vec![0.0, 0.5, 1.0]);
        assert_eq!(diags.len(), 3);
        assert_eq!(
            diags[0].message,
            "video paint has no decodable poster; skipped"
        );
        assert_eq!(
            diags[1].message,
            "pattern paint is unsupported during rasterization"
        );
        assert_eq!(
            diags[2].message,
            "custom paint `SHADER_X` is unsupported during rasterization"
        );
    }

    #[test]
    fn dedup_or_push_glyph_path_reuses_identical_paths() {
        let (doc, resolved, svc) = (
            AkDesignDocument::default(),
            ResolvedView::default(),
            NoopServices,
        );
        let mut ctx = make_ctx(&doc, &resolved, &svc);
        let path_a = PathData {
            verbs: vec![PathVerb::MoveTo, PathVerb::LineTo, PathVerb::Close],
            points: vec![[0.0, 0.0], [10.0, 5.0]],
            bounds: [0.0, 0.0, 10.0, 5.0],
            placement: Placement::Grid,
        };
        let path_b = PathData {
            verbs: vec![PathVerb::MoveTo, PathVerb::LineTo, PathVerb::Close],
            points: vec![[0.0, 0.0], [12.0, 5.0]],
            bounds: [0.0, 0.0, 12.0, 5.0],
            placement: Placement::Grid,
        };
        let id1 = ctx.dedup_or_push_glyph_path(path_a.clone()).unwrap();
        let id2 = ctx.dedup_or_push_glyph_path(path_a).unwrap();
        let id3 = ctx.dedup_or_push_glyph_path(path_b).unwrap();
        assert_eq!(id1, id2);
        assert_ne!(id1, id3);
        assert_eq!(ctx.finish().paths.len(), 2);
    }
}
