//! Encoding and decoding of `NodeDetails` and its nested inspection structs.

use std::collections::BTreeMap;

use super::nodes::{grow_res, read_meta_string};
use super::wire::{
    Reader, Writer, read_blend_mode, read_color, read_corner_radii, read_image_scale_mode,
    read_stroke_align, read_stroke_cap, read_stroke_join, read_transform, write_blend_mode,
    write_color, write_corner_radii, write_image_scale_mode, write_stroke_align, write_stroke_cap,
    write_stroke_join, write_transform,
};
use super::{ListDecodeError, ListEncodeError};
use crate::ir::{
    ComponentRef, EffectDetails, EffectKindDetails, GradientShape, LetterSpacing, LineHeight,
    NodeDetails, NodeId, NodeKind, PaintDetails, PaintKindDetails, SourceSpan, StopDetails,
    StrokeDetails, TextAlign, TextAlignVertical, TypographyDetails,
};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::charge::slot_bytes;

pub(super) fn encode_node_details(
    d: &NodeDetails,
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    let NodeDetails {
        name,
        kind,
        opacity,
        blend_mode,
        clips_content,
        corner_radii,
        corner_smoothing,
        fills,
        strokes,
        effects,
        typography,
        tokens,
        styles,
        component,
        source,
    } = d;
    out.write_str(name)?;
    write_node_kind(out, *kind)?;
    out.write_f32(*opacity)?;
    write_blend_mode(out, *blend_mode)?;
    out.write_bool(*clips_content)?;
    write_corner_radii(out, corner_radii)?;
    out.write_f32(*corner_smoothing)?;

    out.write_len(fills.len())?;
    for fill in fills {
        encode_paint_details(fill, out)?;
    }
    out.write_len(strokes.len())?;
    for stroke in strokes {
        encode_stroke_details(stroke, out)?;
    }
    out.write_len(effects.len())?;
    for effect in effects {
        encode_effect_details(effect, out)?;
    }
    out.write_opt(typography.as_ref(), |out, typo| {
        encode_typography_details(typo, out)
    })?;
    encode_string_map(tokens, out)?;
    encode_string_map(styles, out)?;
    out.write_opt(component.as_ref(), |out, comp| {
        let ComponentRef { id, name } = comp;
        out.write_str(id.as_str())?;
        out.write_str(name)
    })?;
    out.write_opt(source.as_ref(), |out, span| {
        let SourceSpan {
            file,
            start_byte,
            end_byte,
            line,
            col,
        } = span;
        out.write_str(file)?;
        out.write_u64(*start_byte as u64)?;
        out.write_u64(*end_byte as u64)?;
        out.write_u32(*line)?;
        out.write_u32(*col)
    })
}

pub(super) fn decode_node_details(
    r: &mut Reader<'_>,
    metadata: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> Result<NodeDetails, ListDecodeError> {
    let name = read_meta_string(r, metadata, res)?;
    let kind = read_node_kind(r)?;
    let opacity = r.read_f32()?;
    let blend_mode = read_blend_mode(r)?;
    let clips_content = r.read_bool()?;
    let corner_radii = read_corner_radii(r)?;
    let corner_smoothing = r.read_f32()?;

    let fill_count = r.read_count(7)?;
    grow_res(res, slot_bytes::<PaintDetails>(fill_count), metadata)?;
    let mut fills = Vec::with_capacity(fill_count);
    for _ in 0..fill_count {
        fills.push(decode_paint_details(r, metadata, res)?);
    }

    let stroke_count = r.read_count(18)?;
    grow_res(res, slot_bytes::<StrokeDetails>(stroke_count), metadata)?;
    let mut strokes = Vec::with_capacity(stroke_count);
    for _ in 0..stroke_count {
        strokes.push(decode_stroke_details(r, metadata, res)?);
    }

    let effect_count = r.read_count(3)?;
    grow_res(res, slot_bytes::<EffectDetails>(effect_count), metadata)?;
    let mut effects = Vec::with_capacity(effect_count);
    for _ in 0..effect_count {
        effects.push(decode_effect_details(r, metadata, res)?);
    }

    let typography = r.read_opt(|r| decode_typography_details(r, metadata, res))?;
    let tokens = decode_string_map(r, metadata, res)?;
    let styles = decode_string_map(r, metadata, res)?;
    let component = r.read_opt(|r| {
        let id = NodeId::new(read_meta_string(r, metadata, res)?);
        let name = read_meta_string(r, metadata, res)?;
        Ok(ComponentRef { id, name })
    })?;
    let source = r.read_opt(|r| {
        let file = read_meta_string(r, metadata, res)?;
        let sb_at = r.pos();
        let start_byte = usize::try_from(r.read_u64()?).map_err(|_| ListDecodeError::Invalid {
            what: "SourceSpan start_byte",
            at: sb_at,
        })?;
        let eb_at = r.pos();
        let end_byte = usize::try_from(r.read_u64()?).map_err(|_| ListDecodeError::Invalid {
            what: "SourceSpan end_byte",
            at: eb_at,
        })?;
        let line = r.read_u32()?;
        let col = r.read_u32()?;
        Ok(SourceSpan {
            file,
            start_byte,
            end_byte,
            line,
            col,
        })
    })?;

    Ok(NodeDetails {
        name,
        kind,
        opacity,
        blend_mode,
        clips_content,
        corner_radii,
        corner_smoothing,
        fills,
        strokes,
        effects,
        typography,
        tokens,
        styles,
        component,
        source,
    })
}

fn encode_string_map(
    map: &BTreeMap<String, String>,
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    out.write_len(map.len())?;
    for (k, v) in map {
        out.write_str(k)?;
        out.write_str(v)?;
    }
    Ok(())
}

fn decode_string_map(
    r: &mut Reader<'_>,
    metadata: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> Result<BTreeMap<String, String>, ListDecodeError> {
    let count = r.read_count(8)?;
    let mut map = BTreeMap::new();
    for _ in 0..count {
        let k = read_meta_string(r, metadata, res)?;
        let v = read_meta_string(r, metadata, res)?;
        grow_res(res, Some(size_of::<(String, String)>()), metadata)?;
        map.insert(k, v);
    }
    Ok(map)
}

fn encode_paint_details(p: &PaintDetails, out: &mut Writer<'_>) -> Result<(), ListEncodeError> {
    let PaintDetails {
        visible,
        opacity,
        blend_mode,
        kind,
    } = p;
    out.write_bool(*visible)?;
    out.write_f32(*opacity)?;
    write_blend_mode(out, *blend_mode)?;
    match kind {
        PaintKindDetails::Solid { color, token } => {
            out.write_u8(0)?;
            write_color(out, color)?;
            out.write_opt(token.as_ref(), |out, t| out.write_str(t))
        }
        PaintKindDetails::Gradient {
            shape,
            stops,
            transform,
        } => {
            out.write_u8(1)?;
            let shape_tag = match shape {
                GradientShape::Linear => 0,
                GradientShape::Radial => 1,
                GradientShape::Angular => 2,
                GradientShape::Diamond => 3,
            };
            out.write_u8(shape_tag)?;
            out.write_len(stops.len())?;
            for stop in stops {
                let StopDetails {
                    position,
                    color,
                    token,
                } = stop;
                out.write_f32(*position)?;
                write_color(out, color)?;
                out.write_opt(token.as_ref(), |out, t| out.write_str(t))?;
            }
            write_transform(out, transform)
        }
        PaintKindDetails::Image { asset, scale_mode } => {
            out.write_u8(2)?;
            out.write_str(asset)?;
            write_image_scale_mode(out, *scale_mode)
        }
        PaintKindDetails::Video { poster } => {
            out.write_u8(3)?;
            out.write_opt(poster.as_ref(), |out, p| out.write_str(p))
        }
        PaintKindDetails::Pattern => out.write_u8(4),
        PaintKindDetails::Custom { name } => {
            out.write_u8(5)?;
            out.write_str(name)
        }
    }
}

fn decode_paint_details(
    r: &mut Reader<'_>,
    metadata: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> Result<PaintDetails, ListDecodeError> {
    let visible = r.read_bool()?;
    let opacity = r.read_f32()?;
    let blend_mode = read_blend_mode(r)?;
    let at = r.pos();
    let kind = match r.read_u8()? {
        0 => PaintKindDetails::Solid {
            color: read_color(r)?,
            token: r.read_opt(|r| read_meta_string(r, metadata, res))?,
        },
        1 => {
            let s_at = r.pos();
            let shape = match r.read_u8()? {
                0 => GradientShape::Linear,
                1 => GradientShape::Radial,
                2 => GradientShape::Angular,
                3 => GradientShape::Diamond,
                _ => {
                    return Err(ListDecodeError::Invalid {
                        what: "GradientShape",
                        at: s_at,
                    });
                }
            };
            let stop_count = r.read_count(21)?;
            grow_res(res, slot_bytes::<StopDetails>(stop_count), metadata)?;
            let mut stops = Vec::with_capacity(stop_count);
            for _ in 0..stop_count {
                stops.push(StopDetails {
                    position: r.read_f32()?,
                    color: read_color(r)?,
                    token: r.read_opt(|r| read_meta_string(r, metadata, res))?,
                });
            }
            let transform = read_transform(r)?;
            PaintKindDetails::Gradient {
                shape,
                stops,
                transform,
            }
        }
        2 => PaintKindDetails::Image {
            asset: read_meta_string(r, metadata, res)?,
            scale_mode: read_image_scale_mode(r)?,
        },
        3 => PaintKindDetails::Video {
            poster: r.read_opt(|r| read_meta_string(r, metadata, res))?,
        },
        4 => PaintKindDetails::Pattern,
        5 => PaintKindDetails::Custom {
            name: read_meta_string(r, metadata, res)?,
        },
        _ => {
            return Err(ListDecodeError::Invalid {
                what: "PaintKindDetails",
                at,
            });
        }
    };
    Ok(PaintDetails {
        visible,
        opacity,
        blend_mode,
        kind,
    })
}

fn encode_stroke_details(s: &StrokeDetails, out: &mut Writer<'_>) -> Result<(), ListEncodeError> {
    let StrokeDetails {
        paint,
        weight,
        align,
        cap,
        join,
        dash_pattern,
    } = s;
    encode_paint_details(paint, out)?;
    out.write_f32(*weight)?;
    write_stroke_align(out, *align)?;
    write_stroke_cap(out, *cap)?;
    write_stroke_join(out, *join)?;
    out.write_len(dash_pattern.len())?;
    for &d in dash_pattern {
        out.write_f32(d)?;
    }
    Ok(())
}

fn decode_stroke_details(
    r: &mut Reader<'_>,
    metadata: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> Result<StrokeDetails, ListDecodeError> {
    let paint = decode_paint_details(r, metadata, res)?;
    let weight = r.read_f32()?;
    let align = read_stroke_align(r)?;
    let cap = read_stroke_cap(r)?;
    let join = read_stroke_join(r)?;
    let dash_count = r.read_count(4)?;
    grow_res(res, slot_bytes::<f32>(dash_count), metadata)?;
    let mut dash_pattern = Vec::with_capacity(dash_count);
    for _ in 0..dash_count {
        dash_pattern.push(r.read_f32()?);
    }
    Ok(StrokeDetails {
        paint,
        weight,
        align,
        cap,
        join,
        dash_pattern,
    })
}

fn encode_effect_details(e: &EffectDetails, out: &mut Writer<'_>) -> Result<(), ListEncodeError> {
    let EffectDetails {
        visible,
        blend_mode,
        kind,
    } = e;
    out.write_bool(*visible)?;
    write_blend_mode(out, *blend_mode)?;
    match kind {
        EffectKindDetails::DropShadow {
            color,
            offset,
            radius,
            spread,
        } => {
            out.write_u8(0)?;
            write_color(out, color)?;
            out.write_f32_2(*offset)?;
            out.write_f32(*radius)?;
            out.write_f32(*spread)
        }
        EffectKindDetails::InnerShadow {
            color,
            offset,
            radius,
            spread,
        } => {
            out.write_u8(1)?;
            write_color(out, color)?;
            out.write_f32_2(*offset)?;
            out.write_f32(*radius)?;
            out.write_f32(*spread)
        }
        EffectKindDetails::LayerBlur { radius } => {
            out.write_u8(2)?;
            out.write_f32(*radius)
        }
        EffectKindDetails::BackgroundBlur { radius } => {
            out.write_u8(3)?;
            out.write_f32(*radius)
        }
        EffectKindDetails::Other { name } => {
            out.write_u8(4)?;
            out.write_str(name)
        }
    }
}

fn decode_effect_details(
    r: &mut Reader<'_>,
    metadata: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> Result<EffectDetails, ListDecodeError> {
    let visible = r.read_bool()?;
    let blend_mode = read_blend_mode(r)?;
    let at = r.pos();
    let kind = match r.read_u8()? {
        0 => EffectKindDetails::DropShadow {
            color: read_color(r)?,
            offset: r.read_f32_2()?,
            radius: r.read_f32()?,
            spread: r.read_f32()?,
        },
        1 => EffectKindDetails::InnerShadow {
            color: read_color(r)?,
            offset: r.read_f32_2()?,
            radius: r.read_f32()?,
            spread: r.read_f32()?,
        },
        2 => EffectKindDetails::LayerBlur {
            radius: r.read_f32()?,
        },
        3 => EffectKindDetails::BackgroundBlur {
            radius: r.read_f32()?,
        },
        4 => EffectKindDetails::Other {
            name: read_meta_string(r, metadata, res)?,
        },
        _ => {
            return Err(ListDecodeError::Invalid {
                what: "EffectKindDetails",
                at,
            });
        }
    };
    Ok(EffectDetails {
        visible,
        blend_mode,
        kind,
    })
}

fn encode_typography_details(
    t: &TypographyDetails,
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    let TypographyDetails {
        text,
        family,
        style,
        weight,
        italic,
        size,
        line_height,
        letter_spacing,
        align,
        align_vertical,
        color,
        run_count,
    } = t;
    out.write_str(text)?;
    out.write_str(family)?;
    out.write_str(style)?;
    out.write_u16(*weight)?;
    out.write_bool(*italic)?;
    out.write_f32(*size)?;
    match line_height {
        LineHeight::Auto => out.write_u8(0)?,
        LineHeight::Pixels(v) => {
            out.write_u8(1)?;
            out.write_f32(*v)?;
        }
        LineHeight::Percent(v) => {
            out.write_u8(2)?;
            out.write_f32(*v)?;
        }
    }
    match letter_spacing {
        LetterSpacing::Pixels(v) => {
            out.write_u8(0)?;
            out.write_f32(*v)?;
        }
        LetterSpacing::Percent(v) => {
            out.write_u8(1)?;
            out.write_f32(*v)?;
        }
    }
    let align_tag = match align {
        TextAlign::Left => 0,
        TextAlign::Center => 1,
        TextAlign::Right => 2,
        TextAlign::Justified => 3,
    };
    out.write_u8(align_tag)?;
    let align_v_tag = match align_vertical {
        TextAlignVertical::Top => 0,
        TextAlignVertical::Center => 1,
        TextAlignVertical::Bottom => 2,
    };
    out.write_u8(align_v_tag)?;
    out.write_opt(color.as_ref(), write_color)?;
    out.write_u64(*run_count as u64)
}

fn decode_typography_details(
    r: &mut Reader<'_>,
    metadata: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> Result<TypographyDetails, ListDecodeError> {
    let text = read_meta_string(r, metadata, res)?;
    let family = read_meta_string(r, metadata, res)?;
    let style = read_meta_string(r, metadata, res)?;
    let weight = r.read_u16()?;
    let italic = r.read_bool()?;
    let size = r.read_f32()?;
    let lh_at = r.pos();
    let line_height = match r.read_u8()? {
        0 => LineHeight::Auto,
        1 => LineHeight::Pixels(r.read_f32()?),
        2 => LineHeight::Percent(r.read_f32()?),
        _ => {
            return Err(ListDecodeError::Invalid {
                what: "LineHeight",
                at: lh_at,
            });
        }
    };
    let ls_at = r.pos();
    let letter_spacing = match r.read_u8()? {
        0 => LetterSpacing::Pixels(r.read_f32()?),
        1 => LetterSpacing::Percent(r.read_f32()?),
        _ => {
            return Err(ListDecodeError::Invalid {
                what: "LetterSpacing",
                at: ls_at,
            });
        }
    };
    let a_at = r.pos();
    let align = match r.read_u8()? {
        0 => TextAlign::Left,
        1 => TextAlign::Center,
        2 => TextAlign::Right,
        3 => TextAlign::Justified,
        _ => {
            return Err(ListDecodeError::Invalid {
                what: "TextAlign",
                at: a_at,
            });
        }
    };
    let av_at = r.pos();
    let align_vertical = match r.read_u8()? {
        0 => TextAlignVertical::Top,
        1 => TextAlignVertical::Center,
        2 => TextAlignVertical::Bottom,
        _ => {
            return Err(ListDecodeError::Invalid {
                what: "TextAlignVertical",
                at: av_at,
            });
        }
    };
    let color = r.read_opt(read_color)?;
    let rc_at = r.pos();
    let run_count = usize::try_from(r.read_u64()?).map_err(|_| ListDecodeError::Invalid {
        what: "TypographyDetails run_count",
        at: rc_at,
    })?;
    Ok(TypographyDetails {
        text,
        family,
        style,
        weight,
        italic,
        size,
        line_height,
        letter_spacing,
        align,
        align_vertical,
        color,
        run_count,
    })
}

pub(super) fn write_node_kind(out: &mut Writer<'_>, kind: NodeKind) -> Result<(), ListEncodeError> {
    let tag = match kind {
        NodeKind::Document => 0,
        NodeKind::Canvas => 1,
        NodeKind::Section => 2,
        NodeKind::Frame => 3,
        NodeKind::Group => 4,
        NodeKind::Rectangle => 5,
        NodeKind::RoundedRectangle => 6,
        NodeKind::Ellipse => 7,
        NodeKind::Line => 8,
        NodeKind::Polygon => 9,
        NodeKind::Star => 10,
        NodeKind::Vector => 11,
        NodeKind::BooleanOperation => 12,
        NodeKind::Text => 13,
        NodeKind::Component => 14,
        NodeKind::ComponentSet => 15,
        NodeKind::Instance => 16,
        NodeKind::Icon => 17,
        NodeKind::Image => 18,
        NodeKind::TextPath => 19,
        NodeKind::Slice => 20,
    };
    out.write_u8(tag)
}

pub(super) fn read_node_kind(r: &mut Reader<'_>) -> Result<NodeKind, ListDecodeError> {
    let at = r.pos();
    match r.read_u8()? {
        0 => Ok(NodeKind::Document),
        1 => Ok(NodeKind::Canvas),
        2 => Ok(NodeKind::Section),
        3 => Ok(NodeKind::Frame),
        4 => Ok(NodeKind::Group),
        5 => Ok(NodeKind::Rectangle),
        6 => Ok(NodeKind::RoundedRectangle),
        7 => Ok(NodeKind::Ellipse),
        8 => Ok(NodeKind::Line),
        9 => Ok(NodeKind::Polygon),
        10 => Ok(NodeKind::Star),
        11 => Ok(NodeKind::Vector),
        12 => Ok(NodeKind::BooleanOperation),
        13 => Ok(NodeKind::Text),
        14 => Ok(NodeKind::Component),
        15 => Ok(NodeKind::ComponentSet),
        16 => Ok(NodeKind::Instance),
        17 => Ok(NodeKind::Icon),
        18 => Ok(NodeKind::Image),
        19 => Ok(NodeKind::TextPath),
        20 => Ok(NodeKind::Slice),
        _ => Err(ListDecodeError::Invalid {
            what: "NodeKind",
            at,
        }),
    }
}
