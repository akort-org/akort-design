//! Edits of a design and the source changes they stand for.

mod comments;
mod op;
mod plan;
mod source_patch;

pub use op::{EditOp, EditRefusal, FillValue, OverrideEdit, SourcePatch, TextChange};
pub use source_patch::{apply_to_document, patch_source};
