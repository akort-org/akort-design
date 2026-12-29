//! Whether the texts that an import writes can be read again.

use crate::error::DesignError;
use crate::ir::{CapabilityDiagnostic, EditPlan, ParseMode};
use crate::lang::parser::parse_source_with_limits;
use crate::limits::DesignLimits;
use crate::source_path::is_source_path;

/// One line for each text of `plan` that no command could read, which is a mistake of ours and not of the file.
///
/// The record in the envelope is whole, so nothing is lost; but a build would stop there.
pub fn unreadable_texts(plan: &EditPlan, limits: &DesignLimits) -> Vec<CapabilityDiagnostic> {
    let texts = plan.writes.iter();
    let texts = texts.filter(|write| is_source_path(&write.rel_path));
    let errors = texts.filter_map(|write| {
        let path = write.rel_path.as_str();
        let read = std::str::from_utf8(&write.contents)
            .map_err(|error| DesignError::Codec(error.to_string()))
            .and_then(|text| {
                parse_source_with_limits(text, Some(path), ParseMode::LosslessImport, limits)
            });
        read.err().map(|error| (path, error))
    });
    let errors = errors.map(|(path, error)| CapabilityDiagnostic {
        code: "ImportedTextUnreadable".to_owned(),
        node_id: None,
        message: format!(
            "`{path}` was written from the .fig file, but no command can read it: {error}; please report this, and correct the line to go on"
        ),
    });
    errors.collect()
}
