pub const KIWI_SCHEMA_BIN: &[u8] = include_bytes!("../assets/kiwi/fig.kiwi.bin");
pub const INTER_FONT_TTF: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.ttf");
pub const JETBRAINS_MONO_FONT_TTF: &[u8] =
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");

pub fn minimal_akdesign_source() -> &'static str {
    include_str!("../tests/fixtures/minimal.akdesign")
}

pub fn openpencil_golden_fig_bytes() -> &'static [u8] {
    include_bytes!("../tests/fixtures/openpencil_golden.fig")
}

pub fn repo_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
