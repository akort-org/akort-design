//! Finds tokens that mean the same in every mode, so that one can stand for a literal.

use std::collections::BTreeMap;

use crate::ir::{AkDesignDocument, VariableValue};

use super::overlay::{fade_value, value_matches_type};
use super::{MAX_ALIAS_HOPS, alias_target, lookup_effective_raw_value, mode_ids};

/// Most values one token may need to look at; one that needs more counts as changing.
const MAX_STEPS: usize = 10_000;

/// The value of a token if all combinations of modes resolve it to the same one.
///
/// Aliases are followed with the mode each collection already has on the way. `None` also stands for a
/// token that does not resolve in some mode.
pub(crate) fn value_in_every_mode(
    doc: &AkDesignDocument,
    collection: &str,
    name: &str,
) -> Option<VariableValue> {
    let mut walk = Walk {
        doc,
        modes: BTreeMap::new(),
        steps: 0,
    };
    let mut value = walk.value(collection, name, 0)?;
    value.normalize();
    Some(value)
}

struct Walk<'a> {
    doc: &'a AkDesignDocument,
    /// The mode chosen for each collection on the way.
    modes: BTreeMap<String, String>,
    steps: usize,
}

impl Walk<'_> {
    fn value(&mut self, collection: &str, name: &str, hops: usize) -> Option<VariableValue> {
        if hops >= MAX_ALIAS_HOPS {
            return None;
        }
        if self.modes.contains_key(collection) {
            return self.value_in_chosen_modes(collection, name, hops);
        }
        let mut shared: Option<VariableValue> = None;
        for mode in mode_ids(self.doc.collections.get(collection)?) {
            self.modes.insert(collection.to_owned(), mode);
            let value = self.value_in_chosen_modes(collection, name, hops);
            self.modes.remove(collection);
            let value = value?;
            if shared.as_ref().is_some_and(|shared| *shared != value) {
                return None;
            }
            shared = Some(value);
        }
        shared
    }

    fn value_in_chosen_modes(
        &mut self,
        collection: &str,
        name: &str,
        hops: usize,
    ) -> Option<VariableValue> {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            return None;
        }
        let var = self.doc.collections.get(collection)?.variables.get(name)?;
        let raw =
            lookup_effective_raw_value(self.doc, collection, name, &self.modes, &BTreeMap::new())?;
        let value = match raw {
            VariableValue::Alias { collection, name } => {
                let target = alias_target(self.doc, &collection, &name).ok()?;
                let value = self.value(&target.collection, &target.name, hops + 1)?;
                fade_value(value, target.alpha, String::new).ok()?
            }
            mut concrete => {
                concrete.normalize();
                concrete
            }
        };
        value_matches_type(&value, var.var_type).then_some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::ParseMode;

    /// The tokens of `source` that have one value in every mode.
    fn fixed(tokens: &str) -> Vec<String> {
        let source = format!("design \"D\" version=1 {{\n{tokens}\n}}\n");
        let parsed = crate::lang::parse_source(&source, None, ParseMode::Strict).expect("parse");
        let doc = parsed.document;
        let names = doc
            .collections
            .iter()
            .flat_map(|(key, col)| col.variables.keys().map(move |name| (key, name)));
        names
            .filter(|(key, name)| value_in_every_mode(&doc, key, name).is_some())
            .map(|(key, name)| format!("{key}.{name}"))
            .collect()
    }

    #[test]
    fn only_equal_values_in_all_modes_count() {
        let tokens = r##"
  tokens "T" modes=[light, dark] default=light {
    color bg = #ffffff dark=#000000
    color same = #ffffff dark=#ffffff
    color default-only = #ffffff
    space gap = 8 dark=12
    space pad = 8
  }
  tokens "One" { color white = #ffffff }"##;
        assert_eq!(
            fixed(tokens),
            ["One.white", "T.default-only", "T.pad", "T.same"]
        );
    }

    #[test]
    fn aliases_change_with_the_collection_they_lead_to() {
        let tokens = r##"
  tokens "Base" modes=[light, dark] default=light {
    color bg = #ffffff dark=#000000
    color ink = #000000 dark=#ffffff
    color white = #ffffff
  }
  tokens "Role" {
    color paper = alias("Base", "bg")
    color faded = alias("Base", "white{50%}")
    color chain = $paper
    color white = alias("Base", "white")
  }
  tokens "Other" modes=[a, b] default=a {
    color mixed = alias("Base", "white") b=alias("Role", "paper")
    color stays = alias("Base", "white") b=alias("Role", "white")
  }"##;
        assert_eq!(
            fixed(tokens),
            ["Base.white", "Other.stays", "Role.faded", "Role.white"]
        );
    }

    #[test]
    fn a_collection_keeps_one_mode_along_an_alias() {
        let tokens = r##"
  tokens "T" modes=[light, dark] default=light {
    color bg = #ffffff dark=#000000
    color ink = #000000 dark=#ffffff
    color always-white = $bg dark=$ink
  }"##;
        assert_eq!(fixed(tokens), ["T.always-white"]);
    }

    #[test]
    fn a_token_that_does_not_resolve_in_some_mode_counts_as_changing() {
        let tokens = r##"
  tokens "T" modes=[light, dark] default=light {
    color loop = #ffffff dark=$back
    color back = #ffffff dark=$loop
    color fine = #ffffff
  }"##;
        assert_eq!(fixed(tokens), ["T.fine"]);
    }
}
