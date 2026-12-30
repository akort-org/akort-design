use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{ModuleKind, NodeId, NodeKind, PageMeta, PaintKind, ParsedModule};
use crate::limits::DesignLimits;
use crate::linker::manifest::LoadedManifest;
use crate::source_path::is_source_path;

use super::{FsLimitMode, LoadedModule};

pub fn validate_rel_module_path(path: &str) -> DesignResult<String> {
    if path.is_empty() {
        return Err(DesignError::Link(
            "module path must not be empty".to_owned(),
        ));
    }
    if path.contains('\0') {
        return Err(DesignError::Link(format!(
            "module path `{path}` contains a NUL byte"
        )));
    }
    if path.starts_with('/') || path.starts_with('\\') {
        return Err(DesignError::Link(format!(
            "module path `{path}` must be root-anchored relative, not absolute"
        )));
    }
    if path.contains('\\') {
        return Err(DesignError::Link(format!(
            "module path `{path}` must use `/` separators"
        )));
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(DesignError::Link(format!(
            "module path `{path}` must not contain a drive prefix"
        )));
    }
    for segment in path.split('/') {
        if segment.is_empty() {
            return Err(DesignError::Link(format!(
                "module path `{path}` contains an empty path segment"
            )));
        }
        if segment == "." || segment == ".." {
            return Err(DesignError::Link(format!(
                "module path `{path}` must be normalized without `.` or `..` segments"
            )));
        }
    }
    Ok(path.to_owned())
}

pub(crate) fn is_synthetic_default_page(parsed: &ParsedModule, page: &PageMeta) -> bool {
    page.id.as_str() == "page.default"
        && page.name == "Page 1"
        && page.background.is_none()
        && page.background_token.is_none()
        && !parsed.spans.contains_key(&page.id)
}

pub(super) fn validate_akdesign_module_path(path: &str) -> DesignResult<String> {
    let normalized = validate_rel_module_path(path)?;
    if !is_source_path(&normalized) {
        return Err(DesignError::Link(format!(
            "module path `{normalized}` must end with `.akd` (or `.akdesign`)"
        )));
    }
    Ok(normalized)
}

pub fn classify_module_path(rel_path: &str, is_single_file: bool) -> DesignResult<ModuleKind> {
    let normalized = validate_rel_module_path(rel_path)?;
    if is_single_file {
        return Ok(ModuleKind::SingleFile);
    }
    if normalized.starts_with("tokens/") {
        Ok(ModuleKind::Token)
    } else if normalized.starts_with("themes/") {
        Ok(ModuleKind::Theme)
    } else if normalized.starts_with("components/") {
        Ok(ModuleKind::Component)
    } else if normalized.starts_with("screens/") {
        Ok(ModuleKind::Screen)
    } else if normalized.starts_with("pages/") {
        Ok(ModuleKind::Page)
    } else {
        Err(DesignError::Link(format!(
            "module path `{normalized}` must reside under `tokens/`, `themes/`, `components/`, `screens/`, or `pages/`"
        )))
    }
}

pub fn validate_folder_dag_edge(
    from_kind: ModuleKind,
    to_kind: ModuleKind,
    from_path: &str,
    to_path: &str,
) -> DesignResult<()> {
    let allowed = match from_kind {
        ModuleKind::Token | ModuleKind::Theme => matches!(to_kind, ModuleKind::Token),
        ModuleKind::Component => matches!(to_kind, ModuleKind::Token | ModuleKind::Component),
        ModuleKind::Screen => matches!(to_kind, ModuleKind::Token | ModuleKind::Component),
        ModuleKind::Page => matches!(
            to_kind,
            ModuleKind::Token | ModuleKind::Component | ModuleKind::Screen | ModuleKind::Page
        ),
        ModuleKind::SingleFile => true,
    };
    if !allowed {
        return Err(DesignError::Link(format!(
            "forbidden import edge `{from_path}` ({from_kind:?}) -> `{to_path}` ({to_kind:?})"
        )));
    }
    Ok(())
}

pub fn validate_module_contents(
    module: &LoadedModule,
    manifest: &LoadedManifest,
) -> DesignResult<()> {
    let doc = &module.parsed.document;
    match module.kind {
        ModuleKind::Token | ModuleKind::Theme => {
            if !doc.nodes.is_empty() || !doc.pages.is_empty() || !doc.code_connect.is_empty() {
                return Err(DesignError::Link(format!(
                    "token/theme module `{}` may contain only collections and styles",
                    module.rel_path
                )));
            }
        }
        ModuleKind::Component => {
            if !doc.collections.is_empty() || !doc.styles.is_empty() {
                return Err(DesignError::Link(format!(
                    "component module `{}` must not declare token collections or shared styles",
                    module.rel_path
                )));
            }
            if doc
                .pages
                .iter()
                .any(|p| !is_synthetic_default_page(&module.parsed, p))
            {
                return Err(DesignError::Link(format!(
                    "component module `{}` must not declare explicit pages",
                    module.rel_path
                )));
            }
            let referenced = collect_referenced_children(&module.parsed);
            for node in doc.nodes.values() {
                if node.is_artboard {
                    return Err(DesignError::Link(format!(
                        "component module `{}` must not contain artboard `{}`",
                        module.rel_path, node.id
                    )));
                }
                if node.parent.is_none()
                    && !referenced.contains(&node.id)
                    && !matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet)
                {
                    return Err(DesignError::Link(format!(
                        "component module `{}` top-level root `{}` must be Component or ComponentSet, found {:?}",
                        module.rel_path, node.id, node.kind
                    )));
                }
            }
        }
        ModuleKind::Screen => {
            if !doc.collections.is_empty() || !doc.styles.is_empty() {
                return Err(DesignError::Link(format!(
                    "screen module `{}` must not declare token collections or shared styles",
                    module.rel_path
                )));
            }
            let referenced = collect_referenced_children(&module.parsed);
            let mut artboard_count = 0_usize;
            for node in doc.nodes.values() {
                if node.is_artboard {
                    artboard_count = artboard_count.saturating_add(1);
                }
                if node.parent.is_none() && !referenced.contains(&node.id) {
                    if matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet) {
                        return Err(DesignError::Link(format!(
                            "screen module `{}` must not declare top-level component `{}`",
                            module.rel_path, node.id
                        )));
                    }
                    if !node.is_artboard || node.kind != NodeKind::Frame {
                        return Err(DesignError::Link(format!(
                            "screen module `{}` top-level root `{}` must be an artboard frame",
                            module.rel_path, node.id
                        )));
                    }
                }
            }
            if artboard_count > manifest.max_artboards_per_screen {
                return Err(DesignError::Link(format!(
                    "screen module `{}` declares {artboard_count} artboards, exceeding max_artboards_per_screen ({})",
                    module.rel_path, manifest.max_artboards_per_screen
                )));
            }
            if manifest.require_tokens {
                validate_screen_token_usage(module)?;
            }
        }
        ModuleKind::Page | ModuleKind::SingleFile => {}
    }
    Ok(())
}

fn collect_referenced_children(parsed: &ParsedModule) -> BTreeSet<NodeId> {
    let mut referenced = BTreeSet::new();
    for node in parsed.document.nodes.values() {
        for child_id in &node.children {
            referenced.insert(child_id.clone());
        }
    }
    for decls in parsed.slots.values() {
        for decl in decls {
            for child_id in &decl.default_children {
                referenced.insert(child_id.clone());
            }
        }
    }
    for fills in parsed.slot_fills.values() {
        for fill in fills {
            for child_id in &fill.children {
                referenced.insert(child_id.clone());
            }
        }
    }
    referenced
}

fn validate_screen_token_usage(module: &LoadedModule) -> DesignResult<()> {
    for node in module.parsed.document.nodes.values() {
        let has_fill_binding = node.style_refs.contains_key("fill")
            || node.variable_bindings.fields.keys().any(|key| {
                key == "fill"
                    || key == "fills"
                    || key.starts_with("fills[")
                    || key.starts_with("fills.")
            });
        for paint in &node.fills {
            if !paint.visible {
                continue;
            }
            if let PaintKind::Solid { token_ref, .. } = &paint.kind {
                let has_token = token_ref
                    .as_deref()
                    .is_some_and(|raw| !raw.trim().is_empty());
                if !has_token && !has_fill_binding {
                    return Err(DesignError::Link(format!(
                        "screen `{}` node `{}` has a hardcoded solid fill without a token reference (`require_tokens = true`)",
                        module.rel_path, node.id
                    )));
                }
            }
        }

        if let Some(text) = &node.text {
            let has_text_binding = node.style_refs.contains_key("text")
                || node
                    .variable_bindings
                    .fields
                    .keys()
                    .any(|key| key == "color" || key == "text.color");
            if text.default_style.color.is_some()
                && !text
                    .default_style
                    .color_token
                    .as_deref()
                    .is_some_and(|raw| !raw.trim().is_empty())
                && !has_text_binding
            {
                return Err(DesignError::Link(format!(
                    "screen `{}` node `{}` has a hardcoded text color without a token reference (`require_tokens = true`)",
                    module.rel_path, node.id
                )));
            }
            for run in &text.runs {
                if run.style.color.is_some()
                    && !run
                        .style
                        .color_token
                        .as_deref()
                        .is_some_and(|raw| !raw.trim().is_empty())
                    && !has_text_binding
                {
                    return Err(DesignError::Link(format!(
                        "screen `{}` node `{}` has a hardcoded text run color without a token reference (`require_tokens = true`)",
                        module.rel_path, node.id
                    )));
                }
            }
        }
    }
    Ok(())
}

pub(super) fn discover_project_modules(
    fs: &dyn WorkspaceFs,
    limits: &DesignLimits,
    fs_limit_mode: FsLimitMode,
) -> DesignResult<Vec<String>> {
    let max_files = limits.clamped_to_hard_ceilings().max_project_files;
    let mut found: BTreeSet<String> = BTreeSet::new();
    for root_dir in ["tokens", "components", "screens", "pages"] {
        if !fs.exists(root_dir)? {
            continue;
        }
        let mut dir_queue: VecDeque<String> = VecDeque::from([root_dir.to_owned()]);
        while let Some(dir) = dir_queue.pop_front() {
            let entries = match fs_limit_mode {
                FsLimitMode::BackendDefault => fs.list_dir(&dir)?,
                FsLimitMode::Explicit => fs.list_dir_with_limit(&dir, max_files)?,
            };
            for entry in entries {
                if entry.is_dir {
                    dir_queue.push_back(entry.rel_path);
                } else if is_source_path(&entry.rel_path) {
                    found.insert(entry.rel_path);
                    if found.len() > max_files {
                        return Err(DesignError::LimitExceeded {
                            limit: "MAX_PROJECT_FILES",
                            actual: found.len() as u64,
                            max: max_files as u64,
                        });
                    }
                }
            }
        }
    }
    Ok(found.into_iter().collect())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitColor {
    Unvisited,
    Visiting,
    Visited,
}

pub(super) fn compute_topo_order(
    modules: &BTreeMap<String, LoadedModule>,
) -> DesignResult<Vec<String>> {
    let mut colors: BTreeMap<&str, VisitColor> = modules
        .keys()
        .map(|k| (k.as_str(), VisitColor::Unvisited))
        .collect();
    let mut stack: Vec<&str> = Vec::new();
    let mut topo_order: Vec<String> = Vec::with_capacity(modules.len());

    for rel_path in modules.keys() {
        if colors.get(rel_path.as_str()) == Some(&VisitColor::Unvisited) {
            dfs_topo(
                rel_path.as_str(),
                modules,
                &mut colors,
                &mut stack,
                &mut topo_order,
            )?;
        }
    }
    Ok(topo_order)
}

fn dfs_topo<'a>(
    node: &'a str,
    modules: &'a BTreeMap<String, LoadedModule>,
    colors: &mut BTreeMap<&'a str, VisitColor>,
    stack: &mut Vec<&'a str>,
    topo_order: &mut Vec<String>,
) -> DesignResult<()> {
    colors.insert(node, VisitColor::Visiting);
    stack.push(node);

    if let Some(loaded) = modules.get(node) {
        let mut deps: Vec<&str> = loaded
            .parsed
            .uses
            .iter()
            .map(|u| u.module_path.as_str())
            .collect();
        deps.sort_unstable();
        deps.dedup();

        for dep in deps {
            match colors.get(dep).copied() {
                Some(VisitColor::Visiting) => {
                    let start = stack.iter().position(|&item| item == dep).unwrap_or(0);
                    let mut cycle_nodes: Vec<&str> = stack[start..].to_vec();
                    cycle_nodes.push(dep);
                    return Err(DesignError::Link(format!(
                        "import cycle detected: {}",
                        cycle_nodes.join(" -> ")
                    )));
                }
                Some(VisitColor::Unvisited) => {
                    dfs_topo(dep, modules, colors, stack, topo_order)?;
                }
                Some(VisitColor::Visited) => {}
                None => {
                    return Err(DesignError::Link(format!(
                        "module `{node}` imports unloaded module `{dep}`"
                    )));
                }
            }
        }
    }

    stack.pop();
    colors.insert(node, VisitColor::Visited);
    topo_order.push(node.to_owned());
    Ok(())
}
