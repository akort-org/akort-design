//! Encoding and decoding of `PaintCmd`.

use super::specs::{
    DecodeTables, EncodeTables, decode_bg_blur_spec, decode_effect_source, decode_glass_spec,
    decode_noise_spec, decode_paint, decode_stroke_spec, encode_bg_blur_spec, encode_effect_source,
    encode_glass_spec, encode_noise_spec, encode_paint, encode_stroke_spec, read_budgeted_string,
    reserve_temp,
};
use super::validate::icon_external_href;
use super::wire::{
    Reader, Writer, read_blend_mode, read_color, read_fill_rule, read_mask_kind, read_stroke_align,
    read_transform, write_blend_mode, write_color, write_fill_rule, write_mask_kind,
    write_stroke_align, write_transform,
};
use super::{ListDecodeError, ListEncodeError};
use crate::limits::MemoryReservation;
use crate::raster::display_list::charge::slot_bytes;
use crate::raster::display_list::{BgBlurSpec, BooleanId, PaintCmd, PathId};

pub(super) fn encode_cmd(
    cmd: &PaintCmd,
    out: &mut Writer<'_>,
    tables: &mut EncodeTables<'_>,
) -> Result<(), ListEncodeError> {
    match cmd {
        PaintCmd::BeginSubtree {
            cull_bounds,
            end_index,
        } => {
            out.write_u8(0)?;
            out.write_opt(cull_bounds.as_ref(), |out, rect| out.write_f32_4(*rect))?;
            out.write_u32(*end_index)
        }
        PaintCmd::EndSubtree => out.write_u8(1),
        PaintCmd::FillPath {
            path,
            fill_rule,
            transform,
            node_size,
            paint,
            blend_mode,
            opacity,
        } => {
            out.write_u8(2)?;
            out.write_u32(path.0)?;
            write_fill_rule(out, *fill_rule)?;
            write_transform(out, transform)?;
            out.write_f32_2(*node_size)?;
            encode_paint(paint, out, tables)?;
            write_blend_mode(out, *blend_mode)?;
            out.write_f32(*opacity)
        }
        PaintCmd::StrokePath {
            path,
            fill_rule,
            transform,
            node_size,
            stroke,
            paint,
            blend_mode,
            opacity,
        } => {
            out.write_u8(3)?;
            out.write_u32(path.0)?;
            write_fill_rule(out, *fill_rule)?;
            write_transform(out, transform)?;
            out.write_f32_2(*node_size)?;
            encode_stroke_spec(stroke, out)?;
            encode_paint(paint, out, tables)?;
            write_blend_mode(out, *blend_mode)?;
            out.write_f32(*opacity)
        }
        PaintCmd::PushClip {
            path,
            fill_rule,
            transform,
            inverted,
        } => {
            out.write_u8(4)?;
            out.write_u32(path.0)?;
            write_fill_rule(out, *fill_rule)?;
            write_transform(out, transform)?;
            out.write_bool(*inverted)
        }
        PaintCmd::PopClip => out.write_u8(5),
        PaintCmd::PushIsolatedLayer {
            opacity,
            blend_mode,
            layer_blur_radius,
            bg_blurs,
            bounds_hint,
        } => {
            out.write_u8(6)?;
            out.write_f32(*opacity)?;
            write_blend_mode(out, *blend_mode)?;
            out.write_opt(layer_blur_radius.as_ref(), |out, r| out.write_f32(*r))?;
            out.write_len(bg_blurs.len())?;
            for blur in bg_blurs {
                encode_bg_blur_spec(blur, out)?;
            }
            out.write_opt(bounds_hint.as_ref(), |out, rect| out.write_f32_4(*rect))
        }
        PaintCmd::PopIsolatedLayer => out.write_u8(7),
        PaintCmd::PushPassThroughLayer {
            opacity,
            roi_scene_bounds,
        } => {
            out.write_u8(8)?;
            out.write_f32(*opacity)?;
            out.write_opt(roi_scene_bounds.as_ref(), |out, rect| {
                out.write_f32_4(*rect)
            })
        }
        PaintCmd::PopPassThroughLayer => out.write_u8(9),
        PaintCmd::PushMaskGroup { kind, vector_mask } => {
            out.write_u8(10)?;
            write_mask_kind(out, *kind)?;
            out.write_opt(vector_mask.as_ref(), |out, (path, rule, ts)| {
                out.write_u32(path.0)?;
                write_fill_rule(out, *rule)?;
                write_transform(out, ts)
            })
        }
        PaintCmd::BeginMaskContent => out.write_u8(11),
        PaintCmd::PopMaskGroup => out.write_u8(12),
        PaintCmd::BackgroundBlur { spec, opacity } => {
            out.write_u8(13)?;
            encode_bg_blur_spec(spec, out)?;
            out.write_f32(*opacity)
        }
        PaintCmd::Glass { spec, opacity } => {
            out.write_u8(14)?;
            encode_glass_spec(spec, out)?;
            out.write_f32(*opacity)
        }
        PaintCmd::ApplyNoise { spec } => {
            out.write_u8(15)?;
            encode_noise_spec(spec, out)
        }
        PaintCmd::DropShadow {
            source,
            color,
            offset,
            radius,
            spread,
            show_behind_node,
            blend_mode,
            is_layered,
        } => {
            out.write_u8(16)?;
            encode_effect_source(source, out)?;
            write_color(out, color)?;
            out.write_f32_2(*offset)?;
            out.write_f32(*radius)?;
            out.write_f32(*spread)?;
            out.write_bool(*show_behind_node)?;
            write_blend_mode(out, *blend_mode)?;
            out.write_bool(*is_layered)
        }
        PaintCmd::InnerShadow {
            source,
            color,
            offset,
            radius,
            spread,
            blend_mode,
        } => {
            out.write_u8(17)?;
            encode_effect_source(source, out)?;
            write_color(out, color)?;
            out.write_f32_2(*offset)?;
            out.write_f32(*radius)?;
            out.write_f32(*spread)?;
            write_blend_mode(out, *blend_mode)
        }
        PaintCmd::FillBoolean {
            bool_id,
            transform,
            node_size,
            paint,
            blend_mode,
            opacity,
        } => {
            out.write_u8(18)?;
            out.write_u32(bool_id.0)?;
            write_transform(out, transform)?;
            out.write_f32_2(*node_size)?;
            encode_paint(paint, out, tables)?;
            write_blend_mode(out, *blend_mode)?;
            out.write_f32(*opacity)
        }
        PaintCmd::StrokeBoolean {
            bool_id,
            transform,
            node_size,
            weight,
            align,
            paint,
            blend_mode,
            opacity,
        } => {
            out.write_u8(19)?;
            out.write_u32(bool_id.0)?;
            write_transform(out, transform)?;
            out.write_f32_2(*node_size)?;
            out.write_f32(*weight)?;
            write_stroke_align(out, *align)?;
            encode_paint(paint, out, tables)?;
            write_blend_mode(out, *blend_mode)?;
            out.write_f32(*opacity)
        }
        PaintCmd::DrawSvgIcon {
            tinted_svg,
            transform,
            svg_size,
            node_size,
        } => {
            if let Some(href) = icon_external_href(tinted_svg) {
                return Err(ListEncodeError::ReadsFiles { icon: href });
            }
            out.write_u8(20)?;
            out.write_str(tinted_svg)?;
            write_transform(out, transform)?;
            out.write_f32_2(*svg_size)?;
            out.write_f32_2(*node_size)
        }
        PaintCmd::DrawInlineImage {
            image,
            transform,
            node_size,
            blend_mode,
            opacity,
        } => {
            let key = image.rgba().as_ptr() as usize;
            let idx = tables.inline_index[&key];
            out.write_u8(21)?;
            out.write_u32(idx)?;
            write_transform(out, transform)?;
            out.write_f32_2(*node_size)?;
            write_blend_mode(out, *blend_mode)?;
            out.write_f32(*opacity)
        }
    }
}

pub(super) fn decode_cmd(
    r: &mut Reader<'_>,
    tables: &mut DecodeTables<'_>,
) -> Result<(PaintCmd, Vec<MemoryReservation>), ListDecodeError> {
    let at = r.pos();
    match r.read_u8()? {
        0 => Ok((
            PaintCmd::BeginSubtree {
                cull_bounds: r.read_opt(Reader::read_f32_4)?,
                end_index: r.read_u32()?,
            },
            Vec::new(),
        )),
        1 => Ok((PaintCmd::EndSubtree, Vec::new())),
        2 => {
            let path = PathId(r.read_u32()?);
            let fill_rule = read_fill_rule(r)?;
            let transform = read_transform(r)?;
            let node_size = r.read_f32_2()?;
            let (paint, hold) = decode_paint(r, tables)?;
            let blend_mode = read_blend_mode(r)?;
            let opacity = r.read_f32()?;
            Ok((
                PaintCmd::FillPath {
                    path,
                    fill_rule,
                    transform,
                    node_size,
                    paint,
                    blend_mode,
                    opacity,
                },
                hold,
            ))
        }
        3 => {
            let path = PathId(r.read_u32()?);
            let fill_rule = read_fill_rule(r)?;
            let transform = read_transform(r)?;
            let node_size = r.read_f32_2()?;
            let (stroke, stroke_res) = decode_stroke_spec(r, tables.budget)?;
            let (paint, mut hold) = decode_paint(r, tables)?;
            hold.push(stroke_res);
            let blend_mode = read_blend_mode(r)?;
            let opacity = r.read_f32()?;
            Ok((
                PaintCmd::StrokePath {
                    path,
                    fill_rule,
                    transform,
                    node_size,
                    stroke,
                    paint,
                    blend_mode,
                    opacity,
                },
                hold,
            ))
        }
        4 => Ok((
            PaintCmd::PushClip {
                path: PathId(r.read_u32()?),
                fill_rule: read_fill_rule(r)?,
                transform: read_transform(r)?,
                inverted: r.read_bool()?,
            },
            Vec::new(),
        )),
        5 => Ok((PaintCmd::PopClip, Vec::new())),
        6 => {
            let opacity = r.read_f32()?;
            let blend_mode = read_blend_mode(r)?;
            let layer_blur_radius = r.read_opt(Reader::read_f32)?;
            // Minimum BgBlurSpec is 37 bytes (PathId + fill_rule + transform + radius + 4 flags).
            let count = r.read_count(37)?;
            let blurs_res = reserve_temp(tables.budget, slot_bytes::<BgBlurSpec>(count))?;
            let mut bg_blurs = Vec::with_capacity(count);
            for _ in 0..count {
                bg_blurs.push(decode_bg_blur_spec(r)?);
            }
            let bounds_hint = r.read_opt(Reader::read_f32_4)?;
            Ok((
                PaintCmd::PushIsolatedLayer {
                    opacity,
                    blend_mode,
                    layer_blur_radius,
                    bg_blurs,
                    bounds_hint,
                },
                vec![blurs_res],
            ))
        }
        7 => Ok((PaintCmd::PopIsolatedLayer, Vec::new())),
        8 => Ok((
            PaintCmd::PushPassThroughLayer {
                opacity: r.read_f32()?,
                roi_scene_bounds: r.read_opt(Reader::read_f32_4)?,
            },
            Vec::new(),
        )),
        9 => Ok((PaintCmd::PopPassThroughLayer, Vec::new())),
        10 => Ok((
            PaintCmd::PushMaskGroup {
                kind: read_mask_kind(r)?,
                vector_mask: r.read_opt(|r| {
                    Ok((
                        PathId(r.read_u32()?),
                        read_fill_rule(r)?,
                        read_transform(r)?,
                    ))
                })?,
            },
            Vec::new(),
        )),
        11 => Ok((PaintCmd::BeginMaskContent, Vec::new())),
        12 => Ok((PaintCmd::PopMaskGroup, Vec::new())),
        13 => Ok((
            PaintCmd::BackgroundBlur {
                spec: decode_bg_blur_spec(r)?,
                opacity: r.read_f32()?,
            },
            Vec::new(),
        )),
        14 => Ok((
            PaintCmd::Glass {
                spec: decode_glass_spec(r)?,
                opacity: r.read_f32()?,
            },
            Vec::new(),
        )),
        15 => Ok((
            PaintCmd::ApplyNoise {
                spec: decode_noise_spec(r)?,
            },
            Vec::new(),
        )),
        16 => Ok((
            PaintCmd::DropShadow {
                source: decode_effect_source(r)?,
                color: read_color(r)?,
                offset: r.read_f32_2()?,
                radius: r.read_f32()?,
                spread: r.read_f32()?,
                show_behind_node: r.read_bool()?,
                blend_mode: read_blend_mode(r)?,
                is_layered: r.read_bool()?,
            },
            Vec::new(),
        )),
        17 => Ok((
            PaintCmd::InnerShadow {
                source: decode_effect_source(r)?,
                color: read_color(r)?,
                offset: r.read_f32_2()?,
                radius: r.read_f32()?,
                spread: r.read_f32()?,
                blend_mode: read_blend_mode(r)?,
            },
            Vec::new(),
        )),
        18 => {
            let bool_id = BooleanId(r.read_u32()?);
            let transform = read_transform(r)?;
            let node_size = r.read_f32_2()?;
            let (paint, hold) = decode_paint(r, tables)?;
            let blend_mode = read_blend_mode(r)?;
            let opacity = r.read_f32()?;
            Ok((
                PaintCmd::FillBoolean {
                    bool_id,
                    transform,
                    node_size,
                    paint,
                    blend_mode,
                    opacity,
                },
                hold,
            ))
        }
        19 => {
            let bool_id = BooleanId(r.read_u32()?);
            let transform = read_transform(r)?;
            let node_size = r.read_f32_2()?;
            let weight = r.read_f32()?;
            let align = read_stroke_align(r)?;
            let (paint, hold) = decode_paint(r, tables)?;
            let blend_mode = read_blend_mode(r)?;
            let opacity = r.read_f32()?;
            Ok((
                PaintCmd::StrokeBoolean {
                    bool_id,
                    transform,
                    node_size,
                    weight,
                    align,
                    paint,
                    blend_mode,
                    opacity,
                },
                hold,
            ))
        }
        20 => {
            let svg_at = r.pos();
            let (tinted_svg, svg_res) = read_budgeted_string(r, tables.budget)?;
            if icon_external_href(&tinted_svg).is_some() {
                return Err(ListDecodeError::Invalid {
                    what: "DrawSvgIcon references external href",
                    at: svg_at,
                });
            }
            let transform = read_transform(r)?;
            let svg_size = r.read_f32_2()?;
            let node_size = r.read_f32_2()?;
            Ok((
                PaintCmd::DrawSvgIcon {
                    tinted_svg,
                    transform,
                    svg_size,
                    node_size,
                },
                vec![svg_res],
            ))
        }
        21 => {
            let idx_at = r.pos();
            let raw = r.read_u32()?;
            let idx = usize::try_from(raw).map_err(|_| ListDecodeError::Invalid {
                what: "InlineImage index",
                at: idx_at,
            })?;
            let image = tables
                .inline_images
                .get(idx)
                .ok_or(ListDecodeError::Invalid {
                    what: "InlineImage index",
                    at: idx_at,
                })?
                .clone();
            // Hand off the table's charge to `builder.push_cmd` on first reference to avoid double-counting peak memory.
            if !tables.inline_used[idx] {
                tables.inline_used[idx] = true;
                let kept = tables.inline_res.bytes().saturating_sub(image.rgba().len());
                tables
                    .inline_res
                    .resize(kept)
                    .map_err(ListDecodeError::Limit)?;
            }
            let transform = read_transform(r)?;
            let node_size = r.read_f32_2()?;
            let blend_mode = read_blend_mode(r)?;
            let opacity = r.read_f32()?;
            Ok((
                PaintCmd::DrawInlineImage {
                    image,
                    transform,
                    node_size,
                    blend_mode,
                    opacity,
                },
                Vec::new(),
            ))
        }
        _ => Err(ListDecodeError::Invalid {
            what: "PaintCmd",
            at,
        }),
    }
}
