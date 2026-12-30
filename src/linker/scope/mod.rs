//! File-scoped node id rewriting pass for multi-file project linking and sync-back.

mod localize;
mod references;

use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    NodeId, ParsedModule, PreservedFigData, ProjectManifest, is_file_reference, node_address,
    scoped_id, split_address,
};
use crate::linker::graph::{LoadedModule, is_synthetic_default_page};

pub(crate) use localize::{
    LocalizeReport, doc_has_scoped_ids, localize_modules, localize_selected_modules,
};
use references::{has_resolvable_address, rewrite_manifest, rewrite_module};

/// Scoped copies of a project's modules and manifest with globally unique node ids.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Scoped {
    pub(crate) modules: BTreeMap<String, ParsedModule>,
    pub(crate) manifest: ProjectManifest,
}

/// Read-only index built over original un-scoped modules to compute and apply scoped ids.
pub(super) struct ScopeIndex<'a> {
    pub(super) modules: BTreeMap<&'a str, &'a ParsedModule>,
    pub(super) declaring_files: BTreeMap<&'a str, Vec<&'a str>>,
    pub(super) page_declaring_files: BTreeMap<&'a str, Vec<&'a str>>,
    pub(super) renames: BTreeMap<&'a str, BTreeMap<&'a str, NodeId>>,
    pub(super) alias_tables: BTreeMap<&'a str, BTreeMap<&'a str, &'a str>>,
}

impl<'a> ScopeIndex<'a> {
    pub(super) fn rename_in(&self, rel_path: &str, local: &str) -> Option<&NodeId> {
        self.renames.get(rel_path)?.get(local)
    }

    pub(super) fn final_id(&self, rel_path: &str, local: &str) -> NodeId {
        self.rename_in(rel_path, local)
            .cloned()
            .unwrap_or_else(|| NodeId::new(local))
    }

    pub(super) fn has_alias(&self, rel_path: &str, alias: &str) -> bool {
        self.alias_tables
            .get(rel_path)
            .is_some_and(|table| table.contains_key(alias))
    }

    pub(super) fn alias_target(&self, rel_path: &str, alias: &str) -> Option<&'a str> {
        self.alias_tables
            .get(rel_path)
            .and_then(|table| table.get(alias).copied())
    }

    pub(super) fn declares_id(&self, rel_path: &str, local: &str) -> bool {
        self.declaring_files
            .get(local)
            .is_some_and(|files| files.contains(&rel_path))
    }

    pub(super) fn declares_page(&self, rel_path: &str, local: &str) -> bool {
        self.page_declaring_files
            .get(local)
            .is_some_and(|files| files.contains(&rel_path))
    }

    pub(super) fn is_known_address(&self, raw: &str) -> bool {
        let Some((path, local)) = split_address(raw) else {
            return false;
        };
        self.declares_id(path, local)
    }
}

/// Rewrites colliding local node ids across `modules` and `manifest` into file-scoped ids, returning `None` when no scoping or address resolution is needed.
pub(crate) fn scope_modules(
    modules: &BTreeMap<String, ParsedModule>,
    manifest: &ProjectManifest,
    preservation: Option<&PreservedFigData>,
) -> DesignResult<Option<Scoped>> {
    let borrowed: BTreeMap<&str, &ParsedModule> = modules
        .iter()
        .map(|(path, module)| (path.as_str(), module))
        .collect();
    scope_borrowed_modules(borrowed, manifest, preservation)
}

/// Variant of [`scope_modules`] over [`LoadedModule`] maps that avoids cloning modules when no scoping is needed.
pub(crate) fn scope_loaded_modules(
    modules: &BTreeMap<String, LoadedModule>,
    manifest: &ProjectManifest,
    preservation: Option<&PreservedFigData>,
) -> DesignResult<Option<Scoped>> {
    let borrowed: BTreeMap<&str, &ParsedModule> = modules
        .iter()
        .map(|(path, loaded)| (path.as_str(), &loaded.parsed))
        .collect();
    scope_borrowed_modules(borrowed, manifest, preservation)
}

fn scope_borrowed_modules<'a>(
    modules: BTreeMap<&'a str, &'a ParsedModule>,
    manifest: &ProjectManifest,
    preservation: Option<&PreservedFigData>,
) -> DesignResult<Option<Scoped>> {
    let mut declaring_files: BTreeMap<&'a str, Vec<&'a str>> = BTreeMap::new();
    let mut page_declaring_files: BTreeMap<&'a str, Vec<&'a str>> = BTreeMap::new();
    let mut alias_tables: BTreeMap<&'a str, BTreeMap<&'a str, &'a str>> = BTreeMap::new();

    for (&rel_path, parsed) in &modules {
        let mut aliases = BTreeMap::new();
        for use_decl in &parsed.uses {
            aliases.insert(use_decl.alias.as_str(), use_decl.module_path.as_str());
        }
        alias_tables.insert(rel_path, aliases);

        for page in &parsed.document.pages {
            if is_synthetic_default_page(parsed, page) {
                continue;
            }
            push_unique(
                page_declaring_files.entry(page.id.as_str()).or_default(),
                rel_path,
            );
            push_unique(
                declaring_files.entry(page.id.as_str()).or_default(),
                rel_path,
            );
        }
        for node_id in parsed.document.nodes.keys() {
            push_unique(
                declaring_files.entry(node_id.as_str()).or_default(),
                rel_path,
            );
        }
    }

    let mut renames: BTreeMap<&'a str, BTreeMap<&'a str, NodeId>> = BTreeMap::new();
    for (&local, files) in &declaring_files {
        if files.len() <= 1 {
            continue;
        }
        if is_file_reference(local) {
            return Err(DesignError::Link(format!(
                "duplicate .fig node id `{local}` defined in {} (Figma wire ids cannot be file-scoped; rename one)",
                format_file_list(files)
            )));
        }
        if is_known_to_sidecar(preservation, local) {
            let preserved_owners: Vec<&str> = files
                .iter()
                .copied()
                .filter(|path| {
                    modules
                        .get(path)
                        .is_some_and(|parsed| parsed.preservation_ref.is_some())
                })
                .collect();
            if preserved_owners.len() != 1 {
                let reason = if preserved_owners.is_empty() {
                    "no declaring module has a `preservation` reference".to_owned()
                } else {
                    format!(
                        "multiple declaring modules have a `preservation` reference ({})",
                        format_file_list(&preserved_owners)
                    )
                };
                return Err(DesignError::Link(format!(
                    "node id `{local}` is tracked by the preservation sidecar and declared in {} ({reason}); rename one of the conflicting nodes",
                    format_file_list(files)
                )));
            }
            let owner = preserved_owners[0];
            for &path in files {
                if path != owner {
                    renames
                        .entry(path)
                        .or_default()
                        .insert(local, scoped_id(local, path));
                }
            }
            continue;
        }
        for &path in files {
            renames
                .entry(path)
                .or_default()
                .insert(local, scoped_id(local, path));
        }
    }

    let index = ScopeIndex {
        modules,
        declaring_files,
        page_declaring_files,
        renames,
        alias_tables,
    };

    if index.renames.is_empty() && !has_resolvable_address(&index, manifest) {
        return Ok(None);
    }

    let mut scoped_modules: BTreeMap<String, ParsedModule> = BTreeMap::new();
    for (&rel_path, &orig) in &index.modules {
        let mut cloned = orig.clone();
        rewrite_module(rel_path, &mut cloned, &index)?;
        scoped_modules.insert(rel_path.to_owned(), cloned);
    }
    let mut scoped_manifest = manifest.clone();
    rewrite_manifest(&mut scoped_manifest, &index)?;

    Ok(Some(Scoped {
        modules: scoped_modules,
        manifest: scoped_manifest,
    }))
}

fn push_unique<'a>(list: &mut Vec<&'a str>, value: &'a str) {
    if list.last().copied() != Some(value) && !list.contains(&value) {
        list.push(value);
    }
}

fn is_known_to_sidecar(preservation: Option<&PreservedFigData>, local: &str) -> bool {
    let Some(preserved) = preservation else {
        return false;
    };
    let key = NodeId::new(local);
    preserved.source_to_wire.contains_key(&key)
        || preserved.baseline_node_digests.contains_key(&key)
}

fn format_file_list(files: &[&str]) -> String {
    match files {
        [] => String::new(),
        [only] => format!("`{only}`"),
        [a, b] => format!("`{a}` and `{b}`"),
        many => many
            .iter()
            .map(|f| format!("`{f}`"))
            .collect::<Vec<_>>()
            .join(", "),
    }
}

pub(super) fn ambiguous_ref_error(
    context: &str,
    raw: &str,
    own_file: Option<&str>,
    files: &[&str],
) -> DesignError {
    let mut addresses: Vec<String> = files.iter().map(|f| node_address(f, raw)).collect();
    addresses.sort();
    let listed = addresses
        .iter()
        .map(|addr| format!("`{addr}`"))
        .collect::<Vec<_>>()
        .join(", ");
    match own_file {
        Some(file) => DesignError::Link(format!(
            "{context} `{raw}` in `{file}` is ambiguous: {listed}"
        )),
        None => DesignError::Link(format!(
            "{context} `{raw}` in manifest is ambiguous: {listed}"
        )),
    }
}

#[cfg(test)]
mod tests;
