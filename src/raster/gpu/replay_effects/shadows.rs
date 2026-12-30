use super::super::device::PooledTexture;
use super::super::pack::{COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT, CompositeUniform};
use super::super::replay_draw::{
    DrawState, HardShadow, MaskRegion, ShadowOutline, draw_hard_boolean_shadow, draw_hard_shadow,
    rasterize_source_alpha_mask, source_canvas_bounds, source_canvas_bounds_moved,
    source_opaque_core,
};
use super::super::replay_state::GpuReplaySession;
use super::cells::{composite_inside, sample_cells};
use super::composite::composite_image;
use super::lattice::{OwnSamples, draw_raster_shadow};
use super::passes::{
    HoleSpread, Region, composite_pass, inner_shadow_region, inverted_mask, region_uniform,
    spread_mask, spread_mask_in, view_of,
};
use super::tent::{draw_tent_shadow, report_tent_shadow};
use super::{RGBA8, Shadow};
use crate::error::DesignResult;
use crate::ir::{CapabilityDiagnostic, ColorRgba};
use crate::raster::cpu::CpuTinySkiaBackend;
use crate::raster::display_list::{DisplayList, EffectSource};
use crate::raster::effects::{LEAST_SIGMA, MAX_OFFSET_PX, clamp_effect_sigma, scaled_effect_i64};
use crate::raster::exact::tent::TentKind;
use crate::raster::push_diagnostic_dedup_into;
use crate::raster::raster_shadow::{
    ShadowImageMasks, has_lattice, has_shadow_spread, image_shadow_approximated,
};

/// Flags of `fs_shadow_tint_knockout`.
const SHADOW_KNOCK_OUT_SHAPE: u32 = 1;
const SHADOW_KEEP_INSIDE_SHAPE: u32 = 2;

/// Blur sigma, spread and offset of a shadow in pixels; the coverage of a Boolean moves by whole ones, as on the CPU.
fn shadow_pixels(session: &GpuReplaySession<'_>, shadow: &Shadow) -> (f32, i64, [f64; 2]) {
    // Not the frame's size, because a cropped layer may be smaller than the spread.
    let (scale, [width, height]) = (session.eff_scale, session.target_size);
    let sigma = clamp_effect_sigma(shadow.radius, scale);
    let spread = shadow.source.kernel_spread(shadow.spread);
    let spread = scaled_effect_i64(spread, scale, i64::from(width.max(height)));
    let offset = match shadow.source {
        EffectSource::Boolean(_) | EffectSource::SpreadBoolean { .. } => shadow
            .offset
            .map(|v| scaled_effect_i64(v, scale, MAX_OFFSET_PX) as f64),
        EffectSource::Path { .. }
        | EffectSource::RoundRect { .. }
        | EffectSource::SpreadPath { .. } => exact_offset(session, shadow),
    };
    (sigma, spread, offset)
}

/// Adds what drawing a shadow that no window shows would say about it.
pub fn report_undrawn_shadow(session: &mut GpuReplaySession<'_>, shadow: &Shadow, kind: TentKind) {
    let (_, _, offset) = shadow_pixels(session, shadow);
    report_tent_shadow(session, shadow, kind, offset);
}

fn exact_offset(session: &GpuReplaySession<'_>, shadow: &Shadow) -> [f64; 2] {
    let (scale, limit) = (session.eff_scale, MAX_OFFSET_PX as f64);
    shadow.offset.map(|v| {
        if v.is_finite() && scale.is_finite() {
            (f64::from(v) * f64::from(scale)).clamp(-limit, limit)
        } else {
            0.0
        }
    })
}

/// Draws a shadow that is neither blurred nor spread by its coverage; false for any other.
fn draw_unblurred_shadow(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    shadow: &Shadow,
    (sigma, spread): (f32, i64),
    kind: HardShadow,
) -> DesignResult<bool> {
    if sigma > LEAST_SIGMA || spread != 0 {
        return Ok(false);
    }
    let offset = exact_offset(session, shadow);
    let ink = (shadow.color, shadow.blend_mode);
    if let EffectSource::Boolean(id) = shadow.source {
        draw_hard_boolean_shadow(session, dl, id, offset, kind, ink)?;
        return Ok(true);
    }
    let Some(outlines) = hard_outlines(shadow.source) else {
        return Ok(false);
    };
    draw_hard_shadow(session, dl, outlines, offset, kind, ink)?;
    Ok(true)
}

/// The casting and the own outline of a shadow; `None` for Booleans, which have none.
fn hard_outlines(source: EffectSource) -> Option<[ShadowOutline; 2]> {
    let outline = |source| match source {
        EffectSource::Path {
            path,
            fill_rule,
            transform,
        }
        // Without spread its rectangle is its path.
        | EffectSource::RoundRect {
            path,
            fill_rule,
            transform,
            ..
        } => Some((path, fill_rule, transform)),
        EffectSource::SpreadPath { .. }
        | EffectSource::Boolean(_)
        | EffectSource::SpreadBoolean { .. } => None,
    };
    let (cast, own) = source.cast_and_own();
    Some([outline(cast)?, outline(own)?])
}

fn source_mask(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    source: &EffectSource,
    region: Region,
    offset: [f64; 2],
) -> DesignResult<Option<PooledTexture>> {
    let area = MaskRegion {
        origin: region.origin(),
        size: region.size(),
    };
    rasterize_source_alpha_mask(session, draw, dl, source, area, offset)
}

fn resolve_shadow_images(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    source: EffectSource,
) -> DesignResult<ShadowImageMasks> {
    let mut cpu = CpuTinySkiaBackend::new(session.assets, session.budget.clone());
    let masks = ShadowImageMasks::resolve(dl, source, |asset_hash, node_id| {
        cpu.image_alpha_mask(asset_hash, node_id)
    })?;
    for diagnostic in cpu.take_diagnostics() {
        push_diagnostic_dedup_into(session.diagnostics, diagnostic);
    }
    Ok(masks)
}

/// Composites the shadow under the active clips; its coverage itself is unclipped.
pub fn draw_drop_shadow(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    shadow: Shadow,
    show_behind_node: bool,
) -> DesignResult<()> {
    let (sigma, spread, offset) = shadow_pixels(session, &shadow);
    let images = resolve_shadow_images(session, dl, shadow.source)?;
    if let Some(diag) =
        image_shadow_approximated(shadow.source, shadow.spread, shadow.radius, &images)
    {
        push_diagnostic_dedup_into(session.diagnostics, diag);
    }
    let skip_closed_form = !images.is_empty()
        && !has_shadow_spread(shadow.source, shadow.spread)
        && has_lattice(shadow.radius);
    if !skip_closed_form
        && draw_tent_shadow(
            session,
            dl,
            &shadow,
            TentKind::Drop,
            offset,
            show_behind_node,
        )?
    {
        return Ok(());
    }
    let kind = HardShadow::Drop {
        shows_behind: show_behind_node,
    };
    if draw_unblurred_shadow(session, dl, &shadow, (sigma, spread), kind)? {
        return Ok(());
    }
    let shown = if show_behind_node {
        OwnSamples::All
    } else {
        OwnSamples::Outside
    };
    let exact = exact_offset(session, &shadow);
    if draw_raster_shadow(session, draw, dl, &shadow, &images, exact, shown)? {
        return Ok(());
    }
    let (cast, own) = shadow.source.cast_and_own();
    let Some(bounds) = source_canvas_bounds_moved(session, dl, &cast, offset)? else {
        return Ok(());
    };
    let pad = spread.saturating_abs() + 2;
    let limit = session.current_frame()?.whole;
    let Some(whole) = Region::around(bounds, [0.0; 2], pad, limit) else {
        return Ok(());
    };
    let Some(seen) = session.needed_area(whole.min, whole.max)? else {
        return Ok(());
    };
    let seen = Region::of(seen);
    let work = shadow_work(whole, seen, spread);
    let Some(moved) = source_mask(session, draw, dl, &cast, work, offset)? else {
        return Ok(());
    };
    let coverage = spread_mask(session, moved, spread as i32)?;
    let shape = if show_behind_node {
        None
    } else {
        source_mask(session, draw, dl, &own, work, [0.0; 2])?
    };
    let shape = shape.map(|shape| (shape, SHADOW_KNOCK_OUT_SHAPE));
    let tinted = tint_shadow(session, shadow.color, seen, (&coverage, work), shape)?;
    composite_image(session, &tinted, seen.origin(), 1.0, shadow.blend_mode)
}

/// Part of `whole`, over which a shadow is computed if nothing is cropped, that gives the same pixels in `seen`.
fn shadow_work(whole: Region, seen: Region, spread: i64) -> Region {
    let read = seen.widened([spread.saturating_abs(); 2]).intersect(whole);
    read.unwrap_or(seen)
}

/// Same contract as [`draw_drop_shadow`].
///
/// A sample inside an outline holds the content alone, so outlines clip their shadow per sample; scaling it by pixel coverage lets the content show through at the edges, which is reported for the Booleans that need too many clips.
pub fn draw_inner_shadow(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    shadow: Shadow,
) -> DesignResult<()> {
    let kernel = shadow_pixels(session, &shadow);
    if draw_tent_shadow(session, dl, &shadow, TentKind::Inner, kernel.2, false)? {
        return Ok(());
    }
    if draw_unblurred_shadow(
        session,
        dl,
        &shadow,
        (kernel.0, kernel.1),
        HardShadow::Inner,
    )? {
        return Ok(());
    }
    let exact = exact_offset(session, &shadow);
    let empty = ShadowImageMasks::empty();
    if draw_raster_shadow(
        session,
        draw,
        dl,
        &shadow,
        &empty,
        exact,
        OwnSamples::Inside,
    )? {
        return Ok(());
    }
    let (cast, own) = shadow.source.cast_and_own();
    let Some(bounds) = source_canvas_bounds(session, dl, &own)? else {
        return Ok(());
    };
    let limit = session.current_frame()?.whole;
    let Some(whole) = Region::around(bounds, [0.0; 2], 0, limit) else {
        return Ok(());
    };
    let Some(visible) = session.visible_area(whole.min, whole.max)? else {
        return Ok(());
    };
    let region = Region::of(visible);
    let cells = sample_cells(session, dl, &own)?;
    let moved = (kernel.1, kernel.2);
    let (coverage, work) = inner_shadow_coverage(session, draw, dl, &cast, region, moved)?;
    let coverage = (&coverage, work);
    if let Some(cells) = &cells {
        let tinted = tint_shadow(session, shadow.color, region, coverage, None)?;
        return composite_inside(session, &tinted, region, shadow.blend_mode, cells);
    }
    let Some(shape) = source_mask(session, draw, dl, &own, work, [0.0; 2])? else {
        return Ok(());
    };
    let shape = Some((shape, SHADOW_KEEP_INSIDE_SHAPE));
    let tinted = tint_shadow(session, shadow.color, region, coverage, shape)?;
    composite_image(session, &tinted, region.origin(), 1.0, shadow.blend_mode)
}

/// Coverage around the spread hole `cast`, right in `own`, and the region it lies over; `own` may still stick out of the shape.
fn inner_shadow_coverage(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    cast: &EffectSource,
    own: Region,
    (spread, offset): (i64, [f64; 2]),
) -> DesignResult<(PooledTexture, Region)> {
    let bounds = source_canvas_bounds_moved(session, dl, cast, offset)?;
    let hole = bounds.map(|bounds| Region::moved(bounds, [0.0; 2]));
    let work = inner_shadow_region(own, hole, spread);
    let work = cut_to_texture_limit(session, work, own);
    let hole = hole.filter(|hole| hole.intersect(work).is_some());
    let mask = match hole {
        Some(_) => source_mask(session, draw, dl, cast, work, offset)?,
        None => None,
    };
    let (Some(hole), Some(mask)) = (hole, mask) else {
        // Shadow everywhere, which a spread does not change.
        return Ok((inverted_mask(session, own.size(), None, None)?, own));
    };
    // A core is known to stay opaque only when the hole grows.
    let core = if spread < 0 {
        let area = MaskRegion {
            origin: work.origin(),
            size: work.size(),
        };
        source_opaque_core(session, dl, cast, area, offset)?
    } else {
        None
    };
    let hole = HoleSpread {
        work,
        hole,
        grow: (-spread).max(0),
        core,
    };
    // Spreading the hole the other way equals spreading its inverse, but needs only the pixels near it.
    let areas = |axis, reached| hole.areas(axis, reached);
    let mask = spread_mask_in(session, mask, -(spread as i32), areas)?;
    let hard = inverted_mask(session, work.size(), Some(mask), hole.opaque())?;
    Ok((hard, work))
}

/// `work`, cut back to `own` along each axis on which no texture is long enough, and then reported.
fn cut_to_texture_limit(session: &mut GpuReplaySession<'_>, work: Region, own: Region) -> Region {
    let (max, size) = (session.ctx.limits.max_texture_dimension_2d, work.size());
    let mut cut = work;
    for (axis, side) in size.into_iter().enumerate() {
        if side > max {
            (cut.min[axis], cut.max[axis]) = (own.min[axis], own.max[axis]);
        }
    }
    if cut != work {
        let ([width, height], [cut_width, cut_height]) = (size, cut.size());
        let diagnostic = CapabilityDiagnostic {
            code: "InnerShadowRegionClipped".to_owned(),
            node_id: None,
            message: format!(
                "inner shadow needs a {width}x{height}px work area, over the GPU limit of {max}px per side; computed within {cut_width}x{cut_height}px, so its edges may be wrong"
            ),
        };
        push_diagnostic_dedup_into(session.diagnostics, diagnostic);
    }
    cut
}

/// Pixels of `region` tinted by the coverage over its `grid`, combined with the unmoved shape on the same grid as its flag says.
fn tint_shadow(
    session: &mut GpuReplaySession<'_>,
    color: ColorRgba,
    region: Region,
    (coverage, grid): (&PooledTexture, Region),
    shape: Option<(PooledTexture, u32)>,
) -> DesignResult<PooledTexture> {
    let (pipeline, size) = (
        &session.pipes.shadow_tint_knockout_replace_1x,
        region.size(),
    );
    let ColorRgba { r, g, b, a } = color;
    let offset = [0, 1].map(|axis: usize| (grid.min[axis] - region.min[axis]) as i32);
    let mode = COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT;
    let uniform = CompositeUniform {
        color: [r, g, b, a],
        flags: shape.as_ref().map_or(0, |(_, flags)| *flags),
        ..region_uniform(mode, offset, grid.size(), size)
    };
    let shape_view = shape.as_ref().map(|(shape, _)| view_of(shape));
    let coverage = view_of(coverage);
    let textures = [Some(&coverage), shape_view.as_ref(), None];
    composite_pass(
        session,
        (pipeline, "shadow-tint"),
        RGBA8,
        size,
        uniform,
        textures,
    )
}
