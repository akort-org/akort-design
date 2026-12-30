//! Text shaping, font loading, and bundled Lucide icon SVG resolution.
//!
//! Provides [`CosmicTextShaper`] (backed by `cosmic-text` with bundled Inter and JetBrains
//! Mono fonts plus optional directories from `OPENPENCIL_FONT_DIRS`) and [`LucideIconResolver`]
//! (with fuzzy name suggestions via [`suggest_icon_names`] and `currentColor` tinting via
//! [`tint_svg_current_color`]). Unreadable font directories or missing fonts are recorded as
//! capability diagnostics rather than silently discarded.

pub(crate) mod emoji;
mod emoji_faces;
pub(crate) mod emoji_seq;
pub mod icons;
pub mod shaper;

pub use icons::{LucideIconResolver, suggest_icon_names, tint_svg_current_color};
pub(crate) use icons::{close_names, unknown_icon_message};
pub use shaper::CosmicTextShaper;
pub(crate) use shaper::{FontHeights, grid_advance, line_pitch};
