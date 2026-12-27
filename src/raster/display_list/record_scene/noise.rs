//! Recording helpers for Figma `NOISE` (and later `TEXTURE` / `GRAIN`) effects.

use crate::error::DesignResult;
use crate::ir::{EffectKind, NodeRecord, NoiseEffectKind};
use crate::raster::exact::noise_field::{
    MAX_NOISE_SIZE, MIN_NOISE_SIZE, NoiseKind, noise_and_texture_enabled,
};

use super::super::record_ctx::RecordContext;
use super::super::{NoiseSpec, PaintCmd};
use super::NodeFrame;

/// Whether `effect` is handled by the noise recorder when the switch is enabled.
pub(super) fn is_handled_noise(kind: &EffectKind) -> bool {
    noise_and_texture_enabled() && crate::ir::is_noise_effect(kind)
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

/// Collects visible `NOISE` effects on `node` in effect order when `noise_and_texture_enabled()`.
pub(super) fn collect_noise_effects(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    frame: NodeFrame,
) -> DesignResult<Vec<NoiseSpec>> {
    if !noise_and_texture_enabled() {
        return Ok(Vec::new());
    }
    let mut specs = Vec::new();
    for effect in &node.effects {
        if !effect.visible {
            continue;
        }
        let EffectKind::Exotic { kind, raw } = &effect.kind else {
            continue;
        };
        if kind != "NOISE" {
            continue;
        }
        let Some(noise) = ctx.decode_noise(raw)? else {
            ctx.emit_diag(
                "UnsupportedEffectDiagnostic",
                node.id.as_str(),
                "unsupported noise effect skipped during rasterization".to_owned(),
            )?;
            continue;
        };
        if noise.seed.is_some() {
            ctx.emit_diag(
                "NoiseEffectApproximated",
                node.id.as_str(),
                "noise effect seed is not yet proven against Figma; default gradient source used"
                    .to_owned(),
            )?;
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
        let opacity = if noise.opacity.is_finite() {
            noise.opacity.clamp(0.0, 1.0)
        } else {
            0.0
        };
        specs.push(NoiseSpec {
            kind,
            transform: frame.world_ts,
            node_size: [frame.w, frame.h],
            noise_size,
            density,
            color: noise.color,
            secondary_color: noise.secondary_color,
            opacity,
            blend_mode: effect.blend_mode,
        });
    }
    Ok(specs)
}

/// Pushes recorded `ApplyNoise` commands onto the current isolated layer.
pub(super) fn push_noise_effects(
    ctx: &mut RecordContext<'_>,
    specs: Vec<NoiseSpec>,
) -> DesignResult<()> {
    for spec in specs {
        ctx.builder.push_cmd(PaintCmd::ApplyNoise { spec })?;
    }
    Ok(())
}
