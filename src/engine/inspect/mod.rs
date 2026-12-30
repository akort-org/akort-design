//! What lies at a point of a rendered picture.

mod errors;
mod types;

pub use types::{
    InspectAncestor, InspectClip, InspectDepth, InspectHit, InspectPicture, InspectReport,
    InspectRequest, InstanceOrigin,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    CapabilityDiagnostic, NodeCrumb, NodeDetails, NodeKind, RgbaImage, extend_diagnostics_dedup,
};
use crate::limits::{MemoryReservation, RequestMemoryBudget, ReservationHandle};
use crate::raster::display_list::{
    ClipKind, ClipOwner, ClipScopeId, DisplayList, Isolated, MAX_FRAME_METADATA_BYTES,
    NodeProvenance, ProvenanceId,
};
use crate::raster::frame::{FrameHead, render_frame};
use crate::raster::hit::{HitGrid, HitResult, UnprovenPart, UnprovenReason, hits_at};
use crate::raster::{PngCompression, RasterOptions, encode_rgba_png_reported};

use super::DesignEngine;
use super::list_render::Drawn;
use super::profiling::record_list_cache_outcome;
use errors::{decode_error_to_design, entry_error_to_design, nodes_lost_to_design};

const MAX_ELEMENT_PICTURES: usize = 64;
const DIAG_ELEMENT_UNAVAILABLE: &str = "InspectElementUnavailable";
const DIAG_PICTURES_LIMITED: &str = "InspectPicturesLimited";
const DIAG_HIT_UNPROVEN: &str = "InspectHitUnproven";

impl DesignEngine {
    /// Inspects what lies at `(req.x, req.y)` of the rendered picture for `file` (or `node_id`).
    ///
    /// Renders the exact same picture as [`Self::render`], samples the straight RGBA pixel and
    /// cropped context image, runs 16-sample hit testing on the recorded display list, and renders
    /// isolated element pictures for up to 64 hits while keeping report PNGs charged in the budget.
    ///
    /// # Unproven hits
    /// A hit is unproven if the node's own shape, or a clip or mask around it, could not be checked
    /// exactly:
    /// - what it depends on takes a larger surface than the CPU draws, or more than the request
    ///   memory budget has left;
    /// - the mask reads the backdrop (background blur, glass) and lies inside a layer with a blur, a
    ///   progressive blur or a texture;
    /// - an inside or centered Boolean stroke or an inner shadow, there or in the source of the mask,
    ///   is so large that its shape depends on the edge of the picture.
    ///
    /// Such a part counts as covering the pixel, a node by its box or bounds, so no node is hidden
    /// because of it; everything else still decides exactly. Each such node or mask gets one
    /// `InspectHitUnproven` diagnostic that names it and the reason. `rgba` and `context` are always
    /// exact.
    ///
    /// # Errors
    /// Returns [`DesignError::InvalidParams`] if `(req.x, req.y)` is not finite or lies outside the
    /// picture, [`DesignError::LimitExceeded`] if the picture cannot be encoded by the display-list
    /// codec or its node table exceeds the metadata limit, or any error of [`Self::render`].
    pub fn inspect_at(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &InspectRequest,
    ) -> DesignResult<InspectReport> {
        self.profiled("inspect_at", || self.inspect_at_inner(file, node_id, req))
    }

    fn inspect_at_inner(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &InspectRequest,
    ) -> DesignResult<InspectReport> {
        // Step 1: draw the composite identically to `render`, retaining the encoded entry.
        let Drawn {
            result,
            entry,
            entry_error,
            assets,
            budget,
        } = self.draw(file, node_id, &req.render, None, true)?;
        record_list_cache_outcome(result.list_cache);

        // Step 2: sample `rgba`, cut and encode `context`, then release the composite picture and PNG.
        let crate::engine::RenderResult {
            artifact,
            output,
            list_cache,
        } = result;
        let crate::raster::RasterOutput {
            mut image,
            png_bytes: full_png_bytes,
            png_sha256: _,
            scale_applied,
            mut diagnostics,
            backend_used,
            budget_guard: full_png_guard,
        } = output;
        drop((full_png_bytes, full_png_guard));

        let picture_size = [image.width, image.height];
        let pixel = pixel_for_point(req.x, req.y, scale_applied, picture_size)?;
        let rgba = pixel_rgba(&image, pixel)?;
        let (ctx_origin, ctx_size) = context_rect(pixel, picture_size, req.pad_px);
        let (context, context_png_res) = crop_and_encode_picture(
            &mut image,
            ctx_origin,
            ctx_size,
            &budget,
            self.png_compression(),
            &mut diagnostics,
        )?;
        drop(image);
        let mut held_png_reservations = vec![context_png_res];

        // Step 3: decode a fresh display list with node table and details from the encoded entry.
        let entry = match entry {
            Some(entry) => entry,
            None => return Err(entry_error_to_design(entry_error)),
        };
        let frame_head = entry.head().frame;
        let halo_pad = entry.head().halo_pad;
        let outside = entry.head().outside.clone();
        let metadata = RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES);
        let list = entry
            .list_with_nodes(&budget, &metadata)
            .map_err(decode_error_to_design)?;
        drop(entry);

        if let Some(lost) = list.nodes_lost() {
            return Err(nodes_lost_to_design(lost));
        }
        if !list.nodes().is_empty() && list.node_details().len() != list.nodes().len() {
            return Err(DesignError::Internal(format!(
                "display list has {} provenance rows but {} detail records",
                list.nodes().len(),
                list.node_details().len()
            )));
        }

        // Step 4: hit test, asking for one more than requested so `has_more` is exact.
        let grid = HitGrid {
            pixel,
            size: picture_size,
            scale: scale_applied,
            rounding: req.render.rounding,
            look: req.render.look,
            halo_pad,
        };
        let (ask, cap) = match req.depth {
            InspectDepth::All => (list.nodes().len(), None),
            InspectDepth::Front(n) => (n.get().saturating_add(1), Some(n.get())),
        };
        let HitResult {
            hits: mut hit_ids,
            unproven,
            ..
        } = hits_at(&list, grid, ask, &assets, &budget)?;
        for (part, reason) in unproven {
            push_unproven_diag(&mut diagnostics, &list, part, reason);
        }
        let has_more = match cap {
            Some(want) if hit_ids.len() > want => {
                hit_ids.truncate(want);
                true
            }
            _ => false,
        };

        // Step 5: isolate and render up to 64 element pictures, releasing each canvas before the next.
        let element_head = FrameHead {
            size: frame_head.size,
            background: None,
        };
        let element_opts = RasterOptions {
            scale: req.render.scale,
            max_edge: req.render.max_edge,
            background: None,
            budget: budget.clone(),
            backend: req.render.backend,
            rounding: req.render.rounding,
            look: req.render.look,
            emoji: self.emoji_source(&req.render).clone(),
            font_dirs: self.config.font_dirs.clone(),
        };
        let mut hits = Vec::with_capacity(hit_ids.len());
        let mut pictures_attempted = 0usize;

        for pid in hit_ids {
            let idx = usize::try_from(pid.0).map_err(|_| {
                DesignError::Internal(format!("provenance id {} does not fit usize", pid.0))
            })?;
            let row = list.nodes().get(idx).ok_or_else(|| {
                DesignError::Internal(format!("display list has no provenance row {}", pid.0))
            })?;
            let details = list.node_details().get(idx).ok_or_else(|| {
                DesignError::Internal(format!("display list has no node details row {}", pid.0))
            })?;

            let element = if pictures_attempted >= MAX_ELEMENT_PICTURES {
                push_limited_diag(
                    &mut diagnostics,
                    row,
                    &format!("exceeded {MAX_ELEMENT_PICTURES} element pictures"),
                );
                None
            } else {
                match list.isolate(pid, &budget) {
                    Ok(Isolated::InlinedChild) => {
                        push_unavailable_diag(&mut diagnostics, row, "inlined node");
                        None
                    }
                    Ok(Isolated::BackdropDependentMask) => {
                        push_unavailable_diag(
                            &mut diagnostics,
                            row,
                            "node lies behind a backdrop-dependent mask",
                        );
                        None
                    }
                    Ok(Isolated::List(iso_list)) => {
                        match render_frame(
                            element_head,
                            &element_opts,
                            &assets,
                            || Ok(*iso_list),
                            &|| halo_pad,
                        ) {
                            Ok(mut drawn_elem) => {
                                extend_diagnostics_dedup(
                                    &mut diagnostics,
                                    std::mem::take(&mut drawn_elem.diagnostics),
                                );
                                let pic = match non_transparent_bounds(&drawn_elem.image) {
                                    Some((origin, size)) => match crop_and_encode_picture(
                                        &mut drawn_elem.image,
                                        origin,
                                        size,
                                        &budget,
                                        self.png_compression(),
                                        &mut diagnostics,
                                    ) {
                                        Ok((pic, png_res)) => {
                                            held_png_reservations.push(png_res);
                                            pictures_attempted += 1;
                                            Some(pic)
                                        }
                                        Err(DesignError::LimitExceeded { limit, actual, max }) => {
                                            push_limited_diag(
                                                &mut diagnostics,
                                                row,
                                                &format!(
                                                    "budget cannot hold another picture ({limit}: {actual} > {max})"
                                                ),
                                            );
                                            None
                                        }
                                        Err(err) => return Err(err),
                                    },
                                    None => {
                                        pictures_attempted += 1;
                                        None
                                    }
                                };
                                drop(drawn_elem);
                                pic
                            }
                            Err(DesignError::LimitExceeded { limit, actual, max }) => {
                                push_limited_diag(
                                    &mut diagnostics,
                                    row,
                                    &format!(
                                        "budget cannot hold another picture ({limit}: {actual} > {max})"
                                    ),
                                );
                                None
                            }
                            Err(err) => return Err(err),
                        }
                    }
                    Err(DesignError::LimitExceeded { limit, actual, max }) => {
                        push_limited_diag(
                            &mut diagnostics,
                            row,
                            &format!(
                                "budget cannot hold another picture ({limit}: {actual} > {max})"
                            ),
                        );
                        None
                    }
                    Err(err) => return Err(err),
                }
            };

            hits.push(build_hit(&list, pid, row, details, &outside, element)?);
        }

        drop(list);
        drop(held_png_reservations);
        crate::perf::count(
            crate::perf::Counter::PeakRequestBytes,
            budget.peak_bytes() as u64,
        );

        Ok(InspectReport {
            file: file.to_owned(),
            node_id: node_id.map(str::to_owned),
            point: [req.x, req.y],
            pixel,
            picture_size,
            scale_applied,
            rgba,
            hits,
            has_more,
            context,
            backend_used,
            artifact,
            list_cache,
            diagnostics,
        })
    }
}

fn pixel_for_point(x: f32, y: f32, scale: f32, picture_size: [u32; 2]) -> DesignResult<[u32; 2]> {
    let [width, height] = picture_size;
    if !x.is_finite() || !y.is_finite() {
        return Err(DesignError::InvalidParams(format!(
            "inspect point ({x}, {y}) is not finite for picture {width}x{height} px"
        )));
    }
    let fx = (f64::from(x) * f64::from(scale)).floor();
    let fy = (f64::from(y) * f64::from(scale)).floor();
    if !fx.is_finite()
        || !fy.is_finite()
        || fx < 0.0
        || fy < 0.0
        || fx >= f64::from(width)
        || fy >= f64::from(height)
    {
        return Err(DesignError::InvalidParams(format!(
            "inspect point ({x}, {y}) maps to pixel ({fx}, {fy}) outside picture {width}x{height} px (scale {scale})"
        )));
    }
    Ok([fx as u32, fy as u32])
}

fn pixel_rgba(image: &RgbaImage, pixel: [u32; 2]) -> DesignResult<[u8; 4]> {
    let [px, py] = pixel;
    let offset = (py as usize)
        .checked_mul(image.width as usize)
        .and_then(|n| n.checked_add(px as usize))
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| DesignError::Internal("pixel offset overflow".to_owned()))?;
    let slice = image
        .pixels
        .get(offset..offset + 4)
        .ok_or_else(|| DesignError::Internal("pixel offset out of bounds".to_owned()))?;
    Ok([slice[0], slice[1], slice[2], slice[3]])
}

fn context_rect(pixel: [u32; 2], picture_size: [u32; 2], pad_px: u32) -> ([u32; 2], [u32; 2]) {
    let [px, py] = pixel;
    let [w, h] = picture_size;
    let x0 = px.saturating_sub(pad_px);
    let y0 = py.saturating_sub(pad_px);
    let x1 = px.saturating_add(pad_px).saturating_add(1).min(w);
    let y1 = py.saturating_add(pad_px).saturating_add(1).min(h);
    ([x0, y0], [x1 - x0, y1 - y0])
}

fn non_transparent_bounds(image: &RgbaImage) -> Option<([u32; 2], [u32; 2])> {
    let w = image.width;
    let h = image.height;
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;
    for y in 0..h {
        let row_offset = (y as usize) * (w as usize) * 4;
        for x in 0..w {
            if image.pixels[row_offset + (x as usize) * 4 + 3] != 0 {
                if !found {
                    min_x = x;
                    max_x = x;
                    min_y = y;
                    max_y = y;
                    found = true;
                } else {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
    }
    found.then(|| ([min_x, min_y], [max_x - min_x + 1, max_y - min_y + 1]))
}

/// Crops `image` in place, replaces its canvas reservation with the cropped size, and encodes PNG.
fn crop_and_encode_picture(
    image: &mut RgbaImage,
    origin_px: [u32; 2],
    size: [u32; 2],
    budget: &RequestMemoryBudget,
    compression: PngCompression,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<(InspectPicture, MemoryReservation)> {
    let [ox, oy] = origin_px;
    let [cw, ch] = size;
    if ox != 0 || oy != 0 || cw != image.width || ch != image.height {
        let src_stride = (image.width as usize) * 4;
        let dst_stride = (cw as usize) * 4;
        for row in 0..(ch as usize) {
            let src_start = ((oy as usize) + row) * src_stride + (ox as usize) * 4;
            let dst_start = row * dst_stride;
            image
                .pixels
                .copy_within(src_start..src_start + dst_stride, dst_start);
        }
        image.pixels.truncate((ch as usize) * dst_stride);
        image.pixels.shrink_to_fit();
        image.width = cw;
        image.height = ch;
        // Release the full-canvas charge before reserving only the cropped buffer and PNG scratch.
        image.budget_guard = ReservationHandle::default();
        let crop_res = budget.try_reserve(image.pixels.len())?;
        image.budget_guard = ReservationHandle::from_reservation(crop_res);
    }
    let (png_bytes, png_res) = encode_rgba_png_reported(image, budget, compression, diagnostics)?;
    Ok((
        InspectPicture {
            origin_px,
            size,
            png_bytes,
        },
        png_res,
    ))
}

fn build_hit(
    list: &DisplayList,
    pid: ProvenanceId,
    row: &NodeProvenance,
    details: &NodeDetails,
    outside: &[NodeCrumb],
    element: Option<InspectPicture>,
) -> DesignResult<InspectHit> {
    let ancestor_ids = ancestor_provenance_ids(list, row.parent)?;
    let effective_opacity = ancestor_ids
        .iter()
        .copied()
        .chain(std::iter::once(pid))
        .fold(1.0_f32, |acc, id| {
            let op = list.node_details()[id.0 as usize].opacity.clamp(0.0, 1.0);
            acc * op
        });

    let mut ancestors = Vec::with_capacity(outside.len() + ancestor_ids.len());
    for crumb in outside {
        ancestors.push(InspectAncestor {
            node_id: crumb.node_id.clone(),
            occurrence_id: crumb.occurrence_id.clone(),
            name: crumb.name.clone(),
            kind: crumb.kind,
            opacity: None,
            blend_mode: None,
        });
    }
    for aid in &ancestor_ids {
        let arow = &list.nodes()[aid.0 as usize];
        let adet = &list.node_details()[aid.0 as usize];
        ancestors.push(InspectAncestor {
            node_id: arow.node_id.clone(),
            occurrence_id: Some(arow.occurrence_id.clone()),
            name: adet.name.clone(),
            kind: arow.kind,
            opacity: Some(adet.opacity),
            blend_mode: Some(adet.blend_mode),
        });
    }

    let clips = build_clips(list, row.clip)?;
    let instance = find_instance(list, pid, &ancestor_ids, outside);
    let mut world_transform = row.transform;
    if let Some([ox, oy]) = list.page_origin {
        world_transform.m02 += ox;
        world_transform.m12 += oy;
    }

    Ok(InspectHit {
        node_id: row.node_id.clone(),
        occurrence_id: row.occurrence_id.clone(),
        details: details.clone(),
        world_bounds: list.to_page(row.scene_bounds),
        local_bounds: [0.0, 0.0, row.size[0], row.size[1]],
        world_transform,
        effective_opacity,
        clips,
        instance,
        ancestors,
        element,
    })
}

fn ancestor_provenance_ids(
    list: &DisplayList,
    parent: Option<ProvenanceId>,
) -> DesignResult<Vec<ProvenanceId>> {
    let nodes = list.nodes();
    let mut chain = Vec::new();
    let mut cur = parent;
    while let Some(id) = cur {
        if chain.len() >= nodes.len() {
            return Err(DesignError::Internal(format!(
                "cycle in provenance parents at row {}",
                id.0
            )));
        }
        let row = nodes.get(id.0 as usize).ok_or_else(|| {
            DesignError::Internal(format!("display list has no provenance row {}", id.0))
        })?;
        chain.push(id);
        cur = row.parent;
    }
    chain.reverse();
    Ok(chain)
}

fn build_clips(
    list: &DisplayList,
    innermost: Option<ClipScopeId>,
) -> DesignResult<Vec<InspectClip>> {
    let scopes = list.clip_scopes();
    let nodes = list.nodes();
    let mut chain = Vec::new();
    let mut cur = innermost;
    while let Some(id) = cur {
        if chain.len() >= scopes.len() {
            return Err(DesignError::Internal(format!(
                "cycle in clip scopes at scope {}",
                id.0
            )));
        }
        let scope = scopes.get(id.0 as usize).ok_or_else(|| {
            DesignError::Internal(format!("display list has no clip scope {}", id.0))
        })?;
        let owner = match &scope.owner {
            ClipOwner::Node(pid) => nodes.get(pid.0 as usize).map(|r| r.occurrence_id.clone()),
            ClipOwner::Mask { occurrence_id, .. } => Some(occurrence_id.clone()),
            ClipOwner::Unknown => None,
        };
        chain.push(InspectClip {
            kind: scope.kind,
            owner,
        });
        cur = scope.parent;
    }
    chain.reverse();
    Ok(chain)
}

fn find_instance(
    list: &DisplayList,
    hit_id: ProvenanceId,
    ancestor_ids: &[ProvenanceId],
    outside: &[NodeCrumb],
) -> Option<InstanceOrigin> {
    let nodes = list.nodes();
    let details = list.node_details();
    for id in std::iter::once(hit_id).chain(ancestor_ids.iter().rev().copied()) {
        let row = &nodes[id.0 as usize];
        let det = &details[id.0 as usize];
        if row.kind == NodeKind::Instance || det.component.is_some() {
            return Some(InstanceOrigin {
                occurrence_id: row.occurrence_id.clone(),
                component: det.component.clone(),
            });
        }
    }
    for crumb in outside.iter().rev() {
        if crumb.kind == NodeKind::Instance
            && let Some(occurrence_id) = &crumb.occurrence_id
        {
            return Some(InstanceOrigin {
                occurrence_id: occurrence_id.clone(),
                component: None,
            });
        }
    }
    None
}

fn push_unavailable_diag(
    diagnostics: &mut Vec<CapabilityDiagnostic>,
    row: &NodeProvenance,
    reason: &str,
) {
    extend_diagnostics_dedup(
        diagnostics,
        vec![CapabilityDiagnostic {
            code: DIAG_ELEMENT_UNAVAILABLE.to_owned(),
            node_id: Some(row.node_id.as_str().to_owned()),
            message: format!(
                "element picture unavailable for node `{}` (occurrence `{}`): {reason}",
                row.node_id, row.occurrence_id
            ),
        }],
    );
}

fn push_limited_diag(
    diagnostics: &mut Vec<CapabilityDiagnostic>,
    row: &NodeProvenance,
    reason: &str,
) {
    extend_diagnostics_dedup(
        diagnostics,
        vec![CapabilityDiagnostic {
            code: DIAG_PICTURES_LIMITED.to_owned(),
            node_id: Some(row.node_id.as_str().to_owned()),
            message: format!(
                "element picture skipped for node `{}` (occurrence `{}`): {reason}",
                row.node_id, row.occurrence_id
            ),
        }],
    );
}

fn push_unproven_diag(
    diagnostics: &mut Vec<CapabilityDiagnostic>,
    list: &DisplayList,
    part: UnprovenPart,
    reason: UnprovenReason,
) {
    let node_row = |id: ProvenanceId| {
        let row = list.nodes().get(id.0 as usize)?;
        Some((&row.node_id, &row.occurrence_id))
    };
    let (what, named, effect) = match part {
        UnprovenPart::Node(id) => ("shape", node_row(id), "it counts by its bounds"),
        UnprovenPart::Scope(id) => {
            let scope = list.clip_scopes().get(id.0 as usize);
            let named = scope.and_then(|scope| match &scope.owner {
                ClipOwner::Mask {
                    node_id,
                    occurrence_id,
                } => Some((node_id, occurrence_id)),
                ClipOwner::Node(id) => node_row(*id),
                ClipOwner::Unknown => None,
            });
            let what = match scope.map(|scope| scope.kind) {
                Some(ClipKind::Mask(_)) => "mask",
                _ => "clip",
            };
            (what, named, "hits behind it count as if it were open")
        }
    };
    let owner = named.map_or_else(
        || "an unknown node".to_owned(),
        |(node, occurrence)| format!("node `{node}` (occurrence `{occurrence}`)"),
    );
    extend_diagnostics_dedup(
        diagnostics,
        vec![CapabilityDiagnostic {
            code: DIAG_HIT_UNPROVEN.to_owned(),
            node_id: named.map(|(node, _)| node.as_str().to_owned()),
            message: format!("{what} of {owner} could not be checked: {reason}; {effect}"),
        }],
    );
}

#[cfg(test)]
mod random_tests;
#[cfg(test)]
mod scoped_source_tests;
#[cfg(test)]
mod tests;
