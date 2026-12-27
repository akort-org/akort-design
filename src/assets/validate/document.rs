use std::collections::{BTreeMap, BTreeSet};

use super::{AssetValidationResult, ValidationMode, validate_strict_naming_issues};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, AutoLayout, ColorRgba, Effect, EffectKind, GridTrack, LetterSpacing,
    LineHeight, LintIssue, LintSeverity, NodeId, NodeKind, NodeRecord, OverrideValue, Paint,
    PaintKind, Stroke, TextData, TextStyle, Transform2D, VariableValue,
    check_text_fill_color_conflict, is_file_reference, link_target_missing, missing_link_targets,
};
use crate::limits::DesignLimits;

pub fn validate_document(
    doc: &AkDesignDocument,
    mode: ValidationMode,
    limits: &DesignLimits,
) -> DesignResult<Vec<LintIssue>> {
    let clamped = limits.clamped_to_hard_ceilings();
    validate_structural_and_limits(doc, &clamped)?;

    // Runs on raw nodes in every mode: once paints are materialized the losing source is gone.
    let mut issues = text_paint_conflict_issues(doc);
    issues.extend(missing_link_issues(doc));
    if mode != ValidationMode::LosslessImport {
        issues.extend(validate_strict_naming_issues(doc));
    }
    Ok(issues)
}

fn missing_link_issues(doc: &AkDesignDocument) -> impl Iterator<Item = LintIssue> {
    let missing = missing_link_targets(doc).into_iter();
    missing.map(|(target, node)| LintIssue {
        rule: "link-target-missing".to_owned(),
        severity: LintSeverity::Warning,
        node_id: Some(node.as_str().to_owned()),
        file: None,
        line: None,
        message: link_target_missing(target),
        fix_hint: None,
    })
}

fn text_paint_conflict_issues(doc: &AkDesignDocument) -> Vec<LintIssue> {
    doc.nodes
        .values()
        .filter_map(|node| {
            let message = check_text_fill_color_conflict(doc, node).err()?;
            Some(LintIssue {
                rule: "text-paint-conflict".to_owned(),
                severity: if is_file_reference(node.id.as_str()) {
                    LintSeverity::Warning
                } else {
                    LintSeverity::Error
                },
                node_id: Some(node.id.as_str().to_owned()),
                file: None,
                line: None,
                message,
                fix_hint: Some(
                    "keep either `fill=` or `color=`, or give both the same value".to_owned(),
                ),
            })
        })
        .collect()
}

pub fn check_document(
    doc: &AkDesignDocument,
    mode: ValidationMode,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let issues = validate_document(doc, mode, limits)?;
    AssetValidationResult { issues }.into_result()
}

fn validate_structural_and_limits(
    doc: &AkDesignDocument,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let clamped = limits.clamped_to_hard_ceilings();
    if doc.nodes.len() > clamped.max_nodes {
        return Err(DesignError::LimitExceeded {
            limit: "max_nodes",
            actual: doc.nodes.len() as u64,
            max: clamped.max_nodes as u64,
        });
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ChildOwner<'a> {
        Page(&'a NodeId),
        Node(&'a NodeId),
    }

    let mut page_roots: BTreeSet<&NodeId> = BTreeSet::new();
    let mut non_roots: BTreeSet<&NodeId> = BTreeSet::new();
    let mut owners: BTreeMap<&NodeId, ChildOwner<'_>> = BTreeMap::new();

    for page in &doc.pages {
        if let Some(bg) = &page.background {
            check_color(bg, &format!("page `{}` background", page.id))?;
        }
        let mut seen = BTreeSet::new();
        for child_id in &page.root_children {
            if !seen.insert(child_id) {
                return Err(DesignError::Validation(format!(
                    "duplicate root child `{child_id}` in page `{}`",
                    page.id
                )));
            }
            let Some(child) = doc.nodes.get(child_id) else {
                return Err(DesignError::Validation(format!(
                    "dangling root child `{child_id}` in page `{}`",
                    page.id
                )));
            };
            if let Some(ChildOwner::Page(other_page)) =
                owners.insert(child_id, ChildOwner::Page(&page.id))
            {
                return Err(DesignError::Validation(format!(
                    "node `{child_id}` is listed as root child of multiple pages (`{other_page}` and `{}`)",
                    page.id
                )));
            }
            if let Some(parent_id) = &child.parent
                && parent_id != &page.id
            {
                return Err(DesignError::Validation(format!(
                    "root child `{child_id}` in page `{}` has inconsistent parent `{parent_id}`",
                    page.id
                )));
            }
            page_roots.insert(child_id);
        }
    }

    let mut artboard_count: usize = 0;
    for (node_id, node) in &doc.nodes {
        if node.id != *node_id {
            return Err(DesignError::Validation(format!(
                "node map key `{node_id}` does not match record id `{}`",
                node.id
            )));
        }
        if node.is_artboard || (node.kind == NodeKind::Frame && page_roots.contains(node_id)) {
            artboard_count = artboard_count.saturating_add(1);
        }
        check_node_floats(node_id, node)?;

        let mut seen = BTreeSet::new();
        for child_id in &node.children {
            if !seen.insert(child_id) {
                return Err(DesignError::Validation(format!(
                    "duplicate child `{child_id}` in node `{node_id}`"
                )));
            }
            let Some(child) = doc.nodes.get(child_id) else {
                return Err(DesignError::Validation(format!(
                    "dangling child `{child_id}` in node `{node_id}`"
                )));
            };
            if let Some(prev_owner) = owners.insert(child_id, ChildOwner::Node(node_id)) {
                return Err(match prev_owner {
                    ChildOwner::Page(page_id) => DesignError::Validation(format!(
                        "node `{child_id}` is both a root of page `{page_id}` and a child of node `{node_id}`"
                    )),
                    ChildOwner::Node(other_parent) => DesignError::Validation(format!(
                        "shared child `{child_id}` has multiple parents (`{other_parent}` and `{node_id}`)"
                    )),
                });
            }
            if child.parent.as_ref() != Some(node_id) {
                return Err(DesignError::Validation(format!(
                    "child `{child_id}` of node `{node_id}` has inconsistent parent `{:?}`",
                    child.parent
                )));
            }
            non_roots.insert(child_id);
        }
    }

    for (node_id, node) in &doc.nodes {
        if let Some(parent_id) = &node.parent {
            let matches_owner = match owners.get(node_id).copied() {
                Some(ChildOwner::Node(owner_id)) => owner_id == parent_id,
                Some(ChildOwner::Page(page_id)) => page_id == parent_id,
                None => false,
            };
            if !matches_owner {
                return Err(DesignError::Validation(format!(
                    "node `{node_id}` references parent `{parent_id}` which does not list it as a child"
                )));
            }
        }
    }

    if artboard_count > clamped.max_artboards {
        return Err(DesignError::LimitExceeded {
            limit: "max_artboards",
            actual: artboard_count as u64,
            max: clamped.max_artboards as u64,
        });
    }

    for (col_key, collection) in &doc.collections {
        for (var_key, var_def) in &collection.variables {
            for (mode_key, value) in &var_def.values_by_mode {
                let ctx = format!("variable `{col_key}.{var_key}` mode `{mode_key}`");
                match value {
                    VariableValue::Color(c) => check_color(c, &ctx)?,
                    VariableValue::Float(v) => check_finite(*v, &ctx)?,
                    VariableValue::String(_)
                    | VariableValue::Boolean(_)
                    | VariableValue::Alias { .. } => {}
                }
            }
        }
    }

    for (style_key, style) in &doc.styles {
        let ctx = format!("style `{style_key}`");
        for paint in &style.paints {
            check_paint(paint, &ctx)?;
        }
        if let Some(ts) = &style.text_style {
            check_text_style(ts, &ctx)?;
        }
        for effect in &style.effects {
            check_effect(effect, &ctx)?;
        }
    }

    check_tree_cycles_and_depth(doc, &page_roots, &non_roots, clamped.max_ast_depth)?;
    Ok(())
}

fn check_tree_cycles_and_depth(
    doc: &AkDesignDocument,
    page_roots: &BTreeSet<&NodeId>,
    non_roots: &BTreeSet<&NodeId>,
    max_depth: usize,
) -> DesignResult<()> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum VisitState {
        Visiting,
        Visited,
    }

    let mut roots: Vec<&NodeId> = Vec::new();
    let mut queued: BTreeSet<&NodeId> = BTreeSet::new();
    for id in page_roots {
        if queued.insert(id) {
            roots.push(id);
        }
    }
    for id in doc.nodes.keys() {
        if !non_roots.contains(id) && queued.insert(id) {
            roots.push(id);
        }
    }

    let mut state: BTreeMap<&NodeId, VisitState> = BTreeMap::new();
    let mut subtree_height: BTreeMap<&NodeId, usize> = BTreeMap::new();
    let mut stack: Vec<(&NodeId, usize, bool)> = Vec::new();

    for root in roots {
        if let Some(&height) = subtree_height.get(root) {
            if height > max_depth {
                return Err(DesignError::LimitExceeded {
                    limit: "max_ast_depth",
                    actual: height as u64,
                    max: max_depth as u64,
                });
            }
            continue;
        }
        stack.push((root, 1, false));
        while let Some((node_id, depth, exiting)) = stack.pop() {
            if exiting {
                let mut max_child_height: usize = 0;
                if let Some(node) = doc.nodes.get(node_id) {
                    for child in &node.children {
                        if let Some(&h) = subtree_height.get(child) {
                            max_child_height = max_child_height.max(h);
                        }
                    }
                }
                let height = max_child_height.saturating_add(1);
                subtree_height.insert(node_id, height);
                state.insert(node_id, VisitState::Visited);
                let total_depth = depth.saturating_add(height.saturating_sub(1));
                if total_depth > max_depth {
                    return Err(DesignError::LimitExceeded {
                        limit: "max_ast_depth",
                        actual: total_depth as u64,
                        max: max_depth as u64,
                    });
                }
                continue;
            }
            if depth > max_depth {
                return Err(DesignError::LimitExceeded {
                    limit: "max_ast_depth",
                    actual: depth as u64,
                    max: max_depth as u64,
                });
            }
            if state.get(node_id) == Some(&VisitState::Visiting) {
                return Err(DesignError::Validation(format!(
                    "cycle detected in node tree involving `{node_id}`"
                )));
            }
            if state.get(node_id) == Some(&VisitState::Visited) {
                let height = subtree_height.get(node_id).copied().unwrap_or(1);
                let total_depth = depth.saturating_add(height.saturating_sub(1));
                if total_depth > max_depth {
                    return Err(DesignError::LimitExceeded {
                        limit: "max_ast_depth",
                        actual: total_depth as u64,
                        max: max_depth as u64,
                    });
                }
                continue;
            }
            state.insert(node_id, VisitState::Visiting);
            stack.push((node_id, depth, true));
            if let Some(node) = doc.nodes.get(node_id) {
                for child in node.children.iter().rev() {
                    if state.get(child) == Some(&VisitState::Visiting) {
                        return Err(DesignError::Validation(format!(
                            "cycle detected in node tree: `{node_id}` -> `{child}`"
                        )));
                    }
                    let next_depth = depth.saturating_add(1);
                    if next_depth > max_depth {
                        return Err(DesignError::LimitExceeded {
                            limit: "max_ast_depth",
                            actual: next_depth as u64,
                            max: max_depth as u64,
                        });
                    }
                    stack.push((child, next_depth, false));
                }
            }
        }
    }

    for node_id in doc.nodes.keys() {
        if !state.contains_key(node_id) {
            return Err(DesignError::Validation(format!(
                "cycle detected in disconnected node group involving `{node_id}`"
            )));
        }
    }

    Ok(())
}

fn check_finite(value: f32, ctx: &str) -> DesignResult<()> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(DesignError::Validation(format!(
            "non-finite float `{value}` in {ctx}"
        )))
    }
}

fn check_opt_finite(value: Option<f32>, ctx: &str) -> DesignResult<()> {
    if let Some(v) = value {
        check_finite(v, ctx)?;
    }
    Ok(())
}

fn check_color(color: &ColorRgba, ctx: &str) -> DesignResult<()> {
    check_finite(color.r, ctx)?;
    check_finite(color.g, ctx)?;
    check_finite(color.b, ctx)?;
    check_finite(color.a, ctx)
}

fn check_transform(t: &Transform2D, ctx: &str) -> DesignResult<()> {
    check_finite(t.m00, ctx)?;
    check_finite(t.m01, ctx)?;
    check_finite(t.m02, ctx)?;
    check_finite(t.m10, ctx)?;
    check_finite(t.m11, ctx)?;
    check_finite(t.m12, ctx)
}

fn check_paint(paint: &Paint, ctx: &str) -> DesignResult<()> {
    check_finite(paint.opacity, ctx)?;
    match &paint.kind {
        PaintKind::Solid { color, .. } => check_color(color, ctx)?,
        PaintKind::GradientLinear {
            stops, transform, ..
        }
        | PaintKind::GradientRadial {
            stops, transform, ..
        }
        | PaintKind::GradientAngular {
            stops, transform, ..
        }
        | PaintKind::GradientDiamond {
            stops, transform, ..
        } => {
            for stop in stops {
                check_finite(stop.position, ctx)?;
                check_color(&stop.color, ctx)?;
            }
            check_transform(transform, ctx)?;
        }
        PaintKind::Image {
            image_transform,
            scaling_factor,
            filters,
            rotation,
            ..
        } => {
            check_finite(*rotation, ctx)?;
            if let Some(t) = image_transform {
                check_transform(t, ctx)?;
            }
            check_finite(*scaling_factor, ctx)?;
            if let Some(f) = filters {
                check_finite(f.exposure, ctx)?;
                check_finite(f.contrast, ctx)?;
                check_finite(f.saturation, ctx)?;
                check_finite(f.temperature, ctx)?;
                check_finite(f.tint, ctx)?;
                check_finite(f.highlights, ctx)?;
                check_finite(f.shadows, ctx)?;
            }
        }
        PaintKind::Pattern { .. } | PaintKind::Video { .. } | PaintKind::Custom { .. } => {}
    }
    Ok(())
}

fn check_stroke(stroke: &Stroke, ctx: &str) -> DesignResult<()> {
    check_paint(&stroke.paint, ctx)?;
    check_finite(stroke.weight, ctx)?;
    check_finite(stroke.miter_limit, ctx)?;
    for dash in &stroke.dash_pattern {
        check_finite(*dash, ctx)?;
    }
    Ok(())
}

fn check_effect(effect: &Effect, ctx: &str) -> DesignResult<()> {
    match &effect.kind {
        EffectKind::DropShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
            ..
        }
        | EffectKind::InnerShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
        } => {
            check_color(color, ctx)?;
            check_finite(*offset_x, ctx)?;
            check_finite(*offset_y, ctx)?;
            check_finite(*radius, ctx)?;
            check_finite(*spread, ctx)?;
        }
        EffectKind::LayerBlur { radius } | EffectKind::BackgroundBlur { radius } => {
            check_finite(*radius, ctx)?;
        }
        EffectKind::Exotic { .. } => {
            if let Some(pb) = crate::ir::ProgressiveBlur::of(&effect.kind) {
                check_finite(pb.start_radius, ctx)?;
                check_finite(pb.end_radius, ctx)?;
            } else if let Some(noise) = crate::ir::NoiseEffect::of(&effect.kind) {
                check_finite(noise.size[0], ctx)?;
                check_finite(noise.size[1], ctx)?;
                check_finite(noise.density, ctx)?;
                check_finite(noise.opacity, ctx)?;
            } else if let Some(tex) = crate::ir::TextureEffect::of(&effect.kind) {
                check_finite(tex.size[0], ctx)?;
                check_finite(tex.size[1], ctx)?;
                check_finite(tex.radius, ctx)?;
            }
        }
    }
    Ok(())
}

fn check_auto_layout(al: &AutoLayout, ctx: &str) -> DesignResult<()> {
    check_finite(al.gap, ctx)?;
    check_opt_finite(al.counter_axis_spacing, ctx)?;
    check_finite(al.padding.top, ctx)?;
    check_finite(al.padding.right, ctx)?;
    check_finite(al.padding.bottom, ctx)?;
    check_finite(al.padding.left, ctx)?;
    for track in al.grid_columns.iter().chain(al.grid_rows.iter()) {
        if let GridTrack::Fixed(v) | GridTrack::Fr(v) = track {
            check_finite(*v, ctx)?;
        }
    }
    Ok(())
}

fn check_text_style(style: &TextStyle, ctx: &str) -> DesignResult<()> {
    check_finite(style.font_size, ctx)?;
    if let LineHeight::Pixels(v) | LineHeight::Percent(v) = style.line_height {
        check_finite(v, ctx)?;
    }
    let (LetterSpacing::Pixels(ls) | LetterSpacing::Percent(ls)) = style.letter_spacing;
    check_finite(ls, ctx)?;
    if let Some(color) = &style.color {
        check_color(color, ctx)?;
    }
    Ok(())
}

fn check_text(text: &TextData, ctx: &str) -> DesignResult<()> {
    check_text_style(&text.default_style, ctx)?;
    for run in &text.runs {
        check_text_style(&run.style, ctx)?;
    }
    check_finite(text.paragraph_spacing, ctx)?;
    check_finite(text.paragraph_indent, ctx)
}

fn check_node_floats(node_id: &NodeId, node: &NodeRecord) -> DesignResult<()> {
    let ctx = format!("node `{node_id}`");
    check_finite(node.opacity, &ctx)?;
    check_transform(&node.transform, &ctx)?;
    check_finite(node.width, &ctx)?;
    check_finite(node.height, &ctx)?;
    check_finite(node.rotation, &ctx)?;
    if let Some(matrix) = &node.matrix {
        check_transform(matrix, &ctx)?;
    }
    check_finite(node.corner_radii.top_left, &ctx)?;
    check_finite(node.corner_radii.top_right, &ctx)?;
    check_finite(node.corner_radii.bottom_right, &ctx)?;
    check_finite(node.corner_radii.bottom_left, &ctx)?;
    check_finite(node.corner_smoothing, &ctx)?;
    for paint in &node.fills {
        check_paint(paint, &ctx)?;
    }
    for stroke in &node.strokes {
        check_stroke(stroke, &ctx)?;
    }
    if let Some(weights) = &node.stroke_weights {
        check_finite(weights.top, &ctx)?;
        check_finite(weights.right, &ctx)?;
        check_finite(weights.bottom, &ctx)?;
        check_finite(weights.left, &ctx)?;
    }
    for effect in &node.effects {
        check_effect(effect, &ctx)?;
    }
    if let Some(al) = &node.auto_layout {
        check_auto_layout(al, &ctx)?;
    }
    check_finite(node.layout_grow, &ctx)?;
    check_opt_finite(node.min_width, &ctx)?;
    check_opt_finite(node.max_width, &ctx)?;
    check_opt_finite(node.min_height, &ctx)?;
    check_opt_finite(node.max_height, &ctx)?;
    if let Some(text) = &node.text {
        check_text(text, &ctx)?;
    }
    if let Some(arc) = &node.ellipse_arc {
        check_finite(arc.start_angle, &ctx)?;
        check_finite(arc.end_angle, &ctx)?;
        check_finite(arc.inner_radius, &ctx)?;
    }
    check_opt_finite(node.star_inner_radius, &ctx)?;
    for ov in &node.instance_overrides {
        match &ov.value {
            OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) => {
                for paint in paints {
                    check_paint(paint, &ctx)?;
                }
            }
            OverrideValue::Opacity(opacity) => {
                check_finite(*opacity, &ctx)?;
            }
            OverrideValue::Size { width, height } => {
                check_finite(*width, &ctx)?;
                check_finite(*height, &ctx)?;
            }
            OverrideValue::Layer(layer) => {
                for value in layer.float_values() {
                    check_finite(value, &ctx)?;
                }
            }
            OverrideValue::Text(_)
            | OverrideValue::Icon(_)
            | OverrideValue::ImageAsset(_)
            | OverrideValue::Visible(_)
            | OverrideValue::Property(_)
            | OverrideValue::ComponentSwap(_) => {}
        }
    }
    Ok(())
}
