//! Lookups and checks behind the command dispatch.

use crate::error::{DesignError, DesignResult};
use crate::raster::display_list::{
    BooleanExpr, BooleanId, DisplayList, EffectSource, PaintCmd, PathId,
};
use crate::raster::gpu::flatten::Outline;

/// The path with the rounded rect it was built from; strokes take [`Outline::cubic`] of it.
pub(in crate::raster::gpu) fn path_data(dl: &DisplayList, id: PathId) -> DesignResult<Outline<'_>> {
    let missing = || DesignError::Internal(format!("display list has no path {}", id.0));
    let path = dl.path(id).ok_or_else(missing)?;
    Ok(Outline::new(path, dl.rounded_rect(id)))
}

pub(in crate::raster::gpu) fn boolean_expr(
    dl: &DisplayList,
    id: BooleanId,
) -> DesignResult<&BooleanExpr> {
    dl.boolean(id).ok_or_else(|| {
        DesignError::Internal(format!("display list has no boolean expression {}", id.0))
    })
}

pub(super) fn check_source(dl: &DisplayList, source: &EffectSource) -> DesignResult<()> {
    match source {
        EffectSource::Path { path, .. } | EffectSource::RoundRect { path, .. } => {
            path_data(dl, *path).map(|_| ())
        }
        EffectSource::Boolean(id) => boolean_expr(dl, *id).map(|_| ()),
        EffectSource::SpreadBoolean { own, cast } => {
            boolean_expr(dl, *own)?;
            boolean_expr(dl, *cast).map(|_| ())
        }
        EffectSource::SpreadPath {
            path, spread_path, ..
        } => {
            path_data(dl, *path)?;
            // A recorder leaves such an outline out, and as a caster it would silently drop the shadow.
            if path_data(dl, *spread_path)?.is_empty() {
                return Err(DesignError::Internal(format!(
                    "spread path {} is empty",
                    spread_path.0
                )));
            }
            Ok(())
        }
    }
}

pub(super) fn malformed(idx: usize, what: &str) -> DesignError {
    DesignError::Internal(format!("malformed display list at command {idx}: {what}"))
}

pub(super) fn subtree_end(dl: &DisplayList, idx: usize, end_index: u32) -> DesignResult<usize> {
    usize::try_from(end_index)
        .ok()
        .filter(|&end| end > idx && matches!(dl.commands.get(end), Some(PaintCmd::EndSubtree)))
        .ok_or_else(|| malformed(idx, "BeginSubtree has no valid end_index"))
}

/// Whether what `cmd` draws depends on pixels around it that are drawn already.
pub(in crate::raster::gpu) fn reads_around(cmd: &PaintCmd) -> bool {
    match cmd {
        PaintCmd::BackgroundBlur { .. } | PaintCmd::Glass { .. } => true,
        PaintCmd::PushIsolatedLayer { bg_blurs, .. } => !bg_blurs.is_empty(),
        _ => false,
    }
}

/// Index just past the pop that matches the layer push at `push_idx`.
pub(super) fn index_after_layer(dl: &DisplayList, push_idx: usize) -> DesignResult<usize> {
    // Which of the three kinds of layers a command opens or closes.
    let kind = |cmd: &PaintCmd| match cmd {
        PaintCmd::PushIsolatedLayer { .. } => Some((0, true)),
        PaintCmd::PopIsolatedLayer => Some((0, false)),
        PaintCmd::PushPassThroughLayer { .. } => Some((1, true)),
        PaintCmd::PopPassThroughLayer => Some((1, false)),
        PaintCmd::PushMaskGroup { .. } => Some((2, true)),
        PaintCmd::PopMaskGroup => Some((2, false)),
        _ => None,
    };
    let pushed = dl.commands.get(push_idx).and_then(kind);
    let mut depth = 0_usize;
    for (idx, cmd) in dl.commands.iter().enumerate().skip(push_idx) {
        match kind(cmd) {
            Some((other, _)) if pushed.is_none_or(|(pushed, _)| pushed != other) => continue,
            Some((_, true)) => depth += 1,
            Some((_, false)) => depth = depth.saturating_sub(1),
            None => continue,
        }
        if depth == 0 {
            return Ok(idx + 1);
        }
    }
    Err(malformed(push_idx, "layer push is never popped"))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use tiny_skia::{PathBuilder, Rect};

    use super::super::tests::{Rig, clip, cpu_render, fill, list};
    use super::*;
    use crate::ir::{BlendMode, ColorRgba, Transform2D};
    use crate::raster::display_list::{
        BgBlurSpec, DisplayListBuilder, PathFillRule, ResolvedPaint,
    };
    use crate::raster::gpu::readback::ensure_healthy;

    const RULE: PathFillRule = PathFillRule::NonZero;

    #[test]
    fn glass_and_spread_outlines_match_the_cpu() {
        let identity = Transform2D::identity();
        let solid = |b: &mut DisplayListBuilder, xywh: [f32; 4], color| {
            let [x, y, w, h] = xywh;
            let rect = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h).unwrap());
            let path = b.push_tiny_skia_path(&rect).unwrap();
            let mut cmd = fill(path);
            if let PaintCmd::FillPath { paint, .. } = &mut cmd {
                *paint = ResolvedPaint::Solid(color);
            }
            b.push_cmd(cmd).unwrap();
            path
        };
        let (red, blue) = (
            ColorRgba::new(1.0, 0.0, 0.0, 1.0),
            ColorRgba::new(0.0, 0.0, 1.0, 1.0),
        );
        let glass = |path| BgBlurSpec {
            path,
            fill_rule: RULE,
            transform: identity,
            radius: 4.0,
            is_rect: true,
            is_in_round_clip: false,
            clip_shadow: None,
            cut: None,
            ink: None,
        };
        let clipped_glass = |isolated: bool| {
            list(|b| {
                let left = solid(b, [0.0, 0.0, 16.0, 21.0], red);
                solid(b, [16.0, 0.0, 8.0, 21.0], blue);
                let all = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 37.0, 21.0).unwrap());
                let all = b.push_tiny_skia_path(&all).unwrap();
                b.push_cmd(clip(left)).unwrap();
                let blur = glass(all);
                let commands = if isolated {
                    let layer = PaintCmd::PushIsolatedLayer {
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        layer_blur_radius: None,
                        bg_blurs: vec![blur],
                        bounds_hint: None,
                    };
                    vec![layer, PaintCmd::PopIsolatedLayer]
                } else {
                    let opacity = 1.0;
                    vec![PaintCmd::BackgroundBlur {
                        spec: blur,
                        opacity,
                    }]
                };
                for cmd in commands.into_iter().chain([PaintCmd::PopClip]) {
                    b.push_cmd(cmd).unwrap();
                }
            })
        };
        let over_gap = list(|b| {
            solid(b, [0.0, 0.0, 12.0, 21.0], red);
            let right = solid(b, [17.0, 0.0, 20.0, 21.0], blue);
            b.push_cmd(clip(right)).unwrap();
            b.push_cmd(PaintCmd::PopClip).unwrap();
            let all = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 37.0, 21.0).unwrap());
            let spec = glass(b.push_tiny_skia_path(&all).unwrap());
            b.push_cmd(PaintCmd::BackgroundBlur { spec, opacity: 1.0 })
                .unwrap();
        });
        let spread = list(|b| {
            let own = PathBuilder::from_rect(Rect::from_xywh(10.0, 6.0, 14.0, 8.0).unwrap());
            let cast =
                PathBuilder::from_oval(Rect::from_xywh(7.0, 3.0, 20.0, 14.0).unwrap()).unwrap();
            let source = EffectSource::SpreadPath {
                path: b.push_tiny_skia_path(&own).unwrap(),
                spread_path: b.push_tiny_skia_path(&cast).unwrap(),
                fill_rule: RULE,
                transform: identity,
            };
            b.push_cmd(PaintCmd::DropShadow {
                source,
                color: blue,
                offset: [1.0, 1.0],
                radius: 2.0,
                spread: 3.0,
                show_behind_node: false,
                blend_mode: BlendMode::Normal,
                is_layered: false,
            })
            .unwrap();
        });
        let scenes = [
            ("clipped glass", clipped_glass(false)),
            ("clipped glass behind a layer", clipped_glass(true)),
            ("glass over a gap", over_gap),
            ("spread outline", spread),
        ];
        let mut rig = Rig::new("glass_and_spread_outlines_match_the_cpu");
        for (name, dl) in &scenes {
            let cpu = cpu_render(dl, None).unwrap();
            assert!(cpu.iter().any(|byte| *byte > 0), "{name}");
            let Some(rig) = &mut rig else { continue };
            let (gpu, _) = rig.render(dl, None).unwrap();
            // Colours of nearly transparent pixels are noise, so they are compared as they show.
            let shown = |px: &[u8; 4], at: usize| i32::from(px[at]) * i32::from(px[3]) / 255;
            let worst = gpu
                .as_chunks::<4>()
                .0
                .iter()
                .zip(cpu.as_chunks::<4>().0.iter())
                .map(|(g, c)| {
                    let colors = (0..3).map(|at| (shown(g, at) - shown(c, at)).abs());
                    colors.fold((i32::from(g[3]) - i32::from(c[3])).abs(), i32::max)
                })
                .max();
            // 4x MSAA at 2x supersampling quantizes curved outlines in steps of ~16/255 vs analytic CPU AA.
            assert!(worst <= Some(16), "{name}: {worst:?}");
        }
        if let Some(rig) = &rig {
            ensure_healthy(&rig.ctx).unwrap();
        }
    }
}
