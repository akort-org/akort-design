//! Finds tokens that mean the same in every mode, so that one can stand for a literal.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::ir::{AkDesignDocument, VariableValue};

use super::overlay::{fade_value, value_matches_type};
use super::{MAX_ALIAS_HOPS, alias_target, lookup_effective_raw_value, mode_ids};

/// Most values that the check of one token may look at.
const MAX_STEPS: usize = 10_000;
/// Values that each token may look at before it draws on the steps that all tokens share.
const OWN_STEPS: usize = 256;
const SHARED_STEPS: usize = 1_000_000;

/// What a token is over all combinations of modes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum EveryMode {
    Same(VariableValue),
    /// It has several values, or does not resolve in some mode.
    Varies,
    /// There are too many combinations to look at.
    Unchecked,
}

enum Stop {
    Varies,
    OutOfSteps,
}

/// One value for all modes that are still open.
#[derive(Clone)]
struct Found<'a> {
    value: VariableValue,
    /// Collections whose mode, chosen earlier on the way, the value depends on.
    reads: BTreeSet<&'a str>,
    /// Aliases from here to the value.
    hops: usize,
}

/// Cached mode lists per collection so one lint scans each collection's modes at most once.
#[derive(Default)]
pub(crate) struct ModeLists<'a>(BTreeMap<&'a str, Rc<[String]>>);

impl<'a> ModeLists<'a> {
    pub(crate) fn new() -> Self {
        Self(BTreeMap::new())
    }

    fn of(&mut self, doc: &'a AkDesignDocument, collection: &'a str) -> Result<Rc<[String]>, Stop> {
        if let Some(modes) = self.0.get(collection) {
            return Ok(Rc::clone(modes));
        }
        let own = doc.collections.get(collection).ok_or(Stop::Varies)?;
        let modes: Rc<[String]> = mode_ids(own).into();
        self.0.insert(collection, Rc::clone(&modes));
        Ok(modes)
    }
}

/// Checks the tokens of one document, each with the mode a collection already has on the way along its aliases.
pub(crate) struct ModeCheck<'a> {
    doc: &'a AkDesignDocument,
    overrides: BTreeMap<(String, String), VariableValue>,
    /// Tokens that have one value whatever modes are chosen.
    same: BTreeMap<(&'a str, &'a str), Found<'a>>,
    chosen: BTreeMap<String, String>,
    visiting: Vec<(&'a str, &'a str)>,
    steps: usize,
    shared_steps: usize,
}

impl<'a> ModeCheck<'a> {
    /// `overrides` replace the authored values, by collection and name.
    pub(crate) fn new(
        doc: &'a AkDesignDocument,
        overrides: BTreeMap<(String, String), VariableValue>,
    ) -> Self {
        Self {
            doc,
            overrides,
            same: BTreeMap::new(),
            chosen: BTreeMap::new(),
            visiting: Vec::new(),
            steps: 0,
            shared_steps: SHARED_STEPS,
        }
    }

    pub(crate) fn token(
        &mut self,
        collection: &str,
        name: &str,
        modes: &mut ModeLists<'a>,
    ) -> EveryMode {
        self.steps = 0;
        self.visiting.clear();
        match self.walk(collection, name, 0, modes) {
            Ok(found) => {
                let mut value = found.value;
                value.normalize();
                EveryMode::Same(value)
            }
            Err(Stop::Varies) => EveryMode::Varies,
            Err(Stop::OutOfSteps) => EveryMode::Unchecked,
        }
    }

    fn step(&mut self) -> Result<(), Stop> {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            return Err(Stop::OutOfSteps);
        }
        if self.steps > OWN_STEPS {
            self.shared_steps = self.shared_steps.checked_sub(1).ok_or(Stop::OutOfSteps)?;
        }
        Ok(())
    }

    fn walk(
        &mut self,
        collection: &str,
        name: &str,
        hops: usize,
        modes: &mut ModeLists<'a>,
    ) -> Result<Found<'a>, Stop> {
        let doc = self.doc;
        let own = doc.collections.get_key_value(collection);
        let (collection, own) = own.ok_or(Stop::Varies)?;
        let (name, _) = own.variables.get_key_value(name).ok_or(Stop::Varies)?;
        let (collection, name) = (collection.as_str(), name.as_str());
        if self.visiting.contains(&(collection, name)) {
            return Err(Stop::Varies);
        }
        let known = self.same.get(&(collection, name));
        if hops + known.map_or(0, |found| found.hops) >= MAX_ALIAS_HOPS {
            return Err(Stop::Varies);
        }
        if let Some(known) = known {
            return Ok(known.clone());
        }
        self.visiting.push((collection, name));
        let result = self.walk_uncached(collection, name, hops, modes);
        self.visiting.pop();
        result
    }

    fn walk_uncached(
        &mut self,
        collection: &'a str,
        name: &'a str,
        hops: usize,
        modes: &mut ModeLists<'a>,
    ) -> Result<Found<'a>, Stop> {
        if self.chosen.contains_key(collection) {
            let mut found = self.in_chosen_modes(collection, name, hops, modes)?;
            found.reads.insert(collection);
            return Ok(found);
        }
        let mut all: Option<Found<'a>> = None;
        for mode in modes.of(self.doc, collection)?.iter() {
            self.chosen.insert(collection.to_owned(), mode.clone());
            let found = self.in_chosen_modes(collection, name, hops, modes);
            self.chosen.remove(collection);
            let found = found?;
            match &mut all {
                None => all = Some(found),
                Some(all) if all.value == found.value => {
                    all.reads.extend(found.reads);
                    all.hops = all.hops.max(found.hops);
                }
                Some(_) => return Err(Stop::Varies),
            }
        }
        let mut found = all.ok_or(Stop::Varies)?;
        found.reads.remove(collection);
        if found.reads.is_empty() {
            self.same.insert((collection, name), found.clone());
        }
        Ok(found)
    }

    fn in_chosen_modes(
        &mut self,
        collection: &'a str,
        name: &'a str,
        hops: usize,
        modes: &mut ModeLists<'a>,
    ) -> Result<Found<'a>, Stop> {
        self.step()?;
        let doc = self.doc;
        let raw = lookup_effective_raw_value(doc, collection, name, &self.chosen, &self.overrides);
        let found = match raw.ok_or(Stop::Varies)? {
            VariableValue::Alias { collection, name } => {
                let target = alias_target(doc, &collection, &name).map_err(|_| Stop::Varies)?;
                let mut found = self.walk(&target.collection, &target.name, hops + 1, modes)?;
                let faded = fade_value(found.value, target.alpha, String::new);
                found.value = faded.map_err(|_| Stop::Varies)?;
                found.hops += 1;
                found
            }
            mut concrete => {
                concrete.normalize();
                Found {
                    value: concrete,
                    reads: BTreeSet::new(),
                    hops: 0,
                }
            }
        };
        let var = &doc.collections[collection].variables[name];
        if value_matches_type(&found.value, var.var_type) {
            Ok(found)
        } else {
            Err(Stop::Varies)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{
        ColorRgba, ParseMode, ResolvedTokens, VariableCollection, VariableDef, VariableMode,
        VariableType,
    };

    /// The tokens of `source` that have one value in every mode.
    fn fixed(tokens: &str) -> Vec<String> {
        let source = format!("design \"D\" version=1 {{\n{tokens}\n}}\n");
        let parsed = crate::lang::parse_source(&source, None, ParseMode::Strict).expect("parse");
        let doc = parsed.document;
        let names = doc
            .collections
            .iter()
            .flat_map(|(key, col)| col.variables.keys().map(move |name| (key, name)));
        let mut check = ModeCheck::new(&doc, BTreeMap::new());
        let mut modes = ModeLists::new();
        names
            .filter(|(key, name)| matches!(check.token(key, name, &mut modes), EveryMode::Same(_)))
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

    #[test]
    fn branching_cycles_report_varies_not_unchecked() {
        let source = r##"design "D" version=1 {
  tokens "A" modes=[a, b] default=a {
    color x = $B.x b=$B.y
    color y = $B.y b=$B.x
  }
  tokens "B" modes=[a, b] default=a {
    color x = $A.x b=$A.y
    color y = $A.y b=$A.x
  }
}"##;
        let doc = crate::lang::parse_source(source, None, ParseMode::Strict)
            .expect("parse")
            .document;
        let mut check = ModeCheck::new(&doc, BTreeMap::new());
        let mut modes = ModeLists::new();
        assert_eq!(check.token("A", "x", &mut modes), EveryMode::Varies);
        assert_eq!(check.token("B", "y", &mut modes), EveryMode::Varies);
    }

    #[test]
    fn missing_modes_and_empty_default_mode_match_runtime_resolution() {
        let white = VariableValue::Color(ColorRgba::from_hex("#ffffff").expect("color"));
        let color_var = |name: &str, values: &[(&str, VariableValue)]| VariableDef {
            name: name.to_owned(),
            var_type: VariableType::Color,
            semantic: None,
            description: None,
            usage: None,
            values_by_mode: values
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
        };
        let mut doc = AkDesignDocument::default();
        let mut no_default = VariableCollection {
            name: "NoDefault".to_owned(),
            modes: Vec::new(),
            default_mode: String::new(),
            variables: BTreeMap::new(),
        };
        no_default.variables.insert(
            "only".to_owned(),
            color_var("only", &[("light", white.clone())]),
        );
        no_default
            .variables
            .insert("empty".to_owned(), color_var("empty", &[]));
        let mut missing_first = VariableCollection {
            name: "MissingFirst".to_owned(),
            modes: vec![
                VariableMode {
                    id: "light".to_owned(),
                    name: "Light".to_owned(),
                },
                VariableMode {
                    id: "dark".to_owned(),
                    name: "Dark".to_owned(),
                },
            ],
            default_mode: "light".to_owned(),
            variables: BTreeMap::from([(
                "dark_only".to_owned(),
                color_var("dark_only", &[("dark", white.clone())]),
            )]),
        };
        missing_first.variables.insert(
            "default_only".to_owned(),
            color_var("default_only", &[("light", white.clone())]),
        );
        doc.collections.insert("NoDefault".to_owned(), no_default);
        doc.collections
            .insert("MissingFirst".to_owned(), missing_first);
        let mut check = ModeCheck::new(&doc, BTreeMap::new());
        let mut modes = ModeLists::new();
        assert_eq!(
            check.token("NoDefault", "only", &mut modes),
            EveryMode::Same(white.clone())
        );
        assert_eq!(
            check.token("NoDefault", "empty", &mut modes),
            EveryMode::Varies
        );
        assert_eq!(
            check.token("MissingFirst", "dark_only", &mut modes),
            EveryMode::Varies
        );
        assert_eq!(
            check.token("MissingFirst", "default_only", &mut modes),
            EveryMode::Same(white)
        );
    }

    #[test]
    fn resolved_tokens_omits_empty_overrides_and_reads_legacy_json() {
        let white = VariableValue::Color(ColorRgba::from_hex("#ffffff").expect("color"));
        let empty = ResolvedTokens {
            active_modes: BTreeMap::from([("T".to_owned(), "light".to_owned())]),
            values: BTreeMap::from([("T.bg".to_owned(), white.clone())]),
            overrides: BTreeMap::new(),
        };
        let json = serde_json::to_string(&empty).expect("serialize");
        assert!(!json.contains("overrides"), "{json}");
        let roundtrip: ResolvedTokens = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(roundtrip, empty);

        let with_ov = ResolvedTokens {
            overrides: BTreeMap::from([("T.bg".to_owned(), white)]),
            ..empty
        };
        let ov_json = serde_json::to_string(&with_ov).expect("serialize");
        assert!(ov_json.contains("\"overrides\""), "{ov_json}");
        let ov_back: ResolvedTokens = serde_json::from_str(&ov_json).expect("deserialize");
        assert_eq!(ov_back, with_ov);
    }
}
