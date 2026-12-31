//! The statements of one text, with the children of each and a way to find them by what they are.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{NodeId, split_address};
use crate::lang::parser::syntax::{StatementKind, StatementSyntax};

/// Where statements are told apart by kind and name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Scope {
    /// The ids of nodes and pages, which hold for the whole file.
    File,
    /// The top of the file and its `design` block, which the printer may add.
    Top,
    Within(usize),
}

type Key = (Scope, StatementKind, String);

/// What the ids of a source are in a printed text.
#[derive(Debug, Clone, Copy)]
pub(super) enum Names<'a> {
    Same,
    /// Nodes and pages without an entry are not in the printed text.
    Mapped {
        ids: &'a BTreeMap<NodeId, NodeId>,
        /// The file of the source, which the target of a `code-connect` can name.
        rel_path: &'a str,
    },
}

impl<'a> Names<'a> {
    fn of(self, statement: &'a StatementSyntax) -> Option<&'a str> {
        let name = statement.name.as_str();
        let Self::Mapped { ids, rel_path } = self else {
            return Some(name);
        };
        match statement.kind {
            StatementKind::Node | StatementKind::Page => {
                ids.get(&NodeId::new(name)).map(NodeId::as_str)
            }
            StatementKind::CodeConnect => {
                let new = ids.get(&connected_node(name, rel_path));
                Some(new.map_or(name, NodeId::as_str))
            }
            _ => Some(name),
        }
    }
}

/// The id that the target of a `code-connect` has in its own file `rel_path`.
pub(super) fn connected_node(target: &str, rel_path: &str) -> NodeId {
    match split_address(target) {
        Some((path, local)) if path == rel_path => NodeId::new(local),
        _ => NodeId::new(target),
    }
}

pub(super) struct StatementTree {
    pub(super) statements: Vec<StatementSyntax>,
    children: Vec<Vec<usize>>,
    roots: Vec<usize>,
}

impl StatementTree {
    pub(super) fn new(statements: Vec<StatementSyntax>) -> Self {
        let mut children = vec![Vec::new(); statements.len()];
        let mut roots = Vec::new();
        for (idx, statement) in statements.iter().enumerate() {
            match statement.parent {
                Some(parent) => children[parent].push(idx),
                None => roots.push(idx),
            }
        }
        Self {
            statements,
            children,
            roots,
        }
    }

    /// In source order; those at the top of the file for `None`.
    pub(super) fn children(&self, parent: Option<usize>) -> &[usize] {
        parent.map_or(&self.roots, |idx| &self.children[idx])
    }

    /// The innermost statement with `pos` in it.
    pub(super) fn at(&self, pos: usize) -> Option<usize> {
        let mut found = None;
        loop {
            let siblings = self.children(found);
            let after = siblings.partition_point(|&idx| self.statements[idx].span.start <= pos);
            let Some(&last) = after.checked_sub(1).and_then(|idx| siblings.get(idx)) else {
                return found;
            };
            if self.statements[last].span.end <= pos {
                return found;
            }
            found = Some(last);
        }
    }

    fn is_top(&self, parent: Option<usize>) -> bool {
        parent.is_none_or(|idx| self.statements[idx].kind == StatementKind::Design)
    }

    fn by_key(&self) -> BTreeMap<Key, Vec<usize>> {
        let mut found: BTreeMap<Key, Vec<usize>> = BTreeMap::new();
        for (idx, statement) in self.statements.iter().enumerate() {
            let scope = match (statement.kind, statement.parent) {
                (StatementKind::Node | StatementKind::Page, _) => Scope::File,
                (_, Some(parent)) if !self.is_top(Some(parent)) => Scope::Within(parent),
                _ => Scope::Top,
            };
            let key = (scope, statement.kind, statement.name.clone());
            found.entry(key).or_default().push(idx);
        }
        found
    }

    /// For each statement of `self` the same one in `printed`, unless the printer left it out.
    pub(super) fn find_in(&self, printed: &Self, names: Names<'_>) -> Vec<Option<usize>> {
        let by_key = printed.by_key();
        let mut taken: BTreeSet<usize> = BTreeSet::new();
        let mut found: Vec<Option<usize>> = Vec::with_capacity(self.statements.len());
        for (idx, statement) in self.statements.iter().enumerate() {
            let kind = statement.kind;
            let parent = statement.parent.and_then(|idx| found[idx]);
            let scope = match kind {
                StatementKind::Node | StatementKind::Page => Some(Scope::File),
                _ if self.is_top(statement.parent) => Some(Scope::Top),
                _ => parent.map(Scope::Within),
            };
            let (Some(scope), Some(name)) = (scope, names.of(statement)) else {
                found.push(None);
                continue;
            };
            let key = (scope, kind, name.to_owned());
            let candidates = by_key.get(&key).map_or(&[][..], Vec::as_slice);
            let own = match kind {
                StatementKind::Slot => {
                    let own = self.slot_in(idx, printed, names, &by_key, candidates, &taken);
                    taken.extend(own);
                    own
                }
                StatementKind::Collection => candidates
                    .iter()
                    .find(|&&idx| printed.statements[idx].mode == statement.mode)
                    .or(candidates.last())
                    .copied(),
                _ => candidates.last().copied(),
            };
            found.push(own.or_else(|| match kind {
                StatementKind::Token => printed.token_elsewhere(parent, &statement.name),
                _ => None,
            }));
        }
        found
    }

    /// The block that holds the same child, or for an empty slot the next empty one of its name.
    fn slot_in(
        &self,
        slot: usize,
        printed: &Self,
        names: Names<'_>,
        by_key: &BTreeMap<Key, Vec<usize>>,
        candidates: &[usize],
        taken: &BTreeSet<usize>,
    ) -> Option<usize> {
        if let Some(&child) = self.children[slot].first() {
            let child = &self.statements[child];
            let name = names.of(child)?.to_owned();
            let own = by_key.get(&(Scope::File, child.kind, name))?;
            let parent = printed.statements[*own.first()?].parent?;
            return (printed.statements[parent].kind == StatementKind::Slot).then_some(parent);
        }
        let free = |idx: &&usize| !taken.contains(*idx);
        let is_empty = |idx: &&usize| printed.children[**idx].is_empty();
        candidates
            .iter()
            .find(|idx| free(idx) && is_empty(idx))
            .or_else(|| candidates.iter().find(free))
            .or(candidates.last())
            .copied()
    }

    /// Which statements a later one of the same name replaces, with all that is in them.
    pub(super) fn replaced(&self) -> Vec<bool> {
        let mut replaced = vec![false; self.statements.len()];
        let mut last: BTreeMap<(Option<usize>, StatementKind, &str), usize> = BTreeMap::new();
        let mut tokens: BTreeMap<(&str, &str), Vec<usize>> = BTreeMap::new();
        for (idx, own) in self.statements.iter().enumerate() {
            let (parent, kind, name) = match own.kind {
                StatementKind::Style | StatementKind::TextStyle => {
                    (None, StatementKind::Style, own.name.as_str())
                }
                StatementKind::CodeConnect => (None, own.kind, own.name.as_str()),
                StatementKind::Preservation => (None, own.kind, ""),
                StatementKind::Directive => (own.parent, own.kind, own.name.as_str()),
                StatementKind::Token => {
                    let mode = |idx: usize| {
                        let block = self.statements[idx].parent;
                        block.and_then(|idx| self.statements[idx].mode.as_deref())
                    };
                    let block = own.parent.map_or("", |idx| &self.statements[idx].name);
                    let known = tokens.entry((block, &own.name)).or_default();
                    // A `tokens` line says all of a token, a `theme-override` line only one mode.
                    known.retain(|&other| {
                        let stays = mode(idx).is_some() && mode(other) != mode(idx);
                        replaced[other] |= !stays;
                        stays
                    });
                    known.push(idx);
                    continue;
                }
                _ => continue,
            };
            if let Some(other) = last.insert((parent, kind, name), idx) {
                replaced[other] = true;
            }
        }
        for (idx, own) in self.statements.iter().enumerate() {
            replaced[idx] |= own.parent.is_some_and(|parent| replaced[parent]);
        }
        replaced
    }

    /// A theme is printed as one block per mode, and a token can stand in another one of them.
    fn token_elsewhere(&self, block: Option<usize>, token: &str) -> Option<usize> {
        let collection = &self.statements[block?];
        let is_same = |idx: usize| {
            let other = &self.statements[idx];
            other.kind == collection.kind && other.name == collection.name
        };
        self.statements.iter().position(|statement| {
            statement.kind == StatementKind::Token
                && statement.name == token
                && statement.parent.is_some_and(is_same)
        })
    }
}
