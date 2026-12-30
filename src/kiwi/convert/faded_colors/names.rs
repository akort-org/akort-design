//! Names of generated variables: how one is written and read, and which are free.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{AkDesignDocument, TokenAlpha};

use super::VarKey;

const NAME_MARKER: &str = "-alpha-";

pub(super) fn name_of(source: &str, alpha: TokenAlpha) -> String {
    let percent = alpha.percent_text().replace('.', "_");
    format!("{source}{NAME_MARKER}{percent}")
}

/// `first`, then `first-2`, `first-3` and so on.
fn numbered(first: &str, number: usize) -> String {
    if number < 2 {
        first.to_owned()
    } else {
        format!("{first}-{number}")
    }
}

/// Undoes [`name_of`], also with the number that a clash adds; `None` for a name that no export writes.
pub(super) fn parse_name(name: &str) -> Option<(&str, TokenAlpha)> {
    let (source, rest) = name.rsplit_once(NAME_MARKER)?;
    let (percent, number) = match rest.split_once('-') {
        Some((percent, number)) => (percent, number.parse().ok().filter(|n| *n >= 2)?),
        None => (rest, 1),
    };
    let alpha = TokenAlpha::parse_modifier(&format!("{}%", percent.replace('_', "."))).ok()?;
    let is_canonical = numbered(&name_of(source, alpha), number) == name;
    (!source.is_empty() && is_canonical).then_some((source, alpha))
}

/// Collection and name as one text, in which every separator looks the same.
fn flat(collection: &str, name: &str) -> String {
    format!("{collection}/{name}").replace(['.', ':'], "/")
}

/// The variables of a document by the text that a reference or a stored GUID key makes of them.
pub(super) struct FlatNames {
    owners: BTreeMap<String, BTreeSet<VarKey>>,
    /// Names of the collections that are not their keys.
    shown: BTreeMap<String, String>,
}

impl FlatNames {
    pub(super) fn of(doc: &AkDesignDocument) -> Self {
        let renamed = doc
            .collections
            .iter()
            .filter(|(key, own)| **key != own.name);
        let mut names = Self {
            owners: BTreeMap::new(),
            shown: renamed
                .map(|(key, own)| (key.clone(), own.name.clone()))
                .collect(),
        };
        for (collection, own) in &doc.collections {
            for (name, def) in &own.variables {
                let key = (collection.clone(), name.clone());
                names.add(&key, name);
                if def.name != *name {
                    names.add(&key, &def.name);
                }
            }
        }
        names
    }

    fn flats(&self, collection: &str, name: &str) -> Vec<String> {
        let shown = self.shown.get(collection).map(|shown| flat(shown, name));
        std::iter::once(flat(collection, name))
            .chain(shown)
            .collect()
    }

    fn add(&mut self, key: &VarKey, name: &str) {
        for flat in self.flats(&key.0, name) {
            self.owners.entry(flat).or_default().insert(key.clone());
        }
    }

    /// Whether another variable than `key` has the same reference or GUID key.
    pub(super) fn is_shared(&self, key: &VarKey) -> bool {
        let flats = self.flats(&key.0, &key.1);
        flats.iter().any(|flat| {
            let owners = self.owners.get(flat);
            owners.is_some_and(|owners| owners.iter().any(|owner| owner != key))
        })
    }

    /// Takes the first free name for a variable of `collection`.
    pub(super) fn take(&mut self, collection: &str, first: &str) -> VarKey {
        let mut number = 1;
        loop {
            let key = (collection.to_owned(), numbered(first, number));
            let flats = self.flats(&key.0, &key.1);
            if !flats.iter().any(|flat| self.owners.contains_key(flat)) {
                self.add(&key, &key.1);
                return key;
            }
            number += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_name_that_an_export_writes_is_read() {
        for (name, percent) in [
            ("brand-alpha-20", "20"),
            ("brand-alpha-20-2", "20"),
            ("brand-alpha-12_5-13", "12.5"),
            ("a-alpha-20-alpha-0", "0"),
        ] {
            let (_, alpha) = parse_name(name).expect(name);
            assert_eq!(alpha.percent_text(), percent, "{name}");
        }
        for name in [
            "brand-alpha-20-foo",
            "brand-alpha-20-1",
            "brand-alpha-20-0",
            "brand-alpha-20-02",
            "brand-alpha-20-+2",
            "brand-alpha-20-2-3",
            "brand-alpha-20-",
            "brand-alpha-020",
            "brand-alpha-20_0",
            "brand-alpha-12.5",
            "brand-alpha-101",
            "brand-alpha-",
            "-alpha-20",
        ] {
            assert_eq!(parse_name(name), None, "{name}");
        }
    }
}
