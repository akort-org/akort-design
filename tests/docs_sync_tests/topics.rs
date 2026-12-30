//! Topics, aliases and search of `docs_embed`.

use std::collections::{BTreeMap, BTreeSet};

use akort_design::DesignError;
use akort_design::docs_embed::{DocEntry, DocsResponse, SearchHit, TopicEntry, lookup};

use crate::{DOC_FILES, markdown, names, read_doc, read_repo};

fn index() -> (String, Vec<TopicEntry>) {
    match lookup(&[], None).expect("index") {
        DocsResponse::Index {
            cheat_sheet,
            topics,
        } => (cheat_sheet, topics),
        other => panic!("{other:?}"),
    }
}

fn docs(topics: &[&str]) -> Vec<DocEntry> {
    match lookup(&names(topics), None).unwrap_or_else(|err| panic!("{topics:?}: {err}")) {
        DocsResponse::Docs { docs } => docs,
        other => panic!("{other:?}"),
    }
}

fn slugs(topics: &[&str]) -> Vec<String> {
    docs(topics).into_iter().map(|doc| doc.topic).collect()
}

/// The names of `SPECS` in the source of the command line.
pub(crate) fn commands() -> Vec<String> {
    let source = read_repo("src/bin/akort_design/args.rs");
    let start = source.find("const SPECS").expect("SPECS");
    let table = &source[start..start + source[start..].find("\n];").expect("end of SPECS")];
    let rows = table.split("\n    (").skip(1);
    let commands = rows.map(|row| row.split('"').nth(1).expect("name").to_owned());
    commands.collect()
}

#[test]
fn the_index_is_small_and_counts_its_lines() {
    let (cheat_sheet, topics) = index();
    assert!(cheat_sheet.starts_with("## Cheat sheet"));
    let text = lookup(&[], None).expect("index").to_text();
    let (lines, bytes) = (text.lines().count(), text.len());
    assert!(lines <= 160, "{lines} lines");
    assert!(bytes <= 6 * 1024, "{bytes} bytes");
    let listed = bytes - cheat_sheet.len();
    assert!(listed <= 1300, "the index takes {listed} bytes");
    for topic in &topics {
        let own = &docs(&[topic.name])[0];
        assert_eq!(own.lines, own.content.lines().count(), "{}", topic.name);
        assert_eq!(own.lines, topic.lines, "{}", topic.name);
        assert!(text.contains(&format!("- {} ({} lines): ", topic.name, topic.lines)));
    }
}

#[test]
fn every_alias_gives_its_topic_and_none_clash() {
    let (_, topics) = index();
    let mut seen: BTreeMap<&str, &str> = BTreeMap::new();
    for topic in &topics {
        for name in topic.aliases.iter().chain([&topic.name]) {
            let old = seen.insert(name, topic.name);
            assert_eq!(old, None, "`{name}` is also a name of `{}`", topic.name);
            assert_eq!(slugs(&[&name.to_uppercase()]), [topic.name], "{name}");
        }
    }
    for (alias, slug) in [
        ("syntax", "language"),
        ("text", "typography"),
        ("gradients", "paints"),
        ("corners", "strokes"),
        ("manifest", "header"),
        ("images", "nodes"),
        ("modes", "tokens"),
        ("Exit codes", "cli"),
        ("recipes", "patterns"),
        ("errors", "troubleshooting"),
    ] {
        assert_eq!(slugs(&[alias]), [slug]);
    }
}

#[test]
fn the_narrow_topics_cover_the_whole_language() {
    let (_, topics) = index();
    let narrow = topics
        .iter()
        .filter(|topic| !matches!(topic.name, "language" | "all"));
    let covered: BTreeSet<String> = narrow
        .flat_map(|topic| docs(&[topic.name]))
        .flat_map(|doc| doc.content.lines().map(str::to_owned).collect::<Vec<_>>())
        .collect();
    let language = read_doc("language.md");
    let parsed = markdown::parse(&language);
    assert!(parsed.titles(2).len() >= 16);
    for title in parsed.titles(2) {
        assert!(covered.contains(&format!("## {title}")), "{title}");
    }
}

#[test]
fn whole_documents_are_the_files() {
    let all = &docs(&["all"])[0].content;
    for file in DOC_FILES {
        let text = read_doc(file);
        assert!(all.contains(text.trim_end()), "{file}");
    }
    assert_eq!(docs(&["cli"])[0].content, read_doc("cli.md").trim_end());
}

#[test]
fn every_command_has_a_section_of_its_own() {
    let commands = commands();
    assert!(commands.len() >= 15, "{commands:?}");
    let reference = read_doc("cli.md");
    let parsed = markdown::parse(&reference);
    let titles = parsed.titles(3);
    let missing: Vec<_> = commands
        .iter()
        .filter(|command| !titles.contains(&command.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "no `### ` in docs/cli.md for {missing:?}"
    );
    for command in &commands {
        let own = &docs(&[command])[0];
        // These two name a part of the language first.
        if matches!(command.as_str(), "tokens" | "icons") {
            assert!(!own.content.starts_with("###"), "{command}");
        } else {
            assert!(own.content.starts_with(&format!("### {command}")));
        }
    }
}

#[test]
fn several_topics_come_in_order_and_once() {
    assert_eq!(
        slugs(&["tokens", "layout", "effects"]),
        ["tokens", "layout", "effects"]
    );
    assert_eq!(slugs(&["fills", "layout", "masks"]), ["paints", "layout"]);
    assert_eq!(
        slugs(&["effects", "language", "cli", "text"]),
        ["language", "cli"]
    );
    assert_eq!(slugs(&["cli", "all", "language"]), ["all"]);
    let text = lookup(&names(&["layout", "effects"]), None);
    let text = text.expect("two topics").to_text();
    let first = text.find("===== layout =====\n## Layout and sizing");
    let second = text.find("===== effects =====\n## Effects");
    assert!(first == Some(0) && second > first, "{text}");
}

#[test]
fn one_unknown_topic_fails_the_call() {
    let err = lookup(&names(&["layout", "nonsense", "effects"]), None).unwrap_err();
    assert!(matches!(err, DesignError::NotFound(_)), "{err:?}");
    let message = err.to_string();
    for word in ["`nonsense`", "quickstart", "layout", "troubleshooting"] {
        assert!(message.contains(word), "{message}");
    }
    let err = lookup(&names(&["nonsense"]), Some("fill")).unwrap_err();
    assert!(matches!(err, DesignError::NotFound(_)));
    let err = lookup(&[], Some("  ")).unwrap_err();
    assert!(matches!(err, DesignError::InvalidParams(_)));
}

struct Found {
    total: usize,
    shown: usize,
    omitted: usize,
    hits: Vec<SearchHit>,
    more: Vec<&'static str>,
    text: String,
}

fn search(topics: &[&str], query: &str) -> Found {
    let found = lookup(&names(topics), Some(query)).expect("search");
    let text = found.to_text();
    match found {
        DocsResponse::Search {
            total_sections,
            shown_sections,
            omitted_lines,
            hits,
            more,
            ..
        } => Found {
            total: total_sections,
            shown: shown_sections,
            omitted: omitted_lines,
            hits,
            more,
            text,
        },
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_broad_search_is_capped_and_says_so() {
    for query in ["fill", "e", "a", "design", "`"] {
        let found = search(&[], query);
        let lines = found.text.lines().count();
        assert!(lines <= 150, "`{query}`: {lines} lines");
        // Panics on a code block that is not closed.
        markdown::parse(&found.text);
        assert!(found.shown <= 5 && found.shown <= found.total, "`{query}`");
        let rest = found.total - found.shown;
        assert_eq!(rest > 0, !found.more.is_empty(), "`{query}`");
        if rest > 0 {
            let note = format!("{rest} more sections match, in: {}", found.more.join(", "));
            assert!(found.text.contains(&note), "`{query}`: {}", found.text);
        }
        if found.omitted > 0 {
            let note = format!("{} more matching lines", found.omitted);
            assert!(found.text.contains(&note), "`{query}`: {}", found.text);
        }
    }
    let cut = search(&[], "card with auto-layout").text;
    assert!(cut.contains("...\n```\n"), "{cut}");
    let broad = search(&[], "e");
    assert!(broad.shown == 5 && broad.total > 5, "{}", broad.text);
}

#[test]
fn a_heading_match_comes_first_and_every_hit_is_where_it_says() {
    let found = search(&[], "BLEND modes");
    assert_eq!(found.hits[0].section, "Blend modes and masks");
    assert_eq!(found.hits[0].topic, "paints");
    for query in ["fill", "text", "line-height"] {
        for hit in search(&[], query).hits {
            let is_there = DOC_FILES.iter().any(|file| {
                let text = read_doc(file);
                let lines: Vec<&str> = text.lines().skip(hit.line - 1).collect();
                lines.join("\n").starts_with(&hit.text)
            });
            assert!(is_there, "{hit:?}");
        }
    }
}

#[test]
fn a_search_for_reuse_starts_with_when_to_reuse() {
    let found = search(&[], "reuse");
    let first = &found.hits[0];
    assert_eq!((first.topic, first.section), ("patterns", "When to reuse"));
    let rule = "States are variants, content is overrides.";
    assert!(first.text.contains(rule), "{}", first.text);
    assert!(index().0.contains(rule));
}

#[test]
fn a_search_within_topics_stays_there() {
    let found = search(&["effects", "strokes"], "e");
    assert!(found.total > 0);
    let topics = found.hits.iter().map(|hit| hit.topic).chain(found.more);
    for topic in topics {
        assert!(matches!(topic, "effects" | "strokes"), "{topic}");
    }
    let none = search(&[], "zzz-no-such-word");
    assert_eq!((none.total, none.shown, none.hits.len()), (0, 0, 0));
}
