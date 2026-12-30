mod content;
mod document;
mod variant_names;

use std::collections::{BTreeMap, BTreeSet};

use crate::assets::store::{
    collect_asset_references, inspect_asset_inventory, load_referenced_from_fs_with_diagnostics,
};
use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{
    AkDesignDocument, LintIssue, LintSeverity, ModuleKind, NodeKind, SOURCE_ID_PATTERN,
    is_valid_source_id, split_scoped_id,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::source_path::strip_source_ext;
use crate::traits::AssetLookup;

pub use document::{check_document, validate_document};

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
    let Some(stem) = strip_source_ext(filename) else {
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
            "invalid filename `{filename}` in `{rel_path}`: expected kebab-case `.akd` or `.akdesign` (`^[a-z][a-z0-9-]*\\.akd(esign)?$`)"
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

pub(super) fn validate_strict_naming_issues(doc: &AkDesignDocument) -> Vec<LintIssue> {
    let mut issues = Vec::new();
    let variants = variant_names::variant_ids(doc);
    for (node_id, node) in &doc.nodes {
        let id_str = node_id.as_str();
        let record_id_str = node.id.as_str();
        let genuine_scope =
            split_scoped_id(id_str).filter(|(_, scope_path)| match doc.provenance.as_ref() {
                Some(prov) => prov
                    .node_sources
                    .get(node_id)
                    .is_some_and(|span| span.file == *scope_path),
                None => true,
            });
        let check_id = genuine_scope
            .as_ref()
            .map_or(id_str, |(local, _)| local.as_ref());
        if !is_valid_source_id(check_id) {
            issues.push(LintIssue {
                rule: "strict-node-id".to_owned(),
                severity: LintSeverity::Error,
                node_id: Some(id_str.to_owned()),
                file: None,
                line: None,
                message: format!("node id `{id_str}` must be dot-kebab-case `{SOURCE_ID_PATTERN}`"),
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
                    fix_hint: Some(format!("assign `source_id = \"{check_id}\"`")),
                });
            }
            Some(source_id) if id_str != record_id_str || source_id.as_str() != check_id => {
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
        if variants.contains(node_id) && variant_names::has_pair_syntax(&node.name) {
            issues.extend(variant_names::variant_name_issue(id_str, &node.name));
        } else if matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet)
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

    issues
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
                    "use kebab-case `.akd` filenames under the matching module directory"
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
    let clamped = limits.clamped_to_hard_ceilings();
    let mut issues = validate_module_filenames(module_files, mode);
    issues.extend(validate_document(doc, mode, &clamped)?);
    issues.extend(content::content_issues(doc, mode));
    issues.extend(validate_project_assets_with_budget(
        fs,
        doc,
        allow_orphan_assets,
        &clamped,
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
    let clamped = limits.clamped_to_hard_ceilings();
    let budget = RequestMemoryBudget::new(clamped.max_peak_request_bytes);
    validate_project_assets_with_budget(fs, doc, allow_orphan_assets, &clamped, &budget)
}

pub fn validate_project_assets_with_budget(
    fs: &dyn WorkspaceFs,
    doc: &AkDesignDocument,
    allow_orphan_assets: bool,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<Vec<LintIssue>> {
    let clamped = limits.clamped_to_hard_ceilings();
    let effective_budget = budget.with_effective_cap(clamped.max_peak_request_bytes);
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
        load_referenced_from_fs_with_diagnostics(fs, &valid_hashes, &clamped, &effective_budget)?;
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

#[cfg(test)]
mod scoped_id_tests {
    use std::collections::BTreeMap;

    use crate::ir::{
        AkDesignDocument, NodeId, NodeKind, NodeRecord, ProjectProvenance, SourceId, SourceSpan,
        scoped_id,
    };

    use super::validate_strict_naming_issues;

    fn node(id: &NodeId, source_id: Option<&str>) -> NodeRecord {
        NodeRecord {
            id: id.clone(),
            source_id: source_id.map(|s| SourceId::new(s).expect("valid source_id")),
            kind: NodeKind::Rectangle,
            name: "Banner".to_owned(),
            ..NodeRecord::default()
        }
    }

    #[test]
    fn genuinely_scoped_ids_pass_with_matching_provenance_or_no_provenance() {
        let home_header = scoped_id("header", "screens/home.akd");
        let mut nodes = BTreeMap::new();
        nodes.insert(home_header.clone(), node(&home_header, Some("header")));

        let mut node_sources = BTreeMap::new();
        node_sources.insert(
            home_header.clone(),
            SourceSpan::file_only("screens/home.akd"),
        );
        let with_prov = AkDesignDocument {
            nodes: nodes.clone(),
            provenance: Some(ProjectProvenance {
                node_sources,
                ..ProjectProvenance::default()
            }),
            ..AkDesignDocument::default()
        };
        assert!(
            validate_strict_naming_issues(&with_prov).is_empty(),
            "unexpected issues with matching provenance"
        );

        let without_prov = AkDesignDocument {
            nodes,
            provenance: None,
            ..AkDesignDocument::default()
        };
        assert!(
            validate_strict_naming_issues(&without_prov).is_empty(),
            "unexpected issues without provenance"
        );
    }

    #[test]
    fn fake_at_id_with_mismatched_provenance_and_bad_local_fail_strict_check() {
        let fake = NodeId::new("header@other:file.akd");
        let mut nodes = BTreeMap::new();
        nodes.insert(fake.clone(), node(&fake, Some("header")));
        let mut node_sources = BTreeMap::new();
        node_sources.insert(fake.clone(), SourceSpan::file_only("screens/home.akd"));
        let doc = AkDesignDocument {
            nodes,
            provenance: Some(ProjectProvenance {
                node_sources,
                ..ProjectProvenance::default()
            }),
            ..AkDesignDocument::default()
        };
        let rules: Vec<String> = validate_strict_naming_issues(&doc)
            .into_iter()
            .map(|i| i.rule)
            .collect();
        assert!(rules.iter().any(|r| r == "strict-node-id"), "{rules:?}");
        assert!(rules.iter().any(|r| r == "source-id-mismatch"), "{rules:?}");

        let bad_local = scoped_id("Bad_Id", "screens/home.akd");
        let mut nodes = BTreeMap::new();
        nodes.insert(bad_local.clone(), node(&bad_local, None));
        let doc_bad = AkDesignDocument {
            nodes,
            provenance: None,
            ..AkDesignDocument::default()
        };
        let rules: Vec<String> = validate_strict_naming_issues(&doc_bad)
            .into_iter()
            .map(|i| i.rule)
            .collect();
        assert!(rules.iter().any(|r| r == "strict-node-id"), "{rules:?}");
        assert!(rules.iter().any(|r| r == "missing-source-id"), "{rules:?}");

        let bare = NodeId::new("good-box");
        let mut nodes = BTreeMap::new();
        nodes.insert(bare.clone(), node(&bare, Some("other-box")));
        let doc_bare = AkDesignDocument {
            nodes,
            provenance: None,
            ..AkDesignDocument::default()
        };
        let rules: Vec<String> = validate_strict_naming_issues(&doc_bare)
            .into_iter()
            .map(|i| i.rule)
            .collect();
        assert!(rules.iter().any(|r| r == "source-id-mismatch"), "{rules:?}");
        assert!(!rules.iter().any(|r| r == "strict-node-id"), "{rules:?}");
    }
}
