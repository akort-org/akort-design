use crate::ir::binding::BindingField;
use crate::ir::{
    AkDesignDocument, BlendMode, LayoutMode, LintIssue, LintSeverity, NodeKind, OccurrenceId,
    ProjectSourceIndex, ResolvedView, SharedStyle, SharedStyleKind, TextStyle,
};
use crate::lint::LintScope;
use crate::lint::contrast::{ContrastByOccurrence, ContrastRule};

use super::{
    LintConfig, OverlapAnalysis, RULE_CONSISTENT_TYPOGRAPHY, RULE_MAX_NESTING_DEPTH,
    RULE_MIN_TEXT_SIZE, RULE_NO_DETACHED_OPACITY, RULE_NO_EMPTY_FRAMES, RULE_NO_HARDCODED_COLORS,
    RULE_NO_HIDDEN_LAYERS, RULE_NO_OVERLAPPING_SIBLINGS, RULE_NO_PARENT_OVERFLOW,
    RULE_NO_PLACEHOLDER_NAMES, RULE_NO_REDUNDANT_GROUPS, RULE_NO_ZERO_SIZE, RULE_TOUCH_TARGET_SIZE,
    RULE_WCAG_CONTRAST, StabilityCheck, StyleChecker, collect_color_tokens_with, compute_depths,
    detect_overlaps_scoped, find_matching_color_token, find_matching_text_style_for_node,
    hardcoded_color_text, has_binding, has_text_color_binding, has_uncovered_text,
    has_visible_effects, has_visible_fills, has_visible_strokes, is_interactive_node,
    is_placeholder_name, make_issue, run_covers_text, sibling_overlap_issues,
};

pub(crate) fn run_rules(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    config: &LintConfig,
    scope: Option<&LintScope>,
) -> (Vec<LintIssue>, OverlapAnalysis, ContrastByOccurrence) {
    let mut issues = Vec::new();
    // Where the issues of each occurrence start.
    let mut starts: Vec<(usize, &OccurrenceId)> = Vec::new();
    let mut style_values = Vec::new();
    let mut stability = StabilityCheck::new(doc, resolved);
    let color_tokens = collect_color_tokens_with(&mut stability, resolved);
    let style = StyleChecker::new_with(doc, resolved, config, &mut stability);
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
    let contrast_rule = ContrastRule::new(doc, resolved);
    let mut contrast = ContrastByOccurrence::new();

    for (at, (occ_id, inst)) in resolved.instances.iter().enumerate() {
        let node = &inst.effective_node;
        let source_id = &inst.source_node_id;
        let is_doc_root = matches!(node.kind, NodeKind::Document | NodeKind::Canvas);
        if is_doc_root {
            continue;
        }
        starts.push((issues.len(), occ_id));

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

        // A token may show what is stored hidden, so this rule looks at the drawn values itself.
        if config.is_rule_enabled(RULE_WCAG_CONTRAST) {
            let own = contrast_rule.check(occ_id, inst, source_index);
            if !own.is_empty() {
                issues.extend(own.iter().cloned());
                contrast.insert(occ_id.clone(), own);
            }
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

        let values = style.check(inst, layout_box).into_iter();
        let values = values.filter(|value| {
            scope.is_none_or(|scope| scope.covers(occ_id, value.node_id().as_str()))
        });
        style_values.extend(values.map(|value| (at, value)));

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
                    && let Some(token) = find_matching_color_token(
                        *color,
                        &color_tokens,
                        config.color_match_tolerance,
                    )
                {
                    let (message, hint) = hardcoded_color_text(
                        &node.name,
                        &format!("fill[{idx}]"),
                        &format!("`fills[{idx}]`"),
                        *color,
                        token,
                    );
                    issues.push(make_issue(
                        RULE_NO_HARDCODED_COLORS,
                        config.effective_severity(LintSeverity::Warning),
                        Some(source_id),
                        doc,
                        source_index,
                        message,
                        Some(hint),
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
                    && let Some(token) = find_matching_color_token(
                        *color,
                        &color_tokens,
                        config.color_match_tolerance,
                    )
                {
                    let (message, hint) = hardcoded_color_text(
                        &node.name,
                        &format!("stroke[{idx}]"),
                        &format!("`strokes[{idx}]`"),
                        *color,
                        token,
                    );
                    issues.push(make_issue(
                        RULE_NO_HARDCODED_COLORS,
                        config.effective_severity(LintSeverity::Warning),
                        Some(source_id),
                        doc,
                        source_index,
                        message,
                        Some(hint),
                    ));
                }
            }
            if let Some(text) = &node.text
                && text.default_style.color_token.is_none()
                && !has_text_color_binding(node)
                && let Some(color) = text.default_style.color
                && let Some(token) =
                    find_matching_color_token(color, &color_tokens, config.color_match_tolerance)
            {
                let (message, hint) =
                    hardcoded_color_text(&node.name, "text", "text color", color, token);
                issues.push(make_issue(
                    RULE_NO_HARDCODED_COLORS,
                    config.effective_severity(LintSeverity::Warning),
                    Some(source_id),
                    doc,
                    source_index,
                    message,
                    Some(hint),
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
                && let Some(matched) = find_matching_text_style_for_node(
                    doc,
                    resolved,
                    node,
                    text,
                    &text_styles,
                    &mut stability,
                )
            {
                let hint = match matched.skip_reason {
                    None => format!("Bind `style_refs.text` to `{}`", matched.key),
                    Some(reason) => format!(
                        "`--fix` leaves this text style unbound: {reason}; bind `style_refs.text` to `{}` by hand if it should apply",
                        matched.key
                    ),
                };
                issues.push(make_issue(
                    RULE_CONSISTENT_TYPOGRAPHY,
                    config.effective_severity(LintSeverity::Warning),
                    Some(source_id),
                    doc,
                    source_index,
                    format!(
                        "Text node `{}` matches shared text style `{}` (`{}`) without referencing it",
                        node.name, matched.shared.name, matched.key
                    ),
                    Some(hint),
                ));
            }
        }
    }

    if let Some(scope) = scope {
        keep_in_scope(&mut issues, &starts, scope);
    }
    for finding in style.findings(style_values) {
        let issue = make_issue(
            finding.rule,
            config.effective_severity(LintSeverity::Warning),
            Some(&finding.node_id),
            doc,
            source_index,
            finding.message,
            Some(finding.hint),
        );
        issues.extend(std::iter::repeat_n(issue, finding.occurrences));
    }

    let check_overlaps = config.is_rule_enabled(RULE_NO_OVERLAPPING_SIBLINGS);
    let check_overflow = config.is_rule_enabled(RULE_NO_PARENT_OVERFLOW);
    let overlaps = if check_overlaps || check_overflow {
        detect_overlaps_scoped(doc, resolved, config, scope.map(|scope| &scope.occurrences))
    } else {
        OverlapAnalysis::default()
    };

    if check_overlaps {
        issues.extend(sibling_overlap_issues(
            doc,
            resolved,
            source_index,
            config,
            &overlaps,
        ));
    }
    for report in &overlaps.reports {
        if report.kind == "parent-overflow" && check_overflow {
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

    (issues, overlaps, contrast)
}

/// Drops the issues of occurrences outside `scope`; `starts` gives the first issue of each occurrence.
fn keep_in_scope(
    issues: &mut Vec<LintIssue>,
    starts: &[(usize, &OccurrenceId)],
    scope: &LintScope,
) {
    let mut starts = starts.iter().peekable();
    let mut current = None;
    let mut at = 0usize;
    issues.retain(|issue| {
        while let Some((_, occ)) = starts.next_if(|(start, _)| *start <= at) {
            current = Some(*occ);
        }
        at += 1;
        let node = issue.node_id.as_deref();
        current
            .zip(node)
            .is_some_and(|(occ, node)| scope.covers(occ, node))
    });
}
