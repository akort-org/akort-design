//! The colours that variables give to drop and inner shadows.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{ColorRgba, Effect, EffectKind, VariableValue};

use super::{DiagSink, ResolveCtx};

pub(crate) fn shadow_color_mut(kind: &mut EffectKind) -> Option<&mut ColorRgba> {
    match kind {
        EffectKind::DropShadow { color, .. } | EffectKind::InnerShadow { color, .. } => Some(color),
        EffectKind::LayerBlur { .. }
        | EffectKind::BackgroundBlur { .. }
        | EffectKind::Exotic { .. } => None,
    }
}

/// The token of a shadow; one on any other effect means nothing.
pub(crate) fn shadow_token(effect: &Effect) -> Option<&str> {
    let is_shadow = matches!(
        effect.kind,
        EffectKind::DropShadow { .. } | EffectKind::InnerShadow { .. }
    );
    effect.color_token.as_deref().filter(|_| is_shadow)
}

fn effect_color_key(index: usize) -> String {
    format!("effects[{index}].color")
}

/// The effect whose resolved shadow colour lies under `key`; it counts only if that effect has a token.
pub(crate) fn effect_color_index(key: &str) -> Option<usize> {
    let index = key.strip_prefix("effects[")?.strip_suffix("].color")?;
    index.parse().ok()
}

impl ResolveCtx<'_> {
    /// The returned effects keep a `color_token` only where that token supplied the colour.
    pub(super) fn resolve_effects(
        &self,
        effects: &[Effect],
        active_modes: &BTreeMap<String, String>,
        used_tokens: &mut BTreeSet<String>,
        style_tokens: &mut BTreeMap<String, VariableValue>,
        mut diag: Option<&mut DiagSink<'_>>,
    ) -> DesignResult<Vec<Effect>> {
        let mut out = effects.to_vec();
        for effect in &mut out {
            if let Some(token) = shadow_token(effect) {
                let found = self.resolve_color_ref(token, active_modes, diag.as_deref_mut())?;
                match (found, shadow_color_mut(&mut effect.kind)) {
                    (Some(found), Some(color)) => {
                        *color = found.value;
                        used_tokens.insert(found.canonical.clone());
                        style_tokens.insert(found.canonical, VariableValue::Color(found.own));
                    }
                    _ => effect.color_token = None,
                }
            }
            effect.normalize();
        }
        Ok(out)
    }

    pub(super) fn collect_effect_values(
        &self,
        effects: &[Effect],
        node_modes: &BTreeMap<String, String>,
        props: &mut BTreeMap<String, VariableValue>,
        used_tokens: &mut BTreeSet<String>,
        mut diag: Option<&mut DiagSink<'_>>,
    ) -> DesignResult<()> {
        for (index, effect) in effects.iter().enumerate() {
            if let Some(token) = shadow_token(effect)
                && let Some(found) =
                    self.resolve_color_ref(token, node_modes, diag.as_deref_mut())?
            {
                used_tokens.insert(found.canonical);
                props.insert(effect_color_key(index), VariableValue::Color(found.value));
            }
        }
        Ok(())
    }
}
