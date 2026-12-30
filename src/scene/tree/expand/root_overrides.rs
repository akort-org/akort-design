//! Overrides that land on an instance itself rather than on a node inside its component.

use crate::ir::{NodeRecord, OverrideValue};

use super::super::query::{
    OverrideFlags, ScopedOverride, apply_matching_overrides, override_matches,
};

/// One node that overrides can land on, with the names by which they address it.
#[derive(Clone, Copy)]
pub(super) struct OverrideTarget<'a> {
    pub(super) rel_path: &'a str,
    pub(super) source_rel_path: &'a str,
    pub(super) segment: &'a str,
    /// `NodeRecord::is_complete_wire_record` of the authored node, not of its effective clone.
    pub(super) complete_record: bool,
}

/// First pass over an instance: `Layer` values set this early would pass for the instance's own statements.
pub(super) fn apply_all_but_layers(
    inst: &mut NodeRecord,
    at: OverrideTarget<'_>,
    overrides: &[ScopedOverride],
) -> OverrideFlags {
    let mut all = OverrideFlags::default();
    for run in overrides.split(is_layer) {
        let flags = apply_matching_overrides(
            inst,
            at.rel_path,
            at.source_rel_path,
            at.segment,
            at.complete_record,
            run,
        );
        all.fills_overridden |= flags.fills_overridden;
        all.strokes_overridden |= flags.strokes_overridden;
        all.opacity_overridden |= flags.opacity_overridden;
        all.size_overridden |= flags.size_overridden;
        all.component_swapped |= flags.component_swapped;
        all.render_only |= flags.render_only;
    }
    all
}

/// Second pass, after inheritance: repeats all from the first `Layer` on, so a later paint still beats an earlier layer.
pub(super) fn apply_from_first_layer(
    inst: &mut NodeRecord,
    at: OverrideTarget<'_>,
    overrides: &[ScopedOverride],
) {
    let (path, source_path) = (at.rel_path, at.source_rel_path);
    let first = overrides.iter().position(|ov| {
        is_layer(ov) && override_matches(inst, &ov.target_path, path, source_path, at.segment)
    });
    if let Some(first) = first {
        apply_matching_overrides(
            inst,
            path,
            source_path,
            at.segment,
            at.complete_record,
            &overrides[first..],
        );
    }
}

fn is_layer(ov: &ScopedOverride) -> bool {
    matches!(ov.value, OverrideValue::Layer(_))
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
    let mut last = None;
    for ov in overrides {
        if matches!(ov.value, OverrideValue::Fills(_)) && is_component(&ov.target_path) {
            ov.mark_used();
            last = Some(ov);
        }
    }
    let Some(last) = last else {
        return false;
    };
    let root = ScopedOverride::untracked(at.rel_path, &last.value);
    apply_all_but_layers(inst, at, std::slice::from_ref(&root)).fills_overridden
}
