use super::super::device::PooledTexture;
use super::super::pack::{COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT, CompositeUniform};
use super::super::replay::boolean_expr;
use super::super::replay_draw::{
    DrawState, HardShadow, MaskRegion, ShadowOutline, draw_hard_shadow,
    rasterize_source_alpha_mask, source_canvas_bounds, source_opaque_core,
};
use super::super::replay_state::GpuReplaySession;
use super::blur::{MIN_SIGMA, blur_reach, blur_seen, blur_support, is_large_blur};
use super::cells::{composite_inside, sample_cells};
use super::composite::composite_image;
use super::lattice::{OwnSamples, draw_raster_shadow};
use super::passes::{
    HoleSpread, Region, composite_pass, inner_shadow_region, inverted_mask, region_uniform,
    spread_mask, spread_mask_in, view_of,
};
use super::tent::draw_tent_shadow;
use super::{RGBA8, Shadow};
use crate::error::DesignResult;
use crate::ir::{BooleanOp, CapabilityDiagnostic, ColorRgba};
use crate::raster::display_list::{BooleanExpr, DisplayList, EffectSource};
use crate::raster::effects::{clamp_effect_sigma, scaled_effect_i64};
use crate::raster::exact::tent::TentKind;
use crate::raster::push_diagnostic_dedup_into;

const MAX_EFFECT_OFFSET_PX: i64 = 1_000_000;
/// Flags of `fs_shadow_tint_knockout`.
const SHADOW_KNOCK_OUT_SHAPE: u32 = 1;
const SHADOW_KEEP_INSIDE_SHAPE: u32 = 2;

/// Blur sigma, spread and offset of a shadow in pixels; the coverage of a Boolean moves by whole pixels, as on the CPU.
fn shadow_pixels(session: &GpuReplaySession<'_>, shadow: &Shadow) -> (f32, i64, [f64; 2]) {
    // Not the frame's size, because a cropped layer may be smaller than the spread.
    let (scale, [width, height]) = (session.eff_scale, session.target_size);
    let sigma = clamp_effect_sigma(shadow.radius, scale);
    let spread = shadow.source.kernel_spread(shadow.spread);
    let spread = scaled_effect_i64(spread, scale, i64::from(width.max(height)));
    let offset = match shadow.source {
        EffectSource::Boolean(_) => shadow
            .offset
            .map(|v| scaled_effect_i64(v, scale, MAX_EFFECT_OFFSET_PX) as f64),
        EffectSource::Path { .. }
        | EffectSource::RoundRect { .. }
        | EffectSource::SpreadPath { .. } => outline_offset(session, shadow),
    };
    (sigma, spread, offset)
}

/// How many pixels the outlines of a shadow move.
fn outline_offset(session: &GpuReplaySession<'_>, shadow: &Shadow) -> [f64; 2] {
    let limit = MAX_EFFECT_OFFSET_PX as f64;
    shadow.offset.map(|v| {
        let pixels = f64::from(v) * f64::from(session.eff_scale);
        if pixels.is_finite() {
            pixels.clamp(-limit, limit)
        } else {
            0.0
        }
    })
}

/// The most outlines whose common part casts a shadow under clips: the content of a frame, its clip and that of a frame around it.
const MAX_SHARED_OUTLINES: usize = 3;

/// The outlines that share exactly the shape of the source; `None` for other Booleans, which have no outline.
fn shared_outlines(dl: &DisplayList, source: EffectSource) -> Option<Vec<ShadowOutline>> {
    let id = match source {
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
        } => return Some(vec![(path, fill_rule, transform)]),
        EffectSource::SpreadPath { .. } => return None,
        EffectSource::Boolean(id) => id,
    };
    let mut left = vec![boolean_expr(dl, id).ok()?];
    let mut outlines = Vec::new();
    while let Some(expr) = left.pop() {
        match expr {
            BooleanExpr::Leaf {
                path,
                fill_rule,
                transform,
            } => outlines.push((*path, *fill_rule, *transform)),
            BooleanExpr::Combine {
                op: BooleanOp::Intersect,
                children,
            } => left.extend(children),
            BooleanExpr::Combine { .. } => return None,
        }
        if outlines.len() > MAX_SHARED_OUTLINES {
            return None;
        }
    }
    Some(outlines)
}

/// The casting and the own outlines of a shadow that is neither blurred nor spread by its coverage.
fn hard_outlines(
    dl: &DisplayList,
    source: EffectSource,
    sigma: f32,
    spread: i64,
) -> Option<[Vec<ShadowOutline>; 2]> {
    if sigma > MIN_SIGMA || spread != 0 {
        return None;
    }
    let (cast, own) = source.cast_and_own();
    Some([shared_outlines(dl, cast)?, shared_outlines(dl, own)?])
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

/// Composites the shadow under the active clips; its coverage itself is unclipped.
pub fn draw_drop_shadow(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    shadow: Shadow,
    show_behind_node: bool,
) -> DesignResult<()> {
    let (sigma, spread, offset) = shadow_pixels(session, &shadow);
    if draw_tent_shadow(
        session,
        dl,
        &shadow,
        TentKind::Drop,
        offset,
        show_behind_node,
    )? {
        return Ok(());
    }
    if let Some([cast, own]) = hard_outlines(dl, shadow.source, sigma, spread) {
        let kind = HardShadow::Drop {
            shows_behind: show_behind_node,
        };
        let ink = (shadow.color, shadow.blend_mode);
        let offset = outline_offset(session, &shadow);
        return draw_hard_shadow(session, dl, [&cast, &own], offset, kind, ink);
    }
    let shown = if show_behind_node {
        OwnSamples::All
    } else {
        OwnSamples::Outside
    };
    if draw_raster_shadow(session, draw, dl, &shadow, offset, shown)? {
        return Ok(());
    }
    let (cast, own) = shadow.source.cast_and_own();
    let Some(bounds) = source_canvas_bounds(session, dl, &cast)? else {
        return Ok(());
    };
    let pad = i64::from(blur_reach(sigma)) + spread.saturating_abs() + 2;
    let limit = session.current_frame()?.whole;
    let Some(whole) = Region::around(bounds, offset, pad, limit) else {
        return Ok(());
    };
    let Some(seen) = session.needed_area(whole.min, whole.max)? else {
        return Ok(());
    };
    let seen = Region::of(seen);
    let work = shadow_work(whole, seen, sigma, spread);
    let Some(moved) = source_mask(session, draw, dl, &cast, work, offset)? else {
        return Ok(());
    };
    let hard = spread_mask(session, moved, spread as i32)?;
    // Behind an opaque shape the knock-out removes whatever the blur leaves.
    let hidden = if show_behind_node || sigma <= MIN_SIGMA {
        None
    } else {
        let area = MaskRegion {
            origin: work.origin(),
            size: work.size(),
        };
        source_opaque_core(session, dl, &own, area, [0.0; 2])?
    };
    let coverage = blur_seen(session, hard, sigma, seen.within(work), hidden)?;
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
fn shadow_work(whole: Region, seen: Region, sigma: f32, spread: i64) -> Region {
    let reach = i64::from(blur_support(sigma)) + spread.saturating_abs();
    let read = seen.widened([reach; 2]).intersect(whole);
    read.unwrap_or(seen).on_blur_grid(whole, sigma)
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
    if let Some([cast, own]) = hard_outlines(dl, shadow.source, kernel.0, kernel.1) {
        let ink = (shadow.color, shadow.blend_mode);
        let outlines = [&cast[..], &own[..]];
        let offset = outline_offset(session, &shadow);
        return draw_hard_shadow(session, dl, outlines, offset, HardShadow::Inner, ink);
    }
    if draw_raster_shadow(session, draw, dl, &shadow, kernel.2, OwnSamples::Inside)? {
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
    let shown = (region, whole);
    let (coverage, work) = inner_shadow_coverage(session, draw, dl, &cast, shown, kernel)?;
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

/// Blurred coverage around the spread hole `cast`, right in `own`, and the region it lies over; `own` may still stick out of the shape and is all of `whole` if nothing is cropped.
fn inner_shadow_coverage(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    cast: &EffectSource,
    (own, whole): (Region, Region),
    (sigma, spread, offset): (f32, i64, [f64; 2]),
) -> DesignResult<(PooledTexture, Region)> {
    let bounds = source_canvas_bounds(session, dl, cast)?;
    let hole = bounds.map(|bounds| Region::moved(bounds, offset));
    let reach = if sigma <= MIN_SIGMA {
        0
    } else {
        i64::from(blur_reach(sigma)) + 1
    };
    let work = if is_large_blur(sigma) {
        let work = inner_shadow_region(whole, hole, reach, spread);
        shadow_work(work, own, sigma, spread)
    } else {
        inner_shadow_region(own, hole, reach, spread)
    };
    let work = cut_to_texture_limit(session, work, own);
    let hole = hole.filter(|hole| hole.intersect(work).is_some());
    let mask = match hole {
        Some(_) => source_mask(session, draw, dl, cast, work, offset)?,
        None => None,
    };
    let (Some(hole), Some(mask)) = (hole, mask) else {
        // Shadow everywhere, which neither spread nor blur changes.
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
    let seen = own.within(work);
    Ok((blur_seen(session, hard, sigma, seen, None)?, work))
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
    composite_pass(session, pipeline, RGBA8, size, uniform, textures)
}
