//! Drop and inner shadows of the replayed commands.

use crate::error::{DesignError, DesignResult};
use crate::raster::display_list::{DisplayList, EffectSource};
use crate::raster::effects::{RoundRectCaster, tent_fallback_diagnostic};
use crate::raster::exact::tent::TentKind;
use crate::raster::push_diagnostic_dedup_into;
use crate::raster::raster_shadow::{
    ShadowImageMasks, has_lattice, has_shadow_spread, image_shadow_approximated,
};

use super::super::CpuTinySkiaBackend;
use super::super::compositing::SurfaceStack;
use super::super::effects::{
    ShadowSource, ShadowSpec, TentEffect, fractional_effect_offset, is_unblurred,
};
use super::{path_data, shape};

#[derive(Clone, Copy)]
pub(super) enum ShadowKind {
    Drop { show_behind_node: bool },
    Inner,
}

impl CpuTinySkiaBackend<'_> {
    fn shadow_image_masks(
        &mut self,
        dl: &DisplayList,
        source: EffectSource,
        kind: ShadowKind,
    ) -> DesignResult<ShadowImageMasks> {
        if matches!(kind, ShadowKind::Inner) {
            return Ok(ShadowImageMasks::empty());
        }
        ShadowImageMasks::resolve(dl, source, |asset_hash, node_id| {
            self.image_alpha_mask(asset_hash, node_id)
        })
    }

    pub(super) fn replay_shadow(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        source: EffectSource,
        spec: ShadowSpec,
        kind: ShadowKind,
    ) -> DesignResult<()> {
        let images = self.shadow_image_masks(dl, source, kind)?;
        if let Some(diag) = image_shadow_approximated(source, spec.spread, spec.radius, &images) {
            push_diagnostic_dedup_into(&mut self.diagnostics, diag);
        }
        let view = surfaces.view();
        let (path, spread_path, fill_rule, transform) = match source {
            EffectSource::Path {
                path,
                fill_rule,
                transform,
            }
            | EffectSource::RoundRect {
                path,
                fill_rule,
                transform,
                ..
            } => (path, None, fill_rule, transform),
            EffectSource::SpreadPath {
                path,
                spread_path,
                fill_rule,
                transform,
            } => (path, Some(spread_path), fill_rule, transform),
            EffectSource::Boolean(id) => {
                let size = surfaces.size();
                let Some(coverage) = self.boolean_coverage(dl, id, view, size)? else {
                    return Ok(());
                };
                let src = ShadowSource::Boolean(&coverage);
                if self.replay_raster_shadow(dl, surfaces, source, &images, src, spec, kind)? {
                    return Ok(());
                }
                if !is_unblurred(spec, self.eff_scale) {
                    return self.apply_shadow(surfaces, [src; 2], spec, kind);
                }
                // Nothing but its edges tells how far it moves.
                let offset = spec
                    .offset
                    .map(|v| fractional_effect_offset(v, self.eff_scale));
                let moved = self.moved_boolean_coverage(dl, id, (view, offset), size)?;
                let Some(moved) = moved else {
                    return Ok(());
                };
                let spec = ShadowSpec {
                    offset: [0.0; 2],
                    ..spec
                };
                let sources = [ShadowSource::Boolean(&moved), src];
                return self.apply_shadow(surfaces, sources, spec, kind);
            }
            EffectSource::SpreadBoolean { own, cast } => {
                let size = surfaces.size();
                let Some(coverage) = self.boolean_coverage(dl, own, view, size)? else {
                    return Ok(());
                };
                let own_src = ShadowSource::Boolean(&coverage);
                let spec = ShadowSpec {
                    spread: source.kernel_spread(spec.spread),
                    ..spec
                };
                if self.replay_raster_shadow(dl, surfaces, source, &images, own_src, spec, kind)? {
                    return Ok(());
                }
                let offset = spec
                    .offset
                    .map(|v| fractional_effect_offset(v, self.eff_scale));
                let moved = self.moved_boolean_coverage(dl, cast, (view, offset), size)?;
                let Some(moved) = moved else {
                    return Ok(());
                };
                let spec = ShadowSpec {
                    offset: [0.0; 2],
                    ..spec
                };
                let sources = [ShadowSource::Boolean(&moved), own_src];
                return self.apply_shadow(surfaces, sources, spec, kind);
            }
        };
        let own = shape(dl, view, path, fill_rule, transform)?;
        if own.outline.is_empty() {
            return Ok(());
        }
        let cast = match spread_path {
            Some(id) if path_data(dl, id)?.is_empty() => {
                let message = format!("spread path {} is empty", id.0);
                return Err(DesignError::Internal(message));
            }
            Some(id) => shape(dl, view, id, fill_rule, transform)?,
            None => own,
        };
        let spec = ShadowSpec {
            spread: source.kernel_spread(spec.spread),
            ..spec
        };
        let sources = [cast, own].map(ShadowSource::Path);
        let skip_closed_form = !images.is_empty()
            && !has_shadow_spread(source, spec.spread)
            && has_lattice(spec.radius);
        if !skip_closed_form
            && let EffectSource::RoundRect {
                rect,
                radius,
                is_circle,
                ..
            } = source
        {
            let caster = RoundRectCaster {
                rect,
                radius,
                transform,
                is_circle,
            };
            if self.replay_tent_shadow(surfaces, caster, sources[1], spec, kind)? {
                return Ok(());
            }
        }
        if self.replay_raster_shadow(dl, surfaces, source, &images, sources[1], spec, kind)? {
            return Ok(());
        }
        self.apply_shadow(surfaces, sources, spec, kind)
    }

    /// False for a shadow with hard edges.
    #[allow(clippy::too_many_arguments)]
    fn replay_raster_shadow(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        source: EffectSource,
        images: &ShadowImageMasks,
        own: ShadowSource<'_>,
        spec: ShadowSpec,
        kind: ShadowKind,
    ) -> DesignResult<bool> {
        let own = match kind {
            ShadowKind::Drop { show_behind_node } => ((!show_behind_node).then_some(own), false),
            ShadowKind::Inner => (Some(own), true),
        };
        let view = surfaces.view();
        let place = (view, self.surface_rows(view, surfaces.size().1));
        let surface = surfaces.target_and_clip();
        self.apply_raster_shadow(dl, surface, (source, images), own, spec, place)
    }

    /// False if the shadow has no closed form after all and must be drawn from its path.
    fn replay_tent_shadow(
        &mut self,
        surfaces: &mut SurfaceStack<'_>,
        caster: RoundRectCaster,
        own: ShadowSource<'_>,
        spec: ShadowSpec,
        kind: ShadowKind,
    ) -> DesignResult<bool> {
        if self.look.is_gaussian() && spec.radius > 0.0 {
            return Ok(false);
        }
        let view = surfaces.view();
        let frame = view.frame;
        let (tent_kind, own) = match kind {
            ShadowKind::Drop { show_behind_node } => {
                (TentKind::Drop, (!show_behind_node).then_some(own))
            }
            ShadowKind::Inner => (TentKind::Inner, Some(own)),
        };
        match TentEffect::new(tent_kind, caster, spec, (view, frame, self.eff_scale)) {
            Ok(effect) => {
                let rows = self.surface_rows(view, surfaces.size().1);
                let (target, clip) = surfaces.target_and_clip();
                self.apply_tent_shadow(target, clip, own, effect, spec, rows)?;
                Ok(true)
            }
            Err(reason) => {
                push_diagnostic_dedup_into(&mut self.diagnostics, tent_fallback_diagnostic(reason));
                Ok(false)
            }
        }
    }

    fn apply_shadow(
        &mut self,
        surfaces: &mut SurfaceStack<'_>,
        sources: [ShadowSource<'_>; 2],
        spec: ShadowSpec,
        kind: ShadowKind,
    ) -> DesignResult<()> {
        let rows = self.surface_rows(surfaces.view(), surfaces.size().1);
        let (target, clip) = surfaces.target_and_clip();
        match kind {
            ShadowKind::Drop { show_behind_node } => {
                self.apply_drop_shadow(target, clip, sources, spec, show_behind_node, rows)
            }
            ShadowKind::Inner => self.apply_inner_shadow(target, clip, sources, spec, rows),
        }
    }
}
