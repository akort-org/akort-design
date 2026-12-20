use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::assets::{collect_asset_references, normalize_asset_hash};
use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{
    DocumentColorProfile, ModuleKind, NodeId, NodeKind, OverrideValue, PageMeta, Paint, PaintKind,
    ParseMode, ParsedModule, PreservedFigData, SharedPreservedFigData,
};
use crate::limits::{
    MAX_PROJECT_FILES, MAX_PROJECT_TOTAL_BYTES, MAX_SOURCE_BYTES, RequestMemoryBudget,
};
use crate::linker::manifest::{
    LoadedManifest, MANIFEST_FILE, PRESERVATION_SIDECAR_PATH, load_manifest_with_size,
    load_preservation_sidecar_with_budget, sha256_hex, single_file_sidecar_path,
};
use crate::traits::DesignParser;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadedModule {
    pub rel_path: String,
    pub kind: ModuleKind,
    pub sha256: String,
    pub byte_len: usize,
    pub parsed: ParsedModule,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectGraph {
    pub manifest: LoadedManifest,
    pub entrypoint: String,
    pub modules: BTreeMap<String, LoadedModule>,
    pub topo_order: Vec<String>,
    pub preservation: Option<SharedPreservedFigData>,
    pub sidecar_digests: BTreeMap<String, String>,
    pub asset_digests: BTreeMap<String, String>,
    pub total_files: usize,
    pub total_bytes: usize,
}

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
        && !parsed.spans.contains_key(&page.id)
}

fn validate_akdesign_module_path(path: &str) -> DesignResult<String> {
    let normalized = validate_rel_module_path(path)?;
    if !normalized.ends_with(".akdesign") {
        return Err(DesignError::Link(format!(
            "module path `{normalized}` must end with `.akdesign`"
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

pub fn load_project_graph(
    fs: &dyn WorkspaceFs,
    parser: &dyn DesignParser,
    entrypoint: &str,
    parse_mode: ParseMode,
) -> DesignResult<ProjectGraph> {
    load_project_graph_with_budget(fs, parser, entrypoint, parse_mode, None)
}

pub fn load_project_graph_with_budget(
    fs: &dyn WorkspaceFs,
    parser: &dyn DesignParser,
    entrypoint: &str,
    parse_mode: ParseMode,
    budget: Option<&RequestMemoryBudget>,
) -> DesignResult<ProjectGraph> {
    let mut total_files: usize = 0;
    let mut total_bytes: usize = 0;

    let (manifest, manifest_bytes) = load_manifest_with_size(fs, entrypoint)?;
    if !manifest.is_single_file {
        record_file(&mut total_files, &mut total_bytes, manifest_bytes)?;
    }

    let (normalized_entrypoint, initial_paths) = if !manifest.is_single_file
        && (entrypoint.is_empty() || entrypoint == "." || entrypoint == MANIFEST_FILE)
    {
        let discovered = discover_project_modules(fs)?;
        if discovered.is_empty() {
            return Err(DesignError::NotFound(
                "no .akdesign modules found under tokens/, components/, screens/, or pages/"
                    .to_owned(),
            ));
        }
        (MANIFEST_FILE.to_owned(), discovered)
    } else {
        let entry = validate_akdesign_module_path(entrypoint)?;
        let _ = classify_module_path(&entry, manifest.is_single_file)?;
        (entry.clone(), vec![entry])
    };

    let mut modules: BTreeMap<String, LoadedModule> = BTreeMap::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut queued: BTreeSet<String> = BTreeSet::new();

    for path in initial_paths {
        if queued.insert(path.clone()) {
            queue.push_back(path);
        }
    }

    while let Some(rel_path) = queue.pop_front() {
        let kind = classify_module_path(&rel_path, manifest.is_single_file)?;
        check_next_file_limit(total_files)?;
        let source = fs.read_to_string(&rel_path, MAX_SOURCE_BYTES)?;
        let byte_len = source.len();
        record_file(&mut total_files, &mut total_bytes, byte_len)?;
        let sha256 = sha256_hex(source.as_bytes());

        let mut parsed = parser.parse(&source, parse_mode)?;
        parsed.rel_path = rel_path.clone();
        parsed.kind = kind;
        for span in parsed.spans.values_mut() {
            if span.file.is_empty() {
                span.file = rel_path.clone();
            }
        }

        let mut seen_aliases: BTreeSet<String> = BTreeSet::new();
        for use_decl in &parsed.uses {
            if use_decl.alias.trim().is_empty() {
                return Err(DesignError::Link(format!(
                    "module `{rel_path}` has a `use` declaration with an empty alias"
                )));
            }
            if !seen_aliases.insert(use_decl.alias.clone()) {
                return Err(DesignError::Link(format!(
                    "module `{rel_path}` declares duplicate import alias `{}`",
                    use_decl.alias
                )));
            }
            let target_path = validate_akdesign_module_path(&use_decl.module_path)?;
            let target_kind = classify_module_path(&target_path, manifest.is_single_file)?;
            validate_folder_dag_edge(kind, target_kind, &rel_path, &target_path)?;
            if queued.insert(target_path.clone()) {
                queue.push_back(target_path);
            }
        }

        let loaded = LoadedModule {
            rel_path: rel_path.clone(),
            kind,
            sha256,
            byte_len,
            parsed,
        };
        validate_module_contents(&loaded, &manifest)?;
        modules.insert(rel_path, loaded);
    }

    let topo_order = compute_topo_order(&modules)?;

    let mut preservation: Option<SharedPreservedFigData> = None;
    let mut sidecar_digests: BTreeMap<String, String> = BTreeMap::new();

    let primary_sidecar = if manifest.is_single_file {
        single_file_sidecar_path(&normalized_entrypoint)
    } else {
        PRESERVATION_SIDECAR_PATH.to_owned()
    };

    if fs.exists(&primary_sidecar)? {
        check_next_file_limit(total_files)?;
        if let Some((preserved, digest, byte_len)) =
            load_preservation_sidecar_with_budget(fs, &primary_sidecar, budget)?
        {
            record_file(&mut total_files, &mut total_bytes, byte_len)?;
            sidecar_digests.insert(primary_sidecar, digest);
            preservation = Some(preserved);
        }
    }

    for rel_path in &topo_order {
        let Some(module) = modules.get(rel_path) else {
            continue;
        };
        let Some(ref_path) = &module.parsed.preservation_ref else {
            continue;
        };
        let normalized_ref = validate_rel_module_path(ref_path)?;
        if sidecar_digests.contains_key(&normalized_ref) {
            continue;
        }
        check_next_file_limit(total_files)?;
        let Some((preserved, digest, byte_len)) =
            load_preservation_sidecar_with_budget(fs, &normalized_ref, budget)?
        else {
            return Err(DesignError::Link(format!(
                "module `{rel_path}` references missing preservation sidecar `{normalized_ref}`"
            )));
        };
        record_file(&mut total_files, &mut total_bytes, byte_len)?;
        sidecar_digests.insert(normalized_ref, digest);
        match &mut preservation {
            Some(existing) => {
                let (incoming_data, incoming_guard) = preserved.into_parts();
                merge_preserved(existing, incoming_data);
                existing.extend_budget_guard(incoming_guard);
            }
            None => preservation = Some(preserved),
        }
    }

    let mut asset_digests: BTreeMap<String, String> = BTreeMap::new();
    let asset_refs = collect_referenced_assets(&modules, &topo_order)?;
    if !asset_refs.is_empty() {
        let asset_index = index_assets_directory(fs)?;
        for asset_ref in asset_refs {
            let resolved_paths =
                resolve_asset_paths(fs, &asset_ref, &asset_index, preservation.as_deref())?;
            for asset_path in resolved_paths {
                if asset_digests.contains_key(&asset_path) {
                    continue;
                }
                check_next_file_limit(total_files)?;
                let digest = fs.stat_digest(&asset_path)?;
                let asset_len = usize::try_from(digest.len).unwrap_or(usize::MAX);
                record_file(&mut total_files, &mut total_bytes, asset_len)?;
                asset_digests.insert(asset_path, digest.sha256);
            }
        }
    }

    Ok(ProjectGraph {
        manifest,
        entrypoint: normalized_entrypoint,
        modules,
        topo_order,
        preservation,
        sidecar_digests,
        asset_digests,
        total_files,
        total_bytes,
    })
}

fn check_next_file_limit(total_files: usize) -> DesignResult<()> {
    if total_files >= MAX_PROJECT_FILES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            actual: (total_files + 1) as u64,
            max: MAX_PROJECT_FILES as u64,
        });
    }
    Ok(())
}

fn record_file(
    total_files: &mut usize,
    total_bytes: &mut usize,
    byte_len: usize,
) -> DesignResult<()> {
    let next_files = total_files.saturating_add(1);
    if next_files > MAX_PROJECT_FILES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            actual: next_files as u64,
            max: MAX_PROJECT_FILES as u64,
        });
    }
    let next_bytes = total_bytes.saturating_add(byte_len);
    if next_bytes > MAX_PROJECT_TOTAL_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_TOTAL_BYTES",
            actual: next_bytes as u64,
            max: MAX_PROJECT_TOTAL_BYTES as u64,
        });
    }
    *total_files = next_files;
    *total_bytes = next_bytes;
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

fn discover_project_modules(fs: &dyn WorkspaceFs) -> DesignResult<Vec<String>> {
    let mut found: BTreeSet<String> = BTreeSet::new();
    for root_dir in ["tokens", "components", "screens", "pages"] {
        if !fs.exists(root_dir)? {
            continue;
        }
        let mut dir_queue: VecDeque<String> = VecDeque::from([root_dir.to_owned()]);
        while let Some(dir) = dir_queue.pop_front() {
            for entry in fs.list_dir(&dir)? {
                if entry.is_dir {
                    dir_queue.push_back(entry.rel_path);
                } else if entry.rel_path.ends_with(".akdesign") {
                    found.insert(entry.rel_path);
                    if found.len() > MAX_PROJECT_FILES {
                        return Err(DesignError::LimitExceeded {
                            limit: "MAX_PROJECT_FILES",
                            actual: found.len() as u64,
                            max: MAX_PROJECT_FILES as u64,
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

fn compute_topo_order(modules: &BTreeMap<String, LoadedModule>) -> DesignResult<Vec<String>> {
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

fn merge_preserved(dst: &mut PreservedFigData, src: PreservedFigData) {
    let PreservedFigData {
        schema_blob,
        container_version,
        color_profile,
        node_unmodeled_fields,
        node_field_presence,
        derived_text,
        saved_geometry,
        blobs,
        resource_guids,
        mode_order,
        plugin_data,
        shared_plugin_data,
        raw_node_changes,
        preserved_videos,
        asset_wire_to_sha256,
        source_to_wire,
        baseline_node_digests,
        baseline_collection_digests,
        baseline_variable_digests,
        baseline_style_digests,
    } = src;

    if dst.schema_blob.is_empty() && !schema_blob.is_empty() {
        dst.schema_blob = schema_blob;
    }
    if dst.container_version == 0 && container_version != 0 {
        dst.container_version = container_version;
    }
    if dst.color_profile == DocumentColorProfile::Srgb
        && color_profile != DocumentColorProfile::Srgb
    {
        dst.color_profile = color_profile;
    }
    dst.node_unmodeled_fields.extend(node_unmodeled_fields);
    dst.node_field_presence.extend(node_field_presence);
    dst.derived_text.extend(derived_text);
    dst.saved_geometry.extend(saved_geometry);
    dst.blobs.extend(blobs);
    dst.resource_guids.extend(resource_guids);
    dst.mode_order.extend(mode_order);
    dst.plugin_data.extend(plugin_data);
    dst.shared_plugin_data.extend(shared_plugin_data);
    dst.raw_node_changes.extend(raw_node_changes);
    dst.preserved_videos.extend(preserved_videos);
    dst.asset_wire_to_sha256.extend(asset_wire_to_sha256);
    dst.source_to_wire.extend(source_to_wire);
    dst.baseline_node_digests.extend(baseline_node_digests);
    dst.baseline_collection_digests
        .extend(baseline_collection_digests);
    dst.baseline_variable_digests
        .extend(baseline_variable_digests);
    dst.baseline_style_digests.extend(baseline_style_digests);
}

fn collect_referenced_assets(
    modules: &BTreeMap<String, LoadedModule>,
    topo_order: &[String],
) -> DesignResult<BTreeSet<String>> {
    let mut refs = BTreeSet::new();
    for rel_path in topo_order {
        let Some(module) = modules.get(rel_path) else {
            continue;
        };
        let doc = &module.parsed.document;
        for reference in collect_asset_references(doc) {
            record_asset_ref(&mut refs, &reference.raw, rel_path)?;
        }
        // `collect_asset_references` omits `video_hash`, which still affects project outputs.
        for node in doc.nodes.values() {
            for paint in &node.fills {
                collect_video_assets(&mut refs, paint, rel_path)?;
            }
            for stroke in &node.strokes {
                collect_video_assets(&mut refs, &stroke.paint, rel_path)?;
            }
            for ov in &node.instance_overrides {
                if let OverrideValue::Fills(paints) = &ov.value {
                    for paint in paints {
                        collect_video_assets(&mut refs, paint, rel_path)?;
                    }
                }
            }
        }
        for style in doc.styles.values() {
            for paint in &style.paints {
                collect_video_assets(&mut refs, paint, rel_path)?;
            }
        }
    }
    Ok(refs)
}

fn collect_video_assets(
    refs: &mut BTreeSet<String>,
    paint: &Paint,
    module_path: &str,
) -> DesignResult<()> {
    if let PaintKind::Video { video_hash, .. } = &paint.kind {
        record_asset_ref(refs, video_hash, module_path)?;
    }
    Ok(())
}

fn record_asset_ref(refs: &mut BTreeSet<String>, raw: &str, module_path: &str) -> DesignResult<()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.contains('\0')
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.contains('\\')
        || trimmed.split('/').any(|seg| seg == "." || seg == "..")
    {
        return Err(DesignError::Link(format!(
            "module `{module_path}` references invalid asset path `{trimmed}`"
        )));
    }
    refs.insert(trimmed.to_owned());
    Ok(())
}

const SUPPORTED_ASSET_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp"];

fn strip_supported_asset_extension(s: &str) -> &str {
    if let Some((stem, ext)) = s.rsplit_once('.')
        && SUPPORTED_ASSET_EXTENSIONS
            .iter()
            .any(|&allowed| ext.eq_ignore_ascii_case(allowed))
    {
        stem
    } else {
        s
    }
}

struct AssetIndex {
    by_exact_stem: BTreeMap<String, Vec<String>>,
    by_normalized_hash: BTreeMap<String, Vec<String>>,
}

fn index_assets_directory(fs: &dyn WorkspaceFs) -> DesignResult<AssetIndex> {
    let mut by_exact_stem: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut by_normalized_hash: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if !fs.exists("assets")? {
        return Ok(AssetIndex {
            by_exact_stem,
            by_normalized_hash,
        });
    }
    let mut queue: VecDeque<String> = VecDeque::from(["assets".to_owned()]);
    while let Some(dir) = queue.pop_front() {
        for entry in fs.list_dir(&dir)? {
            if entry.is_dir {
                queue.push_back(entry.rel_path);
            } else {
                let file_name = entry
                    .rel_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(entry.rel_path.as_str());
                let stem = file_name
                    .rsplit_once('.')
                    .map_or(file_name, |(prefix, _)| prefix);
                by_exact_stem
                    .entry(stem.to_owned())
                    .or_default()
                    .push(entry.rel_path.clone());
                if let Some(hash) = normalize_asset_hash(&entry.rel_path) {
                    by_normalized_hash
                        .entry(hash)
                        .or_default()
                        .push(entry.rel_path);
                }
            }
        }
    }
    for paths in by_exact_stem.values_mut() {
        paths.sort();
        paths.dedup();
    }
    for paths in by_normalized_hash.values_mut() {
        paths.sort();
        paths.dedup();
    }
    Ok(AssetIndex {
        by_exact_stem,
        by_normalized_hash,
    })
}

fn lookup_wire_sha256<'a>(
    asset_ref: &str,
    preservation: Option<&'a PreservedFigData>,
) -> Option<&'a str> {
    let map = &preservation?.asset_wire_to_sha256;
    if let Some(val) = map.get(asset_ref) {
        return Some(val.as_str());
    }
    let stripped = asset_ref.strip_prefix("assets/").unwrap_or(asset_ref);
    if let Some(val) = map.get(stripped) {
        return Some(val.as_str());
    }
    let stem = strip_supported_asset_extension(stripped);
    if let Some(val) = map.get(stem) {
        return Some(val.as_str());
    }
    let lower_stripped = stripped.to_ascii_lowercase();
    if let Some(val) = map.get(&lower_stripped) {
        return Some(val.as_str());
    }
    let lower_stem = stem.to_ascii_lowercase();
    if let Some(val) = map.get(&lower_stem) {
        return Some(val.as_str());
    }
    None
}

fn resolve_target_into(
    fs: &dyn WorkspaceFs,
    target: &str,
    asset_index: &AssetIndex,
    resolved: &mut BTreeSet<String>,
) -> DesignResult<()> {
    let mut found_direct = false;
    if target.contains('/') && validate_rel_module_path(target).is_ok() && fs.exists(target)? {
        resolved.insert(target.to_owned());
        found_direct = true;
    }

    let candidate = target.strip_prefix("assets/").unwrap_or(target);
    if !candidate.contains('/') {
        let under_assets = format!("assets/{candidate}");
        if under_assets != target
            && validate_rel_module_path(&under_assets).is_ok()
            && fs.exists(&under_assets)?
        {
            resolved.insert(under_assets);
            found_direct = true;
        }
        if !found_direct && let Some(matches) = asset_index.by_exact_stem.get(candidate) {
            resolved.extend(matches.iter().cloned());
        }
    }

    if let Some(hash) = normalize_asset_hash(target)
        && let Some(matches) = asset_index.by_normalized_hash.get(&hash)
    {
        resolved.extend(matches.iter().cloned());
    }
    Ok(())
}

fn resolve_asset_paths(
    fs: &dyn WorkspaceFs,
    asset_ref: &str,
    asset_index: &AssetIndex,
    preservation: Option<&PreservedFigData>,
) -> DesignResult<Vec<String>> {
    let mut resolved: BTreeSet<String> = BTreeSet::new();
    resolve_target_into(fs, asset_ref, asset_index, &mut resolved)?;
    if let Some(canonical_sha) = lookup_wire_sha256(asset_ref, preservation) {
        resolve_target_into(fs, canonical_sha, asset_index, &mut resolved)?;
    }
    Ok(resolved.into_iter().collect())
}
