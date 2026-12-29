mod dag;
mod stored_outlines;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::assets::{collect_asset_references, normalize_asset_hash};
use crate::error::{DesignError, DesignResult};
use crate::fs::{FileDigest, WorkspaceFs};
use crate::ir::{
    DocumentColorProfile, ModuleKind, OverrideValue, Paint, PaintKind, ParseMode, ParsedModule,
    PreservedFigData, SharedPreservedFigData, WireGuid,
};
use crate::kiwi::schema_table::{decode_binary_schema_with_limits, try_default_fig_schema};
use crate::kiwi::stream::{
    compose_preserved_wire_stores, transcode_and_remap_derived_text,
    transcode_and_remap_raw_wire_field,
};
use crate::limits::{DesignLimits, RequestMemoryBudget, ReservationHandle};
use crate::linker::manifest::{
    LoadedManifest, MANIFEST_FILE, PRESERVATION_SIDECAR_PATH, existing_single_file_sidecar,
    load_manifest_with_size_and_expected, load_preservation_sidecar_with_budget_and_limits,
    sha256_hex,
};
use crate::source_path::ensure_no_twin;
use crate::split_io::split_import::is_streamed_asset_path;
use crate::traits::DesignParser;

pub(crate) use dag::is_synthetic_default_page;
pub use dag::{
    classify_module_path, validate_folder_dag_edge, validate_module_contents,
    validate_rel_module_path,
};
use dag::{compute_topo_order, discover_project_modules, validate_akdesign_module_path};
use stored_outlines::{EnvelopeBlobs, settle_module};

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
                "no .akd modules found under tokens/, components/, screens/, or pages/".to_owned(),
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
        ensure_no_twin(fs, &rel_path)?;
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
    let mut envelope_blobs: BTreeMap<String, EnvelopeBlobs> = BTreeMap::new();

    let primary_sidecar = if manifest.is_single_file {
        existing_single_file_sidecar(fs, &normalized_entrypoint)?
    } else {
        PRESERVATION_SIDECAR_PATH.to_owned()
    };

    if fs.exists(&primary_sidecar)? {
        check_next_file_limit(total_files, &limits)?;
        if let Some((preserved, digest, byte_len)) =
            load_preservation_sidecar_with_budget_and_limits(fs, &primary_sidecar, budget, &limits)?
        {
            record_file(&mut total_files, &mut total_bytes, byte_len, &limits)?;
            envelope_blobs.insert(primary_sidecar.clone(), EnvelopeBlobs::of(&preserved));
            sidecar_digests.insert(primary_sidecar.clone(), digest);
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
        sidecar_digests.insert(normalized_ref.clone(), digest);
        let mut blobs = EnvelopeBlobs::of(&preserved);
        match &mut preservation {
            Some(existing) => {
                blobs.renumber(merge_preserved(existing, preserved, budget, &limits)?);
            }
            None => preservation = Some(preserved),
        }
        envelope_blobs.insert(normalized_ref, blobs);
    }

    for (rel_path, module) in &mut modules {
        let named = match &module.parsed.preservation_ref {
            Some(ref_path) => Some(validate_rel_module_path(ref_path)?),
            None if manifest.is_single_file && *rel_path == normalized_entrypoint => {
                Some(primary_sidecar.clone())
            }
            None => None,
        };
        let own = named.and_then(|path| envelope_blobs.get(&path));
        settle_module(&mut module.parsed, own)?;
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
                let digest = asset_file_digest(fs, &asset_path, &limits, fs_limit_mode)?;
                let counted_bytes = if is_streamed_asset_path(&asset_path) {
                    0
                } else {
                    usize::try_from(digest.len).unwrap_or(usize::MAX)
                };
                record_file(&mut total_files, &mut total_bytes, counted_bytes, &limits)?;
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

/// Workspace images are hashed by streaming, without the project byte limit, when the backend can stream.
fn asset_file_digest(
    fs: &dyn WorkspaceFs,
    rel_path: &str,
    limits: &DesignLimits,
    fs_limit_mode: FsLimitMode,
) -> DesignResult<FileDigest> {
    if is_streamed_asset_path(rel_path)
        && let Some(section) = fs.open_stream(rel_path)?
    {
        return section.digest();
    }
    match fs_limit_mode {
        FsLimitMode::BackendDefault => fs.stat_digest(rel_path),
        FsLimitMode::Explicit => {
            fs.stat_digest_with_limit(rel_path, limits.max_project_total_bytes)
        }
    }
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

fn extend_missing<K: Ord, V>(dst: &mut BTreeMap<K, V>, src: BTreeMap<K, V>) {
    for (k, v) in src {
        dst.entry(k).or_insert(v);
    }
}

fn extend_missing_new_wire_guids<V>(
    dst: &mut BTreeMap<WireGuid, V>,
    src: BTreeMap<WireGuid, V>,
    existing_wire_guids: &BTreeSet<WireGuid>,
) {
    for (guid, val) in src {
        if !existing_wire_guids.contains(&guid) {
            dst.entry(guid).or_insert(val);
        }
    }
}

fn resource_wire_kept(
    prefix: &str,
    key: &str,
    src_resource_guids: &BTreeMap<String, WireGuid>,
    dst_resource_guids: &BTreeMap<String, WireGuid>,
    existing_wire_guids: &BTreeSet<WireGuid>,
) -> bool {
    let rkey = format!("{prefix}{key}");
    src_resource_guids
        .get(&rkey)
        .is_some_and(|g| existing_wire_guids.contains(g))
        || dst_resource_guids
            .get(&rkey)
            .is_some_and(|g| existing_wire_guids.contains(g))
}

fn variable_wire_kept(
    composite_key: &str,
    src_resource_guids: &BTreeMap<String, WireGuid>,
    dst_resource_guids: &BTreeMap<String, WireGuid>,
    existing_wire_guids: &BTreeSet<WireGuid>,
) -> bool {
    let check = |rkey: &str| {
        src_resource_guids
            .get(rkey)
            .is_some_and(|g| existing_wire_guids.contains(g))
            || dst_resource_guids
                .get(rkey)
                .is_some_and(|g| existing_wire_guids.contains(g))
    };
    if check(&format!("variable:{composite_key}")) || check(&format!("var:{composite_key}")) {
        return true;
    }
    for (idx, _) in composite_key.match_indices('.') {
        let col = &composite_key[..idx];
        let var = &composite_key[idx + 1..];
        if check(&format!("variable:{col}:{var}")) || check(&format!("var:{col}:{var}")) {
            return true;
        }
    }
    false
}

/// Returns the new numbers of the blobs of `incoming` that could not keep theirs.
fn merge_preserved(
    dst: &mut SharedPreservedFigData,
    incoming: SharedPreservedFigData,
    budget: Option<&RequestMemoryBudget>,
    limits: &DesignLimits,
) -> DesignResult<BTreeMap<u32, u32>> {
    let mut diagnostics = dst.import_diagnostics().clone();
    diagnostics.merge(incoming.import_diagnostics().clone());
    let (mut src, incoming_guard) = incoming.into_parts();
    let local_budget;
    let eff_budget = match budget {
        Some(b) => b,
        None => {
            local_budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
            &local_budget
        }
    };
    let dst_mut: &mut PreservedFigData = dst;
    let existing_wire_guids: BTreeSet<WireGuid> =
        dst_mut.wire_store.node_slices.keys().copied().collect();
    let compose = compose_preserved_wire_stores(dst_mut, &src, eff_budget, limits)?;
    let same_schema = dst_mut.schema_blob == src.schema_blob;
    if (!same_schema || !compose.blob_index_remap.is_empty())
        && (!src.derived_text.is_empty() || !src.node_unmodeled_fields.is_empty())
    {
        let dst_owned_schema = (!dst_mut.schema_blob.is_empty())
            .then(|| decode_binary_schema_with_limits(&dst_mut.schema_blob, eff_budget, limits))
            .transpose()?;
        let dst_schema = match dst_owned_schema.as_ref() {
            Some((schema, _)) => schema,
            None => try_default_fig_schema()?,
        };
        let src_owned_schema = (!same_schema && !src.schema_blob.is_empty())
            .then(|| decode_binary_schema_with_limits(&src.schema_blob, eff_budget, limits))
            .transpose()?;
        let src_schema = if same_schema {
            dst_schema
        } else {
            match src_owned_schema.as_ref() {
                Some((schema, _)) => schema,
                None => try_default_fig_schema()?,
            }
        };
        for (guid, dt) in src.derived_text.iter_mut() {
            if existing_wire_guids.contains(guid) || dst_mut.derived_text.contains_key(guid) {
                continue;
            }
            let _ = transcode_and_remap_derived_text(
                src_schema,
                dst_schema,
                same_schema,
                dt,
                &compose.blob_index_remap,
                eff_budget,
                limits,
            )?;
        }
        for (guid, fields) in src.node_unmodeled_fields.iter_mut() {
            if existing_wire_guids.contains(guid)
                || dst_mut.node_unmodeled_fields.contains_key(guid)
            {
                continue;
            }
            for (field_name, raw_field) in fields.iter_mut() {
                let _ = transcode_and_remap_raw_wire_field(
                    src_schema,
                    dst_schema,
                    same_schema,
                    field_name,
                    raw_field,
                    &compose.blob_index_remap,
                    eff_budget,
                    limits,
                )?;
            }
        }
        drop((src_owned_schema, dst_owned_schema));
    }

    let PreservedFigData {
        schema_blob: _,
        container_version,
        color_profile,
        wire_store: _,
        node_unmodeled_fields,
        node_field_presence,
        derived_text,
        derived_symbol_text,
        saved_geometry,
        extra_blobs: _,
        resource_guids,
        mode_order,
        plugin_data,
        shared_plugin_data,
        preserved_videos,
        asset_wire_to_sha256,
        image_thumbnails,
        source_to_wire,
        baseline_node_digests,
        baseline_collection_digests,
        baseline_variable_digests,
        baseline_style_digests,
        text_level,
    } = src;

    // An envelope without records says nothing about a text.
    dst_mut.text_level = if existing_wire_guids.is_empty() {
        text_level
    } else {
        dst_mut.text_level.min(text_level)
    };

    if dst_mut.container_version == 0 && container_version != 0 {
        dst_mut.container_version = container_version;
    }
    if dst_mut.color_profile == DocumentColorProfile::Srgb
        && color_profile != DocumentColorProfile::Srgb
    {
        dst_mut.color_profile = color_profile;
    }
    extend_missing_new_wire_guids(
        &mut dst_mut.node_unmodeled_fields,
        node_unmodeled_fields,
        &existing_wire_guids,
    );
    extend_missing_new_wire_guids(
        &mut dst_mut.node_field_presence,
        node_field_presence,
        &existing_wire_guids,
    );
    extend_missing_new_wire_guids(
        &mut dst_mut.derived_text,
        derived_text,
        &existing_wire_guids,
    );
    for (key, mut sym_dt) in derived_symbol_text {
        if !compose.blob_index_remap.is_empty() {
            for glyph in &mut sym_dt.glyphs {
                if let Some(&mapped) = compose.blob_index_remap.get(&glyph.commands_blob) {
                    glyph.commands_blob = mapped;
                }
            }
        }
        dst_mut.derived_symbol_text.entry(key).or_insert(sym_dt);
    }
    extend_missing_new_wire_guids(
        &mut dst_mut.saved_geometry,
        saved_geometry,
        &existing_wire_guids,
    );
    extend_missing_new_wire_guids(&mut dst_mut.plugin_data, plugin_data, &existing_wire_guids);
    extend_missing_new_wire_guids(
        &mut dst_mut.shared_plugin_data,
        shared_plugin_data,
        &existing_wire_guids,
    );
    for (node_id, digest) in baseline_node_digests {
        let wire_kept = source_to_wire
            .get(&node_id)
            .is_some_and(|g| existing_wire_guids.contains(g))
            || dst_mut
                .source_to_wire
                .get(&node_id)
                .is_some_and(|g| existing_wire_guids.contains(g));
        if !wire_kept {
            dst_mut
                .baseline_node_digests
                .entry(node_id)
                .or_insert(digest);
        }
    }
    for (k, v) in mode_order {
        if !resource_wire_kept(
            "collection:",
            &k,
            &resource_guids,
            &dst_mut.resource_guids,
            &existing_wire_guids,
        ) {
            dst_mut.mode_order.entry(k).or_insert(v);
        }
    }
    for (k, v) in baseline_collection_digests {
        if !resource_wire_kept(
            "collection:",
            &k,
            &resource_guids,
            &dst_mut.resource_guids,
            &existing_wire_guids,
        ) {
            dst_mut.baseline_collection_digests.entry(k).or_insert(v);
        }
    }
    for (k, v) in baseline_variable_digests {
        if !variable_wire_kept(
            &k,
            &resource_guids,
            &dst_mut.resource_guids,
            &existing_wire_guids,
        ) {
            dst_mut.baseline_variable_digests.entry(k).or_insert(v);
        }
    }
    for (k, v) in baseline_style_digests {
        if !resource_wire_kept(
            "style:",
            &k,
            &resource_guids,
            &dst_mut.resource_guids,
            &existing_wire_guids,
        ) {
            dst_mut.baseline_style_digests.entry(k).or_insert(v);
        }
    }
    for (k, g) in resource_guids {
        let collides_wire = (k.starts_with("collection:")
            || k.starts_with("variable:")
            || k.starts_with("var:")
            || k.starts_with("style:"))
            && existing_wire_guids.contains(&g);
        if !collides_wire {
            dst_mut.resource_guids.entry(k).or_insert(g);
        }
    }
    extend_missing(&mut dst_mut.preserved_videos, preserved_videos);
    extend_missing(&mut dst_mut.asset_wire_to_sha256, asset_wire_to_sha256);
    extend_missing(&mut dst_mut.image_thumbnails, image_thumbnails);
    extend_missing(&mut dst_mut.source_to_wire, source_to_wire);

    drop(incoming_guard);
    if let Some(budget) = budget {
        let target = dst.estimated_heap_bytes();
        let reserved = dst.budget_guard().reserved_bytes();
        if target > reserved {
            let delta = budget.try_reserve(target - reserved)?;
            dst.extend_budget_guard(ReservationHandle::from(delta));
        } else if target < reserved {
            let (dst_data, old_guard) = std::mem::take(dst).into_parts();
            drop(old_guard);
            let res = budget.try_reserve(target)?;
            *dst =
                SharedPreservedFigData::with_budget_guard(dst_data, ReservationHandle::from(res));
        }
    }
    dst.set_import_diagnostics(diagnostics);
    Ok(compose.blob_index_remap)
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
                if let OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) =
                    &ov.value
                {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{AkDesignDocument, ImportDiagnostics, NodeId, NodeRecord};

    fn preserved(
        node_id: &str,
        own_code: &str,
        guard: ReservationHandle,
    ) -> SharedPreservedFigData {
        let mut diagnostics = ImportDiagnostics::default();
        diagnostics.record("Shared", "shared loss", Some("1:1"));
        diagnostics.record("Shared", "shared loss", Some(node_id));
        diagnostics.record(own_code, "own loss", Some(node_id));
        let mut data =
            SharedPreservedFigData::with_budget_guard(PreservedFigData::default(), guard);
        data.set_import_diagnostics(diagnostics);
        data
    }

    fn assert_merged(merged: &SharedPreservedFigData) {
        let entries = merged.import_diagnostics().entries();
        let codes: Vec<&str> = entries.keys().map(String::as_str).collect();
        assert_eq!(codes, ["Left", "Right", "Shared"]);
        assert_eq!(entries["Shared"].count, 4);
        assert_eq!(entries["Shared"].sample_node_ids, ["1:1", "1:2", "1:3"]);
    }

    #[test]
    fn merge_preserved_keeps_import_diagnostics_of_both_sides() {
        let limits = DesignLimits::default();
        let mut dst = preserved("1:2", "Left", ReservationHandle::empty());
        let incoming = preserved("1:3", "Right", ReservationHandle::empty());
        merge_preserved(&mut dst, incoming, None, &limits).unwrap();
        assert_merged(&dst);

        const OVERSIZED: usize = 1024 * 1024;
        let budget = RequestMemoryBudget::default();
        let guard = ReservationHandle::from(budget.try_reserve(OVERSIZED).unwrap());
        let mut dst = preserved("1:2", "Left", guard);
        let incoming = preserved("1:3", "Right", ReservationHandle::empty());
        merge_preserved(&mut dst, incoming, Some(&budget), &limits).unwrap();
        assert!(
            dst.budget_guard().reserved_bytes() < OVERSIZED,
            "an oversized guard must be rebuilt"
        );
        assert_merged(&dst);
    }

    #[cfg(unix)]
    #[test]
    fn image_assets_count_as_files_but_not_as_project_bytes() {
        struct MediaParser;
        impl DesignParser for MediaParser {
            fn parse(&self, _source: &str, _mode: ParseMode) -> DesignResult<ParsedModule> {
                let mut document = AkDesignDocument::default();
                let node = NodeRecord {
                    id: NodeId::new("media"),
                    image_asset: Some("assets/big.PNG".to_owned()),
                    fills: vec![Paint {
                        kind: PaintKind::Video {
                            video_hash: "assets/clip.mp4".to_owned(),
                            poster_hash: None,
                        },
                        ..Paint::default()
                    }],
                    ..NodeRecord::default()
                };
                document.nodes.insert(node.id.clone(), node);
                Ok(ParsedModule {
                    document,
                    ..ParsedModule::default()
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("assets")).unwrap();
        let image = vec![7_u8; 4096];
        let files: [(&str, &[u8]); 3] = [
            ("app.akdesign", b"x"),
            ("assets/big.PNG", &image),
            ("assets/clip.mp4", b"0123456789"),
        ];
        for (rel_path, bytes) in files {
            std::fs::write(dir.path().join(rel_path), bytes).unwrap();
        }
        let fs = crate::fs::JailedFs::new(dir.path()).unwrap();
        let load = |max_project_total_bytes: usize, max_project_files: usize| {
            let limits = DesignLimits {
                max_project_total_bytes,
                max_project_files,
                ..DesignLimits::default()
            };
            let mode = ParseMode::LosslessImport;
            let entry = "app.akdesign";
            load_project_graph_with_limits(&fs, &MediaParser, entry, mode, None, &limits, None)
        };
        let limit_of = |result: DesignResult<ProjectGraph>| match result {
            Err(DesignError::LimitExceeded { limit, .. }) => limit,
            other => panic!("{other:?}"),
        };

        let graph = load(11, 3).unwrap();
        assert_eq!((graph.total_files, graph.total_bytes), (3, 11));
        assert_eq!(graph.asset_digests["assets/big.PNG"], sha256_hex(&image));
        assert_eq!(limit_of(load(10, 3)), "MAX_PROJECT_TOTAL_BYTES");
        assert_eq!(limit_of(load(11, 2)), "MAX_PROJECT_FILES");
    }
}
