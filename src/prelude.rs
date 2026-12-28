//! Convenient re-exports for common `akort-design` workflows.

pub use crate::engine::{
    CheckReport, DesignDiffResult, DesignEngine, DesignEngineConfig, FormatReport, RenderRequest,
    RenderResult,
};
pub use crate::error::{DesignError, DesignResult, ErrorCode};
pub use crate::fs::{JailedFs, WorkspaceFs};
pub use crate::ir::{
    AkDesignDocument, BlurLook, CapabilityDiagnostic, CompiledFigArtifact, DiffChange, DiffKind,
    DiffOptions, DiffReport, EmojiSource, FigmaRounding, LintIssue, LintSeverity, NodeId, NodeKind,
    NodeRecord, ParseMode, ParsedModule, PixelDiffReport, RenderBackend, ResolvedRenderBackend,
    ThemeOverlay, ViewportSpec,
};
pub use crate::lang::{AkDesignFormatter, AkDesignParser, parse_source, parse_source_with_limits};
pub use crate::limits::{DesignLimits, RequestMemoryBudget};
pub use crate::lint::{LintConfig, LintPreset, LintReport, lint_view};
pub use crate::raster::SvgExportOutput;
pub use crate::traits::{DesignFormatter, DesignParser};
pub use crate::vcs::{diff_documents, format_diff_markdown};
