pub mod convert;
pub mod schema_table;
pub mod wire;

use crate::error::DesignResult;
use crate::ir::{AkDesignDocument, AssetStore, PreparedRenderData};
use crate::traits::FigCompiler;

pub use convert::{
    compile_fig, compile_fig_with_budget, decode_commands_blob, import_fig, import_fig_with_budget,
    utf8_offset_to_utf16, utf16_offset_to_utf8,
};
pub use schema_table::{
    KiwiDef, KiwiDefKind, KiwiField, KiwiFieldType, KiwiSchema, KiwiValue, decode_binary_schema,
    decode_binary_schema_with_budget, decode_message, decode_message_with_budget,
    default_fig_schema, encode_binary_schema, encode_message, json_to_kiwi, kiwi_to_json,
};
pub use wire::{
    ByteReader, ByteWriter, FIG_KIWI_DEFAULT_VERSION, FigContainer, FigContainerKind,
    ZipWriteEntry, compress_raw_deflate, decode_fig_container, decode_fig_container_with_budget,
    decompress_raw_deflate, decompress_raw_deflate_with_budget, decompress_zstd,
    decompress_zstd_with_budget, encode_fig_container, encode_fig_container_with_budget,
    is_zip_archive, is_zstd_compressed, read_zip_archive, read_zip_archive_with_budget,
    validate_zstd_frame_header, write_zip_archive, write_zip_archive_with_budget,
};

#[derive(Debug, Clone, Copy, Default)]
pub struct KiwiFigCompiler;

impl KiwiFigCompiler {
    pub fn new() -> Self {
        Self
    }
}

impl FigCompiler for KiwiFigCompiler {
    fn compile_fig(
        &self,
        doc: &AkDesignDocument,
        assets: &AssetStore,
        prepared: Option<&PreparedRenderData>,
    ) -> DesignResult<Vec<u8>> {
        convert::compile_fig(doc, assets, prepared)
    }

    fn import_fig(&self, fig_bytes: &[u8]) -> DesignResult<(AkDesignDocument, AssetStore)> {
        convert::import_fig(fig_bytes)
    }
}
