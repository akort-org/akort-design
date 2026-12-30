mod merge_modules;
mod places;
mod refs;
mod slots;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CodeConnectEntry, DocumentColorProfile, NodeId, NodeRecord,
    ProjectProvenance, ProjectSourceIndex, SharedPreservedFigData, SharedStyle, SourceSpan,
    TEXT_LEVEL, ThemeOverlay, VariableCollection, VariableValue, ViewportSpec, normalize_f32,
};
use crate::kiwi::convert::settle_older_texts;
use crate::layout::check_stated_matrix;
use crate::limits::DesignLimits;
use crate::linker::graph::{LoadedModule, ProjectGraph};
use crate::linker::scope::scope_loaded_modules;
use crate::raster::vector_outline::round_authored_vector;

pub(crate) use refs::strip_collection_prefix;
pub(crate) use slots::empty_slot_anchors;

const BUILD_CACHE_DOMAIN: &[u8] = b"akort-design:build-cache:v1\0";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkedProject {
    pub document: AkDesignDocument,
    pub source_index: ProjectSourceIndex,
    pub graph: ProjectGraph,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct BuildCacheKeyInput {
    pub compiler_version: String,
    pub schema_version: String,
    pub entrypoint_path: String,
    pub active_modes: BTreeMap<String, String>,
    pub token_overrides: BTreeMap<String, VariableValue>,
    pub theme_file: Option<(String, String)>,
    pub viewport: Option<ViewportSpec>,
    pub linked_files: BTreeMap<String, String>,
    pub preservation_sidecars: BTreeMap<String, String>,
    pub referenced_assets: BTreeMap<String, String>,
}

pub fn compute_build_cache_key(input: &BuildCacheKeyInput) -> String {
    let mut hasher = Sha256::new();
    hasher.update(BUILD_CACHE_DOMAIN);

    feed_bytes(&mut hasher, b"compiler_version");
    feed_str(&mut hasher, &input.compiler_version);

    feed_bytes(&mut hasher, b"schema_version");
    feed_str(&mut hasher, &input.schema_version);

    feed_bytes(&mut hasher, b"entrypoint_path");
    feed_str(&mut hasher, &input.entrypoint_path);

    feed_string_map(&mut hasher, b"active_modes", &input.active_modes);

    feed_bytes(&mut hasher, b"token_overrides");
    hasher.update((input.token_overrides.len() as u64).to_le_bytes());
    for (name, value) in &input.token_overrides {
        feed_str(&mut hasher, name);
        feed_variable_value(&mut hasher, value);
    }

    feed_bytes(&mut hasher, b"theme_file");
    match &input.theme_file {
        None => hasher.update([0_u8]),
        Some((path, sha)) => {
            hasher.update([1_u8]);
            feed_str(&mut hasher, path);
            feed_str(&mut hasher, sha);
        }
    }

    feed_bytes(&mut hasher, b"viewport");
    match &input.viewport {
        None => hasher.update([0_u8]),
        Some(vp) => {
            hasher.update([1_u8]);
            match &vp.name {
                None => hasher.update([0_u8]),
                Some(name) => {
                    hasher.update([1_u8]);
                    feed_str(&mut hasher, name);
                }
            }
            feed_u32(&mut hasher, vp.width);
            feed_u32(&mut hasher, vp.height);
            feed_f32(&mut hasher, vp.scale);
        }
    }

    feed_string_map(&mut hasher, b"linked_files", &input.linked_files);
    feed_string_map(
        &mut hasher,
        b"preservation_sidecars",
        &input.preservation_sidecars,
    );
    feed_string_map(&mut hasher, b"referenced_assets", &input.referenced_assets);

    hex::encode(hasher.finalize())
}

pub fn build_cache_key_for_project(
    linked: &LinkedProject,
    compiler_version: &str,
    schema_version: &str,
    overlay: Option<&ThemeOverlay>,
    theme_sha256: Option<&str>,
    viewport: Option<&ViewportSpec>,
) -> DesignResult<String> {
    let mut linked_files: BTreeMap<String, String> = BTreeMap::new();
    if let (Some(path), Some(sha)) = (
        &linked.graph.manifest.manifest_path,
        &linked.graph.manifest.manifest_sha256,
    ) {
        linked_files.insert(path.clone(), sha.clone());
    }
    for (rel_path, module) in &linked.graph.modules {
        linked_files.insert(rel_path.clone(), module.sha256.clone());
    }

    let active_modes = overlay.map(|o| o.active_modes.clone()).unwrap_or_default();
    let token_overrides = overlay
        .map(|o| o.token_overrides.clone())
        .unwrap_or_default();
    let theme_file = match (overlay.and_then(|o| o.theme_file.as_ref()), theme_sha256) {
        (Some(path), Some(sha)) => {
            if path.trim().is_empty() {
                return Err(DesignError::Validation(
                    "theme_file must not be empty or whitespace".to_owned(),
                ));
            }
            if sha.trim().is_empty() {
                return Err(DesignError::Validation(format!(
                    "theme_sha256 must not be empty or whitespace for theme_file `{path}`"
                )));
            }
            Some((path.clone(), sha.to_owned()))
        }
        (Some(path), None) => {
            if path.trim().is_empty() {
                return Err(DesignError::Validation(
                    "theme_file must not be empty or whitespace".to_owned(),
                ));
            }
            return Err(DesignError::Validation(format!(
                "missing theme_sha256 for theme_file `{path}`"
            )));
        }
        (None, Some(_)) => {
            return Err(DesignError::Validation(
                "theme_sha256 provided without an active overlay.theme_file".to_owned(),
            ));
        }
        (None, None) => None,
    };

    let input = BuildCacheKeyInput {
        compiler_version: compiler_version.to_owned(),
        schema_version: schema_version.to_owned(),
        entrypoint_path: linked.graph.entrypoint.clone(),
        active_modes,
        token_overrides,
        theme_file,
        viewport: viewport.cloned(),
        linked_files,
        preservation_sidecars: linked.graph.sidecar_digests.clone(),
        referenced_assets: linked.graph.asset_digests.clone(),
    };
    Ok(compute_build_cache_key(&input))
}

/// The nodes of older texts with the level of their text.
fn older_nodes(
    modules: &BTreeMap<String, LoadedModule>,
    preserved: Option<&SharedPreservedFigData>,
) -> BTreeMap<NodeId, u32> {
    let Some(preserved) = preserved.filter(|own| own.text_level < TEXT_LEVEL) else {
        return BTreeMap::new();
    };
    let level_of = |path: &str| match preserved.module_text_levels() {
        Some(levels) => levels.get(path).copied(),
        None => Some(preserved.text_level),
    };
    let modules = modules.iter();
    let older = modules.filter_map(|(path, module)| Some((module, level_of(path)?)));
    let nodes = older.flat_map(|(module, level)| {
        let ids = module.parsed.document.nodes.keys();
        ids.map(move |id| (id.clone(), level))
    });
    nodes.collect()
}

pub fn link_project(graph: ProjectGraph) -> DesignResult<LinkedProject> {
    link_project_with_limits(graph, &DesignLimits::default())
}

pub fn link_project_with_limits(
    mut graph: ProjectGraph,
    limits: &DesignLimits,
) -> DesignResult<LinkedProject> {
    let _span = crate::perf::span(crate::perf::Stage::LinkGraph);
    let limits = limits.clamped_to_hard_ceilings();
    let scoped = scope_loaded_modules(
        &graph.modules,
        &graph.manifest.manifest,
        graph.preservation.as_deref(),
    )?;
    let scoped_graph = scoped.map(|mut scoped| {
        let mut scoped_modules = BTreeMap::new();
        for (rel_path, orig) in &graph.modules {
            let parsed = scoped
                .modules
                .remove(rel_path)
                .unwrap_or_else(|| orig.parsed.clone());
            scoped_modules.insert(
                rel_path.clone(),
                LoadedModule {
                    rel_path: orig.rel_path.clone(),
                    kind: orig.kind,
                    sha256: orig.sha256.clone(),
                    byte_len: orig.byte_len,
                    parsed,
                },
            );
        }
        let mut scoped_manifest = graph.manifest.clone();
        scoped_manifest.manifest = scoped.manifest;
        ProjectGraph {
            manifest: scoped_manifest,
            entrypoint: graph.entrypoint.clone(),
            modules: scoped_modules,
            topo_order: graph.topo_order.clone(),
            preservation: graph.preservation.clone(),
            sidecar_digests: BTreeMap::new(),
            asset_digests: BTreeMap::new(),
            total_files: graph.total_files,
            total_bytes: graph.total_bytes,
        }
    });
    let link_graph = scoped_graph.as_ref().unwrap_or(&graph);

    let mut alias_tables: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (rel_path, module) in &link_graph.modules {
        let mut map = BTreeMap::new();
        for use_decl in &module.parsed.uses {
            map.insert(use_decl.alias.clone(), use_decl.module_path.clone());
        }
        alias_tables.insert(rel_path.clone(), map);
    }

    let mut merged_collections: BTreeMap<String, VariableCollection> = BTreeMap::new();
    let mut merged_styles: BTreeMap<String, SharedStyle> = BTreeMap::new();

    for rel_path in &link_graph.topo_order {
        let Some(module) = link_graph.modules.get(rel_path) else {
            continue;
        };
        merge_modules::merge_module_collections(
            rel_path,
            &module.parsed.document.collections,
            link_graph,
            &alias_tables,
            &mut merged_collections,
        )?;
        merge_modules::merge_module_styles(
            rel_path,
            &module.parsed.document.styles,
            link_graph,
            &alias_tables,
            &mut merged_styles,
        )?;
    }

    let primary_modules = merge_modules::collect_primary_modules(link_graph);

    let (mut nodes, mut node_to_file, component_files, packed_modules) = {
        let mut state = LinkerState {
            graph: link_graph,
            alias_tables: &alias_tables,
            nodes: BTreeMap::new(),
            node_owners: BTreeMap::new(),
            node_to_file: BTreeMap::new(),
            component_files: BTreeMap::new(),
            packed_components: BTreeSet::new(),
            pending_components: VecDeque::new(),
            pending_slot_instances: Vec::new(),
            packed_modules: BTreeSet::new(),
        };

        for rel_path in &primary_modules {
            state.pack_primary_module(rel_path)?;
        }

        let mut processed_slot_idx: usize = 0;
        let mut rounds: usize = 0;
        loop {
            while let Some((comp_module_path, comp_root_id)) = state.pending_components.pop_front()
            {
                state.pack_component_target(&comp_module_path, &comp_root_id)?;
            }

            if processed_slot_idx >= state.pending_slot_instances.len() {
                break;
            }
            rounds = rounds.saturating_add(1);
            if rounds > limits.max_nodes {
                return Err(DesignError::Link(
                    "exceeded maximum slot resolution iterations".to_owned(),
                ));
            }
            let end = state.pending_slot_instances.len();
            for idx in processed_slot_idx..end {
                let (inst_mod, inst_id, comp_mod, comp_id) =
                    state.pending_slot_instances[idx].clone();
                state.apply_instance_slots(&inst_mod, &inst_id, &comp_mod, &comp_id)?;
            }
            processed_slot_idx = end;
        }

        (
            state.nodes,
            state.node_to_file,
            state.component_files,
            state.packed_modules,
        )
    };

    if nodes.len() > limits.max_nodes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_NODES",
            actual: nodes.len() as u64,
            max: limits.max_nodes as u64,
        });
    }
    for node in nodes.values_mut() {
        check_stated_matrix(node)?;
        round_authored_vector(node)?;
    }
    let artboard_count = nodes.values().filter(|n| n.is_artboard).count();
    if artboard_count > limits.max_artboards {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_ARTBOARDS",
            actual: artboard_count as u64,
            max: limits.max_artboards as u64,
        });
    }

    let mut version: u32 = 1;
    let mut code_connect: BTreeMap<String, CodeConnectEntry> = BTreeMap::new();

    for rel_path in &primary_modules {
        if let Some(module) = graph.modules.get(rel_path)
            && module.parsed.document.version > version
        {
            version = module.parsed.document.version;
        }
    }

    let color_profile = if let Some(profile) = graph.manifest.manifest.color_profile {
        profile
    } else if let Some(entry_mod) = graph.modules.get(&graph.entrypoint)
        && entry_mod.parsed.document.color_profile == DocumentColorProfile::DisplayP3
    {
        DocumentColorProfile::DisplayP3
    } else if primary_modules.iter().any(|rel_path| {
        graph
            .modules
            .get(rel_path)
            .is_some_and(|m| m.parsed.document.color_profile == DocumentColorProfile::DisplayP3)
    }) || graph
        .preservation
        .as_deref()
        .is_some_and(|p| p.color_profile == DocumentColorProfile::DisplayP3)
    {
        DocumentColorProfile::DisplayP3
    } else {
        DocumentColorProfile::Srgb
    };

    let mut pages = merge_modules::assemble_pages(
        link_graph,
        &alias_tables,
        &primary_modules,
        &packed_modules,
        &nodes,
        &mut node_to_file,
    )?;
    let child_order = &link_graph.manifest.manifest.child_order;
    places::place_nested_components(child_order, &mut nodes, &mut pages);

    for rel_path in &link_graph.topo_order {
        if !packed_modules.contains(rel_path) && !primary_modules.contains(rel_path) {
            continue;
        }
        if let Some(module) = link_graph.modules.get(rel_path) {
            for (k, v) in &module.parsed.document.code_connect {
                code_connect.insert(k.clone(), v.clone());
            }
        }
    }

    let levels = older_nodes(&link_graph.modules, graph.preservation.as_ref());
    drop(scoped_graph);

    let mut all_files: BTreeSet<String> = BTreeSet::new();
    if let Some(manifest_path) = &graph.manifest.manifest_path {
        all_files.insert(manifest_path.clone());
    }
    for rel_path in graph.modules.keys() {
        all_files.insert(rel_path.clone());
    }
    for rel_path in graph.sidecar_digests.keys() {
        all_files.insert(rel_path.clone());
    }
    for rel_path in graph.asset_digests.keys() {
        all_files.insert(rel_path.clone());
    }

    let source_index = ProjectSourceIndex {
        node_to_file: node_to_file.clone(),
        component_files,
        all_files,
    };

    let provenance = ProjectProvenance {
        root_manifest: graph.manifest.manifest_path.clone(),
        module_files: graph
            .modules
            .iter()
            .map(|(k, v)| (k.clone(), v.sha256.clone()))
            .collect(),
        node_sources: node_to_file,
    };

    let mut document = AkDesignDocument {
        name: graph.manifest.manifest.name.clone(),
        version,
        color_profile,
        pages,
        nodes,
        collections: merged_collections,
        styles: merged_styles,
        code_connect,
        preserved: graph.preservation.take(),
        provenance: Some(provenance),
    };
    let module_levels = document.preserved.as_ref();
    let module_levels = module_levels.and_then(|own| own.module_text_levels().cloned());
    settle_older_texts(&mut document, &levels, &limits)?;
    graph.preservation.clone_from(&document.preserved);
    if let (Some(own), Some(levels)) = (&mut graph.preservation, module_levels) {
        own.set_module_text_levels(levels);
    }

    Ok(LinkedProject {
        document,
        source_index,
        graph,
    })
}

pub(super) struct LinkerState<'a> {
    pub(super) graph: &'a ProjectGraph,
    pub(super) alias_tables: &'a BTreeMap<String, BTreeMap<String, String>>,
    pub(super) nodes: BTreeMap<NodeId, NodeRecord>,
    pub(super) node_owners: BTreeMap<NodeId, String>,
    pub(super) node_to_file: BTreeMap<NodeId, SourceSpan>,
    pub(super) component_files: BTreeMap<String, String>,
    pub(super) packed_components: BTreeSet<(String, NodeId)>,
    pub(super) pending_components: VecDeque<(String, NodeId)>,
    pub(super) pending_slot_instances: Vec<(String, NodeId, String, NodeId)>,
    pub(super) packed_modules: BTreeSet<String>,
}

fn feed_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn feed_str(hasher: &mut Sha256, s: &str) {
    feed_bytes(hasher, s.as_bytes());
}

fn feed_u32(hasher: &mut Sha256, v: u32) {
    hasher.update(v.to_le_bytes());
}

fn feed_f32(hasher: &mut Sha256, v: f32) {
    hasher.update(normalize_f32(v).to_bits().to_le_bytes());
}

fn feed_string_map(hasher: &mut Sha256, tag: &[u8], map: &BTreeMap<String, String>) {
    feed_bytes(hasher, tag);
    hasher.update((map.len() as u64).to_le_bytes());
    for (k, v) in map {
        feed_str(hasher, k);
        feed_str(hasher, v);
    }
}

fn feed_variable_value(hasher: &mut Sha256, value: &VariableValue) {
    match value {
        VariableValue::Color(c) => {
            feed_bytes(hasher, b"color");
            feed_f32(hasher, c.r);
            feed_f32(hasher, c.g);
            feed_f32(hasher, c.b);
            feed_f32(hasher, c.a);
        }
        VariableValue::Float(v) => {
            feed_bytes(hasher, b"float");
            feed_f32(hasher, *v);
        }
        VariableValue::String(s) => {
            feed_bytes(hasher, b"string");
            feed_str(hasher, s);
        }
        VariableValue::Boolean(b) => {
            feed_bytes(hasher, b"bool");
            hasher.update([u8::from(*b)]);
        }
        VariableValue::Alias { collection, name } => {
            feed_bytes(hasher, b"alias");
            feed_str(hasher, collection);
            feed_str(hasher, name);
        }
    }
}
