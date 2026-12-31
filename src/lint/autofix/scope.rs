//! Names tokens and styles the way the file of a node has to write them.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    AkDesignDocument, LintFixSkip, NodeId, ParsedModule, ProjectSourceIndex, split_scoped_id,
};
use crate::linker::{
    AliasTables, LoadedManifest, LoadedModule, ProjectGraph, alias_tables, resolve_style_ref,
    resolve_token_ref,
};
use crate::lint::rules::{DeclaredTokens, declared_tokens};

/// The files a plan is for; without them, the canonical names of the document are used.
pub(super) struct Modules<'a> {
    graph: &'a ProjectGraph,
    source_index: Option<&'a ProjectSourceIndex>,
    aliases: AliasTables,
}

impl<'a> Modules<'a> {
    pub(super) fn new(
        graph: &'a ProjectGraph,
        source_index: Option<&'a ProjectSourceIndex>,
    ) -> Self {
        Self {
            graph,
            source_index,
            aliases: alias_tables(graph),
        }
    }
}

/// A graph for looking up names in `modules`, and for nothing else.
pub(super) fn lookup_graph(modules: &BTreeMap<String, ParsedModule>) -> ProjectGraph {
    let loaded = modules.iter().map(|(path, parsed)| {
        let module = LoadedModule {
            rel_path: path.clone(),
            kind: parsed.kind,
            sha256: String::new(),
            byte_len: 0,
            parsed: parsed.clone(),
        };
        (path.clone(), module)
    });
    ProjectGraph {
        manifest: LoadedManifest {
            manifest: Default::default(),
            max_artboards_per_screen: 1,
            require_tokens: false,
            manifest_path: None,
            manifest_sha256: None,
            is_single_file: false,
        },
        entrypoint: String::new(),
        modules: loaded.collect(),
        topo_order: Vec::new(),
        preservation: None,
        sidecar_digests: BTreeMap::new(),
        asset_digests: BTreeMap::new(),
        total_files: modules.len(),
        total_bytes: 0,
    }
}

/// The file that holds the node `id` of the linked document, and the id it has there.
pub(super) fn locate_node<'m>(
    id: &NodeId,
    source_index: Option<&ProjectSourceIndex>,
    mut files: impl Iterator<Item = (&'m str, &'m AkDesignDocument)> + Clone,
) -> Option<(&'m str, NodeId)> {
    let scope = split_scoped_id(id.as_str());
    let indexed = source_index
        .and_then(|index| index.node_to_file.get(id))
        .map(|span| span.file.as_str())
        .or_else(|| scope.as_ref().map(|(_, file)| file.as_str()));
    if let Some((file, doc)) = files.clone().find(|(file, _)| Some(*file) == indexed) {
        let local = scope.as_ref().map(|(local, _)| NodeId::new(local.as_ref()));
        let mut names = [Some(id.clone()), local].into_iter().flatten();
        if let Some(own) = names.find(|name| doc.nodes.contains_key(name)) {
            return Some((file, own));
        }
    }
    let (file, _) = files.find(|(_, doc)| doc.nodes.contains_key(id))?;
    Some((file, id.clone()))
}

/// `file` and everything it imports, directly or through other files.
fn files_reached_from<'g>(
    file: &'g str,
    graph: &'g ProjectGraph,
) -> impl Iterator<Item = &'g LoadedModule> {
    let mut seen = BTreeSet::from([file]);
    let mut next = vec![file];
    std::iter::from_fn(move || {
        loop {
            let Some(module) = graph.modules.get(next.pop()?) else {
                continue;
            };
            let uses = module.parsed.uses.iter();
            let uses = uses.map(|decl| decl.module_path.as_str());
            next.extend(uses.filter(|path| seen.insert(path)));
            return Some(module);
        }
    })
}

pub(super) struct FixScope<'a> {
    modules: Option<Modules<'a>>,
    declared: DeclaredTokens<'a>,
}

/// What a fix would bind, by its name in the linked document.
#[derive(Clone, Copy)]
enum Wanted<'a> {
    Token(&'a str),
    Style(&'a str),
}

impl Wanted<'_> {
    fn is_declared_in(self, module: &LoadedModule, declared: &DeclaredTokens<'_>) -> bool {
        let doc = &module.parsed.document;
        match self {
            Self::Style(key) => doc.styles.contains_key(key),
            Self::Token(name) => declared.get(name).is_some_and(|(collection, key, _)| {
                let own = doc.collections.get(*collection);
                own.is_some_and(|own| own.variables.contains_key(*key))
            }),
        }
    }
}

impl<'a> FixScope<'a> {
    pub(super) fn new(doc: &'a AkDesignDocument, modules: Option<Modules<'a>>) -> Self {
        Self {
            modules,
            declared: declared_tokens(doc),
        }
    }

    /// The reference to a token as the file of `node` stores it, or why there is none.
    pub(super) fn token_ref(&self, node: &NodeId, token: &str) -> Result<String, String> {
        self.reference(node, Wanted::Token(token))
    }

    /// Like [`Self::token_ref`], for a shared style.
    pub(super) fn style_ref(&self, node: &NodeId, style: &str) -> Result<String, String> {
        self.reference(node, Wanted::Style(style))
    }

    pub(super) fn skip(
        &self,
        node: &NodeId,
        property: String,
        token: &str,
        reason: String,
    ) -> LintFixSkip {
        LintFixSkip {
            node_id: node.clone(),
            file: self.file_of(node).map(str::to_owned),
            property,
            token: token.to_owned(),
            reason,
        }
    }

    fn file_of(&self, node: &NodeId) -> Option<&'a str> {
        let modules = self.modules.as_ref()?;
        let files = modules.graph.modules.iter();
        let files = files.map(|(path, module)| (path.as_str(), &module.parsed.document));
        locate_node(node, modules.source_index, files).map(|(file, _)| file)
    }

    fn reference(&self, node: &NodeId, wanted: Wanted<'_>) -> Result<String, String> {
        let (Wanted::Token(canonical) | Wanted::Style(canonical)) = wanted;
        let Some(modules) = &self.modules else {
            return Ok(canonical.to_owned());
        };
        let file = self
            .file_of(node)
            .ok_or_else(|| "the file that holds the node is not known".to_owned())?;
        let names = match wanted {
            Wanted::Style(key) => vec![key.to_owned()],
            Wanted::Token(name) => match self.declared.get(name) {
                Some((_, key, _)) => vec![(*key).to_owned(), name.to_owned()],
                None => return Err("no file declares it".to_owned()),
            },
        };
        let graph = modules.graph;
        // The linker takes the id of a `.fig` record from any file, but it must also hold when `file` is opened alone.
        let mut reached = files_reached_from(file, graph);
        if !reached.any(|module| wanted.is_declared_in(module, &self.declared)) {
            let mut owners = graph.modules.iter();
            let owner = owners.find(|(_, module)| wanted.is_declared_in(module, &self.declared));
            return Err(owner.map_or_else(
                || "no file declares it".to_owned(),
                |(owner, _)| format!("`{file}` does not import `{owner}`"),
            ));
        }
        let mut uses: Vec<(bool, &str, &str)> = graph.modules[file]
            .parsed
            .uses
            .iter()
            .map(|decl| {
                let target = graph.modules.get(&decl.module_path);
                let direct = target.is_some_and(|m| wanted.is_declared_in(m, &self.declared));
                (!direct, decl.alias.as_str(), decl.module_path.as_str())
            })
            .collect();
        uses.sort_unstable();
        let imported = uses.iter().flat_map(|(_, alias, _)| {
            let names = names.iter();
            names.map(move |name| format!("{alias}.{name}"))
        });
        // The linker decides what a reference means, so only one that it leads back to the same name is right.
        let means_it = |reference: &String| {
            let found = match wanted {
                Wanted::Token(_) => resolve_token_ref(reference, file, graph, &modules.aliases),
                Wanted::Style(_) => resolve_style_ref(reference, file, graph, &modules.aliases),
            };
            found.is_ok_and(|found| found == canonical)
        };
        if let Some(found) = names.iter().cloned().chain(imported).find(means_it) {
            return Ok(found);
        }
        let owners = graph.modules.iter();
        let mut owners = owners.filter(|(_, m)| wanted.is_declared_in(m, &self.declared));
        Err(match owners.next() {
            Some((owner, _)) if owner == file || uses.iter().any(|(_, _, path)| path == owner) => {
                format!("no reference in `{file}` can name it unambiguously")
            }
            Some((owner, _)) => format!("`{file}` does not import `{owner}`"),
            None => "no file declares it".to_owned(),
        })
    }
}
