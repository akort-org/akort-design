#![forbid(unsafe_code)]

mod autofix;
mod common;
mod dedup_merkle;
mod ignored_input;
mod overlaps;
mod regressions;
mod rules_contrast;
mod rules_contrast_components;
#[path = "../fixtures/shadow_document.rs"]
mod shadow_document;
mod token_alpha;
mod token_lint;
