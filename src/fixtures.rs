//! Embedded runtime assets and compile-time test fixtures.
//!
//! Exposes the bundled Figma Kiwi schema ([`KIWI_SCHEMA_BIN`]), embedded fallback fonts
//! ([`INTER_FONT_TTF`], [`JETBRAINS_MONO_FONT_TTF`]), and sample `.akdesign` and `.fig`
//! fixtures ([`minimal_akdesign_source`], [`openpencil_golden_fig_bytes`]) compiled into
//! the crate binary. [`repo_root`] resolves `CARGO_MANIFEST_DIR` at compile time and is
//! only valid on a machine where the source tree remains at that path.

/// Bundled binary Kiwi schema (`assets/kiwi/fig.kiwi.bin`) used as the default `.fig` schema.
pub const KIWI_SCHEMA_BIN: &[u8] = include_bytes!("../assets/kiwi/fig.kiwi.bin");
/// Bundled Inter Regular TrueType font bytes loaded by default into [`crate::text_icons::CosmicTextShaper`].
pub const INTER_FONT_TTF: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.ttf");
/// Bundled JetBrains Mono Regular TrueType font bytes loaded by default into [`crate::text_icons::CosmicTextShaper`].
pub const JETBRAINS_MONO_FONT_TTF: &[u8] =
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");

/// Returns the embedded minimal `.akdesign` fixture source text.
pub fn minimal_akdesign_source() -> &'static str {
    include_str!("../tests/fixtures/minimal.akdesign")
}

/// Returns the embedded golden `.fig` fixture bytes.
pub fn openpencil_golden_fig_bytes() -> &'static [u8] {
    include_bytes!("../tests/fixtures/openpencil_golden.fig")
}

/// Returns the crate manifest directory recorded in `CARGO_MANIFEST_DIR` at compile time.
pub fn repo_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
