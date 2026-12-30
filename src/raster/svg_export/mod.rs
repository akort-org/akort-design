mod defs;
mod effects;
mod masks;
mod nodes;
mod paints;
mod paths;
mod strokes;
mod text;
mod xml_util;

pub(crate) use xml_util::fmt_f32;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{Cursor, Read as _};

use base64::Engine as _;
use image::ImageReader;

use crate::error::{DesignError, DesignResult};
use crate::fs_section::design_from_io;
use crate::ir::{
    AkDesignDocument, BlendMode, CapabilityDiagnostic, DiagnosticList, EffectKind, GradientStop,
    ImageFilters, NodeId, NodeRecord, OccurrenceId, ResolvedView, Transform2D, exotic_effect_name,
};
use crate::layout::{ResolvedOccurrence, resolve_root_occurrence};
use crate::limits::MemoryReservation;
use crate::raster::surface::ceil_surface_edge;
use crate::raster::{RequestMemoryBudget, compute_page_crop_bounds, resolve_standalone_target};
use crate::traits::{AssetLookup, IconResolver, TextShaper};
use crate::variables::resolve::page_background;

use xml_util::{
    BudgetedStringBuf, assemble_svg_document, blend_mode_to_css, color_hex_rgb, detect_image_mime,
    emit_gradient_stops, format_svg_transform2d, grad_to_node_matrix, image_filters_are_identity,
    write_indent, write_tag,
};

type BudgetedAsset<'a> = (Cow<'a, [u8]>, Option<MemoryReservation>);
type BooleanMaskResult = (String, (f32, f32, f32, f32));
type BooleanOperand<'a> = (
    ResolvedOccurrence<'a>,
    (f32, f32),
    Transform2D,
    Option<String>,
    f32,
    f32,
);

/// Serialized SVG markup, capability diagnostics, and memory reservation returned by [`export_svg_with_budget`].
#[derive(Debug, Clone, PartialEq)]
pub struct SvgExportOutput {
    /// Complete standalone `<svg>` document string.
    pub svg: String,
    /// Deduplicated diagnostics for unsupported or approximated effects, blend modes, or missing assets.
    pub diagnostics: Vec<CapabilityDiagnostic>,
    /// RAII reservation tracking `svg` bytes against the request memory budget.
    pub budget_guard: crate::limits::ReservationHandle,
}

#[derive(Clone)]
struct EmbeddedImageRef {
    def_id: String,
    dims: Option<(u32, u32)>,
}

struct ResolvedNodeTransforms {
    world_ts: Transform2D,
    local_ts: Transform2D,
    svg_transform: Option<String>,
}

enum BooleanRenderSource {
    Mask {
        final_mask: String,
        bounds: (f32, f32, f32, f32),
        /// What its strokes follow, `None` around nothing, or why it was not found.
        outline: Result<Option<tiny_skia::Path>, &'static str>,
    },
    Vector {
        path_d: String,
        bounds: (f32, f32, f32, f32),
    },
}

impl BooleanRenderSource {
    fn bounds(&self) -> (f32, f32, f32, f32) {
        match self {
            Self::Mask { bounds, .. } | Self::Vector { bounds, .. } => *bounds,
        }
    }
}

struct EmptyAssets;

impl AssetLookup for EmptyAssets {
    fn get_asset(&self, _hash: &str) -> Option<&[u8]> {
        None
    }
}

/// Borrows in-memory bytes, else reads the whole stream charged to `budget`; only an unknown hash is `None`.
fn read_asset_budgeted<'a>(
    assets: &'a dyn AssetLookup,
    hash: &str,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<BudgetedAsset<'a>>> {
    if let Some(bytes) = assets.get_asset(hash) {
        return Ok(Some((Cow::Borrowed(bytes), None)));
    }
    let Some(stream) = assets.open_asset(hash)? else {
        return Ok(None);
    };
    let limit_error = || DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: stream.byte_len,
        max: budget.limit_bytes() as u64,
    };
    let expected = usize::try_from(stream.byte_len).map_err(|_| limit_error())?;
    let mut reservation = budget.try_reserve(expected)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(expected)
        .map_err(|_| limit_error())?;
    // The extra byte drives the reader to EOF, where streamed sources verify their checksum.
    stream
        .reader
        .take(stream.byte_len.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(design_from_io)?;
    if bytes.len() != expected {
        return Err(DesignError::Codec(format!(
            "image asset `{hash}` does not match its declared length of {expected} bytes"
        )));
    }
    reservation.resize(bytes.capacity())?;
    Ok(Some((Cow::Owned(bytes), Some(reservation))))
}

/// Exports a page or standalone node in `doc` to an `<svg>` string without embedded raster assets, using default [`RequestMemoryBudget`].
///
/// # Errors
/// Returns [`DesignError::NotFound`] if `node_id` does not match any page or node, or [`DesignError::LimitExceeded`] if the memory budget is exhausted.
pub fn export_svg(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    resolved: &ResolvedView,
    shaper: &dyn TextShaper,
    icons: &dyn IconResolver,
) -> DesignResult<String> {
    let empty_assets = EmptyAssets;
    export_svg_with_assets(doc, node_id, resolved, &empty_assets, shaper, icons)
}

/// Exports a page or standalone node to an `<svg>` string, embedding raster fills from `assets` as base64 data URIs under default [`RequestMemoryBudget`].
///
/// # Errors
/// Returns [`DesignError::NotFound`] if `node_id` is absent, [`DesignError::Codec`] if a streamed asset's byte length is inconsistent, [`DesignError::LimitExceeded`], or [`DesignError::Io`].
pub fn export_svg_with_assets(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    resolved: &ResolvedView,
    assets: &dyn AssetLookup,
    shaper: &dyn TextShaper,
    icons: &dyn IconResolver,
) -> DesignResult<String> {
    let budget = RequestMemoryBudget::default();
    let out = export_svg_with_budget(doc, node_id, resolved, assets, shaper, icons, &budget)?;
    Ok(out.svg)
}

/// Exports a page or standalone node to [`SvgExportOutput`], charging embedded assets, `<defs>`, and output buffers to `budget`.
///
/// Effects not representable in SVG (such as `BackgroundBlur`, `GLASS`, `NOISE`, `GRAIN`) and
/// approximated blend modes (`LinearBurn`, `LinearDodge`) are recorded in `diagnostics`.
///
/// # Errors
/// Returns [`DesignError::NotFound`] if `node_id` is absent, [`DesignError::LimitExceeded`] if `budget` is exceeded, [`DesignError::Codec`], or [`DesignError::Io`].
pub fn export_svg_with_budget(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    resolved: &ResolvedView,
    assets: &dyn AssetLookup,
    shaper: &dyn TextShaper,
    icons: &dyn IconResolver,
    budget: &RequestMemoryBudget,
) -> DesignResult<SvgExportOutput> {
    let _span = crate::perf::span(crate::perf::Stage::SvgEmit);
    if let Some(page) = doc.pages.iter().find(|p| &p.id == node_id) {
        return export_page_svg(doc, page, resolved, assets, shaper, icons, budget);
    }

    let target = resolve_standalone_target(doc, resolved, node_id)
        .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;
    let (crop_x, crop_y, crop_w, crop_h) = target.crop_bounds;
    let width = ceil_surface_edge(crop_w) as f32;
    let height = ceil_surface_edge(crop_h) as f32;

    let mut ctx = SvgExportContext {
        doc,
        resolved,
        assets,
        shaper,
        icons,
        budget,
        defs: BudgetedStringBuf::new(budget)?,
        embedded_images: BTreeMap::new(),
        diagnostics: DiagnosticList::default(),
        next_id: 1,
    };
    ctx.extend_diagnostics_dedup(&resolved.diagnostics, None);
    let mut body = BudgetedStringBuf::new(budget)?;
    ctx.emit_occurrence(
        &target.occ.occ_id,
        &target.occ.source_id,
        target.parent_origin,
        None,
        (crop_x, crop_y),
        Some(target.root_world_ts),
        &mut body,
        1,
    )?;

    let diagnostics = ctx.diagnostics.into_vec();
    let (svg, res) = assemble_svg_document(width, height, ctx.defs, body, budget)?;
    crate::perf::count(
        crate::perf::Counter::PeakRequestBytes,
        budget.peak_bytes() as u64,
    );
    Ok(SvgExportOutput {
        svg,
        diagnostics,
        budget_guard: crate::limits::ReservationHandle::from_reservation(res),
    })
}

fn export_page_svg(
    doc: &AkDesignDocument,
    page: &crate::ir::PageMeta,
    resolved: &ResolvedView,
    assets: &dyn AssetLookup,
    shaper: &dyn TextShaper,
    icons: &dyn IconResolver,
    budget: &RequestMemoryBudget,
) -> DesignResult<SvgExportOutput> {
    let (crop_x, crop_y, raw_w, raw_h) = compute_page_crop_bounds(doc, resolved, page);
    let width = ceil_surface_edge(raw_w) as f32;
    let height = ceil_surface_edge(raw_h) as f32;

    let mut ctx = SvgExportContext {
        doc,
        resolved,
        assets,
        shaper,
        icons,
        budget,
        defs: BudgetedStringBuf::new(budget)?,
        embedded_images: BTreeMap::new(),
        diagnostics: DiagnosticList::default(),
        next_id: 1,
    };
    ctx.extend_diagnostics_dedup(&resolved.diagnostics, None);
    let mut body = BudgetedStringBuf::new(budget)?;
    if let Some(bg) = page_background(doc, &resolved.tokens, page)? {
        let mut attrs = BTreeMap::new();
        attrs.insert("fill", color_hex_rgb(bg));
        let alpha = bg.a.clamp(0.0, 1.0);
        if (alpha - 1.0).abs() > 1e-4 {
            attrs.insert("fill-opacity", fmt_f32(alpha));
        }
        attrs.insert("height", fmt_f32(height));
        attrs.insert("width", fmt_f32(width));
        attrs.insert("x", "0".to_owned());
        attrs.insert("y", "0".to_owned());
        write_indent(&mut body, 1)?;
        write_tag(&mut body, "rect", &attrs, true)?;
        body.push('\n')?;
    }

    let ordered: Vec<(OccurrenceId, NodeId)> = page
        .root_children
        .iter()
        .filter_map(|child_id| {
            resolve_root_occurrence(doc, resolved, child_id).map(|occ| (occ.occ_id, occ.source_id))
        })
        .collect();
    ctx.emit_children_with_masks(&ordered, None, None, (crop_x, crop_y), &mut body, 1)?;

    let diagnostics = ctx.diagnostics.into_vec();
    let (svg, res) = assemble_svg_document(width, height, ctx.defs, body, budget)?;
    crate::perf::count(
        crate::perf::Counter::PeakRequestBytes,
        budget.peak_bytes() as u64,
    );
    Ok(SvgExportOutput {
        svg,
        diagnostics,
        budget_guard: crate::limits::ReservationHandle::from_reservation(res),
    })
}

struct SvgExportContext<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    assets: &'a dyn AssetLookup,
    shaper: &'a dyn TextShaper,
    icons: &'a dyn IconResolver,
    budget: &'a RequestMemoryBudget,
    defs: BudgetedStringBuf<'a>,
    embedded_images: BTreeMap<String, EmbeddedImageRef>,
    diagnostics: DiagnosticList,
    next_id: usize,
}

impl<'a> SvgExportContext<'a> {
    pub(super) fn push_diagnostic_dedup(&mut self, diag: CapabilityDiagnostic) {
        self.diagnostics.push(diag);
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

    fn alloc_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_id);
        self.next_id += 1;
        id
    }

    fn blend_mode_to_css_with_diag(
        &mut self,
        mode: BlendMode,
        node_id: &NodeId,
    ) -> Option<&'static str> {
        match mode {
            BlendMode::LinearBurn => {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "SvgBlendModeApproximation".to_owned(),
                    node_id: Some(node_id.as_str().to_owned()),
                    message: "BlendMode::LinearBurn approximated as color-burn in SVG export"
                        .to_owned(),
                });
            }
            BlendMode::LinearDodge => {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "SvgBlendModeApproximation".to_owned(),
                    node_id: Some(node_id.as_str().to_owned()),
                    message: "BlendMode::LinearDodge approximated as color-dodge in SVG export"
                        .to_owned(),
                });
            }
            _ => {}
        }
        blend_mode_to_css(mode)
    }

    fn record_unsupported_effects(&mut self, node: &NodeRecord) {
        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            match &effect.kind {
                EffectKind::BackgroundBlur { .. } => {
                    self.diagnostics.push(CapabilityDiagnostic {
                        code: "SvgUnsupportedBackgroundBlur".to_owned(),
                        node_id: Some(node.id.as_str().to_owned()),
                        message:
                            "BackgroundBlur effect is not supported in SVG export and was skipped"
                                .to_owned(),
                    });
                }
                EffectKind::Exotic { kind, .. } if kind == "GLASS" => {
                    self.diagnostics.push(CapabilityDiagnostic {
                        code: "SvgUnsupportedGlass".to_owned(),
                        node_id: Some(node.id.as_str().to_owned()),
                        message: "GLASS effect (backdrop refraction, dispersion, specular light, and frost blur) cannot be represented in SVG export and was skipped".to_owned(),
                    });
                }
                EffectKind::Exotic { kind, .. }
                    if kind == "NOISE"
                        && crate::raster::exact::noise_field::noise_and_texture_enabled() =>
                {
                    self.diagnostics.push(CapabilityDiagnostic {
                        code: "SvgUnsupportedNoise".to_owned(),
                        node_id: Some(node.id.as_str().to_owned()),
                        message: "NOISE effect (3-octave Perlin noise overlay) cannot be represented in SVG export and was skipped".to_owned(),
                    });
                }
                EffectKind::Exotic { kind, .. }
                    if kind == "GRAIN"
                        && crate::raster::exact::noise_field::noise_and_texture_enabled() =>
                {
                    self.diagnostics.push(CapabilityDiagnostic {
                        code: "SvgUnsupportedTexture".to_owned(),
                        node_id: Some(node.id.as_str().to_owned()),
                        message: "TEXTURE (GRAIN) effect (3-octave Perlin displacement) cannot be represented in SVG export and was skipped".to_owned(),
                    });
                }
                EffectKind::Exotic { kind, raw } => {
                    self.diagnostics.push(CapabilityDiagnostic {
                        code: "UnsupportedEffectDiagnostic".to_owned(),
                        node_id: Some(node.id.as_str().to_owned()),
                        message: format!(
                            "unsupported {} skipped during SVG export",
                            exotic_effect_name(kind, raw)
                        ),
                    });
                }
                _ => {}
            }
        }
    }

    fn register_embedded_image(
        &mut self,
        asset_hash: &str,
        node_id: &str,
    ) -> DesignResult<Option<EmbeddedImageRef>> {
        if let Some(existing) = self.embedded_images.get(asset_hash) {
            return Ok(Some(existing.clone()));
        }
        let Some((bytes, bytes_res)) = read_asset_budgeted(self.assets, asset_hash, self.budget)?
        else {
            self.push_diagnostic_dedup(CapabilityDiagnostic {
                code: "MissingImageAsset".to_owned(),
                node_id: Some(node_id.to_owned()),
                message: format!("missing image asset `{asset_hash}` in asset store"),
            });
            return Ok(None);
        };
        let Some(mime) = detect_image_mime(&bytes) else {
            self.diagnostics.push(CapabilityDiagnostic {
                code: "UnsupportedImageFormat".to_owned(),
                node_id: Some(node_id.to_owned()),
                message: format!("unrecognized image format for asset `{asset_hash}`"),
            });
            return Ok(None);
        };
        let dims = match ImageReader::new(Cursor::new(&*bytes))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.into_dimensions().ok())
        {
            Some((iw, ih)) if iw == 0 || ih == 0 => {
                self.push_diagnostic_dedup(CapabilityDiagnostic {
                    code: "MissingImageAsset".to_owned(),
                    node_id: Some(node_id.to_owned()),
                    message: format!("image asset `{asset_hash}` has zero dimensions (0x0)"),
                });
                return Ok(None);
            }
            other => other,
        };

        let b64_len = bytes
            .len()
            .div_ceil(3)
            .checked_mul(4)
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.budget.limit_bytes() as u64,
            })?;
        let mut b64_res = self.budget.try_reserve(b64_len)?;
        let mut b64 = String::new();
        b64.reserve_exact(b64_len);
        if b64.capacity() != b64_res.bytes() {
            b64_res.resize(b64.capacity())?;
        }
        base64::engine::general_purpose::STANDARD.encode_string(&bytes, &mut b64);
        drop(bytes);
        drop(bytes_res);
        if b64.capacity() != b64_res.bytes() {
            b64_res.resize(b64.capacity())?;
        }

        let def_id = self.alloc_id("img-asset");
        self.defs.push_str("    <image")?;
        if let Some((_, ih)) = dims {
            self.defs.push_str(&format!(" height=\"{ih}\""))?;
        }
        self.defs.push_str(" href=\"data:")?;
        self.defs.push_str(mime)?;
        self.defs.push_str(";base64,")?;
        self.defs.push_str(&b64)?;
        self.defs.push_str("\" id=\"")?;
        self.defs.push_str(&def_id)?;
        self.defs.push_str("\" preserveAspectRatio=\"none\"")?;
        if let Some((iw, _)) = dims {
            self.defs.push_str(&format!(" width=\"{iw}\""))?;
        }
        self.defs.push_str(" x=\"0\" y=\"0\"/>\n")?;
        drop(b64);
        drop(b64_res);

        let info = EmbeddedImageRef { def_id, dims };
        self.embedded_images
            .insert(asset_hash.to_owned(), info.clone());
        Ok(Some(info))
    }

    fn register_image_filters_def(
        &mut self,
        filters: ImageFilters,
        node_id: &str,
    ) -> DesignResult<Option<String>> {
        let exposure_mul = 2.0_f32.powf(filters.exposure.clamp(-4.0, 4.0));
        let contrast_mul = (1.0 + filters.contrast.clamp(-1.0, 1.0)).max(0.0);
        let sat_mul = (1.0 + filters.saturation.clamp(-1.0, 1.0)).max(0.0);
        let temp = filters.temperature.clamp(-1.0, 1.0) * 0.15;
        let tint = filters.tint.clamp(-1.0, 1.0) * 0.15;
        let highlights = filters.highlights.clamp(-1.0, 1.0) * 0.25;
        let shadows = filters.shadows.clamp(-1.0, 1.0) * 0.25;

        let has_linear = (exposure_mul - 1.0).abs() > 1e-5
            || (contrast_mul - 1.0).abs() > 1e-5
            || (sat_mul - 1.0).abs() > 1e-5
            || temp.abs() > 1e-5
            || tint.abs() > 1e-5;
        let has_tone = highlights.abs() > 1e-5 || shadows.abs() > 1e-5;
        if !has_linear && !has_tone {
            return Ok(None);
        }

        let id = self.alloc_id("img-filter");
        let mut f_attrs = BTreeMap::new();
        f_attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        f_attrs.insert("height", "100%".to_owned());
        f_attrs.insert("id", id.clone());
        f_attrs.insert("width", "100%".to_owned());
        f_attrs.insert("x", "0%".to_owned());
        f_attrs.insert("y", "0%".to_owned());
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "filter", &f_attrs, false)?;
        self.defs.push('\n')?;

        let mut cur_in = "SourceGraphic".to_owned();
        if has_linear {
            let ec = exposure_mul * contrast_mul;
            let c_off = 0.5 * (1.0 - contrast_mul);
            let inv_s = 1.0 - sat_mul;
            let lr = 0.2126_f32;
            let lg = 0.7152_f32;
            let lb = 0.0722_f32;
            let matrix = [
                ec * (lr * inv_s + sat_mul),
                ec * (lg * inv_s),
                ec * (lb * inv_s),
                0.0,
                c_off + temp,
                ec * (lr * inv_s),
                ec * (lg * inv_s + sat_mul),
                ec * (lb * inv_s),
                0.0,
                c_off + tint,
                ec * (lr * inv_s),
                ec * (lg * inv_s),
                ec * (lb * inv_s + sat_mul),
                0.0,
                c_off - temp,
                0.0,
                0.0,
                0.0,
                1.0,
                0.0,
            ];
            let values = matrix
                .iter()
                .map(|v| fmt_f32(*v))
                .collect::<Vec<_>>()
                .join(" ");
            let mut cm_attrs = BTreeMap::new();
            cm_attrs.insert("in", cur_in);
            cm_attrs.insert("result", "cm".to_owned());
            cm_attrs.insert("type", "matrix".to_owned());
            cm_attrs.insert("values", values);
            self.defs.push_str("      ")?;
            write_tag(&mut self.defs, "feColorMatrix", &cm_attrs, true)?;
            self.defs.push('\n')?;
            cur_in = "cm".to_owned();
        }

        if has_tone {
            self.diagnostics.push(CapabilityDiagnostic {
                code: "SvgFilterApproximation".to_owned(),
                node_id: Some(node_id.to_owned()),
                message:
                    "image highlights/shadows filter approximated via per-channel SVG transfer curve"
                        .to_owned(),
            });
            const SAMPLES: usize = 17;
            let mut table = Vec::with_capacity(SAMPLES);
            for i in 0..SAMPLES {
                let t = i as f32 / (SAMPLES - 1) as f32;
                let adj = if t > 0.5 {
                    t + highlights * (t - 0.5) * 2.0
                } else {
                    t + shadows * (0.5 - t) * 2.0
                };
                table.push(fmt_f32(adj.clamp(0.0, 1.0)));
            }
            let table_str = table.join(" ");
            let mut ct_attrs = BTreeMap::new();
            ct_attrs.insert("in", cur_in);
            self.defs.push_str("      ")?;
            write_tag(&mut self.defs, "feComponentTransfer", &ct_attrs, false)?;
            self.defs.push('\n')?;
            for tag in ["feFuncR", "feFuncG", "feFuncB"] {
                let mut fn_attrs = BTreeMap::new();
                fn_attrs.insert("tableValues", table_str.clone());
                fn_attrs.insert("type", "table".to_owned());
                self.defs.push_str("        ")?;
                write_tag(&mut self.defs, tag, &fn_attrs, true)?;
                self.defs.push('\n')?;
            }
            self.defs.push_str("      </feComponentTransfer>\n")?;
        }

        self.defs.push_str("    </filter>\n")?;
        Ok(Some(id))
    }

    fn register_tile_image_pattern(
        &mut self,
        asset_hash: &str,
        scaling_factor: f32,
        filters: Option<ImageFilters>,
        w: f32,
        h: f32,
        node_id: &str,
    ) -> DesignResult<Option<String>> {
        let Some(img_ref) = self.register_embedded_image(asset_hash, node_id)? else {
            return Ok(None);
        };
        let sf = if scaling_factor.is_finite() && scaling_factor > 0.0 {
            scaling_factor
        } else {
            1.0
        };
        let (iw, ih) = img_ref
            .dims
            .unwrap_or((ceil_surface_edge(w), ceil_surface_edge(h)));
        let pat_w = (iw as f32 * sf).max(1.0);
        let pat_h = (ih as f32 * sf).max(1.0);
        let filter_id = match filters {
            Some(f) if !image_filters_are_identity(f) => {
                self.register_image_filters_def(f, node_id)?
            }
            _ => None,
        };

        let id = self.alloc_id("pat");
        let mut p_attrs = BTreeMap::new();
        p_attrs.insert("height", fmt_f32(pat_h));
        p_attrs.insert("id", id.clone());
        p_attrs.insert("patternUnits", "userSpaceOnUse".to_owned());
        p_attrs.insert("width", fmt_f32(pat_w));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "pattern", &p_attrs, false)?;
        self.defs.push('\n')?;

        let mut use_attrs = BTreeMap::new();
        if let Some(fid) = filter_id {
            use_attrs.insert("filter", format!("url(#{fid})"));
        }
        use_attrs.insert("href", format!("#{}", img_ref.def_id));
        let sx = pat_w / (iw.max(1) as f32);
        let sy = pat_h / (ih.max(1) as f32);
        if (sx - 1.0).abs() > 1e-4 || (sy - 1.0).abs() > 1e-4 {
            use_attrs.insert(
                "transform",
                format!("scale({} {})", fmt_f32(sx), fmt_f32(sy)),
            );
        }
        self.defs.push_str("      ")?;
        write_tag(&mut self.defs, "use", &use_attrs, true)?;
        self.defs.push('\n')?;
        self.defs.push_str("    </pattern>\n")?;
        Ok(Some(id))
    }

    fn register_linear_gradient(
        &mut self,
        stops: &[GradientStop],
        transform: Transform2D,
        opacity: f32,
        w: f32,
        h: f32,
    ) -> DesignResult<Option<String>> {
        if stops.is_empty() {
            return Ok(None);
        }
        let id = self.alloc_id("grad");
        let (a, b, c, d, e, f) = grad_to_node_matrix(transform, w.max(1e-4), h.max(1e-4));
        let grad_ts = Transform2D {
            m00: a,
            m01: c,
            m02: e,
            m10: b,
            m11: d,
            m12: f,
        };
        let mut attrs = BTreeMap::new();
        if let Some(ts_attr) = format_svg_transform2d(grad_ts) {
            attrs.insert("gradientTransform", ts_attr);
        }
        attrs.insert("gradientUnits", "userSpaceOnUse".to_owned());
        attrs.insert("id", id.clone());
        attrs.insert("x1", "0".to_owned());
        attrs.insert("x2", "1".to_owned());
        attrs.insert("y1", "0.5".to_owned());
        attrs.insert("y2", "0.5".to_owned());
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "linearGradient", &attrs, false)?;
        self.defs.push('\n')?;
        emit_gradient_stops(&mut self.defs, stops, opacity)?;
        self.defs.push_str("    </linearGradient>\n")?;
        Ok(Some(id))
    }

    fn register_radial_gradient(
        &mut self,
        stops: &[GradientStop],
        transform: Transform2D,
        opacity: f32,
        w: f32,
        h: f32,
    ) -> DesignResult<Option<String>> {
        if stops.is_empty() {
            return Ok(None);
        }
        let id = self.alloc_id("grad");
        let (a, b, c, d, e, f) = grad_to_node_matrix(transform, w.max(1e-4), h.max(1e-4));
        let grad_ts = Transform2D {
            m00: a,
            m01: c,
            m02: e,
            m10: b,
            m11: d,
            m12: f,
        };
        let mut attrs = BTreeMap::new();
        attrs.insert("cx", "0.5".to_owned());
        attrs.insert("cy", "0.5".to_owned());
        if let Some(ts_attr) = format_svg_transform2d(grad_ts) {
            attrs.insert("gradientTransform", ts_attr);
        }
        attrs.insert("gradientUnits", "userSpaceOnUse".to_owned());
        attrs.insert("id", id.clone());
        attrs.insert("r", "0.5".to_owned());
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "radialGradient", &attrs, false)?;
        self.defs.push('\n')?;
        emit_gradient_stops(&mut self.defs, stops, opacity)?;
        self.defs.push_str("    </radialGradient>\n")?;
        Ok(Some(id))
    }
}
