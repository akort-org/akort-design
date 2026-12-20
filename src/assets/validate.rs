use std::collections::{BTreeMap, BTreeSet};

use crate::assets::store::{
    collect_asset_references, inspect_asset_inventory, load_referenced_from_fs_with_diagnostics,
};
use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{
    AkDesignDocument, AutoLayout, ColorRgba, Effect, EffectKind, GridTrack, LetterSpacing,
    LineHeight, LintIssue, LintSeverity, ModuleKind, NodeId, NodeKind, OverrideValue, Paint,
    PaintKind, Stroke, TextData, TextStyle, Transform2D, VariableValue, is_valid_source_id,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::traits::AssetLookup;

const PLACEHOLDER_PREFIXES: &[&str] = &[
    "Frame",
    "Rectangle",
    "Ellipse",
    "Line",
    "Polygon",
    "Star",
    "Vector",
    "Group",
    "Text",
    "Section",
    "Component",
    "Instance",
    "Artboard",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationMode {
    StrictAuthoring,
    LosslessImport,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AssetValidationResult {
    pub issues: Vec<LintIssue>,
}

impl AssetValidationResult {
    pub fn has_errors(&self) -> bool {
        self.issues
            .iter()
            .any(|issue| issue.severity == LintSeverity::Error)
    }

    pub fn error_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|issue| issue.severity == LintSeverity::Error)
            .count()
    }

    pub fn warning_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|issue| issue.severity == LintSeverity::Warning)
            .count()
    }

    pub fn into_result(self) -> DesignResult<()> {
        let errors: Vec<String> = self
            .issues
            .into_iter()
            .filter(|issue| issue.severity == LintSeverity::Error)
            .map(|issue| issue.message)
            .collect();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(DesignError::Validation(errors.join("; ")))
        }
    }
}

pub fn is_valid_kebab_filename(filename: &str) -> bool {
    let Some(stem) = filename.strip_suffix(".akdesign") else {
        return false;
    };
    is_valid_kebab_segment(stem)
}

pub fn is_valid_pascal_case(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_uppercase() {
        return false;
    }
    bytes[1..].iter().all(u8::is_ascii_alphanumeric)
}

pub fn is_placeholder_name(name: &str) -> bool {
    for prefix in PLACEHOLDER_PREFIXES {
        if let Some(rest) = name.strip_prefix(prefix) {
            let trimmed = rest.trim_start_matches(char::is_whitespace);
            if trimmed.len() < rest.len()
                && !trimmed.is_empty()
                && trimmed.bytes().all(|b| b.is_ascii_digit())
            {
                return true;
            }
        }
    }
    false
}

pub fn validate_filename(rel_path: &str, kind: ModuleKind) -> DesignResult<()> {
    if rel_path.is_empty() || rel_path.contains('\0') {
        return Err(DesignError::Validation(format!(
            "invalid module path `{rel_path}`"
        )));
    }
    if rel_path.starts_with('/') || rel_path.starts_with('\\') || rel_path.contains('\\') {
        return Err(DesignError::Validation(format!(
            "module path `{rel_path}` must be a forward-slash relative path"
        )));
    }
    let bytes = rel_path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(DesignError::Validation(format!(
            "module path `{rel_path}` must not contain a drive prefix"
        )));
    }

    let segments: Vec<&str> = rel_path.split('/').collect();
    if segments
        .iter()
        .any(|seg| seg.is_empty() || *seg == "." || *seg == "..")
    {
        return Err(DesignError::Validation(format!(
            "module path `{rel_path}` contains forbidden or empty segment"
        )));
    }

    let Some((&filename, dir_segments)) = segments.split_last() else {
        return Err(DesignError::Validation(format!(
            "invalid module path `{rel_path}`"
        )));
    };
    if !is_valid_kebab_filename(filename) {
        return Err(DesignError::Validation(format!(
            "invalid filename `{filename}` in `{rel_path}`: expected kebab-case `.akdesign` (`^[a-z][a-z0-9-]*\\.akdesign$`)"
        )));
    }

    let expected_dir = match kind {
        ModuleKind::Token => Some("tokens"),
        ModuleKind::Theme => Some("themes"),
        ModuleKind::Component => Some("components"),
        ModuleKind::Screen => Some("screens"),
        ModuleKind::Page => Some("pages"),
        ModuleKind::SingleFile => None,
    };

    if let Some(dir) = expected_dir {
        let Some((&first, rest)) = dir_segments.split_first() else {
            return Err(DesignError::Validation(format!(
                "module path `{rel_path}` for {kind:?} must reside under `{dir}/`"
            )));
        };
        if first != dir {
            return Err(DesignError::Validation(format!(
                "module path `{rel_path}` for {kind:?} must reside under `{dir}/`"
            )));
        }
        for mid in rest {
            if !is_valid_kebab_segment(mid) {
                return Err(DesignError::Validation(format!(
                    "invalid directory segment `{mid}` in `{rel_path}`: expected kebab-case"
                )));
            }
        }
    } else {
        for mid in dir_segments {
            if !is_valid_kebab_segment(mid) {
                return Err(DesignError::Validation(format!(
                    "invalid directory segment `{mid}` in `{rel_path}`: expected kebab-case"
                )));
            }
        }
    }

    Ok(())
}

pub fn validate_document(
    doc: &AkDesignDocument,
    mode: ValidationMode,
    limits: &DesignLimits,
) -> DesignResult<Vec<LintIssue>> {
    validate_structural_and_limits(doc, limits)?;

    if mode == ValidationMode::LosslessImport {
        return Ok(Vec::new());
    }

    let mut issues = Vec::new();
    for (node_id, node) in &doc.nodes {
        let id_str = node_id.as_str();
        let record_id_str = node.id.as_str();
        if !is_valid_source_id(id_str) {
            issues.push(LintIssue {
                rule: "strict-node-id".to_owned(),
                severity: LintSeverity::Error,
                node_id: Some(id_str.to_owned()),
                file: None,
                line: None,
                message: format!(
                    "node id `{id_str}` must be dot-kebab-case `^[a-z][a-z0-9-]*(\\.[a-z][a-z0-9-]*)*$`"
                ),
                fix_hint: Some("rename node id to semantic dot.kebab-case".to_owned()),
            });
        }
        match &node.source_id {
            None => {
                issues.push(LintIssue {
                    rule: "missing-source-id".to_owned(),
                    severity: LintSeverity::Error,
                    node_id: Some(id_str.to_owned()),
                    file: None,
                    line: None,
                    message: format!("node `{id_str}` is missing an explicit source_id"),
                    fix_hint: Some(format!("assign `source_id = \"{id_str}\"`")),
                });
            }
            Some(source_id)
                if source_id.as_str() != id_str || source_id.as_str() != record_id_str =>
            {
                issues.push(LintIssue {
                    rule: "source-id-mismatch".to_owned(),
                    severity: LintSeverity::Error,
                    node_id: Some(id_str.to_owned()),
                    file: None,
                    line: None,
                    message: format!(
                        "node `{id_str}` (record id `{record_id_str}`) has mismatched source_id `{}`",
                        source_id.as_str()
                    ),
                    fix_hint: Some("align node map key, node.id, and node.source_id".to_owned()),
                });
            }
            Some(_) => {}
        }
        if matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet)
            && !is_valid_pascal_case(&node.name)
        {
            issues.push(LintIssue {
                rule: "component-pascal-case".to_owned(),
                severity: LintSeverity::Error,
                node_id: Some(id_str.to_owned()),
                file: None,
                line: None,
                message: format!(
                    "component `{id_str}` name `{}` must be PascalCase",
                    node.name
                ),
                fix_hint: Some("rename component to `^[A-Z][A-Za-z0-9]*$`".to_owned()),
            });
        }
        if is_placeholder_name(&node.name) {
            issues.push(LintIssue {
                rule: "no-placeholder-name".to_owned(),
                severity: LintSeverity::Error,
                node_id: Some(id_str.to_owned()),
                file: None,
                line: None,
                message: format!(
                    "node `{id_str}` uses forbidden placeholder name `{}`",
                    node.name
                ),
                fix_hint: Some("replace default layer name with a semantic name".to_owned()),
            });
        }
    }

    for (col_key, collection) in &doc.collections {
        for (var_key, var_def) in &collection.variables {
            if !is_valid_source_id(var_key) {
                issues.push(LintIssue {
                    rule: "token-name-format".to_owned(),
                    severity: LintSeverity::Error,
                    node_id: None,
                    file: None,
                    line: None,
                    message: format!("variable `{col_key}.{var_key}` must be dot-kebab-case"),
                    fix_hint: Some("rename variable key to dot.kebab-case".to_owned()),
                });
            }
            if !var_def.name.is_empty()
                && var_def.name != *var_key
                && !is_valid_source_id(&var_def.name)
            {
                issues.push(LintIssue {
                    rule: "token-name-format".to_owned(),
                    severity: LintSeverity::Error,
                    node_id: None,
                    file: None,
                    line: None,
                    message: format!(
                        "variable `{col_key}.{var_key}` display name `{}` must be dot-kebab-case",
                        var_def.name
                    ),
                    fix_hint: Some("rename variable name to dot.kebab-case".to_owned()),
                });
            }
        }
    }

    for (style_key, style) in &doc.styles {
        if !is_valid_source_id(style_key) {
            issues.push(LintIssue {
                rule: "style-name-format".to_owned(),
                severity: LintSeverity::Error,
                node_id: None,
                file: None,
                line: None,
                message: format!("shared style `{style_key}` must be dot-kebab-case"),
                fix_hint: Some("rename shared style key to dot.kebab-case".to_owned()),
            });
        }
        if !style.name.is_empty() && style.name != *style_key && !is_valid_source_id(&style.name) {
            issues.push(LintIssue {
                rule: "style-name-format".to_owned(),
                severity: LintSeverity::Error,
                node_id: None,
                file: None,
                line: None,
                message: format!(
                    "shared style `{style_key}` display name `{}` must be dot-kebab-case",
                    style.name
                ),
                fix_hint: Some("rename shared style name to dot.kebab-case".to_owned()),
            });
        }
    }

    Ok(issues)
}

pub fn check_document(
    doc: &AkDesignDocument,
    mode: ValidationMode,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let issues = validate_document(doc, mode, limits)?;
    AssetValidationResult { issues }.into_result()
}

pub fn validate_module_filenames(
    module_files: &[(&str, ModuleKind)],
    mode: ValidationMode,
) -> Vec<LintIssue> {
    if mode == ValidationMode::LosslessImport {
        return Vec::new();
    }
    let mut issues = Vec::new();
    for (rel_path, kind) in module_files {
        if let Err(err) = validate_filename(rel_path, *kind) {
            issues.push(LintIssue {
                rule: "module-filename".to_owned(),
                severity: LintSeverity::Error,
                node_id: None,
                file: Some((*rel_path).to_owned()),
                line: None,
                message: err.to_string(),
                fix_hint: Some(
                    "use kebab-case `.akdesign` filenames under the matching module directory"
                        .to_owned(),
                ),
            });
        }
    }
    issues
}

pub fn validate_project_strict(
    fs: &dyn WorkspaceFs,
    doc: &AkDesignDocument,
    module_files: &[(&str, ModuleKind)],
    mode: ValidationMode,
    allow_orphan_assets: bool,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<AssetValidationResult> {
    let mut issues = validate_module_filenames(module_files, mode);
    issues.extend(validate_document(doc, mode, limits)?);
    issues.extend(validate_project_assets_with_budget(
        fs,
        doc,
        allow_orphan_assets,
        limits,
        budget,
    )?);
    Ok(AssetValidationResult { issues })
}

pub fn check_project_strict(
    fs: &dyn WorkspaceFs,
    doc: &AkDesignDocument,
    module_files: &[(&str, ModuleKind)],
    mode: ValidationMode,
    allow_orphan_assets: bool,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<()> {
    validate_project_strict(
        fs,
        doc,
        module_files,
        mode,
        allow_orphan_assets,
        limits,
        budget,
    )?
    .into_result()
}

pub fn validate_project_assets(
    fs: &dyn WorkspaceFs,
    doc: &AkDesignDocument,
    allow_orphan_assets: bool,
    limits: &DesignLimits,
) -> DesignResult<Vec<LintIssue>> {
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    validate_project_assets_with_budget(fs, doc, allow_orphan_assets, limits, &budget)
}

pub fn validate_project_assets_with_budget(
    fs: &dyn WorkspaceFs,
    doc: &AkDesignDocument,
    allow_orphan_assets: bool,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<Vec<LintIssue>> {
    let mut issues = Vec::new();
    let mut valid_refs: BTreeMap<String, Option<String>> = BTreeMap::new();

    for reference in collect_asset_references(doc) {
        if let Some(hash) = reference.normalized_hash {
            let ref_node_id = reference.node_id.map(|id| id.0);
            valid_refs
                .entry(hash)
                .and_modify(|slot| {
                    if slot.is_none() {
                        *slot = ref_node_id.clone();
                    }
                })
                .or_insert(ref_node_id);
        } else {
            issues.push(LintIssue {
                rule: "malformed-asset-reference".to_owned(),
                severity: LintSeverity::Error,
                node_id: reference.node_id.map(|id| id.0),
                file: Some(reference.raw.clone()),
                line: None,
                message: format!(
                    "malformed asset reference `{}` at `{}`: expected 64-hex SHA-256 hash or `assets/<sha256>.<ext>`",
                    reference.raw, reference.location
                ),
                fix_hint: Some(
                    "reference a valid 64-character hex SHA-256 hash or `assets/<sha256>.<ext>`"
                        .to_owned(),
                ),
            });
        }
    }

    let valid_hashes: BTreeSet<String> = valid_refs.keys().cloned().collect();
    let (store, invalid_assets) =
        load_referenced_from_fs_with_diagnostics(fs, &valid_hashes, limits, budget)?;
    let mut invalid_hashes: BTreeSet<String> = BTreeSet::new();
    for invalid in invalid_assets {
        let node_id = valid_refs.get(&invalid.sha256).cloned().flatten();
        invalid_hashes.insert(invalid.sha256.clone());
        issues.push(LintIssue {
            rule: "invalid-asset".to_owned(),
            severity: LintSeverity::Error,
            node_id,
            file: Some(invalid.rel_path),
            line: None,
            message: format!(
                "referenced asset `{}` failed verification: {}",
                invalid.sha256, invalid.message
            ),
            fix_hint: Some(
                "replace the asset with a valid PNG, JPEG, or WebP matching its SHA-256 filename"
                    .to_owned(),
            ),
        });
    }

    for (hash, node_id) in valid_refs {
        if store.get_asset(&hash).is_none() && !invalid_hashes.contains(&hash) {
            issues.push(LintIssue {
                rule: "missing-asset".to_owned(),
                severity: LintSeverity::Error,
                node_id,
                file: Some(format!("assets/{hash}")),
                line: None,
                message: format!("referenced asset `{hash}` is missing from `assets/`"),
                fix_hint: Some(
                    "add the verified image blob under `assets/<sha256>.<ext>`".to_owned(),
                ),
            });
        }
    }

    let inventory = inspect_asset_inventory(fs, doc)?;
    for entry in inventory.malformed_entries {
        let message = format!(
            "invalid entry `{}` in `assets/`: {}",
            entry.rel_path, entry.reason
        );
        issues.push(LintIssue {
            rule: "malformed-asset-filename".to_owned(),
            severity: LintSeverity::Error,
            node_id: None,
            file: Some(entry.rel_path),
            line: None,
            message,
            fix_hint: Some(
                "store only content-addressed `<sha256>.<png|jpg|jpeg|webp>` files directly in `assets/`"
                    .to_owned(),
            ),
        });
    }

    let orphan_severity = if allow_orphan_assets {
        LintSeverity::Warning
    } else {
        LintSeverity::Error
    };
    for orphan in inventory.orphans {
        issues.push(LintIssue {
            rule: "orphan-asset".to_owned(),
            severity: orphan_severity,
            node_id: None,
            file: Some(orphan.clone()),
            line: None,
            message: format!("unreferenced asset `{orphan}` found in `assets/`"),
            fix_hint: Some("remove the unused file or reference it in the document".to_owned()),
        });
    }

    Ok(issues)
}

fn is_valid_kebab_segment(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_lowercase() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn validate_structural_and_limits(
    doc: &AkDesignDocument,
    limits: &DesignLimits,
) -> DesignResult<()> {
    if doc.nodes.len() > limits.max_nodes {
        return Err(DesignError::LimitExceeded {
            limit: "max_nodes",
            actual: doc.nodes.len() as u64,
            max: limits.max_nodes as u64,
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

    if artboard_count > limits.max_artboards {
        return Err(DesignError::LimitExceeded {
            limit: "max_artboards",
            actual: artboard_count as u64,
            max: limits.max_artboards as u64,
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

    check_tree_cycles_and_depth(doc, &page_roots, &non_roots, limits.max_ast_depth)?;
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
        PaintKind::GradientLinear { stops, transform }
        | PaintKind::GradientRadial { stops, transform }
        | PaintKind::GradientAngular { stops, transform }
        | PaintKind::GradientDiamond { stops, transform } => {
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
            ..
        } => {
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
        EffectKind::Exotic { .. } => {}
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

fn check_node_floats(node_id: &NodeId, node: &crate::ir::NodeRecord) -> DesignResult<()> {
    let ctx = format!("node `{node_id}`");
    check_finite(node.opacity, &ctx)?;
    check_transform(&node.transform, &ctx)?;
    check_finite(node.width, &ctx)?;
    check_finite(node.height, &ctx)?;
    check_finite(node.rotation, &ctx)?;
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
        if let OverrideValue::Fills(paints) = &ov.value {
            for paint in paints {
                check_paint(paint, &ctx)?;
            }
        }
    }
    Ok(())
}
