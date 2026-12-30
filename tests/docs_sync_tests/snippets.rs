//! Every design in the documentation works as it stands.

use std::collections::BTreeMap;
use std::fs;

use akort_design::DesignEngine;
use akort_design::assets::ValidationMode;
use akort_design::ir::LintSeverity;
use tempfile::TempDir;

use crate::markdown::{self, Fence};
use crate::{DOC_FILES, read_doc};

struct Project {
    /// Place in the documentation.
    at: String,
    files: BTreeMap<String, String>,
}

/// Each block alone, and the blocks with `file=` of one section together.
fn projects(doc: &str, text: &str) -> Vec<Project> {
    let mut alone = Vec::new();
    let mut sections: BTreeMap<String, Project> = BTreeMap::new();
    for fence in markdown::parse(text).fences {
        let Fence {
            body,
            line,
            section,
            ..
        } = &fence;
        match (fence.lang(), fence.file()) {
            ("akd", None) => alone.push(Project {
                at: format!("{doc}:{line}"),
                files: BTreeMap::from([("design.akd".to_owned(), body.clone())]),
            }),
            ("akd" | "toml", Some(file)) => {
                let project = sections.entry(section.clone()).or_insert_with(|| Project {
                    at: format!("{doc}:{line} \"{section}\""),
                    files: BTreeMap::new(),
                });
                let old = project.files.insert(file.to_owned(), body.clone());
                assert!(old.is_none(), "{doc}:{line}: `{file}` twice in `{section}`");
            }
            _ => {}
        }
    }
    alone.extend(sections.into_values());
    alone
}

impl Project {
    /// The designs that no other file uses.
    fn entries(&self) -> Vec<&str> {
        let is_used = |file: &str| {
            let stem = file.strip_suffix(".akd").unwrap_or(file);
            self.files
                .values()
                .flat_map(|text| text.lines())
                .any(|line| {
                    let line = line.trim();
                    [file, stem]
                        .iter()
                        .any(|path| line.starts_with(&format!("use \"{path}\"")))
                })
        };
        let designs = self.files.keys().filter(|file| file.ends_with(".akd"));
        designs
            .map(String::as_str)
            .filter(|file| !is_used(file))
            .collect()
    }

    fn problems(&self) -> Vec<String> {
        let dir = TempDir::new().expect("tempdir");
        for (file, text) in &self.files {
            let path = dir.path().join(file);
            fs::create_dir_all(path.parent().expect("parent")).expect("create directory");
            fs::write(path, text).expect("write snippet");
        }
        let engine = DesignEngine::new(dir.path()).expect("engine");
        let entries = self.entries();
        let mut problems = Vec::new();
        if entries.is_empty() {
            problems.push(format!("{}: no design to check", self.at));
        }
        for entry in entries {
            let mut add = |what: String| problems.push(format!("{} {entry}: {what}", self.at));
            match engine.check(entry, ValidationMode::StrictAuthoring) {
                Ok(report) => {
                    let issues = report.validation.issues.iter().chain(&report.lint.issues);
                    let errors = issues.filter(|issue| issue.severity == LintSeverity::Error);
                    let before = errors.map(|issue| add(issue.message.clone())).count();
                    if before == 0 && !report.passed {
                        add("the check did not pass".to_owned());
                    }
                }
                Err(err) => add(err.to_string()),
            }
            if let Err(err) = engine.compile_to_fig(entry, None, None) {
                add(format!("build: {err}"));
            }
        }
        problems
    }
}

#[test]
fn every_design_in_the_documentation_checks_and_builds() {
    let mut problems = Vec::new();
    let mut in_patterns = 0;
    for doc in DOC_FILES {
        let projects = projects(doc, &read_doc(doc));
        if doc == "patterns.md" {
            in_patterns = projects.iter().map(|own| own.entries().len()).sum();
        }
        problems.extend(projects.iter().flat_map(Project::problems));
    }
    assert!(
        problems.is_empty(),
        "designs in docs/ do not work:\n{}",
        problems.join("\n")
    );
    assert!(
        in_patterns >= 5,
        "only {in_patterns} designs in patterns.md"
    );
}

#[test]
fn a_broken_design_is_reported_and_a_fragment_is_not() {
    let text = "## A\n```akd\ndesign \"X\" version=1 { nonsense }\n```\n```akd-fragment\nw=\n```\n";
    let found = projects("x.md", text);
    assert_eq!(found.len(), 1);
    let problems = found[0].problems();
    assert!(
        problems[0].starts_with("x.md:2 design.akd: "),
        "{problems:?}"
    );
}

#[test]
fn blocks_of_one_section_are_one_project() {
    let text = "## A\n```toml file=akdesign.toml\nname = \"a\"\n```\n```akd file=t.akd\n```\n\
        ```akd file=s.akd\nuse \"t.akd\" as t\n```\n## B\n```akd file=t.akd\n```\n";
    let found = projects("x.md", text);
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].files.len(), 3);
    assert_eq!(found[0].entries(), ["s.akd"]);
}
