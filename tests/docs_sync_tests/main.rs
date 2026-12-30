#![forbid(unsafe_code)]

mod cli;
mod markdown;
mod mcp;
mod readme;
mod snippets;
mod syntax_words;
mod topics;
mod words;

use std::fs;
use std::path::{Path, PathBuf};

pub(crate) const DOC_FILES: [&str; 5] = [
    "README.md",
    "language.md",
    "cli.md",
    "patterns.md",
    "troubleshooting.md",
];

pub(crate) fn repo_path(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
}

pub(crate) fn read_repo(rel: &str) -> String {
    fs::read_to_string(repo_path(rel)).unwrap_or_else(|err| panic!("read {rel}: {err}"))
}

pub(crate) fn read_doc(name: &str) -> String {
    read_repo(&format!("docs/{name}"))
}

pub(crate) fn names(topics: &[&str]) -> Vec<String> {
    topics.iter().map(|topic| (*topic).to_owned()).collect()
}
