//! Parts of a display list as lists of their own: isolated elements and hit-test probes.

use std::collections::BTreeMap;
use std::ops::Range;

use super::provenance::NodeMarks;
use super::record_scene::blurred_rect_outline;
use super::{
    BgBlurSpec, BooleanExpr, BooleanId, ClipKind, ClipScope, ClipScopeId, DisplayList,
    DisplayListBuilder, EffectSource, GlyphRun, NodeProvenance, PaintCmd, PathData, PathFillRule,
    PathId, ProvenanceId, ResolvedPaint,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, ColorRgba, MaskKind, Transform2D};
use crate::limits::RequestMemoryBudget;

const OPAQUE_WHITE: ResolvedPaint = ResolvedPaint::Solid(ColorRgba {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 1.0,
});

/// Result of isolating one node from a recorded display list.
#[derive(Debug)]
pub(crate) enum Isolated {
    /// Commands of the node inside its ancestors' clips and masks, without their layers or effects.
    List(Box<DisplayList>),
    /// Drawn in closed form by its parent, so the node has no commands of its own.
    InlinedChild,
    /// Behind an alpha or luminance mask whose source reads the backdrop, so isolation lacks true coverage.
    BackdropDependentMask,
}

/// Which part of a recorded display list to turn into an opaque coverage probe.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Probe {
    /// One draw command; a blurred rectangle in closed form probes its sharp outline.
    Command(u32),
    /// The box of a node in scene space, for texts and icons.
    Box(ProvenanceId),
    /// What a clip or mask lets through on `canvas`, a box in the scene.
    Scope {
        scope: ClipScopeId,
        canvas: [f32; 4],
    },
}

/// Result of building a coverage probe for a command, node box, or clip/mask scope.
#[derive(Debug)]
pub(crate) enum ProbeOutcome {
    /// Standalone list that is opaque where the probed part covers and clear elsewhere.
    List(Box<DisplayList>),
    /// The probed part has no hit surface of its own.
    NoSurface,
    /// Mask source reads the backdrop (directly or via nested scopes): replay `self` over `prefix` (`0..=BeginMaskContent`, half-open) with `background` and `underlay` (surfaces/clips stay open at `prefix.end`) and capture coverage at `BeginMaskContent`.
    BackdropMask { prefix: Range<u32> },
}

/// Copies paths, Booleans, and gradient stops from one display list into a builder, deduplicating IDs.
pub(super) struct ResourceCopier<'l, 'b> {
    pub(super) list: &'l DisplayList,
    pub(super) builder: &'b mut DisplayListBuilder,
    paths: BTreeMap<u32, PathId>,
    booleans: BTreeMap<u32, BooleanId>,
}

impl<'l, 'b> ResourceCopier<'l, 'b> {
    pub(super) fn new(list: &'l DisplayList, builder: &'b mut DisplayListBuilder) -> Self {
        Self {
            list,
            builder,
            paths: BTreeMap::new(),
            booleans: BTreeMap::new(),
        }
    }

    pub(super) fn path(&mut self, id: PathId) -> DesignResult<PathId> {
        if let Some(known) = self.paths.get(&id.0) {
            return Ok(*known);
        }
        let path =
            self.list.path(id).cloned().ok_or_else(|| {
                DesignError::Internal(format!("display list has no path {}", id.0))
            })?;
        let new = self
            .builder
            .push_rounded_path(path, self.list.rounded_rect(id))?;
        self.paths.insert(id.0, new);
        if let Some(mut fill) = self.list.fading_fill(id).cloned() {
            for (paint, _) in &mut fill.paints {
                self.paint(paint)?;
            }
            self.builder.set_fading_fill(new, fill)?;
        }
        Ok(new)
    }

    pub(super) fn boolean(&mut self, id: BooleanId) -> DesignResult<BooleanId> {
        if let Some(known) = self.booleans.get(&id.0) {
            return Ok(*known);
        }
        let mut expr = self.list.boolean(id).cloned().ok_or_else(|| {
            DesignError::Internal(format!("display list has no boolean expression {}", id.0))
        })?;
        let mut left = vec![&mut expr];
        while let Some(expr) = left.pop() {
            match expr {
                BooleanExpr::Leaf { path, .. } => *path = self.path(*path)?,
                BooleanExpr::Combine { children, .. } => left.extend(children),
            }
        }
        let new = match self.list.boolean_anchor(id) {
            Some(anchor) => self.builder.push_boolean_at(expr, anchor)?,
            None => self.builder.push_boolean(expr)?,
        };
        self.booleans.insert(id.0, new);
        Ok(new)
    }

    pub(super) fn paint(&mut self, paint: &mut ResolvedPaint) -> DesignResult<()> {
        if let ResolvedPaint::LinearGradient { stops, .. }
        | ResolvedPaint::RadialGradient { stops, .. }
        | ResolvedPaint::AngularGradient { stops, .. }
        | ResolvedPaint::DiamondGradient { stops, .. } = paint
        {
            *stops = self.builder.push_stops(self.list.stops(*stops).to_vec())?;
        }
        Ok(())
    }

    pub(super) fn effect_source(&mut self, source: &mut EffectSource) -> DesignResult<()> {
        match source {
            EffectSource::Path { path, .. } | EffectSource::RoundRect { path, .. } => {
                *path = self.path(*path)?;
            }
            EffectSource::SpreadPath {
                path, spread_path, ..
            } => {
                *path = self.path(*path)?;
                *spread_path = self.path(*spread_path)?;
            }
            EffectSource::Boolean(id) => *id = self.boolean(*id)?,
            EffectSource::SpreadBoolean { own, cast } => {
                *own = self.boolean(*own)?;
                *cast = self.boolean(*cast)?;
            }
        }
        Ok(())
    }

    fn bg_blur(&mut self, spec: &mut BgBlurSpec) -> DesignResult<()> {
        spec.path = self.path(spec.path)?;
        if let Some(cut) = &mut spec.cut {
            self.effect_source(cut)?;
        }
        Ok(())
    }

    fn remap_cmd(&mut self, cmd: &mut PaintCmd) -> DesignResult<()> {
        match cmd {
            PaintCmd::FillPath { path, paint, .. } | PaintCmd::StrokePath { path, paint, .. } => {
                *path = self.path(*path)?;
                self.paint(paint)?;
            }
            PaintCmd::PushClip { path, .. } => *path = self.path(*path)?,
            PaintCmd::PushIsolatedLayer { bg_blurs, .. } => {
                for spec in bg_blurs {
                    self.bg_blur(spec)?;
                }
            }
            PaintCmd::PushMaskGroup { vector_mask, .. } => {
                if let Some((path, ..)) = vector_mask {
                    *path = self.path(*path)?;
                }
            }
            PaintCmd::BackgroundBlur { spec, .. } => self.bg_blur(spec)?,
            PaintCmd::Glass { spec, .. } => spec.path = self.path(spec.path)?,
            PaintCmd::DropShadow { source, .. } | PaintCmd::InnerShadow { source, .. } => {
                self.effect_source(source)?;
            }
            PaintCmd::FillBoolean { bool_id, paint, .. }
            | PaintCmd::StrokeBoolean { bool_id, paint, .. } => {
                *bool_id = self.boolean(*bool_id)?;
                self.paint(paint)?;
            }
            PaintCmd::BeginSubtree { .. }
            | PaintCmd::EndSubtree
            | PaintCmd::PopClip
            | PaintCmd::PopIsolatedLayer
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PopPassThroughLayer
            | PaintCmd::BeginMaskContent
            | PaintCmd::PopMaskGroup
            | PaintCmd::ApplyNoise { .. }
            | PaintCmd::DrawSvgIcon { .. }
            | PaintCmd::DrawInlineImage { .. } => {}
        }
        Ok(())
    }

    /// Copies a contiguous, subtree-balanced command slice and remaps all indices and side tables.
    fn copy_slice(&mut self, range: Range<usize>) -> DesignResult<()> {
        if range.start > range.end || range.end > self.list.commands.len() {
            return Err(DesignError::Internal(format!(
                "command slice {}..{} is out of bounds for {} commands",
                range.start,
                range.end,
                self.list.commands.len()
            )));
        }
        let new_base = self.builder.commands.len();
        let mut open_subtrees: Vec<(usize, usize)> = Vec::new();

        for old_idx in range.clone() {
            let mut cmd = self.list.commands[old_idx].clone();
            let new_idx = self.builder.commands.len();
            match &mut cmd {
                PaintCmd::BeginSubtree { end_index, .. } => {
                    let old_end = usize::try_from(*end_index).map_err(|_| {
                        DesignError::Internal(format!(
                            "subtree end index {} does not fit usize",
                            *end_index
                        ))
                    })?;
                    if old_end <= old_idx || old_end >= range.end {
                        return Err(DesignError::Internal(format!(
                            "BeginSubtree at {old_idx} ends at {old_end}, outside {}..{}",
                            range.start, range.end
                        )));
                    }
                    open_subtrees.push((new_idx, old_end));
                    *end_index = 0;
                }
                PaintCmd::EndSubtree => {
                    let Some((new_begin, expected_old_end)) = open_subtrees.pop() else {
                        return Err(DesignError::Internal(format!(
                            "unexpected EndSubtree at command {old_idx}"
                        )));
                    };
                    if expected_old_end != old_idx {
                        return Err(DesignError::Internal(format!(
                            "EndSubtree at {old_idx} does not match expected {expected_old_end}"
                        )));
                    }
                    let new_end =
                        u32::try_from(new_idx).map_err(|_| DesignError::LimitExceeded {
                            limit: "DISPLAY_LIST_MAX_COMMANDS",
                            actual: new_idx as u64,
                            max: u64::from(u32::MAX),
                        })?;
                    if let Some(PaintCmd::BeginSubtree { end_index, .. }) =
                        self.builder.commands.get_mut(new_begin)
                    {
                        *end_index = new_end;
                    }
                }
                _ => {}
            }
            self.remap_cmd(&mut cmd)?;
            self.builder.push_cmd(cmd)?;
        }
        if !open_subtrees.is_empty() {
            return Err(DesignError::Internal(format!(
                "unclosed subtree in command slice {}..{}",
                range.start, range.end
            )));
        }
        self.copy_side_tables(range, new_base)
    }

    fn copy_side_tables(&mut self, range: Range<usize>, new_base: usize) -> DesignResult<()> {
        let first_run = self
            .list
            .glyph_runs
            .partition_point(|run| run.commands().end <= range.start);
        for run in &self.list.glyph_runs[first_run..] {
            let cmds = run.commands();
            if cmds.start >= range.end {
                break;
            }
            if cmds.start < range.start || cmds.end > range.end {
                return Err(DesignError::Internal(format!(
                    "glyph run {}..{} crosses copied slice {}..{}",
                    cmds.start, cmds.end, range.start, range.end
                )));
            }
            let mapped = (new_base + cmds.start - range.start)..(new_base + cmds.end - range.start);
            self.builder.push_glyph_run(GlyphRun::from_range(mapped)?)?;
        }

        let first_layer_blur = self
            .list
            .progressive_layer_blurs
            .partition_point(|(cmd, _)| (*cmd as usize) < range.start);
        for &(old_cmd, spec) in &self.list.progressive_layer_blurs[first_layer_blur..] {
            let old = old_cmd as usize;
            if old >= range.end {
                break;
            }
            self.builder
                .mark_progressive_layer_blur(new_base + old - range.start, spec)?;
        }

        let first_bg_blur = self
            .list
            .progressive_bg_blurs
            .partition_point(|((cmd, _), _)| (*cmd as usize) < range.start);
        for &((old_cmd, slot), spec) in &self.list.progressive_bg_blurs[first_bg_blur..] {
            let old = old_cmd as usize;
            if old >= range.end {
                break;
            }
            self.builder.mark_progressive_bg_blur(
                new_base + old - range.start,
                slot as usize,
                spec,
            )?;
        }

        let first_tex = self
            .list
            .texture_layers
            .partition_point(|(cmd, _)| (*cmd as usize) < range.start);
        for &(old_cmd, spec) in &self.list.texture_layers[first_tex..] {
            let old = old_cmd as usize;
            if old >= range.end {
                break;
            }
            self.builder
                .mark_texture_layer(new_base + old - range.start, spec)?;
        }
        Ok(())
    }
}

impl DisplayList {
    /// Commands of `node` inside its ancestors' clips and masks, without ancestor layers or effects.
    pub(crate) fn isolate(
        &self,
        node: ProvenanceId,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Isolated> {
        let row = self.provenance_row(node)?;
        if row.is_inlined {
            return Ok(Isolated::InlinedChild);
        }
        let node_range = checked_range(row.commands.clone(), self.commands.len(), "node commands")?;
        if node_range.is_empty()
            || !matches!(
                self.commands.get(node_range.start),
                Some(PaintCmd::BeginSubtree { .. })
            )
            || !matches!(
                self.commands.get(node_range.end - 1),
                Some(PaintCmd::EndSubtree)
            )
        {
            return Err(DesignError::Internal(format!(
                "provenance row {} range {}..{} is not a subtree",
                node.0, node_range.start, node_range.end
            )));
        }

        let scopes = self.ancestor_scopes(row.clip)?;
        let mut builder = self.derived_builder(budget)?;
        let mut copier = ResourceCopier::new(self, &mut builder);
        let mut pops = Vec::with_capacity(scopes.len());
        let mut min_start = 0usize;

        for scope_id in scopes {
            let scope = self.clip_scope_row(scope_id)?;
            let (slice, pop) = self.scope_open_slice(scope_id, scope)?;
            if self.is_backdrop_dependent_mask(scope, &slice) {
                return Ok(Isolated::BackdropDependentMask);
            }
            if slice.start < min_start {
                return Err(DesignError::Internal(format!(
                    "ancestor scope {} at {}..{} overlaps prior command {min_start}",
                    scope_id.0, slice.start, slice.end
                )));
            }
            min_start = slice.end;
            copier.copy_slice(slice)?;
            pops.push(pop);
        }

        if node_range.start < min_start {
            return Err(DesignError::Internal(format!(
                "node {} commands {}..{} overlap ancestor scope ending at {min_start}",
                node.0, node_range.start, node_range.end
            )));
        }
        copier.copy_slice(node_range)?;
        for pop in pops.into_iter().rev() {
            builder.push_cmd(pop)?;
        }
        Ok(Isolated::List(Box::new(builder.finish())))
    }

    /// Standalone opaque coverage probe for a command, node box, or clip/mask scope.
    pub(crate) fn probe(
        &self,
        part: Probe,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<ProbeOutcome> {
        match part {
            Probe::Command(cmd_idx) => self.probe_command(cmd_idx, budget),
            Probe::Box(node) => self.probe_box(node, budget),
            Probe::Scope { scope, canvas } => self.probe_scope(scope, canvas, budget),
        }
    }

    fn probe_command(
        &self,
        cmd_idx: u32,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<ProbeOutcome> {
        let idx = to_usize(cmd_idx, "command index")?;
        let cmd = self.commands.get(idx).ok_or_else(|| {
            DesignError::Internal(format!("display list has no command {cmd_idx}"))
        })?;
        let mut builder = self.derived_builder(budget)?;
        let mut copier = ResourceCopier::new(self, &mut builder);
        let probed = match cmd {
            PaintCmd::FillPath {
                path,
                fill_rule,
                transform,
                node_size,
                ..
            } => PaintCmd::FillPath {
                path: copier.path(*path)?,
                fill_rule: *fill_rule,
                transform: *transform,
                node_size: *node_size,
                paint: OPAQUE_WHITE,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            },
            PaintCmd::StrokePath {
                path,
                fill_rule,
                transform,
                node_size,
                stroke,
                ..
            } => PaintCmd::StrokePath {
                path: copier.path(*path)?,
                fill_rule: *fill_rule,
                transform: *transform,
                node_size: *node_size,
                stroke: stroke.clone(),
                paint: OPAQUE_WHITE,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            },
            PaintCmd::FillBoolean {
                bool_id,
                transform,
                node_size,
                ..
            } => PaintCmd::FillBoolean {
                bool_id: copier.boolean(*bool_id)?,
                transform: *transform,
                node_size: *node_size,
                paint: OPAQUE_WHITE,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            },
            PaintCmd::StrokeBoolean {
                bool_id,
                transform,
                node_size,
                weight,
                align,
                ..
            } => PaintCmd::StrokeBoolean {
                bool_id: copier.boolean(*bool_id)?,
                transform: *transform,
                node_size: *node_size,
                weight: *weight,
                align: *align,
                paint: OPAQUE_WHITE,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            },
            PaintCmd::DrawSvgIcon {
                tinted_svg,
                transform,
                svg_size,
                node_size,
            } => PaintCmd::DrawSvgIcon {
                tinted_svg: tinted_svg.clone(),
                transform: *transform,
                svg_size: *svg_size,
                node_size: *node_size,
            },
            PaintCmd::DrawInlineImage {
                transform,
                node_size,
                ..
            } => {
                let [w, h] = *node_size;
                let data = if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
                    PathData::rect([0.0, 0.0, w, h])
                } else {
                    PathData::empty()
                };
                PaintCmd::FillPath {
                    path: builder.push_path(data)?,
                    fill_rule: PathFillRule::NonZero,
                    transform: *transform,
                    node_size: *node_size,
                    paint: OPAQUE_WHITE,
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                }
            }
            PaintCmd::DropShadow { .. } => {
                let Some((path, fill_rule, transform)) = blurred_rect_outline(&self.commands, idx)
                else {
                    return Ok(ProbeOutcome::NoSurface);
                };
                let bounds = self
                    .path(path)
                    .ok_or_else(|| {
                        DesignError::Internal(format!("display list has no path {}", path.0))
                    })?
                    .bounds;
                PaintCmd::FillPath {
                    path: copier.path(path)?,
                    fill_rule,
                    transform,
                    node_size: [bounds[2] - bounds[0], bounds[3] - bounds[1]],
                    paint: OPAQUE_WHITE,
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                }
            }
            PaintCmd::BeginSubtree { .. }
            | PaintCmd::EndSubtree
            | PaintCmd::PushClip { .. }
            | PaintCmd::PopClip
            | PaintCmd::PushIsolatedLayer { .. }
            | PaintCmd::PopIsolatedLayer
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PopPassThroughLayer
            | PaintCmd::PushMaskGroup { .. }
            | PaintCmd::BeginMaskContent
            | PaintCmd::PopMaskGroup
            | PaintCmd::BackgroundBlur { .. }
            | PaintCmd::Glass { .. }
            | PaintCmd::ApplyNoise { .. }
            | PaintCmd::InnerShadow { .. } => return Ok(ProbeOutcome::NoSurface),
        };
        builder.push_cmd(probed)?;
        Ok(ProbeOutcome::List(Box::new(builder.finish())))
    }

    fn probe_box(
        &self,
        node: ProvenanceId,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<ProbeOutcome> {
        let row = self.provenance_row(node)?;
        let [w, h] = row.size;
        if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            return Ok(ProbeOutcome::NoSurface);
        }
        let mut builder = self.derived_builder(budget)?;
        push_white_rect(&mut builder, [0.0, 0.0, w, h], row.transform)?;
        Ok(ProbeOutcome::List(Box::new(builder.finish())))
    }

    fn probe_scope(
        &self,
        scope_id: ClipScopeId,
        canvas: [f32; 4],
        budget: &RequestMemoryBudget,
    ) -> DesignResult<ProbeOutcome> {
        let scope = self.clip_scope_row(scope_id)?;
        let (open_slice, pop) = self.scope_open_slice(scope_id, scope)?;
        if self.is_backdrop_dependent_mask(scope, &open_slice) {
            let prefix_end =
                u32::try_from(open_slice.end).map_err(|_| DesignError::LimitExceeded {
                    limit: "DISPLAY_LIST_MAX_COMMANDS",
                    actual: open_slice.end as u64,
                    max: u64::from(u32::MAX),
                })?;
            return Ok(ProbeOutcome::BackdropMask {
                prefix: 0..prefix_end,
            });
        }
        let [x0, y0, x1, y1] = canvas;
        if !canvas.iter().all(|v| v.is_finite()) || x1 <= x0 || y1 <= y0 {
            return Ok(ProbeOutcome::NoSurface);
        }
        let mut builder = self.derived_builder(budget)?;
        let mut copier = ResourceCopier::new(self, &mut builder);
        copier.copy_slice(open_slice)?;
        push_white_rect(&mut builder, canvas, Transform2D::identity())?;
        builder.push_cmd(pop)?;
        Ok(ProbeOutcome::List(Box::new(builder.finish())))
    }

    fn is_backdrop_dependent_mask(&self, scope: &ClipScope, open_slice: &Range<usize>) -> bool {
        matches!(scope.kind, ClipKind::Mask(kind) if kind != MaskKind::Vector)
            && self.commands[open_slice.start + 1..open_slice.end - 1]
                .iter()
                .any(reads_backdrop)
    }

    fn derived_builder(&self, budget: &RequestMemoryBudget) -> DesignResult<DisplayListBuilder> {
        let mut builder = DisplayListBuilder::new(self.crop_bounds, None, budget.clone())?;
        builder.page_origin = self.page_origin;
        builder.is_bicubic = self.is_bicubic;
        builder.marks = NodeMarks::off();
        Ok(builder)
    }

    fn provenance_row(&self, node: ProvenanceId) -> DesignResult<&NodeProvenance> {
        usize::try_from(node.0)
            .ok()
            .and_then(|idx| self.nodes().get(idx))
            .ok_or_else(|| {
                DesignError::Internal(format!("display list has no provenance row {}", node.0))
            })
    }

    fn clip_scope_row(&self, scope: ClipScopeId) -> DesignResult<&ClipScope> {
        usize::try_from(scope.0)
            .ok()
            .and_then(|idx| self.clip_scopes().get(idx))
            .ok_or_else(|| {
                DesignError::Internal(format!("display list has no clip scope {}", scope.0))
            })
    }

    fn ancestor_scopes(&self, innermost: Option<ClipScopeId>) -> DesignResult<Vec<ClipScopeId>> {
        let mut chain = Vec::new();
        let mut cur = innermost;
        let max_scopes = self.clip_scopes().len();
        while let Some(id) = cur {
            if chain.len() >= max_scopes {
                return Err(DesignError::Internal(format!(
                    "cycle in clip_scopes at scope {}",
                    id.0
                )));
            }
            let scope = self.clip_scope_row(id)?;
            chain.push(id);
            cur = scope.parent;
        }
        chain.reverse();
        Ok(chain)
    }

    fn scope_open_slice(
        &self,
        scope_id: ClipScopeId,
        scope: &ClipScope,
    ) -> DesignResult<(Range<usize>, PaintCmd)> {
        let start = usize::try_from(scope.command).map_err(|_| {
            DesignError::Internal(format!(
                "clip scope {} command {} does not fit usize",
                scope_id.0, scope.command
            ))
        })?;
        match scope.kind {
            ClipKind::Clip | ClipKind::InvertedClip => {
                if !matches!(self.commands.get(start), Some(PaintCmd::PushClip { .. })) {
                    return Err(DesignError::Internal(format!(
                        "clip scope {} command {start} is not PushClip",
                        scope_id.0
                    )));
                }
                Ok((start..start + 1, PaintCmd::PopClip))
            }
            ClipKind::Mask(_) => {
                let content = scope.content.ok_or_else(|| {
                    DesignError::Internal(format!(
                        "mask scope {} has no BeginMaskContent",
                        scope_id.0
                    ))
                })?;
                let content_idx = usize::try_from(content).map_err(|_| {
                    DesignError::Internal(format!(
                        "mask scope {} content {} does not fit usize",
                        scope_id.0, content
                    ))
                })?;
                if start >= content_idx
                    || !matches!(
                        self.commands.get(start),
                        Some(PaintCmd::PushMaskGroup { .. })
                    )
                    || !matches!(
                        self.commands.get(content_idx),
                        Some(PaintCmd::BeginMaskContent)
                    )
                {
                    return Err(DesignError::Internal(format!(
                        "mask scope {} range {start}..={content_idx} is malformed",
                        scope_id.0
                    )));
                }
                let end = content_idx.checked_add(1).ok_or_else(|| {
                    DesignError::Internal("mask scope end index overflow".to_owned())
                })?;
                Ok((start..end, PaintCmd::PopMaskGroup))
            }
        }
    }
}

fn reads_backdrop(cmd: &PaintCmd) -> bool {
    match cmd {
        PaintCmd::BackgroundBlur { .. } | PaintCmd::Glass { .. } => true,
        PaintCmd::PushIsolatedLayer { bg_blurs, .. } => !bg_blurs.is_empty(),
        _ => false,
    }
}

fn push_white_rect(
    builder: &mut DisplayListBuilder,
    rect: [f32; 4],
    transform: Transform2D,
) -> DesignResult<()> {
    let path = builder.push_path(PathData::rect(rect))?;
    builder.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform,
        node_size: [rect[2] - rect[0], rect[3] - rect[1]],
        paint: OPAQUE_WHITE,
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })?;
    Ok(())
}

fn to_usize(value: u32, label: &str) -> DesignResult<usize> {
    usize::try_from(value)
        .map_err(|_| DesignError::Internal(format!("{label} {value} does not fit usize")))
}

fn checked_range(range: Range<u32>, len: usize, label: &str) -> DesignResult<Range<usize>> {
    let start = to_usize(range.start, label)?;
    let end = to_usize(range.end, label)?;
    if start > end || end > len {
        return Err(DesignError::Internal(format!(
            "{label} range {start}..{end} is out of bounds for {len} commands"
        )));
    }
    Ok(start..end)
}

#[cfg(test)]
#[path = "isolate_tests.rs"]
mod isolate_tests;
#[cfg(test)]
#[path = "probe_tests.rs"]
mod probe_tests;
#[cfg(test)]
#[path = "copy_test_support.rs"]
mod test_support;
