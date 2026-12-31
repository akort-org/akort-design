#![forbid(unsafe_code)]

mod autofix;
mod common;
mod contrast_modes;
mod cross_features;
mod dedup_merkle;
mod ignored_input;
mod manifest_lint;
mod mode_token_limits;
mod mode_tokens;
mod overlaps;
mod radius_autofix;
mod regressions;
mod reuse;
mod rules_contrast;
mod rules_contrast_bound_size;
mod rules_contrast_components;
mod rules_contrast_drawn;
mod rules_contrast_layers;
mod scoped_lint;
#[path = "../fixtures/shadow_document.rs"]
mod shadow_document;
mod style_findings;
mod token_alpha;
mod token_lint;
