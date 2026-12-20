use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CodeConnectEntry, DocumentColorProfile, InstanceOverride, ModuleKind, NodeId,
    NodeKind, NodeRecord, OverrideValue, PageMeta, Paint, PaintKind, ProjectProvenance,
    ProjectSourceIndex, SharedStyle, SourceSpan, TextStyle, ThemeOverlay, VariableCollection,
    VariableValue, ViewportSpec, normalize_f32,
};
use crate::limits::{MAX_ARTBOARDS, MAX_NODES};
use crate::linker::graph::{ProjectGraph, is_synthetic_default_page};
use crate::linker::manifest::MANIFEST_FILE;
use crate::scene::tree::{SLOT_ANCHOR_OVERRIDE_PREFIX, slot_anchor_override};
use crate::scene::{is_valid_order_key, order_key_between, order_key_first};

const BUILD_CACHE_DOMAIN: &[u8] = b"akort-design:build-cache:v1\0";
const EMPTY_SLOT_OVERRIDE_PREFIX: &str = "__akort_empty_slot__:";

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

pub fn link_project(graph: ProjectGraph) -> DesignResult<LinkedProject> {
    let mut alias_tables: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (rel_path, module) in &graph.modules {
        let mut map = BTreeMap::new();
        for use_decl in &module.parsed.uses {
            map.insert(use_decl.alias.clone(), use_decl.module_path.clone());
        }
        alias_tables.insert(rel_path.clone(), map);
    }

    let mut merged_collections: BTreeMap<String, VariableCollection> = BTreeMap::new();
    let mut merged_styles: BTreeMap<String, SharedStyle> = BTreeMap::new();

    for rel_path in &graph.topo_order {
        let Some(module) = graph.modules.get(rel_path) else {
            continue;
        };
        merge_module_collections(
            rel_path,
            &module.parsed.document.collections,
            &graph,
            &alias_tables,
            &mut merged_collections,
        )?;
        merge_module_styles(
            rel_path,
            &module.parsed.document.styles,
            &graph,
            &alias_tables,
            &mut merged_styles,
        )?;
    }

    let primary_modules = collect_primary_modules(&graph);

    let (nodes, mut node_to_file, component_files, packed_modules) = {
        let mut state = LinkerState {
            graph: &graph,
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
            if rounds > MAX_NODES {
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

    if nodes.len() > MAX_NODES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_NODES",
            actual: nodes.len() as u64,
            max: MAX_NODES as u64,
        });
    }
    let artboard_count = nodes.values().filter(|n| n.is_artboard).count();
    if artboard_count > MAX_ARTBOARDS {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_ARTBOARDS",
            actual: artboard_count as u64,
            max: MAX_ARTBOARDS as u64,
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

    let mut collected_pages: Vec<(String, PageMeta)> = Vec::new();
    for rel_path in &primary_modules {
        let Some(module) = graph.modules.get(rel_path) else {
            continue;
        };
        match module.kind {
            ModuleKind::Page => {
                for page in &module.parsed.document.pages {
                    collected_pages.push((rel_path.clone(), page.clone()));
                }
            }
            ModuleKind::SingleFile => {
                let has_explicit = module
                    .parsed
                    .document
                    .pages
                    .iter()
                    .any(|p| !is_synthetic_default_page(&module.parsed, p));
                for page in &module.parsed.document.pages {
                    if !has_explicit || !is_synthetic_default_page(&module.parsed, page) {
                        collected_pages.push((rel_path.clone(), page.clone()));
                    }
                }
            }
            ModuleKind::Screen | ModuleKind::Component => {
                for page in &module.parsed.document.pages {
                    if !is_synthetic_default_page(&module.parsed, page) {
                        collected_pages.push((rel_path.clone(), page.clone()));
                    }
                }
            }
            ModuleKind::Token | ModuleKind::Theme => {}
        }
    }

    if !graph.manifest.manifest.pages.is_empty() {
        let mut ordered: Vec<(String, PageMeta)> = Vec::with_capacity(collected_pages.len());
        let mut used = vec![false; collected_pages.len()];
        for manifest_entry in &graph.manifest.manifest.pages {
            for (idx, (rel_path, page)) in collected_pages.iter().enumerate() {
                if !used[idx]
                    && (rel_path == manifest_entry
                        || page.id.as_str() == manifest_entry.as_str()
                        || page.name == *manifest_entry)
                {
                    used[idx] = true;
                    ordered.push((rel_path.clone(), page.clone()));
                }
            }
        }
        for (idx, item) in collected_pages.into_iter().enumerate() {
            if !used[idx] {
                ordered.push(item);
            }
        }
        collected_pages = ordered;
    }

    let mut claimed: BTreeSet<NodeId> = BTreeSet::new();
    for (_, page) in &mut collected_pages {
        let mut page_seen: BTreeSet<NodeId> = BTreeSet::new();
        page.root_children.retain(|id| page_seen.insert(id.clone()));
        for id in &page.root_children {
            claimed.insert(id.clone());
        }
    }

    let mut page_instanced_targets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (rel_path, _) in &collected_pages {
        if page_instanced_targets.contains_key(rel_path) {
            continue;
        }
        if let Some(page_mod) = graph.modules.get(rel_path)
            && page_mod.kind == ModuleKind::Page
        {
            let targets =
                collect_page_instanced_component_modules(rel_path, page_mod, &graph, &alias_tables);
            page_instanced_targets.insert(rel_path.clone(), targets);
        }
    }

    for (rel_path, page) in &mut collected_pages {
        let Some(page_mod) = graph.modules.get(rel_path) else {
            continue;
        };
        if page_mod.kind != ModuleKind::Page {
            continue;
        }
        let instanced_targets = page_instanced_targets.get(rel_path);
        for use_decl in &page_mod.parsed.uses {
            let Some(target_mod) = graph.modules.get(&use_decl.module_path) else {
                continue;
            };
            if !matches!(target_mod.kind, ModuleKind::Screen | ModuleKind::Component)
                || !packed_modules.contains(&use_decl.module_path)
            {
                continue;
            }
            if target_mod.kind == ModuleKind::Component
                && (is_symbol_only_page_alias(&use_decl.alias)
                    || instanced_targets.is_some_and(|s| s.contains(&use_decl.module_path)))
            {
                continue;
            }
            for root_id in collect_packed_module_roots(target_mod, &nodes) {
                if claimed.insert(root_id.clone()) {
                    page.root_children.push(root_id);
                }
            }
        }
    }

    for (rel_path, page) in &mut collected_pages {
        let Some(page_mod) = graph.modules.get(rel_path) else {
            continue;
        };
        if page_mod.kind != ModuleKind::Page {
            continue;
        }
        for use_decl in &page_mod.parsed.uses {
            if is_symbol_only_page_alias(&use_decl.alias)
                || !packed_modules.contains(&use_decl.module_path)
            {
                continue;
            }
            let Some(target_mod) = graph.modules.get(&use_decl.module_path) else {
                continue;
            };
            if target_mod.kind != ModuleKind::Component {
                continue;
            }
            for root_id in collect_packed_module_roots(target_mod, &nodes) {
                if claimed.insert(root_id.clone()) {
                    page.root_children.push(root_id);
                }
            }
        }
    }

    for (rel_path, page) in &mut collected_pages {
        reorder_page_root_children(
            rel_path,
            page,
            &graph.manifest.manifest.page_root_order,
            &nodes,
        );
    }

    for (rel_path, page) in &collected_pages {
        let Some(module) = graph.modules.get(rel_path) else {
            continue;
        };
        if is_synthetic_default_page(&module.parsed, page) {
            continue;
        }
        let span = module
            .parsed
            .spans
            .get(&page.id)
            .map(|existing| {
                let mut cloned = existing.clone();
                if cloned.file.is_empty() {
                    cloned.file = rel_path.clone();
                }
                cloned
            })
            .unwrap_or_else(|| SourceSpan {
                file: rel_path.clone(),
                start_byte: 0,
                end_byte: 0,
                line: 1,
                col: 1,
            });
        node_to_file.insert(page.id.clone(), span);
    }

    for rel_path in &graph.topo_order {
        if !packed_modules.contains(rel_path) && !primary_modules.contains(rel_path) {
            continue;
        }
        if let Some(module) = graph.modules.get(rel_path) {
            for (k, v) in &module.parsed.document.code_connect {
                code_connect.insert(k.clone(), v.clone());
            }
        }
    }

    let mut pages: Vec<PageMeta> = collected_pages.into_iter().map(|(_, p)| p).collect();
    let top_level_roots: Vec<NodeId> = nodes
        .values()
        .filter(|n| n.parent.is_none())
        .map(|n| n.id.clone())
        .collect();
    let non_component_roots: Vec<NodeId> = nodes
        .values()
        .filter(|n| {
            n.parent.is_none() && !matches!(n.kind, NodeKind::Component | NodeKind::ComponentSet)
        })
        .map(|n| n.id.clone())
        .collect();
    if pages.is_empty() && !top_level_roots.is_empty() {
        let root_children = if non_component_roots.is_empty() {
            top_level_roots
        } else {
            non_component_roots
        };
        pages.push(PageMeta {
            id: NodeId::new("page.default"),
            name: graph.manifest.manifest.name.clone(),
            background: None,
            root_children,
        });
    } else if !pages.is_empty() {
        for root_id in non_component_roots {
            if claimed.insert(root_id.clone()) {
                pages[0].root_children.push(root_id);
            }
        }
    }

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

    let document = AkDesignDocument {
        name: graph.manifest.manifest.name.clone(),
        version,
        color_profile,
        pages,
        nodes,
        collections: merged_collections,
        styles: merged_styles,
        code_connect,
        preserved: graph.preservation.clone(),
        provenance: Some(provenance),
    };

    Ok(LinkedProject {
        document,
        source_index,
        graph,
    })
}

struct LinkerState<'a> {
    graph: &'a ProjectGraph,
    alias_tables: &'a BTreeMap<String, BTreeMap<String, String>>,
    nodes: BTreeMap<NodeId, NodeRecord>,
    node_owners: BTreeMap<NodeId, String>,
    node_to_file: BTreeMap<NodeId, SourceSpan>,
    component_files: BTreeMap<String, String>,
    packed_components: BTreeSet<(String, NodeId)>,
    pending_components: VecDeque<(String, NodeId)>,
    pending_slot_instances: Vec<(String, NodeId, String, NodeId)>,
    packed_modules: BTreeSet<String>,
}

impl LinkerState<'_> {
    fn pack_primary_module(&mut self, rel_path: &str) -> DesignResult<()> {
        let Some(module) = self.graph.modules.get(rel_path) else {
            return Err(DesignError::Link(format!(
                "primary module `{rel_path}` missing from project graph"
            )));
        };
        let slot_fill_nodes: BTreeSet<&NodeId> = module
            .parsed
            .slot_fills
            .values()
            .flatten()
            .flat_map(|fill| fill.children.iter())
            .collect();

        let root_ids: Vec<NodeId> = module
            .parsed
            .document
            .nodes
            .values()
            .filter(|n| n.parent.is_none() && !slot_fill_nodes.contains(&n.id))
            .map(|n| n.id.clone())
            .collect();

        self.packed_modules.insert(rel_path.to_owned());
        for root_id in root_ids {
            self.pack_node_subtree(rel_path, &root_id)?;
        }
        Ok(())
    }

    fn pack_component_target(
        &mut self,
        comp_module_path: &str,
        comp_root_id: &NodeId,
    ) -> DesignResult<()> {
        let key = (comp_module_path.to_owned(), comp_root_id.clone());
        if !self.packed_components.insert(key) {
            return Ok(());
        }
        let Some(comp_module) = self.graph.modules.get(comp_module_path) else {
            return Err(DesignError::Link(format!(
                "component module `{comp_module_path}` missing from project graph"
            )));
        };
        let Some(comp_node) = comp_module.parsed.document.nodes.get(comp_root_id) else {
            return Err(DesignError::Link(format!(
                "component `{comp_root_id}` missing from `{comp_module_path}`"
            )));
        };

        let pack_root = if let Some(parent_id) = &comp_node.parent
            && let Some(parent_node) = comp_module.parsed.document.nodes.get(parent_id)
            && parent_node.kind == NodeKind::ComponentSet
        {
            self.packed_components
                .insert((comp_module_path.to_owned(), parent_id.clone()));
            parent_id.clone()
        } else {
            comp_root_id.clone()
        };

        self.packed_modules.insert(comp_module_path.to_owned());
        self.pack_node_subtree(comp_module_path, &pack_root)?;

        // Clear parent when the target component's parent in its source file was not packed.
        let parent_is_dangling = self
            .nodes
            .get(&pack_root)
            .and_then(|n| n.parent.as_ref())
            .is_some_and(|p| !self.nodes.contains_key(p));
        if parent_is_dangling && let Some(root) = self.nodes.get_mut(&pack_root) {
            root.parent = None;
        }
        Ok(())
    }

    fn pack_node_subtree(&mut self, module_path: &str, node_id: &NodeId) -> DesignResult<()> {
        if let Some(existing_owner) = self.node_owners.get(node_id) {
            if existing_owner == module_path {
                return Ok(());
            }
            return Err(DesignError::Link(format!(
                "duplicate node id `{node_id}` defined in both `{existing_owner}` and `{module_path}`"
            )));
        }

        let Some(module) = self.graph.modules.get(module_path) else {
            return Err(DesignError::Link(format!(
                "module `{module_path}` missing from project graph"
            )));
        };
        let Some(orig_node) = module.parsed.document.nodes.get(node_id) else {
            return Err(DesignError::Link(format!(
                "node `{node_id}` referenced in `{module_path}` does not exist"
            )));
        };

        let mut node = orig_node.clone();
        rewrite_node_refs(&mut node, module_path, self.graph, self.alias_tables)?;

        if node.kind == NodeKind::Instance {
            if let Some(raw_comp_id) = node.component_id.clone() {
                let (comp_module_path, comp_root_id) = resolve_component_target(
                    raw_comp_id.as_str(),
                    module_path,
                    self.graph,
                    self.alias_tables,
                )?;
                node.component_id = Some(comp_root_id.clone());
                let comp_key = (comp_module_path.clone(), comp_root_id.clone());
                if !self.packed_components.contains(&comp_key) {
                    self.pending_components.push_back(comp_key);
                }
                self.pending_slot_instances.push((
                    module_path.to_owned(),
                    node.id.clone(),
                    comp_module_path,
                    comp_root_id,
                ));
            } else if module.parsed.slot_fills.contains_key(&node.id) {
                return Err(DesignError::Link(format!(
                    "instance `{}` in `{module_path}` provides slot fills without a component_id",
                    node.id
                )));
            }
        }

        if matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet) {
            self.component_files
                .insert(node.id.as_str().to_owned(), module_path.to_owned());
        }

        let children_to_pack = node.children.clone();
        let slot_defaults_to_pack: Vec<(String, NodeId)> = module
            .parsed
            .slots
            .get(node_id)
            .map(|decls| {
                decls
                    .iter()
                    .flat_map(|d| {
                        d.default_children
                            .iter()
                            .map(move |cid| (d.name.clone(), cid.clone()))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let span = match module.parsed.spans.get(node_id) {
            Some(existing) => {
                let mut cloned = existing.clone();
                if cloned.file.is_empty() {
                    cloned.file = module_path.to_owned();
                }
                cloned
            }
            None => SourceSpan {
                file: module_path.to_owned(),
                start_byte: 0,
                end_byte: 0,
                line: 1,
                col: 1,
            },
        };

        self.node_owners
            .insert(node_id.clone(), module_path.to_owned());
        self.node_to_file.insert(node_id.clone(), span);
        self.nodes.insert(node_id.clone(), node);

        for child_id in children_to_pack {
            self.pack_node_subtree(module_path, &child_id)?;
        }
        for (slot_name, default_child_id) in slot_defaults_to_pack {
            self.pack_node_subtree(module_path, &default_child_id)?;
            if let Some(default_node) = self.nodes.get_mut(&default_child_id) {
                default_node.parent = Some(node_id.clone());
                if default_node.slot_name.is_none() {
                    default_node.slot_name = Some(slot_name);
                }
            }
            if let Some(parent_node) = self.nodes.get_mut(node_id)
                && !parent_node.children.contains(&default_child_id)
            {
                parent_node.children.push(default_child_id);
            }
        }

        if let Some(decls) = module.parsed.slots.get(node_id)
            && decls.iter().any(|d| d.default_children.is_empty())
        {
            let parent_children = self
                .nodes
                .get(node_id)
                .map(|n| n.children.clone())
                .unwrap_or_default();
            let valid_order_key =
                |nodes: &BTreeMap<NodeId, NodeRecord>, id: &NodeId| -> Option<String> {
                    nodes
                        .get(id)
                        .map(|n| n.order_key.as_str())
                        .filter(|k| is_valid_order_key(k))
                        .map(ToOwned::to_owned)
                };
            let mut last_anchor_key: Option<String> = None;

            for (decl_idx, decl) in decls.iter().enumerate() {
                if !decl.default_children.is_empty() {
                    last_anchor_key = None;
                    continue;
                }
                if decl.name.is_empty() {
                    continue;
                }

                let target_path = format!("{SLOT_ANCHOR_OVERRIDE_PREFIX}{}", decl.name);
                if let Some(parent_node) = self.nodes.get(node_id)
                    && let Some(existing_ov) = parent_node
                        .instance_overrides
                        .iter()
                        .find(|ov| ov.target_path == target_path)
                {
                    if let OverrideValue::Property(serde_json::Value::String(existing_key)) =
                        &existing_ov.value
                        && is_valid_order_key(existing_key)
                    {
                        last_anchor_key = Some(existing_key.clone());
                    }
                    continue;
                }

                let prev_default_child = decls[..decl_idx]
                    .iter()
                    .rev()
                    .find_map(|d| d.default_children.last());
                let next_default_child = decls[decl_idx + 1..]
                    .iter()
                    .find_map(|d| d.default_children.first());

                let lower_key: Option<String> = if let Some(prev_anchor) = &last_anchor_key {
                    Some(prev_anchor.clone())
                } else if let Some(prev_key) =
                    prev_default_child.and_then(|id| valid_order_key(&self.nodes, id))
                {
                    Some(prev_key)
                } else if let Some(next_id) = next_default_child {
                    parent_children
                        .iter()
                        .position(|cid| cid == next_id)
                        .filter(|&pos| pos > 0)
                        .and_then(|pos| valid_order_key(&self.nodes, &parent_children[pos - 1]))
                } else if prev_default_child.is_none() {
                    parent_children
                        .iter()
                        .rev()
                        .find_map(|cid| valid_order_key(&self.nodes, cid))
                } else {
                    None
                };

                let mut upper_key: Option<String> = if let Some(next_key) =
                    next_default_child.and_then(|id| valid_order_key(&self.nodes, id))
                {
                    Some(next_key)
                } else if let Some(prev_id) = prev_default_child {
                    parent_children
                        .iter()
                        .position(|cid| cid == prev_id)
                        .and_then(|pos| parent_children.get(pos + 1))
                        .and_then(|next_sib| valid_order_key(&self.nodes, next_sib))
                } else {
                    None
                };

                if let (Some(l), Some(u)) = (lower_key.as_deref(), upper_key.as_deref())
                    && l >= u
                {
                    upper_key = None;
                }

                let anchor_key = order_key_between(lower_key.as_deref(), upper_key.as_deref())
                    .unwrap_or_else(|_| order_key_first());
                last_anchor_key = Some(anchor_key.clone());

                if let Some(parent_node) = self.nodes.get_mut(node_id)
                    && !parent_node
                        .instance_overrides
                        .iter()
                        .any(|ov| ov.target_path == target_path)
                {
                    parent_node
                        .instance_overrides
                        .push(slot_anchor_override(&decl.name, &anchor_key));
                }
            }
        }

        Ok(())
    }

    fn apply_instance_slots(
        &mut self,
        inst_module_path: &str,
        inst_id: &NodeId,
        comp_module_path: &str,
        comp_root_id: &NodeId,
    ) -> DesignResult<()> {
        let Some(inst_module) = self.graph.modules.get(inst_module_path) else {
            return Ok(());
        };
        let Some(comp_module) = self.graph.modules.get(comp_module_path) else {
            return Ok(());
        };

        let declared_slots = collect_component_slots(comp_module, comp_root_id);
        let declared_names: BTreeSet<&str> =
            declared_slots.iter().map(|(n, _)| n.as_str()).collect();
        let fills_opt = inst_module.parsed.slot_fills.get(inst_id);

        let mut fill_map: BTreeMap<String, Vec<NodeId>> = BTreeMap::new();
        if let Some(fills) = fills_opt {
            for fill in fills {
                if !declared_names.contains(fill.slot_name.as_str()) {
                    return Err(DesignError::Link(format!(
                        "instance `{inst_id}` in `{inst_module_path}` fills unknown slot `{}` not declared on component `{comp_root_id}`",
                        fill.slot_name
                    )));
                }
                if fill_map
                    .insert(fill.slot_name.clone(), fill.children.clone())
                    .is_some()
                {
                    return Err(DesignError::Link(format!(
                        "instance `{inst_id}` in `{inst_module_path}` fills slot `{}` more than once",
                        fill.slot_name
                    )));
                }
            }
        }

        if let Some(inst_node) = self.nodes.get(inst_id) {
            for child_id in &inst_node.children {
                if let Some(child_node) = self.nodes.get(child_id)
                    && let Some(slot_name) = &child_node.slot_name
                    && !declared_names.contains(slot_name.as_str())
                {
                    return Err(DesignError::Link(format!(
                        "instance `{inst_id}` in `{inst_module_path}` child `{child_id}` targets unknown slot `{slot_name}` not declared on component `{comp_root_id}`"
                    )));
                }
            }
        }

        if fill_map.is_empty() {
            return Ok(());
        }

        let mut new_children: Vec<NodeId> = Vec::new();
        let mut seen_children: BTreeSet<NodeId> = BTreeSet::new();
        let mut empty_slot_markers: Vec<String> = Vec::new();

        for (slot_name, _) in &declared_slots {
            if let Some(filled_children) = fill_map.get(slot_name) {
                if filled_children.is_empty() {
                    empty_slot_markers.push(format!("{EMPTY_SLOT_OVERRIDE_PREFIX}{slot_name}"));
                    continue;
                }
                for child_id in filled_children {
                    self.pack_node_subtree(inst_module_path, child_id)?;
                    if let Some(child_node) = self.nodes.get_mut(child_id) {
                        child_node.parent = Some(inst_id.clone());
                        child_node.slot_name = Some(slot_name.clone());
                    }
                    if seen_children.insert(child_id.clone()) {
                        new_children.push(child_id.clone());
                    }
                }
            }
        }

        if let Some(inst_node) = self.nodes.get_mut(inst_id) {
            let existing = std::mem::take(&mut inst_node.children);
            for child_id in existing {
                if seen_children.insert(child_id.clone()) {
                    new_children.push(child_id);
                }
            }
            inst_node.children = new_children;
            let empty_marker_value = OverrideValue::Property(serde_json::Value::Array(Vec::new()));
            for target_path in empty_slot_markers {
                if !inst_node
                    .instance_overrides
                    .iter()
                    .any(|ov| ov.target_path == target_path && ov.value == empty_marker_value)
                {
                    inst_node.instance_overrides.push(InstanceOverride {
                        target_path,
                        value: empty_marker_value.clone(),
                    });
                }
            }
        }

        Ok(())
    }
}

fn is_parser_synthesized_order_key(key: &str) -> bool {
    key.len() == 6 && key.bytes().all(|b| b.is_ascii_digit())
}

fn reorder_page_root_children(
    rel_path: &str,
    page: &mut PageMeta,
    page_root_order: &BTreeMap<String, Vec<String>>,
    nodes: &BTreeMap<NodeId, NodeRecord>,
) {
    if page.root_children.len() <= 1 {
        return;
    }

    let expected_order = page_root_order
        .get(rel_path)
        .or_else(|| page_root_order.get(page.id.as_str()))
        .or_else(|| page_root_order.get(&page.name));

    if let Some(expected_order) = expected_order {
        let mut rank: BTreeMap<&str, usize> = BTreeMap::new();
        for (idx, entry) in expected_order.iter().enumerate() {
            rank.entry(entry.as_str()).or_insert(idx);
        }
        let mut indexed: Vec<(usize, usize, NodeId)> = page
            .root_children
            .drain(..)
            .enumerate()
            .map(|(orig_idx, id)| {
                let r = rank
                    .get(id.as_str())
                    .copied()
                    .or_else(|| {
                        nodes
                            .get(&id)
                            .and_then(|n| n.source_id.as_ref())
                            .and_then(|sid| rank.get(sid.as_str()).copied())
                    })
                    .unwrap_or(usize::MAX);
                (r, orig_idx, id)
            })
            .collect();
        indexed.sort_by_key(|item| (item.0, item.1));
        page.root_children = indexed.into_iter().map(|(_, _, id)| id).collect();
        return;
    }

    let all_have_persisted_order_keys = page.root_children.iter().all(|root_id| {
        nodes.get(root_id).is_some_and(|n| {
            !n.order_key.is_empty() && !is_parser_synthesized_order_key(&n.order_key)
        })
    });
    if all_have_persisted_order_keys {
        let mut indexed: Vec<(&str, usize, NodeId)> = page
            .root_children
            .drain(..)
            .enumerate()
            .map(|(orig_idx, id)| {
                let key = nodes.get(&id).map_or("", |n| n.order_key.as_str());
                (key, orig_idx, id)
            })
            .collect();
        indexed.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(&b.1)));
        page.root_children = indexed.into_iter().map(|(_, _, id)| id).collect();
    }
}

fn is_symbol_only_page_alias(alias: &str) -> bool {
    alias.starts_with("ref_")
}

fn collect_page_instanced_component_modules(
    rel_path: &str,
    page_mod: &crate::linker::graph::LoadedModule,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> BTreeSet<String> {
    let mod_aliases = alias_tables.get(rel_path);
    let used_component_paths: Vec<&str> = page_mod
        .parsed
        .uses
        .iter()
        .filter_map(|u| {
            graph
                .modules
                .get(&u.module_path)
                .filter(|m| m.kind == ModuleKind::Component)
                .map(|_| u.module_path.as_str())
        })
        .collect();

    let mut instanced_targets: BTreeSet<String> = BTreeSet::new();
    for node in page_mod.parsed.document.nodes.values() {
        if node.kind != NodeKind::Instance {
            continue;
        }
        let Some(comp_id) = &node.component_id else {
            continue;
        };
        let raw = comp_id.as_str();
        if let Some((prefix, _)) = raw.split_once("::")
            && let Some(target_path) = mod_aliases.and_then(|m| m.get(prefix))
        {
            instanced_targets.insert(target_path.clone());
            continue;
        }
        if let Some((prefix, _)) = raw.split_once('.')
            && let Some(target_path) = mod_aliases.and_then(|m| m.get(prefix))
        {
            instanced_targets.insert(target_path.clone());
            continue;
        }
        for &target_path in &used_component_paths {
            if matches!(
                try_find_component_in_module(target_path, raw, graph),
                Ok(Some(_))
            ) {
                instanced_targets.insert(target_path.to_owned());
            }
        }
    }
    instanced_targets
}

fn collect_packed_module_roots(
    target_mod: &crate::linker::graph::LoadedModule,
    nodes: &BTreeMap<NodeId, NodeRecord>,
) -> Vec<NodeId> {
    let slot_fill_nodes: BTreeSet<&NodeId> = target_mod
        .parsed
        .slot_fills
        .values()
        .flatten()
        .flat_map(|fill| fill.children.iter())
        .collect();
    let mut target_roots: Vec<(&str, NodeId)> = target_mod
        .parsed
        .document
        .nodes
        .values()
        .filter(|n| {
            n.parent.is_none()
                && !slot_fill_nodes.contains(&n.id)
                && nodes
                    .get(&n.id)
                    .is_some_and(|packed| packed.parent.is_none())
        })
        .map(|n| (n.order_key.as_str(), n.id.clone()))
        .collect();
    target_roots.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(&b.1)));
    target_roots.into_iter().map(|(_, id)| id).collect()
}

fn collect_primary_modules(graph: &ProjectGraph) -> Vec<String> {
    if graph.entrypoint == MANIFEST_FILE {
        return graph
            .topo_order
            .iter()
            .filter(|path| {
                graph.modules.get(*path).is_some_and(|m| {
                    matches!(
                        m.kind,
                        ModuleKind::Screen | ModuleKind::Page | ModuleKind::Component
                    )
                })
            })
            .cloned()
            .collect();
    }

    let mut included: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::from([graph.entrypoint.clone()]);
    while let Some(path) = queue.pop_front() {
        if !included.insert(path.clone()) {
            continue;
        }
        if let Some(module) = graph.modules.get(&path)
            && module.kind == ModuleKind::Page
        {
            for use_decl in &module.parsed.uses {
                if let Some(target) = graph.modules.get(&use_decl.module_path)
                    && matches!(
                        target.kind,
                        ModuleKind::Screen | ModuleKind::Page | ModuleKind::Component
                    )
                {
                    queue.push_back(use_decl.module_path.clone());
                }
            }
        }
    }

    graph
        .topo_order
        .iter()
        .filter(|path| included.contains(*path))
        .cloned()
        .collect()
}

fn collect_component_slots(
    comp_module: &crate::linker::graph::LoadedModule,
    comp_root_id: &NodeId,
) -> Vec<(String, Vec<NodeId>)> {
    let mut subtree_ids: Vec<NodeId> = Vec::new();
    let mut visited: BTreeSet<NodeId> = BTreeSet::new();
    let mut queue: VecDeque<NodeId> = VecDeque::from([comp_root_id.clone()]);
    while let Some(id) = queue.pop_front() {
        if !visited.insert(id.clone()) {
            continue;
        }
        subtree_ids.push(id.clone());
        if let Some(node) = comp_module.parsed.document.nodes.get(&id) {
            for child in &node.children {
                queue.push_back(child.clone());
            }
        }
    }

    let mut ordered_names: Vec<String> = Vec::new();
    let mut defaults_by_name: BTreeMap<String, Vec<NodeId>> = BTreeMap::new();

    for id in &subtree_ids {
        if let Some(decls) = comp_module.parsed.slots.get(id) {
            for decl in decls {
                if let Entry::Vacant(entry) = defaults_by_name.entry(decl.name.clone()) {
                    ordered_names.push(decl.name.clone());
                    entry.insert(decl.default_children.clone());
                }
            }
        }
    }

    for id in &subtree_ids {
        let Some(node) = comp_module.parsed.document.nodes.get(id) else {
            continue;
        };
        let Some(slot_name) = &node.slot_name else {
            continue;
        };
        let fallback_defaults = if node.children.is_empty() {
            vec![node.id.clone()]
        } else {
            node.children.clone()
        };
        match defaults_by_name.get_mut(slot_name) {
            Some(existing) if existing.is_empty() => {
                *existing = fallback_defaults;
            }
            Some(_) => {}
            None => {
                ordered_names.push(slot_name.clone());
                defaults_by_name.insert(slot_name.clone(), fallback_defaults);
            }
        }
    }

    ordered_names
        .into_iter()
        .map(|name| {
            let defaults = defaults_by_name.remove(&name).unwrap_or_default();
            (name, defaults)
        })
        .collect()
}

fn merge_module_collections(
    module_path: &str,
    collections: &BTreeMap<String, VariableCollection>,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
    merged: &mut BTreeMap<String, VariableCollection>,
) -> DesignResult<()> {
    for (col_key, col) in collections {
        let mut resolved_col = col.clone();
        for var_def in resolved_col.variables.values_mut() {
            for val in var_def.values_by_mode.values_mut() {
                if let VariableValue::Alias { collection, name } = val {
                    let raw = if collection.starts_with('$') {
                        Some(format!("{collection}.{name}"))
                    } else if collection.is_empty() && !name.is_empty() {
                        Some(name.clone())
                    } else if !collection.is_empty() {
                        let mod_aliases = alias_tables.get(module_path);
                        let collection_is_alias =
                            mod_aliases.is_some_and(|m| m.contains_key(collection.as_str()));
                        let local_col = collections
                            .get(collection.as_str())
                            .or_else(|| collections.values().find(|c| c.name == *collection));
                        if collection_is_alias || local_col.is_none() {
                            Some(format!("{collection}.{name}"))
                        } else if let Some(col_def) = local_col
                            && (col_def.variables.contains_key(name.as_str())
                                || col_def.variables.values().any(|v| v.name == *name))
                        {
                            None
                        } else if name.starts_with('$') || name.contains('.') {
                            Some(name.clone())
                        } else {
                            return Err(DesignError::Link(format!(
                                "unresolved token alias `{collection}.{name}` in `{module_path}`"
                            )));
                        }
                    } else {
                        None
                    };
                    if let Some(raw_ref) = raw {
                        let (c, n) =
                            resolve_token_ref_parts(&raw_ref, module_path, graph, alias_tables)?;
                        *collection = c;
                        *name = n;
                    }
                }
            }
        }

        match merged.entry(col_key.clone()) {
            Entry::Occupied(mut entry) => {
                let existing = entry.get_mut();
                for mode in resolved_col.modes {
                    if !existing.modes.iter().any(|m| m.id == mode.id) {
                        existing.modes.push(mode);
                    }
                }
                for (var_key, var_def) in resolved_col.variables {
                    if let Some(prev) = existing.variables.get(&var_key)
                        && prev != &var_def
                    {
                        return Err(DesignError::Link(format!(
                            "conflicting duplicate token `{col_key}.{var_key}` redefined in `{module_path}`"
                        )));
                    }
                    existing.variables.insert(var_key, var_def);
                }
            }
            Entry::Vacant(entry) => {
                entry.insert(resolved_col);
            }
        }
    }
    Ok(())
}

fn merge_module_styles(
    module_path: &str,
    styles: &BTreeMap<String, SharedStyle>,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
    merged: &mut BTreeMap<String, SharedStyle>,
) -> DesignResult<()> {
    for (style_key, style) in styles {
        let mut resolved_style = style.clone();
        for paint in &mut resolved_style.paints {
            rewrite_paint_tokens(paint, module_path, graph, alias_tables)?;
        }
        if let Some(ts) = &mut resolved_style.text_style {
            rewrite_text_style_tokens(ts, module_path, graph, alias_tables)?;
        }
        match merged.entry(style_key.clone()) {
            Entry::Occupied(entry) => {
                if entry.get() != &resolved_style {
                    return Err(DesignError::Link(format!(
                        "conflicting duplicate style `{style_key}` redefined in `{module_path}`"
                    )));
                }
            }
            Entry::Vacant(entry) => {
                entry.insert(resolved_style);
            }
        }
    }
    Ok(())
}

fn resolve_token_ref(
    raw_ref: &str,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<String> {
    let (col_key, var_key) = resolve_token_ref_parts(raw_ref, module_path, graph, alias_tables)?;
    Ok(format!("{col_key}.{var_key}"))
}

fn resolve_token_ref_parts(
    raw_ref: &str,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<(String, String)> {
    let (had_sigil, body) = match raw_ref.strip_prefix('$') {
        Some(s) => (true, s),
        None => (false, raw_ref),
    };
    if body.is_empty() {
        return Err(DesignError::Link(format!(
            "invalid token reference `{raw_ref}` in `{module_path}`: empty token reference"
        )));
    }
    if let Some((prefix, rest)) = body.split_once('.') {
        if rest.is_empty() {
            return Err(DesignError::Link(format!(
                "invalid token reference `{raw_ref}` in `{module_path}`: empty token name"
            )));
        }
        if let Some(target_path) = alias_tables.get(module_path).and_then(|m| m.get(prefix)) {
            let mut visited = BTreeSet::new();
            let Some((col_key, var_key)) =
                find_token_in_module(target_path, rest, graph, &mut visited)?
            else {
                return Err(DesignError::Link(format!(
                    "unresolved token `{raw_ref}` in `{module_path}`: `{rest}` not found in `{target_path}`"
                )));
            };
            return Ok((col_key, var_key));
        }
        if !had_sigil {
            let mut visited = BTreeSet::new();
            if let Some((col_key, var_key)) =
                find_token_in_module(module_path, body, graph, &mut visited)?
            {
                return Ok((col_key, var_key));
            }
        }
        return Err(DesignError::Link(format!(
            "unknown import alias `{prefix}` in `{module_path}` for token reference `{raw_ref}`"
        )));
    }

    if !had_sigil {
        let mut visited = BTreeSet::new();
        if let Some((col_key, var_key)) =
            find_token_in_module(module_path, body, graph, &mut visited)?
        {
            return Ok((col_key, var_key));
        }
    }
    Err(DesignError::Link(format!(
        "invalid token reference `{raw_ref}` in `{module_path}`: expected `$alias.token`"
    )))
}

pub(crate) fn strip_collection_prefix<'a>(s: &'a str, col: &str) -> Option<&'a str> {
    if col.is_empty() {
        return None;
    }
    s.strip_prefix(col)
        .and_then(|tail| tail.strip_prefix('.').or_else(|| tail.strip_prefix('/')))
        .filter(|rest| !rest.is_empty())
}

fn find_token_in_module(
    target_path: &str,
    rest: &str,
    graph: &ProjectGraph,
    visited: &mut BTreeSet<String>,
) -> DesignResult<Option<(String, String)>> {
    if !visited.insert(target_path.to_owned()) {
        return Ok(None);
    }
    let Some(target_module) = graph.modules.get(target_path) else {
        return Ok(None);
    };

    let mut prefix_candidates: Vec<(usize, &str, &VariableCollection, &str)> = Vec::new();
    for (col_key, col) in &target_module.parsed.document.collections {
        if let Some(var_part) = strip_collection_prefix(rest, col_key.as_str()) {
            prefix_candidates.push((col_key.len(), col_key.as_str(), col, var_part));
        }
        if col.name != *col_key
            && let Some(var_part) = strip_collection_prefix(rest, col.name.as_str())
        {
            prefix_candidates.push((col.name.len(), col_key.as_str(), col, var_part));
        }
    }
    prefix_candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    for (_, col_key, col, var_part) in prefix_candidates {
        if col.variables.contains_key(var_part) {
            return Ok(Some((col_key.to_owned(), var_part.to_owned())));
        }
        if let Some((vk, _)) = col.variables.iter().find(|(_, v)| v.name == var_part) {
            return Ok(Some((col_key.to_owned(), vk.clone())));
        }
    }

    let mut direct_matches: Vec<(String, String)> = Vec::new();
    for (col_key, col) in &target_module.parsed.document.collections {
        if col.variables.contains_key(rest) {
            direct_matches.push((col_key.clone(), rest.to_owned()));
        } else if let Some((vk, _)) = col.variables.iter().find(|(_, v)| v.name == rest) {
            direct_matches.push((col_key.clone(), vk.clone()));
        }
    }
    if direct_matches.len() == 1 {
        return Ok(direct_matches.into_iter().next());
    }
    if direct_matches.len() > 1 {
        return Err(DesignError::Link(format!(
            "ambiguous token `{rest}` in `{target_path}` matches multiple collections"
        )));
    }

    if target_module.kind == ModuleKind::Token {
        let mut transitive_matches: Vec<(String, String)> = Vec::new();
        for use_decl in &target_module.parsed.uses {
            if let Some(found) = find_token_in_module(&use_decl.module_path, rest, graph, visited)?
            {
                transitive_matches.push(found);
            }
        }
        if transitive_matches.len() == 1 {
            return Ok(transitive_matches.into_iter().next());
        }
        if transitive_matches.len() > 1 {
            return Err(DesignError::Link(format!(
                "ambiguous re-exported token `{rest}` in `{target_path}`"
            )));
        }
    }

    Ok(None)
}

fn find_local_style_in_module(
    module_path: &str,
    style_name: &str,
    graph: &ProjectGraph,
) -> Option<String> {
    let module = graph.modules.get(module_path)?;
    if module.parsed.document.styles.contains_key(style_name) {
        return Some(style_name.to_owned());
    }
    module
        .parsed
        .document
        .styles
        .iter()
        .find(|(_, s)| s.name == style_name)
        .map(|(key, _)| key.clone())
}

fn find_style_in_module(
    target_path: &str,
    style_name: &str,
    graph: &ProjectGraph,
    visited: &mut BTreeSet<String>,
) -> DesignResult<Option<String>> {
    if !visited.insert(target_path.to_owned()) {
        return Ok(None);
    }
    let Some(target_module) = graph.modules.get(target_path) else {
        return Ok(None);
    };
    if target_module
        .parsed
        .document
        .styles
        .contains_key(style_name)
    {
        return Ok(Some(style_name.to_owned()));
    }
    if let Some((key, _)) = target_module
        .parsed
        .document
        .styles
        .iter()
        .find(|(_, s)| s.name == style_name)
    {
        return Ok(Some(key.clone()));
    }
    if target_module.kind == ModuleKind::Token {
        let mut transitive_matches: Vec<String> = Vec::new();
        for use_decl in &target_module.parsed.uses {
            if let Some(found) =
                find_style_in_module(&use_decl.module_path, style_name, graph, visited)?
            {
                transitive_matches.push(found);
            }
        }
        transitive_matches.sort();
        transitive_matches.dedup();
        if transitive_matches.len() == 1 {
            return Ok(transitive_matches.into_iter().next());
        }
        if transitive_matches.len() > 1 {
            return Err(DesignError::Link(format!(
                "ambiguous re-exported style `{style_name}` in `{target_path}`"
            )));
        }
    }
    Ok(None)
}

fn resolve_style_ref(
    raw_ref: &str,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<String> {
    let (had_sigil, body) = match raw_ref.strip_prefix('@') {
        Some(s) => (true, s),
        None => (false, raw_ref),
    };
    if body.is_empty() {
        return Err(DesignError::Link(format!(
            "invalid style reference `{raw_ref}` in `{module_path}`: empty style reference"
        )));
    }
    if let Some((prefix, style_name)) = body.split_once('.') {
        if style_name.is_empty() {
            return Err(DesignError::Link(format!(
                "invalid style reference `{raw_ref}` in `{module_path}`: empty style name"
            )));
        }
        if let Some(target_path) = alias_tables.get(module_path).and_then(|m| m.get(prefix)) {
            if !graph.modules.contains_key(target_path) {
                return Err(DesignError::Link(format!(
                    "imported module `{target_path}` not loaded for style reference `{raw_ref}`"
                )));
            }
            let mut visited = BTreeSet::new();
            let Some(style_key) =
                find_style_in_module(target_path, style_name, graph, &mut visited)?
            else {
                return Err(DesignError::Link(format!(
                    "unresolved style `{raw_ref}` in `{module_path}`: `{style_name}` not found in `{target_path}`"
                )));
            };
            return Ok(style_key);
        }
        if !had_sigil && let Some(local_key) = find_local_style_in_module(module_path, body, graph)
        {
            return Ok(local_key);
        }
        return Err(DesignError::Link(format!(
            "unknown import alias `{prefix}` in `{module_path}` for style reference `{raw_ref}`"
        )));
    }

    if !had_sigil && let Some(local_key) = find_local_style_in_module(module_path, body, graph) {
        return Ok(local_key);
    }
    Err(DesignError::Link(format!(
        "invalid style reference `{raw_ref}` in `{module_path}`: expected `@alias.style`"
    )))
}

fn resolve_component_target(
    raw_ref: &str,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<(String, NodeId)> {
    if let Some((alias, target)) = raw_ref.split_once("::") {
        let target_path = alias_tables
            .get(module_path)
            .and_then(|m| m.get(alias))
            .ok_or_else(|| {
                DesignError::Link(format!(
                    "unknown import alias `{alias}` in `{module_path}` for component `{raw_ref}`"
                ))
            })?;
        let comp_id = find_component_in_module(target_path, target, graph, raw_ref, module_path)?;
        return Ok((target_path.clone(), comp_id));
    }

    if let Some((prefix, target)) = raw_ref.split_once('.') {
        if let Some(target_path) = alias_tables.get(module_path).and_then(|m| m.get(prefix)) {
            let comp_id =
                find_component_in_module(target_path, target, graph, raw_ref, module_path)?;
            return Ok((target_path.clone(), comp_id));
        }
        if let Some(local_id) = try_find_component_in_module(module_path, raw_ref, graph)? {
            return Ok((module_path.to_owned(), local_id));
        }
        return Err(DesignError::Link(format!(
            "unresolved component `{raw_ref}` in `{module_path}`: unknown alias `{prefix}` and no matching local component"
        )));
    }

    let comp_id = find_component_in_module(module_path, raw_ref, graph, raw_ref, module_path)?;
    Ok((module_path.to_owned(), comp_id))
}

fn find_component_in_module(
    target_path: &str,
    target: &str,
    graph: &ProjectGraph,
    raw_ref: &str,
    caller_path: &str,
) -> DesignResult<NodeId> {
    try_find_component_in_module(target_path, target, graph)?.ok_or_else(|| {
        DesignError::Link(format!(
            "unresolved component `{raw_ref}` in `{caller_path}`: `{target}` not found in `{target_path}`"
        ))
    })
}

fn try_find_component_in_module(
    target_path: &str,
    target: &str,
    graph: &ProjectGraph,
) -> DesignResult<Option<NodeId>> {
    let Some(module) = graph.modules.get(target_path) else {
        return Ok(None);
    };
    let nodes = &module.parsed.document.nodes;

    if let Some(node) = nodes.get(&NodeId::new(target)) {
        if !matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet) {
            return Err(DesignError::Link(format!(
                "component target `{target}` in `{target_path}` is {:?}, expected Component or ComponentSet",
                node.kind
            )));
        }
        return Ok(Some(node.id.clone()));
    }

    if let Some(node) = nodes
        .values()
        .find(|n| n.source_id.as_ref().is_some_and(|s| s.as_str() == target))
    {
        if !matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet) {
            return Err(DesignError::Link(format!(
                "component target `{target}` in `{target_path}` is {:?}, expected Component or ComponentSet",
                node.kind
            )));
        }
        return Ok(Some(node.id.clone()));
    }

    let name_matches: Vec<&NodeRecord> = nodes.values().filter(|n| n.name == target).collect();
    if name_matches.is_empty() {
        return Ok(None);
    }
    let comp_matches: Vec<&NodeRecord> = name_matches
        .iter()
        .copied()
        .filter(|n| matches!(n.kind, NodeKind::Component | NodeKind::ComponentSet))
        .collect();
    match comp_matches.len() {
        1 => Ok(Some(comp_matches[0].id.clone())),
        0 => Err(DesignError::Link(format!(
            "component target `{target}` in `{target_path}` is {:?}, expected Component or ComponentSet",
            name_matches[0].kind
        ))),
        _ => Err(DesignError::Link(format!(
            "ambiguous component name `{target}` in `{target_path}`"
        ))),
    }
}

fn rewrite_node_refs(
    node: &mut NodeRecord,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<()> {
    for val in node.variable_bindings.fields.values_mut() {
        *val = resolve_token_ref(val, module_path, graph, alias_tables)?;
    }
    for paint in &mut node.fills {
        rewrite_paint_tokens(paint, module_path, graph, alias_tables)?;
    }
    for stroke in &mut node.strokes {
        rewrite_paint_tokens(&mut stroke.paint, module_path, graph, alias_tables)?;
    }
    if let Some(text) = &mut node.text {
        rewrite_text_style_tokens(&mut text.default_style, module_path, graph, alias_tables)?;
        for run in &mut text.runs {
            rewrite_text_style_tokens(&mut run.style, module_path, graph, alias_tables)?;
        }
    }
    for ov in &mut node.instance_overrides {
        if let OverrideValue::Fills(paints) = &mut ov.value {
            for paint in paints {
                rewrite_paint_tokens(paint, module_path, graph, alias_tables)?;
            }
        }
    }
    for style_val in node.style_refs.values_mut() {
        *style_val = resolve_style_ref(style_val, module_path, graph, alias_tables)?;
    }
    Ok(())
}

fn rewrite_paint_tokens(
    paint: &mut Paint,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<()> {
    match &mut paint.kind {
        PaintKind::Solid { token_ref, .. } => {
            if let Some(tok) = token_ref {
                *tok = resolve_token_ref(tok, module_path, graph, alias_tables)?;
            }
        }
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = &mut stop.token_ref {
                    *tok = resolve_token_ref(tok, module_path, graph, alias_tables)?;
                }
            }
        }
        PaintKind::Image { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video { .. }
        | PaintKind::Custom { .. } => {}
    }
    Ok(())
}

fn rewrite_text_style_tokens(
    style: &mut TextStyle,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<()> {
    if let Some(tok) = &mut style.color_token {
        *tok = resolve_token_ref(tok, module_path, graph, alias_tables)?;
    }
    Ok(())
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
