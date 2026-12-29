//! Encoding and decoding of `ResolvedPaint`, `StrokeSpec`, `EffectSource`, `BgBlurSpec`, `GlassSpec`, and `NoiseSpec`.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use super::wire::{
    Reader, Writer, read_blend_mode, read_color, read_corner_radii, read_fill_rule,
    read_image_filters, read_image_scale_mode, read_noise_kind, read_quarter_turns,
    read_stroke_align, read_stroke_cap, read_stroke_join, read_transform, write_blend_mode,
    write_color, write_corner_radii, write_fill_rule, write_image_filters, write_image_scale_mode,
    write_noise_kind, write_quarter_turns, write_stroke_align, write_stroke_cap, write_stroke_join,
    write_transform,
};
use super::{ListDecodeError, ListEncodeError};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::charge::{budget_overflow_err, slot_bytes};
use crate::raster::display_list::{
    BgBlurSpec, BooleanId, EffectSource, GlassSpec, InlineImage, NoiseSpec, PathId, ResolvedPaint,
    StopRange, StrokeSpec,
};
use crate::raster::exact::glass::GlassParams;
use crate::raster::pattern_picture::PatternCell;

pub(super) struct EncodeTables<'a> {
    pub(super) inline_index: &'a HashMap<usize, u32>,
    pub(super) cell_index: &'a HashMap<usize, u32>,
    pub(super) images: &'a mut BTreeSet<String>,
}

pub(super) struct DecodeTables<'a> {
    pub(super) inline_images: &'a [InlineImage],
    pub(super) inline_used: &'a mut [bool],
    pub(super) inline_res: &'a mut MemoryReservation,
    pub(super) pattern_cells: &'a [Arc<PatternCell>],
    pub(super) cells_used: &'a mut [bool],
    pub(super) budget: &'a RequestMemoryBudget,
}

pub(super) fn reserve_temp(
    budget: &RequestMemoryBudget,
    bytes: Option<usize>,
) -> Result<MemoryReservation, ListDecodeError> {
    let bytes = bytes.ok_or_else(|| ListDecodeError::Limit(budget_overflow_err(budget)))?;
    budget.try_reserve(bytes).map_err(ListDecodeError::Limit)
}

pub(super) fn read_budgeted_string(
    r: &mut Reader<'_>,
    budget: &RequestMemoryBudget,
) -> Result<(String, MemoryReservation), ListDecodeError> {
    let slice = r.read_str_slice()?;
    let res = reserve_temp(budget, Some(slice.len()))?;
    Ok((slice.to_owned(), res))
}

pub(super) fn encode_paint(
    paint: &ResolvedPaint,
    out: &mut Writer<'_>,
    tables: &mut EncodeTables<'_>,
) -> Result<(), ListEncodeError> {
    match paint {
        ResolvedPaint::Solid(color) => {
            out.write_u8(0)?;
            write_color(out, color)
        }
        ResolvedPaint::Constant(rgba) => {
            out.write_u8(1)?;
            out.write_f32_4(*rgba)
        }
        ResolvedPaint::LinearGradient { stops, transform } => {
            out.write_u8(2)?;
            write_stop_range(out, *stops)?;
            write_transform(out, transform)
        }
        ResolvedPaint::RadialGradient { stops, transform } => {
            out.write_u8(3)?;
            write_stop_range(out, *stops)?;
            write_transform(out, transform)
        }
        ResolvedPaint::AngularGradient { stops, transform } => {
            out.write_u8(4)?;
            write_stop_range(out, *stops)?;
            write_transform(out, transform)
        }
        ResolvedPaint::DiamondGradient { stops, transform } => {
            out.write_u8(5)?;
            write_stop_range(out, *stops)?;
            write_transform(out, transform)
        }
        ResolvedPaint::Image {
            asset_hash,
            node_id,
            scale_mode,
            image_transform,
            scaling_factor,
            turns,
            filters,
            is_video_poster,
            is_direct,
        } => {
            tables.images.insert(asset_hash.clone());
            out.write_u8(6)?;
            out.write_str(asset_hash)?;
            out.write_str(node_id)?;
            write_image_scale_mode(out, *scale_mode)?;
            out.write_opt(image_transform.as_ref(), write_transform)?;
            out.write_f32(*scaling_factor)?;
            write_quarter_turns(out, *turns)?;
            out.write_opt(filters.as_ref(), write_image_filters)?;
            out.write_bool(*is_video_poster)?;
            out.write_bool(*is_direct)
        }
        ResolvedPaint::Pattern { cell, start } => {
            let key = Arc::as_ptr(cell) as usize;
            let idx = tables.cell_index[&key];
            out.write_u8(7)?;
            out.write_u32(idx)?;
            out.write_f64_2(*start)
        }
    }
}

pub(super) fn decode_paint(
    r: &mut Reader<'_>,
    tables: &mut DecodeTables<'_>,
) -> Result<(ResolvedPaint, Vec<MemoryReservation>), ListDecodeError> {
    let at = r.pos();
    match r.read_u8()? {
        0 => Ok((ResolvedPaint::Solid(read_color(r)?), Vec::new())),
        1 => Ok((ResolvedPaint::Constant(r.read_f32_4()?), Vec::new())),
        2 => Ok((
            ResolvedPaint::LinearGradient {
                stops: read_stop_range(r)?,
                transform: read_transform(r)?,
            },
            Vec::new(),
        )),
        3 => Ok((
            ResolvedPaint::RadialGradient {
                stops: read_stop_range(r)?,
                transform: read_transform(r)?,
            },
            Vec::new(),
        )),
        4 => Ok((
            ResolvedPaint::AngularGradient {
                stops: read_stop_range(r)?,
                transform: read_transform(r)?,
            },
            Vec::new(),
        )),
        5 => Ok((
            ResolvedPaint::DiamondGradient {
                stops: read_stop_range(r)?,
                transform: read_transform(r)?,
            },
            Vec::new(),
        )),
        6 => {
            let (asset_hash, r0) = read_budgeted_string(r, tables.budget)?;
            let (node_id, r1) = read_budgeted_string(r, tables.budget)?;
            let scale_mode = read_image_scale_mode(r)?;
            let image_transform = r.read_opt(read_transform)?;
            let scaling_factor = r.read_f32()?;
            let turns = read_quarter_turns(r)?;
            let filters = r.read_opt(read_image_filters)?;
            let is_video_poster = r.read_bool()?;
            let is_direct = r.read_bool()?;
            Ok((
                ResolvedPaint::Image {
                    asset_hash,
                    node_id,
                    scale_mode,
                    image_transform,
                    scaling_factor,
                    turns,
                    filters,
                    is_video_poster,
                    is_direct,
                },
                vec![r0, r1],
            ))
        }
        7 => {
            let idx_at = r.pos();
            let raw = r.read_u32()?;
            let idx = usize::try_from(raw).map_err(|_| ListDecodeError::Invalid {
                what: "PatternCell index",
                at: idx_at,
            })?;
            let cell = tables
                .pattern_cells
                .get(idx)
                .ok_or(ListDecodeError::Invalid {
                    what: "PatternCell index",
                    at: idx_at,
                })?;
            tables.cells_used[idx] = true;
            let start = r.read_f64_2()?;
            Ok((
                ResolvedPaint::Pattern {
                    cell: Arc::clone(cell),
                    start,
                },
                Vec::new(),
            ))
        }
        _ => Err(ListDecodeError::Invalid {
            what: "ResolvedPaint",
            at,
        }),
    }
}

fn write_stop_range(out: &mut Writer<'_>, range: StopRange) -> Result<(), ListEncodeError> {
    let StopRange { start, len } = range;
    out.write_u32(start)?;
    out.write_u32(len)
}

fn read_stop_range(r: &mut Reader<'_>) -> Result<StopRange, ListDecodeError> {
    Ok(StopRange {
        start: r.read_u32()?,
        len: r.read_u32()?,
    })
}

pub(super) fn encode_stroke_spec(
    stroke: &StrokeSpec,
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    let StrokeSpec {
        weight,
        align,
        cap,
        join,
        miter_limit,
        dash_pattern,
        dash_offset,
        ring,
        open_shape,
        svg_hairline_compat,
    } = stroke;
    out.write_f32(*weight)?;
    write_stroke_align(out, *align)?;
    write_stroke_cap(out, *cap)?;
    write_stroke_join(out, *join)?;
    out.write_f32(*miter_limit)?;
    out.write_len(dash_pattern.len())?;
    for &dash in dash_pattern {
        out.write_f32(dash)?;
    }
    out.write_f32(*dash_offset)?;
    out.write_opt(ring.as_ref(), |out, (radii, smoothing)| {
        write_corner_radii(out, radii)?;
        out.write_f32(*smoothing)
    })?;
    out.write_bool(*open_shape)?;
    out.write_bool(*svg_hairline_compat)
}

pub(super) fn decode_stroke_spec(
    r: &mut Reader<'_>,
    budget: &RequestMemoryBudget,
) -> Result<(StrokeSpec, MemoryReservation), ListDecodeError> {
    let weight = r.read_f32()?;
    let align = read_stroke_align(r)?;
    let cap = read_stroke_cap(r)?;
    let join = read_stroke_join(r)?;
    let miter_limit = r.read_f32()?;
    let dash_count = r.read_count(4)?;
    let dash_res = reserve_temp(budget, slot_bytes::<f32>(dash_count))?;
    let mut dash_pattern = Vec::with_capacity(dash_count);
    for _ in 0..dash_count {
        dash_pattern.push(r.read_f32()?);
    }
    let dash_offset = r.read_f32()?;
    let ring = r.read_opt(|r| Ok((read_corner_radii(r)?, r.read_f32()?)))?;
    let open_shape = r.read_bool()?;
    let svg_hairline_compat = r.read_bool()?;
    Ok((
        StrokeSpec {
            weight,
            align,
            cap,
            join,
            miter_limit,
            dash_pattern,
            dash_offset,
            ring,
            open_shape,
            svg_hairline_compat,
        },
        dash_res,
    ))
}

pub(super) fn encode_effect_source(
    source: &EffectSource,
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    match source {
        EffectSource::Path {
            path,
            fill_rule,
            transform,
        } => {
            out.write_u8(0)?;
            out.write_u32(path.0)?;
            write_fill_rule(out, *fill_rule)?;
            write_transform(out, transform)
        }
        EffectSource::RoundRect {
            path,
            rect,
            radius,
            is_circle,
            fill_rule,
            transform,
        } => {
            out.write_u8(1)?;
            out.write_u32(path.0)?;
            out.write_f32_4(*rect)?;
            out.write_f32(*radius)?;
            out.write_bool(*is_circle)?;
            write_fill_rule(out, *fill_rule)?;
            write_transform(out, transform)
        }
        EffectSource::Boolean(id) => {
            out.write_u8(2)?;
            out.write_u32(id.0)
        }
        EffectSource::SpreadPath {
            path,
            spread_path,
            fill_rule,
            transform,
        } => {
            out.write_u8(3)?;
            out.write_u32(path.0)?;
            out.write_u32(spread_path.0)?;
            write_fill_rule(out, *fill_rule)?;
            write_transform(out, transform)
        }
        EffectSource::SpreadBoolean { own, cast } => {
            out.write_u8(4)?;
            out.write_u32(own.0)?;
            out.write_u32(cast.0)
        }
    }
}

pub(super) fn decode_effect_source(r: &mut Reader<'_>) -> Result<EffectSource, ListDecodeError> {
    let at = r.pos();
    match r.read_u8()? {
        0 => Ok(EffectSource::Path {
            path: PathId(r.read_u32()?),
            fill_rule: read_fill_rule(r)?,
            transform: read_transform(r)?,
        }),
        1 => Ok(EffectSource::RoundRect {
            path: PathId(r.read_u32()?),
            rect: r.read_f32_4()?,
            radius: r.read_f32()?,
            is_circle: r.read_bool()?,
            fill_rule: read_fill_rule(r)?,
            transform: read_transform(r)?,
        }),
        2 => Ok(EffectSource::Boolean(BooleanId(r.read_u32()?))),
        3 => Ok(EffectSource::SpreadPath {
            path: PathId(r.read_u32()?),
            spread_path: PathId(r.read_u32()?),
            fill_rule: read_fill_rule(r)?,
            transform: read_transform(r)?,
        }),
        4 => Ok(EffectSource::SpreadBoolean {
            own: BooleanId(r.read_u32()?),
            cast: BooleanId(r.read_u32()?),
        }),
        _ => Err(ListDecodeError::Invalid {
            what: "EffectSource",
            at,
        }),
    }
}

pub(super) fn encode_bg_blur_spec(
    spec: &BgBlurSpec,
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    let BgBlurSpec {
        path,
        fill_rule,
        transform,
        radius,
        is_rect,
        is_in_round_clip,
        clip_shadow,
        cut,
        ink,
    } = spec;
    out.write_u32(path.0)?;
    write_fill_rule(out, *fill_rule)?;
    write_transform(out, transform)?;
    out.write_f32(*radius)?;
    out.write_bool(*is_rect)?;
    out.write_bool(*is_in_round_clip)?;
    out.write_opt(clip_shadow.as_ref(), |out, rect| out.write_f32_4(*rect))?;
    out.write_opt(cut.as_ref(), |out, src| encode_effect_source(src, out))?;
    out.write_opt(ink.as_ref(), |out, rect| out.write_f32_4(*rect))
}

pub(super) fn decode_bg_blur_spec(r: &mut Reader<'_>) -> Result<BgBlurSpec, ListDecodeError> {
    Ok(BgBlurSpec {
        path: PathId(r.read_u32()?),
        fill_rule: read_fill_rule(r)?,
        transform: read_transform(r)?,
        radius: r.read_f32()?,
        is_rect: r.read_bool()?,
        is_in_round_clip: r.read_bool()?,
        clip_shadow: r.read_opt(Reader::read_f32_4)?,
        cut: r.read_opt(decode_effect_source)?,
        ink: r.read_opt(Reader::read_f32_4)?,
    })
}

pub(super) fn encode_glass_spec(
    spec: &GlassSpec,
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    let GlassSpec {
        path,
        fill_rule,
        transform,
        params,
        is_rounded_box,
    } = spec;
    let GlassParams {
        size,
        corner_radii,
        depth,
        refraction,
        dispersion,
        light,
        angle_deg,
        frost,
        bevel,
        reflection,
    } = *params;
    out.write_u32(path.0)?;
    write_fill_rule(out, *fill_rule)?;
    write_transform(out, transform)?;
    out.write_f32_2(size)?;
    out.write_f32_4(corner_radii)?;
    out.write_f32(depth)?;
    out.write_f32(refraction)?;
    out.write_f32(dispersion)?;
    out.write_f32(light)?;
    out.write_f32(angle_deg)?;
    out.write_f32(frost)?;
    out.write_f32(bevel)?;
    out.write_f32(reflection)?;
    out.write_bool(*is_rounded_box)
}

pub(super) fn decode_glass_spec(r: &mut Reader<'_>) -> Result<GlassSpec, ListDecodeError> {
    Ok(GlassSpec {
        path: PathId(r.read_u32()?),
        fill_rule: read_fill_rule(r)?,
        transform: read_transform(r)?,
        params: GlassParams {
            size: r.read_f32_2()?,
            corner_radii: r.read_f32_4()?,
            depth: r.read_f32()?,
            refraction: r.read_f32()?,
            dispersion: r.read_f32()?,
            light: r.read_f32()?,
            angle_deg: r.read_f32()?,
            frost: r.read_f32()?,
            bevel: r.read_f32()?,
            reflection: r.read_f32()?,
        },
        is_rounded_box: r.read_bool()?,
    })
}

pub(super) fn encode_noise_spec(
    spec: &NoiseSpec,
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    let NoiseSpec {
        kind,
        transform,
        node_size,
        noise_size,
        density,
        color,
        secondary_color,
        opacity,
        blend_mode,
        seed,
    } = spec;
    write_noise_kind(out, *kind)?;
    write_transform(out, transform)?;
    out.write_f32_2(*node_size)?;
    out.write_f32_2(*noise_size)?;
    out.write_f32(*density)?;
    write_color(out, color)?;
    write_color(out, secondary_color)?;
    out.write_f32(*opacity)?;
    write_blend_mode(out, *blend_mode)?;
    out.write_u32(*seed)
}

pub(super) fn decode_noise_spec(r: &mut Reader<'_>) -> Result<NoiseSpec, ListDecodeError> {
    Ok(NoiseSpec {
        kind: read_noise_kind(r)?,
        transform: read_transform(r)?,
        node_size: r.read_f32_2()?,
        noise_size: r.read_f32_2()?,
        density: r.read_f32()?,
        color: read_color(r)?,
        secondary_color: read_color(r)?,
        opacity: r.read_f32()?,
        blend_mode: read_blend_mode(r)?,
        seed: r.read_u32()?,
    })
}
