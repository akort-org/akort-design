//! The statements of one text, with the children of each and a way to find them by what they are.

use std::collections::BTreeMap;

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
    pub(super) fn find_in(&self, printed: &Self) -> Vec<Option<usize>> {
        let by_key = printed.by_key();
        let mut seen: BTreeMap<Key, usize> = BTreeMap::new();
        let mut found: Vec<Option<usize>> = Vec::with_capacity(self.statements.len());
        for statement in &self.statements {
            let kind = statement.kind;
            let parent = statement.parent.and_then(|idx| found[idx]);
            let scope = match kind {
                StatementKind::Node | StatementKind::Page => Some(Scope::File),
                _ if self.is_top(statement.parent) => Some(Scope::Top),
                _ => parent.map(Scope::Within),
            };
            let Some(scope) = scope else {
                found.push(None);
                continue;
            };
            let key = (scope, kind, statement.name.clone());
            let candidates = by_key.get(&key).map_or(&[][..], Vec::as_slice);
            let same_mode = candidates
                .iter()
                .find(|&&idx| printed.statements[idx].mode == statement.mode)
                .filter(|_| kind == StatementKind::Collection);
            let nth = seen.entry(key).or_default();
            // Blocks that the printer joined share the last one.
            let by_place = candidates.get(*nth).or(candidates.last());
            *nth += 1;
            let own = same_mode.or(by_place).copied();
            found.push(own.or_else(|| match kind {
                StatementKind::Token => printed.token_elsewhere(parent, &statement.name),
                _ => None,
            }));
        }
        found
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
