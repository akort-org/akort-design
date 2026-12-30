//! Finds aliases written by an edit that no longer resolve in some combination of modes.
//!
//! Every token of a project is resolved for a render, so one alias that fails breaks the whole
//! combination. A new failure must run through an alias the edit wrote; only those are followed.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{AkDesignDocument, VariableCollection, VariableType, VariableValue};
use crate::variables::resolve::{
    MAX_ALIAS_HOPS, alias_target, collection_mode_ids, lookup_effective_raw_value, shown_ref,
};

/// Most alias edges one check follows; an edit that needs more is refused.
pub(super) const MAX_ALIAS_STEPS: usize = 100_000;

/// Modes still possible for each collection on the path; a collection not in the map is free.
type Modes = BTreeMap<usize, BTreeSet<usize>>;

enum Target {
    Concrete,
    Unresolved(String),
    Token(usize),
}

/// One value of a token and all modes of its collection that lead to it, fallbacks included.
struct Edge {
    modes: BTreeSet<usize>,
    target: Target,
}

/// Collection and name.
type TokenKey = (String, String);

struct Token {
    collection: usize,
    key: TokenKey,
    var_type: VariableType,
    edges: Vec<Edge>,
}

struct AliasGraph {
    /// Name and mode ids of each collection.
    collections: Vec<(String, Vec<String>)>,
    tokens: Vec<Token>,
    /// For each token, the tokens and edges that name it.
    incoming: Vec<Vec<(usize, usize)>>,
    /// No chain can be too long when fewer tokens than this hold an alias.
    can_exceed_hops: bool,
}

/// Checks every alias that differs between `before` and `after`; the error says what fails, and in which modes.
pub(super) fn check_changed_aliases(
    before: &AkDesignDocument,
    after: &AkDesignDocument,
    max_steps: usize,
) -> Result<(), String> {
    let changed = changed_alias_modes(before, after);
    if changed.is_empty() {
        return Ok(());
    }
    let graph = AliasGraph::new(after);
    let mut walk = Walk {
        graph: &graph,
        path: Vec::new(),
        steps: 0,
        max_steps,
    };
    for (key, mode_ids) in changed {
        let Some(start) = graph.tokens.iter().position(|token| token.key == key) else {
            continue;
        };
        let token = &graph.tokens[start];
        let ids = &graph.collections[token.collection].1;
        let changed_modes: BTreeSet<usize> = (0..ids.len())
            .filter(|at| mode_ids.contains(&ids[*at]))
            .collect();
        for edge in &token.edges {
            let modes: BTreeSet<usize> = edge.modes.intersection(&changed_modes).copied().collect();
            if modes.is_empty() {
                continue;
            }
            let modes = Modes::from([(token.collection, modes)]);
            walk.path = vec![start];
            match &edge.target {
                Target::Concrete => {}
                Target::Unresolved(message) => {
                    return Err(format!("{message}{}", graph.describe(&modes)));
                }
                Target::Token(target) => walk.enter_written(*target, &modes)?,
            }
        }
    }
    Ok(())
}

fn mode_ids(col: &VariableCollection) -> Vec<String> {
    let mut ids: BTreeSet<String> = collection_mode_ids(col).into_iter().collect();
    ids.insert(col.default_mode.clone());
    for var in col.variables.values() {
        ids.extend(var.values_by_mode.keys().cloned());
    }
    ids.into_iter().collect()
}

fn raw_value(
    doc: &AkDesignDocument,
    collection: &str,
    name: &str,
    mode: &str,
) -> Option<VariableValue> {
    let active = BTreeMap::from([(collection.to_owned(), mode.to_owned())]);
    lookup_effective_raw_value(doc, collection, name, &active, &BTreeMap::new())
}

impl Token {
    fn label(&self) -> String {
        format!("{}.{}", self.key.0, self.key.1)
    }
}

/// Tokens of `after` whose value became another alias, with the modes in which it did.
fn changed_alias_modes(
    before: &AkDesignDocument,
    after: &AkDesignDocument,
) -> BTreeMap<TokenKey, BTreeSet<String>> {
    let mut changed: BTreeMap<TokenKey, BTreeSet<String>> = BTreeMap::new();
    for (col_key, col) in &after.collections {
        let old_col = before.collections.get(col_key);
        for (name, var) in &col.variables {
            if old_col.and_then(|old| old.variables.get(name)) == Some(var) {
                continue;
            }
            for mode in mode_ids(col) {
                let new = raw_value(after, col_key, name, &mode);
                if matches!(new, Some(VariableValue::Alias { .. }))
                    && new != raw_value(before, col_key, name, &mode)
                {
                    let modes = changed.entry((col_key.clone(), name.clone())).or_default();
                    modes.insert(mode);
                }
            }
        }
    }
    changed
}

impl AliasGraph {
    fn new(doc: &AkDesignDocument) -> Self {
        let mut index: BTreeMap<(&str, &str), usize> = BTreeMap::new();
        for (col_key, col) in &doc.collections {
            for name in col.variables.keys() {
                index.insert((col_key, name), index.len());
            }
        }
        let mut graph = Self {
            collections: Vec::with_capacity(doc.collections.len()),
            tokens: Vec::with_capacity(index.len()),
            incoming: Vec::new(),
            can_exceed_hops: false,
        };
        graph.incoming.resize_with(index.len(), Vec::new);
        let mut aliasing = 0usize;
        // Same order as `index`, so a token lies at its own number.
        for (col_at, (col_key, col)) in doc.collections.iter().enumerate() {
            let ids = mode_ids(col);
            for (name, var) in &col.variables {
                let mut groups: Vec<(Option<VariableValue>, BTreeSet<usize>)> = Vec::new();
                for (mode_at, mode) in ids.iter().enumerate() {
                    let raw = raw_value(doc, col_key, name, mode)
                        .filter(|value| matches!(value, VariableValue::Alias { .. }));
                    match groups.iter_mut().find(|(value, _)| *value == raw) {
                        Some((_, modes)) => {
                            modes.insert(mode_at);
                        }
                        None => groups.push((raw, BTreeSet::from([mode_at]))),
                    }
                }
                let mut edges = Vec::with_capacity(groups.len());
                for (raw, modes) in groups {
                    let target = match raw {
                        Some(VariableValue::Alias { collection, name }) => {
                            match alias_target(doc, &collection, &name) {
                                Ok(found)
                                    if found.alpha.is_some()
                                        && var.var_type != VariableType::Color =>
                                {
                                    Target::Unresolved(format!(
                                        "alias `{}` has an alpha, which works only on a colour",
                                        shown_ref(&name)
                                    ))
                                }
                                Ok(found) => index
                                    .get(&(found.collection.as_str(), found.name.as_str()))
                                    .map_or(Target::Concrete, |at| Target::Token(*at)),
                                Err(err) => Target::Unresolved(err.to_string()),
                            }
                        }
                        _ => Target::Concrete,
                    };
                    if let Target::Token(at) = target {
                        graph.incoming[at].push((graph.tokens.len(), edges.len()));
                    }
                    edges.push(Edge { modes, target });
                }
                if edges.iter().any(|e| !matches!(e.target, Target::Concrete)) {
                    aliasing += 1;
                }
                graph.tokens.push(Token {
                    collection: col_at,
                    key: (col_key.clone(), name.clone()),
                    var_type: var.var_type,
                    edges,
                });
            }
            graph.collections.push((col_key.clone(), ids));
        }
        graph.can_exceed_hops = aliasing >= MAX_ALIAS_HOPS;
        graph
    }

    /// `modes` narrowed to those in which `edge` of `token` is the value, or `None` if they exclude each other.
    fn narrow(&self, modes: &Modes, token: usize, edge: &Edge) -> Option<Modes> {
        let collection = self.tokens[token].collection;
        let left: BTreeSet<usize> = match modes.get(&collection) {
            Some(possible) => possible.intersection(&edge.modes).copied().collect(),
            None => edge.modes.clone(),
        };
        if left.is_empty() {
            return None;
        }
        let mut narrowed = modes.clone();
        narrowed.insert(collection, left);
        Some(narrowed)
    }

    fn describe(&self, modes: &Modes) -> String {
        let named: Vec<String> = modes
            .iter()
            .filter_map(|(collection, possible)| {
                let (name, ids) = &self.collections[*collection];
                Some(format!("{name}={}", ids[*possible.first()?]))
            })
            .collect();
        format!(" (with the modes {})", named.join(", "))
    }
}

struct Walk<'a> {
    graph: &'a AliasGraph,
    /// Starts with the token whose alias was written.
    path: Vec<usize>,
    steps: usize,
    max_steps: usize,
}

impl Walk<'_> {
    fn step(&mut self) -> Result<(), String> {
        self.steps += 1;
        if self.steps > self.max_steps {
            return Err(format!(
                "not verified: the aliases that meet the edited token need more than {} steps to check in all combinations of modes",
                self.max_steps
            ));
        }
        Ok(())
    }

    fn chain(&self, last: usize) -> String {
        let labels: Vec<String> = self
            .path
            .iter()
            .chain([&last])
            .map(|at| self.graph.tokens[*at].label())
            .collect();
        labels.join(" -> ")
    }

    fn too_long(&self, modes: &Modes) -> String {
        format!(
            "variable alias chain through `{}` exceeded maximum depth {MAX_ALIAS_HOPS}{}",
            self.graph.tokens[self.path[0]].label(),
            self.graph.describe(modes)
        )
    }

    fn enter_written(&mut self, target: usize, modes: &Modes) -> Result<(), String> {
        let (from, to) = (&self.graph.tokens[self.path[0]], &self.graph.tokens[target]);
        if from.var_type != to.var_type {
            return Err(format!(
                "type mismatch for variable `{}`: expected {:?}, but `{}` is {:?}{}",
                from.label(),
                from.var_type,
                to.label(),
                to.var_type,
                self.graph.describe(modes)
            ));
        }
        self.enter(target, modes)
    }

    /// Goes on to `target`. A failure that does not close over the written alias was there before the edit.
    fn enter(&mut self, target: usize, modes: &Modes) -> Result<(), String> {
        self.step()?;
        if target == self.path[0] {
            return Err(format!(
                "variable alias cycle detected: {}{}",
                self.chain(target),
                self.graph.describe(modes)
            ));
        }
        if self.path.contains(&target) {
            return Ok(());
        }
        if self.path.len() >= MAX_ALIAS_HOPS {
            return Err(self.too_long(modes));
        }
        self.path.push(target);
        let graph = self.graph;
        for edge in &graph.tokens[target].edges {
            let Some(narrowed) = graph.narrow(modes, target, edge) else {
                continue;
            };
            match edge.target {
                Target::Unresolved(_) => {}
                Target::Token(next) => self.enter(next, &narrowed)?,
                Target::Concrete if graph.can_exceed_hops => {
                    self.lead_in(self.path[0], &narrowed, self.path.len())?;
                }
                Target::Concrete => {}
            }
        }
        self.path.pop();
        Ok(())
    }

    /// Follows the aliases that lead to `head`, because a chain is as long as its farthest start.
    fn lead_in(&mut self, head: usize, modes: &Modes, len: usize) -> Result<(), String> {
        let graph = self.graph;
        for (from, edge_at) in &graph.incoming[head] {
            self.step()?;
            let Some(narrowed) = graph.narrow(modes, *from, &graph.tokens[*from].edges[*edge_at])
            else {
                continue;
            };
            if len >= MAX_ALIAS_HOPS {
                return Err(self.too_long(&narrowed));
            }
            self.lead_in(*from, &narrowed, len + 1)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "alias_modes_tests.rs"]
mod tests;
