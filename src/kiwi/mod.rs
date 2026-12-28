//! Binary `.fig` container and Kiwi wire codec with lossless round-trip preservation.
//!
//! Handles ZIP and Zstd/deflate `.fig` container decoding/encoding ([`decode_fig_container`],
//! [`encode_fig_container`]), binary Kiwi schema and message transcoding ([`KiwiSchema`],
//! [`decode_message`], [`encode_message`]), compact binary wire preservation
//! ([`build_compact_wire_store`], [`WireStoreReader`]), and high-level IR conversion
//! ([`compile_fig`], [`import_fig`], [`KiwiFigCompiler`]). Enforces
//! [`crate::limits::DesignLimits`] and [`crate::limits::RequestMemoryBudget`] caps for
//! compressed/decompressed sizes, Zstd windows, schema defs, and `NodeChange` counts,
//! returning [`crate::error::DesignError::Codec`] or [`crate::error::DesignError::LimitExceeded`].

pub mod convert;
pub(crate) mod render_scan;
pub mod schema_table;
pub mod stream;
pub mod wire;

use crate::error::DesignResult;
use crate::ir::{AkDesignDocument, AssetStore, PreparedRenderData};
use crate::traits::FigCompiler;

pub(crate) use convert::font_style_name;
pub use convert::{
    compile_fig, compile_fig_with_budget, compile_fig_with_budget_and_limits,
    compile_fig_with_limits, decode_commands_blob, import_fig, import_fig_with_budget,
    import_fig_with_budget_and_limits, import_fig_with_limits,
    upgrade_legacy_preserved_envelope_with_budget, utf8_offset_to_utf16, utf16_offset_to_utf8,
};
pub use schema_table::{
    KiwiDef, KiwiDefKind, KiwiField, KiwiFieldType, KiwiSchema, KiwiValue, SchemaTranscodeError,
    SchemaTranscodeErrorKind, decode_binary_schema, decode_binary_schema_with_budget,
    decode_binary_schema_with_limits, decode_field_exact_with_limits, decode_message,
    decode_message_exact, decode_message_exact_with_budget, decode_message_exact_with_limits,
    decode_message_with_budget, decode_message_with_limits, encode_binary_schema,
    encode_field_with_budget, encode_message, encode_message_strict,
    encode_message_strict_with_budget, encode_message_with_budget, kiwi_to_property,
    property_to_kiwi, property_to_kiwi_for_field, property_to_kiwi_for_type,
    transcode_value_between_schemas, transcode_value_between_schemas_with_budget,
    try_default_fig_schema, try_transcode_value_between_schemas_with_budget,
};
pub use stream::{
    ScannedWireMessage, WireComposeResult, WireMessageSplicer, WireStoreReader,
    build_compact_wire_store, compose_preserved_wire_stores, compose_wire_stores,
    remap_derived_text_blobs, remap_raw_wire_field_blobs, scan_message_wire, scan_parent_index,
};
pub use wire::{
    ByteReader, ByteWriter, DEFLATE_ENCODE_SCRATCH_BYTES, DEFLATE_INFLATE_SCRATCH_BYTES,
    FIG_KIWI_DEFAULT_VERSION, FigContainer, FigContainerKind, ZSTD_BLOCK_SCRATCH_BYTES,
    ZSTD_MAX_BLOCK_SIZE, ZSTD_READ_CHUNK_BYTES, ZipWriteEntry, ZstdFrameBlockSummary,
    compress_raw_deflate, compress_raw_deflate_with_budget, decode_fig_container,
    decode_fig_container_with_budget, decode_fig_container_with_limits, decompress_raw_deflate,
    decompress_raw_deflate_with_budget, decompress_raw_deflate_with_limits, decompress_zstd,
    decompress_zstd_with_budget, decompress_zstd_with_limits, encode_fig_container,
    encode_fig_container_with_budget, is_zip_archive, is_zstd_compressed,
    preflight_zstd_frame_blocks, read_zip_archive, read_zip_archive_with_budget,
    read_zip_archive_with_limits, validate_zstd_frame_header, write_zip_archive,
    write_zip_archive_with_budget, write_zip_archive_with_limits, zstd_decoder_peak_bytes,
};

/// Default [`FigCompiler`] implementation backed by the binary Kiwi codec in [`convert`].
#[derive(Debug, Clone, Copy, Default)]
pub struct KiwiFigCompiler;

impl KiwiFigCompiler {
    /// Creates a new [`KiwiFigCompiler`].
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
