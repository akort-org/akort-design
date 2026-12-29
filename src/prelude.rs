//! Convenient re-exports for common `akort-design` workflows.

pub use crate::edit::{
    EditOp, EditRefusal, FillValue, OverrideEdit, SourcePatch, TextChange, apply_to_document,
    patch_source,
};
pub use crate::engine::edit::EditOutcome;
pub use crate::engine::inspect::{
    InspectAncestor, InspectClip, InspectDepth, InspectHit, InspectPicture, InspectReport,
    InspectRequest, InstanceOrigin,
};
pub use crate::engine::{
    CheckReport, CommitReport, DesignDiffResult, DesignEngine, DesignEngineConfig, FormatReport,
    ListCacheMode, ListCacheStatus, RenderRequest, RenderResult,
};
pub use crate::error::{DesignError, DesignResult, ErrorCode};
pub use crate::fs::{JailedFs, WorkspaceFs};
pub use crate::ir::{
    AkDesignDocument, BlurLook, CapabilityDiagnostic, ColorRgba, CompiledFigArtifact, DiffChange,
    DiffKind, DiffOptions, DiffReport, EmojiSource, FigmaRounding, LintIssue, LintSeverity, NodeId,
    NodeKind, NodeRecord, ParseMode, ParsedModule, PixelDiffReport, RenderBackend,
    ResolvedRenderBackend, ThemeOverlay, VariableValue, ViewportSpec,
};
pub use crate::lang::{AkDesignFormatter, AkDesignParser, parse_source, parse_source_with_limits};
pub use crate::limits::{DesignLimits, RequestMemoryBudget};
pub use crate::lint::{LintConfig, LintPreset, LintReport, lint_view};
pub use crate::perf::{
    CacheOutcome, Counter, GpuPass, OpStat, PaintOp, ProfileCounters, ProfileHandle, ProfileNote,
    ProfileReport, ProfileSession, Stage, StageCategory, StageStat,
};
pub use crate::raster::SvgExportOutput;
pub use crate::raster::display_list::live::{LivePatch, RebuildReason, patch_display_list};
pub use crate::traits::{DesignFormatter, DesignParser};
pub use crate::vcs::{diff_documents, format_diff_markdown};
