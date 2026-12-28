use super::{DisplayList, PaintCmd, RecordContext, RecordInputs, record_scene};
use crate::error::DesignResult;
use crate::ir::{
    CapabilityDiagnostic, ColorRgba, ExportPreset, ExportValue, NodeId, NodeKind, OccurrenceId,
    Transform2D,
};
use crate::raster::transforms::StandaloneTarget;

/// The whole pixels of the crop origin. What is left keeps its fraction and sign, so the pixel grid stays put.
pub(super) fn whole_pixel_origin([x, y, ..]: [f32; 4]) -> [f32; 2] {
    // `+ 0.0` turns a negative zero into a positive one.
    [x, y].map(|v| if v.is_finite() { v.trunc() + 0.0 } else { 0.0 })
}

/// Moves the bounds that were computed in page space to a scene with its origin at `[x, y]`.
pub(super) fn move_page_bounds(commands: &mut [PaintCmd], [x, y]: [f32; 2]) {
    for cmd in commands {
        if let PaintCmd::BeginSubtree {
            cull_bounds: Some(bounds),
            ..
        }
        | PaintCmd::PushPassThroughLayer {
            roi_scene_bounds: Some(bounds),
            ..
        } = cmd
        {
            let [x0, y0, x1, y1] = *bounds;
            *bounds = [x0 - x, y0 - y, x1 - x, y1 - y];
        }
    }
}

/// Whether the first PNG preset samples images bicubically, which is also what Figma does without a preset.
fn asks_for_bicubic(presets: &[ExportPreset]) -> bool {
    let png = presets.iter().find(|preset| preset.format == "PNG");
    let option = png.and_then(|preset| preset.options.get("useBicubicSampler"));
    !matches!(option, Some(ExportValue::Bool(false)))
}

/// Records relative to the whole-pixel crop origin, because far out on a page `f32` cannot hold the exact
/// position of a glyph. Replay with the `crop_bounds` of the list, not with those passed in.
pub(crate) fn record_node_display_list(
    inputs: RecordInputs<'_>,
    target: &StandaloneTarget<'_>,
    background: Option<ColorRgba>,
    export_scale: Option<f32>,
) -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)> {
    let mut crop_bounds: [f32; 4] = target.crop_bounds.into();
    let mut root_world_ts = target.root_world_ts;
    let origin = whole_pixel_origin(crop_bounds);
    crop_bounds[0] -= origin[0];
    crop_bounds[1] -= origin[1];
    root_world_ts.m02 -= origin[0];
    root_world_ts.m12 -= origin[1];
    let mut ctx = RecordContext::new(inputs, crop_bounds, background)?;
    ctx.set_scene_origin(origin);
    ctx.builder.is_bicubic = asks_for_bicubic(&target.occ.node.export_presets);
    record_scene::record_node_subtree(
        &mut ctx,
        &target.occ.occ_id,
        &target.occ.source_id,
        Transform2D::identity(),
        target.parent_origin,
        Some(root_world_ts),
    )?;
    let node = &target.occ.node;
    if node.kind == NodeKind::Slice {
        let message = "a slice draws nothing itself; an export of it in Figma shows the part of the page below it, which is not drawn here";
        ctx.emit_diag("SliceNotDrawn", node.id.as_str(), message.to_owned())?;
    }
    move_page_bounds(&mut ctx.builder.commands, origin);
    if let Some(underlay) = record_scene::record_underlay(&mut ctx, target, origin, export_scale)? {
        ctx.builder.set_underlay(underlay);
    }
    Ok(ctx.finish_with_diagnostics())
}

/// Records in page space: the crop of a page starts at its outermost node, so no single origin is near all.
pub(crate) fn record_page_display_list(
    inputs: RecordInputs<'_>,
    roots: &[(OccurrenceId, NodeId)],
    crop_bounds: [f32; 4],
    background: Option<ColorRgba>,
) -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)> {
    let mut ctx = RecordContext::new(inputs, crop_bounds, background)?;
    ctx.builder.is_bicubic = true;
    ctx.builder.page_origin = Some([0.0; 2]);
    record_scene::record_children_with_masks(&mut ctx, roots, Transform2D::identity(), None)?;
    Ok(ctx.finish_with_diagnostics())
}
