//! Turns the loaded modules of a project back into source text.

use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{ParseMode, ParsedModule};
use crate::lang::AkDesignFormatter;
use crate::limits::DesignLimits;
use crate::linker::sha256_hex;

/// Formats `module`, which was loaded from its file under `mode`, with the comments of that file.
///
/// # Errors
/// Returns [`DesignError::Merge`] if the file no longer has the digest `sha256`, and what
/// [`AkDesignFormatter::format_source`] returns.
pub(super) fn format_loaded_module(
    fs: &dyn WorkspaceFs,
    module: &ParsedModule,
    sha256: &str,
    mode: ParseMode,
    limits: &DesignLimits,
) -> DesignResult<String> {
    let rel_path = &module.rel_path;
    let source = fs.read_to_string(rel_path, limits.max_source_bytes)?;
    if sha256_hex(source.as_bytes()) != sha256 {
        return Err(DesignError::Merge(format!(
            "file `{rel_path}` changed while it was being formatted"
        )));
    }
    AkDesignFormatter::new().format_source(&source, module, mode, limits)
}
