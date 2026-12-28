//! Recording helpers for Figma `NOISE` and `TEXTURE` (`GRAIN`) effects.

use crate::error::DesignResult;
use crate::ir::{BlendMode, ColorRgba, EffectKind, NodeRecord, NoiseEffectKind};
use crate::raster::exact::noise_field::{
    MAX_EXACT_SEED_F32, MAX_NOISE_SIZE, MAX_TEXTURE_RADIUS, MAX_TEXTURE_STACK_DEPTH,
    MIN_NOISE_SIZE, NoiseKind, noise_and_texture_enabled, noise_approximated_diag,
};

use super::super::record_ctx::RecordContext;
use super::super::{NoiseSpec, PaintCmd, TextureSpec};
use super::NodeFrame;
use super::blurred_group::needs_backdrop;
use super::isolation::plain_layer;

fn sanitize_color(
    ctx: &mut RecordContext<'_>,
    node_id: &str,
    c: ColorRgba,
    label: &str,
) -> DesignResult<ColorRgba> {
    let clamp = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    let clean = ColorRgba::new(clamp(c.r), clamp(c.g), clamp(c.b), clamp(c.a));
    let changed =
        !c.r.is_finite() || !c.g.is_finite() || !c.b.is_finite() || !c.a.is_finite() || clean != c;
    if changed {
        ctx.emit_diag(
            "NoiseEffectClamped",
            node_id,
            format!("{label} had out-of-range or non-finite channels and was clamped"),
        )?;
    }
    Ok(clean)
}

fn has_valid_frame_mapping(frame: NodeFrame) -> bool {
    let ts = frame.world_ts;
    let det = f64::from(ts.m00) * f64::from(ts.m11) - f64::from(ts.m01) * f64::from(ts.m10);
    frame.w.is_finite()
        && frame.h.is_finite()
        && ts.m02.is_finite()
        && ts.m12.is_finite()
        && det.is_finite()
        && det.abs() >= 1.0e-18
}

/// Ordered post-body surface effect on one node (`NOISE` or `TEXTURE`).
#[derive(Debug, Clone, Copy)]
pub(super) enum SurfaceEffect {
    Noise(NoiseSpec),
    Texture(TextureSpec),
}

/// Whether `kind` is handled by the noise/texture recorder when the switch is enabled.
pub(super) fn is_handled_surface_effect(kind: &EffectKind) -> bool {
    noise_and_texture_enabled()
        && (crate::ir::is_noise_effect(kind) || crate::ir::is_texture_effect(kind))
}

/// Sanitizes `noiseSize`, returning `None` if zero/negative/non-finite and emitting a diagnostic if adjusted.
pub(super) fn sanitize_noise_size(
    ctx: &mut RecordContext<'_>,
    node_id: &str,
    size: [f32; 2],
    effect_label: &str,
) -> DesignResult<Option<[f32; 2]>> {
    if !size[0].is_finite() || !size[1].is_finite() || size[0] <= 0.0 || size[1] <= 0.0 {
        ctx.emit_diag(
            "NoiseEffectClamped",
            node_id,
            format!(
                "{effect_label} has non-positive or non-finite size {:?} and was skipped",
                size
            ),
        )?;
        return Ok(None);
    }
    let clamped = [
        size[0].clamp(MIN_NOISE_SIZE, MAX_NOISE_SIZE),
        size[1].clamp(MIN_NOISE_SIZE, MAX_NOISE_SIZE),
    ];
    if clamped != size {
        ctx.emit_diag(
            "NoiseEffectClamped",
            node_id,
            format!(
                "{effect_label} size {:?} was clamped to {:?}",
                size, clamped
            ),
        )?;
    }
    Ok(Some(clamped))
}

/// Collects visible `NOISE` and `TEXTURE` (`GRAIN`) effects on `node` in effect order.
pub(super) fn collect_surface_effects(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    frame: NodeFrame,
) -> DesignResult<Vec<SurfaceEffect>> {
    if !noise_and_texture_enabled() {
        return Ok(Vec::new());
    }
    let mut effects = Vec::new();
    let mut texture_count = 0_usize;
    for effect in &node.effects {
        if !effect.visible {
            continue;
        }
        let EffectKind::Exotic { kind, raw } = &effect.kind else {
            continue;
        };
        if kind == "NOISE" {
            let Some(noise) = ctx.decode_noise(raw)? else {
                ctx.emit_diag(
                    "UnsupportedEffectDiagnostic",
                    node.id.as_str(),
                    "unsupported noise effect skipped during rasterization".to_owned(),
                )?;
                continue;
            };
            if !has_valid_frame_mapping(frame) {
                ctx.emit_diag(
                    "NoiseEffectClamped",
                    node.id.as_str(),
                    "noise effect skipped on degenerate node transform or size".to_owned(),
                )?;
                continue;
            }
            let Some(noise_size) =
                sanitize_noise_size(ctx, node.id.as_str(), noise.size, "noise effect")?
            else {
                continue;
            };
            let density = if !noise.density.is_finite() || !(0.0..=1.0).contains(&noise.density) {
                let clamped = if noise.density.is_finite() {
                    noise.density.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ctx.emit_diag(
                    "NoiseEffectClamped",
                    node.id.as_str(),
                    format!("noise density {} was clamped to {}", noise.density, clamped),
                )?;
                clamped
            } else {
                noise.density
            };
            if density <= 0.0 {
                continue;
            }
            let kind = match noise.kind {
                NoiseEffectKind::Monotone => NoiseKind::Monotone,
                NoiseEffectKind::Duotone => NoiseKind::Duotone,
                NoiseEffectKind::Multitone => NoiseKind::Multitone,
            };
            let seed = noise.seed.unwrap_or(0);
            if noise.seed_adjusted {
                ctx.emit_diag(
                    "NoiseEffectClamped",
                    node.id.as_str(),
                    format!(
                        "noise seed was not a whole number in 0..={} and was adjusted to {seed}",
                        u32::MAX
                    ),
                )?;
            }
            let needed_channels = if kind == NoiseKind::Multitone {
                4_u64
            } else {
                3_u64
            };
            let diag = noise_approximated_diag("noise effect", None);
            ctx.emit_diag(diag.code.as_str(), node.id.as_str(), diag.message)?;
            if u64::from(seed) + needed_channels - 1 > MAX_EXACT_SEED_F32 {
                ctx.emit_diag(
                    "NoiseEffectClamped",
                    node.id.as_str(),
                    format!(
                        "noise seed {seed} exceeds {MAX_EXACT_SEED_F32}; seed + channel is rounded in f32 and adjacent channels may share gradients"
                    ),
                )?;
            }
            let opacity = if kind == NoiseKind::Multitone
                && (!noise.opacity.is_finite() || !(0.0..=1.0).contains(&noise.opacity))
            {
                let clamped = if noise.opacity.is_finite() {
                    noise.opacity.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ctx.emit_diag(
                    "NoiseEffectClamped",
                    node.id.as_str(),
                    format!("noise opacity {} was clamped to {}", noise.opacity, clamped),
                )?;
                clamped
            } else if noise.opacity.is_finite() {
                noise.opacity.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let color = sanitize_color(ctx, node.id.as_str(), noise.color, "noise color")?;
            let secondary_color = if kind == NoiseKind::Duotone {
                sanitize_color(
                    ctx,
                    node.id.as_str(),
                    noise.secondary_color,
                    "noise secondaryColor",
                )?
            } else {
                noise.secondary_color
            };
            effects.push(SurfaceEffect::Noise(NoiseSpec {
                kind,
                transform: frame.world_ts,
                node_size: [frame.w, frame.h],
                noise_size,
                density,
                color,
                secondary_color,
                opacity,
                blend_mode: effect.blend_mode,
                seed,
            }));
        } else if kind == "GRAIN" {
            let Some(tex) = ctx.decode_texture(raw)? else {
                ctx.emit_diag(
                    "UnsupportedEffectDiagnostic",
                    node.id.as_str(),
                    "unsupported texture effect skipped during rasterization".to_owned(),
                )?;
                continue;
            };
            if !has_valid_frame_mapping(frame) {
                ctx.emit_diag(
                    "NoiseEffectClamped",
                    node.id.as_str(),
                    "texture effect skipped on degenerate node transform or size".to_owned(),
                )?;
                continue;
            }
            let radius = if !tex.radius.is_finite() || tex.radius < 0.0 {
                ctx.emit_diag(
                    "NoiseEffectClamped",
                    node.id.as_str(),
                    format!("texture radius {} was clamped to 0", tex.radius),
                )?;
                0.0
            } else if tex.radius > MAX_TEXTURE_RADIUS {
                ctx.emit_diag(
                    "NoiseEffectClamped",
                    node.id.as_str(),
                    format!(
                        "texture radius {} was clamped to {}",
                        tex.radius, MAX_TEXTURE_RADIUS
                    ),
                )?;
                MAX_TEXTURE_RADIUS
            } else {
                tex.radius
            };
            if radius == 0.0 {
                continue;
            }
            let Some(noise_size) =
                sanitize_noise_size(ctx, node.id.as_str(), tex.size, "texture effect")?
            else {
                continue;
            };
            if texture_count >= MAX_TEXTURE_STACK_DEPTH {
                ctx.emit_diag(
                    "NoiseEffectClamped",
                    node.id.as_str(),
                    format!(
                        "more than {MAX_TEXTURE_STACK_DEPTH} stacked texture effects on one node; extra texture effects were skipped"
                    ),
                )?;
                continue;
            }
            let seed = tex.seed.unwrap_or(0);
            if tex.seed_adjusted {
                ctx.emit_diag(
                    "NoiseEffectClamped",
                    node.id.as_str(),
                    format!(
                        "texture seed was not a whole number in 0..={} and was adjusted to {seed}",
                        u32::MAX
                    ),
                )?;
            }
            let diag = noise_approximated_diag("texture effect", None);
            ctx.emit_diag(diag.code.as_str(), node.id.as_str(), diag.message)?;
            if u64::from(seed) + 1 > MAX_EXACT_SEED_F32 {
                ctx.emit_diag(
                    "NoiseEffectClamped",
                    node.id.as_str(),
                    format!(
                        "texture seed {seed} exceeds {MAX_EXACT_SEED_F32}; seed + channel is rounded in f32 and adjacent channels may share gradients"
                    ),
                )?;
            }
            texture_count += 1;
            effects.push(SurfaceEffect::Texture(TextureSpec {
                transform: frame.world_ts,
                node_size: [frame.w, frame.h],
                noise_size,
                radius,
                clip_to_shape: tex.clip_to_shape,
                seed,
            }));
        }
    }
    Ok(effects)
}

/// Opens the nested isolated layers required by `effects` before the node body is recorded.
///
/// Order: outermost-last. Trailing `NOISE` effects after the last `TEXTURE` (or a `NOISE`-only list)
/// open one plain outer layer; each `TEXTURE` opens its own marked isolated layer around everything before it.
pub(super) fn open_surface_effects(
    ctx: &mut RecordContext<'_>,
    effects: &[SurfaceEffect],
) -> DesignResult<()> {
    if effects.is_empty() {
        return Ok(());
    }
    let needs_outer_plain = matches!(effects.last(), Some(SurfaceEffect::Noise(_)));
    if needs_outer_plain {
        ctx.builder.push_cmd(plain_layer())?;
    }
    for effect in effects.iter().rev() {
        if let SurfaceEffect::Texture(spec) = *effect {
            let cmd = ctx.builder.push_cmd(plain_layer())?;
            ctx.builder.mark_texture_layer(cmd, spec)?;
        }
    }
    Ok(())
}

/// Emits `ApplyNoise` commands and closes the layers opened by [`open_surface_effects`] in exact effect order.
pub(super) fn close_surface_effects(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    content_start: usize,
    effects: &[SurfaceEffect],
) -> DesignResult<()> {
    if effects.is_empty() {
        return Ok(());
    }
    if node.blend_mode == BlendMode::PassThrough
        && needs_backdrop(&ctx.builder.commands[content_start..])
    {
        let has_noise = effects.iter().any(|e| matches!(e, SurfaceEffect::Noise(_)));
        let has_texture = effects
            .iter()
            .any(|e| matches!(e, SurfaceEffect::Texture(_)));
        let label = match (has_noise, has_texture) {
            (true, true) => "noise and texture effects",
            (true, false) => "noise effect",
            (false, true) => "texture effect",
            (false, false) => unreachable!(),
        };
        let message = format!(
            "{label} on a pass-through layer isolates content that blends with what lies below it; that content is blended within the layer alone"
        );
        ctx.emit_diag("NoiseGroupIsolated", node.id.as_str(), message)?;
    }
    for effect in effects {
        match *effect {
            SurfaceEffect::Noise(spec) => {
                ctx.builder.push_cmd(PaintCmd::ApplyNoise { spec })?;
            }
            SurfaceEffect::Texture(_) => {
                ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer)?;
            }
        }
    }
    if matches!(effects.last(), Some(SurfaceEffect::Noise(_))) {
        ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer)?;
    }
    Ok(())
}
