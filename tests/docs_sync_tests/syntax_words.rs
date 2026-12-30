//! `docs/language.md` names every word that the parser accepts.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use crate::markdown;
use crate::words::{accepted_words, effect_words, has_word, struct_fields, table_words};
use crate::{read_doc, read_repo, repo_path};

/// Words that need no documentation, each with the reason.
const IGNORED: [(&str, &str); 1] = [(
    "extra",
    "the field that collects unknown keys of `[rules]`, not a key itself",
)];

/// Tables outside the parser that it looks words up in: file, table and column of the word.
const TABLES: [(&str, &str, isize); 7] = [
    ("src/ir/paint.rs", "INTERPOLATION_SPACES", -1),
    ("src/ir/paint.rs", "HUE_METHODS", -1),
    ("src/ir/pattern_words.rs", "PATTERN_TILES", -1),
    ("src/ir/pattern_words.rs", "PATTERN_ALIGNMENTS", -1),
    ("src/ir/guides.rs", "WORDS", 0),
    ("src/ir/documentation.rs", "VARIABLE_SCOPES", 0),
    ("src/ir/documentation.rs", "CODE_PLATFORMS", 0),
];

const MANIFEST_STRUCTS: [(&str, &str); 4] = [
    ("src/ir/project.rs", "ProjectManifest"),
    ("src/ir/project.rs", "ProjectRules"),
    ("src/ir/project.rs", "ProjectLimitsConfig"),
    ("src/ir/layout.rs", "ViewportSpec"),
];

/// Every accepted word with the source files that name it.
fn all_words() -> BTreeMap<String, BTreeSet<String>> {
    let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut add = |file: &str, words: BTreeSet<String>| {
        for word in words {
            found.entry(word).or_default().insert(file.to_owned());
        }
    };
    let dir = "src/lang/parser";
    for entry in fs::read_dir(repo_path(dir)).expect("parser sources") {
        let name = entry.expect("entry").file_name();
        let name = name.to_str().expect("UTF-8 name");
        if name.ends_with(".rs") {
            let file = format!("{dir}/{name}");
            add(&file, accepted_words(&read_repo(&file)));
        }
    }
    let effects = "src/ir/effect_words.rs";
    add(effects, effect_words(&read_repo(effects)));
    for (file, table, column) in TABLES {
        add(file, table_words(&read_repo(file), table, column));
    }
    for (file, name) in MANIFEST_STRUCTS {
        add(file, struct_fields(&read_repo(file), name));
    }
    let exports = "src/ir/export_preset.rs";
    let mut words = BTreeSet::from([akort_design::ir::EXPORT_UNSET.to_owned()]);
    words.extend(akort_design::ir::EXPORT_FORMATS.map(akort_design::ir::export_word));
    for option in akort_design::ir::EXPORT_OPTIONS {
        words.insert(option.name.to_owned());
        if let akort_design::ir::ExportValueKind::Words(values) = option.kind {
            let values = values
                .iter()
                .map(|value| akort_design::ir::export_word(value));
            words.extend(values);
        }
    }
    add(exports, words);
    found
}

fn missing(words: &BTreeMap<String, BTreeSet<String>>, doc: &str) -> Vec<String> {
    let code = markdown::parse(doc).code();
    let is_ignored = |word: &str| IGNORED.iter().any(|(own, _)| *own == word);
    words
        .iter()
        .filter(|(word, _)| !is_ignored(word) && !has_word(&code, word))
        .map(|(word, files)| {
            let files: Vec<&str> = files.iter().map(String::as_str).collect();
            format!("`{word}` ({})", files.join(", "))
        })
        .collect()
}

#[test]
fn every_word_of_the_parser_is_in_the_language_reference() {
    let missing = missing(&all_words(), &read_doc("language.md"));
    assert!(
        missing.is_empty(),
        "{} accepted words are not in docs/language.md:\n{}",
        missing.len(),
        missing.join("\n")
    );
}

#[test]
fn the_scan_finds_known_words_of_every_kind() {
    let words = all_words();
    for (word, file) in [
        ("artboard", "src/lang/parser/primitives.rs"),
        ("corner-smoothing", "src/lang/parser/nodes.rs"),
        ("prop-ref", "src/lang/parser/nodes.rs"),
        ("justify", "src/lang/parser/layout_text.rs"),
        ("inner-shadow", "src/lang/parser/paints_effects.rs"),
        ("link-new-tab", "src/lang/parser/links.rs"),
        ("instance-swap", "src/lang/parser/props_overrides.rs"),
        ("theme-override", "src/lang/parser/mod.rs"),
        ("line-arrow", "src/lang/parser/vectors.rs"),
        ("backdrop-blur", "src/ir/effect_words.rs"),
        ("duo", "src/ir/effect_words.rs"),
        ("radius", "src/ir/effect_words.rs"),
        ("secondary-color", "src/ir/effect_words.rs"),
        ("srgb-linear", "src/ir/paint.rs"),
        ("vertical-hexagonal", "src/ir/pattern_words.rs"),
        ("stretch", "src/ir/guides.rs"),
        ("width-height", "src/ir/documentation.rs"),
        ("crop-marks", "src/ir/export_preset.rs"),
        ("max_artboards_per_screen", "src/ir/project.rs"),
    ] {
        let files = words.get(word);
        assert!(
            files.is_some_and(|files| files.contains(file)),
            "`{word}` not found in {file}: {files:?}"
        );
    }
    assert!(words.len() >= 350, "only {} words", words.len());
    for (word, reason) in IGNORED {
        assert!(words.contains_key(word), "stale entry `{word}`: {reason}");
    }
}

#[test]
fn an_undocumented_word_is_reported_with_its_file() {
    let source = r#"match key { "w" => 1, "brand-new" => 2 }"#;
    let files = BTreeSet::from(["parser.rs".to_owned()]);
    let words = accepted_words(source);
    let words = words
        .into_iter()
        .map(|word| (word, files.clone()))
        .collect();
    let doc = "The brand-new `w` sets the `width`.\n";
    assert_eq!(missing(&words, doc), ["`brand-new` (parser.rs)"]);
    assert_eq!(missing(&words, "Say `width`.\n").len(), 2);
}

/// Names in brackets behind a word: "`row` (`horizontal`)" or "`clip` (alias `clips`)".
fn stated_aliases(doc: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in markdown::parse(doc).prose {
        for (at, _) in line.match_indices("` (") {
            let rest = &line[at + 3..];
            let inside = rest.split(')').next().unwrap_or("");
            let inside = inside.strip_prefix("aliases ").unwrap_or(inside);
            let inside = inside.strip_prefix("alias ").unwrap_or(inside);
            let names = inside.split([',', ';']).map_while(|name| {
                let name = name.trim().strip_prefix('`')?;
                name.split_once('`').map(|(name, _)| name)
            });
            let is_name = |name: &&str| {
                name.starts_with(|c: char| c.is_ascii_lowercase())
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            };
            found.extend(names.filter(is_name).map(str::to_owned));
        }
    }
    found
}

#[test]
fn every_stated_alias_is_a_word_of_the_parser() {
    let words = all_words();
    let aliases = stated_aliases(&read_doc("language.md"));
    assert!(aliases.len() >= 25, "only {aliases:?}");
    let wrong: Vec<&String> = aliases
        .iter()
        .filter(|name| !words.contains_key(*name))
        .collect();
    assert!(wrong.is_empty(), "the parser does not know {wrong:?}");
    let line = "| `cap` (`x-cap`) | `a` (alias `b`; CSS `c`), `d` (CSS `e`), `f` (`g`, `h`) |\n";
    assert_eq!(stated_aliases(line), ["x-cap", "b", "g", "h"]);
}

#[test]
fn the_documentation_states_the_id_rule_of_the_parser() {
    for file in ["language.md", "troubleshooting.md"] {
        assert!(
            read_doc(file).contains(akort_design::ir::SOURCE_ID_PATTERN),
            "{file}"
        );
    }
}
