use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    AkDesignDocument, ModuleKind, NodeId, NodeRecord, OverrideValue, Paint, PaintKind,
    ParsedModule, SourceId, SplitProject, WireGuid,
};
use crate::linker::strip_collection_prefix;
use crate::split_io::disambiguate_filename;
use crate::split_io::split_import::{
    has_extracted_ancestor_checked, has_extracted_component_ancestor_checked,
    should_extract_component_checked,
};

pub(super) struct ProjectIndex {
    pub node_id_to_module: BTreeMap<NodeId, String>,
    pub source_id_to_module: BTreeMap<SourceId, String>,
    pub wire_guid_to_module: BTreeMap<WireGuid, String>,
    pub page_id_to_module: BTreeMap<NodeId, String>,
    pub page_name_to_module: BTreeMap<String, String>,
    pub collection_to_module: BTreeMap<String, String>,
    pub style_to_module: BTreeMap<String, String>,
    pub token_modules: Vec<String>,
    pub page_modules: Vec<String>,
}

pub(super) struct SyncRouter<'a> {
    pub edited_doc: &'a AkDesignDocument,
    pub updated_modules: &'a mut BTreeMap<String, ParsedModule>,
    pub assigned_module: &'a mut BTreeMap<NodeId, String>,
    pub default_page_module: Option<String>,
    pub used_screen_names: BTreeSet<String>,
    pub used_component_names: BTreeSet<String>,
    pub used_page_names: BTreeSet<String>,
    pub preservation_ref: Option<String>,
    pub max_ast_depth: usize,
}

impl SyncRouter<'_> {
    pub(super) fn should_extract_component(&self, node_id: &NodeId) -> DesignResult<bool> {
        should_extract_component_checked(self.edited_doc, node_id, self.max_ast_depth)
    }

    pub(super) fn has_extracted_component_ancestor(&self, node_id: &NodeId) -> DesignResult<bool> {
        has_extracted_component_ancestor_checked(self.edited_doc, node_id, self.max_ast_depth)
    }

    pub(super) fn has_extracted_ancestor(&self, node_id: &NodeId) -> DesignResult<bool> {
        has_extracted_ancestor_checked(self.edited_doc, node_id, self.max_ast_depth)
    }

    pub(super) fn ensure_default_page_module(&mut self) -> String {
        if let Some(existing) = &self.default_page_module {
            return existing.clone();
        }
        let kebab = disambiguate_filename("main", &mut self.used_page_names);
        let rel_path = format!("pages/{kebab}.akdesign");
        self.updated_modules.insert(
            rel_path.clone(),
            new_empty_module(
                ModuleKind::Page,
                &rel_path,
                self.edited_doc,
                self.preservation_ref.clone(),
            ),
        );
        self.default_page_module = Some(rel_path.clone());
        rel_path
    }

    pub(super) fn allocate_screen_module(&mut self, node: &NodeRecord) -> String {
        let label = if node.name.trim().is_empty() {
            node.id.as_str()
        } else {
            node.name.as_str()
        };
        let kebab = disambiguate_filename(label, &mut self.used_screen_names);
        let rel_path = format!("screens/{kebab}.akdesign");
        self.updated_modules.insert(
            rel_path.clone(),
            new_empty_module(
                ModuleKind::Screen,
                &rel_path,
                self.edited_doc,
                self.preservation_ref.clone(),
            ),
        );
        rel_path
    }

    pub(super) fn allocate_component_module(&mut self, node: &NodeRecord) -> String {
        let label = if node.name.trim().is_empty() {
            node.id.as_str()
        } else {
            node.name.as_str()
        };
        let kebab = disambiguate_filename(label, &mut self.used_component_names);
        let rel_path = format!("components/{kebab}.akdesign");
        self.updated_modules.insert(
            rel_path.clone(),
            new_empty_module(
                ModuleKind::Component,
                &rel_path,
                self.edited_doc,
                self.preservation_ref.clone(),
            ),
        );
        rel_path
    }

    pub(super) fn route_descendant(
        &mut self,
        node_id: &NodeId,
        visiting: &mut BTreeSet<NodeId>,
    ) -> DesignResult<String> {
        if visiting.len() > self.max_ast_depth {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: visiting.len() as u64,
                max: self.max_ast_depth as u64,
            });
        }
        if let Some(existing) = self.assigned_module.get(node_id) {
            return Ok(existing.clone());
        }
        if !visiting.insert(node_id.clone()) {
            return Ok(self.ensure_default_page_module());
        }

        let target = if let Some(node) = self.edited_doc.nodes.get(node_id)
            && let Some(parent_id) = &node.parent
            && self.edited_doc.nodes.contains_key(parent_id)
        {
            self.route_descendant(parent_id, visiting)?
        } else {
            self.ensure_default_page_module()
        };

        visiting.remove(node_id);
        self.assigned_module.insert(node_id.clone(), target.clone());
        Ok(target)
    }
}

pub(super) fn build_project_index(project: &SplitProject) -> ProjectIndex {
    let mut index = ProjectIndex {
        node_id_to_module: BTreeMap::new(),
        source_id_to_module: BTreeMap::new(),
        wire_guid_to_module: BTreeMap::new(),
        page_id_to_module: BTreeMap::new(),
        page_name_to_module: BTreeMap::new(),
        collection_to_module: BTreeMap::new(),
        style_to_module: BTreeMap::new(),
        token_modules: Vec::new(),
        page_modules: Vec::new(),
    };

    for (rel_path, module) in &project.modules {
        if module.kind == ModuleKind::Token || rel_path.starts_with("tokens/") {
            index.token_modules.push(rel_path.clone());
        }
        if module.kind == ModuleKind::Page || rel_path.starts_with("pages/") {
            index.page_modules.push(rel_path.clone());
        }
        for page in &module.document.pages {
            index
                .page_id_to_module
                .entry(page.id.clone())
                .or_insert_with(|| rel_path.clone());
            if !page.name.is_empty() {
                index
                    .page_name_to_module
                    .entry(page.name.clone())
                    .or_insert_with(|| rel_path.clone());
            }
        }
        for (node_id, node) in &module.document.nodes {
            index
                .node_id_to_module
                .entry(node_id.clone())
                .or_insert_with(|| rel_path.clone());
            if let Some(sid) = &node.source_id {
                index
                    .source_id_to_module
                    .entry(sid.clone())
                    .or_insert_with(|| rel_path.clone());
            }
            if let Some(wg) = node.wire_guid {
                index
                    .wire_guid_to_module
                    .entry(wg)
                    .or_insert_with(|| rel_path.clone());
            }
            if let Some(wg) = project
                .preservation
                .as_deref()
                .and_then(|p| p.source_to_wire.get(node_id).copied())
            {
                index
                    .wire_guid_to_module
                    .entry(wg)
                    .or_insert_with(|| rel_path.clone());
            }
        }
        for coll_name in module.document.collections.keys() {
            index
                .collection_to_module
                .entry(coll_name.clone())
                .or_insert_with(|| rel_path.clone());
        }
        for style_name in module.document.styles.keys() {
            index
                .style_to_module
                .entry(style_name.clone())
                .or_insert_with(|| rel_path.clone());
        }
    }

    index
}

pub(super) fn collect_used_stems(
    prefix: &str,
    project: &SplitProject,
    existing_digests: &BTreeMap<String, FileDigest>,
) -> BTreeSet<String> {
    let mut used = BTreeSet::new();
    for path in project.modules.keys().chain(existing_digests.keys()) {
        if let Some(rest) = path.strip_prefix(prefix)
            && let Some(stem) = rest.strip_suffix(".akdesign")
            && !stem.contains('/')
        {
            used.insert(stem.to_owned());
        }
    }
    used
}

pub(super) fn new_empty_module(
    kind: ModuleKind,
    rel_path: &str,
    doc: &AkDesignDocument,
    preservation_ref: Option<String>,
) -> ParsedModule {
    ParsedModule {
        kind,
        rel_path: rel_path.to_owned(),
        uses: Vec::new(),
        slots: BTreeMap::new(),
        slot_fills: BTreeMap::new(),
        document: AkDesignDocument {
            name: doc.name.clone(),
            version: doc.version,
            color_profile: doc.color_profile,
            ..Default::default()
        },
        spans: BTreeMap::new(),
        preservation_ref,
    }
}

pub(super) struct TokenModuleIndex {
    collection_to_mod: BTreeMap<String, String>,
    collection_vars: BTreeMap<(String, String), String>,
    var_to_mod: BTreeMap<String, Option<String>>,
    style_to_mod: BTreeMap<String, String>,
    fallback_token_mod: Option<String>,
}

impl TokenModuleIndex {
    pub(super) fn from_modules(modules: &BTreeMap<String, ParsedModule>) -> Self {
        let mut index = Self {
            collection_to_mod: BTreeMap::new(),
            collection_vars: BTreeMap::new(),
            var_to_mod: BTreeMap::new(),
            style_to_mod: BTreeMap::new(),
            fallback_token_mod: None,
        };
        for (rel_path, module) in modules {
            if module.kind != ModuleKind::Token {
                continue;
            }
            if index.fallback_token_mod.is_none() {
                index.fallback_token_mod = Some(rel_path.clone());
            }
            for (col_key, col) in &module.document.collections {
                index
                    .collection_to_mod
                    .entry(col_key.clone())
                    .or_insert_with(|| rel_path.clone());
                if !col.name.is_empty() {
                    index
                        .collection_to_mod
                        .entry(col.name.clone())
                        .or_insert_with(|| rel_path.clone());
                }
                for (var_key, var_def) in &col.variables {
                    index
                        .collection_vars
                        .entry((col_key.clone(), var_key.clone()))
                        .or_insert_with(|| rel_path.clone());
                    if !col.name.is_empty() {
                        index
                            .collection_vars
                            .entry((col.name.clone(), var_key.clone()))
                            .or_insert_with(|| rel_path.clone());
                    }
                    if !var_def.name.is_empty() {
                        index
                            .collection_vars
                            .entry((col_key.clone(), var_def.name.clone()))
                            .or_insert_with(|| rel_path.clone());
                        if !col.name.is_empty() {
                            index
                                .collection_vars
                                .entry((col.name.clone(), var_def.name.clone()))
                                .or_insert_with(|| rel_path.clone());
                        }
                    }
                    record_bare_var(&mut index.var_to_mod, var_key, rel_path);
                    if !var_def.name.is_empty() && var_def.name != *var_key {
                        record_bare_var(&mut index.var_to_mod, &var_def.name, rel_path);
                    }
                }
            }
            for (style_key, style) in &module.document.styles {
                index
                    .style_to_mod
                    .entry(style_key.clone())
                    .or_insert_with(|| rel_path.clone());
                if !style.name.is_empty() {
                    index
                        .style_to_mod
                        .entry(style.name.clone())
                        .or_insert_with(|| rel_path.clone());
                }
            }
        }
        index
    }

    fn lookup_exact_collection_var(&self, candidate: &str) -> Option<&str> {
        let mut best: Option<(usize, &str)> = None;
        for col_key in self.collection_to_mod.keys() {
            if col_key.is_empty() {
                continue;
            }
            let Some(var_part) = strip_collection_prefix(candidate, col_key.as_str()) else {
                continue;
            };
            if let Some(exact_mod) = self
                .collection_vars
                .get(&(col_key.clone(), var_part.to_owned()))
                && best.is_none_or(|(len, _)| col_key.len() > len)
            {
                best = Some((col_key.len(), exact_mod.as_str()));
            }
        }
        best.map(|(_, path)| path)
    }

    fn lookup_canonical_token(&self, candidate: &str) -> Option<&str> {
        if let Some(exact) = self.lookup_exact_collection_var(candidate) {
            return Some(exact);
        }
        if let Some(Some(path)) = self.var_to_mod.get(candidate) {
            return Some(path.as_str());
        }
        None
    }
}

fn record_bare_var(
    var_to_mod: &mut BTreeMap<String, Option<String>>,
    var_name: &str,
    rel_path: &str,
) {
    match var_to_mod.entry(var_name.to_owned()) {
        Entry::Vacant(e) => {
            e.insert(Some(rel_path.to_owned()));
        }
        Entry::Occupied(mut e) => {
            if e.get()
                .as_deref()
                .is_some_and(|existing| existing != rel_path)
            {
                e.insert(None);
            }
        }
    }
}

pub(super) fn resolve_token_ref_target(
    raw: &str,
    existing_alias_to_path: &BTreeMap<String, String>,
    token_index: &TokenModuleIndex,
) -> (String, Option<String>) {
    let clean = raw.strip_prefix('$').unwrap_or(raw);
    if clean.is_empty() {
        return (String::new(), None);
    }
    if let Some(path) = token_index.lookup_exact_collection_var(clean) {
        return (clean.to_owned(), Some(path.to_owned()));
    }
    if let Some((prefix, rest)) = clean.split_once('.')
        && let Some(alias_path) = existing_alias_to_path.get(prefix)
    {
        if let Some(found) = token_index.lookup_exact_collection_var(rest) {
            return (rest.to_owned(), Some(found.to_owned()));
        }
        if let Some(Some(found)) = token_index.var_to_mod.get(rest)
            && found == alias_path
        {
            return (rest.to_owned(), Some(found.clone()));
        }
        if alias_path.starts_with("tokens/") {
            return (rest.to_owned(), Some(alias_path.clone()));
        }
    }
    if let Some(found) = token_index.lookup_canonical_token(clean) {
        return (clean.to_owned(), Some(found.to_owned()));
    }
    (clean.to_owned(), None)
}

pub(super) fn resolve_style_ref_target(
    raw: &str,
    existing_alias_to_path: &BTreeMap<String, String>,
    token_index: &TokenModuleIndex,
) -> (String, Option<String>) {
    let clean = raw.strip_prefix('@').unwrap_or(raw);
    if clean.is_empty() {
        return (String::new(), None);
    }
    if let Some(path) = token_index.style_to_mod.get(clean) {
        return (clean.to_owned(), Some(path.clone()));
    }
    if let Some((prefix, rest)) = clean.split_once('.')
        && let Some(alias_path) = existing_alias_to_path.get(prefix)
    {
        if let Some(found) = token_index.style_to_mod.get(rest)
            && found == alias_path
        {
            return (rest.to_owned(), Some(found.clone()));
        }
        if alias_path.starts_with("tokens/") {
            return (rest.to_owned(), Some(alias_path.clone()));
        }
    }
    (clean.to_owned(), None)
}

pub(super) fn collect_paint_token_modules(
    paint: &Paint,
    existing_alias_to_path: &BTreeMap<String, String>,
    token_index: &TokenModuleIndex,
    rel_path: &str,
    needed_paths: &mut BTreeSet<String>,
) {
    match &paint.kind {
        PaintKind::Solid {
            token_ref: Some(tok),
            ..
        } => {
            if let (_, Some(def_mod)) =
                resolve_token_ref_target(tok, existing_alias_to_path, token_index)
                && def_mod != rel_path
            {
                needed_paths.insert(def_mod);
            }
        }
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = &stop.token_ref
                    && let (_, Some(def_mod)) =
                        resolve_token_ref_target(tok, existing_alias_to_path, token_index)
                    && def_mod != rel_path
                {
                    needed_paths.insert(def_mod);
                }
            }
        }
        PaintKind::Solid {
            token_ref: None, ..
        }
        | PaintKind::Image { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video { .. }
        | PaintKind::Custom { .. } => {}
    }
}

pub(super) fn collect_node_token_and_style_modules(
    node: &NodeRecord,
    existing_alias_to_path: &BTreeMap<String, String>,
    token_index: &TokenModuleIndex,
    rel_path: &str,
    needed_paths: &mut BTreeSet<String>,
) {
    for val in node.variable_bindings.fields.values() {
        if let (_, Some(def_mod)) =
            resolve_token_ref_target(val, existing_alias_to_path, token_index)
            && def_mod != rel_path
        {
            needed_paths.insert(def_mod);
        }
    }
    for paint in &node.fills {
        collect_paint_token_modules(
            paint,
            existing_alias_to_path,
            token_index,
            rel_path,
            needed_paths,
        );
    }
    for stroke in &node.strokes {
        collect_paint_token_modules(
            &stroke.paint,
            existing_alias_to_path,
            token_index,
            rel_path,
            needed_paths,
        );
    }
    if let Some(text) = &node.text {
        if let Some(tok) = &text.default_style.color_token
            && let (_, Some(def_mod)) =
                resolve_token_ref_target(tok, existing_alias_to_path, token_index)
            && def_mod != rel_path
        {
            needed_paths.insert(def_mod);
        }
        for run in &text.runs {
            if let Some(tok) = &run.style.color_token
                && let (_, Some(def_mod)) =
                    resolve_token_ref_target(tok, existing_alias_to_path, token_index)
                && def_mod != rel_path
            {
                needed_paths.insert(def_mod);
            }
        }
    }
    for ov in &node.instance_overrides {
        if let OverrideValue::Fills(paints) = &ov.value {
            for paint in paints {
                collect_paint_token_modules(
                    paint,
                    existing_alias_to_path,
                    token_index,
                    rel_path,
                    needed_paths,
                );
            }
        }
    }
    for col_name in node.pinned_modes.keys() {
        if let Some(def_mod) = token_index
            .collection_to_mod
            .get(col_name)
            .or(token_index.fallback_token_mod.as_ref())
            && def_mod != rel_path
        {
            needed_paths.insert(def_mod.clone());
        }
    }
    for style_val in node.style_refs.values() {
        if let (_, Some(def_mod)) =
            resolve_style_ref_target(style_val, existing_alias_to_path, token_index)
            && def_mod != rel_path
        {
            needed_paths.insert(def_mod);
        }
    }
}
