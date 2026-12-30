//! Variables that lead back to themselves through an alias with an alpha.
//!
//! Such a loop may still end in every mode, but each turn of it fades the colour once more.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{AkDesignDocument, VariableValue};

use super::{VarKey, alias_parts};

/// The loop of each variable that is on one.
#[derive(Default)]
pub(super) struct Loops(BTreeMap<VarKey, usize>);

impl Loops {
    /// `faded` are the aliases with an alpha, each from its owner to its target.
    pub(super) fn of<'k>(
        doc: &AkDesignDocument,
        faded: impl Iterator<Item = (&'k VarKey, &'k VarKey)>,
    ) -> Self {
        let mut faded = faded.peekable();
        if faded.peek().is_none() {
            return Self::default();
        }
        let graph = AliasGraph::new(doc);
        let groups = graph.groups();
        let group = |key: &VarKey| Some(groups[*graph.index.get(key)?]);
        let looping: BTreeSet<usize> = faded
            .filter_map(|(from, to)| group(from).filter(|own| Some(*own) == group(to)))
            .collect();
        let keys = graph.index.iter().map(|(key, at)| (key, groups[*at]));
        let keys = keys.filter(|(_, group)| looping.contains(group));
        Self(keys.map(|(key, group)| (key.clone(), group)).collect())
    }

    pub(super) fn are_one(&self, a: &VarKey, b: &VarKey) -> bool {
        self.0.get(a).is_some_and(|own| self.0.get(b) == Some(own))
    }
}

struct AliasGraph {
    index: BTreeMap<VarKey, usize>,
    targets: Vec<Vec<usize>>,
    owners: Vec<Vec<usize>>,
}

impl AliasGraph {
    fn new(doc: &AkDesignDocument) -> Self {
        let keys = doc.collections.iter().flat_map(|(collection, own)| {
            let names = own.variables.keys();
            names.map(move |name| (collection.clone(), name.clone()))
        });
        let index: BTreeMap<VarKey, usize> = keys.zip(0..).collect();
        let mut graph = Self {
            targets: vec![Vec::new(); index.len()],
            owners: vec![Vec::new(); index.len()],
            index,
        };
        for ((collection, name), &from) in &graph.index {
            for value in doc.collections[collection].variables[name]
                .values_by_mode
                .values()
            {
                // One without a target is reported where its value is made.
                if let VariableValue::Alias { collection, name } = value
                    && let Ok((target, _)) = alias_parts(doc, collection, name)
                    && let Some(&to) = graph.index.get(&target)
                {
                    graph.targets[from].push(to);
                    graph.owners[to].push(from);
                }
            }
        }
        graph
    }

    /// A number per variable, the same for two that lead to each other.
    fn groups(&self) -> Vec<usize> {
        let count = self.targets.len();
        let mut order = Vec::with_capacity(count);
        let mut seen = vec![false; count];
        for start in 0..count {
            if std::mem::replace(&mut seen[start], true) {
                continue;
            }
            let mut path = vec![(start, 0)];
            while let Some((at, next)) = path.last_mut() {
                let target = self.targets[*at].get(*next).copied();
                *next += 1;
                match target {
                    Some(to) if !std::mem::replace(&mut seen[to], true) => path.push((to, 0)),
                    Some(_) => {}
                    None => {
                        order.push(*at);
                        path.pop();
                    }
                }
            }
        }
        let mut groups = vec![usize::MAX; count];
        for &root in order.iter().rev() {
            let mut open = vec![root];
            while let Some(at) = open.pop() {
                if groups[at] == usize::MAX {
                    groups[at] = root;
                    open.extend(&self.owners[at]);
                }
            }
        }
        groups
    }
}
