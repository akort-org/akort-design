mod absent_refs;
mod asset_refs;
mod blob_table;
#[cfg(test)]
mod color_edge_tests;
#[cfg(test)]
mod color_export_tests;
mod color_refs;
mod compile_pass;
mod component_props;
mod component_props_merge;
mod derived_text;
mod documentation;
mod effects;
mod export_presets;
mod faded_colors;
mod geometry;
mod guides;
mod import_media;
mod import_pass;
mod import_resources;
mod instance_root;
pub(crate) mod internal_components;
mod layer_kinds;
mod layout;
mod legacy_upgrade;
mod node_export;
mod node_import;
mod older_import;
mod older_text;
mod opacity_units;
mod override_paths;
mod page_background;
pub(crate) mod page_layers;
mod paints;
mod path_encode;
mod pattern_sources;
mod proportions;
mod raw_match;
mod render_facts;
mod render_only;
mod scene_headers;
pub(crate) mod semantic_id;
mod settle_texts;
mod shadow_tokens;
mod stated_look;
mod stroke_fresh;
mod stroke_looks;
mod text;
mod unsaid;
pub(crate) mod utf;
mod variables;
mod vertex_styles;
mod wire_images;
mod wire_names;
mod zip_pack;

pub(crate) use blob_table::resolve_preserved_blob_payload;
pub use compile_pass::{
    compile_fig, compile_fig_to_writer_with_budget_and_limits, compile_fig_with_budget,
    compile_fig_with_budget_and_limits, compile_fig_with_limits,
};
pub(crate) use compile_pass::{
    compile_fig_to_writer_with_diagnostics, compile_fig_with_diagnostics,
};
pub use geometry::{
    DecodedVectorNetwork, decode_commands_blob, decode_commands_blob_with_budget,
    decode_vector_network_blob, decode_vector_network_blob_with_budget,
};
pub use import_media::FigImportSource;
pub(crate) use import_media::{MAX_VERIFIED_IMAGE_BYTES, StoredImage, open_stored_images};
pub use import_pass::{
    import_fig, import_fig_source_with_budget_and_limits, import_fig_with_budget,
    import_fig_with_budget_and_limits, import_fig_with_limits,
};
pub(crate) use layer_kinds::unused_in_slices;
pub use legacy_upgrade::{
    estimate_sidecar_json_parse_peak_bytes, upgrade_legacy_preserved_envelope_with_budget,
};
pub(crate) use older_import::{lost_thumbnails, moved_components};
pub(crate) use older_text::SHADOW_TOKEN_LEVEL;
pub(crate) use paints::RawStylePaintDecoder;
pub(crate) use path_encode::parse_svg_path_strict;
pub(crate) use raw_match::match_preserved_stroke_geometry_with_reader;
pub(crate) use render_only::{RenderOnlyDocument, import_fig_for_render};
pub(crate) use settle_texts::{has_older_text, settle_document, settle_older_texts, settled_level};
pub(crate) use stroke_fresh::{
    VectorStrokePlan, join_centerline_paths, network_centerline, resolve_vector_stroke_centerline,
    same_f32, stored_stroke_matches_wire_with_reader, stroke_looks_equal,
};
pub(crate) use text::font_style_name;
pub(crate) use unsaid::missing_envelope;
pub use utf::{utf8_offset_to_utf16, utf16_offset_to_utf8};
pub use zip_pack::CompiledFigStream;

const AKORT_PLUGIN_ID: &str = "akort.design";
const SHARED_PLUGIN_DATA_PREFIX: &str = "shared_plugin_data_";
pub(crate) const AKORT_SEMANTIC_ID_KEY: &str = "semantic_id";
const AKORT_NODE_KIND_KEY: &str = "node_kind";
const AKORT_ICON_NAME_KEY: &str = "icon_name";
const AKORT_IMAGE_ASSET_KEY: &str = "image_asset";
const AKORT_SLOT_NAME_KEY: &str = "slot_name";
const AKORT_OVERRIDES_KEY: &str = "instance_overrides";
const AKORT_FLIP_KEY: &str = "flip";
const PAINT_FILTER_CONTRAST_SCALE: f32 = 0.3;

// Valid minimal 1x1 transparent PNG so generated .fig archives always carry a deterministic thumbnail.
const MINIMAL_THUMBNAIL_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

const MODELED_NODE_CHANGE_FIELDS: &[&str] = &[
    "guid",
    "phase",
    "parentIndex",
    "type",
    "name",
    "visible",
    "locked",
    "opacity",
    "blendMode",
    "size",
    "transform",
    "cornerRadius",
    "rectangleTopLeftCornerRadius",
    "rectangleTopRightCornerRadius",
    "rectangleBottomRightCornerRadius",
    "rectangleBottomLeftCornerRadius",
    "rectangleCornerRadiiIndependent",
    "cornerSmoothing",
    "fillPaints",
    "strokePaints",
    "backgroundColor",
    "backgroundEnabled",
    "strokeWeight",
    "strokeAlign",
    "strokeCap",
    "strokeJoin",
    "miterLimit",
    "dashPattern",
    "borderTopWeight",
    "borderRightWeight",
    "borderBottomWeight",
    "borderLeftWeight",
    "borderStrokeWeightsIndependent",
    "effects",
    "exportSettings",
    guides::LAYOUT,
    guides::RULERS,
    "variableWidthPoints",
    "dynamicStrokeSettings",
    "strokeSeed",
    "mask",
    "maskType",
    "frameMaskDisabled",
    "resizeToFit",
    "horizontalConstraint",
    "verticalConstraint",
    "stackMode",
    "stackSpacing",
    "stackPadding",
    "stackVerticalPadding",
    "stackHorizontalPadding",
    "stackPaddingRight",
    "stackPaddingBottom",
    "stackJustify",
    "stackPrimaryAlignItems",
    "stackCounterAlign",
    "stackCounterAlignItems",
    "stackCounterAlignContent",
    "stackPrimarySizing",
    "stackCounterSizing",
    "stackWrap",
    "stackCounterSpacing",
    "stackPositioning",
    "stackChildPrimaryGrow",
    "stackChildAlignSelf",
    "stackReverseZIndex",
    "bordersTakeSpace",
    "minSize",
    "maxSize",
    proportions::LOCK,
    proportions::RATIO,
    "gridRows",
    "gridColumns",
    "gridRowsSizing",
    "gridColumnsSizing",
    "gridRowAnchor",
    "gridColumnAnchor",
    "gridRowSpan",
    "gridColumnSpan",
    "gridChildHorizontalAlign",
    "gridChildVerticalAlign",
    "gridRowGap",
    "gridColumnGap",
    "booleanOperation",
    "vectorData",
    "fillGeometry",
    "strokeGeometry",
    "arcData",
    "count",
    "starInnerScale",
    "fontSize",
    "fontName",
    "fontVariations",
    "textAlignHorizontal",
    "textAlignVertical",
    "textAutoResize",
    "textTruncation",
    "textCase",
    "textDecoration",
    "textDecorationStyle",
    "textDecorationThickness",
    "textUnderlineOffset",
    "textDecorationFillPaints",
    "textDecorationSkipInk",
    "hyperlink",
    "leadingTrim",
    "lineHeight",
    "letterSpacing",
    "paragraphSpacing",
    "paragraphIndent",
    "hangingPunctuation",
    "maxLines",
    "fontVariantCommonLigatures",
    "fontVariantContextualLigatures",
    "fontVariantDiscretionaryLigatures",
    "fontVariantHistoricalLigatures",
    "fontVariantOrdinal",
    "fontVariantSlashedZero",
    "fontVariantNumericFigure",
    "fontVariantNumericSpacing",
    "fontVariantNumericFraction",
    "fontVariantCaps",
    "fontVariantPosition",
    "toggledOnOTFeatures",
    "toggledOffOTFeatures",
    "textData",
    "derivedTextData",
    "symbolData",
    "isStateGroup",
    "componentPropDefs",
    "componentPropRefs",
    "componentPropAssignments",
    "styleType",
    "styleIdForFill",
    "styleIdForStrokeFill",
    "styleIdForText",
    "styleIdForEffect",
    "styleIdForGrid",
    "inheritFillStyleID",
    "inheritFillStyleIDForStroke",
    "inheritTextStyleID",
    "inheritEffectStyleID",
    "inheritGridStyleID",
    "variableConsumptionMap",
    "parameterConsumptionMap",
    "variableModeBySetMap",
    "variableSetModes",
    "variableSetID",
    "variableResolvedType",
    "variableDataValues",
    "description",
    "symbolDescription",
    "styleDescription",
    "symbolLinks",
    "variableScopes",
    "codeSyntax",
    "documentColorProfile",
    "pluginData",
    "sharedPluginData",
    "internalOnly",
];

/// Modeled for what has a font. Other nodes may carry them too, like the outlined texts of material3, and keep them raw.
const TEXT_STYLE_FIELDS: &[&str] = &[
    "fontVariations",
    "textDecorationStyle",
    "textDecorationThickness",
    "textUnderlineOffset",
    "textDecorationFillPaints",
    "textDecorationSkipInk",
    "hyperlink",
    "leadingTrim",
    "hangingPunctuation",
    "fontVariantCommonLigatures",
    "fontVariantContextualLigatures",
    "fontVariantDiscretionaryLigatures",
    "fontVariantHistoricalLigatures",
    "fontVariantOrdinal",
    "fontVariantSlashedZero",
    "fontVariantNumericFigure",
    "fontVariantNumericSpacing",
    "fontVariantNumericFraction",
    "fontVariantCaps",
    "fontVariantPosition",
    "toggledOnOTFeatures",
    "toggledOffOTFeatures",
];

const INVALIDATED_STALE_UNMODELED_FIELDS: &[&str] = &[
    "derivedTextData",
    "derivedSymbolData",
    "size",
    "transform",
    "textData",
];
