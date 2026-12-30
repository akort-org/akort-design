use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, LintSeverity, McpContentBlock, NodeId, OccurrenceId,
    ResolvedView, SplitProject, ThemeOverlay, ViewportSpec,
};
use crate::limits::DesignLimits;
use crate::lint::{LintPreset, LintReport, OverlapAnalysis};
use crate::raster::frame::{DrawnFrame, FrameHead, FrameTap};
use crate::raster::{PixelLimit, RasterOptions, Rasterizer, pixel_limit};
use crate::scene::subtree_ids;

use super::RenderRequest;

pub(super) fn validate_render_request(req: &RenderRequest) -> DesignResult<()> {
    if !req.scale.is_finite() || req.scale <= 0.0 {
        return Err(DesignError::InvalidParams(format!(
            "invalid render scale {}: expected finite number > 0",
            req.scale
        )));
    }
    if req.max_edge == Some(0) {
        return Err(DesignError::InvalidParams(
            "render `max_edge` must be > 0".to_owned(),
        ));
    }
    Ok(())
}

/// Enforces surface-edge and pixel limits on a cached frame identically to `enforce_render_limits_before_raster`.
pub(super) fn enforce_frame_surface_limits(
    head: FrameHead,
    req: &RenderRequest,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let limits = limits.clamped_to_hard_ceilings();
    if !req.scale.is_finite() || req.scale <= 0.0 {
        return Err(DesignError::InvalidParams(format!(
            "invalid raster scale {}: expected finite positive number",
            req.scale
        )));
    }
    let (px_w, px_h, _) = head.surface_size(&RasterOptions {
        scale: req.scale,
        max_edge: req.max_edge,
        ..RasterOptions::default()
    })?;
    if px_w > limits.max_render_edge || px_h > limits.max_render_edge {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_RENDER_EDGE",
            actual: u64::from(px_w.max(px_h)),
            max: u64::from(limits.max_render_edge),
        });
    }
    let of_backend = pixel_limit(req.backend);
    let limit = if limits.max_render_pixels < of_backend.max {
        PixelLimit {
            max: limits.max_render_pixels,
            ..PixelLimit::GPU
        }
    } else {
        of_backend
    };
    limit.check([px_w, px_h])?;
    Ok(())
}

pub(crate) fn resolve_target_node_id(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    raw_id: &str,
) -> DesignResult<NodeId> {
    let direct = NodeId::new(raw_id);
    if doc.nodes.contains_key(&direct) || doc.pages.iter().any(|p| p.id == direct) {
        return Ok(direct);
    }
    if let Some((id, _)) = doc.nodes.iter().find(|(_, node)| {
        node.source_id
            .as_ref()
            .is_some_and(|sid| sid.as_str() == raw_id)
    }) {
        return Ok(id.clone());
    }
    let occ = OccurrenceId::new(raw_id);
    if resolved.instances.contains_key(&occ) || resolved.layout.contains_key(&occ) {
        return Ok(NodeId::new(raw_id));
    }
    Err(DesignError::NotFound(format!("node `{raw_id}` not found")))
}

pub(super) fn resolve_metadata_root_id(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    raw_id: &str,
) -> DesignResult<NodeId> {
    let direct = NodeId::new(raw_id);
    if doc.nodes.contains_key(&direct) || doc.pages.iter().any(|p| p.id == direct) {
        return Ok(direct);
    }
    if let Some((id, _)) = doc.nodes.iter().find(|(_, node)| {
        node.source_id
            .as_ref()
            .is_some_and(|sid| sid.as_str() == raw_id)
    }) {
        return Ok(id.clone());
    }
    let occ = OccurrenceId::new(raw_id);
    if let Some(inst) = resolved.instances.get(&occ) {
        return Ok(inst.source_node_id.clone());
    }
    Err(DesignError::NotFound(format!(
        "root node or page `{raw_id}` not found"
    )))
}

pub(super) fn resolve_split_project_node_id(project: &SplitProject, raw_id: &str) -> NodeId {
    let direct = NodeId::new(raw_id);
    for module in project.modules.values() {
        if module.document.nodes.contains_key(&direct) {
            return direct;
        }
    }
    for module in project.modules.values() {
        if let Some((id, _)) = module.document.nodes.iter().find(|(_, node)| {
            node.source_id
                .as_ref()
                .is_some_and(|sid| sid.as_str() == raw_id)
        }) {
            return id.clone();
        }
    }
    direct
}

pub(super) fn draw_target_from_rasterizer(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    rasterizer: &Rasterizer<'_>,
    node_id: Option<&str>,
    opts: &RasterOptions,
    tap: Option<&mut dyn FrameTap>,
) -> DesignResult<DrawnFrame> {
    if let Some(raw) = node_id {
        let target_id = resolve_target_node_id(doc, resolved, raw)?;
        rasterizer.draw(&target_id, opts, tap)
    } else {
        let first_page = doc.pages.first().ok_or_else(|| {
            DesignError::NotFound("document contains no pages to render".to_owned())
        })?;
        rasterizer.draw(&first_page.id, opts, tap)
    }
}

pub(super) fn format_capability_diagnostics(diagnostics: &[CapabilityDiagnostic]) -> Vec<String> {
    diagnostics
        .iter()
        .map(CapabilityDiagnostic::to_line)
        .collect()
}

pub(super) fn parse_lint_preset(raw: &str) -> DesignResult<LintPreset> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "all" => Ok(LintPreset::All),
        "recommended" => Ok(LintPreset::Recommended),
        "strict" => Ok(LintPreset::Strict),
        "accessibility" | "a11y" => Ok(LintPreset::Accessibility),
        _ => Err(DesignError::InvalidParams(format!(
            "invalid lint preset `{raw}` (expected: all, recommended, strict, accessibility)"
        ))),
    }
}

pub(super) fn parse_viewport_size_str(raw: &str) -> DesignResult<ViewportSpec> {
    let trimmed = raw.trim();
    let (w_str, h_str) = trimmed.split_once(['x', 'X']).ok_or_else(|| {
        DesignError::InvalidParams(format!("invalid size `{raw}`: expected `WxH`"))
    })?;
    let width = w_str.parse::<u32>().map_err(|_| {
        DesignError::InvalidParams(format!("invalid width in size `{raw}`: expected `WxH`"))
    })?;
    let height = h_str.parse::<u32>().map_err(|_| {
        DesignError::InvalidParams(format!("invalid height in size `{raw}`: expected `WxH`"))
    })?;
    if width == 0 || height == 0 {
        return Err(DesignError::InvalidParams(format!(
            "size `{raw}` must have positive width and height"
        )));
    }
    Ok(ViewportSpec {
        name: None,
        width,
        height,
        scale: 1.0,
    })
}

pub(super) fn parse_mode_string_for_doc(
    doc: &AkDesignDocument,
    raw: &str,
) -> DesignResult<BTreeMap<String, String>> {
    let mut active_modes = BTreeMap::new();
    for segment in raw.split(',') {
        let entry = segment.trim();
        if entry.is_empty() {
            return Err(DesignError::InvalidParams(format!(
                "invalid mode `{raw}`: expected `Collection=mode` or bare mode name"
            )));
        }
        if let Some((col, mode_val)) = entry.split_once('=') {
            let col = col.trim();
            let mode_val = mode_val.trim();
            if col.is_empty() || mode_val.is_empty() || mode_val.contains('=') {
                return Err(DesignError::InvalidParams(format!(
                    "invalid mode entry `{entry}`: expected `Collection=mode`"
                )));
            }
            active_modes.insert(col.to_owned(), mode_val.to_owned());
        } else {
            let col_key = doc
                .collections
                .iter()
                .find(|(_, col)| {
                    col.default_mode == entry
                        || col.modes.iter().any(|m| m.id == entry || m.name == entry)
                })
                .or_else(|| doc.collections.iter().next())
                .map(|(k, _)| k.clone())
                .ok_or_else(|| {
                    DesignError::Validation(format!(
                        "mode `{entry}` requested but document defines no variable collections"
                    ))
                })?;
            active_modes.insert(col_key, entry.to_owned());
        }
    }
    Ok(active_modes)
}

pub(super) fn build_parity_overlay(
    doc: &AkDesignDocument,
    mode: Option<&str>,
    theme: Option<&str>,
) -> DesignResult<Option<ThemeOverlay>> {
    let mode_clean = mode.map(str::trim).filter(|s| !s.is_empty());
    let theme_clean = theme.map(str::trim).filter(|s| !s.is_empty());
    if mode_clean.is_none() && theme_clean.is_none() {
        return Ok(None);
    }
    let active_modes = match mode_clean {
        Some(raw) => parse_mode_string_for_doc(doc, raw)?,
        None => BTreeMap::new(),
    };
    Ok(Some(ThemeOverlay {
        active_modes,
        token_overrides: BTreeMap::new(),
        theme_file: theme_clean.map(str::to_owned),
    }))
}

pub(super) fn collect_subtree_filter_keys(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    raw_id: &str,
) -> DesignResult<BTreeSet<String>> {
    let target_id = resolve_target_node_id(doc, resolved, raw_id)?;
    let mut keys = BTreeSet::new();
    keys.insert(raw_id.to_owned());
    keys.insert(target_id.0.clone());

    let mut node_ids = BTreeSet::new();
    if let Some(page) = doc.pages.iter().find(|p| p.id == target_id) {
        for root_child in &page.root_children {
            if doc.nodes.contains_key(root_child) {
                for nid in subtree_ids(doc, root_child)? {
                    node_ids.insert(nid);
                }
            }
        }
    } else if doc.nodes.contains_key(&target_id) {
        for nid in subtree_ids(doc, &target_id)? {
            node_ids.insert(nid);
        }
    }

    for nid in &node_ids {
        keys.insert(nid.0.clone());
        if let Some(node) = doc.nodes.get(nid)
            && let Some(sid) = &node.source_id
        {
            keys.insert(sid.as_str().to_owned());
        }
    }

    let prefix = format!("{raw_id}/");
    for (occ_id, inst) in &resolved.instances {
        if node_ids.contains(&inst.source_node_id)
            || occ_id.as_str() == raw_id
            || occ_id.as_str().starts_with(&prefix)
        {
            keys.insert(occ_id.as_str().to_owned());
            keys.insert(inst.source_node_id.0.clone());
            // Findings on what an instance inherits name the component that states it.
            keys.extend(inst.component_id.iter().map(|id| id.0.clone()));
            if let Some(sid) = &inst.effective_node.source_id {
                keys.insert(sid.as_str().to_owned());
            }
        }
    }

    Ok(keys)
}

pub(super) fn collect_overlap_scope_occurrence_ids(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    raw_id: &str,
) -> DesignResult<BTreeSet<String>> {
    let mut children_by_parent: BTreeMap<&OccurrenceId, Vec<&OccurrenceId>> = BTreeMap::new();
    for (occ_id, inst) in &resolved.instances {
        if let Some(parent) = inst.parent.as_ref() {
            children_by_parent.entry(parent).or_default().push(occ_id);
        }
    }

    let mut root_occs: Vec<OccurrenceId> = Vec::new();
    let direct_occ = OccurrenceId::new(raw_id);
    if resolved.instances.contains_key(&direct_occ) {
        root_occs.push(direct_occ);
    } else if let Some(page) = doc.pages.iter().find(|p| p.id.as_str() == raw_id) {
        let mut seen = BTreeSet::new();
        for child in &page.root_children {
            let occ = OccurrenceId::new(child.as_str());
            if resolved.instances.contains_key(&occ) && seen.insert(occ.clone()) {
                root_occs.push(occ);
            }
        }
        for (occ_id, inst) in &resolved.instances {
            if inst
                .parent
                .as_ref()
                .is_some_and(|pid| pid.as_str() == raw_id)
                && seen.insert(occ_id.clone())
            {
                root_occs.push(occ_id.clone());
            }
        }
    } else if let Some((authored_id, _)) =
        doc.nodes.get_key_value(&NodeId::new(raw_id)).or_else(|| {
            doc.nodes.iter().find(|(_, node)| {
                node.source_id
                    .as_ref()
                    .is_some_and(|sid| sid.as_str() == raw_id)
            })
        })
    {
        let authored_occ = OccurrenceId::new(authored_id.as_str());
        if resolved.instances.contains_key(&authored_occ) {
            root_occs.push(authored_occ);
        } else {
            for (occ_id, inst) in &resolved.instances {
                if occ_id.as_str() == authored_id.as_str()
                    || inst
                        .effective_node
                        .source_id
                        .as_ref()
                        .is_some_and(|sid| sid.as_str() == raw_id)
                {
                    root_occs.push(occ_id.clone());
                }
            }
        }
    } else {
        for (occ_id, inst) in &resolved.instances {
            if inst
                .effective_node
                .source_id
                .as_ref()
                .is_some_and(|sid| sid.as_str() == raw_id)
            {
                root_occs.push(occ_id.clone());
            }
        }
    }

    if root_occs.is_empty() {
        resolve_target_node_id(doc, resolved, raw_id)?;
        return Ok(BTreeSet::new());
    }

    let mut keys = BTreeSet::new();
    let mut stack = root_occs;
    while let Some(occ) = stack.pop() {
        if !keys.insert(occ.as_str().to_owned()) {
            continue;
        }
        if let Some(children) = children_by_parent.get(&occ) {
            for child in children {
                if !keys.contains(child.as_str()) {
                    stack.push((*child).clone());
                }
            }
        }
    }

    Ok(keys)
}

pub(super) fn filter_lint_report(
    report: &mut LintReport,
    lint_keys: &BTreeSet<String>,
    overlap_keys: &BTreeSet<String>,
) {
    report.issues.retain(|issue| {
        issue
            .node_id
            .as_deref()
            .is_some_and(|nid| lint_keys.contains(nid))
    });
    // Their positions point into the unfiltered issues.
    report.overlap_groups.clear();
    filter_overlap_analysis(&mut report.overlaps, overlap_keys);

    let mut errors = 0usize;
    let mut warnings = 0usize;
    let mut infos = 0usize;
    for issue in &report.issues {
        match issue.severity {
            LintSeverity::Error => errors += 1,
            LintSeverity::Warning => warnings += 1,
            LintSeverity::Info => infos += 1,
        }
    }
    report.error_count = errors;
    report.warning_count = warnings;
    report.info_count = infos;
}

fn filter_overlap_analysis(overlaps: &mut OverlapAnalysis, keys: &BTreeSet<String>) {
    overlaps
        .reports
        .retain(|r| keys.contains(r.a.as_str()) || keys.contains(r.b.as_str()));
}

pub(super) fn encode_mcp_png_block(
    png_bytes: &[u8],
    max_resp: usize,
    hint: &str,
) -> DesignResult<McpContentBlock> {
    let b64_len = png_bytes.len().div_ceil(3).saturating_mul(4);
    if b64_len > max_resp {
        return Err(DesignError::ResponseTooLarge {
            actual: b64_len,
            max: max_resp,
            hint: hint.to_owned(),
        });
    }
    let data = base64::engine::general_purpose::STANDARD.encode(png_bytes);
    Ok(McpContentBlock::Image {
        data,
        mime_type: "image/png".to_owned(),
    })
}
