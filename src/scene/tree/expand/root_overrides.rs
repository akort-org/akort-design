//! Overrides that land on an instance itself rather than on a node inside its component.

use crate::ir::{NodeRecord, OverrideValue};

use super::super::query::{OverrideFlags, ScopedOverride, apply_matching_overrides};

/// The names by which an override can address one node.
#[derive(Clone, Copy)]
pub(super) struct OverrideTarget<'a> {
    pub(super) rel_path: &'a str,
    pub(super) source_rel_path: &'a str,
    pub(super) segment: &'a str,
}

/// First pass over an instance: `Layer` values set this early would pass for the instance's own statements.
pub(super) fn apply_all_but_layers(
    inst: &mut NodeRecord,
    at: OverrideTarget<'_>,
    overrides: &[ScopedOverride],
) -> OverrideFlags {
    apply_runs(inst, at, overrides, false)
}

/// Second pass, once the instance has the strokes, layout and bindings of its component.
pub(super) fn apply_layers_only(
    inst: &mut NodeRecord,
    at: OverrideTarget<'_>,
    overrides: &[ScopedOverride],
) {
    apply_runs(inst, at, overrides, true);
}

fn is_layer(ov: &ScopedOverride) -> bool {
    matches!(ov.value, OverrideValue::Layer(_))
}

fn apply_runs(
    inst: &mut NodeRecord,
    at: OverrideTarget<'_>,
    overrides: &[ScopedOverride],
    layers: bool,
) -> OverrideFlags {
    let mut all = OverrideFlags::default();
    for run in overrides.chunk_by(|a, b| is_layer(a) == is_layer(b)) {
        if run.first().is_some_and(is_layer) != layers {
            continue;
        }
        let flags =
            apply_matching_overrides(inst, at.rel_path, at.source_rel_path, at.segment, run);
        all.fills_overridden |= flags.fills_overridden;
        all.strokes_overridden |= flags.strokes_overridden;
        all.opacity_overridden |= flags.opacity_overridden;
        all.size_overridden |= flags.size_overridden;
        all.component_swapped |= flags.component_swapped;
    }
    all
}

/// Applies the last fills aimed at one of the instance's own `components`; returns whether there were any.
pub(super) fn apply_root_fills(
    inst: &mut NodeRecord,
    at: OverrideTarget<'_>,
    overrides: &[ScopedOverride],
    components: &[&NodeRecord],
) -> bool {
    let is_component = |path: &str| {
        components.iter().any(|comp| {
            comp.id.as_str() == path || comp.source_id.as_ref().is_some_and(|s| s.as_str() == path)
        })
    };
    let Some(found) = overrides
        .iter()
        .rfind(|ov| matches!(ov.value, OverrideValue::Fills(_)) && is_component(&ov.target_path))
    else {
        return false;
    };
    let root = ScopedOverride {
        target_path: at.rel_path.to_owned(),
        value: found.value.clone(),
    };
    apply_runs(inst, at, std::slice::from_ref(&root), false).fills_overridden
}
