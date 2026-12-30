//! Standalone pure-Rust headless UI design engine, `.akd` DSL compiler,
//! lossless binary `.fig` importer/exporter, deterministic GPU (`wgpu`/WGSL) and
//! CPU rasterizer + SVG renderer, design linter, structural and pixel diff
//! engine, Git VCS toolkit, and read-only Figma-compatible MCP server.
//!
//! The entire crate compiles with `#![forbid(unsafe_code)]`, zero native C
//! `*-sys` bindings, and concrete typed IR structs throughout.
//!
//! # Architecture Pipeline
//!
//! 1. **Authoring & Import** — Parse static `.akd` files ([`lang`]) and link
//!    modular projects ([`linker`], [`split_io`]), or decode binary `.fig` Kiwi
//!    archives ([`kiwi`]) into an [`AkDesignDocument`] plus [`ir::AssetStore`].
//! 2. **Resolution & Layout** — Resolve multi-mode design tokens and theme
//!    overlays ([`variables`]), expand component instances ([`scene`]), shape
//!    text and bundled Lucide icons ([`text_icons`]), and compute Taffy layout
//!    boxes ([`layout`]) into an [`ir::ResolvedView`].
//! 3. **Unified Rendering** — Record a shared [`raster::display_list::DisplayList`]
//!    once and replay it through the `wgpu`/WGSL GPU backend (feature `gpu`),
//!    the pure-Rust CPU rasterizer (`tiny-skia` + exact paint/blur/stroke math),
//!    or the SVG exporter ([`raster::svg_export`]).
//! 4. **Verification & Tooling** — Run design lint rules ([`lint`]), semantic
//!    and pixel diffs or three-way merges ([`vcs`], [`raster::pixel_diff`]),
//!    code-connect inspection ([`codegen`], [`inspector_bridge`]), and the
//!    read-only MCP server ([`mcp`]), all orchestrated by [`DesignEngine`]
//!    inside a root-scoped [`JailedFs`] workspace.
//!
//! # Cargo Features
//!
//! | Feature | Default | Behavior |
//! |---|---|---|
//! | `gpu` | Yes | Enables the `wgpu`/WGSL GPU backend (`RenderBackend::Gpu` and GPU selection under `RenderBackend::Auto`). |
//! | `wasm` | No | Enables `wasm-bindgen`, `wasm-bindgen-futures`, `web-sys`, and `js-sys` bindings for `wasm32-unknown-unknown` (adds `raster::gpu::wasm_canvas` when combined with `gpu`). |
//! | `default-features = false` | — | Pure-Rust CPU rasterizer and SVG exporter only. `RenderBackend::Gpu` returns an error; `RenderBackend::Auto` falls back to CPU with a structured [`ir::CapabilityDiagnostic`]. |
//!
//! # Core Workflows
//!
//! Import the curated facade via [`prelude`] or top-level re-exports.
//!
//! ## Parse, Inspect, and Format `.akd`
//!
//! ```
//! use akort_design::prelude::*;
//!
//! const SRC: &str = r#"
//! design "Status Card" version=1 {
//!   tokens "Theme" modes=[dark, light] {
//!     color bg.surface = #111827 light=#ffffff
//!     color text.main  = #f9fafb light=#111827
//!   }
//!   artboard "Card" id="card" w=320 h=120 fill=$bg.surface layout=column p=16 gap=8 {
//!     text "Ready" id="card.title" font="Inter" weight=600 size=18 color=$text.main
//!   }
//! }
//! "#;
//!
//! let parsed = parse_source(SRC, Some("card.akd"), ParseMode::Strict)?;
//! let doc = &parsed.document;
//! assert_eq!(doc.name, "Status Card");
//! assert_eq!(doc.pages.len(), 1);
//! assert!(doc.collections.contains_key("Theme"));
//! assert!(doc.nodes.contains_key(&NodeId::new("card.title")));
//!
//! let formatted = AkDesignFormatter::new().format(doc);
//! assert!(formatted.contains("design \"Status Card\""));
//! # Ok::<(), DesignError>(())
//! ```
//!
//! ## Compile `.akd` to `.fig` and Render PNG + SVG on CPU
//!
//! ```
//! use akort_design::prelude::*;
//!
//! let dir = tempfile::tempdir()?;
//! std::fs::write(
//!     dir.path().join("card.akd"),
//!     r#"
//! design "Render Demo" version=1 {
//!   artboard "Card" id="card" w=200 h=100 fill=#1e293b layout=column p=16 {
//!     text "Hello" id="card.label" font="Inter" weight=600 size=16 color=#f8fafc
//!   }
//! }
//! "#,
//! )?;
//!
//! let engine = DesignEngine::new(dir.path())?;
//! let fig = engine.compile_to_fig("card.akd", None, None)?;
//! assert!(fig.bytes_len > 0);
//! assert!(!fig.sha256.is_empty());
//!
//! let req = RenderRequest {
//!     backend: RenderBackend::Cpu,
//!     scale: 1.0,
//!     ..RenderRequest::default()
//! };
//! let png = engine.render("card.akd", Some("card"), &req)?;
//! assert_eq!(png.backend_used(), ResolvedRenderBackend::Cpu);
//! assert!(png.output.png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
//! assert_eq!((png.output.image.width, png.output.image.height), (200, 100));
//!
//! let svg = engine.export_svg("card.akd", Some("card"), None, None)?;
//! assert!(svg.svg.contains("<svg"));
//! assert!(svg.svg.contains("Hello"));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! ## Display-List Cache
//!
//! ```
//! use akort_design::prelude::*;
//!
//! let dir = tempfile::tempdir()?;
//! std::fs::write(
//!     dir.path().join("badge.akd"),
//!     r#"
//! design "Cache Demo" version=1 {
//!   artboard "Badge" id="badge" w=120 h=48 fill=#0f172a {
//!     rect "Dot" id="dot" x=12 y=12 w=24 h=24 fill=#22c55e
//!   }
//! }
//! "#,
//! )?;
//!
//! let engine = DesignEngine::new(dir.path())?;
//! let req = RenderRequest {
//!     backend: RenderBackend::Cpu,
//!     scale: 1.0,
//!     ..RenderRequest::default()
//! };
//!
//! let first = engine.render("badge.akd", Some("badge"), &req)?;
//! assert_eq!(first.list_cache, ListCacheStatus::Stored);
//!
//! let second = engine.render("badge.akd", Some("badge"), &req)?;
//! assert_eq!(second.list_cache, ListCacheStatus::Hit);
//! assert_eq!(first.output.png_sha256, second.output.png_sha256);
//!
//! let uncached = engine.render(
//!     "badge.akd",
//!     Some("badge"),
//!     &RenderRequest {
//!         list_cache: ListCacheMode::Off,
//!         ..req
//!     },
//! )?;
//! assert_eq!(uncached.list_cache, ListCacheStatus::Off);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! ## Inspect a Rendered Pixel
//!
//! ```
//! use akort_design::prelude::*;
//!
//! let dir = tempfile::tempdir()?;
//! std::fs::write(
//!     dir.path().join("card.akd"),
//!     r#"
//! design "Inspect Demo" version=1 {
//!   artboard "Card" id="card" w=160 h=80 fill=#0f172a {
//!     rect "Accent" id="accent" x=20 y=20 w=40 h=40 fill=#3b82f6
//!   }
//! }
//! "#,
//! )?;
//!
//! let engine = DesignEngine::new(dir.path())?;
//! let req = InspectRequest {
//!     x: 32.0,
//!     y: 32.0,
//!     depth: InspectDepth::All,
//!     pad_px: 12,
//!     render: RenderRequest {
//!         backend: RenderBackend::Cpu,
//!         scale: 1.0,
//!         ..RenderRequest::default()
//!     },
//! };
//! let report = engine.inspect_at("card.akd", Some("card"), &req)?;
//! assert_eq!(report.pixel, [32, 32]);
//! assert_eq!(report.rgba, [0x3b, 0x82, 0xf6, 0xff]);
//! assert_eq!(report.hits.first().map(|h| h.node_id.as_str()), Some("accent"));
//! assert!(report.hits[0].element.is_some());
//! assert!(report.context.png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! ## Apply Verified Source Edits
//!
//! ```
//! use akort_design::prelude::*;
//!
//! let dir = tempfile::tempdir()?;
//! let path = dir.path().join("banner.akd");
//! std::fs::write(
//!     &path,
//!     r#"
//! design "Edit Demo" version=1 {
//!   artboard "Hero" id="hero" w=160 h=80 fill=#0f172a {
//!     rect "Accent" id="accent" x=16 y=16 w=48 h=48 fill=#3b82f6
//!   }
//! }
//! "#,
//! )?;
//!
//! let engine = DesignEngine::new(dir.path())?;
//! let outcome = engine.apply_edits(
//!     "banner.akd",
//!     &[EditOp::SetFill {
//!         node: NodeId::new("accent"),
//!         index: 0,
//!         value: FillValue::Color(ColorRgba::from_hex("#ef4444").ok_or("bad hex")?),
//!     }],
//! )?;
//! match outcome {
//!     EditOutcome::Committed(report) => assert_eq!(report.applied_writes, 1),
//!     EditOutcome::Refused { op, reason } => {
//!         return Err(format!("op {op} refused: {reason}").into());
//!     }
//! }
//! assert!(std::fs::read_to_string(&path)?.contains("#ef4444"));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! ## Lint a Design
//!
//! ```
//! use akort_design::prelude::*;
//!
//! let dir = tempfile::tempdir()?;
//! std::fs::write(
//!     dir.path().join("screen.akd"),
//!     r#"
//! design "Lint Demo" version=1 {
//!   artboard "Screen" id="screen" w=320 h=180 fill=#ffffff {
//!     frame "Frame 1" id="empty-box" x=10 y=10 w=80 h=40
//!   }
//! }
//! "#,
//! )?;
//!
//! let engine = DesignEngine::new(dir.path())?;
//! let report = engine.lint(
//!     "screen.akd",
//!     &LintConfig::for_preset(LintPreset::All),
//!     None,
//!     None,
//! )?;
//! assert!(!report.issues.is_empty());
//! assert!(report.issues.iter().any(|i| i.node_id.as_deref() == Some("empty-box")));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! ## Structural and Pixel Diff
//!
//! ```
//! use akort_design::prelude::*;
//!
//! let dir = tempfile::tempdir()?;
//! std::fs::write(
//!     dir.path().join("v1.akd"),
//!     r#"
//! design "Banner" version=1 {
//!   artboard "Hero" id="hero" w=160 h=80 fill=#0f172a {
//!     rect "Accent" id="accent" x=16 y=16 w=48 h=48 fill=#3b82f6
//!   }
//! }
//! "#,
//! )?;
//! std::fs::write(
//!     dir.path().join("v2.akd"),
//!     r#"
//! design "Banner" version=1 {
//!   artboard "Hero" id="hero" w=160 h=80 fill=#0f172a {
//!     rect "Accent" id="accent" x=16 y=16 w=48 h=48 fill=#ef4444
//!   }
//! }
//! "#,
//! )?;
//!
//! let engine = DesignEngine::new(dir.path())?;
//! let diff = engine.diff("v1.akd", "v2.akd", Some("hero"), true, DiffOptions::default())?;
//! assert!(!diff.semantic.changes.is_empty());
//! assert!(diff.visual.as_ref().is_some_and(|v| v.changed_pixels > 0));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Errors, Limits, and Diagnostics
//!
//! Fallible APIs return [`DesignResult`], with [`DesignError`] carrying a stable
//! [`ErrorCode`] via [`DesignError::code`]. Resource usage is bounded by
//! [`DesignLimits`] (with a [`DesignLimits::large_file`] profile and immutable
//! hard ceilings via [`DesignLimits::clamped_to_hard_ceilings`]) and tracked
//! per request with [`limits::RequestMemoryBudget`] (by default
//! [`limits::MAX_PEAK_REQUEST_BYTES`]). Per-image surface caps enforce
//! [`limits::MAX_RENDER_PIXELS`] on GPU and [`limits::MAX_CPU_RENDER_PIXELS`] on
//! CPU. Workspace I/O is confined by [`JailedFs`], which rejects traversal
//! outside the workspace root with [`DesignError::PathOutsideRoot`].
//!
//! Approximations, backend fallbacks, and unsupported Figma constructs are
//! never swallowed silently; they are returned as structured
//! [`ir::CapabilityDiagnostic`] records on render, diff, and import outputs. For
//! compilation use [`DesignEngine::compile_to_fig_reported`], because
//! [`DesignEngine::compile_to_fig`] returns the artifact alone.
//!
//! # Fonts, `--font-dir`, `OPENPENCIL_FONT_DIRS`, and Color Emoji
//!
//! Two font families (`Inter` and `JetBrains Mono`) and 105 Lucide SVG icons
//! are embedded in the crate so headless rendering works with zero external
//! assets. On non-`wasm32` targets, [`DesignEngine`] initializes
//! [`text_icons::CosmicTextShaper::with_extra_font_dirs`], which searches
//! [`DesignEngineConfig::font_dirs`] first and then the `OPENPENCIL_FONT_DIRS`
//! environment variable (`PATH`-separated directories, scanned recursively up
//! to depth 16 for `.ttf`, `.otf`, `.ttc`, and `.otc` files, up to 512 MiB
//! total, and also consulted for color emoji fonts):
//!
//! - A loaded font whose family matches a built-in face replaces that built-in
//!   face and records a `BuiltInFontReplaced` diagnostic.
//! - Byte-identical copies of embedded fonts are skipped without diagnostics.
//! - Missing directories, unreadable files, or invalid font binaries emit
//!   `FontDirUnusable` diagnostics while remaining valid fonts still load.
//!
//! Color emoji font selection is controlled by [`EmojiSource`] on
//! [`DesignEngineConfig::emoji`] (and optionally overridden per render on
//! [`RenderRequest::emoji`]): `Auto` (Apple Color Emoji, Noto Color Emoji, then
//! other installed color fonts), `Apple`, `Noto`, or `FontFile(PathBuf)`.
//! Missing or unsupported glyphs emit explicit diagnostics without silent
//! substitution, and rendering with a non-Apple emoji font emits a once-per-run
//! `EmojiFontNotFigma` diagnostic.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(
        clippy::disallowed_types,
        clippy::disallowed_methods,
        clippy::disallowed_macros,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::dbg_macro,
        clippy::exit,
        clippy::mem_forget,
        clippy::print_stdout,
        clippy::print_stderr,
    )
)]

pub mod error;
pub mod fixtures;
pub mod fs;
pub(crate) mod fs_section;
pub mod ir;
pub mod limits;
pub mod prelude;
pub mod traits;

pub mod assets;
pub mod codegen;
pub mod docs_embed;
pub mod edit;
pub mod engine;
pub mod inspector_bridge;
pub mod kiwi;
pub mod lang;
pub mod layout;
pub mod linker;
pub mod lint;
pub mod mcp;
pub mod parity;
pub mod perf;
pub mod raster;
pub mod scene;
pub mod source_path;
pub mod split_io;
pub mod text_icons;
pub mod variables;
pub mod vcs;

pub use crate::engine::{
    CheckReport, DesignDiffResult, DesignEngine, DesignEngineConfig, FormatReport, RenderRequest,
    RenderResult,
};
pub use crate::error::{DesignError, DesignResult, ErrorCode};
pub use crate::fs::JailedFs;
pub use crate::ir::{
    AkDesignDocument, CompiledFigArtifact, DiffOptions, DiffReport, EmojiSource, NodeId, ParseMode,
    ParsedModule, PixelDiffReport, RenderBackend, ResolvedRenderBackend, ThemeOverlay,
    ViewportSpec,
};
pub use crate::lang::{AkDesignFormatter, AkDesignParser, parse_source, parse_source_with_limits};
pub use crate::limits::DesignLimits;
pub use crate::lint::{LintConfig, LintPreset, LintReport};
pub use crate::perf::{ProfileHandle, ProfileReport, ProfileSession};
pub use crate::raster::SvgExportOutput;
pub use crate::vcs::diff_documents;
