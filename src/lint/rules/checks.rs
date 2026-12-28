use crate::ir::binding::BindingField;
use crate::ir::{
    AkDesignDocument, BlendMode, ExpandedInstance, LayoutBox, LayoutMode, LintIssue, LintSeverity,
    NodeKind, ProjectSourceIndex, ResolvedView, SharedStyle, SharedStyleKind, TextStyle,
    Transform2D, is_valid_spacing_grid,
};
use crate::layout::build_local_transform2d;
use crate::lint::contrast;

use super::{
    LintConfig, OverlapAnalysis, PIXEL_TOLERANCE, RULE_CONSISTENT_RADIUS, RULE_CONSISTENT_SPACING,
    RULE_CONSISTENT_TYPOGRAPHY, RULE_MAX_NESTING_DEPTH, RULE_MIN_TEXT_SIZE,
    RULE_NO_DETACHED_OPACITY, RULE_NO_EMPTY_FRAMES, RULE_NO_HARDCODED_COLORS,
    RULE_NO_HIDDEN_LAYERS, RULE_NO_OVERLAPPING_SIBLINGS, RULE_NO_PARENT_OVERFLOW,
    RULE_NO_PLACEHOLDER_NAMES, RULE_NO_REDUNDANT_GROUPS, RULE_NO_ZERO_SIZE, RULE_PIXEL_PERFECT,
    RULE_TOUCH_TARGET_SIZE, RULE_WCAG_CONTRAST, collect_color_tokens, collect_radius_tokens,
    collect_spacing_tokens, compute_depths, detect_overlaps, find_matching_color_token,
    find_matching_text_style, has_binding, has_text_color_binding, has_uncovered_text,
    has_visible_effects, has_visible_fills, has_visible_strokes, is_fractional,
    is_fractional_beyond, is_interactive_node, is_on_grid, is_placeholder_name, make_issue,
    nearest_grid_value, nearest_scale_value, parent_controls_child_position, radius_fields_for,
    run_covers_text, spacing_fields_for,
};

/// Offset of an occurrence inside its parent, with the rounding error to forgive on it.
struct ParentOffset {
    x: f32,
    y: f32,
    tolerance: f32,
}

/// World transform of `inst`'s parent; page roots sit directly in world space.
fn parent_world_transform(
    inst: &ExpandedInstance,
    parent: Option<&ExpandedInstance>,
    resolved: &ResolvedView,
) -> Transform2D {
    let (Some(parent_occ), Some(parent)) = (&inst.parent, parent) else {
        return Transform2D::identity();
    };
    if let Some(world) = resolved.world_transforms.get(parent_occ) {
        return *world;
    }
    // Views built without world transforms still carry the parent's world-space box.
    resolved
        .layout
        .get(parent_occ)
        .map_or_else(Transform2D::identity, |bx| {
            build_local_transform2d(bx.x, bx.y, bx.width, bx.height, &parent.effective_node)
        })
}

/// Maps the world-space `bx` origin back into parent space, so an ancestor's fraction or rotation is not blamed on the child.
fn parent_relative_offset(
    inst: &ExpandedInstance,
    parent: Option<&ExpandedInstance>,
    bx: &LayoutBox,
    resolved: &ResolvedView,
) -> ParentOffset {
    let world = parent_world_transform(inst, parent, resolved);
    let [m00, m01, m10, m11] = [world.m00, world.m01, world.m10, world.m11].map(f64::from);
    let det = m00 * m11 - m01 * m10;
    if !det.is_finite() || det.abs() <= 1e-6 {
        // A collapsed parent has no inverse; the authored offset is already in parent space.
        let local = &inst.effective_node.transform;
        return ParentOffset {
            x: local.m02,
            y: local.m12,
            tolerance: PIXEL_TOLERANCE,
        };
    }
    let dx = f64::from(bx.x) - f64::from(world.m02);
    let dy = f64::from(bx.y) - f64::from(world.m12);
    // World coordinates are f32, so their rounding error grows with magnitude and the inverse scale.
    let magnitude = [bx.x, bx.y, world.m02, world.m12]
        .into_iter()
        .fold(0.0_f32, |acc, v| acc.max(v.abs()));
    let inverse_scale = (m11.abs() + m01.abs()).max(m10.abs() + m00.abs()) / det.abs();
    let rounding = 8.0 * f64::from(f32::EPSILON) * f64::from(magnitude) * inverse_scale;
    ParentOffset {
        x: ((m11 * dx - m01 * dy) / det) as f32,
        y: ((m00 * dy - m10 * dx) / det) as f32,
        tolerance: PIXEL_TOLERANCE.max(rounding as f32),
    }
}

pub(crate) fn run_rules(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    config: &LintConfig,
) -> (Vec<LintIssue>, OverlapAnalysis) {
    let mut issues = Vec::new();
    let color_tokens = collect_color_tokens(resolved);
    let radius_tokens = collect_radius_tokens(doc, resolved);
    let spacing_tokens = collect_spacing_tokens(doc, resolved);
    let spacing_grid = config.effective_spacing_grid(None);
    let text_styles: Vec<(&str, &SharedStyle, &TextStyle)> = doc
        .styles
        .iter()
        .filter_map(|(k, s)| {
            if s.kind == SharedStyleKind::Text {
                s.text_style.as_ref().map(|ts| (k.as_str(), s, ts))
            } else {
                None
            }
        })
        .collect();
    let depths = compute_depths(resolved);

    for (occ_id, inst) in &resolved.instances {
        let node = &inst.effective_node;
        let source_id = &inst.source_node_id;
        let is_doc_root = matches!(node.kind, NodeKind::Document | NodeKind::Canvas);
        if is_doc_root {
            continue;
        }

        if config.is_rule_enabled(RULE_NO_HIDDEN_LAYERS) && !node.visible {
            issues.push(make_issue(
                RULE_NO_HIDDEN_LAYERS,
                config.effective_severity(LintSeverity::Info),
                Some(source_id),
                doc,
                source_index,
                format!("Layer `{}` is hidden (`visible = false`)", node.name),
                Some("Remove unused hidden layers or restore visibility".to_owned()),
            ));
        }

        if config.is_rule_enabled(RULE_NO_PLACEHOLDER_NAMES) && is_placeholder_name(&node.name) {
            issues.push(make_issue(
                RULE_NO_PLACEHOLDER_NAMES,
                LintSeverity::Error,
                Some(source_id),
                doc,
                source_index,
                format!("Node `{}` uses a placeholder name", node.name),
                Some("Rename this layer to a descriptive semantic name".to_owned()),
            ));
        }

        if config.is_rule_enabled(RULE_MAX_NESTING_DEPTH)
            && let Some(&depth) = depths.get(occ_id)
            && depth > config.max_nesting_depth
        {
            issues.push(make_issue(
                RULE_MAX_NESTING_DEPTH,
                config.effective_severity(LintSeverity::Warning),
                Some(source_id),
                doc,
                source_index,
                format!(
                    "Node `{}` nesting depth {depth} exceeds limit {}",
                    node.name, config.max_nesting_depth
                ),
                Some("Flatten unnecessary wrapper frames or extract a sub-component".to_owned()),
            ));
        }

        if !node.visible {
            continue;
        }

        if config.is_rule_enabled(RULE_NO_DETACHED_OPACITY) {
            if !(0.0..=1.0).contains(&node.opacity) {
                issues.push(make_issue(
                    RULE_NO_DETACHED_OPACITY,
                    config.effective_severity(LintSeverity::Warning),
                    Some(source_id),
                    doc,
                    source_index,
                    format!(
                        "Node `{}` has out-of-range opacity {}",
                        node.name, node.opacity
                    ),
                    Some("Clamp opacity into [0.0, 1.0]".to_owned()),
                ));
            } else if node.opacity > 0.0 && node.opacity < config.min_opacity_threshold {
                issues.push(make_issue(
                    RULE_NO_DETACHED_OPACITY,
                    config.effective_severity(LintSeverity::Warning),
                    Some(source_id),
                    doc,
                    source_index,
                    format!(
                        "Node `{}` has near-invisible opacity {:.3} (< {:.2})",
                        node.name, node.opacity, config.min_opacity_threshold
                    ),
                    Some("Hide the layer explicitly or raise opacity".to_owned()),
                ));
            }
        }

        let layout_box = resolved.layout.get(occ_id).copied();
        let (eff_w, eff_h) = layout_box
            .map(|bx| (bx.width, bx.height))
            .unwrap_or((node.width, node.height));

        if config.is_rule_enabled(RULE_PIXEL_PERFECT)
            && let Some(bx) = layout_box
        {
            let mut frac_fields = Vec::new();
            let parent = inst
                .parent
                .as_ref()
                .and_then(|occ| resolved.instances.get(occ));
            if !parent_controls_child_position(node, parent.map(|p| &p.effective_node)) {
                let offset = parent_relative_offset(inst, parent, &bx, resolved);
                if is_fractional_beyond(offset.x, offset.tolerance) {
                    frac_fields.push(format!("x={:.2}", offset.x));
                }
                if is_fractional_beyond(offset.y, offset.tolerance) {
                    frac_fields.push(format!("y={:.2}", offset.y));
                }
            }
            if is_fractional(bx.width) {
                frac_fields.push(format!("width={:.2}", bx.width));
            }
            if is_fractional(bx.height) {
                frac_fields.push(format!("height={:.2}", bx.height));
            }
            if !frac_fields.is_empty() {
                issues.push(make_issue(
                    RULE_PIXEL_PERFECT,
                    config.effective_severity(LintSeverity::Warning),
                    Some(source_id),
                    doc,
                    source_index,
                    format!(
                        "Node `{}` has fractional layout values: {}",
                        node.name,
                        frac_fields.join(", ")
                    ),
                    Some("Snap coordinates and dimensions to whole pixels".to_owned()),
                ));
            }
        }

        if config.is_rule_enabled(RULE_NO_ZERO_SIZE)
            && node.kind != NodeKind::Line
            && (eff_w <= 0.0 || eff_h <= 0.0)
        {
            issues.push(make_issue(
                RULE_NO_ZERO_SIZE,
                config.effective_severity(LintSeverity::Warning),
                Some(source_id),
                doc,
                source_index,
                format!(
                    "Node `{}` has zero or negative dimensions ({eff_w:.2}x{eff_h:.2})",
                    node.name
                ),
                Some("Set explicit positive width and height or hug content".to_owned()),
            ));
        }

        if config.is_rule_enabled(RULE_TOUCH_TARGET_SIZE)
            && is_interactive_node(node, doc)
            && (eff_w > 0.0 || eff_h > 0.0)
            && (eff_w < config.min_touch_target || eff_h < config.min_touch_target)
        {
            issues.push(make_issue(
                RULE_TOUCH_TARGET_SIZE,
                config.effective_severity(LintSeverity::Warning),
                Some(source_id),
                doc,
                source_index,
                format!(
                    "Interactive node `{}` is {eff_w:.1}x{eff_h:.1}px (< {:.1}x{:.1}px minimum)",
                    node.name, config.min_touch_target, config.min_touch_target
                ),
                Some(format!(
                    "Expand hit target to at least {:.0}x{:.0}px",
                    config.min_touch_target, config.min_touch_target
                )),
            ));
        }

        if config.is_rule_enabled(RULE_NO_EMPTY_FRAMES)
            && matches!(
                node.kind,
                NodeKind::Frame | NodeKind::Group | NodeKind::Section
            )
            && inst.children.is_empty()
            && node.children.is_empty()
            && node.slot_name.is_none()
            && !has_visible_fills(node)
            && !has_visible_strokes(node)
            && !has_visible_effects(node)
        {
            issues.push(make_issue(
                RULE_NO_EMPTY_FRAMES,
                config.effective_severity(LintSeverity::Warning),
                Some(source_id),
                doc,
                source_index,
                format!(
                    "Container `{}` has no children or visible styling",
                    node.name
                ),
                Some("Remove the empty container or add content/styling".to_owned()),
            ));
        }

        if config.is_rule_enabled(RULE_NO_REDUNDANT_GROUPS)
            && matches!(node.kind, NodeKind::Group | NodeKind::Frame)
            && !node.is_artboard
            && node.slot_name.is_none()
            && inst.children.len() == 1
            && !has_visible_fills(node)
            && !has_visible_strokes(node)
            && !has_visible_effects(node)
            && !node.clips_content
            && !node.is_mask
            && (node.opacity - 1.0).abs() < 1e-4
            && matches!(node.blend_mode, BlendMode::PassThrough | BlendMode::Normal)
            && node.rotation.abs() < 1e-4
            && !node.flip_x
            && !node.flip_y
            && node.corner_radii.top_left == 0.0
            && node.corner_radii.top_right == 0.0
            && node.corner_radii.bottom_right == 0.0
            && node.corner_radii.bottom_left == 0.0
            && node
                .auto_layout
                .as_ref()
                .is_none_or(|al| al.mode == LayoutMode::None)
            && node.pinned_modes.is_empty()
            && node.variable_bindings.fields.is_empty()
        {
            issues.push(make_issue(
                RULE_NO_REDUNDANT_GROUPS,
                config.effective_severity(LintSeverity::Info),
                Some(source_id),
                doc,
                source_index,
                format!(
                    "Wrapper `{}` has a single child and no visual or layout role",
                    node.name
                ),
                Some("Unwrap the redundant container and promote its child".to_owned()),
            ));
        }

        if config.is_rule_enabled(RULE_CONSISTENT_SPACING)
            && let Some(al) = &node.auto_layout
            && al.mode != LayoutMode::None
            && is_valid_spacing_grid(spacing_grid)
        {
            for (spec, val) in spacing_fields_for(al) {
                if val <= 0.0 || has_binding(node, spec.field) {
                    continue;
                }
                let label = spec.bind_key;
                if !is_on_grid(val, spacing_grid, 1e-2) {
                    let hint = if let Some((tok_name, _)) = spacing_tokens.find(val, 1e-2) {
                        format!("Bind `{label}` to spacing token `{tok_name}`")
                    } else {
                        format!(
                            "Snap `{label}` to {}px (grid step {spacing_grid}px)",
                            nearest_grid_value(val, spacing_grid)
                        )
                    };
                    issues.push(make_issue(
                        RULE_CONSISTENT_SPACING,
                        config.effective_severity(LintSeverity::Warning),
                        Some(source_id),
                        doc,
                        source_index,
                        format!(
                            "Node `{}` has off-grid `{label}` value {val:.2}px (expected multiple of {spacing_grid}px)",
                            node.name
                        ),
                        Some(hint),
                    ));
                }
            }
        }

        if config.is_rule_enabled(RULE_CONSISTENT_RADIUS) {
            for (spec, radius) in radius_fields_for(&node.corner_radii) {
                if radius <= 0.0 || has_binding(node, spec.field) {
                    continue;
                }
                let tok_match = radius_tokens.find(radius, config.radius_match_tolerance);
                let on_scale = config
                    .radius_scale
                    .iter()
                    .any(|&s| (radius - s).abs() <= config.radius_match_tolerance);
                if let Some((tok_name, _)) = tok_match {
                    issues.push(make_issue(
                        RULE_CONSISTENT_RADIUS,
                        config.effective_severity(LintSeverity::Warning),
                        Some(source_id),
                        doc,
                        source_index,
                        format!(
                            "Node `{}` corner `{}` radius {radius:.1}px is unbound and matches token `{tok_name}`",
                            node.name,
                            spec.bind_key
                                .strip_prefix("corner_radius.")
                                .unwrap_or(spec.bind_key)
                        ),
                        Some(format!("Bind `{}` to token `{tok_name}`", spec.bind_key)),
                    ));
                } else if !on_scale {
                    let hint = nearest_scale_value(radius, &config.radius_scale).map(|s| {
                        format!("Snap `{}` to nearest scale value {s:.0}px", spec.bind_key)
                    });
                    issues.push(make_issue(
                        RULE_CONSISTENT_RADIUS,
                        config.effective_severity(LintSeverity::Warning),
                        Some(source_id),
                        doc,
                        source_index,
                        format!(
                            "Node `{}` corner `{}` radius {radius:.1}px is off the radius scale",
                            node.name,
                            spec.bind_key
                                .strip_prefix("corner_radius.")
                                .unwrap_or(spec.bind_key)
                        ),
                        hint,
                    ));
                }
            }
        }

        if config.is_rule_enabled(RULE_NO_HARDCODED_COLORS) && !color_tokens.is_empty() {
            for (idx, fill) in node.fills.iter().enumerate() {
                if !fill.visible {
                    continue;
                }
                if has_binding(node, BindingField::Fill(idx)) {
                    continue;
                }
                if let crate::ir::PaintKind::Solid { color, token_ref } = &fill.kind
                    && token_ref.is_none()
                    && let Some(tok_name) = find_matching_color_token(
                        *color,
                        &color_tokens,
                        config.color_match_tolerance,
                    )
                {
                    issues.push(make_issue(
                        RULE_NO_HARDCODED_COLORS,
                        config.effective_severity(LintSeverity::Warning),
                        Some(source_id),
                        doc,
                        source_index,
                        format!(
                            "Node `{}` fill[{idx}] uses hardcoded color {} matching token `{tok_name}`",
                            node.name,
                            color.to_hex_string()
                        ),
                        Some(format!("Bind `fills[{idx}]` to color token `{tok_name}`")),
                    ));
                }
            }
            for (idx, stroke) in node.strokes.iter().enumerate() {
                if !stroke.paint.visible {
                    continue;
                }
                if has_binding(node, BindingField::Stroke(idx)) {
                    continue;
                }
                if let crate::ir::PaintKind::Solid { color, token_ref } = &stroke.paint.kind
                    && token_ref.is_none()
                    && let Some(tok_name) = find_matching_color_token(
                        *color,
                        &color_tokens,
                        config.color_match_tolerance,
                    )
                {
                    issues.push(make_issue(
                        RULE_NO_HARDCODED_COLORS,
                        config.effective_severity(LintSeverity::Warning),
                        Some(source_id),
                        doc,
                        source_index,
                        format!(
                            "Node `{}` stroke[{idx}] uses hardcoded color {} matching token `{tok_name}`",
                            node.name,
                            color.to_hex_string()
                        ),
                        Some(format!("Bind `strokes[{idx}]` to color token `{tok_name}`")),
                    ));
                }
            }
            if let Some(text) = &node.text
                && text.default_style.color_token.is_none()
                && !has_text_color_binding(node)
                && let Some(color) = text.default_style.color
                && let Some(tok_name) =
                    find_matching_color_token(color, &color_tokens, config.color_match_tolerance)
            {
                issues.push(make_issue(
                    RULE_NO_HARDCODED_COLORS,
                    config.effective_severity(LintSeverity::Warning),
                    Some(source_id),
                    doc,
                    source_index,
                    format!(
                        "Node `{}` text uses hardcoded color {} matching token `{tok_name}`",
                        node.name,
                        color.to_hex_string()
                    ),
                    Some(format!("Bind text color to token `{tok_name}`")),
                ));
            }
        }

        if node.kind == NodeKind::Text
            && let Some(text) = &node.text
        {
            if config.is_rule_enabled(RULE_MIN_TEXT_SIZE) {
                let smallest = if text.content.is_empty() || text.runs.is_empty() {
                    Some(text.default_style.font_size)
                } else {
                    let ignore_ws = !text.content.trim().is_empty();
                    let mut min_size: Option<f32> =
                        has_uncovered_text(&text.content, &text.runs, ignore_ws)
                            .then_some(text.default_style.font_size);
                    for run in &text.runs {
                        if run_covers_text(&text.content, run, ignore_ws) {
                            let eff_size = if run.style.font_size > 0.0 {
                                run.style.font_size
                            } else {
                                text.default_style.font_size
                            };
                            min_size = Some(match min_size {
                                Some(cur) => cur.min(eff_size),
                                None => eff_size,
                            });
                        }
                    }
                    min_size
                };
                if let Some(smallest) = smallest
                    && smallest < config.min_text_size
                {
                    issues.push(make_issue(
                        RULE_MIN_TEXT_SIZE,
                        config.effective_severity(LintSeverity::Warning),
                        Some(source_id),
                        doc,
                        source_index,
                        format!(
                            "Text node `{}` uses font size {smallest:.1}px (< {:.1}px minimum)",
                            node.name, config.min_text_size
                        ),
                        Some(format!(
                            "Increase font size to at least {:.0}px",
                            config.min_text_size
                        )),
                    ));
                }
            }

            if config.is_rule_enabled(RULE_CONSISTENT_TYPOGRAPHY)
                && !text_styles.is_empty()
                && !node.style_refs.contains_key("text")
                && !node.style_refs.contains_key("text_style")
                && let Some((style_key, shared)) =
                    find_matching_text_style(&text.default_style, &text_styles)
            {
                issues.push(make_issue(
                    RULE_CONSISTENT_TYPOGRAPHY,
                    config.effective_severity(LintSeverity::Warning),
                    Some(source_id),
                    doc,
                    source_index,
                    format!(
                        "Text node `{}` matches shared text style `{}` (`{style_key}`) without referencing it",
                        node.name, shared.name
                    ),
                    Some(format!("Bind `style_refs.text` to `{style_key}`")),
                ));
            }

            if config.is_rule_enabled(RULE_WCAG_CONTRAST)
                && node.opacity > 0.0
                && !text.content.trim().is_empty()
                && contrast::has_visible_ancestor_chain(occ_id, doc, resolved)
                && !contrast::has_unknown_backdrop(occ_id, doc, resolved)
            {
                let has_uncovered = has_uncovered_text(&text.content, &text.runs, true);
                if has_uncovered
                    && let Some(fg) = contrast::resolve_text_foreground(occ_id, node, resolved)
                {
                    let (eff_fg, eff_bg) =
                        contrast::resolve_effective_text_pair(occ_id, fg, doc, resolved);
                    let ratio = contrast::contrast_ratio(eff_fg, eff_bg);
                    let font_size = text.default_style.font_size;
                    let weight = text.default_style.font.weight;
                    let threshold = contrast::required_contrast_ratio(font_size, weight);
                    if ratio < threshold {
                        let size_label = if contrast::is_large_text(font_size, weight) {
                            "large"
                        } else {
                            "normal"
                        };
                        issues.push(make_issue(
                            RULE_WCAG_CONTRAST,
                            LintSeverity::Error,
                            Some(source_id),
                            doc,
                            source_index,
                            format!(
                                "Text node `{}` contrast ratio {ratio:.2}:1 is below WCAG AA {threshold:.1}:1 ({size_label} text, fg {}, bg {})",
                                node.name,
                                eff_fg.to_hex_string(),
                                eff_bg.to_hex_string()
                            ),
                            Some(format!(
                                "Adjust foreground or background color to achieve at least {threshold:.1}:1 contrast"
                            )),
                        ));
                    }
                }

                for (run_idx, run) in text.runs.iter().enumerate() {
                    if !run_covers_text(&text.content, run, true) {
                        continue;
                    }
                    if let Some(run_fg) =
                        contrast::resolve_run_foreground(occ_id, node, run_idx, run, resolved)
                    {
                        let font_size = if run.style.font_size > 0.0 {
                            run.style.font_size
                        } else {
                            text.default_style.font_size
                        };
                        let weight = if run.style.font.weight > 0 {
                            run.style.font.weight
                        } else {
                            text.default_style.font.weight
                        };
                        let (eff_fg, eff_bg) =
                            contrast::resolve_effective_text_pair(occ_id, run_fg, doc, resolved);
                        let ratio = contrast::contrast_ratio(eff_fg, eff_bg);
                        let threshold = contrast::required_contrast_ratio(font_size, weight);
                        if ratio < threshold {
                            let size_label = if contrast::is_large_text(font_size, weight) {
                                "large"
                            } else {
                                "normal"
                            };
                            issues.push(make_issue(
                                RULE_WCAG_CONTRAST,
                                LintSeverity::Error,
                                Some(source_id),
                                doc,
                                source_index,
                                format!(
                                    "Text node `{}` span[{run_idx}] ({}..{}) contrast ratio {ratio:.2}:1 is below WCAG AA {threshold:.1}:1 ({size_label} text, fg {}, bg {})",
                                    node.name,
                                    run.start,
                                    run.end,
                                    eff_fg.to_hex_string(),
                                    eff_bg.to_hex_string()
                                ),
                                Some(format!(
                                    "Adjust foreground or background color of span[{run_idx}] to achieve at least {threshold:.1}:1 contrast"
                                )),
                            ));
                        }
                    }
                }
            }
        }
    }

    let check_overlaps = config.is_rule_enabled(RULE_NO_OVERLAPPING_SIBLINGS);
    let check_overflow = config.is_rule_enabled(RULE_NO_PARENT_OVERFLOW);
    let overlaps = if check_overlaps || check_overflow {
        detect_overlaps(doc, resolved, config)
    } else {
        OverlapAnalysis::default()
    };

    for report in &overlaps.reports {
        if report.kind == "sibling-overlap" && check_overlaps {
            let source_a = resolved.instances.get(&report.a).map(|i| &i.source_node_id);
            issues.push(make_issue(
                RULE_NO_OVERLAPPING_SIBLINGS,
                config.effective_severity(LintSeverity::Warning),
                source_a,
                doc,
                source_index,
                format!(
                    "Siblings `{}` and `{}` overlap by {:.1}px²",
                    report.a, report.b, report.intersection_area
                ),
                Some(
                    "Adjust positions or enable auto-layout spacing to separate siblings"
                        .to_owned(),
                ),
            ));
        } else if report.kind == "parent-overflow" && check_overflow {
            let source_b = resolved.instances.get(&report.b).map(|i| &i.source_node_id);
            issues.push(make_issue(
                RULE_NO_PARENT_OVERFLOW,
                config.effective_severity(LintSeverity::Warning),
                source_b,
                doc,
                source_index,
                format!(
                    "Child `{}` overflows parent `{}` by {:.1}px²",
                    report.b, report.a, report.intersection_area
                ),
                Some(
                    "Resize/reposition the child or enable `clips_content` on the parent"
                        .to_owned(),
                ),
            ));
        }
    }

    (issues, overlaps)
}
