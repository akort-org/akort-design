mod dag;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::assets::{collect_asset_references, normalize_asset_hash};
use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{
    DocumentColorProfile, ModuleKind, OverrideValue, Paint, PaintKind, ParseMode, ParsedModule,
    PreservedFigData, SharedPreservedFigData,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::linker::manifest::{
    LoadedManifest, MANIFEST_FILE, PRESERVATION_SIDECAR_PATH, load_manifest_with_size_and_expected,
    load_preservation_sidecar_with_budget_and_limits, sha256_hex, single_file_sidecar_path,
};
use crate::traits::DesignParser;

pub(crate) use dag::is_synthetic_default_page;
pub use dag::{
    classify_module_path, validate_folder_dag_edge, validate_module_contents,
    validate_rel_module_path,
};
use dag::{compute_topo_order, discover_project_modules, validate_akdesign_module_path};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FsLimitMode {
    BackendDefault,
    Explicit,
}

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
    let limits = DesignLimits::default();
    load_project_graph_impl(
        fs,
        parser,
        entrypoint,
        parse_mode,
        budget,
        &limits,
        None,
        FsLimitMode::BackendDefault,
    )
}

pub fn load_project_graph_with_limits(
    fs: &dyn WorkspaceFs,
    parser: &dyn DesignParser,
    entrypoint: &str,
    parse_mode: ParseMode,
    budget: Option<&RequestMemoryBudget>,
    limits: &DesignLimits,
    expected_manifest_sha256: Option<Option<&str>>,
) -> DesignResult<ProjectGraph> {
    load_project_graph_impl(
        fs,
        parser,
        entrypoint,
        parse_mode,
        budget,
        limits,
        expected_manifest_sha256,
        FsLimitMode::Explicit,
    )
}

#[allow(clippy::too_many_arguments)]
fn load_project_graph_impl(
    fs: &dyn WorkspaceFs,
    parser: &dyn DesignParser,
    entrypoint: &str,
    parse_mode: ParseMode,
    budget: Option<&RequestMemoryBudget>,
    limits: &DesignLimits,
    expected_manifest_sha256: Option<Option<&str>>,
    fs_limit_mode: FsLimitMode,
) -> DesignResult<ProjectGraph> {
    let limits = limits.clamped_to_hard_ceilings();
    let mut total_files: usize = 0;
    let mut total_bytes: usize = 0;

    let (manifest, manifest_bytes) =
        load_manifest_with_size_and_expected(fs, entrypoint, &limits, expected_manifest_sha256)?;
    if !manifest.is_single_file {
        record_file(&mut total_files, &mut total_bytes, manifest_bytes, &limits)?;
    }

    let (normalized_entrypoint, initial_paths) = if !manifest.is_single_file
        && (entrypoint.is_empty() || entrypoint == "." || entrypoint == MANIFEST_FILE)
    {
        let discovered = discover_project_modules(fs, &limits, fs_limit_mode)?;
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
        check_next_file_limit(total_files, &limits)?;
        let source = fs.read_to_string(&rel_path, limits.max_source_bytes)?;
        let byte_len = source.len();
        record_file(&mut total_files, &mut total_bytes, byte_len, &limits)?;
        let sha256 = sha256_hex(source.as_bytes());

        let mut parsed = parser.parse_with_limits(&source, parse_mode, &limits)?;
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
        check_next_file_limit(total_files, &limits)?;
        if let Some((preserved, digest, byte_len)) =
            load_preservation_sidecar_with_budget_and_limits(fs, &primary_sidecar, budget, &limits)?
        {
            record_file(&mut total_files, &mut total_bytes, byte_len, &limits)?;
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
        check_next_file_limit(total_files, &limits)?;
        let Some((preserved, digest, byte_len)) =
            load_preservation_sidecar_with_budget_and_limits(fs, &normalized_ref, budget, &limits)?
        else {
            return Err(DesignError::Link(format!(
                "module `{rel_path}` references missing preservation sidecar `{normalized_ref}`"
            )));
        };
        record_file(&mut total_files, &mut total_bytes, byte_len, &limits)?;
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
        let asset_index = index_assets_directory(fs, &limits, fs_limit_mode)?;
        for asset_ref in asset_refs {
            let resolved_paths =
                resolve_asset_paths(fs, &asset_ref, &asset_index, preservation.as_deref())?;
            for asset_path in resolved_paths {
                if asset_digests.contains_key(&asset_path) {
                    continue;
                }
                check_next_file_limit(total_files, &limits)?;
                let digest = match fs_limit_mode {
                    FsLimitMode::BackendDefault => fs.stat_digest(&asset_path)?,
                    FsLimitMode::Explicit => {
                        fs.stat_digest_with_limit(&asset_path, limits.max_project_total_bytes)?
                    }
                };
                let asset_len = usize::try_from(digest.len).unwrap_or(usize::MAX);
                record_file(&mut total_files, &mut total_bytes, asset_len, &limits)?;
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

fn check_next_file_limit(total_files: usize, limits: &DesignLimits) -> DesignResult<()> {
    if total_files >= limits.max_project_files {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            actual: (total_files + 1) as u64,
            max: limits.max_project_files as u64,
        });
    }
    Ok(())
}

fn record_file(
    total_files: &mut usize,
    total_bytes: &mut usize,
    byte_len: usize,
    limits: &DesignLimits,
) -> DesignResult<()> {
    check_next_file_limit(*total_files, limits)?;
    let next_bytes = total_bytes.saturating_add(byte_len);
    if next_bytes > limits.max_project_total_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_TOTAL_BYTES",
            actual: next_bytes as u64,
            max: limits.max_project_total_bytes as u64,
        });
    }
    *total_files = total_files.saturating_add(1);
    *total_bytes = next_bytes;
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

fn index_assets_directory(
    fs: &dyn WorkspaceFs,
    limits: &DesignLimits,
    fs_limit_mode: FsLimitMode,
) -> DesignResult<AssetIndex> {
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
        let entries = match fs_limit_mode {
            FsLimitMode::BackendDefault => fs.list_dir(&dir)?,
            FsLimitMode::Explicit => fs.list_dir_with_limit(&dir, limits.max_project_files)?,
        };
        for entry in entries {
            if entry.is_dir {
                queue.push_back(entry.rel_path);
            } else {
                let file_name = entry.rel_path.rsplit('/').next().unwrap_or(&entry.rel_path);
                let stem = file_name.rsplit_once('.').map_or(file_name, |(p, _)| p);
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
    for paths in by_exact_stem
        .values_mut()
        .chain(by_normalized_hash.values_mut())
    {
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
    let stripped = asset_ref.strip_prefix("assets/").unwrap_or(asset_ref);
    let stem = strip_supported_asset_extension(stripped);
    map.get(asset_ref)
        .or_else(|| map.get(stripped))
        .or_else(|| map.get(stem))
        .or_else(|| map.get(&stripped.to_ascii_lowercase()))
        .or_else(|| map.get(&stem.to_ascii_lowercase()))
        .map(String::as_str)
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
