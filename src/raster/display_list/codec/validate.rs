//! Structural, bounds, icon file-access, pattern-scale, and replay-depth validation.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use super::ListDecodeError;
use crate::raster::display_list::record_icons::icon_usvg_options;
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, BooleanId, DisplayList, DisplayListBuilder, EffectSource, PaintCmd,
    PathData, PathId, PathVerb, ResolvedPaint, StopRange,
};

/// 2^-64: smallest finite positive `shorter_side` accepted for a pattern cell.
pub(super) const MIN_PATTERN_SHORTER_SIDE: f64 = f64::from_bits(0x3BF0_0000_0000_0000);
pub(super) const MAX_PATTERN_DIMENSION: f64 = f32::MAX as f64;

pub(super) fn pattern_cell_scale_ok(size: [f64; 2], shorter_side: f64) -> bool {
    size.into_iter()
        .all(|side| side.is_finite() && side > 0.0 && side <= MAX_PATTERN_DIMENSION)
        && shorter_side.is_finite()
        && (MIN_PATTERN_SHORTER_SIDE..=MAX_PATTERN_DIMENSION).contains(&shorter_side)
}

pub(super) fn crop_bounds_ok(bounds: [f32; 4]) -> bool {
    bounds.iter().all(|v| v.is_finite()) && bounds[2] >= 0.0 && bounds[3] >= 0.0
}

pub(super) fn path_points_match_verbs(path: &PathData) -> bool {
    let mut expected: usize = 0;
    for verb in &path.verbs {
        let add = match verb {
            PathVerb::MoveTo | PathVerb::LineTo => 1,
            PathVerb::QuadTo => 2,
            PathVerb::CubicTo => 3,
            PathVerb::Close => 0,
        };
        let Some(next) = expected.checked_add(add) else {
            return false;
        };
        expected = next;
    }
    expected == path.points.len()
}

/// Parses `tinted_svg` with replay options and a non-reading resolver, returning any external `href`.
pub(super) fn icon_external_href(tinted_svg: &str) -> Option<String> {
    let asked: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let capture = Arc::clone(&asked);
    let options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
            resolve_string: Box::new(move |href: &str, _opts: &usvg::Options<'_>| {
                let mut slot = capture.lock().unwrap_or_else(PoisonError::into_inner);
                if slot.is_none() {
                    *slot = Some(href.to_owned());
                }
                None
            }),
        },
        ..icon_usvg_options()
    };
    let _ = usvg::Tree::from_str(tinted_svg, &options);
    asked.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn check_path(id: PathId, paths_len: usize, at: usize) -> Result<(), ListDecodeError> {
    let ok = usize::try_from(id.0).is_ok_and(|idx| idx < paths_len);
    if !ok {
        return Err(ListDecodeError::Invalid {
            what: "PathId out of range",
            at,
        });
    }
    Ok(())
}

fn check_bool_id(id: BooleanId, booleans_len: usize, at: usize) -> Result<(), ListDecodeError> {
    let ok = usize::try_from(id.0).is_ok_and(|idx| idx < booleans_len);
    if !ok {
        return Err(ListDecodeError::Invalid {
            what: "BooleanId out of range",
            at,
        });
    }
    Ok(())
}

fn check_stops(range: StopRange, stops_len: usize, at: usize) -> Result<(), ListDecodeError> {
    let ok = usize::try_from(range.start)
        .ok()
        .zip(usize::try_from(range.len).ok())
        .and_then(|(s, l)| s.checked_add(l))
        .is_some_and(|end| end <= stops_len);
    if !ok {
        return Err(ListDecodeError::Invalid {
            what: "StopRange out of range",
            at,
        });
    }
    Ok(())
}

fn check_paint(paint: &ResolvedPaint, stops_len: usize, at: usize) -> Result<(), ListDecodeError> {
    match paint {
        ResolvedPaint::LinearGradient { stops, .. }
        | ResolvedPaint::RadialGradient { stops, .. }
        | ResolvedPaint::AngularGradient { stops, .. }
        | ResolvedPaint::DiamondGradient { stops, .. } => check_stops(*stops, stops_len, at),
        ResolvedPaint::Solid(_)
        | ResolvedPaint::Constant(_)
        | ResolvedPaint::Image { .. }
        | ResolvedPaint::Pattern { .. } => Ok(()),
    }
}

fn check_effect_source(
    source: EffectSource,
    paths_len: usize,
    booleans_len: usize,
    at: usize,
) -> Result<(), ListDecodeError> {
    match source {
        EffectSource::Path { path, .. } | EffectSource::RoundRect { path, .. } => {
            check_path(path, paths_len, at)
        }
        EffectSource::SpreadPath {
            path, spread_path, ..
        } => {
            check_path(path, paths_len, at)?;
            check_path(spread_path, paths_len, at)
        }
        EffectSource::Boolean(id) => check_bool_id(id, booleans_len, at),
        EffectSource::SpreadBoolean { own, cast } => {
            check_bool_id(own, booleans_len, at)?;
            check_bool_id(cast, booleans_len, at)
        }
    }
}

fn check_bg_blur(
    spec: &BgBlurSpec,
    paths_len: usize,
    booleans_len: usize,
    at: usize,
) -> Result<(), ListDecodeError> {
    check_path(spec.path, paths_len, at)?;
    if let Some(cut) = spec.cut {
        check_effect_source(cut, paths_len, booleans_len, at)?;
    }
    Ok(())
}

fn check_boolean_paths(
    expr: &BooleanExpr,
    paths_len: usize,
    at: usize,
) -> Result<(), ListDecodeError> {
    let mut stack = vec![expr];
    while let Some(node) = stack.pop() {
        match node {
            BooleanExpr::Leaf { path, .. } => check_path(*path, paths_len, at)?,
            BooleanExpr::Combine { children, .. } => stack.extend(children.iter()),
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum OpenFrame {
    Subtree { end: u32 },
    Clip,
    IsolatedLayer,
    PassThroughLayer,
    MaskGroup { seen_content: bool },
}

/// Validates indices, nesting, side tables, and recorder invariants on a decoded builder.
pub(super) fn validate_builder(
    builder: &DisplayListBuilder,
    at: usize,
) -> Result<(), ListDecodeError> {
    let paths_len = builder.paths.len();
    let stops_len = builder.gradient_stops.len();
    let booleans_len = builder.booleans.len();
    let cmds = &builder.commands;

    for expr in &builder.booleans {
        check_boolean_paths(expr, paths_len, at)?;
    }

    let anchors = &builder.boolean_anchors;
    if !anchors.windows(2).all(|pair| pair[0].0.0 < pair[1].0.0) {
        return Err(ListDecodeError::Invalid {
            what: "boolean_anchors not strictly ascending",
            at,
        });
    }
    for (id, _) in anchors {
        check_bool_id(*id, booleans_len, at)?;
    }

    let mut open: Vec<OpenFrame> = Vec::new();
    for (idx, cmd) in cmds.iter().enumerate() {
        match cmd {
            PaintCmd::BeginSubtree { end_index, .. } => {
                let end = usize::try_from(*end_index).map_err(|_| ListDecodeError::Invalid {
                    what: "BeginSubtree end_index",
                    at,
                })?;
                if end <= idx || end >= cmds.len() {
                    return Err(ListDecodeError::Invalid {
                        what: "BeginSubtree end_index",
                        at,
                    });
                }
                open.push(OpenFrame::Subtree { end: *end_index });
            }
            PaintCmd::EndSubtree => match open.pop() {
                Some(OpenFrame::Subtree { end }) if end as usize == idx => {}
                _ => {
                    return Err(ListDecodeError::Invalid {
                        what: "unmatched EndSubtree",
                        at,
                    });
                }
            },
            PaintCmd::FillPath { path, paint, .. } | PaintCmd::StrokePath { path, paint, .. } => {
                check_path(*path, paths_len, at)?;
                check_paint(paint, stops_len, at)?;
            }
            PaintCmd::PushClip { path, .. } => {
                check_path(*path, paths_len, at)?;
                open.push(OpenFrame::Clip);
            }
            PaintCmd::PopClip => {
                if !matches!(open.pop(), Some(OpenFrame::Clip)) {
                    return Err(ListDecodeError::Invalid {
                        what: "unmatched PopClip",
                        at,
                    });
                }
            }
            PaintCmd::PushIsolatedLayer { bg_blurs, .. } => {
                for blur in bg_blurs {
                    check_bg_blur(blur, paths_len, booleans_len, at)?;
                }
                open.push(OpenFrame::IsolatedLayer);
            }
            PaintCmd::PopIsolatedLayer => {
                if !matches!(open.pop(), Some(OpenFrame::IsolatedLayer)) {
                    return Err(ListDecodeError::Invalid {
                        what: "unmatched PopIsolatedLayer",
                        at,
                    });
                }
            }
            PaintCmd::PushPassThroughLayer { .. } => open.push(OpenFrame::PassThroughLayer),
            PaintCmd::PopPassThroughLayer => {
                if !matches!(open.pop(), Some(OpenFrame::PassThroughLayer)) {
                    return Err(ListDecodeError::Invalid {
                        what: "unmatched PopPassThroughLayer",
                        at,
                    });
                }
            }
            PaintCmd::PushMaskGroup { vector_mask, .. } => {
                if let Some((path, ..)) = vector_mask {
                    check_path(*path, paths_len, at)?;
                }
                open.push(OpenFrame::MaskGroup {
                    seen_content: false,
                });
            }
            PaintCmd::BeginMaskContent => match open.last_mut() {
                Some(OpenFrame::MaskGroup { seen_content }) if !*seen_content => {
                    *seen_content = true;
                }
                _ => {
                    return Err(ListDecodeError::Invalid {
                        what: "unexpected BeginMaskContent",
                        at,
                    });
                }
            },
            PaintCmd::PopMaskGroup => {
                if !matches!(
                    open.pop(),
                    Some(OpenFrame::MaskGroup { seen_content: true })
                ) {
                    return Err(ListDecodeError::Invalid {
                        what: "unmatched PopMaskGroup",
                        at,
                    });
                }
            }
            PaintCmd::BackgroundBlur { spec, .. } => {
                check_bg_blur(spec, paths_len, booleans_len, at)?;
            }
            PaintCmd::Glass { spec, .. } => check_path(spec.path, paths_len, at)?,
            PaintCmd::ApplyNoise { .. }
            | PaintCmd::DrawSvgIcon { .. }
            | PaintCmd::DrawInlineImage { .. } => {}
            PaintCmd::DropShadow { source, .. } | PaintCmd::InnerShadow { source, .. } => {
                check_effect_source(*source, paths_len, booleans_len, at)?;
            }
            PaintCmd::FillBoolean { bool_id, paint, .. }
            | PaintCmd::StrokeBoolean { bool_id, paint, .. } => {
                check_bool_id(*bool_id, booleans_len, at)?;
                check_paint(paint, stops_len, at)?;
            }
        }
    }
    if !open.is_empty() {
        return Err(ListDecodeError::Invalid {
            what: "unclosed scope in commands",
            at,
        });
    }

    if !builder.glyph_runs_fit() {
        return Err(ListDecodeError::Invalid {
            what: "glyph_runs do not fit commands",
            at,
        });
    }
    if !builder.rounded_rects_fit() {
        return Err(ListDecodeError::Invalid {
            what: "rounded_rects do not fit paths",
            at,
        });
    }

    if !builder
        .fading_fills
        .windows(2)
        .all(|pair| pair[0].0 < pair[1].0)
    {
        return Err(ListDecodeError::Invalid {
            what: "fading_fills not strictly ascending",
            at,
        });
    }
    for (path_id, fill) in &builder.fading_fills {
        check_path(*path_id, paths_len, at)?;
        for (paint, _) in &fill.paints {
            match paint {
                ResolvedPaint::LinearGradient { .. }
                | ResolvedPaint::RadialGradient { .. }
                | ResolvedPaint::AngularGradient { .. }
                | ResolvedPaint::DiamondGradient { .. }
                | ResolvedPaint::Image { .. } => check_paint(paint, stops_len, at)?,
                ResolvedPaint::Solid(_)
                | ResolvedPaint::Constant(_)
                | ResolvedPaint::Pattern { .. } => {
                    return Err(ListDecodeError::Invalid {
                        what: "fading_fill paint must be a gradient or an image",
                        at,
                    });
                }
            }
        }
    }

    if !builder
        .progressive_layer_blurs
        .windows(2)
        .all(|pair| pair[0].0 < pair[1].0)
    {
        return Err(ListDecodeError::Invalid {
            what: "progressive_layer_blurs not strictly ascending",
            at,
        });
    }
    for (cmd_idx, _) in &builder.progressive_layer_blurs {
        let is_layer = usize::try_from(*cmd_idx)
            .ok()
            .and_then(|idx| cmds.get(idx))
            .is_some_and(|cmd| matches!(cmd, PaintCmd::PushIsolatedLayer { .. }));
        if !is_layer {
            return Err(ListDecodeError::Invalid {
                what: "progressive_layer_blur target is not PushIsolatedLayer",
                at,
            });
        }
    }

    if !builder
        .progressive_bg_blurs
        .windows(2)
        .all(|pair| pair[0].0 < pair[1].0)
    {
        return Err(ListDecodeError::Invalid {
            what: "progressive_bg_blurs not strictly ascending",
            at,
        });
    }
    for ((cmd_idx, slot), _) in &builder.progressive_bg_blurs {
        let valid = usize::try_from(*cmd_idx)
            .ok()
            .and_then(|idx| cmds.get(idx))
            .is_some_and(|cmd| match cmd {
                PaintCmd::PushIsolatedLayer { bg_blurs, .. } => {
                    usize::try_from(*slot).is_ok_and(|s| s < bg_blurs.len())
                }
                PaintCmd::BackgroundBlur { .. } => *slot == 0,
                _ => false,
            });
        if !valid {
            return Err(ListDecodeError::Invalid {
                what: "progressive_bg_blur target invalid",
                at,
            });
        }
    }

    if !builder
        .texture_layers
        .windows(2)
        .all(|pair| pair[0].0 < pair[1].0)
    {
        return Err(ListDecodeError::Invalid {
            what: "texture_layers not strictly ascending",
            at,
        });
    }
    for (cmd_idx, _) in &builder.texture_layers {
        let is_layer = usize::try_from(*cmd_idx)
            .ok()
            .and_then(|idx| cmds.get(idx))
            .is_some_and(|cmd| matches!(cmd, PaintCmd::PushIsolatedLayer { .. }));
        if !is_layer {
            return Err(ListDecodeError::Invalid {
                what: "texture_layer target is not PushIsolatedLayer",
                at,
            });
        }
    }

    Ok(())
}

/// Height of `expr` (a `Leaf` is 1); `None` as soon as `left` is exhausted.
pub(super) fn boolean_height(expr: &BooleanExpr, left: usize) -> Option<usize> {
    let rem = left.checked_sub(1)?;
    match expr {
        BooleanExpr::Leaf { .. } => Some(1),
        BooleanExpr::Combine { children, .. } => {
            let mut max_child = 0_usize;
            for child in children {
                max_child = max_child.max(boolean_height(child, rem)?);
            }
            Some(1 + max_child)
        }
    }
}

/// Maximum recursive replay depth of `list`; `None` as soon as `left` is exhausted.
pub(super) fn replay_depth(list: &DisplayList, left: usize) -> Option<usize> {
    let mut cell_memo = HashMap::new();
    replay_depth_inner(list, left, &mut cell_memo)
}

fn replay_depth_inner(
    list: &DisplayList,
    left: usize,
    cell_memo: &mut HashMap<usize, usize>,
) -> Option<usize> {
    let mut max_depth = 0_usize;

    let underlay_depth = if let Some(underlay) = list.underlay.as_deref() {
        let rem = left.checked_sub(1)?;
        let depth = replay_depth_inner(underlay, rem, cell_memo)?;
        max_depth = max_depth.max(1 + depth);
        depth
    } else {
        0
    };

    let mut bool_heights: Vec<Option<usize>> = vec![None; list.booleans.len()];
    // Each entry tracks max non-backdrop depth inside an open recursive layer; slot 0 is the root.
    let mut layer_stack: Vec<(bool, usize)> = vec![(false, underlay_depth)];
    let mut open_recursive = 0_usize;

    let note_non_backdrop = |layer_stack: &mut Vec<(bool, usize)>, item_depth: usize| {
        if let Some((_, below)) = layer_stack.last_mut() {
            *below = (*below).max(item_depth);
        }
    };

    let max_backdrop = |layer_stack: &[(bool, usize)]| -> usize {
        layer_stack.iter().map(|&(_, d)| d).max().unwrap_or(0)
    };

    for (idx, cmd) in list.commands.iter().enumerate() {
        match cmd {
            PaintCmd::PushIsolatedLayer {
                layer_blur_radius,
                bg_blurs,
                ..
            } => {
                if !bg_blurs.is_empty() {
                    let backdrop = max_backdrop(&layer_stack);
                    let total = open_recursive.checked_add(1)?.checked_add(backdrop)?;
                    if total > left {
                        return None;
                    }
                    max_depth = max_depth.max(total);
                    for blur in bg_blurs {
                        if let Some(cut) = blur.cut {
                            let rem = left.checked_sub(open_recursive)?;
                            let h = source_height(list, cut, rem, &mut bool_heights)?;
                            max_depth = max_depth.max(open_recursive + h);
                        }
                    }
                }
                let is_recursive = layer_blur_radius.is_some()
                    || list.progressive_layer_blur(idx).is_some()
                    || list.texture_layer(idx).is_some();
                if is_recursive {
                    open_recursive = open_recursive.checked_add(1)?;
                    if open_recursive > left {
                        return None;
                    }
                    max_depth = max_depth.max(open_recursive);
                    layer_stack.push((true, 0));
                } else {
                    layer_stack.push((false, 0));
                }
            }
            PaintCmd::PopIsolatedLayer => {
                if let Some((was_recursive, inner_below)) = layer_stack.pop() {
                    let contribution = if was_recursive {
                        open_recursive = open_recursive.saturating_sub(1);
                        1 + inner_below
                    } else {
                        inner_below
                    };
                    note_non_backdrop(&mut layer_stack, contribution);
                }
            }
            PaintCmd::FillPath { paint, .. } | PaintCmd::StrokePath { paint, .. } => {
                if let ResolvedPaint::Pattern { cell, .. } = paint {
                    let rem = left.checked_sub(open_recursive)?.checked_sub(1)?;
                    let cell_d = cached_cell_depth(cell, rem, cell_memo)?;
                    let contribution = 1 + cell_d;
                    max_depth = max_depth.max(open_recursive + contribution);
                    note_non_backdrop(&mut layer_stack, contribution);
                }
            }
            PaintCmd::FillBoolean { bool_id, paint, .. }
            | PaintCmd::StrokeBoolean { bool_id, paint, .. } => {
                let rem = left.checked_sub(open_recursive)?;
                let h = cached_bool_height(list, *bool_id, rem, &mut bool_heights)?;
                max_depth = max_depth.max(open_recursive + h);
                note_non_backdrop(&mut layer_stack, h);
                if let ResolvedPaint::Pattern { cell, .. } = paint {
                    let cell_rem = rem.checked_sub(1)?;
                    let cell_d = cached_cell_depth(cell, cell_rem, cell_memo)?;
                    let contribution = 1 + cell_d;
                    max_depth = max_depth.max(open_recursive + contribution);
                    note_non_backdrop(&mut layer_stack, contribution);
                }
            }
            PaintCmd::DropShadow { source, .. } | PaintCmd::InnerShadow { source, .. } => {
                let rem = left.checked_sub(open_recursive)?;
                let h = source_height(list, *source, rem, &mut bool_heights)?;
                max_depth = max_depth.max(open_recursive + h);
                note_non_backdrop(&mut layer_stack, h);
            }
            PaintCmd::BackgroundBlur { spec, .. } => {
                let backdrop = max_backdrop(&layer_stack);
                let total = open_recursive.checked_add(1)?.checked_add(backdrop)?;
                if total > left {
                    return None;
                }
                max_depth = max_depth.max(total);
                if let Some(cut) = spec.cut {
                    let rem = left.checked_sub(open_recursive)?;
                    let h = source_height(list, cut, rem, &mut bool_heights)?;
                    max_depth = max_depth.max(open_recursive + h);
                }
            }
            PaintCmd::Glass { .. } => {
                let backdrop = max_backdrop(&layer_stack);
                let total = open_recursive.checked_add(1)?.checked_add(backdrop)?;
                if total > left {
                    return None;
                }
                max_depth = max_depth.max(total);
            }
            PaintCmd::BeginSubtree { .. }
            | PaintCmd::EndSubtree
            | PaintCmd::PushClip { .. }
            | PaintCmd::PopClip
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PopPassThroughLayer
            | PaintCmd::PushMaskGroup { .. }
            | PaintCmd::BeginMaskContent
            | PaintCmd::PopMaskGroup
            | PaintCmd::ApplyNoise { .. }
            | PaintCmd::DrawSvgIcon { .. }
            | PaintCmd::DrawInlineImage { .. } => {}
        }
    }

    Some(max_depth)
}

/// Height of the highest Boolean of `source`; 0 for paths.
fn source_height(
    list: &DisplayList,
    source: EffectSource,
    rem: usize,
    cache: &mut [Option<usize>],
) -> Option<usize> {
    match source {
        EffectSource::Path { .. }
        | EffectSource::RoundRect { .. }
        | EffectSource::SpreadPath { .. } => Some(0),
        EffectSource::Boolean(id) => cached_bool_height(list, id, rem, cache),
        EffectSource::SpreadBoolean { own, cast } => {
            let own = cached_bool_height(list, own, rem, cache)?;
            Some(own.max(cached_bool_height(list, cast, rem, cache)?))
        }
    }
}

fn cached_bool_height(
    list: &DisplayList,
    id: BooleanId,
    rem: usize,
    cache: &mut [Option<usize>],
) -> Option<usize> {
    let idx = usize::try_from(id.0).ok()?;
    if let Some(Some(height)) = cache.get(idx) {
        return (*height <= rem).then_some(*height);
    }
    let expr = list.boolean(id)?;
    let height = boolean_height(expr, rem)?;
    if let Some(slot) = cache.get_mut(idx) {
        *slot = Some(height);
    }
    Some(height)
}

fn cached_cell_depth(
    cell: &Arc<crate::raster::pattern_picture::PatternCell>,
    rem: usize,
    memo: &mut HashMap<usize, usize>,
) -> Option<usize> {
    let key = Arc::as_ptr(cell) as usize;
    if let Some(&depth) = memo.get(&key) {
        return (depth <= rem).then_some(depth);
    }
    let depth = replay_depth_inner(cell.list(), rem, memo)?;
    memo.insert(key, depth);
    Some(depth)
}
