//! Encoding and decoding of shared media tables, geometry arenas, side tables, and diagnostics.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use super::specs::{DecodeTables, EncodeTables, decode_paint, encode_paint, reserve_temp};
use super::validate::{path_points_match_verbs, pattern_cell_scale_ok};
use super::wire::{
    Reader, Writer, read_boolean_op, read_color, read_fill_rule, read_transform, write_boolean_op,
    write_color, write_fill_rule, write_transform,
};
use super::{
    ListDecodeError, ListEncodeError, MAX_BOOLEAN_DEPTH, MAX_LIST_NESTING, decode_list_at,
    encode_list_at,
};
use crate::ir::CapabilityDiagnostic;
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::charge::{
    budget_overflow_err, push_charged, reserve_charged, slot_bytes,
};
use crate::raster::display_list::{
    BooleanExpr, BooleanId, DisplayList, DisplayListBuilder, FadingFill, GlyphRun, InlineImage,
    PackedGradientStop, PaintCmd, PathData, PathId, PathVerb, ProgressiveBlurSpec, ResolvedPaint,
    RoundedOutline, TextureSpec,
};
use crate::raster::pattern_picture::PatternCell;

pub(super) struct CollectedTables<'a> {
    pub(super) inline_images: Vec<&'a InlineImage>,
    pub(super) inline_index: HashMap<usize, u32>,
    pub(super) pattern_cells: Vec<&'a Arc<PatternCell>>,
    pub(super) cell_index: HashMap<usize, u32>,
}

/// Collects unique inline images and pattern cells by backing pointer so sharing survives round trips.
pub(super) fn collect_tables<'a>(
    list: &'a DisplayList,
) -> Result<CollectedTables<'a>, ListEncodeError> {
    let mut inline_images = Vec::new();
    let mut inline_index = HashMap::new();
    let mut pattern_cells = Vec::new();
    let mut cell_index = HashMap::new();

    let mut note_paint = |paint: &'a ResolvedPaint| -> Result<(), ListEncodeError> {
        match paint {
            ResolvedPaint::Pattern { cell, start: _ } => {
                let key = Arc::as_ptr(cell) as usize;
                if let std::collections::hash_map::Entry::Vacant(slot) = cell_index.entry(key) {
                    let id = u32::try_from(pattern_cells.len()).map_err(|_| {
                        ListEncodeError::TooLarge {
                            limit: u32::MAX as usize,
                        }
                    })?;
                    slot.insert(id);
                    pattern_cells.push(cell);
                }
            }
            ResolvedPaint::Solid(_)
            | ResolvedPaint::Constant(_)
            | ResolvedPaint::LinearGradient {
                stops: _,
                transform: _,
            }
            | ResolvedPaint::RadialGradient {
                stops: _,
                transform: _,
            }
            | ResolvedPaint::AngularGradient {
                stops: _,
                transform: _,
            }
            | ResolvedPaint::DiamondGradient {
                stops: _,
                transform: _,
            }
            | ResolvedPaint::Image {
                asset_hash: _,
                node_id: _,
                scale_mode: _,
                image_transform: _,
                scaling_factor: _,
                turns: _,
                filters: _,
                is_video_poster: _,
                is_direct: _,
            } => {}
        }
        Ok(())
    };

    for cmd in &list.commands {
        match cmd {
            PaintCmd::FillPath {
                path: _,
                fill_rule: _,
                transform: _,
                node_size: _,
                paint,
                blend_mode: _,
                opacity: _,
            }
            | PaintCmd::StrokePath {
                path: _,
                fill_rule: _,
                transform: _,
                node_size: _,
                stroke: _,
                paint,
                blend_mode: _,
                opacity: _,
            }
            | PaintCmd::FillBoolean {
                bool_id: _,
                transform: _,
                node_size: _,
                paint,
                blend_mode: _,
                opacity: _,
            }
            | PaintCmd::StrokeBoolean {
                bool_id: _,
                transform: _,
                node_size: _,
                weight: _,
                align: _,
                paint,
                blend_mode: _,
                opacity: _,
            } => note_paint(paint)?,
            PaintCmd::DrawInlineImage {
                image,
                transform: _,
                node_size: _,
                blend_mode: _,
                opacity: _,
            } => {
                let key = image.rgba().as_ptr() as usize;
                if let std::collections::hash_map::Entry::Vacant(slot) = inline_index.entry(key) {
                    let id = u32::try_from(inline_images.len()).map_err(|_| {
                        ListEncodeError::TooLarge {
                            limit: u32::MAX as usize,
                        }
                    })?;
                    slot.insert(id);
                    inline_images.push(image);
                }
            }
            PaintCmd::BeginSubtree {
                cull_bounds: _,
                end_index: _,
            }
            | PaintCmd::EndSubtree
            | PaintCmd::PushClip {
                path: _,
                fill_rule: _,
                transform: _,
                inverted: _,
            }
            | PaintCmd::PopClip
            | PaintCmd::PushIsolatedLayer {
                opacity: _,
                blend_mode: _,
                layer_blur_radius: _,
                bg_blurs: _,
                bounds_hint: _,
            }
            | PaintCmd::PopIsolatedLayer
            | PaintCmd::PushPassThroughLayer {
                opacity: _,
                roi_scene_bounds: _,
            }
            | PaintCmd::PopPassThroughLayer
            | PaintCmd::PushMaskGroup {
                kind: _,
                vector_mask: _,
            }
            | PaintCmd::BeginMaskContent
            | PaintCmd::PopMaskGroup
            | PaintCmd::BackgroundBlur {
                spec: _,
                opacity: _,
            }
            | PaintCmd::Glass {
                spec: _,
                opacity: _,
            }
            | PaintCmd::ApplyNoise { spec: _ }
            | PaintCmd::DropShadow {
                source: _,
                color: _,
                offset: _,
                radius: _,
                spread: _,
                show_behind_node: _,
                blend_mode: _,
                is_layered: _,
            }
            | PaintCmd::InnerShadow {
                source: _,
                color: _,
                offset: _,
                radius: _,
                spread: _,
                blend_mode: _,
            }
            | PaintCmd::DrawSvgIcon {
                tinted_svg: _,
                transform: _,
                svg_size: _,
                node_size: _,
            } => {}
        }
    }
    for (_, fill) in &list.fading_fills {
        for (paint, _) in &fill.paints {
            note_paint(paint)?;
        }
    }

    Ok(CollectedTables {
        inline_images,
        inline_index,
        pattern_cells,
        cell_index,
    })
}

pub(super) fn encode_inline_images(
    images: &[&InlineImage],
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    out.write_len(images.len())?;
    for image in images {
        out.write_u32(image.width())?;
        out.write_u32(image.height())?;
        out.write_bytes(image.rgba())?;
    }
    Ok(())
}

pub(super) fn decode_inline_images(
    r: &mut Reader<'_>,
    budget: &RequestMemoryBudget,
) -> Result<(Vec<InlineImage>, MemoryReservation), ListDecodeError> {
    let count = r.read_count(12)?;
    let mut table_res = budget.try_reserve(0).map_err(ListDecodeError::Limit)?;
    let mut images = Vec::with_capacity(count);
    for _ in 0..count {
        let at = r.pos();
        let width = r.read_u32()?;
        let height = r.read_u32()?;
        let pixel_bytes = (u64::from(width) * u64::from(height))
            .checked_mul(4)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(ListDecodeError::Invalid {
                what: "InlineImage dimensions",
                at,
            })?;
        if width == 0 || height == 0 {
            return Err(ListDecodeError::Invalid {
                what: "InlineImage dimensions",
                at,
            });
        }
        if pixel_bytes > r.remaining() {
            return Err(ListDecodeError::Truncated { at: r.pos() });
        }
        let next = table_res
            .bytes()
            .checked_add(pixel_bytes)
            .ok_or_else(|| ListDecodeError::Limit(budget_overflow_err(budget)))?;
        table_res.resize(next).map_err(ListDecodeError::Limit)?;
        let raw = r.read_bytes(pixel_bytes)?;
        let image = InlineImage::new(width, height, raw.to_vec()).map_err(|_| {
            ListDecodeError::Invalid {
                what: "InlineImage pixels",
                at,
            }
        })?;
        images.push(image);
    }
    Ok((images, table_res))
}

pub(super) fn encode_pattern_cells(
    cells: &[&Arc<PatternCell>],
    nesting: usize,
    out: &mut Writer<'_>,
    images: &mut BTreeSet<String>,
) -> Result<(), ListEncodeError> {
    out.write_len(cells.len())?;
    for cell in cells {
        let size = cell.size;
        let shorter_side = cell.shorter_side();
        let node_id = cell.node_id();
        if !pattern_cell_scale_ok(size, shorter_side) {
            return Err(ListEncodeError::BadScale {
                node: node_id.to_owned(),
            });
        }
        if nesting >= MAX_LIST_NESTING {
            return Err(ListEncodeError::TooDeep {
                limit: MAX_LIST_NESTING,
            });
        }
        out.write_f64_2(size)?;
        out.write_f64(shorter_side)?;
        out.write_str(node_id)?;
        encode_list_at(cell.list(), nesting + 1, out, images)?;
    }
    Ok(())
}

pub(super) fn decode_pattern_cells(
    r: &mut Reader<'_>,
    nesting: usize,
    budget: &RequestMemoryBudget,
) -> Result<Vec<Arc<PatternCell>>, ListDecodeError> {
    // At least 16 (size) + 8 (shorter_side) + 4 (node_id len) = 28 bytes per cell.
    let count = r.read_count(28)?;
    let mut cells = Vec::with_capacity(count);
    for _ in 0..count {
        let at = r.pos();
        if nesting >= MAX_LIST_NESTING {
            return Err(ListDecodeError::TooDeep {
                limit: MAX_LIST_NESTING,
                at,
            });
        }
        let size = r.read_f64_2()?;
        let shorter_side = r.read_f64()?;
        if !pattern_cell_scale_ok(size, shorter_side) {
            return Err(ListDecodeError::Invalid {
                what: "pattern cell scale",
                at,
            });
        }
        let node_slice = r.read_str_slice()?;
        let _node_res = budget
            .try_reserve(node_slice.len())
            .map_err(ListDecodeError::Limit)?;
        let node_id = node_slice.to_owned();
        let list = decode_list_at(r, nesting + 1, budget)?;
        cells.push(Arc::new(PatternCell::new(
            list,
            size,
            shorter_side,
            node_id,
        )));
    }
    Ok(cells)
}

pub(super) fn encode_paths(
    paths: &[PathData],
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    out.write_len(paths.len())?;
    for path in paths {
        let PathData {
            verbs,
            points,
            bounds,
        } = path;
        out.write_len(verbs.len())?;
        for verb in verbs {
            let tag = match verb {
                PathVerb::MoveTo => 0,
                PathVerb::LineTo => 1,
                PathVerb::QuadTo => 2,
                PathVerb::CubicTo => 3,
                PathVerb::Close => 4,
            };
            out.write_u8(tag)?;
        }
        out.write_len(points.len())?;
        for &pt in points {
            out.write_f32_2(pt)?;
        }
        out.write_f32_4(*bounds)?;
    }
    Ok(())
}

pub(super) fn decode_paths(
    r: &mut Reader<'_>,
    builder: &mut DisplayListBuilder,
) -> Result<(), ListDecodeError> {
    // At least 4 (verbs len) + 4 (points len) + 16 (bounds) = 24 bytes per path.
    let count = r.read_count(24)?;
    for _ in 0..count {
        let path_at = r.pos();
        let verb_count = r.read_count(1)?;
        let verb_bytes = slot_bytes::<PathVerb>(verb_count)
            .ok_or_else(|| ListDecodeError::Limit(budget_overflow_err(&builder.budget)))?;
        let verb_res = builder
            .budget
            .try_reserve(verb_bytes)
            .map_err(ListDecodeError::Limit)?;
        let mut verbs = Vec::with_capacity(verb_count);
        for _ in 0..verb_count {
            let at = r.pos();
            let verb = match r.read_u8()? {
                0 => PathVerb::MoveTo,
                1 => PathVerb::LineTo,
                2 => PathVerb::QuadTo,
                3 => PathVerb::CubicTo,
                4 => PathVerb::Close,
                _ => {
                    return Err(ListDecodeError::Invalid {
                        what: "PathVerb",
                        at,
                    });
                }
            };
            verbs.push(verb);
        }
        let point_count = r.read_count(8)?;
        let point_bytes = slot_bytes::<[f32; 2]>(point_count)
            .ok_or_else(|| ListDecodeError::Limit(budget_overflow_err(&builder.budget)))?;
        let point_res = builder
            .budget
            .try_reserve(point_bytes)
            .map_err(ListDecodeError::Limit)?;
        let mut points = Vec::with_capacity(point_count);
        for _ in 0..point_count {
            points.push(r.read_f32_2()?);
        }
        let bounds = r.read_f32_4()?;
        let path = PathData {
            verbs,
            points,
            bounds,
        };
        if !path_points_match_verbs(&path) {
            return Err(ListDecodeError::Invalid {
                what: "PathData points do not match verbs",
                at: path_at,
            });
        }
        // Release temporary read reservations right before `push_path` charges the compacted path.
        drop(point_res);
        drop(verb_res);
        builder.push_path(path).map_err(ListDecodeError::Limit)?;
    }
    Ok(())
}

pub(super) fn encode_stops(
    stops: &[PackedGradientStop],
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    out.write_len(stops.len())?;
    for stop in stops {
        let PackedGradientStop { position, color } = stop;
        out.write_f32(*position)?;
        write_color(out, color)?;
    }
    Ok(())
}

pub(super) fn decode_stops(
    r: &mut Reader<'_>,
    builder: &mut DisplayListBuilder,
) -> Result<(), ListDecodeError> {
    let count = r.read_count(20)?;
    if count == 0 {
        return Ok(());
    }
    reserve_charged(
        &mut builder.gradient_stops,
        count,
        0,
        &builder.budget,
        &mut builder.reservation,
    )
    .map_err(ListDecodeError::Limit)?;
    for _ in 0..count {
        builder.gradient_stops.push(PackedGradientStop {
            position: r.read_f32()?,
            color: read_color(r)?,
        });
    }
    Ok(())
}

pub(super) fn encode_booleans(
    booleans: &[BooleanExpr],
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    out.write_len(booleans.len())?;
    for expr in booleans {
        encode_boolean_expr(expr, MAX_BOOLEAN_DEPTH, out)?;
    }
    Ok(())
}

pub(super) fn encode_boolean_anchors(
    anchors: &[(BooleanId, [f32; 2])],
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    out.write_len(anchors.len())?;
    for (id, anchor) in anchors {
        out.write_u32(id.0)?;
        out.write_f32_2(*anchor)?;
    }
    Ok(())
}

pub(super) fn decode_boolean_anchors(
    r: &mut Reader<'_>,
    builder: &mut DisplayListBuilder,
) -> Result<(), ListDecodeError> {
    let count = r.read_count(12)?;
    for _ in 0..count {
        let entry = (BooleanId(r.read_u32()?), r.read_f32_2()?);
        push_charged(
            &mut builder.boolean_anchors,
            entry,
            &builder.budget,
            &mut builder.reservation,
        )
        .map_err(ListDecodeError::Limit)?;
    }
    Ok(())
}

fn encode_boolean_expr(
    expr: &BooleanExpr,
    left: usize,
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    let Some(rem) = left.checked_sub(1) else {
        return Err(ListEncodeError::TooDeep {
            limit: MAX_BOOLEAN_DEPTH,
        });
    };
    match expr {
        BooleanExpr::Leaf {
            path,
            fill_rule,
            transform,
        } => {
            out.write_u8(0)?;
            out.write_u32(path.0)?;
            write_fill_rule(out, *fill_rule)?;
            write_transform(out, transform)
        }
        BooleanExpr::Combine { op, children } => {
            out.write_u8(1)?;
            write_boolean_op(out, *op)?;
            out.write_len(children.len())?;
            for child in children {
                encode_boolean_expr(child, rem, out)?;
            }
            Ok(())
        }
    }
}

pub(super) fn decode_booleans(
    r: &mut Reader<'_>,
    builder: &mut DisplayListBuilder,
) -> Result<(), ListDecodeError> {
    let count = r.read_count(1)?;
    for _ in 0..count {
        let mut scratch = builder
            .budget
            .try_reserve(0)
            .map_err(ListDecodeError::Limit)?;
        let expr = decode_boolean_expr(r, MAX_BOOLEAN_DEPTH, &builder.budget, &mut scratch)?;
        drop(scratch);
        builder.push_boolean(expr).map_err(ListDecodeError::Limit)?;
    }
    Ok(())
}

fn decode_boolean_expr(
    r: &mut Reader<'_>,
    left: usize,
    budget: &RequestMemoryBudget,
    scratch: &mut MemoryReservation,
) -> Result<BooleanExpr, ListDecodeError> {
    let at = r.pos();
    let Some(rem) = left.checked_sub(1) else {
        return Err(ListDecodeError::TooDeep {
            limit: MAX_BOOLEAN_DEPTH,
            at,
        });
    };
    match r.read_u8()? {
        0 => Ok(BooleanExpr::Leaf {
            path: PathId(r.read_u32()?),
            fill_rule: read_fill_rule(r)?,
            transform: read_transform(r)?,
        }),
        1 => {
            let op = read_boolean_op(r)?;
            let count = r.read_count(1)?;
            let add = slot_bytes::<BooleanExpr>(count)
                .ok_or_else(|| ListDecodeError::Limit(budget_overflow_err(budget)))?;
            let next = scratch
                .bytes()
                .checked_add(add)
                .ok_or_else(|| ListDecodeError::Limit(budget_overflow_err(budget)))?;
            scratch.resize(next).map_err(ListDecodeError::Limit)?;
            let mut children = Vec::with_capacity(count);
            for _ in 0..count {
                children.push(decode_boolean_expr(r, rem, budget, scratch)?);
            }
            Ok(BooleanExpr::Combine { op, children })
        }
        _ => Err(ListDecodeError::Invalid {
            what: "BooleanExpr",
            at,
        }),
    }
}

pub(super) fn encode_side_tables(
    list: &DisplayList,
    out: &mut Writer<'_>,
    tables: &mut EncodeTables<'_>,
) -> Result<(), ListEncodeError> {
    out.write_len(list.glyph_runs.len())?;
    for run in &list.glyph_runs {
        let range = run.commands();
        out.write_len(range.start)?;
        out.write_len(range.end)?;
    }

    out.write_len(list.rounded_rects.len())?;
    for (path_id, rounded) in &list.rounded_rects {
        let RoundedOutline {
            rect,
            radii,
            radii_down,
            has_cubic_corners,
            is_stroked,
        } = *rounded;
        out.write_u32(path_id.0)?;
        out.write_f32_4(rect)?;
        out.write_f32_4(radii)?;
        out.write_f32_4(radii_down)?;
        out.write_bool(has_cubic_corners)?;
        out.write_bool(is_stroked)?;
    }

    out.write_len(list.fading_fills.len())?;
    for (path_id, fill) in &list.fading_fills {
        let FadingFill {
            paints,
            node_size,
            node_transform,
        } = fill;
        out.write_u32(path_id.0)?;
        out.write_len(paints.len())?;
        for (paint, opacity) in paints {
            encode_paint(paint, out, tables)?;
            out.write_f32(*opacity)?;
        }
        out.write_f32_2(*node_size)?;
        write_transform(out, node_transform)?;
    }

    out.write_len(list.progressive_layer_blurs.len())?;
    for &(cmd, spec) in &list.progressive_layer_blurs {
        out.write_u32(cmd)?;
        encode_progressive_blur(&spec, out)?;
    }

    out.write_len(list.progressive_bg_blurs.len())?;
    for &((cmd, slot), spec) in &list.progressive_bg_blurs {
        out.write_u32(cmd)?;
        out.write_u32(slot)?;
        encode_progressive_blur(&spec, out)?;
    }

    out.write_len(list.texture_layers.len())?;
    for &(cmd, spec) in &list.texture_layers {
        out.write_u32(cmd)?;
        encode_texture_spec(&spec, out)?;
    }
    Ok(())
}

pub(super) fn decode_side_tables(
    r: &mut Reader<'_>,
    builder: &mut DisplayListBuilder,
    tables: &mut DecodeTables<'_>,
) -> Result<(), ListDecodeError> {
    let run_count = r.read_count(8)?;
    for _ in 0..run_count {
        let at = r.pos();
        let start = usize::try_from(r.read_u32()?).map_err(|_| ListDecodeError::Invalid {
            what: "GlyphRun range",
            at,
        })?;
        let end = usize::try_from(r.read_u32()?).map_err(|_| ListDecodeError::Invalid {
            what: "GlyphRun range",
            at,
        })?;
        let run = GlyphRun::from_range(start..end).map_err(ListDecodeError::Limit)?;
        builder
            .push_glyph_run(run)
            .map_err(ListDecodeError::Limit)?;
    }

    let rounded_count = r.read_count(54)?;
    if rounded_count > 0 {
        reserve_charged(
            &mut builder.rounded_rects,
            rounded_count,
            0,
            &builder.budget,
            &mut builder.reservation,
        )
        .map_err(ListDecodeError::Limit)?;
        for _ in 0..rounded_count {
            let path = PathId(r.read_u32()?);
            let rounded = RoundedOutline {
                rect: r.read_f32_4()?,
                radii: r.read_f32_4()?,
                radii_down: r.read_f32_4()?,
                has_cubic_corners: r.read_bool()?,
                is_stroked: r.read_bool()?,
            };
            builder.rounded_rects.push((path, rounded));
        }
    }

    // PathId + paint count + node_size + transform.
    let fading_count = r.read_count(40)?;
    let mut last_path = None;
    for _ in 0..fading_count {
        let entry_at = r.pos();
        let path = PathId(r.read_u32()?);
        // The builder would drop a second fill of the same path without a word.
        if last_path.is_some_and(|last| path <= last) {
            return Err(ListDecodeError::Invalid {
                what: "fading_fills not strictly ascending",
                at: entry_at,
            });
        }
        last_path = Some(path);
        // The smallest paint that may fade, an image without names, and its opacity.
        let paint_count = r.read_count(23)?;
        let mut holds = vec![reserve_temp(
            &builder.budget,
            slot_bytes::<(ResolvedPaint, f32)>(paint_count),
        )?];
        let mut paints = Vec::with_capacity(paint_count);
        for _ in 0..paint_count {
            let (paint, hold) = decode_paint(r, tables)?;
            holds.extend(hold);
            paints.push((paint, r.read_f32()?));
        }
        let fill = FadingFill {
            paints,
            node_size: r.read_f32_2()?,
            node_transform: read_transform(r)?,
        };
        drop(holds);
        builder
            .set_fading_fill(path, fill)
            .map_err(ListDecodeError::Limit)?;
    }

    let layer_blur_count = r.read_count(28)?;
    for _ in 0..layer_blur_count {
        let at = r.pos();
        let cmd = usize::try_from(r.read_u32()?).map_err(|_| ListDecodeError::Invalid {
            what: "progressive_layer_blurs command index",
            at,
        })?;
        let spec = decode_progressive_blur(r)?;
        builder
            .mark_progressive_layer_blur(cmd, spec)
            .map_err(ListDecodeError::Limit)?;
    }

    let bg_blur_count = r.read_count(32)?;
    for _ in 0..bg_blur_count {
        let at = r.pos();
        let cmd = usize::try_from(r.read_u32()?).map_err(|_| ListDecodeError::Invalid {
            what: "progressive_bg_blurs command index",
            at,
        })?;
        let slot = usize::try_from(r.read_u32()?).map_err(|_| ListDecodeError::Invalid {
            what: "progressive_bg_blurs slot",
            at,
        })?;
        let spec = decode_progressive_blur(r)?;
        builder
            .mark_progressive_bg_blur(cmd, slot, spec)
            .map_err(ListDecodeError::Limit)?;
    }

    let texture_count = r.read_count(53)?;
    for _ in 0..texture_count {
        let at = r.pos();
        let cmd = usize::try_from(r.read_u32()?).map_err(|_| ListDecodeError::Invalid {
            what: "texture_layers command index",
            at,
        })?;
        let spec = decode_texture_spec(r)?;
        builder
            .mark_texture_layer(cmd, spec)
            .map_err(ListDecodeError::Limit)?;
    }
    Ok(())
}

fn encode_progressive_blur(
    spec: &ProgressiveBlurSpec,
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    let ProgressiveBlurSpec {
        start_radius,
        end_radius,
        start,
        end,
    } = *spec;
    out.write_f32(start_radius)?;
    out.write_f32(end_radius)?;
    out.write_f32_2(start)?;
    out.write_f32_2(end)
}

fn decode_progressive_blur(r: &mut Reader<'_>) -> Result<ProgressiveBlurSpec, ListDecodeError> {
    Ok(ProgressiveBlurSpec {
        start_radius: r.read_f32()?,
        end_radius: r.read_f32()?,
        start: r.read_f32_2()?,
        end: r.read_f32_2()?,
    })
}

fn encode_texture_spec(spec: &TextureSpec, out: &mut Writer<'_>) -> Result<(), ListEncodeError> {
    let TextureSpec {
        transform,
        node_size,
        noise_size,
        radius,
        clip_to_shape,
        seed,
    } = *spec;
    write_transform(out, &transform)?;
    out.write_f32_2(node_size)?;
    out.write_f32_2(noise_size)?;
    out.write_f32(radius)?;
    out.write_bool(clip_to_shape)?;
    out.write_u32(seed)
}

fn decode_texture_spec(r: &mut Reader<'_>) -> Result<TextureSpec, ListDecodeError> {
    Ok(TextureSpec {
        transform: read_transform(r)?,
        node_size: r.read_f32_2()?,
        noise_size: r.read_f32_2()?,
        radius: r.read_f32()?,
        clip_to_shape: r.read_bool()?,
        seed: r.read_u32()?,
    })
}

pub(super) fn encode_diagnostics(
    diagnostics: &[CapabilityDiagnostic],
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    out.write_len(diagnostics.len())?;
    for diag in diagnostics {
        let CapabilityDiagnostic {
            code,
            node_id,
            message,
        } = diag;
        out.write_str(code)?;
        out.write_opt(node_id.as_ref(), |out, id| out.write_str(id))?;
        out.write_str(message)?;
    }
    Ok(())
}

pub(super) fn decode_diagnostics(
    r: &mut Reader<'_>,
    builder: &mut DisplayListBuilder,
) -> Result<(), ListDecodeError> {
    let count = r.read_count(9)?;
    for _ in 0..count {
        let code_slice = r.read_str_slice()?;
        let code_res = builder
            .budget
            .try_reserve(code_slice.len())
            .map_err(ListDecodeError::Limit)?;
        let code = code_slice.to_owned();
        let (node_id, node_res) = if r.read_bool()? {
            let s = r.read_str_slice()?;
            let res = builder
                .budget
                .try_reserve(s.len())
                .map_err(ListDecodeError::Limit)?;
            (Some(s.to_owned()), Some(res))
        } else {
            (None, None)
        };
        let msg_slice = r.read_str_slice()?;
        let msg_res = builder
            .budget
            .try_reserve(msg_slice.len())
            .map_err(ListDecodeError::Limit)?;
        let message = msg_slice.to_owned();
        drop(msg_res);
        drop(node_res);
        drop(code_res);
        // Push directly without `DiagnosticIndex` so `seal()` matches the recorded reservation.
        push_charged(
            &mut builder.diagnostics,
            CapabilityDiagnostic {
                code,
                node_id,
                message,
            },
            &builder.budget,
            &mut builder.reservation,
        )
        .map_err(ListDecodeError::Limit)?;
    }
    Ok(())
}
