use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use cosmic_text::skrifa::{
    FontRef, GlyphId, MetadataProvider, Tag,
    instance::Size as SkrifaSize,
    outline::{DrawSettings, OutlinePen},
};
use sha2::{Digest, Sha256};
use tiny_skia::{LineCap, LineJoin, PathSegment, Stroke as SkiaStroke, StrokeDash};

use crate::error::{DesignError, DesignResult};
use crate::fixtures::KIWI_SCHEMA_BIN;
use crate::ir::{
    AkDesignDocument, Align, AssetSnapshot, AssetStore, AutoLayout, BlendMode, BooleanOp,
    ColorRgba, ComponentPropDef, ComponentPropType, ConstraintAxis, Constraints, CornerRadii,
    DerivedTextSnapshot, DocumentColorProfile, Effect, EffectKind, EllipseArc, FieldPresenceMask,
    FontFaceData, FontSpec, GradientStop, GridPlacement, GridTrack, ImageFilters, ImageScaleMode,
    InstanceOverride, Justify, LayoutMode, LetterSpacing, LineHeight, ListStyle, MaskKind, NodeId,
    NodeKind, NodeRecord, OccurrenceId, OverrideValue, Padding, PageMeta, Paint, PaintKind,
    PluginDataRecord, PreparedRenderData, PreservedFigData, RawBlobRef, SavedLayoutGeometry,
    ShapedText, SharedPreservedFigData, SharedStyle, SharedStyleKind, SizingMode, SourceId, Stroke,
    StrokeAlign, StrokeCap, StrokeJoin, StrokeWeights, TextAlign, TextAlignVertical,
    TextAutoResize, TextCase, TextData, TextDecoration, TextRun, TextStyle, Transform2D,
    VariableBindings, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
    VectorData, WireGuid, normalize_f32,
};
use crate::kiwi::schema_table::{
    KiwiFieldType, KiwiSchema, KiwiValue, decode_binary_schema_with_budget,
    decode_message_with_budget, default_fig_schema, encode_message, json_to_kiwi,
    json_to_kiwi_for_field, json_to_kiwi_for_type, kiwi_to_json,
};
use crate::kiwi::wire::{
    FIG_KIWI_DEFAULT_VERSION, FigContainer, FigContainerKind, ZIP_EOCD_BYTES, ZipWriteEntry,
    decode_fig_container_with_budget, encode_fig_container_with_budget, is_zip_archive,
    read_zip_archive_with_budget, reserve_additional, write_zip_archive_with_budget_and_limit,
    zip_entry_framing_bytes,
};
use crate::layout::{build_local_transform2d, compose_transform2d};
use crate::limits::{
    MAX_FIG_INPUT_BYTES, MAX_NODE_CHANGES, MemoryReservation, RequestMemoryBudget,
    ReservationHandle,
};
use crate::split_io::populate_baseline_digests;

const AKORT_PLUGIN_ID: &str = "akort.design";
const SHARED_PLUGIN_DATA_PREFIX: &str = "shared_plugin_data_";
const AKORT_SEMANTIC_ID_KEY: &str = "semantic_id";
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
    "gridRows",
    "gridColumns",
    "gridRowsSizing",
    "gridColumnsSizing",
    "gridRowAnchor",
    "gridColumnAnchor",
    "gridRowSpan",
    "gridColumnSpan",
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
    "textAlignHorizontal",
    "textAlignVertical",
    "textAutoResize",
    "textTruncation",
    "textCase",
    "textDecoration",
    "lineHeight",
    "letterSpacing",
    "paragraphSpacing",
    "paragraphIndent",
    "maxLines",
    "toggledOnOTFeatures",
    "toggledOffOTFeatures",
    "textData",
    "derivedTextData",
    "symbolData",
    "isStateGroup",
    "componentPropDefs",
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
    "documentColorProfile",
    "pluginData",
    "sharedPluginData",
    "internalOnly",
];

pub fn utf8_offset_to_utf16(text: &str, utf8_byte: usize) -> usize {
    let clamped = utf8_byte.min(text.len());
    let mut u16_pos = 0_usize;
    for (byte_idx, ch) in text.char_indices() {
        if byte_idx >= clamped {
            break;
        }
        u16_pos += ch.len_utf16();
    }
    u16_pos
}

pub fn utf16_offset_to_utf8(text: &str, utf16_unit: usize) -> usize {
    let mut u16_pos = 0_usize;
    for (byte_idx, ch) in text.char_indices() {
        if u16_pos >= utf16_unit {
            return byte_idx;
        }
        u16_pos += ch.len_utf16();
    }
    text.len()
}

fn fractional_position(index: usize) -> String {
    const BASE: usize = 93;
    const FIRST: u8 = b'!';
    if index < BASE {
        return ((FIRST + index as u8) as char).to_string();
    }
    let idx2 = index - BASE;
    if idx2 < BASE * BASE {
        let hi = (FIRST + (idx2 / BASE) as u8) as char;
        let lo = (FIRST + (idx2 % BASE) as u8) as char;
        return format!("~{hi}{lo}");
    }
    let idx3 = idx2 - BASE * BASE;
    let d0 = (FIRST + ((idx3 / (BASE * BASE)) % BASE) as u8) as char;
    let d1 = (FIRST + ((idx3 / BASE) % BASE) as u8) as char;
    let d2 = (FIRST + (idx3 % BASE) as u8) as char;
    format!("~~{d0}{d1}{d2}")
}

fn detect_image_ext(bytes: &[u8]) -> &'static str {
    if bytes.len() >= 8 && bytes[..8] == [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a] {
        "png"
    } else if bytes.len() >= 3 && bytes[..3] == [0xff, 0xd8, 0xff] {
        "jpg"
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        "gif"
    } else {
        "bin"
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn guid_from_kiwi(val: &KiwiValue) -> Option<WireGuid> {
    let session_id = val.field("sessionID")?.as_u32()?;
    let local_id = val.field("localID")?.as_u32()?;
    Some(WireGuid {
        session_id,
        local_id,
    })
}

fn guid_to_kiwi(guid: WireGuid) -> KiwiValue {
    let mut map = BTreeMap::new();
    map.insert("sessionID".to_owned(), KiwiValue::Uint(guid.session_id));
    map.insert("localID".to_owned(), KiwiValue::Uint(guid.local_id));
    KiwiValue::Object(map)
}

fn is_unset_guid(guid: WireGuid) -> bool {
    guid.session_id == u32::MAX && guid.local_id == u32::MAX
}

fn color_from_kiwi(val: &KiwiValue) -> Option<ColorRgba> {
    Some(ColorRgba::new(
        val.field("r")?.as_f32()?,
        val.field("g")?.as_f32()?,
        val.field("b")?.as_f32()?,
        val.field("a").and_then(KiwiValue::as_f32).unwrap_or(1.0),
    ))
}

fn color_to_kiwi(c: ColorRgba) -> KiwiValue {
    let mut map = BTreeMap::new();
    map.insert("r".to_owned(), KiwiValue::Float(c.r));
    map.insert("g".to_owned(), KiwiValue::Float(c.g));
    map.insert("b".to_owned(), KiwiValue::Float(c.b));
    map.insert("a".to_owned(), KiwiValue::Float(c.a));
    KiwiValue::Object(map)
}

fn vector_from_kiwi(val: &KiwiValue) -> Option<(f32, f32)> {
    Some((val.field("x")?.as_f32()?, val.field("y")?.as_f32()?))
}

fn vector_to_kiwi(x: f32, y: f32) -> KiwiValue {
    let mut map = BTreeMap::new();
    map.insert("x".to_owned(), KiwiValue::Float(x));
    map.insert("y".to_owned(), KiwiValue::Float(y));
    KiwiValue::Object(map)
}

fn matrix_from_kiwi(val: &KiwiValue) -> Option<Transform2D> {
    Some(Transform2D {
        m00: val.field("m00")?.as_f32()?,
        m01: val.field("m01")?.as_f32()?,
        m02: val.field("m02")?.as_f32()?,
        m10: val.field("m10")?.as_f32()?,
        m11: val.field("m11")?.as_f32()?,
        m12: val.field("m12")?.as_f32()?,
    })
}

fn matrix_to_kiwi(t: Transform2D) -> KiwiValue {
    let mut map = BTreeMap::new();
    map.insert("m00".to_owned(), KiwiValue::Float(t.m00));
    map.insert("m01".to_owned(), KiwiValue::Float(t.m01));
    map.insert("m02".to_owned(), KiwiValue::Float(t.m02));
    map.insert("m10".to_owned(), KiwiValue::Float(t.m10));
    map.insert("m11".to_owned(), KiwiValue::Float(t.m11));
    map.insert("m12".to_owned(), KiwiValue::Float(t.m12));
    KiwiValue::Object(map)
}

fn blend_mode_from_wire(s: &str) -> BlendMode {
    match s {
        "NORMAL" => BlendMode::Normal,
        "DARKEN" => BlendMode::Darken,
        "MULTIPLY" => BlendMode::Multiply,
        "LINEAR_BURN" => BlendMode::LinearBurn,
        "COLOR_BURN" => BlendMode::ColorBurn,
        "LIGHTEN" => BlendMode::Lighten,
        "SCREEN" => BlendMode::Screen,
        "LINEAR_DODGE" => BlendMode::LinearDodge,
        "COLOR_DODGE" => BlendMode::ColorDodge,
        "OVERLAY" => BlendMode::Overlay,
        "SOFT_LIGHT" => BlendMode::SoftLight,
        "HARD_LIGHT" => BlendMode::HardLight,
        "DIFFERENCE" => BlendMode::Difference,
        "EXCLUSION" => BlendMode::Exclusion,
        "HUE" => BlendMode::Hue,
        "SATURATION" => BlendMode::Saturation,
        "COLOR" => BlendMode::Color,
        "LUMINOSITY" => BlendMode::Luminosity,
        _ => BlendMode::PassThrough,
    }
}

fn blend_mode_to_wire(mode: BlendMode) -> &'static str {
    match mode {
        BlendMode::PassThrough => "PASS_THROUGH",
        BlendMode::Normal => "NORMAL",
        BlendMode::Darken => "DARKEN",
        BlendMode::Multiply => "MULTIPLY",
        BlendMode::LinearBurn => "LINEAR_BURN",
        BlendMode::ColorBurn => "COLOR_BURN",
        BlendMode::Lighten => "LIGHTEN",
        BlendMode::Screen => "SCREEN",
        BlendMode::LinearDodge => "LINEAR_DODGE",
        BlendMode::ColorDodge => "COLOR_DODGE",
        BlendMode::Overlay => "OVERLAY",
        BlendMode::SoftLight => "SOFT_LIGHT",
        BlendMode::HardLight => "HARD_LIGHT",
        BlendMode::Difference => "DIFFERENCE",
        BlendMode::Exclusion => "EXCLUSION",
        BlendMode::Hue => "HUE",
        BlendMode::Saturation => "SATURATION",
        BlendMode::Color => "COLOR",
        BlendMode::Luminosity => "LUMINOSITY",
    }
}

fn constraint_from_wire(s: Option<&str>) -> ConstraintAxis {
    match s {
        Some("CENTER") => ConstraintAxis::Center,
        Some("MAX" | "FIXED_MAX") => ConstraintAxis::Max,
        Some("STRETCH") => ConstraintAxis::Stretch,
        Some("SCALE") => ConstraintAxis::Scale,
        _ => ConstraintAxis::Min,
    }
}

fn constraint_to_wire(c: ConstraintAxis) -> &'static str {
    match c {
        ConstraintAxis::Min => "MIN",
        ConstraintAxis::Center => "CENTER",
        ConstraintAxis::Max => "MAX",
        ConstraintAxis::Stretch => "STRETCH",
        ConstraintAxis::Scale => "SCALE",
    }
}

fn stroke_align_from_wire(s: Option<&str>) -> StrokeAlign {
    match s {
        Some("INSIDE") => StrokeAlign::Inside,
        Some("OUTSIDE") => StrokeAlign::Outside,
        _ => StrokeAlign::Center,
    }
}

fn stroke_align_to_wire(a: StrokeAlign) -> &'static str {
    match a {
        StrokeAlign::Inside => "INSIDE",
        StrokeAlign::Center => "CENTER",
        StrokeAlign::Outside => "OUTSIDE",
    }
}

fn stroke_cap_from_wire(s: Option<&str>) -> StrokeCap {
    match s {
        Some("ROUND") => StrokeCap::Round,
        Some("SQUARE") => StrokeCap::Square,
        Some("ARROW_LINES") => StrokeCap::LineArrow,
        Some("ARROW_EQUILATERAL") => StrokeCap::TriangleArrow,
        _ => StrokeCap::None,
    }
}

fn stroke_cap_to_wire(c: StrokeCap) -> &'static str {
    match c {
        StrokeCap::None => "NONE",
        StrokeCap::Round => "ROUND",
        StrokeCap::Square => "SQUARE",
        StrokeCap::LineArrow => "ARROW_LINES",
        StrokeCap::TriangleArrow => "ARROW_EQUILATERAL",
    }
}

fn stroke_join_from_wire(s: Option<&str>) -> StrokeJoin {
    match s {
        Some("BEVEL") => StrokeJoin::Bevel,
        Some("ROUND") => StrokeJoin::Round,
        _ => StrokeJoin::Miter,
    }
}

fn stroke_join_to_wire(j: StrokeJoin) -> &'static str {
    match j {
        StrokeJoin::Miter => "MITER",
        StrokeJoin::Bevel => "BEVEL",
        StrokeJoin::Round => "ROUND",
    }
}

fn justify_from_wire(s: Option<&str>) -> Justify {
    match s {
        Some("CENTER") => Justify::Center,
        Some("MAX") => Justify::End,
        Some("SPACE_BETWEEN") => Justify::SpaceBetween,
        Some("SPACE_AROUND") => Justify::SpaceAround,
        Some("SPACE_EVENLY" | "SPACE_EVENLY_CSS") => Justify::SpaceEvenly,
        _ => Justify::Start,
    }
}

fn justify_to_wire(j: Justify) -> &'static str {
    match j {
        Justify::Start => "MIN",
        Justify::Center => "CENTER",
        Justify::End => "MAX",
        Justify::SpaceBetween => "SPACE_BETWEEN",
        Justify::SpaceAround => "SPACE_AROUND",
        Justify::SpaceEvenly => "SPACE_EVENLY",
    }
}

fn align_from_wire(s: Option<&str>) -> Align {
    match s {
        Some("CENTER") => Align::Center,
        Some("MAX") => Align::End,
        Some("STRETCH") => Align::Stretch,
        Some("BASELINE") => Align::Baseline,
        _ => Align::Start,
    }
}

fn align_self_from_wire(s: Option<&str>) -> Option<Align> {
    match s {
        Some("MIN") => Some(Align::Start),
        Some("CENTER") => Some(Align::Center),
        Some("MAX") => Some(Align::End),
        Some("STRETCH") => Some(Align::Stretch),
        Some("BASELINE") => Some(Align::Baseline),
        _ => None,
    }
}

fn align_to_stack_align_wire(a: Align) -> &'static str {
    // Figma encodes container cross-axis stretch as MIN plus stackChildAlignSelf = STRETCH on children.
    match a {
        Align::Start | Align::Stretch | Align::SpaceBetween => "MIN",
        Align::Center => "CENTER",
        Align::End => "MAX",
        Align::Baseline => "BASELINE",
    }
}

fn align_to_child_align_self_wire(a: Align) -> &'static str {
    match a {
        Align::Start | Align::SpaceBetween => "MIN",
        Align::Center => "CENTER",
        Align::End => "MAX",
        Align::Stretch => "STRETCH",
        Align::Baseline => "BASELINE",
    }
}

fn sizing_from_wire(s: Option<&str>) -> SizingMode {
    match s {
        Some("RESIZE_TO_FIT" | "RESIZE_TO_FIT_WITH_IMPLICIT_SIZE") => SizingMode::Hug,
        _ => SizingMode::Fixed,
    }
}

fn sizing_to_wire(s: SizingMode) -> &'static str {
    match s {
        SizingMode::Hug => "RESIZE_TO_FIT_WITH_IMPLICIT_SIZE",
        SizingMode::Fixed | SizingMode::Fill => "FIXED",
    }
}

fn infer_font_weight_and_italic(style: &str) -> (u16, bool) {
    let compact: String = style
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let italic = compact.contains("italic") || compact.contains("oblique");
    let weight = if compact.contains("thin") || compact.contains("hairline") {
        100
    } else if compact.contains("extralight") || compact.contains("ultralight") {
        200
    } else if compact.contains("light") {
        300
    } else if compact.contains("medium") {
        500
    } else if compact.contains("semibold") || compact.contains("demibold") {
        600
    } else if compact.contains("extrabold") || compact.contains("ultrabold") {
        800
    } else if compact.contains("bold") {
        700
    } else if compact.contains("black") || compact.contains("heavy") {
        900
    } else {
        400
    };
    (weight, italic)
}

fn synthesize_font_style(font: &FontSpec) -> String {
    if !font.style.is_empty() {
        return font.style.clone();
    }
    let base = match font.weight {
        ..=150 => "Thin",
        151..=250 => "ExtraLight",
        251..=350 => "Light",
        351..=450 => "Regular",
        451..=550 => "Medium",
        551..=650 => "SemiBold",
        651..=750 => "Bold",
        751..=850 => "ExtraBold",
        851.. => "Black",
    };
    if font.italic {
        if base == "Regular" {
            "Italic".to_owned()
        } else {
            format!("{base} Italic")
        }
    } else {
        base.to_owned()
    }
}

pub fn decode_commands_blob(blob: &[u8]) -> Option<String> {
    let budget = RequestMemoryBudget::default();
    let mut retained_res = budget.try_reserve(0).ok()?;
    decode_commands_blob_with_budget(blob, &budget, &mut retained_res)
        .ok()
        .flatten()
}

pub fn decode_commands_blob_with_budget(
    blob: &[u8],
    budget: &RequestMemoryBudget,
    retained_res: &mut MemoryReservation,
) -> DesignResult<Option<String>> {
    let initial_retained = retained_res.bytes();
    let result = decode_commands_blob_inner(blob, budget, retained_res);
    if !matches!(result, Ok(Some(_))) {
        let _ = retained_res.resize(initial_retained);
    }
    result
}

fn decode_commands_blob_inner(
    blob: &[u8],
    budget: &RequestMemoryBudget,
    retained_res: &mut MemoryReservation,
) -> DesignResult<Option<String>> {
    let limit_overflow = || DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: u64::MAX,
        max: budget.limit_bytes() as u64,
    };
    let mut pos = 0_usize;
    let mut cmd_count = 0_usize;
    let mut float_count = 0_usize;
    while pos < blob.len() {
        let cmd = blob[pos];
        pos += 1;
        let floats = match cmd {
            0 => 0_usize,
            1 | 2 => 2_usize,
            3 => 4_usize,
            4 => 6_usize,
            _ => return Ok(None),
        };
        let Some(end) = floats.checked_mul(4).and_then(|n| pos.checked_add(n)) else {
            return Ok(None);
        };
        if end > blob.len() {
            return Ok(None);
        }
        pos = end;
        cmd_count = cmd_count.checked_add(1).ok_or_else(limit_overflow)?;
        float_count = float_count.checked_add(floats).ok_or_else(limit_overflow)?;
    }
    if cmd_count == 0 {
        return Ok(None);
    }

    let initial_retained = retained_res.bytes();
    let est_bytes = cmd_count
        .checked_mul(2)
        .and_then(|c| float_count.checked_mul(16).and_then(|f| c.checked_add(f)))
        .ok_or_else(limit_overflow)?;
    reserve_additional(budget, retained_res, est_bytes)?;
    let mut out = String::with_capacity(est_bytes);
    let mut cmd_buf = String::with_capacity(64);
    let read_f32 = |buf: &[u8], off: &mut usize| -> f32 {
        let slice = &buf[*off..(*off + 4)];
        *off += 4;
        f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]])
    };

    pos = 0;
    while pos < blob.len() {
        let cmd = blob[pos];
        pos += 1;
        cmd_buf.clear();
        match cmd {
            0 => cmd_buf.push('Z'),
            1 => {
                let x = read_f32(blob, &mut pos);
                let y = read_f32(blob, &mut pos);
                let _ = write!(&mut cmd_buf, "M {x} {y}");
            }
            2 => {
                let x = read_f32(blob, &mut pos);
                let y = read_f32(blob, &mut pos);
                let _ = write!(&mut cmd_buf, "L {x} {y}");
            }
            3 => {
                let x1 = read_f32(blob, &mut pos);
                let y1 = read_f32(blob, &mut pos);
                let x = read_f32(blob, &mut pos);
                let y = read_f32(blob, &mut pos);
                let _ = write!(&mut cmd_buf, "Q {x1} {y1} {x} {y}");
            }
            4 => {
                let x1 = read_f32(blob, &mut pos);
                let y1 = read_f32(blob, &mut pos);
                let x2 = read_f32(blob, &mut pos);
                let y2 = read_f32(blob, &mut pos);
                let x = read_f32(blob, &mut pos);
                let y = read_f32(blob, &mut pos);
                let _ = write!(&mut cmd_buf, "C {x1} {y1} {x2} {y2} {x} {y}");
            }
            _ => return Ok(None),
        }
        let sep = usize::from(!out.is_empty());
        let needed = out
            .len()
            .checked_add(sep)
            .and_then(|n| n.checked_add(cmd_buf.len()))
            .ok_or_else(limit_overflow)?;
        if needed > out.capacity() {
            let next_cap = out
                .capacity()
                .checked_mul(2)
                .map_or(needed, |dbl| dbl.max(needed));
            let target_retained = initial_retained
                .checked_add(next_cap)
                .ok_or_else(limit_overflow)?;
            if target_retained > retained_res.bytes() {
                reserve_additional(budget, retained_res, target_retained - retained_res.bytes())?;
            }
            out.reserve_exact(next_cap - out.len());
        }
        if sep != 0 {
            out.push(' ');
        }
        out.push_str(&cmd_buf);
    }

    out.shrink_to_fit();
    let final_retained = initial_retained
        .checked_add(out.capacity())
        .ok_or_else(limit_overflow)?;
    retained_res.resize(final_retained)?;
    Ok(Some(out))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedVectorNetwork {
    pub fill_regions: Vec<(String, String)>,
    pub stroke_paths: Vec<String>,
}

pub fn decode_vector_network_blob(
    blob: &[u8],
    scale_x: f32,
    scale_y: f32,
) -> Option<(Option<String>, Vec<String>)> {
    let budget = RequestMemoryBudget::default();
    let decoded = decode_vector_network_blob_with_budget(blob, scale_x, scale_y, &budget)
        .ok()
        .flatten()?;
    if !decoded.fill_regions.is_empty() {
        let winding_rule = decoded.fill_regions.first().map(|(w, _)| w.clone());
        let paths = decoded.fill_regions.into_iter().map(|(_, p)| p).collect();
        Some((winding_rule, paths))
    } else if !decoded.stroke_paths.is_empty() {
        Some((None, decoded.stroke_paths))
    } else {
        None
    }
}

pub fn decode_vector_network_blob_with_budget(
    blob: &[u8],
    scale_x: f32,
    scale_y: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<DecodedVectorNetwork>> {
    let mut retained_res = budget.try_reserve(0)?;
    decode_vector_network_blob_into_reservation(blob, scale_x, scale_y, budget, &mut retained_res)
}

fn decode_vector_network_blob_into_reservation(
    blob: &[u8],
    scale_x: f32,
    scale_y: f32,
    budget: &RequestMemoryBudget,
    retained_res: &mut MemoryReservation,
) -> DesignResult<Option<DecodedVectorNetwork>> {
    let initial_retained = retained_res.bytes();
    let result = decode_vector_network_blob_inner(blob, scale_x, scale_y, budget, retained_res);
    if !matches!(result, Ok(Some(_))) {
        let _ = retained_res.resize(initial_retained);
    }
    result
}

fn decode_vector_network_blob_inner(
    blob: &[u8],
    scale_x: f32,
    scale_y: f32,
    budget: &RequestMemoryBudget,
    retained_res: &mut MemoryReservation,
) -> DesignResult<Option<DecodedVectorNetwork>> {
    let limit_overflow = || DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: u64::MAX,
        max: budget.limit_bytes() as u64,
    };
    let mut pos = 0_usize;
    let read_u32 = |buf: &[u8], off: &mut usize| -> Option<u32> {
        let end = off.checked_add(4)?;
        let s = buf.get(*off..end)?;
        *off = end;
        Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };
    let read_f32 = |buf: &[u8], off: &mut usize| -> Option<f32> {
        let end = off.checked_add(4)?;
        let s = buf.get(*off..end)?;
        *off = end;
        let v = f32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        v.is_finite().then_some(v)
    };

    let Some(num_vertices) = read_u32(blob, &mut pos).map(|v| v as usize) else {
        return Ok(None);
    };
    let Some(num_segments) = read_u32(blob, &mut pos).map(|v| v as usize) else {
        return Ok(None);
    };
    let Some(num_regions) = read_u32(blob, &mut pos).map(|v| v as usize) else {
        return Ok(None);
    };
    if num_vertices == 0 || num_segments == 0 {
        return Ok(None);
    }
    let Some(min_bytes) = num_vertices
        .checked_mul(12)
        .and_then(|v| num_segments.checked_mul(28).and_then(|s| v.checked_add(s)))
        .and_then(|vs| num_regions.checked_mul(8).and_then(|r| vs.checked_add(r)))
    else {
        return Ok(None);
    };
    if pos
        .checked_add(min_bytes)
        .is_none_or(|end| end > blob.len())
    {
        return Ok(None);
    }

    #[derive(Clone, Copy)]
    struct NetSeg {
        start: usize,
        ts: (f32, f32),
        end: usize,
        te: (f32, f32),
    }

    let verts_bytes = num_vertices
        .checked_mul(std::mem::size_of::<(f32, f32)>())
        .ok_or_else(limit_overflow)?;
    let segs_bytes = num_segments
        .checked_mul(std::mem::size_of::<NetSeg>())
        .ok_or_else(limit_overflow)?;
    let tables_bytes = verts_bytes
        .checked_add(segs_bytes)
        .and_then(|n| n.checked_add(num_segments))
        .ok_or_else(limit_overflow)?;
    let tables_res = budget.try_reserve(tables_bytes)?;

    let mut vertices = Vec::with_capacity(num_vertices);
    for _ in 0..num_vertices {
        let Some(_style_idx) = read_u32(blob, &mut pos) else {
            return Ok(None);
        };
        let Some(x) = read_f32(blob, &mut pos).map(|v| v * scale_x) else {
            return Ok(None);
        };
        let Some(y) = read_f32(blob, &mut pos).map(|v| v * scale_y) else {
            return Ok(None);
        };
        vertices.push((x, y));
    }

    let mut segments = Vec::with_capacity(num_segments);
    for _ in 0..num_segments {
        let Some(_style_idx) = read_u32(blob, &mut pos) else {
            return Ok(None);
        };
        let Some(start) = read_u32(blob, &mut pos).map(|v| v as usize) else {
            return Ok(None);
        };
        let Some(ts_x) = read_f32(blob, &mut pos).map(|v| v * scale_x) else {
            return Ok(None);
        };
        let Some(ts_y) = read_f32(blob, &mut pos).map(|v| v * scale_y) else {
            return Ok(None);
        };
        let Some(end) = read_u32(blob, &mut pos).map(|v| v as usize) else {
            return Ok(None);
        };
        let Some(te_x) = read_f32(blob, &mut pos).map(|v| v * scale_x) else {
            return Ok(None);
        };
        let Some(te_y) = read_f32(blob, &mut pos).map(|v| v * scale_y) else {
            return Ok(None);
        };
        if start >= vertices.len() || end >= vertices.len() {
            return Ok(None);
        }
        segments.push(NetSeg {
            start,
            ts: (ts_x, ts_y),
            end,
            te: (te_x, te_y),
        });
    }

    let emit_seg = |parts: &mut Vec<String>, seg: NetSeg, reversed: bool| {
        let (v0, t0, v1, t1) = if reversed {
            (vertices[seg.end], seg.te, vertices[seg.start], seg.ts)
        } else {
            (vertices[seg.start], seg.ts, vertices[seg.end], seg.te)
        };
        if t0.0.abs() < 1e-6 && t0.1.abs() < 1e-6 && t1.0.abs() < 1e-6 && t1.1.abs() < 1e-6 {
            parts.push(format!("L {} {}", v1.0, v1.1));
        } else {
            parts.push(format!(
                "C {} {} {} {} {} {}",
                v0.0 + t0.0,
                v0.1 + t0.1,
                v1.0 + t1.0,
                v1.1 + t1.1,
                v1.0,
                v1.1
            ));
        }
    };

    const PER_CMD_SCRATCH_BYTES: usize = 96;
    if num_regions
        .checked_mul(8)
        .and_then(|b| pos.checked_add(b))
        .is_none_or(|end| end > blob.len())
    {
        return Ok(None);
    }
    let fill_regions_backing = num_regions
        .checked_mul(std::mem::size_of::<(String, String)>())
        .ok_or_else(limit_overflow)?;
    reserve_additional(budget, retained_res, fill_regions_backing)?;
    let mut used_in_region = vec![false; segments.len()];
    let mut fill_regions = Vec::with_capacity(num_regions);
    if fill_regions.capacity() > num_regions {
        let extra = (fill_regions.capacity() - num_regions)
            .checked_mul(std::mem::size_of::<(String, String)>())
            .ok_or_else(limit_overflow)?;
        reserve_additional(budget, retained_res, extra)?;
    }
    for _ in 0..num_regions {
        let Some(wr) = read_u32(blob, &mut pos) else {
            return Ok(None);
        };
        let Some(num_loops) = read_u32(blob, &mut pos).map(|v| v as usize) else {
            return Ok(None);
        };
        let wr_lit = if wr == 0 { "ODD" } else { "NONZERO" };
        let mut region_scratch_res = budget.try_reserve(0)?;
        let mut parts = Vec::new();
        for _ in 0..num_loops {
            let Some(nseg) = read_u32(blob, &mut pos).map(|v| v as usize) else {
                return Ok(None);
            };
            if nseg
                .checked_mul(4)
                .and_then(|b| pos.checked_add(b))
                .is_none_or(|end| end > blob.len())
            {
                return Ok(None);
            }
            let loop_segs_bytes = nseg
                .checked_mul(std::mem::size_of::<usize>())
                .ok_or_else(limit_overflow)?;
            let loop_segs_res = budget.try_reserve(loop_segs_bytes)?;
            let mut loop_segs = Vec::with_capacity(nseg);
            for _ in 0..nseg {
                let Some(sidx) = read_u32(blob, &mut pos).map(|v| v as usize) else {
                    return Ok(None);
                };
                if sidx >= segments.len() {
                    return Ok(None);
                }
                loop_segs.push(sidx);
            }
            if loop_segs.is_empty() {
                drop(loop_segs);
                drop(loop_segs_res);
                continue;
            }
            let parts_est = nseg
                .checked_add(2)
                .and_then(|n| n.checked_mul(PER_CMD_SCRATCH_BYTES))
                .ok_or_else(limit_overflow)?;
            reserve_additional(budget, &mut region_scratch_res, parts_est)?;
            let first = segments[loop_segs[0]];
            let first_rev = if loop_segs.len() >= 2 {
                let next = segments[loop_segs[1]];
                first.end != next.start && first.end != next.end
            } else {
                false
            };
            let start_v = if first_rev { first.end } else { first.start };
            let (sx, sy) = vertices[start_v];
            parts.push(format!("M {sx} {sy}"));
            let mut cur_v = start_v;
            for sidx in loop_segs {
                used_in_region[sidx] = true;
                let seg = segments[sidx];
                let rev = seg.start != cur_v && seg.end == cur_v;
                emit_seg(&mut parts, seg, rev);
                cur_v = if rev { seg.start } else { seg.end };
            }
            parts.push("Z".to_owned());
            drop(loop_segs_res);
        }
        if !parts.is_empty() {
            let joined_len = parts
                .iter()
                .map(String::len)
                .try_fold(0usize, usize::checked_add)
                .and_then(|n| n.checked_add(parts.len().saturating_sub(1)))
                .ok_or_else(limit_overflow)?;
            let pre_retained = joined_len
                .checked_add(wr_lit.len())
                .ok_or_else(limit_overflow)?;
            reserve_additional(budget, retained_res, pre_retained)?;
            let mut path_str = String::with_capacity(joined_len);
            for (i, part) in parts.iter().enumerate() {
                if i > 0 {
                    path_str.push(' ');
                }
                path_str.push_str(part);
            }
            let wr_str = String::from(wr_lit);
            let actual_retained = path_str
                .capacity()
                .checked_add(wr_str.capacity())
                .ok_or_else(limit_overflow)?;
            if actual_retained > pre_retained {
                reserve_additional(budget, retained_res, actual_retained - pre_retained)?;
            }
            fill_regions.push((wr_str, path_str));
        }
        drop(parts);
        drop(region_scratch_res);
    }

    let mut stroke_paths = Vec::new();
    if fill_regions.is_empty() || used_in_region.iter().any(|&u| !u) {
        let stroke_scratch_est = segments
            .len()
            .checked_mul(2)
            .and_then(|n| n.checked_mul(PER_CMD_SCRATCH_BYTES))
            .ok_or_else(limit_overflow)?;
        let stroke_scratch_res = budget.try_reserve(stroke_scratch_est)?;
        let mut parts = Vec::new();
        let mut cur_v: Option<usize> = None;
        for &seg in &segments {
            if cur_v != Some(seg.start) {
                let (sx, sy) = vertices[seg.start];
                parts.push(format!("M {sx} {sy}"));
            }
            emit_seg(&mut parts, seg, false);
            cur_v = Some(seg.end);
        }
        if !parts.is_empty() {
            let joined_len = parts
                .iter()
                .map(String::len)
                .try_fold(0usize, usize::checked_add)
                .and_then(|n| n.checked_add(parts.len().saturating_sub(1)))
                .ok_or_else(limit_overflow)?;
            let pre_retained = joined_len
                .checked_add(std::mem::size_of::<String>())
                .ok_or_else(limit_overflow)?;
            reserve_additional(budget, retained_res, pre_retained)?;
            let mut path_str = String::with_capacity(joined_len);
            for (i, part) in parts.iter().enumerate() {
                if i > 0 {
                    path_str.push(' ');
                }
                path_str.push_str(part);
            }
            let actual_retained = path_str
                .capacity()
                .checked_add(std::mem::size_of::<String>())
                .ok_or_else(limit_overflow)?;
            if actual_retained > pre_retained {
                reserve_additional(budget, retained_res, actual_retained - pre_retained)?;
            }
            stroke_paths = vec![path_str];
            if stroke_paths.capacity() > 1 {
                let extra = (stroke_paths.capacity() - 1)
                    .checked_mul(std::mem::size_of::<String>())
                    .ok_or_else(limit_overflow)?;
                reserve_additional(budget, retained_res, extra)?;
            }
        }
        drop(parts);
        drop(stroke_scratch_res);
    }
    drop(used_in_region);
    drop(segments);
    drop(vertices);
    drop(tables_res);

    if fill_regions.is_empty() && stroke_paths.is_empty() {
        Ok(None)
    } else {
        Ok(Some(DecodedVectorNetwork {
            fill_regions,
            stroke_paths,
        }))
    }
}

fn encode_commands_blob(path: &str) -> Vec<u8> {
    let tokens: Vec<&str> = path.split_whitespace().collect();
    let mut out = Vec::new();
    let mut i = 0_usize;
    let parse_f = |toks: &[&str], idx: usize| -> f32 {
        toks.get(idx)
            .and_then(|s| s.parse::<f32>().ok())
            .unwrap_or(0.0)
    };
    while i < tokens.len() {
        match tokens[i] {
            "Z" | "z" => {
                out.push(0);
                i += 1;
            }
            "M" | "m" => {
                out.push(1);
                out.extend_from_slice(&parse_f(&tokens, i + 1).to_le_bytes());
                out.extend_from_slice(&parse_f(&tokens, i + 2).to_le_bytes());
                i += 3;
            }
            "L" | "l" => {
                out.push(2);
                out.extend_from_slice(&parse_f(&tokens, i + 1).to_le_bytes());
                out.extend_from_slice(&parse_f(&tokens, i + 2).to_le_bytes());
                i += 3;
            }
            "Q" | "q" => {
                out.push(3);
                for k in 1..=4 {
                    out.extend_from_slice(&parse_f(&tokens, i + k).to_le_bytes());
                }
                i += 5;
            }
            "C" | "c" => {
                out.push(4);
                for k in 1..=6 {
                    out.extend_from_slice(&parse_f(&tokens, i + k).to_le_bytes());
                }
                i += 7;
            }
            _ => {
                i += 1;
            }
        }
    }
    if out.is_empty() {
        out.push(0);
    }
    out
}

fn build_skia_stroke_for_export(stroke: &Stroke) -> SkiaStroke {
    let line_cap = match stroke.cap {
        StrokeCap::None | StrokeCap::LineArrow | StrokeCap::TriangleArrow => LineCap::Butt,
        StrokeCap::Round => LineCap::Round,
        StrokeCap::Square => LineCap::Square,
    };
    let line_join = match stroke.join {
        StrokeJoin::Miter => LineJoin::Miter,
        StrokeJoin::Bevel => LineJoin::Bevel,
        StrokeJoin::Round => LineJoin::Round,
    };
    let dash = if !stroke.dash_pattern.is_empty() {
        let mut arr: Vec<f32> = stroke
            .dash_pattern
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .collect();
        if arr.len() & 1 == 1 {
            let copy = arr.clone();
            arr.extend(copy);
        }
        StrokeDash::new(arr, 0.0)
    } else {
        None
    };
    SkiaStroke {
        width: stroke.weight.max(0.0),
        miter_limit: stroke.miter_limit.max(1.0),
        line_cap,
        line_join,
        dash,
    }
}

fn expand_stroke_centerline_to_commands_blob(
    cmd: &str,
    stroke: &Stroke,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<Vec<u8>>> {
    let Some(path) = crate::raster::build_vector_path(&[cmd.to_owned()]) else {
        return Ok(None);
    };
    let mut ts_stroke = build_skia_stroke_for_export(stroke);
    let stroked = crate::raster::paint::dash_and_stroke_budgeted(
        &path,
        &stroke.dash_pattern,
        &mut ts_stroke,
        1.0,
        budget,
    )?;
    let arrow = crate::raster::paint::build_arrow_caps_path_budgeted(&path, stroke, 1.0, budget)?;
    let count_bytes = |p: &tiny_skia::Path| -> DesignResult<usize> {
        let mut n = 0_usize;
        for seg in p.segments() {
            let seg_bytes = match seg {
                PathSegment::MoveTo(_) | PathSegment::LineTo(_) => 9,
                PathSegment::QuadTo(_, _) => 17,
                PathSegment::CubicTo(_, _, _) => 25,
                PathSegment::Close => 1,
            };
            n = n.checked_add(seg_bytes).ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
        }
        Ok(n)
    };
    let mut byte_len = 0_usize;
    if let Some((ref p, _)) = stroked {
        byte_len = byte_len
            .checked_add(count_bytes(p)?)
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
    }
    if let Some((ref p, _)) = arrow {
        byte_len = byte_len
            .checked_add(count_bytes(p)?)
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
    }
    if byte_len == 0 {
        return Ok(None);
    }
    let _blob_scratch_res = budget.try_reserve(byte_len)?;
    let mut out = Vec::with_capacity(byte_len);
    let encode_path = |buf: &mut Vec<u8>, p: &tiny_skia::Path| {
        let push_pt = |b: &mut Vec<u8>, pt: tiny_skia::Point| {
            b.extend_from_slice(&pt.x.to_le_bytes());
            b.extend_from_slice(&pt.y.to_le_bytes());
        };
        for seg in p.segments() {
            match seg {
                PathSegment::MoveTo(pt) => {
                    buf.push(1);
                    push_pt(buf, pt);
                }
                PathSegment::LineTo(pt) => {
                    buf.push(2);
                    push_pt(buf, pt);
                }
                PathSegment::QuadTo(c, pt) => {
                    buf.push(3);
                    push_pt(buf, c);
                    push_pt(buf, pt);
                }
                PathSegment::CubicTo(c1, c2, pt) => {
                    buf.push(4);
                    push_pt(buf, c1);
                    push_pt(buf, c2);
                    push_pt(buf, pt);
                }
                PathSegment::Close => buf.push(0),
            }
        }
    };
    if let Some((ref p, _)) = stroked {
        encode_path(&mut out, p);
    }
    if let Some((ref p, _)) = arrow {
        encode_path(&mut out, p);
    }
    Ok(Some(out))
}

fn push_budgeted_vec<T>(
    vec: &mut Vec<T>,
    value: T,
    budget: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    let limit_overflow = || DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: u64::MAX,
        max: budget.limit_bytes() as u64,
    };
    let old_cap = vec.capacity();
    if vec.len() == old_cap {
        let next_cap = if old_cap == 0 {
            4
        } else {
            old_cap.checked_mul(2).ok_or_else(limit_overflow)?
        };
        let delta = (next_cap - old_cap)
            .checked_mul(std::mem::size_of::<T>())
            .ok_or_else(limit_overflow)?;
        reserve_additional(budget, res, delta)?;
        vec.reserve_exact(next_cap - vec.len());
        if vec.capacity() > next_cap {
            let extra = (vec.capacity() - next_cap)
                .checked_mul(std::mem::size_of::<T>())
                .ok_or_else(limit_overflow)?;
            reserve_additional(budget, res, extra)?;
        }
    }
    vec.push(value);
    Ok(())
}

fn push_budgeted_rule(
    vec: &mut Vec<String>,
    rule: &str,
    budget: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    reserve_additional(budget, res, rule.len())?;
    let mut owned = String::with_capacity(rule.len());
    owned.push_str(rule);
    if owned.capacity() > rule.len() {
        reserve_additional(budget, res, owned.capacity() - rule.len())?;
    }
    push_budgeted_vec(vec, owned, budget, res)
}

fn push_budgeted_string_pair(
    vec: &mut Vec<(String, u32)>,
    rule: &str,
    bidx: u32,
    budget: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    reserve_additional(budget, res, rule.len())?;
    let mut owned = String::with_capacity(rule.len());
    owned.push_str(rule);
    if owned.capacity() > rule.len() {
        reserve_additional(budget, res, owned.capacity() - rule.len())?;
    }
    push_budgeted_vec(vec, (owned, bidx), budget, res)
}

pub(crate) type MatchedStrokeGeometry = (Vec<(String, u32)>, MemoryReservation);

fn match_preserved_stroke_geometry(
    preserved: Option<&PreservedFigData>,
    guid: WireGuid,
    blobs: &BlobTable,
    stroke_path_commands: &[String],
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<MatchedStrokeGeometry>> {
    let Some(raw_sg) = preserved
        .and_then(|p| p.raw_node_changes.get(&guid))
        .and_then(primary_raw_nc)
        .and_then(|raw| raw.get("strokeGeometry"))
        .and_then(serde_json::Value::as_array)
    else {
        return Ok(None);
    };
    if raw_sg.is_empty() {
        return Ok(None);
    }
    let mut scratch_res = budget.try_reserve(0)?;
    let mut matched_res = budget.try_reserve(0)?;
    let mut matched: Vec<(String, u32)> = Vec::new();
    let mut decoded_idx = 0_usize;
    for entry in raw_sg {
        let Some(bidx) = entry
            .get("commandsBlob")
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
        else {
            continue;
        };
        let Some(blob) = blobs.blobs.get(bidx as usize).filter(|b| !b.is_empty()) else {
            return Ok(None);
        };
        let decoded = decode_commands_blob_with_budget(blob, budget, &mut scratch_res)?;
        let Some(cmd) = decoded else {
            continue;
        };
        let same = stroke_path_commands
            .get(decoded_idx)
            .is_some_and(|expected| expected == &cmd);
        drop(cmd);
        scratch_res.resize(0)?;
        if !same {
            return Ok(None);
        }
        let rule = entry
            .get("windingRule")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("NONZERO");
        push_budgeted_string_pair(&mut matched, rule, bidx, budget, &mut matched_res)?;
        decoded_idx += 1;
    }
    if decoded_idx == stroke_path_commands.len() && !matched.is_empty() {
        Ok(Some((matched, matched_res)))
    } else {
        Ok(None)
    }
}

pub(crate) fn match_preserved_stroke_geometry_from_preserved(
    preserved: &PreservedFigData,
    guid: WireGuid,
    stroke_path_commands: &[String],
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<MatchedStrokeGeometry>> {
    let Some(raw_sg) = preserved
        .raw_node_changes
        .get(&guid)
        .and_then(primary_raw_nc)
        .and_then(|raw| raw.get("strokeGeometry"))
        .and_then(serde_json::Value::as_array)
    else {
        return Ok(None);
    };
    if raw_sg.is_empty() {
        return Ok(None);
    }
    let mut scratch_res = budget.try_reserve(0)?;
    let mut matched_res = budget.try_reserve(0)?;
    let mut matched: Vec<(String, u32)> = Vec::new();
    let mut decoded_idx = 0_usize;
    for entry in raw_sg {
        let Some(bidx) = entry
            .get("commandsBlob")
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
        else {
            continue;
        };
        let Some(raw_blob) = preserved.blobs.get(&bidx) else {
            return Ok(None);
        };
        let est_decoded = (raw_blob.bytes_b64.len() / 4)
            .saturating_mul(3)
            .saturating_add(3);
        let mut blob_res = budget.try_reserve(est_decoded)?;
        let Ok(blob) = BASE64_STANDARD.decode(&raw_blob.bytes_b64) else {
            return Ok(None);
        };
        if blob.capacity() > est_decoded {
            reserve_additional(budget, &mut blob_res, blob.capacity() - est_decoded)?;
        }
        if blob.is_empty() {
            return Ok(None);
        }
        let decoded = decode_commands_blob_with_budget(&blob, budget, &mut scratch_res)?;
        drop(blob);
        drop(blob_res);
        let Some(cmd) = decoded else {
            continue;
        };
        let same = stroke_path_commands
            .get(decoded_idx)
            .is_some_and(|expected| expected == &cmd);
        drop(cmd);
        scratch_res.resize(0)?;
        if !same {
            return Ok(None);
        }
        let rule = entry
            .get("windingRule")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("NONZERO");
        push_budgeted_string_pair(&mut matched, rule, bidx, budget, &mut matched_res)?;
        decoded_idx += 1;
    }
    if decoded_idx == stroke_path_commands.len() && !matched.is_empty() {
        Ok(Some((matched, matched_res)))
    } else {
        Ok(None)
    }
}

fn variable_field_to_ir(vf: &str) -> String {
    match vf {
        "CORNER_RADIUS" => "corner_radius".to_owned(),
        "RECTANGLE_TOP_LEFT_CORNER_RADIUS" => "top_left_radius".to_owned(),
        "RECTANGLE_TOP_RIGHT_CORNER_RADIUS" => "top_right_radius".to_owned(),
        "RECTANGLE_BOTTOM_LEFT_CORNER_RADIUS" => "bottom_left_radius".to_owned(),
        "RECTANGLE_BOTTOM_RIGHT_CORNER_RADIUS" => "bottom_right_radius".to_owned(),
        "STROKE_WEIGHT" => "stroke_weight".to_owned(),
        "BORDER_TOP_WEIGHT" => "border_top_weight".to_owned(),
        "BORDER_RIGHT_WEIGHT" => "border_right_weight".to_owned(),
        "BORDER_BOTTOM_WEIGHT" => "border_bottom_weight".to_owned(),
        "BORDER_LEFT_WEIGHT" => "border_left_weight".to_owned(),
        "STACK_SPACING" => "gap".to_owned(),
        "STACK_PADDING_LEFT" => "padding_left".to_owned(),
        "STACK_PADDING_TOP" => "padding_top".to_owned(),
        "STACK_PADDING_RIGHT" => "padding_right".to_owned(),
        "STACK_PADDING_BOTTOM" => "padding_bottom".to_owned(),
        "STACK_COUNTER_SPACING" => "counter_axis_spacing".to_owned(),
        "GRID_ROW_GAP" => "grid_row_gap".to_owned(),
        "GRID_COLUMN_GAP" => "grid_column_gap".to_owned(),
        "TEXT_DATA" => "text".to_owned(),
        "VISIBLE" => "visible".to_owned(),
        "OPACITY" => "opacity".to_owned(),
        "WIDTH" => "width".to_owned(),
        "HEIGHT" => "height".to_owned(),
        "MIN_WIDTH" => "min_width".to_owned(),
        "MAX_WIDTH" => "max_width".to_owned(),
        "MIN_HEIGHT" => "min_height".to_owned(),
        "MAX_HEIGHT" => "max_height".to_owned(),
        "FONT_SIZE" => "font_size".to_owned(),
        "LETTER_SPACING" => "letter_spacing".to_owned(),
        "LINE_HEIGHT" => "line_height".to_owned(),
        "FONT_FAMILY" => "font_family".to_owned(),
        "FONT_STYLE" => "font_style".to_owned(),
        "PARAGRAPH_SPACING" => "paragraph_spacing".to_owned(),
        "PARAGRAPH_INDENT" => "paragraph_indent".to_owned(),
        other => other.to_owned(),
    }
}

fn ir_field_to_variable_field(field: &str) -> Option<&'static str> {
    match field {
        "corner_radius" | "cornerRadius" | "CORNER_RADIUS" => Some("CORNER_RADIUS"),
        "top_left_radius" | "topLeftRadius" | "RECTANGLE_TOP_LEFT_CORNER_RADIUS" => {
            Some("RECTANGLE_TOP_LEFT_CORNER_RADIUS")
        }
        "top_right_radius" | "topRightRadius" | "RECTANGLE_TOP_RIGHT_CORNER_RADIUS" => {
            Some("RECTANGLE_TOP_RIGHT_CORNER_RADIUS")
        }
        "bottom_left_radius" | "bottomLeftRadius" | "RECTANGLE_BOTTOM_LEFT_CORNER_RADIUS" => {
            Some("RECTANGLE_BOTTOM_LEFT_CORNER_RADIUS")
        }
        "bottom_right_radius" | "bottomRightRadius" | "RECTANGLE_BOTTOM_RIGHT_CORNER_RADIUS" => {
            Some("RECTANGLE_BOTTOM_RIGHT_CORNER_RADIUS")
        }
        "stroke_weight" | "strokeWeight" | "STROKE_WEIGHT" => Some("STROKE_WEIGHT"),
        "border_top_weight" | "borderTopWeight" | "BORDER_TOP_WEIGHT" => Some("BORDER_TOP_WEIGHT"),
        "border_right_weight" | "borderRightWeight" | "BORDER_RIGHT_WEIGHT" => {
            Some("BORDER_RIGHT_WEIGHT")
        }
        "border_bottom_weight" | "borderBottomWeight" | "BORDER_BOTTOM_WEIGHT" => {
            Some("BORDER_BOTTOM_WEIGHT")
        }
        "border_left_weight" | "borderLeftWeight" | "BORDER_LEFT_WEIGHT" => {
            Some("BORDER_LEFT_WEIGHT")
        }
        "gap" | "itemSpacing" | "STACK_SPACING" => Some("STACK_SPACING"),
        "padding_left" | "paddingLeft" | "STACK_PADDING_LEFT" => Some("STACK_PADDING_LEFT"),
        "padding_top" | "paddingTop" | "STACK_PADDING_TOP" => Some("STACK_PADDING_TOP"),
        "padding_right" | "paddingRight" | "STACK_PADDING_RIGHT" => Some("STACK_PADDING_RIGHT"),
        "padding_bottom" | "paddingBottom" | "STACK_PADDING_BOTTOM" => Some("STACK_PADDING_BOTTOM"),
        "counter_axis_spacing" | "counterAxisSpacing" | "STACK_COUNTER_SPACING" => {
            Some("STACK_COUNTER_SPACING")
        }
        "grid_row_gap" | "gridRowGap" | "GRID_ROW_GAP" => Some("GRID_ROW_GAP"),
        "grid_column_gap" | "gridColumnGap" | "GRID_COLUMN_GAP" => Some("GRID_COLUMN_GAP"),
        "text" | "TEXT_DATA" => Some("TEXT_DATA"),
        "visible" | "VISIBLE" => Some("VISIBLE"),
        "opacity" | "OPACITY" => Some("OPACITY"),
        "width" | "WIDTH" => Some("WIDTH"),
        "height" | "HEIGHT" => Some("HEIGHT"),
        "min_width" | "minWidth" | "MIN_WIDTH" => Some("MIN_WIDTH"),
        "max_width" | "maxWidth" | "MAX_WIDTH" => Some("MAX_WIDTH"),
        "min_height" | "minHeight" | "MIN_HEIGHT" => Some("MIN_HEIGHT"),
        "max_height" | "maxHeight" | "MAX_HEIGHT" => Some("MAX_HEIGHT"),
        "font_size" | "fontSize" | "FONT_SIZE" => Some("FONT_SIZE"),
        "letter_spacing" | "letterSpacing" | "LETTER_SPACING" => Some("LETTER_SPACING"),
        "line_height" | "lineHeight" | "LINE_HEIGHT" => Some("LINE_HEIGHT"),
        "font_family" | "fontFamily" | "FONT_FAMILY" => Some("FONT_FAMILY"),
        "font_style" | "fontStyle" | "FONT_STYLE" => Some("FONT_STYLE"),
        "paragraph_spacing" | "paragraphSpacing" | "PARAGRAPH_SPACING" => Some("PARAGRAPH_SPACING"),
        "paragraph_indent" | "paragraphIndent" | "PARAGRAPH_INDENT" => Some("PARAGRAPH_INDENT"),
        _ => None,
    }
}

fn extract_alias_guid(var_data: &KiwiValue) -> Option<WireGuid> {
    let val = var_data.field("value")?;
    if let Some(alias) = val.field("alias").and_then(|a| a.field("guid")) {
        return guid_from_kiwi(alias);
    }
    if let Some(args) = val
        .field("expressionValue")
        .and_then(|e| e.field("expressionArguments"))
        .and_then(KiwiValue::as_array)
    {
        for arg in args {
            if let Some(g) = extract_alias_guid(arg) {
                return Some(g);
            }
        }
    }
    None
}

fn make_variable_alias_data(var_guid: WireGuid, resolved_type: &str) -> KiwiValue {
    let mut alias_obj = BTreeMap::new();
    alias_obj.insert("guid".to_owned(), guid_to_kiwi(var_guid));
    let mut any_val = BTreeMap::new();
    any_val.insert("alias".to_owned(), KiwiValue::Object(alias_obj));
    let mut vd = BTreeMap::new();
    vd.insert("value".to_owned(), KiwiValue::Object(any_val));
    vd.insert("dataType".to_owned(), KiwiValue::enum_named("ALIAS"));
    vd.insert(
        "resolvedDataType".to_owned(),
        KiwiValue::enum_named(resolved_type),
    );
    KiwiValue::Object(vd)
}

fn resolve_imported_image_hash(
    wire_hex: &str,
    wire_to_sha256: &BTreeMap<String, String>,
) -> String {
    let lower = wire_hex.to_ascii_lowercase();
    wire_to_sha256.get(&lower).cloned().unwrap_or(lower)
}

fn resolve_export_image_wire_key(
    asset_hash: &str,
    sha256_to_wire: &BTreeMap<String, String>,
) -> String {
    let key = crate::assets::normalize_asset_hash(asset_hash)
        .unwrap_or_else(|| asset_hash.to_ascii_lowercase());
    sha256_to_wire.get(&key).cloned().unwrap_or(key)
}

fn paint_from_kiwi(
    p: &KiwiValue,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
) -> Paint {
    let visible = p
        .field("visible")
        .and_then(KiwiValue::as_bool)
        .unwrap_or(true);
    let opacity = p
        .field("opacity")
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(1.0);
    let blend_mode = p
        .field("blendMode")
        .and_then(KiwiValue::as_str)
        .map_or(BlendMode::Normal, blend_mode_from_wire);
    let paint_type = p
        .field("type")
        .and_then(KiwiValue::as_str)
        .unwrap_or("SOLID");

    let parse_stops = || -> Vec<GradientStop> {
        if let Some(stops_var) = p.field("stopsVar").and_then(KiwiValue::as_array)
            && !stops_var.is_empty()
        {
            return stops_var
                .iter()
                .map(|sv| {
                    let color = sv
                        .field("color")
                        .and_then(color_from_kiwi)
                        .unwrap_or_default();
                    let position = sv
                        .field("position")
                        .and_then(KiwiValue::as_f32)
                        .unwrap_or(0.0);
                    let token_ref = sv.field("colorVar").and_then(extract_alias_guid).map(|g| {
                        var_guid_to_token
                            .get(&g)
                            .cloned()
                            .unwrap_or_else(|| g.to_string())
                    });
                    GradientStop {
                        position,
                        color,
                        token_ref,
                    }
                })
                .collect();
        }
        p.field("stops")
            .and_then(KiwiValue::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|s| GradientStop {
                        position: s
                            .field("position")
                            .and_then(KiwiValue::as_f32)
                            .unwrap_or(0.0),
                        color: s
                            .field("color")
                            .and_then(color_from_kiwi)
                            .unwrap_or_default(),
                        token_ref: None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    };

    let kind = match paint_type {
        "SOLID" => {
            let color = p
                .field("color")
                .and_then(color_from_kiwi)
                .unwrap_or_default();
            let token_ref = p.field("colorVar").and_then(extract_alias_guid).map(|g| {
                var_guid_to_token
                    .get(&g)
                    .cloned()
                    .unwrap_or_else(|| g.to_string())
            });
            PaintKind::Solid { color, token_ref }
        }
        "GRADIENT_LINEAR" => PaintKind::GradientLinear {
            stops: parse_stops(),
            transform: p
                .field("transform")
                .and_then(matrix_from_kiwi)
                .unwrap_or_default(),
        },
        "GRADIENT_RADIAL" => PaintKind::GradientRadial {
            stops: parse_stops(),
            transform: p
                .field("transform")
                .and_then(matrix_from_kiwi)
                .unwrap_or_default(),
        },
        "GRADIENT_ANGULAR" => PaintKind::GradientAngular {
            stops: parse_stops(),
            transform: p
                .field("transform")
                .and_then(matrix_from_kiwi)
                .unwrap_or_default(),
        },
        "GRADIENT_DIAMOND" => PaintKind::GradientDiamond {
            stops: parse_stops(),
            transform: p
                .field("transform")
                .and_then(matrix_from_kiwi)
                .unwrap_or_default(),
        },
        "IMAGE" => {
            let asset_hash = p
                .field("image")
                .and_then(|img| img.field("hash"))
                .and_then(KiwiValue::as_bytes)
                .map(|b| resolve_imported_image_hash(&hex::encode(b), wire_to_sha256))
                .unwrap_or_default();
            let scale_mode = match p.field("imageScaleMode").and_then(KiwiValue::as_str) {
                Some("FIT") => ImageScaleMode::Fit,
                Some("STRETCH") => ImageScaleMode::Crop,
                Some("TILE") => ImageScaleMode::Tile,
                _ => ImageScaleMode::Fill,
            };
            let image_transform = p.field("transform").and_then(matrix_from_kiwi);
            let scaling_factor = p
                .field("scale")
                .and_then(KiwiValue::as_f32)
                .filter(|v| v.is_finite() && *v != 0.0)
                .unwrap_or(1.0);
            let filters = p.field("paintFilter").map(|pf| ImageFilters {
                exposure: pf
                    .field("exposure")
                    .and_then(KiwiValue::as_f32)
                    .unwrap_or(0.0),
                contrast: pf
                    .field("contrast")
                    .and_then(KiwiValue::as_f32)
                    .map_or(0.0, |v| v / PAINT_FILTER_CONTRAST_SCALE),
                saturation: pf
                    .field("vibrance")
                    .and_then(KiwiValue::as_f32)
                    .unwrap_or(0.0),
                temperature: pf
                    .field("temperature")
                    .and_then(KiwiValue::as_f32)
                    .unwrap_or(0.0),
                tint: pf.field("tint").and_then(KiwiValue::as_f32).unwrap_or(0.0),
                highlights: pf
                    .field("highlights")
                    .and_then(KiwiValue::as_f32)
                    .unwrap_or(0.0),
                shadows: pf
                    .field("shadows")
                    .and_then(KiwiValue::as_f32)
                    .unwrap_or(0.0),
            });
            PaintKind::Image {
                asset_hash,
                scale_mode,
                image_transform,
                scaling_factor,
                filters,
            }
        }
        "VIDEO" => {
            let video_hash = p
                .field("video")
                .and_then(|v| v.field("hash"))
                .and_then(KiwiValue::as_bytes)
                .map(hex::encode)
                .unwrap_or_default();
            let poster_hash = p
                .field("image")
                .and_then(|v| v.field("hash"))
                .and_then(KiwiValue::as_bytes)
                .map(|b| resolve_imported_image_hash(&hex::encode(b), wire_to_sha256));
            PaintKind::Video {
                video_hash,
                poster_hash,
            }
        }
        "PATTERN" => PaintKind::Pattern {
            raw: kiwi_to_json(p),
        },
        other => PaintKind::Custom {
            kind: other.to_owned(),
            raw: kiwi_to_json(p),
        },
    };

    Paint {
        visible,
        opacity,
        blend_mode,
        kind,
    }
}

fn hex_or_utf8_bytes(s: &str) -> Vec<u8> {
    if let Ok(decoded) = hex::decode(s)
        && !decoded.is_empty()
    {
        return decoded;
    }
    s.as_bytes().to_vec()
}

fn paint_to_kiwi(
    paint: &Paint,
    schema: &KiwiSchema,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    sha256_to_wire: &BTreeMap<String, String>,
) -> KiwiValue {
    let mut map = BTreeMap::new();
    map.insert("opacity".to_owned(), KiwiValue::Float(paint.opacity));
    map.insert("visible".to_owned(), KiwiValue::Bool(paint.visible));
    map.insert(
        "blendMode".to_owned(),
        KiwiValue::enum_named(blend_mode_to_wire(paint.blend_mode)),
    );

    let emit_gradient = |map: &mut BTreeMap<String, KiwiValue>,
                         type_name: &str,
                         stops: &[GradientStop],
                         transform: Transform2D| {
        map.insert("type".to_owned(), KiwiValue::enum_named(type_name));
        let stop_vals: Vec<KiwiValue> = stops
            .iter()
            .map(|s| {
                let mut sm = BTreeMap::new();
                sm.insert("color".to_owned(), color_to_kiwi(s.color));
                sm.insert("position".to_owned(), KiwiValue::Float(s.position));
                KiwiValue::Object(sm)
            })
            .collect();
        map.insert("stops".to_owned(), KiwiValue::Array(stop_vals));
        if stops.iter().any(|s| s.token_ref.is_some()) {
            let stop_var_vals: Vec<KiwiValue> = stops
                .iter()
                .map(|s| {
                    let mut svm = BTreeMap::new();
                    svm.insert("color".to_owned(), color_to_kiwi(s.color));
                    svm.insert("position".to_owned(), KiwiValue::Float(s.position));
                    if let Some(tok) = &s.token_ref
                        && let Some((vg, _)) = resolve_var_guid(tok)
                    {
                        svm.insert("colorVar".to_owned(), make_variable_alias_data(vg, "COLOR"));
                    }
                    KiwiValue::Object(svm)
                })
                .collect();
            map.insert("stopsVar".to_owned(), KiwiValue::Array(stop_var_vals));
        }
        map.insert("transform".to_owned(), matrix_to_kiwi(transform));
    };

    match &paint.kind {
        PaintKind::Solid { color, token_ref } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("SOLID"));
            map.insert("color".to_owned(), color_to_kiwi(*color));
            if let Some(tok) = token_ref
                && let Some((vg, _)) = resolve_var_guid(tok)
            {
                map.insert("colorVar".to_owned(), make_variable_alias_data(vg, "COLOR"));
            }
        }
        PaintKind::GradientLinear { stops, transform } => {
            emit_gradient(&mut map, "GRADIENT_LINEAR", stops, *transform);
        }
        PaintKind::GradientRadial { stops, transform } => {
            emit_gradient(&mut map, "GRADIENT_RADIAL", stops, *transform);
        }
        PaintKind::GradientAngular { stops, transform } => {
            emit_gradient(&mut map, "GRADIENT_ANGULAR", stops, *transform);
        }
        PaintKind::GradientDiamond { stops, transform } => {
            emit_gradient(&mut map, "GRADIENT_DIAMOND", stops, *transform);
        }
        PaintKind::Image {
            asset_hash,
            scale_mode,
            image_transform,
            scaling_factor,
            filters,
        } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("IMAGE"));
            let wire_key = resolve_export_image_wire_key(asset_hash, sha256_to_wire);
            let mut img = BTreeMap::new();
            img.insert(
                "hash".to_owned(),
                KiwiValue::Bytes(hex_or_utf8_bytes(&wire_key)),
            );
            map.insert("image".to_owned(), KiwiValue::Object(img));
            let mode_str = match scale_mode {
                ImageScaleMode::Fill => "FILL",
                ImageScaleMode::Fit => "FIT",
                ImageScaleMode::Crop => "STRETCH",
                ImageScaleMode::Tile => "TILE",
            };
            map.insert("imageScaleMode".to_owned(), KiwiValue::enum_named(mode_str));
            if let Some(t) = image_transform {
                map.insert("transform".to_owned(), matrix_to_kiwi(*t));
            }
            if (*scaling_factor - 1.0).abs() > 1e-6 {
                map.insert("scale".to_owned(), KiwiValue::Float(*scaling_factor));
            }
            if let Some(f) = filters {
                let mut pf = BTreeMap::new();
                if f.exposure != 0.0 {
                    pf.insert("exposure".to_owned(), KiwiValue::Float(f.exposure));
                }
                if f.contrast != 0.0 {
                    pf.insert(
                        "contrast".to_owned(),
                        KiwiValue::Float(f.contrast * PAINT_FILTER_CONTRAST_SCALE),
                    );
                }
                if f.saturation != 0.0 {
                    pf.insert("vibrance".to_owned(), KiwiValue::Float(f.saturation));
                }
                if f.temperature != 0.0 {
                    pf.insert("temperature".to_owned(), KiwiValue::Float(f.temperature));
                }
                if f.tint != 0.0 {
                    pf.insert("tint".to_owned(), KiwiValue::Float(f.tint));
                }
                if f.highlights != 0.0 {
                    pf.insert("highlights".to_owned(), KiwiValue::Float(f.highlights));
                }
                if f.shadows != 0.0 {
                    pf.insert("shadows".to_owned(), KiwiValue::Float(f.shadows));
                }
                if !pf.is_empty() {
                    map.insert("paintFilter".to_owned(), KiwiValue::Object(pf));
                }
            }
        }
        PaintKind::Video {
            video_hash,
            poster_hash,
        } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("VIDEO"));
            let mut vid = BTreeMap::new();
            vid.insert(
                "hash".to_owned(),
                KiwiValue::Bytes(hex_or_utf8_bytes(video_hash)),
            );
            map.insert("video".to_owned(), KiwiValue::Object(vid));
            if let Some(poster) = poster_hash {
                let wire_poster = resolve_export_image_wire_key(poster, sha256_to_wire);
                let mut img = BTreeMap::new();
                img.insert(
                    "hash".to_owned(),
                    KiwiValue::Bytes(hex_or_utf8_bytes(&wire_poster)),
                );
                map.insert("image".to_owned(), KiwiValue::Object(img));
            }
        }
        PaintKind::Pattern { raw } => {
            if let Ok(KiwiValue::Object(raw_map)) =
                json_to_kiwi_for_type(schema, &KiwiFieldType::Named("Paint".to_owned()), raw, 0)
            {
                for (k, v) in raw_map {
                    map.insert(k, v);
                }
            }
            map.insert("type".to_owned(), KiwiValue::enum_named("PATTERN"));
            map.insert("opacity".to_owned(), KiwiValue::Float(paint.opacity));
            map.insert("visible".to_owned(), KiwiValue::Bool(paint.visible));
            map.insert(
                "blendMode".to_owned(),
                KiwiValue::enum_named(blend_mode_to_wire(paint.blend_mode)),
            );
        }
        PaintKind::Custom { kind, raw } => {
            if let Ok(KiwiValue::Object(raw_map)) =
                json_to_kiwi_for_type(schema, &KiwiFieldType::Named("Paint".to_owned()), raw, 0)
            {
                for (k, v) in raw_map {
                    map.insert(k, v);
                }
            }
            let wire_kind = if schema.enum_value("PaintType", kind).is_some() {
                kind.as_str()
            } else {
                "CUSTOM"
            };
            map.insert("type".to_owned(), KiwiValue::enum_named(wire_kind));
            map.insert("opacity".to_owned(), KiwiValue::Float(paint.opacity));
            map.insert("visible".to_owned(), KiwiValue::Bool(paint.visible));
            map.insert(
                "blendMode".to_owned(),
                KiwiValue::enum_named(blend_mode_to_wire(paint.blend_mode)),
            );
        }
    }

    KiwiValue::Object(map)
}

fn effect_from_kiwi(e: &KiwiValue) -> Effect {
    let visible = e
        .field("visible")
        .and_then(KiwiValue::as_bool)
        .unwrap_or(true);
    let blend_mode = e
        .field("blendMode")
        .and_then(KiwiValue::as_str)
        .map_or(BlendMode::Normal, blend_mode_from_wire);
    let etype = e
        .field("type")
        .and_then(KiwiValue::as_str)
        .unwrap_or("DROP_SHADOW");
    let radius = e.field("radius").and_then(KiwiValue::as_f32).unwrap_or(0.0);

    let kind = match etype {
        "DROP_SHADOW" => {
            let (offset_x, offset_y) = e
                .field("offset")
                .and_then(vector_from_kiwi)
                .unwrap_or((0.0, 0.0));
            EffectKind::DropShadow {
                color: e
                    .field("color")
                    .and_then(color_from_kiwi)
                    .unwrap_or_default(),
                offset_x,
                offset_y,
                radius,
                spread: e.field("spread").and_then(KiwiValue::as_f32).unwrap_or(0.0),
                show_shadow_behind_node: e
                    .field("showShadowBehindNode")
                    .and_then(KiwiValue::as_bool)
                    .unwrap_or(true),
            }
        }
        "INNER_SHADOW" => {
            let (offset_x, offset_y) = e
                .field("offset")
                .and_then(vector_from_kiwi)
                .unwrap_or((0.0, 0.0));
            EffectKind::InnerShadow {
                color: e
                    .field("color")
                    .and_then(color_from_kiwi)
                    .unwrap_or_default(),
                offset_x,
                offset_y,
                radius,
                spread: e.field("spread").and_then(KiwiValue::as_f32).unwrap_or(0.0),
            }
        }
        "FOREGROUND_BLUR" | "LAYER_BLUR" => EffectKind::LayerBlur { radius },
        "BACKGROUND_BLUR" => EffectKind::BackgroundBlur { radius },
        other => EffectKind::Exotic {
            kind: other.to_owned(),
            raw: kiwi_to_json(e),
        },
    };

    Effect {
        visible,
        blend_mode,
        kind,
    }
}

fn effect_to_kiwi(effect: &Effect, schema: &KiwiSchema) -> KiwiValue {
    let mut map = BTreeMap::new();
    map.insert("visible".to_owned(), KiwiValue::Bool(effect.visible));
    map.insert(
        "blendMode".to_owned(),
        KiwiValue::enum_named(blend_mode_to_wire(effect.blend_mode)),
    );
    match &effect.kind {
        EffectKind::DropShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
            show_shadow_behind_node,
        } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("DROP_SHADOW"));
            map.insert("color".to_owned(), color_to_kiwi(*color));
            map.insert("offset".to_owned(), vector_to_kiwi(*offset_x, *offset_y));
            map.insert("radius".to_owned(), KiwiValue::Float(*radius));
            map.insert("spread".to_owned(), KiwiValue::Float(*spread));
            map.insert(
                "showShadowBehindNode".to_owned(),
                KiwiValue::Bool(*show_shadow_behind_node),
            );
        }
        EffectKind::InnerShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
        } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("INNER_SHADOW"));
            map.insert("color".to_owned(), color_to_kiwi(*color));
            map.insert("offset".to_owned(), vector_to_kiwi(*offset_x, *offset_y));
            map.insert("radius".to_owned(), KiwiValue::Float(*radius));
            map.insert("spread".to_owned(), KiwiValue::Float(*spread));
        }
        EffectKind::LayerBlur { radius } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("FOREGROUND_BLUR"));
            map.insert("radius".to_owned(), KiwiValue::Float(*radius));
        }
        EffectKind::BackgroundBlur { radius } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("BACKGROUND_BLUR"));
            map.insert("radius".to_owned(), KiwiValue::Float(*radius));
        }
        EffectKind::Exotic { kind, raw } => {
            if let Ok(KiwiValue::Object(raw_map)) =
                json_to_kiwi_for_type(schema, &KiwiFieldType::Named("Effect".to_owned()), raw, 0)
            {
                for (k, v) in raw_map {
                    map.insert(k, v);
                }
            }
            let wire_kind = if schema.enum_value("EffectType", kind).is_some() {
                kind.as_str()
            } else {
                "CUSTOM"
            };
            map.insert("type".to_owned(), KiwiValue::enum_named(wire_kind));
            map.insert("visible".to_owned(), KiwiValue::Bool(effect.visible));
            map.insert(
                "blendMode".to_owned(),
                KiwiValue::enum_named(blend_mode_to_wire(effect.blend_mode)),
            );
        }
    }
    KiwiValue::Object(map)
}

fn line_height_from_kiwi(val: &KiwiValue) -> LineHeight {
    let v = val
        .field("value")
        .and_then(KiwiValue::as_f32)
        .unwrap_or(f32::NAN);
    let units = val
        .field("units")
        .and_then(KiwiValue::as_str)
        .unwrap_or("PERCENT");
    if !v.is_finite() {
        return LineHeight::Auto;
    }
    match units {
        "PIXELS" => LineHeight::Pixels(v),
        "RAW" => LineHeight::Percent(v * 100.0),
        "PERCENT" if (v - 100.0).abs() < 1e-4 => LineHeight::Auto,
        "PERCENT" => LineHeight::Percent(v),
        _ => LineHeight::Auto,
    }
}

fn line_height_to_kiwi(lh: LineHeight) -> KiwiValue {
    let mut map = BTreeMap::new();
    match lh {
        LineHeight::Auto => {
            map.insert("value".to_owned(), KiwiValue::Float(100.0));
            map.insert("units".to_owned(), KiwiValue::enum_named("PERCENT"));
        }
        LineHeight::Pixels(v) => {
            map.insert("value".to_owned(), KiwiValue::Float(v));
            map.insert("units".to_owned(), KiwiValue::enum_named("PIXELS"));
        }
        LineHeight::Percent(v) => {
            map.insert("value".to_owned(), KiwiValue::Float(v / 100.0));
            map.insert("units".to_owned(), KiwiValue::enum_named("RAW"));
        }
    }
    KiwiValue::Object(map)
}

fn letter_spacing_from_kiwi(val: &KiwiValue) -> LetterSpacing {
    let v = val
        .field("value")
        .and_then(KiwiValue::as_f32)
        .filter(|x| x.is_finite())
        .unwrap_or(0.0);
    let units = val
        .field("units")
        .and_then(KiwiValue::as_str)
        .unwrap_or("PIXELS");
    match units {
        "PIXELS" => LetterSpacing::Pixels(v),
        _ => LetterSpacing::Percent(v),
    }
}

fn letter_spacing_to_kiwi(ls: LetterSpacing) -> KiwiValue {
    let mut map = BTreeMap::new();
    match ls {
        LetterSpacing::Pixels(v) => {
            map.insert("value".to_owned(), KiwiValue::Float(v));
            map.insert("units".to_owned(), KiwiValue::enum_named("PIXELS"));
        }
        LetterSpacing::Percent(v) => {
            map.insert("value".to_owned(), KiwiValue::Float(v));
            map.insert("units".to_owned(), KiwiValue::enum_named("PERCENT"));
        }
    }
    KiwiValue::Object(map)
}

fn text_case_from_wire(s: Option<&str>) -> TextCase {
    match s {
        Some("UPPER") => TextCase::Upper,
        Some("LOWER") => TextCase::Lower,
        Some("TITLE") => TextCase::Title,
        Some("SMALL_CAPS") => TextCase::SmallCaps,
        Some("SMALL_CAPS_FORCED") => TextCase::SmallCapsForced,
        _ => TextCase::Original,
    }
}

fn text_case_to_wire(c: TextCase) -> &'static str {
    match c {
        TextCase::Original => "ORIGINAL",
        TextCase::Upper => "UPPER",
        TextCase::Lower => "LOWER",
        TextCase::Title => "TITLE",
        TextCase::SmallCaps => "SMALL_CAPS",
        TextCase::SmallCapsForced => "SMALL_CAPS_FORCED",
    }
}

fn text_decoration_from_wire(s: Option<&str>) -> TextDecoration {
    match s {
        Some("UNDERLINE") => TextDecoration::Underline,
        Some("STRIKETHROUGH") => TextDecoration::Strikethrough,
        _ => TextDecoration::None,
    }
}

fn text_decoration_to_wire(d: TextDecoration) -> &'static str {
    match d {
        TextDecoration::None => "NONE",
        TextDecoration::Underline => "UNDERLINE",
        TextDecoration::Strikethrough => "STRIKETHROUGH",
    }
}

fn text_style_from_nc(
    nc: &KiwiValue,
    base: &TextStyle,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
) -> TextStyle {
    let mut style = base.clone();
    if let Some(fn_obj) = nc.field("fontName") {
        let family = fn_obj
            .field("family")
            .and_then(KiwiValue::as_str)
            .unwrap_or(&base.font.family)
            .to_owned();
        let style_name = fn_obj
            .field("style")
            .and_then(KiwiValue::as_str)
            .unwrap_or(&base.font.style)
            .to_owned();
        let (weight, italic) = infer_font_weight_and_italic(&style_name);
        style.font = FontSpec {
            family,
            style: style_name,
            weight,
            italic,
        };
    }
    if let Some(fs) = nc.field("fontSize").and_then(KiwiValue::as_f32)
        && fs.is_finite()
    {
        style.font_size = fs;
    }
    if let Some(lh) = nc.field("lineHeight") {
        style.line_height = line_height_from_kiwi(lh);
    }
    if let Some(ls) = nc.field("letterSpacing") {
        style.letter_spacing = letter_spacing_from_kiwi(ls);
    }
    if let Some(tc) = nc.field("textCase").and_then(KiwiValue::as_str) {
        style.text_case = text_case_from_wire(Some(tc));
    }
    if let Some(td) = nc.field("textDecoration").and_then(KiwiValue::as_str) {
        style.decoration = text_decoration_from_wire(Some(td));
    }
    if let Some(paints) = nc.field("fillPaints").and_then(KiwiValue::as_array)
        && let Some(first) = paints.first()
    {
        let converted = paint_from_kiwi(first, var_guid_to_token, wire_to_sha256);
        if let PaintKind::Solid { color, token_ref } = converted.kind {
            style.color = Some(color);
            style.color_token = token_ref;
        }
    }
    if let Some(on) = nc
        .field("toggledOnOTFeatures")
        .and_then(KiwiValue::as_array)
    {
        for item in on {
            if let Some(tag) = item.as_str() {
                style.opentype_features.insert(tag.to_owned(), 1);
            }
        }
    }
    if let Some(off) = nc
        .field("toggledOffOTFeatures")
        .and_then(KiwiValue::as_array)
    {
        for item in off {
            if let Some(tag) = item.as_str() {
                style.opentype_features.insert(tag.to_owned(), 0);
            }
        }
    }
    style
}

fn text_data_from_nc(
    nc: &KiwiValue,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
) -> TextData {
    let default_style =
        text_style_from_nc(nc, &TextStyle::default(), var_guid_to_token, wire_to_sha256);
    let td = nc.field("textData");
    let content = td
        .and_then(|t| t.field("characters"))
        .and_then(KiwiValue::as_str)
        .unwrap_or("")
        .to_owned();

    let mut override_map: BTreeMap<u32, TextStyle> = BTreeMap::new();
    if let Some(table) = td
        .and_then(|t| t.field("styleOverrideTable"))
        .and_then(KiwiValue::as_array)
    {
        for entry in table {
            let sid = entry
                .field("styleID")
                .and_then(KiwiValue::as_u32)
                .unwrap_or(0);
            if sid == 0 {
                continue;
            }
            override_map.insert(
                sid,
                text_style_from_nc(entry, &default_style, var_guid_to_token, wire_to_sha256),
            );
        }
    }

    let mut runs = Vec::new();
    if let Some(char_ids) = td
        .and_then(|t| t.field("characterStyleIDs"))
        .and_then(KiwiValue::as_array)
        && !char_ids.is_empty()
        && !override_map.is_empty()
    {
        let ids: Vec<u32> = char_ids.iter().map(|v| v.as_u32().unwrap_or(0)).collect();
        let mut run_start = 0_usize;
        let mut cur_id = ids[0];
        for i in 1..=ids.len() {
            if i == ids.len() || ids[i] != cur_id {
                if cur_id != 0
                    && let Some(style) = override_map.get(&cur_id)
                {
                    let start = utf16_offset_to_utf8(&content, run_start);
                    let end = utf16_offset_to_utf8(&content, i);
                    if start < end {
                        runs.push(TextRun {
                            start,
                            end,
                            style: style.clone(),
                        });
                    }
                }
                if i < ids.len() {
                    cur_id = ids[i];
                    run_start = i;
                }
            }
        }
    }

    let align = match nc.field("textAlignHorizontal").and_then(KiwiValue::as_str) {
        Some("CENTER") => TextAlign::Center,
        Some("RIGHT") => TextAlign::Right,
        Some("JUSTIFIED") => TextAlign::Justified,
        _ => TextAlign::Left,
    };
    let align_vertical = match nc.field("textAlignVertical").and_then(KiwiValue::as_str) {
        Some("CENTER") => TextAlignVertical::Center,
        Some("BOTTOM") => TextAlignVertical::Bottom,
        _ => TextAlignVertical::Top,
    };
    let auto_resize = if nc.field("textTruncation").and_then(KiwiValue::as_str) == Some("ENDING") {
        TextAutoResize::Truncate
    } else {
        match nc.field("textAutoResize").and_then(KiwiValue::as_str) {
            Some("WIDTH_AND_HEIGHT") => TextAutoResize::WidthAndHeight,
            Some("HEIGHT") => TextAutoResize::Height,
            _ => TextAutoResize::None,
        }
    };
    let list_style = match td
        .and_then(|t| t.field("lines"))
        .and_then(KiwiValue::as_array)
        .and_then(|lines| lines.first())
        .and_then(|l| l.field("lineType"))
        .and_then(KiwiValue::as_str)
    {
        Some("ORDERED_LIST") => ListStyle::Ordered,
        Some("UNORDERED_LIST") => ListStyle::Unordered,
        _ => ListStyle::None,
    };
    let max_lines = nc
        .field("maxLines")
        .and_then(KiwiValue::as_i32)
        .and_then(|v| (v > 0).then_some(v as u32));

    TextData {
        content,
        default_style,
        runs,
        align,
        align_vertical,
        auto_resize,
        paragraph_spacing: nc
            .field("paragraphSpacing")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0),
        paragraph_indent: nc
            .field("paragraphIndent")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0),
        list_style,
        max_lines,
    }
}

fn font_name_to_kiwi(font: &FontSpec) -> KiwiValue {
    let mut map = BTreeMap::new();
    map.insert("family".to_owned(), KiwiValue::String(font.family.clone()));
    map.insert(
        "style".to_owned(),
        KiwiValue::String(synthesize_font_style(font)),
    );
    map.insert("postscript".to_owned(), KiwiValue::String(String::new()));
    KiwiValue::Object(map)
}

fn emit_ot_features(
    map: &mut BTreeMap<String, KiwiValue>,
    features: &BTreeMap<String, u32>,
    schema: &KiwiSchema,
) {
    let mut on = Vec::new();
    let mut off = Vec::new();
    for (tag, &val) in features {
        let upper = tag.to_ascii_uppercase();
        if schema.enum_value("OpenTypeFeature", &upper).is_none() {
            continue;
        }
        if val != 0 {
            on.push(KiwiValue::enum_named(upper));
        } else {
            off.push(KiwiValue::enum_named(upper));
        }
    }
    if !on.is_empty() {
        map.insert("toggledOnOTFeatures".to_owned(), KiwiValue::Array(on));
    }
    if !off.is_empty() {
        map.insert("toggledOffOTFeatures".to_owned(), KiwiValue::Array(off));
    }
}

fn plugin_data_from_nc(nc: &KiwiValue) -> Vec<PluginDataRecord> {
    let mut plugins = Vec::new();
    if let Some(items) = nc.field("pluginData").and_then(KiwiValue::as_array) {
        for item in items {
            let plugin_id = item
                .field("pluginID")
                .and_then(KiwiValue::as_str)
                .unwrap_or("")
                .to_owned();
            let key = item
                .field("key")
                .and_then(KiwiValue::as_str)
                .unwrap_or("")
                .to_owned();
            let value = item
                .field("value")
                .and_then(KiwiValue::as_str)
                .unwrap_or("")
                .to_owned();
            plugins.push(PluginDataRecord {
                plugin_id,
                key,
                value,
            });
        }
    }
    plugins
}

fn extract_plugin_and_shared_data(
    nc: &KiwiValue,
) -> (
    Vec<PluginDataRecord>,
    BTreeMap<String, BTreeMap<String, String>>,
) {
    let plugins = plugin_data_from_nc(nc);
    let mut shared: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();

    if let Some(spd) = nc.field("sharedPluginData") {
        if let Some(items) = spd.as_array() {
            for item in items {
                let ns = item
                    .field("namespace")
                    .or_else(|| item.field("pluginID"))
                    .and_then(KiwiValue::as_str)
                    .unwrap_or("")
                    .to_owned();
                let key = item
                    .field("key")
                    .and_then(KiwiValue::as_str)
                    .unwrap_or("")
                    .to_owned();
                let value = item
                    .field("value")
                    .and_then(KiwiValue::as_str)
                    .unwrap_or("")
                    .to_owned();
                if !ns.is_empty() {
                    shared.entry(ns).or_default().insert(key, value);
                }
            }
        } else if let Some(obj) = spd.as_object() {
            if let Some(entries) = obj.get("entries").and_then(KiwiValue::as_array) {
                for item in entries {
                    let ns = item
                        .field("namespace")
                        .or_else(|| item.field("pluginID"))
                        .and_then(KiwiValue::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let key = item
                        .field("key")
                        .and_then(KiwiValue::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let value = item
                        .field("value")
                        .and_then(KiwiValue::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if !ns.is_empty() {
                        shared.entry(ns).or_default().insert(key, value);
                    }
                }
            } else {
                for (ns, kv_val) in obj {
                    if let Some(kv_map) = kv_val.as_object() {
                        let ns_entry = shared.entry(ns.clone()).or_default();
                        for (k, v) in kv_map {
                            if let Some(s) = v.as_str() {
                                ns_entry.insert(k.clone(), s.to_owned());
                            }
                        }
                    }
                }
            }
        }
    }

    (plugins, shared)
}

fn plugin_data_to_kiwi(records: &[PluginDataRecord]) -> KiwiValue {
    let items = records
        .iter()
        .map(|r| {
            let mut m = BTreeMap::new();
            m.insert(
                "pluginID".to_owned(),
                KiwiValue::String(r.plugin_id.clone()),
            );
            m.insert("key".to_owned(), KiwiValue::String(r.key.clone()));
            m.insert("value".to_owned(), KiwiValue::String(r.value.clone()));
            KiwiValue::Object(m)
        })
        .collect();
    KiwiValue::Array(items)
}

fn shared_plugin_data_entries_to_kiwi(
    shared: &BTreeMap<String, BTreeMap<String, String>>,
    ns_field_name: &str,
) -> Vec<KiwiValue> {
    let mut items = Vec::new();
    for (ns, kv) in shared {
        for (k, v) in kv {
            let mut m = BTreeMap::new();
            m.insert(ns_field_name.to_owned(), KiwiValue::String(ns.clone()));
            m.insert("key".to_owned(), KiwiValue::String(k.clone()));
            m.insert("value".to_owned(), KiwiValue::String(v.clone()));
            items.push(KiwiValue::Object(m));
        }
    }
    items
}

fn shared_plugin_data_for_schema(
    shared: &BTreeMap<String, BTreeMap<String, String>>,
    schema: &KiwiSchema,
) -> Option<KiwiValue> {
    let field = schema.field_of("NodeChange", "sharedPluginData")?;
    let KiwiFieldType::Named(target_name) = field.field_type.as_ref()? else {
        return None;
    };
    let target_def = schema.definition(target_name).ok()?;
    if field.is_array {
        let ns_field = if target_def.fields_by_name.contains_key("namespace") {
            "namespace"
        } else if target_def.fields_by_name.contains_key("pluginID") {
            "pluginID"
        } else {
            return None;
        };
        if !target_def.fields_by_name.contains_key("key")
            || !target_def.fields_by_name.contains_key("value")
        {
            return None;
        }
        return Some(KiwiValue::Array(shared_plugin_data_entries_to_kiwi(
            shared, ns_field,
        )));
    }
    if let Some(&entries_idx) = target_def.fields_by_name.get("entries") {
        let entries_field = &target_def.fields[entries_idx];
        if entries_field.is_array
            && let Some(KiwiFieldType::Named(elem_name)) = entries_field.field_type.as_ref()
            && let Ok(elem_def) = schema.definition(elem_name)
        {
            let ns_field = if elem_def.fields_by_name.contains_key("namespace") {
                "namespace"
            } else if elem_def.fields_by_name.contains_key("pluginID") {
                "pluginID"
            } else {
                return None;
            };
            if elem_def.fields_by_name.contains_key("key")
                && elem_def.fields_by_name.contains_key("value")
            {
                let mut wrapper = BTreeMap::new();
                wrapper.insert(
                    "entries".to_owned(),
                    KiwiValue::Array(shared_plugin_data_entries_to_kiwi(shared, ns_field)),
                );
                return Some(KiwiValue::Object(wrapper));
            }
        }
    }
    None
}

fn emit_plugin_and_shared_data(
    nc: &mut BTreeMap<String, KiwiValue>,
    mut plugins: Vec<PluginDataRecord>,
    shared: Option<&BTreeMap<String, BTreeMap<String, String>>>,
    schema: &KiwiSchema,
) {
    if let Some(shared_map) = shared
        && !shared_map.is_empty()
    {
        if let Some(val) = shared_plugin_data_for_schema(shared_map, schema) {
            nc.insert("sharedPluginData".to_owned(), val);
        } else {
            for (ns, kv) in shared_map {
                let encoded_id = format!("{SHARED_PLUGIN_DATA_PREFIX}{ns}");
                for (k, v) in kv {
                    if !plugins
                        .iter()
                        .any(|r| r.plugin_id == encoded_id && r.key == *k)
                    {
                        plugins.push(PluginDataRecord {
                            plugin_id: encoded_id.clone(),
                            key: k.clone(),
                            value: v.clone(),
                        });
                    }
                }
            }
        }
    }
    if !plugins.is_empty() {
        nc.insert("pluginData".to_owned(), plugin_data_to_kiwi(&plugins));
    }
}

fn read_akort_plugin<'a>(records: &'a [PluginDataRecord], key: &str) -> Option<&'a str> {
    records
        .iter()
        .find(|r| r.plugin_id == AKORT_PLUGIN_ID && r.key == key)
        .map(|r| r.value.as_str())
}

fn upsert_akort_plugin(records: &mut Vec<PluginDataRecord>, key: &str, value: String) {
    if let Some(existing) = records
        .iter_mut()
        .find(|r| r.plugin_id == AKORT_PLUGIN_ID && r.key == key)
    {
        existing.value = value;
    } else {
        records.push(PluginDataRecord {
            plugin_id: AKORT_PLUGIN_ID.to_owned(),
            key: key.to_owned(),
            value,
        });
    }
}

fn normalize_angle_deg(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let r = normalize_f32(deg);
    if (r + 180.0).abs() < 1e-4 { 180.0 } else { r }
}

fn decompose_wire_transform(
    t: Transform2D,
    width: f32,
    height: f32,
    force_flip_xy: bool,
) -> (Transform2D, f32, bool, bool) {
    let col0_len2 = t.m00 * t.m00 + t.m10 * t.m10;
    let col1_len2 = t.m01 * t.m01 + t.m11 * t.m11;
    let dot = t.m00 * t.m01 + t.m10 * t.m11;
    let is_orthogonal =
        (col0_len2 - 1.0).abs() < 1e-3 && (col1_len2 - 1.0).abs() < 1e-3 && dot.abs() < 1e-3;
    if !is_orthogonal {
        let mut clean = t;
        clean.normalize();
        return (clean, 0.0, false, false);
    }

    let det = t.m00 * t.m11 - t.m01 * t.m10;
    let (rotation, flip_x, flip_y) = if det < 0.0 {
        let rot_fx = normalize_angle_deg((-t.m10).atan2(-t.m00).to_degrees());
        let rot_fy = normalize_angle_deg(t.m10.atan2(t.m00).to_degrees());
        if rot_fy.abs() < rot_fx.abs() {
            (rot_fy, false, true)
        } else {
            (rot_fx, true, false)
        }
    } else if force_flip_xy {
        let base_rot = normalize_angle_deg(t.m10.atan2(t.m00).to_degrees());
        let shifted = normalize_angle_deg(if base_rot > 0.0 {
            base_rot - 180.0
        } else {
            base_rot + 180.0
        });
        (shifted, true, true)
    } else {
        (
            normalize_angle_deg(t.m10.atan2(t.m00).to_degrees()),
            false,
            false,
        )
    };

    let w = if width.is_finite() {
        width.max(0.0)
    } else {
        0.0
    };
    let h = if height.is_finite() {
        height.max(0.0)
    } else {
        0.0
    };
    let mut residual = Transform2D::identity();
    if rotation.abs() > 1e-4 {
        let cx = w * 0.5;
        let cy = h * 0.5;
        let (sin, cos) = rotation.to_radians().sin_cos();
        let rot = Transform2D {
            m00: cos,
            m01: -sin,
            m02: cx - cx * cos + cy * sin,
            m10: sin,
            m11: cos,
            m12: cy - cx * sin - cy * cos,
        };
        residual = compose_transform2d(residual, rot);
    }
    if flip_x || flip_y {
        let sx = if flip_x { -1.0 } else { 1.0 };
        let sy = if flip_y { -1.0 } else { 1.0 };
        let tx = if flip_x { w } else { 0.0 };
        let ty = if flip_y { h } else { 0.0 };
        let flip = Transform2D {
            m00: sx,
            m01: 0.0,
            m02: tx,
            m10: 0.0,
            m11: sy,
            m12: ty,
        };
        residual = compose_transform2d(residual, flip);
    }

    let lx = if t.m02.is_finite() {
        normalize_f32(t.m02 - residual.m02)
    } else {
        0.0
    };
    let ly = if t.m12.is_finite() {
        normalize_f32(t.m12 - residual.m12)
    } else {
        0.0
    };
    let base = Transform2D {
        m02: lx,
        m12: ly,
        ..Transform2D::identity()
    };
    (base, rotation, flip_x, flip_y)
}

fn compose_export_transform(node: &NodeRecord, tx: f32, ty: f32, w: f32, h: f32) -> Transform2D {
    build_local_transform2d(tx, ty, w, h, node)
}

fn transforms_approx_eq(a: Transform2D, b: Transform2D) -> bool {
    (a.m00 - b.m00).abs() < 1e-4
        && (a.m01 - b.m01).abs() < 1e-4
        && (a.m02 - b.m02).abs() < 1e-4
        && (a.m10 - b.m10).abs() < 1e-4
        && (a.m11 - b.m11).abs() < 1e-4
        && (a.m12 - b.m12).abs() < 1e-4
}

fn extract_grid_track_guids(nc: &KiwiValue, field: &str) -> Vec<WireGuid> {
    let Some(entries) = nc
        .field(field)
        .and_then(|m| m.field("entries"))
        .and_then(KiwiValue::as_array)
    else {
        return Vec::new();
    };
    let mut pairs: Vec<(String, WireGuid)> = entries
        .iter()
        .filter_map(|e| {
            let id = e.field("id").and_then(guid_from_kiwi)?;
            let pos = e
                .field("position")
                .and_then(KiwiValue::as_str)
                .unwrap_or("")
                .to_owned();
            Some((pos, id))
        })
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    pairs.into_iter().map(|(_, g)| g).collect()
}

fn grid_track_from_sizing(track_size: &KiwiValue) -> GridTrack {
    let func = track_size
        .field("maxSizing")
        .or_else(|| track_size.field("minSizing"));
    let Some(func) = func else {
        return GridTrack::Auto;
    };
    let kind = func.field("type").and_then(KiwiValue::as_str);
    let val = func
        .field("value")
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    match kind {
        Some("FIXED") => GridTrack::Fixed(val),
        Some("FLEX") if val > 0.0 => GridTrack::Fr(val),
        Some("HUG") => GridTrack::Hug,
        _ => GridTrack::Auto,
    }
}

fn import_grid_tracks(nc: &KiwiValue, pos_field: &str, sizing_field: &str) -> Vec<GridTrack> {
    let ordered_guids = extract_grid_track_guids(nc, pos_field);
    let mut sizing_by_guid: BTreeMap<WireGuid, GridTrack> = BTreeMap::new();
    let mut fallback_tracks = Vec::new();
    if let Some(entries) = nc
        .field(sizing_field)
        .and_then(|m| m.field("entries"))
        .and_then(KiwiValue::as_array)
    {
        for entry in entries {
            let track = entry
                .field("trackSize")
                .map_or(GridTrack::Auto, grid_track_from_sizing);
            if let Some(id) = entry.field("id").and_then(guid_from_kiwi) {
                sizing_by_guid.insert(id, track);
            }
            fallback_tracks.push(track);
        }
    }
    if ordered_guids.is_empty() {
        return fallback_tracks;
    }
    ordered_guids
        .into_iter()
        .map(|g| sizing_by_guid.get(&g).copied().unwrap_or(GridTrack::Auto))
        .collect()
}

fn grid_sizing_func_to_kiwi(kind: &str, value: f32) -> KiwiValue {
    let mut m = BTreeMap::new();
    m.insert("type".to_owned(), KiwiValue::enum_named(kind));
    m.insert("value".to_owned(), KiwiValue::Float(value));
    KiwiValue::Object(m)
}

fn extract_grid_track_guids_from_json(raw_nc: &serde_json::Value, field: &str) -> Vec<WireGuid> {
    let Some(entries) = raw_nc
        .get(field)
        .and_then(|m| m.get("entries"))
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    let mut pairs: Vec<(String, WireGuid)> = entries
        .iter()
        .filter_map(|e| {
            let id_obj = e.get("id")?.as_object()?;
            let sid = id_obj.get("sessionID")?.as_u64()?;
            let lid = id_obj.get("localID")?.as_u64()?;
            let id = WireGuid::new(u32::try_from(sid).ok()?, u32::try_from(lid).ok()?);
            let pos = e
                .get("position")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_owned();
            Some((pos, id))
        })
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    pairs.into_iter().map(|(_, g)| g).collect()
}

fn build_grid_tracks_kiwi(
    tracks: &[GridTrack],
    prefix: &str,
    node_id: &NodeId,
    existing_guids: &[WireGuid],
    alloc: &mut GuidAllocator,
) -> (Vec<WireGuid>, KiwiValue, KiwiValue) {
    let mut guids = Vec::with_capacity(tracks.len());
    let mut pos_entries = Vec::with_capacity(tracks.len());
    let mut sizing_entries = Vec::new();

    for (idx, &track) in tracks.iter().enumerate() {
        let g = if let Some(&existing) = existing_guids.get(idx) {
            alloc.reserve(existing);
            existing
        } else {
            alloc.alloc_deterministic(&format!("{prefix}:{}:{idx}", node_id.as_str()), 4)
        };
        guids.push(g);
        let mut pe = BTreeMap::new();
        pe.insert("id".to_owned(), guid_to_kiwi(g));
        pe.insert(
            "position".to_owned(),
            KiwiValue::String(fractional_position(idx)),
        );
        pos_entries.push(KiwiValue::Object(pe));

        let sizing_fn = match track {
            GridTrack::Fixed(px) => Some(("FIXED", px)),
            GridTrack::Fr(v) => Some(("FLEX", v)),
            GridTrack::Hug => Some(("HUG", 0.0)),
            GridTrack::Auto => None,
        };
        if let Some((kind, val)) = sizing_fn {
            let mut ts = BTreeMap::new();
            ts.insert("minSizing".to_owned(), grid_sizing_func_to_kiwi(kind, val));
            ts.insert("maxSizing".to_owned(), grid_sizing_func_to_kiwi(kind, val));
            let mut se = BTreeMap::new();
            se.insert("id".to_owned(), guid_to_kiwi(g));
            se.insert("trackSize".to_owned(), KiwiValue::Object(ts));
            sizing_entries.push(KiwiValue::Object(se));
        }
    }

    let mut pos_map = BTreeMap::new();
    pos_map.insert("entries".to_owned(), KiwiValue::Array(pos_entries));
    let mut sizing_map = BTreeMap::new();
    sizing_map.insert("entries".to_owned(), KiwiValue::Array(sizing_entries));
    (
        guids,
        KiwiValue::Object(pos_map),
        KiwiValue::Object(sizing_map),
    )
}

fn reconcile_grid_anchors_on_nc(
    nc: &mut KiwiValue,
    node: &NodeRecord,
    parent_node_id: Option<&NodeId>,
    grid_col_track_guids: &BTreeMap<NodeId, Vec<WireGuid>>,
    grid_row_track_guids: &BTreeMap<NodeId, Vec<WireGuid>>,
    old_parent_col_guids: &[WireGuid],
    old_parent_row_guids: &[WireGuid],
) {
    let Some(parent_id) = parent_node_id else {
        return;
    };
    let Some(map) = (match nc {
        KiwiValue::Object(m) => Some(m),
        _ => None,
    }) else {
        return;
    };

    if let Some(row_guids) = grid_row_track_guids.get(parent_id) {
        let desired_row = node.grid_placement.and_then(|gp| gp.row).or_else(|| {
            let old_anchor = map.get("gridRowAnchor").and_then(guid_from_kiwi)?;
            old_parent_row_guids
                .iter()
                .position(|&g| g == old_anchor)
                .map(|i| (i + 1) as u32)
        });
        if let Some(row_line) = desired_row
            && row_line >= 1
        {
            if let Some(&target_guid) = row_guids.get((row_line - 1) as usize) {
                map.insert("gridRowAnchor".to_owned(), guid_to_kiwi(target_guid));
            } else {
                map.remove("gridRowAnchor");
            }
        } else if let Some(cur_anchor) = map.get("gridRowAnchor").and_then(guid_from_kiwi)
            && !row_guids.contains(&cur_anchor)
        {
            map.remove("gridRowAnchor");
        }
    }

    if let Some(col_guids) = grid_col_track_guids.get(parent_id) {
        let desired_col = node.grid_placement.and_then(|gp| gp.col).or_else(|| {
            let old_anchor = map.get("gridColumnAnchor").and_then(guid_from_kiwi)?;
            old_parent_col_guids
                .iter()
                .position(|&g| g == old_anchor)
                .map(|i| (i + 1) as u32)
        });
        if let Some(col_line) = desired_col
            && col_line >= 1
        {
            if let Some(&target_guid) = col_guids.get((col_line - 1) as usize) {
                map.insert("gridColumnAnchor".to_owned(), guid_to_kiwi(target_guid));
            } else {
                map.remove("gridColumnAnchor");
            }
        } else if let Some(cur_anchor) = map.get("gridColumnAnchor").and_then(guid_from_kiwi)
            && !col_guids.contains(&cur_anchor)
        {
            map.remove("gridColumnAnchor");
        }
    }
}

fn estimate_json_bytes(val: &serde_json::Value) -> usize {
    match val {
        serde_json::Value::Null | serde_json::Value::Bool(_) => 8,
        serde_json::Value::Number(_) => 16,
        serde_json::Value::String(s) => std::mem::size_of::<String>().saturating_add(s.len()),
        serde_json::Value::Array(items) => std::mem::size_of::<Vec<serde_json::Value>>()
            .saturating_add(
                items
                    .iter()
                    .map(estimate_json_bytes)
                    .fold(0_usize, usize::saturating_add),
            ),
        serde_json::Value::Object(map) => map.iter().fold(32_usize, |acc, (k, v)| {
            acc.saturating_add(std::mem::size_of::<String>())
                .saturating_add(k.len())
                .saturating_add(estimate_json_bytes(v))
        }),
    }
}

fn estimate_kiwi_json_bytes(val: &KiwiValue) -> usize {
    match val {
        KiwiValue::Null | KiwiValue::Bool(_) | KiwiValue::Byte(_) => 8,
        KiwiValue::Int(_)
        | KiwiValue::Uint(_)
        | KiwiValue::Int64(_)
        | KiwiValue::Uint64(_)
        | KiwiValue::Float(_) => 16,
        KiwiValue::String(s) => std::mem::size_of::<String>().saturating_add(s.len()),
        KiwiValue::Bytes(bytes) => {
            64_usize.saturating_add(bytes.len().div_ceil(3).saturating_mul(4))
        }
        KiwiValue::Enum(name, _) => std::mem::size_of::<String>()
            .saturating_add(name.len())
            .saturating_add(16),
        KiwiValue::Array(items) => std::mem::size_of::<Vec<serde_json::Value>>().saturating_add(
            items
                .iter()
                .map(estimate_kiwi_json_bytes)
                .fold(0_usize, usize::saturating_add),
        ),
        KiwiValue::Object(map) => map.iter().fold(32_usize, |acc, (k, v)| {
            acc.saturating_add(std::mem::size_of::<String>())
                .saturating_add(k.len())
                .saturating_add(estimate_kiwi_json_bytes(v))
        }),
    }
}

fn estimate_kiwi_encoded_bytes(val: &KiwiValue) -> usize {
    match val {
        KiwiValue::Null => 0,
        KiwiValue::Bool(_) | KiwiValue::Byte(_) => 1,
        KiwiValue::Int(_) | KiwiValue::Uint(_) | KiwiValue::Float(_) | KiwiValue::Enum(_, _) => 5,
        KiwiValue::Int64(_) | KiwiValue::Uint64(_) => 10,
        KiwiValue::String(s) => s.len().saturating_add(1),
        KiwiValue::Bytes(bytes) => bytes.len().saturating_add(5),
        KiwiValue::Array(items) => 5_usize.saturating_add(
            items
                .iter()
                .map(estimate_kiwi_encoded_bytes)
                .fold(0_usize, usize::saturating_add),
        ),
        KiwiValue::Object(map) => 1_usize.saturating_add(map.values().fold(0_usize, |acc, v| {
            acc.saturating_add(2)
                .saturating_add(estimate_kiwi_encoded_bytes(v))
        })),
    }
}

fn push_raw_node_change(
    map: &mut BTreeMap<WireGuid, serde_json::Value>,
    guid: WireGuid,
    raw_json: serde_json::Value,
) {
    match map.entry(guid) {
        std::collections::btree_map::Entry::Vacant(e) => {
            e.insert(raw_json);
        }
        std::collections::btree_map::Entry::Occupied(mut e) => {
            let slot = e.get_mut();
            if let serde_json::Value::Array(arr) = slot {
                arr.push(raw_json);
            } else {
                let first = std::mem::replace(slot, serde_json::Value::Null);
                *slot = serde_json::Value::Array(vec![first, raw_json]);
            }
        }
    }
}

fn raw_nc_records(val: &serde_json::Value) -> Vec<&serde_json::Value> {
    match val {
        serde_json::Value::Array(arr) => arr.iter().collect(),
        serde_json::Value::Object(_) => vec![val],
        _ => Vec::new(),
    }
}

fn primary_raw_nc(val: &serde_json::Value) -> Option<&serde_json::Value> {
    match val {
        serde_json::Value::Object(_) => Some(val),
        serde_json::Value::Array(arr) => arr
            .iter()
            .rev()
            .find(|v| v.get("phase").and_then(serde_json::Value::as_str) != Some("REMOVED"))
            .or_else(|| arr.last()),
        _ => None,
    }
}

pub(crate) struct RawStylePaintDecoder<'a> {
    preserved: &'a PreservedFigData,
    var_guid_to_token: BTreeMap<WireGuid, String>,
}

fn guid_from_json(val: &serde_json::Value) -> Option<WireGuid> {
    let s = val
        .get("sessionID")?
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())?;
    let l = val
        .get("localID")?
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())?;
    Some(WireGuid::new(s, l))
}

impl<'a> RawStylePaintDecoder<'a> {
    pub(crate) fn new(preserved: &'a PreservedFigData) -> Self {
        let mut col_guid_to_name: BTreeMap<WireGuid, String> = BTreeMap::new();
        for (&guid, raw) in &preserved.raw_node_changes {
            let Some(nc) = primary_raw_nc(raw) else {
                continue;
            };
            if nc.get("type").and_then(serde_json::Value::as_str) == Some("VARIABLE_SET") {
                let name = nc
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("Variables");
                col_guid_to_name.insert(guid, name.to_owned());
            }
        }
        let mut known_cols: Vec<&str> = preserved
            .resource_guids
            .keys()
            .filter_map(|k| k.strip_prefix("collection:"))
            .collect();
        known_cols.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        known_cols.dedup();

        let mut var_guid_to_token: BTreeMap<WireGuid, String> = BTreeMap::new();
        for (&guid, raw) in &preserved.raw_node_changes {
            let Some(nc) = primary_raw_nc(raw) else {
                continue;
            };
            if nc.get("type").and_then(serde_json::Value::as_str) != Some("VARIABLE") {
                continue;
            }
            let col_guid = nc
                .get("variableSetID")
                .and_then(|vs| vs.get("guid"))
                .and_then(guid_from_json)
                .or_else(|| {
                    nc.get("parentIndex")
                        .and_then(|pi| pi.get("guid"))
                        .and_then(guid_from_json)
                });
            let Some(col_name) = col_guid.and_then(|cg| col_guid_to_name.get(&cg)) else {
                continue;
            };
            let var_name = nc
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("variable");
            var_guid_to_token.insert(guid, format!("{col_name}/{var_name}"));
        }

        for (k, &vg) in &preserved.resource_guids {
            if var_guid_to_token.contains_key(&vg) {
                continue;
            }
            if let Some(rest) = k
                .strip_prefix("variable:")
                .or_else(|| k.strip_prefix("var:"))
            {
                let token = known_cols
                    .iter()
                    .find_map(|col| {
                        rest.strip_prefix(col)
                            .and_then(|tail| tail.strip_prefix(':'))
                            .map(|var| format!("{col}/{var}"))
                    })
                    .unwrap_or_else(|| match rest.split_once(':') {
                        Some((col, name)) => format!("{col}/{name}"),
                        None => rest.to_owned(),
                    });
                var_guid_to_token.insert(vg, token);
            }
        }
        Self {
            preserved,
            var_guid_to_token,
        }
    }

    pub(crate) fn decode_fill_paints(&self, style_name: &str) -> Option<Vec<Paint>> {
        let guid = self
            .preserved
            .resource_guids
            .get(&format!("style:{style_name}"))?;
        let raw_json = self
            .preserved
            .raw_node_changes
            .get(guid)
            .and_then(primary_raw_nc)?;
        let Some(raw_paints) = raw_json.get("fillPaints").filter(|v| !v.is_null()) else {
            return Some(Vec::new());
        };
        let kiwi_paints = json_to_kiwi(raw_paints).ok()?;
        let paints = kiwi_paints
            .as_array()?
            .iter()
            .map(|p| {
                paint_from_kiwi(
                    p,
                    &self.var_guid_to_token,
                    &self.preserved.asset_wire_to_sha256,
                )
            })
            .collect();
        Some(paints)
    }
}

fn emit_raw_records_for_guid(
    schema: &KiwiSchema,
    preserved: Option<&PreservedFigData>,
    guid: WireGuid,
    primary_nc: KiwiValue,
    out: &mut Vec<KiwiValue>,
) {
    let Some(serde_json::Value::Array(arr)) = preserved.and_then(|p| p.raw_node_changes.get(&guid))
    else {
        out.push(primary_nc);
        return;
    };
    if arr.is_empty() {
        out.push(primary_nc);
        return;
    }
    let primary_idx = arr
        .iter()
        .rposition(|v| v.get("phase").and_then(serde_json::Value::as_str) != Some("REMOVED"))
        .unwrap_or(arr.len() - 1);
    let mut primary_slot = Some(primary_nc);
    for (idx, rec_json) in arr.iter().enumerate() {
        if idx == primary_idx {
            if let Some(pnc) = primary_slot.take() {
                out.push(pnc);
            }
        } else if let Ok(companion) = json_to_kiwi_for_type(
            schema,
            &KiwiFieldType::Named("NodeChange".to_owned()),
            rec_json,
            0,
        ) {
            out.push(companion);
        }
    }
    if let Some(pnc) = primary_slot {
        out.push(pnc);
    }
}

fn capture_preserved_fields(
    nc: &KiwiValue,
    guid: WireGuid,
    preserved: &mut PreservedFigData,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    let Some(obj) = nc.as_object() else {
        return Ok(());
    };
    if !preserved.raw_node_changes.contains_key(&guid) {
        let pre_est = estimate_kiwi_json_bytes(nc);
        reserve_additional(budget, reservation, pre_est)?;
        let raw_json = kiwi_to_json(nc);
        let actual = estimate_json_bytes(&raw_json);
        if actual > pre_est {
            reserve_additional(budget, reservation, actual - pre_est)?;
        }
        push_raw_node_change(&mut preserved.raw_node_changes, guid, raw_json);
    }
    let modeled_set: BTreeSet<&str> = MODELED_NODE_CHANGE_FIELDS.iter().copied().collect();
    let mut present_fields = BTreeSet::new();
    let mut unmodeled = BTreeMap::new();
    for (k, v) in obj {
        present_fields.insert(k.clone());
        if !modeled_set.contains(k.as_str()) {
            let pre_est = k.len().saturating_add(estimate_kiwi_json_bytes(v));
            reserve_additional(budget, reservation, pre_est)?;
            let jv = kiwi_to_json(v);
            let actual = k.len().saturating_add(estimate_json_bytes(&jv));
            if actual > pre_est {
                reserve_additional(budget, reservation, actual - pre_est)?;
            }
            unmodeled.insert(k.clone(), jv);
        }
    }
    let mut omitted_fields = BTreeSet::new();
    for &field in MODELED_NODE_CHANGE_FIELDS {
        if !present_fields.contains(field) {
            omitted_fields.insert(field.to_owned());
        }
    }
    preserved.node_field_presence.insert(
        guid,
        FieldPresenceMask {
            present_fields,
            omitted_fields,
        },
    );
    if !unmodeled.is_empty() {
        preserved.node_unmodeled_fields.insert(guid, unmodeled);
    }
    if let Some(dt) = obj.get("derivedTextData") {
        let mut glyph_blobs = Vec::new();
        if let Some(glyphs) = dt.field("glyphs").and_then(KiwiValue::as_array) {
            for g in glyphs {
                if let Some(idx) = g.field("commandsBlob").and_then(KiwiValue::as_u32) {
                    glyph_blobs.push(idx);
                }
            }
        }
        let pre_est = estimate_kiwi_json_bytes(dt);
        reserve_additional(budget, reservation, pre_est)?;
        let dt_json = kiwi_to_json(dt);
        let actual = estimate_json_bytes(&dt_json);
        if actual > pre_est {
            reserve_additional(budget, reservation, actual - pre_est)?;
        }
        preserved.derived_text.insert(
            guid,
            DerivedTextSnapshot {
                raw_json: dt_json,
                glyph_blobs,
            },
        );
    }
    if obj.contains_key("size") || obj.contains_key("transform") {
        let (size_x, size_y) = obj
            .get("size")
            .and_then(vector_from_kiwi)
            .unwrap_or((0.0, 0.0));
        let transform = obj
            .get("transform")
            .and_then(matrix_from_kiwi)
            .unwrap_or_default();
        preserved.saved_geometry.insert(
            guid,
            SavedLayoutGeometry {
                size_x,
                size_y,
                transform,
            },
        );
    }
    let (plugins, shared) = extract_plugin_and_shared_data(nc);
    if !plugins.is_empty() {
        preserved.plugin_data.insert(guid, plugins);
    }
    if !shared.is_empty() {
        preserved.shared_plugin_data.insert(guid, shared);
    }
    Ok(())
}

fn find_canvas_entry_name(entries: &BTreeMap<String, Vec<u8>>) -> Option<String> {
    if entries.contains_key("canvas.fig") {
        return Some("canvas.fig".to_owned());
    }
    if entries.contains_key("canvas") {
        return Some("canvas".to_owned());
    }
    entries
        .iter()
        .filter(|(name, _)| {
            let lower = name.to_ascii_lowercase();
            !lower.ends_with(".png")
                && !lower.ends_with(".jpg")
                && !lower.ends_with(".jpeg")
                && !lower.ends_with(".webp")
                && !lower.ends_with(".json")
                && !lower.starts_with("images/")
                && !lower.starts_with("videos/")
        })
        .max_by_key(|(_, data)| data.len())
        .map(|(name, _)| name.clone())
}

fn import_variable_value(
    vd: &KiwiValue,
    var_guid_to_pair: &BTreeMap<WireGuid, (String, String)>,
) -> Option<VariableValue> {
    let val = vd.field("value")?;
    let dtype = vd
        .field("dataType")
        .and_then(KiwiValue::as_str)
        .or_else(|| vd.field("resolvedDataType").and_then(KiwiValue::as_str))?;
    match dtype {
        "ALIAS" => {
            let target_guid = val
                .field("alias")
                .and_then(|a| a.field("guid"))
                .and_then(guid_from_kiwi)?;
            let (collection, name) = var_guid_to_pair.get(&target_guid)?;
            Some(VariableValue::Alias {
                collection: collection.clone(),
                name: name.clone(),
            })
        }
        "COLOR" => val
            .field("colorValue")
            .and_then(color_from_kiwi)
            .map(VariableValue::Color),
        "FLOAT" => val
            .field("floatValue")
            .and_then(KiwiValue::as_f32)
            .map(VariableValue::Float),
        "STRING" => val
            .field("textValue")
            .and_then(KiwiValue::as_str)
            .map(|s| VariableValue::String(s.to_owned())),
        "BOOLEAN" => val
            .field("boolValue")
            .and_then(KiwiValue::as_bool)
            .map(VariableValue::Boolean),
        _ => None,
    }
}

fn component_prop_defs_from_nc(nc: &KiwiValue) -> BTreeMap<String, ComponentPropDef> {
    let mut out = BTreeMap::new();
    let Some(defs) = nc.field("componentPropDefs").and_then(KiwiValue::as_array) else {
        return out;
    };
    for def in defs {
        if def.field("isDeleted").and_then(KiwiValue::as_bool) == Some(true) {
            continue;
        }
        let name = def
            .field("name")
            .and_then(KiwiValue::as_str)
            .unwrap_or("")
            .to_owned();
        if name.is_empty() {
            continue;
        }
        let prop_type = match def.field("type").and_then(KiwiValue::as_str) {
            Some("TEXT") => ComponentPropType::Text,
            Some("INSTANCE_SWAP") => ComponentPropType::InstanceSwap,
            Some("VARIANT") => ComponentPropType::Variant,
            _ => ComponentPropType::Boolean,
        };
        let default_value = if let Some(init) = def.field("initialValue") {
            match prop_type {
                ComponentPropType::Boolean => init
                    .field("boolValue")
                    .and_then(KiwiValue::as_bool)
                    .map_or(serde_json::Value::Bool(false), serde_json::Value::Bool),
                ComponentPropType::Text | ComponentPropType::Variant => init
                    .field("textValue")
                    .and_then(|td| td.field("characters"))
                    .and_then(KiwiValue::as_str)
                    .map_or_else(
                        || serde_json::Value::String(String::new()),
                        |s| serde_json::Value::String(s.to_owned()),
                    ),
                ComponentPropType::InstanceSwap => init
                    .field("guidValue")
                    .and_then(guid_from_kiwi)
                    .map_or(serde_json::Value::Null, |g| {
                        serde_json::Value::String(g.to_string())
                    }),
            }
        } else {
            serde_json::Value::Null
        };
        out.insert(
            name.clone(),
            ComponentPropDef {
                name,
                prop_type,
                default_value,
                variant_options: Vec::new(),
            },
        );
    }
    out
}

struct NodeProjectionCtx<'a> {
    guid_to_node_id: &'a BTreeMap<WireGuid, NodeId>,
    col_guid_to_name: &'a BTreeMap<WireGuid, String>,
    mode_guid_to_id: &'a BTreeMap<(WireGuid, WireGuid), String>,
    var_guid_to_token: &'a BTreeMap<WireGuid, String>,
    style_guid_to_name: &'a BTreeMap<WireGuid, String>,
    wire_to_sha256: &'a BTreeMap<String, String>,
    grid_parent_row_index: &'a BTreeMap<WireGuid, BTreeMap<WireGuid, u32>>,
    grid_parent_col_index: &'a BTreeMap<WireGuid, BTreeMap<WireGuid, u32>>,
}

#[derive(Clone, Copy)]
enum BlobBytesLookup<'b> {
    Raw(&'b [&'b [u8]]),
    Owned(&'b [Vec<u8>]),
}

impl<'b> BlobBytesLookup<'b> {
    fn get(&self, idx: usize) -> Option<&'b [u8]> {
        match self {
            Self::Raw(slice) => slice.get(idx).copied(),
            Self::Owned(slice) => slice.get(idx).map(Vec::as_slice),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn project_node_record_from_nc(
    nc: &KiwiValue,
    guid: WireGuid,
    node_id: NodeId,
    parent: Option<NodeId>,
    parent_guid: Option<WireGuid>,
    parent_stack_mode: Option<&str>,
    parent_is_canvas_or_section: bool,
    order_key: String,
    children: Vec<NodeId>,
    ctx: &NodeProjectionCtx<'_>,
    blobs: BlobBytesLookup<'_>,
    budget: &RequestMemoryBudget,
    retained_vector_res: &mut MemoryReservation,
) -> DesignResult<NodeRecord> {
    let plugins = plugin_data_from_nc(nc);
    let source_id =
        read_akort_plugin(&plugins, AKORT_SEMANTIC_ID_KEY).and_then(|s| SourceId::new(s).ok());
    let raw_type = nc
        .field("type")
        .and_then(KiwiValue::as_str)
        .unwrap_or("FRAME");
    let stack_mode_str = nc.field("stackMode").and_then(KiwiValue::as_str);
    let resize_to_fit = nc.field("resizeToFit").and_then(KiwiValue::as_bool) == Some(true);
    let is_state_group = nc.field("isStateGroup").and_then(KiwiValue::as_bool) == Some(true);
    let akort_kind_hint = read_akort_plugin(&plugins, AKORT_NODE_KIND_KEY);

    let kind = match akort_kind_hint {
        Some("icon") => NodeKind::Icon,
        Some("image") => NodeKind::Image,
        _ => match raw_type {
            "SECTION" => NodeKind::Section,
            "GROUP" => NodeKind::Group,
            "FRAME" if is_state_group => NodeKind::ComponentSet,
            "FRAME"
                if resize_to_fit
                    && (stack_mode_str.is_none() || stack_mode_str == Some("NONE")) =>
            {
                NodeKind::Group
            }
            "FRAME" => NodeKind::Frame,
            "RECTANGLE" => NodeKind::Rectangle,
            "ROUNDED_RECTANGLE" => NodeKind::RoundedRectangle,
            "ELLIPSE" => NodeKind::Ellipse,
            "LINE" => NodeKind::Line,
            "REGULAR_POLYGON" => NodeKind::Polygon,
            "STAR" => NodeKind::Star,
            "VECTOR" => NodeKind::Vector,
            "BOOLEAN_OPERATION" => NodeKind::BooleanOperation,
            "TEXT" => NodeKind::Text,
            "TEXT_PATH" => NodeKind::TextPath,
            "SYMBOL" => NodeKind::Component,
            "INSTANCE" => NodeKind::Instance,
            _ => NodeKind::Frame,
        },
    };

    let is_artboard = kind == NodeKind::Frame && parent_is_canvas_or_section;

    let (width, height) = nc
        .field("size")
        .and_then(vector_from_kiwi)
        .map(|(w, h)| {
            (
                if w.is_finite() { w } else { 0.0 },
                if h.is_finite() { h } else { 0.0 },
            )
        })
        .unwrap_or((0.0, 0.0));
    let wire_transform = nc
        .field("transform")
        .and_then(matrix_from_kiwi)
        .unwrap_or_default();
    let force_flip_xy = read_akort_plugin(&plugins, AKORT_FLIP_KEY) == Some("xy");
    let (transform, rotation, flip_x, flip_y) =
        decompose_wire_transform(wire_transform, width, height, force_flip_xy);

    let base_r = nc
        .field("cornerRadius")
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let corner_radii = CornerRadii {
        top_left: nc
            .field("rectangleTopLeftCornerRadius")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(base_r),
        top_right: nc
            .field("rectangleTopRightCornerRadius")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(base_r),
        bottom_right: nc
            .field("rectangleBottomRightCornerRadius")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(base_r),
        bottom_left: nc
            .field("rectangleBottomLeftCornerRadius")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(base_r),
    };
    let corner_smoothing = nc
        .field("cornerSmoothing")
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);

    let fills: Vec<Paint> = nc
        .field("fillPaints")
        .and_then(KiwiValue::as_array)
        .map(|arr| {
            arr.iter()
                .map(|p| paint_from_kiwi(p, ctx.var_guid_to_token, ctx.wire_to_sha256))
                .collect()
        })
        .unwrap_or_default();

    let stroke_weight = nc
        .field("strokeWeight")
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(1.0);
    let stroke_align = stroke_align_from_wire(nc.field("strokeAlign").and_then(KiwiValue::as_str));
    let stroke_cap = stroke_cap_from_wire(nc.field("strokeCap").and_then(KiwiValue::as_str));
    let stroke_join = stroke_join_from_wire(nc.field("strokeJoin").and_then(KiwiValue::as_str));
    let miter_limit = nc
        .field("miterLimit")
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(4.0);
    let dash_pattern: Vec<f32> = nc
        .field("dashPattern")
        .and_then(KiwiValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(KiwiValue::as_f32)
                .filter(|v| v.is_finite())
                .collect()
        })
        .unwrap_or_default();
    let strokes: Vec<Stroke> = nc
        .field("strokePaints")
        .and_then(KiwiValue::as_array)
        .map(|arr| {
            arr.iter()
                .map(|p| Stroke {
                    paint: paint_from_kiwi(p, ctx.var_guid_to_token, ctx.wire_to_sha256),
                    weight: stroke_weight,
                    align: stroke_align,
                    cap: stroke_cap,
                    join: stroke_join,
                    miter_limit,
                    dash_pattern: dash_pattern.clone(),
                })
                .collect()
        })
        .unwrap_or_default();

    let stroke_weights = if nc
        .field("borderStrokeWeightsIndependent")
        .and_then(KiwiValue::as_bool)
        == Some(true)
        || nc.field("borderTopWeight").is_some()
        || nc.field("borderRightWeight").is_some()
        || nc.field("borderBottomWeight").is_some()
        || nc.field("borderLeftWeight").is_some()
    {
        Some(StrokeWeights {
            top: nc
                .field("borderTopWeight")
                .and_then(KiwiValue::as_f32)
                .unwrap_or(stroke_weight),
            right: nc
                .field("borderRightWeight")
                .and_then(KiwiValue::as_f32)
                .unwrap_or(stroke_weight),
            bottom: nc
                .field("borderBottomWeight")
                .and_then(KiwiValue::as_f32)
                .unwrap_or(stroke_weight),
            left: nc
                .field("borderLeftWeight")
                .and_then(KiwiValue::as_f32)
                .unwrap_or(stroke_weight),
        })
    } else {
        None
    };

    let effects: Vec<Effect> = nc
        .field("effects")
        .and_then(KiwiValue::as_array)
        .map(|arr| arr.iter().map(effect_from_kiwi).collect())
        .unwrap_or_default();

    let layout_mode = match stack_mode_str {
        Some("HORIZONTAL") => LayoutMode::Horizontal,
        Some("VERTICAL") => LayoutMode::Vertical,
        Some("GRID") => LayoutMode::Grid,
        _ => LayoutMode::None,
    };
    let (auto_layout, mut layout_sizing_h, mut layout_sizing_v) = if layout_mode != LayoutMode::None
    {
        let base_pad = nc
            .field("stackPadding")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let top = nc
            .field("stackVerticalPadding")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(base_pad);
        let left = nc
            .field("stackHorizontalPadding")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(base_pad);
        let bottom = nc
            .field("stackPaddingBottom")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(top);
        let right = nc
            .field("stackPaddingRight")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(left);

        let primary_sizing = if nc.field("stackPrimarySizing").is_none()
            && matches!(layout_mode, LayoutMode::Horizontal | LayoutMode::Vertical)
        {
            SizingMode::Hug
        } else {
            sizing_from_wire(nc.field("stackPrimarySizing").and_then(KiwiValue::as_str))
        };
        let counter_sizing =
            sizing_from_wire(nc.field("stackCounterSizing").and_then(KiwiValue::as_str));
        let (sh, sv) = match layout_mode {
            LayoutMode::Horizontal => (primary_sizing, counter_sizing),
            LayoutMode::Vertical => (counter_sizing, primary_sizing),
            LayoutMode::Grid | LayoutMode::None => (SizingMode::Fixed, SizingMode::Fixed),
        };

        let base_gap = if layout_mode == LayoutMode::Grid {
            nc.field("gridColumnGap")
                .or_else(|| nc.field("stackSpacing"))
                .and_then(KiwiValue::as_f32)
                .filter(|v| v.is_finite())
                .unwrap_or(0.0)
        } else {
            nc.field("stackSpacing")
                .and_then(KiwiValue::as_f32)
                .filter(|v| v.is_finite())
                .unwrap_or(0.0)
        };
        let mut counter_axis_spacing = nc
            .field("stackCounterSpacing")
            .and_then(KiwiValue::as_f32)
            .and_then(|v| v.is_finite().then_some(v));
        if layout_mode == LayoutMode::Grid
            && counter_axis_spacing.is_none()
            && let Some(rg) = nc
                .field("gridRowGap")
                .and_then(KiwiValue::as_f32)
                .filter(|v| v.is_finite())
            && (rg - base_gap).abs() > 1e-5
        {
            counter_axis_spacing = Some(rg);
        }
        let align_content = match nc
            .field("stackCounterAlignContent")
            .and_then(KiwiValue::as_str)
        {
            Some("STRETCH") => Some(Align::Stretch),
            Some("SPACE_BETWEEN") => Some(Align::SpaceBetween),
            _ => None,
        };
        let (grid_columns, grid_rows) = if layout_mode == LayoutMode::Grid {
            (
                import_grid_tracks(nc, "gridColumns", "gridColumnsSizing"),
                import_grid_tracks(nc, "gridRows", "gridRowsSizing"),
            )
        } else {
            (Vec::new(), Vec::new())
        };
        let al = AutoLayout {
            mode: layout_mode,
            wrap: nc.field("stackWrap").and_then(KiwiValue::as_str) == Some("WRAP"),
            justify: justify_from_wire(
                nc.field("stackPrimaryAlignItems")
                    .or_else(|| nc.field("stackJustify"))
                    .and_then(KiwiValue::as_str),
            ),
            align_items: align_from_wire(
                nc.field("stackCounterAlignItems")
                    .or_else(|| nc.field("stackCounterAlign"))
                    .and_then(KiwiValue::as_str),
            ),
            align_content,
            gap: base_gap,
            counter_axis_spacing,
            padding: Padding {
                top,
                right,
                bottom,
                left,
            },
            reverse_z_index: nc
                .field("stackReverseZIndex")
                .and_then(KiwiValue::as_bool)
                .unwrap_or(false),
            strokes_included_in_layout: nc
                .field("bordersTakeSpace")
                .and_then(KiwiValue::as_bool)
                .unwrap_or(false),
            grid_columns,
            grid_rows,
        };
        (Some(al), sh, sv)
    } else {
        (None, SizingMode::Fixed, SizingMode::Fixed)
    };

    let layout_grow = nc
        .field("stackChildPrimaryGrow")
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let align_self =
        align_self_from_wire(nc.field("stackChildAlignSelf").and_then(KiwiValue::as_str));
    let layout_positioning_absolute =
        nc.field("stackPositioning").and_then(KiwiValue::as_str) == Some("ABSOLUTE");

    match parent_stack_mode {
        Some("HORIZONTAL") if layout_grow > 0.0 && layout_sizing_h == SizingMode::Fixed => {
            layout_sizing_h = SizingMode::Fill;
        }
        Some("VERTICAL") if layout_grow > 0.0 && layout_sizing_v == SizingMode::Fixed => {
            layout_sizing_v = SizingMode::Fill;
        }
        _ => {}
    }

    let min_width = nc
        .field("minSize")
        .and_then(|ms| ms.field("value"))
        .and_then(|v| v.field("x"))
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite() && *v > 0.0);
    let min_height = nc
        .field("minSize")
        .and_then(|ms| ms.field("value"))
        .and_then(|v| v.field("y"))
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite() && *v > 0.0);
    let max_width = nc
        .field("maxSize")
        .and_then(|ms| ms.field("value"))
        .and_then(|v| v.field("x"))
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite() && *v >= 0.0);
    let max_height = nc
        .field("maxSize")
        .and_then(|ms| ms.field("value"))
        .and_then(|v| v.field("y"))
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite() && *v >= 0.0);

    let grid_row_anchor = nc
        .field("gridRowAnchor")
        .and_then(guid_from_kiwi)
        .filter(|g| !is_unset_guid(*g))
        .and_then(|anchor| {
            let pg = parent_guid?;
            ctx.grid_parent_row_index.get(&pg)?.get(&anchor).copied()
        });
    let grid_col_anchor = nc
        .field("gridColumnAnchor")
        .and_then(guid_from_kiwi)
        .filter(|g| !is_unset_guid(*g))
        .and_then(|anchor| {
            let pg = parent_guid?;
            ctx.grid_parent_col_index.get(&pg)?.get(&anchor).copied()
        });
    let grid_placement = if grid_row_anchor.is_some()
        || grid_col_anchor.is_some()
        || nc.field("gridRowSpan").is_some()
        || nc.field("gridColumnSpan").is_some()
    {
        Some(GridPlacement {
            row: grid_row_anchor,
            col: grid_col_anchor,
            row_span: nc
                .field("gridRowSpan")
                .and_then(KiwiValue::as_u32)
                .unwrap_or(1),
            col_span: nc
                .field("gridColumnSpan")
                .and_then(KiwiValue::as_u32)
                .unwrap_or(1),
        })
    } else {
        None
    };

    let text =
        if matches!(kind, NodeKind::Text | NodeKind::TextPath) || nc.field("textData").is_some() {
            Some(text_data_from_nc(
                nc,
                ctx.var_guid_to_token,
                ctx.wire_to_sha256,
            ))
        } else {
            None
        };

    let vector = if kind == NodeKind::Vector
        || nc.field("vectorData").is_some()
        || nc.field("fillGeometry").is_some()
        || nc.field("strokeGeometry").is_some()
    {
        let network_blob_index = nc
            .field("vectorData")
            .and_then(|vd| vd.field("vectorNetworkBlob"))
            .and_then(KiwiValue::as_u32);
        let mut winding_rule = None;
        let mut path_commands = Vec::new();
        let mut path_winding_rules = Vec::new();
        let mut stroke_path_commands = Vec::new();
        let mut baked_stroke_paths = Vec::new();
        let mut baked_stroke_windings = Vec::new();
        let mut fill_geometry_blobs = Vec::new();
        let limit_overflow = || DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        };
        if let Some(fg) = nc.field("fillGeometry").and_then(KiwiValue::as_array) {
            let mut fg_rules: Vec<String> = Vec::new();
            let mut fg_rules_scratch = budget.try_reserve(0)?;
            for p in fg {
                let entry_rule = p.field("windingRule").and_then(KiwiValue::as_str);
                if winding_rule.is_none()
                    && let Some(r) = entry_rule
                {
                    reserve_additional(budget, retained_vector_res, r.len())?;
                    let mut owned = String::with_capacity(r.len());
                    owned.push_str(r);
                    if owned.capacity() > r.len() {
                        reserve_additional(
                            budget,
                            retained_vector_res,
                            owned.capacity() - r.len(),
                        )?;
                    }
                    winding_rule = Some(owned);
                }
                if let Some(bidx) = p.field("commandsBlob").and_then(KiwiValue::as_u32) {
                    push_budgeted_vec(&mut fill_geometry_blobs, bidx, budget, retained_vector_res)?;
                    if let Some(blob) = blobs.get(bidx as usize)
                        && let Some(cmd) =
                            decode_commands_blob_with_budget(blob, budget, retained_vector_res)?
                    {
                        let rule = entry_rule.or(winding_rule.as_deref()).unwrap_or("NONZERO");
                        push_budgeted_rule(&mut fg_rules, rule, budget, &mut fg_rules_scratch)?;
                        push_budgeted_vec(&mut path_commands, cmd, budget, retained_vector_res)?;
                    }
                }
            }
            if fg_rules.len() > 1 && fg_rules.iter().any(|r| r != &fg_rules[0]) {
                retained_vector_res.absorb(fg_rules_scratch);
                path_winding_rules = fg_rules;
            } else {
                drop(fg_rules);
                drop(fg_rules_scratch);
            }
        }
        let mut stroke_geometry_blobs = Vec::new();
        if let Some(sg) = nc.field("strokeGeometry").and_then(KiwiValue::as_array) {
            let mut sg_rules: Vec<String> = Vec::new();
            let mut sg_rules_scratch = budget.try_reserve(0)?;
            for p in sg {
                let entry_rule = p.field("windingRule").and_then(KiwiValue::as_str);
                if let Some(bidx) = p.field("commandsBlob").and_then(KiwiValue::as_u32) {
                    push_budgeted_vec(
                        &mut stroke_geometry_blobs,
                        bidx,
                        budget,
                        retained_vector_res,
                    )?;
                    if let Some(blob) = blobs.get(bidx as usize)
                        && let Some(cmd) =
                            decode_commands_blob_with_budget(blob, budget, retained_vector_res)?
                    {
                        let rule = entry_rule.or(winding_rule.as_deref()).unwrap_or("NONZERO");
                        push_budgeted_rule(&mut sg_rules, rule, budget, &mut sg_rules_scratch)?;
                        push_budgeted_vec(
                            &mut baked_stroke_paths,
                            cmd,
                            budget,
                            retained_vector_res,
                        )?;
                    }
                }
            }
            let default_winding = winding_rule.as_deref().unwrap_or("NONZERO");
            if !sg_rules.is_empty()
                && (sg_rules.iter().any(|r| r != default_winding)
                    || (sg_rules.len() > 1 && sg_rules.iter().any(|r| r != &sg_rules[0])))
            {
                retained_vector_res.absorb(sg_rules_scratch);
                baked_stroke_windings = sg_rules;
            } else {
                drop(sg_rules);
                drop(sg_rules_scratch);
            }
        }
        if path_commands.is_empty()
            && stroke_path_commands.is_empty()
            && baked_stroke_paths.is_empty()
            && fill_geometry_blobs.is_empty()
            && stroke_geometry_blobs.is_empty()
            && let Some(net_idx) = network_blob_index
            && let Some(blob) = blobs.get(net_idx as usize)
        {
            let (scale_x, scale_y) = nc
                .field("vectorData")
                .and_then(|vd| vd.field("normalizedSize"))
                .and_then(vector_from_kiwi)
                .filter(|(nx, ny)| *nx > 0.0 && *ny > 0.0 && width > 0.0 && height > 0.0)
                .map_or((1.0, 1.0), |(nx, ny)| (width / nx, height / ny));
            if let Some(net) = decode_vector_network_blob_into_reservation(
                blob,
                scale_x,
                scale_y,
                budget,
                retained_vector_res,
            )? {
                if !net.fill_regions.is_empty() {
                    let region_count = net.fill_regions.len();
                    let has_mixed_winding = region_count > 1
                        && net
                            .fill_regions
                            .iter()
                            .any(|(w, _)| w != &net.fill_regions[0].0);
                    let unpack_vecs = if has_mixed_winding { 2_usize } else { 1_usize };
                    let unpack_scratch_bytes = region_count
                        .checked_mul(unpack_vecs)
                        .and_then(|n| n.checked_mul(std::mem::size_of::<String>()))
                        .ok_or_else(limit_overflow)?;
                    let unpack_scratch_res = budget.try_reserve(unpack_scratch_bytes)?;
                    path_commands = Vec::with_capacity(region_count);
                    if has_mixed_winding {
                        path_winding_rules = Vec::with_capacity(region_count);
                    }
                    let unpack_cap_slots = path_commands.capacity() + path_winding_rules.capacity();
                    let covered_slots = region_count.saturating_mul(2);
                    if unpack_cap_slots > covered_slots {
                        let extra = (unpack_cap_slots - covered_slots)
                            .checked_mul(std::mem::size_of::<String>())
                            .ok_or_else(limit_overflow)?;
                        reserve_additional(budget, retained_vector_res, extra)?;
                    }
                    for (w, p) in net.fill_regions {
                        path_commands.push(p);
                        if has_mixed_winding {
                            if winding_rule.is_none() {
                                reserve_additional(budget, retained_vector_res, w.len())?;
                                let mut cloned = String::with_capacity(w.len());
                                cloned.push_str(&w);
                                if cloned.capacity() > w.len() {
                                    reserve_additional(
                                        budget,
                                        retained_vector_res,
                                        cloned.capacity() - w.len(),
                                    )?;
                                }
                                winding_rule = Some(cloned);
                            }
                            path_winding_rules.push(w);
                        } else if winding_rule.is_none() {
                            winding_rule = Some(w);
                        }
                    }
                    drop(unpack_scratch_res);
                    if stroke_geometry_blobs.is_empty() && !net.stroke_paths.is_empty() {
                        stroke_path_commands = net.stroke_paths;
                    }
                } else {
                    path_commands = net.stroke_paths;
                }
            }
        }
        Some(VectorData {
            winding_rule,
            path_commands,
            path_winding_rules,
            stroke_path_commands,
            baked_stroke_paths,
            baked_stroke_windings,
            network_blob_index,
            fill_geometry_blobs,
            stroke_geometry_blobs,
        })
    } else {
        None
    };

    let boolean_op = if kind == NodeKind::BooleanOperation {
        Some(
            match nc.field("booleanOperation").and_then(KiwiValue::as_str) {
                Some("SUBTRACT") => BooleanOp::Subtract,
                Some("INTERSECT") => BooleanOp::Intersect,
                Some("XOR" | "EXCLUDE") => BooleanOp::Exclude,
                _ => BooleanOp::Union,
            },
        )
    } else {
        None
    };

    let ellipse_arc = nc.field("arcData").map(|ad| EllipseArc {
        start_angle: ad
            .field("startingAngle")
            .and_then(KiwiValue::as_f32)
            .unwrap_or(0.0),
        end_angle: ad
            .field("endingAngle")
            .and_then(KiwiValue::as_f32)
            .unwrap_or(std::f32::consts::TAU),
        inner_radius: ad
            .field("innerRadius")
            .and_then(KiwiValue::as_f32)
            .unwrap_or(0.0),
    });

    let polygon_sides = if matches!(kind, NodeKind::Polygon | NodeKind::Star) {
        nc.field("count").and_then(KiwiValue::as_u32)
    } else {
        None
    };
    let star_inner_radius = if kind == NodeKind::Star {
        nc.field("starInnerScale")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
    } else {
        None
    };

    let is_mask = nc
        .field("mask")
        .and_then(KiwiValue::as_bool)
        .unwrap_or(false);
    let mask_kind = if is_mask {
        Some(match nc.field("maskType").and_then(KiwiValue::as_str) {
            Some("OUTLINE") => MaskKind::Vector,
            Some("LUMINANCE") => MaskKind::Luminance,
            _ => MaskKind::Alpha,
        })
    } else {
        None
    };

    let clips_content =
        nc.field("frameMaskDisabled").and_then(KiwiValue::as_bool) == Some(false) && !resize_to_fit;

    let component_id = nc
        .field("symbolData")
        .and_then(|sd| sd.field("symbolID"))
        .and_then(guid_from_kiwi)
        .filter(|g| !is_unset_guid(*g))
        .map(|g| {
            ctx.guid_to_node_id
                .get(&g)
                .cloned()
                .unwrap_or_else(|| NodeId::new(g.to_string()))
        });

    let component_props = component_prop_defs_from_nc(nc);

    let mut instance_overrides = Vec::new();
    if let Some(ov_json) = read_akort_plugin(&plugins, AKORT_OVERRIDES_KEY)
        && let Ok(mut parsed) = serde_json::from_str::<Vec<InstanceOverride>>(ov_json)
    {
        for ov in &mut parsed {
            match &mut ov.value {
                OverrideValue::ImageAsset(h) => {
                    *h = resolve_imported_image_hash(h, ctx.wire_to_sha256);
                }
                OverrideValue::Fills(paints) => {
                    for paint in paints {
                        match &mut paint.kind {
                            PaintKind::Image { asset_hash, .. } => {
                                *asset_hash =
                                    resolve_imported_image_hash(asset_hash, ctx.wire_to_sha256);
                            }
                            PaintKind::Video {
                                poster_hash: Some(poster),
                                ..
                            } => {
                                *poster = resolve_imported_image_hash(poster, ctx.wire_to_sha256);
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        instance_overrides = parsed;
    } else if let Some(sym_ovs) = nc
        .field("symbolData")
        .and_then(|sd| sd.field("symbolOverrides"))
        .and_then(KiwiValue::as_array)
    {
        for ov in sym_ovs {
            let target_path = ov
                .field("guidPath")
                .and_then(|gp| gp.field("guids"))
                .and_then(KiwiValue::as_array)
                .map(|gs| {
                    gs.iter()
                        .filter_map(guid_from_kiwi)
                        .map(|g| {
                            ctx.guid_to_node_id
                                .get(&g)
                                .map_or_else(|| g.to_string(), |nid| nid.as_str().to_owned())
                        })
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .unwrap_or_default();
            if let Some(chars) = ov
                .field("textData")
                .and_then(|td| td.field("characters"))
                .and_then(KiwiValue::as_str)
            {
                instance_overrides.push(InstanceOverride {
                    target_path: target_path.clone(),
                    value: OverrideValue::Text(chars.to_owned()),
                });
            }
            if let Some(vis) = ov.field("visible").and_then(KiwiValue::as_bool) {
                instance_overrides.push(InstanceOverride {
                    target_path: target_path.clone(),
                    value: OverrideValue::Visible(vis),
                });
            }
            if let Some(fp) = ov.field("fillPaints").and_then(KiwiValue::as_array) {
                let paints = fp
                    .iter()
                    .map(|p| paint_from_kiwi(p, ctx.var_guid_to_token, ctx.wire_to_sha256))
                    .collect();
                instance_overrides.push(InstanceOverride {
                    target_path: target_path.clone(),
                    value: OverrideValue::Fills(paints),
                });
            }
        }
    }

    let mut variable_bindings = VariableBindings::default();
    for map_key in ["variableConsumptionMap", "parameterConsumptionMap"] {
        if let Some(entries) = nc
            .field(map_key)
            .and_then(|m| m.field("entries"))
            .and_then(KiwiValue::as_array)
        {
            for entry in entries {
                let Some(vf) = entry.field("variableField").and_then(KiwiValue::as_str) else {
                    continue;
                };
                if let Some(vd) = entry.field("variableData")
                    && let Some(vg) = extract_alias_guid(vd)
                {
                    let tok = ctx
                        .var_guid_to_token
                        .get(&vg)
                        .cloned()
                        .unwrap_or_else(|| vg.to_string());
                    variable_bindings
                        .fields
                        .insert(variable_field_to_ir(vf), tok);
                }
            }
        }
    }

    let mut pinned_modes = BTreeMap::new();
    if let Some(entries) = nc
        .field("variableModeBySetMap")
        .and_then(|m| m.field("entries"))
        .and_then(KiwiValue::as_array)
    {
        for entry in entries {
            let Some(cg) = entry
                .field("variableSetID")
                .and_then(|vs| vs.field("guid"))
                .and_then(guid_from_kiwi)
            else {
                continue;
            };
            let Some(mg) = entry.field("variableModeID").and_then(guid_from_kiwi) else {
                continue;
            };
            let col_key = ctx
                .col_guid_to_name
                .get(&cg)
                .cloned()
                .unwrap_or_else(|| cg.to_string());
            let mode_val = ctx
                .mode_guid_to_id
                .get(&(cg, mg))
                .cloned()
                .unwrap_or_else(|| mg.to_string());
            pinned_modes.insert(col_key, mode_val);
        }
    }

    let mut style_refs = BTreeMap::new();
    let style_pairs = [
        ("fill", "styleIdForFill", "inheritFillStyleID"),
        (
            "stroke",
            "styleIdForStrokeFill",
            "inheritFillStyleIDForStroke",
        ),
        ("text", "styleIdForText", "inheritTextStyleID"),
        ("effect", "styleIdForEffect", "inheritEffectStyleID"),
        ("grid", "styleIdForGrid", "inheritGridStyleID"),
    ];
    for (slot, modern_field, legacy_field) in style_pairs {
        let sguid = nc
            .field(modern_field)
            .and_then(|s| s.field("guid"))
            .and_then(guid_from_kiwi)
            .or_else(|| nc.field(legacy_field).and_then(guid_from_kiwi))
            .filter(|g| !is_unset_guid(*g));
        if let Some(sg) = sguid {
            let sname = ctx
                .style_guid_to_name
                .get(&sg)
                .cloned()
                .unwrap_or_else(|| sg.to_string());
            style_refs.insert(slot.to_owned(), sname);
        }
    }

    let icon_name = read_akort_plugin(&plugins, AKORT_ICON_NAME_KEY).map(str::to_owned);
    let image_asset = read_akort_plugin(&plugins, AKORT_IMAGE_ASSET_KEY)
        .map(|h| resolve_imported_image_hash(h, ctx.wire_to_sha256))
        .or_else(|| {
            if kind == NodeKind::Image {
                fills.iter().find_map(|f| match &f.kind {
                    PaintKind::Image { asset_hash, .. } if !asset_hash.is_empty() => {
                        Some(asset_hash.clone())
                    }
                    _ => None,
                })
            } else {
                None
            }
        });
    let slot_name = read_akort_plugin(&plugins, AKORT_SLOT_NAME_KEY).map(str::to_owned);

    Ok(NodeRecord {
        id: node_id,
        source_id,
        wire_guid: Some(guid),
        parent,
        order_key,
        children,
        kind,
        is_artboard,
        name: nc
            .field("name")
            .and_then(KiwiValue::as_str)
            .unwrap_or("")
            .to_owned(),
        visible: nc
            .field("visible")
            .and_then(KiwiValue::as_bool)
            .unwrap_or(true),
        locked: nc
            .field("locked")
            .and_then(KiwiValue::as_bool)
            .unwrap_or(false),
        opacity: nc
            .field("opacity")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(1.0),
        blend_mode: nc
            .field("blendMode")
            .and_then(KiwiValue::as_str)
            .map_or(BlendMode::PassThrough, blend_mode_from_wire),
        clips_content,
        is_mask,
        mask_kind,
        transform,
        width,
        height,
        rotation,
        flip_x,
        flip_y,
        constraints: Constraints {
            horizontal: constraint_from_wire(
                nc.field("horizontalConstraint").and_then(KiwiValue::as_str),
            ),
            vertical: constraint_from_wire(
                nc.field("verticalConstraint").and_then(KiwiValue::as_str),
            ),
        },
        corner_radii,
        corner_smoothing,
        fills,
        strokes,
        stroke_weights,
        effects,
        auto_layout,
        layout_sizing_h,
        layout_sizing_v,
        layout_grow,
        align_self,
        layout_positioning_absolute,
        min_width,
        max_width,
        min_height,
        max_height,
        grid_placement,
        text,
        vector,
        boolean_op,
        ellipse_arc,
        polygon_sides,
        star_inner_radius,
        icon_name,
        image_asset,
        component_id,
        component_props,
        instance_overrides,
        slot_name,
        variable_bindings,
        pinned_modes,
        style_refs,
    })
}

pub fn import_fig(fig_bytes: &[u8]) -> DesignResult<(AkDesignDocument, AssetStore)> {
    let budget = RequestMemoryBudget::default();
    import_fig_with_budget(fig_bytes, &budget)
}

pub fn import_fig_with_budget(
    fig_bytes: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<(AkDesignDocument, AssetStore)> {
    if fig_bytes.len() > MAX_FIG_INPUT_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: fig_bytes.len() as u64,
            max: MAX_FIG_INPUT_BYTES as u64,
        });
    }

    let mut assets = AssetStore::new();
    let mut asset_wire_to_sha256: BTreeMap<String, String> = BTreeMap::new();
    let mut preserved_videos: BTreeMap<String, String> = BTreeMap::new();
    let mut meta_file_name: Option<String> = None;

    let (container, mut container_reservation, media_reservation) = if is_zip_archive(fig_bytes) {
        let (mut entries, mut zip_reservation) = read_zip_archive_with_budget(fig_bytes, budget)?;
        let canvas_name = find_canvas_entry_name(&entries).ok_or_else(|| {
            DesignError::Codec("no canvas entry found in .fig ZIP archive".to_owned())
        })?;
        let canvas_owned = entries.remove(&canvas_name).ok_or_else(|| {
            DesignError::Codec("no canvas entry found in .fig ZIP archive".to_owned())
        })?;
        let mut video_b64_reservation = budget.try_reserve(0)?;
        for (name, data) in entries {
            if name == "meta.json" {
                if let Ok(meta_json) = serde_json::from_slice::<serde_json::Value>(&data) {
                    meta_file_name = meta_json
                        .get("file_name")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned);
                }
            } else if let Some(hash_key) = name.strip_prefix("images/")
                && !hash_key.is_empty()
            {
                let wire_key = hash_key.to_ascii_lowercase();
                let canonical_sha = sha256_hex(&data);
                let snapshot = AssetSnapshot {
                    sha256: canonical_sha.clone(),
                    ext: detect_image_ext(&data).to_owned(),
                    width: None,
                    height: None,
                    byte_len: data.len(),
                };
                asset_wire_to_sha256.insert(wire_key, canonical_sha.clone());
                assets.insert(canonical_sha, data, snapshot);
            } else if name.starts_with("videos/") && name.len() > "videos/".len() {
                let est_b64 = data.len().div_ceil(3).saturating_mul(4);
                reserve_additional(budget, &mut video_b64_reservation, est_b64)?;
                preserved_videos.insert(name, BASE64_STANDARD.encode(&data));
            }
        }
        let kept_media_bytes: usize = assets
            .blobs
            .values()
            .map(Vec::len)
            .fold(0_usize, usize::saturating_add)
            .saturating_add(
                preserved_videos
                    .values()
                    .map(String::len)
                    .fold(0_usize, usize::saturating_add),
            );
        drop(video_b64_reservation);
        zip_reservation.resize(canvas_owned.len().saturating_add(kept_media_bytes))?;
        let (container, container_res) = decode_fig_container_with_budget(&canvas_owned, budget)?;
        drop(canvas_owned);
        zip_reservation.resize(kept_media_bytes)?;
        (container, container_res, zip_reservation)
    } else if FigContainerKind::from_magic(fig_bytes).is_some() {
        let (container, container_res) = decode_fig_container_with_budget(fig_bytes, budget)?;
        let empty_res = budget.try_reserve(0)?;
        (container, container_res, empty_res)
    } else {
        return Err(DesignError::Codec(
            "input is neither a ZIP .fig archive nor a fig-kiwi container".to_owned(),
        ));
    };

    let FigContainer {
        version: container_version,
        schema_deflated,
        schema_raw,
        data_raw,
        extra_chunks,
        ..
    } = container;
    drop(schema_deflated);
    drop(extra_chunks);
    container_reservation.resize(schema_raw.len().saturating_add(data_raw.len()))?;

    let (schema, schema_reservation) = decode_binary_schema_with_budget(&schema_raw, budget)?;
    let (message, _message_reservation) =
        decode_message_with_budget(&schema, "Message", &data_raw, budget)?;
    drop(schema);
    drop(schema_reservation);
    drop(data_raw);
    container_reservation.resize(schema_raw.len())?;

    let mut preserved = PreservedFigData {
        schema_blob: schema_raw,
        container_version,
        preserved_videos,
        asset_wire_to_sha256,
        ..Default::default()
    };
    let mut preserved_reservation = budget.try_reserve(0)?;

    let mut raw_blobs: Vec<&[u8]> = Vec::new();
    if let Some(blobs_arr) = message.field("blobs").and_then(KiwiValue::as_array) {
        if blobs_arr.len() > MAX_NODE_CHANGES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_NODE_CHANGES",
                actual: blobs_arr.len() as u64,
                max: MAX_NODE_CHANGES as u64,
            });
        }
        for (idx, blob_val) in blobs_arr.iter().enumerate() {
            let bytes = blob_val
                .field("bytes")
                .and_then(KiwiValue::as_bytes)
                .unwrap_or(&[]);
            let u32_idx = u32::try_from(idx)
                .map_err(|_| DesignError::Codec("blob index exceeds u32::MAX".to_owned()))?;
            let est_b64 = bytes.len().div_ceil(3).saturating_mul(4).saturating_add(64);
            reserve_additional(budget, &mut preserved_reservation, est_b64)?;
            preserved.blobs.insert(
                u32_idx,
                RawBlobRef {
                    index: u32_idx,
                    sha256: sha256_hex(bytes),
                    bytes_b64: BASE64_STANDARD.encode(bytes),
                },
            );
            raw_blobs.push(bytes);
        }
    }

    let node_changes = message
        .field("nodeChanges")
        .and_then(KiwiValue::as_array)
        .ok_or_else(|| DesignError::Codec("Kiwi Message missing `nodeChanges` array".to_owned()))?;
    if node_changes.len() > MAX_NODE_CHANGES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_NODE_CHANGES",
            actual: node_changes.len() as u64,
            max: MAX_NODE_CHANGES as u64,
        });
    }

    // Capture every wire NodeChange (including REMOVED, duplicate GUIDs & unrecognized internal-canvas records).
    for nc in node_changes {
        if let Some(guid) = nc.field("guid").and_then(guid_from_kiwi) {
            let pre_est = estimate_kiwi_json_bytes(nc);
            reserve_additional(budget, &mut preserved_reservation, pre_est)?;
            let raw_json = kiwi_to_json(nc);
            let actual = estimate_json_bytes(&raw_json);
            if actual > pre_est {
                reserve_additional(budget, &mut preserved_reservation, actual - pre_est)?;
            }
            push_raw_node_change(&mut preserved.raw_node_changes, guid, raw_json);
        }
    }

    let mut last_idx_by_guid: BTreeMap<WireGuid, usize> = BTreeMap::new();
    for (idx, nc) in node_changes.iter().enumerate() {
        if let Some(guid) = nc.field("guid").and_then(guid_from_kiwi) {
            last_idx_by_guid.insert(guid, idx);
        }
    }
    let active_ncs: Vec<&KiwiValue> = node_changes
        .iter()
        .enumerate()
        .filter(|(idx, nc)| {
            nc.field("phase").and_then(KiwiValue::as_str) != Some("REMOVED")
                && nc
                    .field("guid")
                    .and_then(guid_from_kiwi)
                    .is_none_or(|g| last_idx_by_guid.get(&g) == Some(idx))
        })
        .map(|(_, nc)| nc)
        .collect();

    let mut doc = AkDesignDocument {
        name: meta_file_name.unwrap_or_else(|| "Untitled".to_owned()),
        version: 1,
        ..Default::default()
    };

    let mut col_guid_to_name: BTreeMap<WireGuid, String> = BTreeMap::new();
    let mut mode_guid_to_id: BTreeMap<(WireGuid, WireGuid), String> = BTreeMap::new();
    let mut var_guid_to_pair: BTreeMap<WireGuid, (String, String)> = BTreeMap::new();
    let mut var_guid_to_token: BTreeMap<WireGuid, String> = BTreeMap::new();
    let mut style_guid_to_name: BTreeMap<WireGuid, String> = BTreeMap::new();
    let mut internal_canvas_guids: BTreeSet<WireGuid> = BTreeSet::new();

    // Pass 1: document metadata, variable collections, variable index, and internal canvases.
    for &nc in &active_ncs {
        let Some(guid) = nc.field("guid").and_then(guid_from_kiwi) else {
            continue;
        };
        let ntype = nc.field("type").and_then(KiwiValue::as_str).unwrap_or("");
        match ntype {
            "DOCUMENT" => {
                if let Some(name) = nc.field("name").and_then(KiwiValue::as_str)
                    && !name.is_empty()
                    && name != "Document"
                {
                    doc.name = name.to_owned();
                }
                let profile = match nc.field("documentColorProfile").and_then(KiwiValue::as_str) {
                    Some("DISPLAY_P3") => DocumentColorProfile::DisplayP3,
                    _ => DocumentColorProfile::Srgb,
                };
                doc.color_profile = profile;
                preserved.color_profile = profile;
                preserved.resource_guids.insert("document".to_owned(), guid);
                capture_preserved_fields(
                    nc,
                    guid,
                    &mut preserved,
                    budget,
                    &mut preserved_reservation,
                )?;
            }
            "CANVAS" if nc.field("internalOnly").and_then(KiwiValue::as_bool) == Some(true) => {
                internal_canvas_guids.insert(guid);
                preserved
                    .resource_guids
                    .insert("internal_canvas".to_owned(), guid);
                capture_preserved_fields(
                    nc,
                    guid,
                    &mut preserved,
                    budget,
                    &mut preserved_reservation,
                )?;
            }
            "VARIABLE_SET" => {
                let name = nc
                    .field("name")
                    .and_then(KiwiValue::as_str)
                    .unwrap_or("Variables")
                    .to_owned();
                let mut raw_modes: Vec<(usize, String, WireGuid, String)> = Vec::new();
                if let Some(modes_arr) = nc.field("variableSetModes").and_then(KiwiValue::as_array)
                {
                    for (idx, m) in modes_arr.iter().enumerate() {
                        let Some(mid) = m.field("id").and_then(guid_from_kiwi) else {
                            continue;
                        };
                        let mname = m
                            .field("name")
                            .and_then(KiwiValue::as_str)
                            .unwrap_or("Mode")
                            .to_owned();
                        let sort_pos = m
                            .field("sortPosition")
                            .and_then(KiwiValue::as_str)
                            .unwrap_or("")
                            .to_owned();
                        raw_modes.push((idx, sort_pos, mid, mname));
                    }
                }
                raw_modes.sort_by(|a, b| {
                    let a_empty = a.1.is_empty();
                    let b_empty = b.1.is_empty();
                    a_empty
                        .cmp(&b_empty)
                        .then_with(|| a.1.cmp(&b.1))
                        .then_with(|| a.0.cmp(&b.0))
                });
                let mut modes = Vec::with_capacity(raw_modes.len());
                let mut mode_ids = Vec::with_capacity(raw_modes.len());
                for (_, _, mid, mname) in raw_modes {
                    let id_str = mname.clone();
                    mode_guid_to_id.insert((guid, mid), id_str.clone());
                    preserved
                        .resource_guids
                        .insert(format!("mode:{name}:{id_str}"), mid);
                    mode_ids.push(id_str.clone());
                    modes.push(VariableMode {
                        id: id_str,
                        name: mname,
                    });
                }
                let default_mode = modes
                    .first()
                    .map(|m| m.id.clone())
                    .unwrap_or_else(|| "default".to_owned());
                preserved.mode_order.insert(name.clone(), mode_ids);
                preserved
                    .resource_guids
                    .insert(format!("collection:{name}"), guid);
                col_guid_to_name.insert(guid, name.clone());
                doc.collections.insert(
                    name.clone(),
                    VariableCollection {
                        name,
                        default_mode,
                        modes,
                        variables: BTreeMap::new(),
                    },
                );
                capture_preserved_fields(
                    nc,
                    guid,
                    &mut preserved,
                    budget,
                    &mut preserved_reservation,
                )?;
            }
            _ => {}
        }
    }

    // Pass 2: index VARIABLE GUIDs so aliases resolve regardless of declaration order.
    for &nc in &active_ncs {
        if nc.field("type").and_then(KiwiValue::as_str) != Some("VARIABLE") {
            continue;
        }
        let Some(guid) = nc.field("guid").and_then(guid_from_kiwi) else {
            continue;
        };
        let col_guid = nc
            .field("variableSetID")
            .and_then(|vs| vs.field("guid"))
            .and_then(guid_from_kiwi)
            .or_else(|| {
                nc.field("parentIndex")
                    .and_then(|pi| pi.field("guid"))
                    .and_then(guid_from_kiwi)
            });
        let Some(col_name) = col_guid.and_then(|cg| col_guid_to_name.get(&cg)).cloned() else {
            continue;
        };
        let name = nc
            .field("name")
            .and_then(KiwiValue::as_str)
            .unwrap_or("variable")
            .to_owned();
        let token = format!("{col_name}/{name}");
        preserved
            .resource_guids
            .insert(format!("variable:{col_name}:{name}"), guid);
        var_guid_to_pair.insert(guid, (col_name, name));
        var_guid_to_token.insert(guid, token);
    }

    // Pass 3: materialize VARIABLE values and shared styles.
    for &nc in &active_ncs {
        let Some(guid) = nc.field("guid").and_then(guid_from_kiwi) else {
            continue;
        };
        let ntype = nc.field("type").and_then(KiwiValue::as_str).unwrap_or("");
        if ntype == "VARIABLE" {
            let Some((col_name, var_name)) = var_guid_to_pair.get(&guid).cloned() else {
                continue;
            };
            let col_guid = nc
                .field("variableSetID")
                .and_then(|vs| vs.field("guid"))
                .and_then(guid_from_kiwi)
                .or_else(|| {
                    nc.field("parentIndex")
                        .and_then(|pi| pi.field("guid"))
                        .and_then(guid_from_kiwi)
                });
            let var_type = match nc.field("variableResolvedType").and_then(KiwiValue::as_str) {
                Some("FLOAT") => VariableType::Float,
                Some("STRING") => VariableType::String,
                Some("BOOLEAN") => VariableType::Boolean,
                _ => VariableType::Color,
            };
            let mut values_by_mode = BTreeMap::new();
            if let Some(entries) = nc
                .field("variableDataValues")
                .and_then(|v| v.field("entries"))
                .and_then(KiwiValue::as_array)
            {
                for entry in entries {
                    let Some(mode_guid) = entry.field("modeID").and_then(guid_from_kiwi) else {
                        continue;
                    };
                    let mode_key = col_guid
                        .and_then(|cg| mode_guid_to_id.get(&(cg, mode_guid)).cloned())
                        .unwrap_or_else(|| mode_guid.to_string());
                    if let Some(vd) = entry.field("variableData")
                        && let Some(val) = import_variable_value(vd, &var_guid_to_pair)
                    {
                        values_by_mode.insert(mode_key, val);
                    }
                }
            }
            let description = nc
                .field("description")
                .and_then(KiwiValue::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Some(col) = doc.collections.get_mut(&col_name) {
                col.variables.insert(
                    var_name.clone(),
                    VariableDef {
                        name: var_name,
                        var_type,
                        values_by_mode,
                        description,
                    },
                );
            }
            capture_preserved_fields(nc, guid, &mut preserved, budget, &mut preserved_reservation)?;
            continue;
        }
        if let Some(st) = nc.field("styleType").and_then(KiwiValue::as_str)
            && matches!(st, "FILL" | "TEXT" | "EFFECT" | "GRID")
        {
            let name = nc
                .field("name")
                .and_then(KiwiValue::as_str)
                .unwrap_or("Style")
                .to_owned();
            let kind = match st {
                "TEXT" => SharedStyleKind::Text,
                "EFFECT" => SharedStyleKind::Effect,
                "GRID" => SharedStyleKind::Grid,
                _ => SharedStyleKind::Paint,
            };
            let paints = if kind == SharedStyleKind::Text {
                Vec::new()
            } else {
                nc.field("fillPaints")
                    .and_then(KiwiValue::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|p| {
                                paint_from_kiwi(
                                    p,
                                    &var_guid_to_token,
                                    &preserved.asset_wire_to_sha256,
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let text_style = if kind == SharedStyleKind::Text {
                Some(text_style_from_nc(
                    nc,
                    &TextStyle::default(),
                    &var_guid_to_token,
                    &preserved.asset_wire_to_sha256,
                ))
            } else {
                None
            };
            let effects = nc
                .field("effects")
                .and_then(KiwiValue::as_array)
                .map(|arr| arr.iter().map(effect_from_kiwi).collect())
                .unwrap_or_default();
            preserved
                .resource_guids
                .insert(format!("style:{name}"), guid);
            style_guid_to_name.insert(guid, name.clone());
            doc.styles.insert(
                name.clone(),
                SharedStyle {
                    name,
                    kind,
                    paints,
                    text_style,
                    effects,
                },
            );
            capture_preserved_fields(nc, guid, &mut preserved, budget, &mut preserved_reservation)?;
        }
    }

    // Pass 4: assign NodeIds for canvases and scene nodes, and index parent->children ordering.
    let mut guid_to_node_id: BTreeMap<WireGuid, NodeId> = BTreeMap::new();
    let mut guid_to_source_id: BTreeMap<WireGuid, Option<SourceId>> = BTreeMap::new();
    let mut guid_to_nc: BTreeMap<WireGuid, &KiwiValue> = BTreeMap::new();
    let mut used_node_ids: BTreeSet<NodeId> = BTreeSet::new();
    let mut used_source_ids: BTreeSet<SourceId> = BTreeSet::new();
    let mut canvas_entries: Vec<(String, WireGuid, NodeId)> = Vec::new();
    let mut children_by_parent: BTreeMap<WireGuid, Vec<(String, WireGuid)>> = BTreeMap::new();

    for &nc in &active_ncs {
        let Some(guid) = nc.field("guid").and_then(guid_from_kiwi) else {
            continue;
        };
        let ntype = nc.field("type").and_then(KiwiValue::as_str).unwrap_or("");
        if matches!(ntype, "DOCUMENT" | "VARIABLE_SET" | "VARIABLE")
            || internal_canvas_guids.contains(&guid)
            || style_guid_to_name.contains_key(&guid)
        {
            continue;
        }
        if let Some(parent_guid) = nc
            .field("parentIndex")
            .and_then(|pi| pi.field("guid"))
            .and_then(guid_from_kiwi)
            && internal_canvas_guids.contains(&parent_guid)
        {
            continue;
        }

        let plugins = plugin_data_from_nc(nc);
        let semantic_id =
            read_akort_plugin(&plugins, AKORT_SEMANTIC_ID_KEY).and_then(|s| SourceId::new(s).ok());
        let (node_id, resolved_source_id) = match semantic_id {
            Some(sid) => {
                let candidate_id = NodeId::from(sid.clone());
                if !used_source_ids.contains(&sid) && !used_node_ids.contains(&candidate_id) {
                    used_source_ids.insert(sid.clone());
                    used_node_ids.insert(candidate_id.clone());
                    (candidate_id, Some(sid))
                } else {
                    let disambiguated_sid =
                        disambiguate_source_id(&sid, guid, &used_source_ids, &used_node_ids);
                    let fallback_id = NodeId::from(disambiguated_sid.clone());
                    used_source_ids.insert(disambiguated_sid.clone());
                    used_node_ids.insert(fallback_id.clone());
                    (fallback_id, Some(disambiguated_sid))
                }
            }
            None => {
                let fallback = NodeId::new(guid.to_string());
                used_node_ids.insert(fallback.clone());
                (fallback, None)
            }
        };

        guid_to_node_id.insert(guid, node_id.clone());
        guid_to_source_id.insert(guid, resolved_source_id);
        guid_to_nc.insert(guid, nc);
        preserved.source_to_wire.insert(node_id.clone(), guid);

        let order_key = nc
            .field("parentIndex")
            .and_then(|pi| pi.field("position"))
            .and_then(KiwiValue::as_str)
            .unwrap_or("")
            .to_owned();

        if ntype == "CANVAS" {
            canvas_entries.push((order_key, guid, node_id));
            capture_preserved_fields(nc, guid, &mut preserved, budget, &mut preserved_reservation)?;
        } else if let Some(parent_guid) = nc
            .field("parentIndex")
            .and_then(|pi| pi.field("guid"))
            .and_then(guid_from_kiwi)
        {
            children_by_parent
                .entry(parent_guid)
                .or_default()
                .push((order_key, guid));
        }
    }

    canvas_entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for kids in children_by_parent.values_mut() {
        kids.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    }

    let canvas_guid_set: BTreeSet<WireGuid> = canvas_entries.iter().map(|(_, g, _)| *g).collect();

    for (_, canvas_guid, canvas_id) in &canvas_entries {
        let Some(&nc) = guid_to_nc.get(canvas_guid) else {
            continue;
        };
        let name = nc
            .field("name")
            .and_then(KiwiValue::as_str)
            .unwrap_or("Page")
            .to_owned();
        let bg_enabled = nc
            .field("backgroundEnabled")
            .and_then(KiwiValue::as_bool)
            .unwrap_or(true);
        let background = if bg_enabled {
            nc.field("backgroundColor").and_then(color_from_kiwi)
        } else {
            None
        };
        let root_children = children_by_parent
            .get(canvas_guid)
            .map(|kids| {
                kids.iter()
                    .filter_map(|(_, cg)| guid_to_node_id.get(cg).cloned())
                    .collect()
            })
            .unwrap_or_default();
        doc.pages.push(PageMeta {
            id: canvas_id.clone(),
            name,
            background,
            root_children,
        });
    }

    // Pre-index grid tracks once per grid parent so anchored children do O(log n) lookups.
    let mut grid_parent_row_index: BTreeMap<WireGuid, BTreeMap<WireGuid, u32>> = BTreeMap::new();
    let mut grid_parent_col_index: BTreeMap<WireGuid, BTreeMap<WireGuid, u32>> = BTreeMap::new();
    for (&g, &nc) in &guid_to_nc {
        if nc.field("stackMode").and_then(KiwiValue::as_str) == Some("GRID")
            || nc.field("gridRows").is_some()
            || nc.field("gridColumns").is_some()
        {
            let rows = extract_grid_track_guids(nc, "gridRows");
            if !rows.is_empty() {
                grid_parent_row_index.insert(
                    g,
                    rows.into_iter()
                        .enumerate()
                        .map(|(i, tg)| (tg, (i + 1) as u32))
                        .collect(),
                );
            }
            let cols = extract_grid_track_guids(nc, "gridColumns");
            if !cols.is_empty() {
                grid_parent_col_index.insert(
                    g,
                    cols.into_iter()
                        .enumerate()
                        .map(|(i, tg)| (tg, (i + 1) as u32))
                        .collect(),
                );
            }
        }
    }

    // Pass 5: build NodeRecords for all non-canvas scene nodes.
    let proj_ctx = NodeProjectionCtx {
        guid_to_node_id: &guid_to_node_id,
        col_guid_to_name: &col_guid_to_name,
        mode_guid_to_id: &mode_guid_to_id,
        var_guid_to_token: &var_guid_to_token,
        style_guid_to_name: &style_guid_to_name,
        wire_to_sha256: &preserved.asset_wire_to_sha256,
        grid_parent_row_index: &grid_parent_row_index,
        grid_parent_col_index: &grid_parent_col_index,
    };
    let blob_lookup = BlobBytesLookup::Raw(&raw_blobs);
    let mut pending_preserved_captures: Vec<(WireGuid, &KiwiValue)> = Vec::new();
    for (&guid, &nc) in &guid_to_nc {
        if canvas_guid_set.contains(&guid) {
            continue;
        }
        let Some(node_id) = guid_to_node_id.get(&guid).cloned() else {
            continue;
        };
        let parent_guid = nc
            .field("parentIndex")
            .and_then(|pi| pi.field("guid"))
            .and_then(guid_from_kiwi);
        let parent = parent_guid.and_then(|pg| guid_to_node_id.get(&pg).cloned());
        let order_key = nc
            .field("parentIndex")
            .and_then(|pi| pi.field("position"))
            .and_then(KiwiValue::as_str)
            .unwrap_or("")
            .to_owned();
        let children = children_by_parent
            .get(&guid)
            .map(|kids| {
                kids.iter()
                    .filter_map(|(_, cg)| guid_to_node_id.get(cg).cloned())
                    .collect()
            })
            .unwrap_or_default();
        let parent_nc = parent_guid.and_then(|pg| guid_to_nc.get(&pg).copied());
        let parent_stack_mode = parent_nc
            .and_then(|pnc| pnc.field("stackMode"))
            .and_then(KiwiValue::as_str);
        let parent_is_canvas_or_section = parent_guid.is_some_and(|pg| {
            canvas_guid_set.contains(&pg)
                || parent_nc
                    .and_then(|pnc| pnc.field("type"))
                    .and_then(KiwiValue::as_str)
                    == Some("SECTION")
        });

        let mut record = project_node_record_from_nc(
            nc,
            guid,
            node_id.clone(),
            parent,
            parent_guid,
            parent_stack_mode,
            parent_is_canvas_or_section,
            order_key,
            children,
            &proj_ctx,
            blob_lookup,
            budget,
            &mut preserved_reservation,
        )?;
        if let Some(resolved_sid) = guid_to_source_id.get(&guid) {
            record.source_id = resolved_sid.clone();
        }
        doc.nodes.insert(node_id, record);
        pending_preserved_captures.push((guid, nc));
    }
    for (guid, nc) in pending_preserved_captures {
        capture_preserved_fields(nc, guid, &mut preserved, budget, &mut preserved_reservation)?;
    }

    populate_baseline_digests(&mut preserved, &doc);
    doc.preserved = Some(SharedPreservedFigData::with_budget_guard(
        preserved,
        ReservationHandle::from_reservation(preserved_reservation),
    ));
    assets.attach_reservation(media_reservation);
    Ok((doc, assets))
}

struct GuidAllocator {
    used: BTreeSet<WireGuid>,
}

impl GuidAllocator {
    fn new() -> Self {
        Self {
            used: BTreeSet::new(),
        }
    }

    fn reserve(&mut self, guid: WireGuid) {
        self.used.insert(guid);
    }

    fn alloc_deterministic(&mut self, key: &str, session_id: u32) -> WireGuid {
        let digest = Sha256::digest(key.as_bytes());
        let mut local_id =
            u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]) & 0x7fff_ffff;
        if local_id == 0 {
            local_id = 1;
        }
        loop {
            let candidate = WireGuid::new(session_id, local_id);
            if self.used.insert(candidate) {
                return candidate;
            }
            local_id = local_id.wrapping_add(1);
            if local_id == 0 || local_id == u32::MAX {
                local_id = 1;
            }
        }
    }
}

struct BlobTable {
    blobs: Vec<Vec<u8>>,
    by_hash: BTreeMap<String, u32>,
}

impl BlobTable {
    fn new(
        preserved: Option<&PreservedFigData>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<(Self, MemoryReservation)> {
        let mut blobs = Vec::new();
        let mut by_hash = BTreeMap::new();
        let mut reservation = budget.try_reserve(0)?;
        if let Some(p) = preserved
            && !p.blobs.is_empty()
        {
            let max_idx = *p.blobs.keys().next_back().unwrap_or(&0) as usize;
            let len = max_idx.checked_add(1).ok_or(DesignError::LimitExceeded {
                limit: "MAX_NODE_CHANGES",
                actual: u64::MAX,
                max: MAX_NODE_CHANGES as u64,
            })?;
            if len > MAX_NODE_CHANGES {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_NODE_CHANGES",
                    actual: len as u64,
                    max: MAX_NODE_CHANGES as u64,
                });
            }
            let table_bytes = len.checked_mul(std::mem::size_of::<Vec<u8>>()).ok_or(
                DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    actual: u64::MAX,
                    max: budget.limit_bytes() as u64,
                },
            )?;
            reserve_additional(budget, &mut reservation, table_bytes)?;
            blobs.resize_with(len, Vec::new);
            for (&idx, raw_ref) in &p.blobs {
                let est_decoded = (raw_ref.bytes_b64.len() / 4)
                    .saturating_mul(3)
                    .saturating_add(3);
                if est_decoded > budget.remaining_bytes() {
                    return Err(DesignError::LimitExceeded {
                        limit: "MAX_PEAK_REQUEST_BYTES",
                        actual: budget.current_bytes().saturating_add(est_decoded) as u64,
                        max: budget.limit_bytes() as u64,
                    });
                }
                let bytes = BASE64_STANDARD.decode(&raw_ref.bytes_b64).map_err(|err| {
                    DesignError::Codec(format!("invalid preserved blob base64: {err}"))
                })?;
                reserve_additional(budget, &mut reservation, bytes.len())?;
                let hash = sha256_hex(&bytes);
                by_hash.entry(hash).or_insert(idx);
                blobs[idx as usize] = bytes;
            }
        }
        Ok((Self { blobs, by_hash }, reservation))
    }

    fn add(
        &mut self,
        bytes: Vec<u8>,
        budget: &RequestMemoryBudget,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<u32> {
        let hash = sha256_hex(&bytes);
        if let Some(&idx) = self.by_hash.get(&hash) {
            return Ok(idx);
        }
        if self.blobs.len() >= MAX_NODE_CHANGES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_NODE_CHANGES",
                actual: self.blobs.len().saturating_add(1) as u64,
                max: MAX_NODE_CHANGES as u64,
            });
        }
        reserve_additional(
            budget,
            reservation,
            bytes.len().saturating_add(std::mem::size_of::<Vec<u8>>()),
        )?;
        let idx = u32::try_from(self.blobs.len())
            .map_err(|_| DesignError::Codec("blob table index exceeds u32::MAX".to_owned()))?;
        self.by_hash.insert(hash, idx);
        self.blobs.push(bytes);
        Ok(idx)
    }

    fn into_kiwi_array(self) -> KiwiValue {
        let items = self
            .blobs
            .into_iter()
            .map(|bytes| {
                let mut obj = BTreeMap::new();
                obj.insert("bytes".to_owned(), KiwiValue::Bytes(bytes));
                KiwiValue::Object(obj)
            })
            .collect();
        KiwiValue::Array(items)
    }
}

struct KiwiGlyphOutlinePen {
    buf: Vec<u8>,
    has_drawing_cmd: bool,
}

impl OutlinePen for KiwiGlyphOutlinePen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.buf.push(1);
        self.buf.extend_from_slice(&normalize_f32(x).to_le_bytes());
        self.buf.extend_from_slice(&normalize_f32(-y).to_le_bytes());
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.has_drawing_cmd = true;
        self.buf.push(2);
        self.buf.extend_from_slice(&normalize_f32(x).to_le_bytes());
        self.buf.extend_from_slice(&normalize_f32(-y).to_le_bytes());
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.has_drawing_cmd = true;
        self.buf.push(3);
        self.buf
            .extend_from_slice(&normalize_f32(cx0).to_le_bytes());
        self.buf
            .extend_from_slice(&normalize_f32(-cy0).to_le_bytes());
        self.buf.extend_from_slice(&normalize_f32(x).to_le_bytes());
        self.buf.extend_from_slice(&normalize_f32(-y).to_le_bytes());
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.has_drawing_cmd = true;
        self.buf.push(4);
        self.buf
            .extend_from_slice(&normalize_f32(cx0).to_le_bytes());
        self.buf
            .extend_from_slice(&normalize_f32(-cy0).to_le_bytes());
        self.buf
            .extend_from_slice(&normalize_f32(cx1).to_le_bytes());
        self.buf
            .extend_from_slice(&normalize_f32(-cy1).to_le_bytes());
        self.buf.extend_from_slice(&normalize_f32(x).to_le_bytes());
        self.buf.extend_from_slice(&normalize_f32(-y).to_le_bytes());
    }

    fn close(&mut self) {
        self.buf.push(0);
    }
}

fn should_omit_default(
    preserved: Option<&PreservedFigData>,
    guid: WireGuid,
    invalidated: bool,
    field: &str,
) -> bool {
    if invalidated {
        return false;
    }
    preserved
        .and_then(|p| p.node_field_presence.get(&guid))
        .is_some_and(|mask| mask.omitted_fields.contains(field))
}

const INVALIDATED_STALE_UNMODELED_FIELDS: &[&str] =
    &["derivedTextData", "size", "transform", "textData"];

fn disambiguate_source_id(
    base: &SourceId,
    guid: WireGuid,
    used_source_ids: &BTreeSet<SourceId>,
    used_node_ids: &BTreeSet<NodeId>,
) -> SourceId {
    let stem = format!("{}-g{}-{}", base.as_str(), guid.session_id, guid.local_id);
    let mut candidate = SourceId::new_unchecked(stem.clone());
    let mut suffix = 2_u32;
    while used_source_ids.contains(&candidate)
        || used_node_ids.contains(&NodeId::from(candidate.clone()))
    {
        candidate = SourceId::new_unchecked(format!("{stem}-{suffix}"));
        suffix = suffix.saturating_add(1);
    }
    candidate
}

fn apply_preserved_unmodeled(
    map: &mut BTreeMap<String, KiwiValue>,
    preserved: Option<&PreservedFigData>,
    guid: WireGuid,
    invalidated: bool,
    schema: &KiwiSchema,
) {
    let Some(unmodeled) = preserved.and_then(|p| p.node_unmodeled_fields.get(&guid)) else {
        return;
    };
    for (field_name, json_val) in unmodeled {
        if map.contains_key(field_name)
            || (invalidated && INVALIDATED_STALE_UNMODELED_FIELDS.contains(&field_name.as_str()))
        {
            continue;
        }
        if let Some(field) = schema.field_of("NodeChange", field_name)
            && let Ok(val) = json_to_kiwi_for_field(schema, field, json_val)
        {
            map.insert(field_name.clone(), val);
        }
    }
}

fn build_derived_text_from_shaped(
    text: &TextData,
    shaped: &ShapedText,
    font_faces: &BTreeMap<String, FontFaceData>,
    blobs: &mut BlobTable,
    budget: &RequestMemoryBudget,
    blobs_reservation: &mut MemoryReservation,
) -> DesignResult<KiwiValue> {
    let mut dt = BTreeMap::new();
    dt.insert(
        "layoutSize".to_owned(),
        vector_to_kiwi(shaped.metrics.width, shaped.metrics.height),
    );

    let u16_len = text.content.encode_utf16().count();
    let mut logical_offsets = vec![0.0_f32; u16_len];
    let mut glyph_blob_cache: BTreeMap<(String, u32, u16, u16), Option<u32>> = BTreeMap::new();

    let mut baselines = Vec::new();
    let mut glyphs = Vec::new();
    let mut derived_lines = Vec::new();
    let mut seen_fonts = BTreeSet::new();
    let mut font_meta = Vec::new();

    // Group shaped runs by quantized line_y so multi-run lines share one Baseline.
    let mut line_groups: BTreeMap<i64, Vec<&crate::ir::ShapedGlyphRun>> = BTreeMap::new();
    for run in &shaped.runs {
        let key = (run.line_y * 100.0).round() as i64;
        line_groups.entry(key).or_default().push(run);
    }

    let default_line_height = match text.default_style.line_height {
        LineHeight::Pixels(px) => px,
        LineHeight::Percent(pct) => text.default_style.font_size * (pct / 100.0),
        LineHeight::Auto => (text.default_style.font_size * 1.2).max(1.0),
    };

    for runs in line_groups.values() {
        let first_run = runs[0];
        let mut first_char_u16 = u32::MAX;
        let mut end_char_u16 = 0_u32;
        let mut line_x = f32::INFINITY;
        let mut line_width = 0.0_f32;

        for run in runs {
            line_x = line_x.min(run.x);
            line_width += run.width;

            let face_opt = font_faces.get(&run.face_id);
            let face_index = face_opt.map_or(run.face_index, |f| {
                if f.face_index != 0 {
                    f.face_index
                } else {
                    run.face_index
                }
            });
            let font_ref = face_opt.and_then(|f| FontRef::from_index(&f.bytes, face_index).ok());
            let location_opt = font_ref.as_ref().map(|fr| {
                fr.axes().location([
                    (Tag::new(b"wght"), f32::from(run.font_weight)),
                    (Tag::new(b"opsz"), run.font_size),
                ])
            });
            let outlines_opt = font_ref.as_ref().map(|fr| fr.outline_glyphs());

            let font_key = (
                run.font_family.clone(),
                run.font_weight,
                run.font_italic,
                run.face_id.clone(),
            );
            if seen_fonts.insert(font_key) {
                let matched_style = if run.font_family == text.default_style.font.family
                    && run.font_weight == text.default_style.font.weight
                    && run.font_italic == text.default_style.font.italic
                    && !text.default_style.font.style.is_empty()
                {
                    text.default_style.font.style.clone()
                } else {
                    text.runs
                        .iter()
                        .find(|r| {
                            r.style.font.family == run.font_family
                                && r.style.font.weight == run.font_weight
                                && r.style.font.italic == run.font_italic
                                && !r.style.font.style.is_empty()
                        })
                        .map(|r| r.style.font.style.clone())
                        .unwrap_or_default()
                };
                let spec = FontSpec {
                    family: run.font_family.clone(),
                    style: matched_style,
                    weight: run.font_weight,
                    italic: run.font_italic,
                };
                let mut fm = BTreeMap::new();
                fm.insert("key".to_owned(), font_name_to_kiwi(&spec));
                fm.insert("fontLineHeight".to_owned(), KiwiValue::Float(1.2));
                if let Some(face) = face_opt {
                    let digest = Sha256::digest(&face.bytes);
                    fm.insert(
                        "fontDigest".to_owned(),
                        KiwiValue::Bytes(digest[..20].to_vec()),
                    );
                }
                fm.insert(
                    "fontStyle".to_owned(),
                    KiwiValue::enum_named(if run.font_italic { "ITALIC" } else { "NORMAL" }),
                );
                fm.insert(
                    "fontWeight".to_owned(),
                    KiwiValue::Int(i32::from(run.font_weight)),
                );
                font_meta.push(KiwiValue::Object(fm));
            }

            for g in &run.glyphs {
                let u16_idx = utf8_offset_to_utf16(&text.content, g.cluster as usize);
                first_char_u16 = first_char_u16.min(u16_idx as u32);
                end_char_u16 = end_char_u16.max((u16_idx + 1) as u32);
                if u16_idx < logical_offsets.len() {
                    logical_offsets[u16_idx] = (g.x - run.x).max(0.0);
                }
                let advance_em = if run.font_size > 0.0 {
                    g.x_advance / run.font_size
                } else {
                    0.0
                };
                let cache_key = (run.face_id.clone(), face_index, run.font_weight, g.glyph_id);
                let blob_idx_opt = if let Some(&cached) = glyph_blob_cache.get(&cache_key) {
                    cached
                } else {
                    let computed = if let (Some(outlines), Some(location)) =
                        (outlines_opt.as_ref(), location_opt.as_ref())
                        && let Some(outline_glyph) = outlines.get(GlyphId::from(g.glyph_id))
                    {
                        let mut pen = KiwiGlyphOutlinePen {
                            buf: Vec::new(),
                            has_drawing_cmd: false,
                        };
                        if outline_glyph
                            .draw(
                                DrawSettings::unhinted(SkrifaSize::new(1.0), location),
                                &mut pen,
                            )
                            .is_ok()
                            && pen.has_drawing_cmd
                            && !pen.buf.is_empty()
                        {
                            Some(blobs.add(pen.buf, budget, blobs_reservation)?)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    glyph_blob_cache.insert(cache_key, computed);
                    computed
                };
                let mut gm = BTreeMap::new();
                if let Some(blob_idx) = blob_idx_opt {
                    gm.insert("commandsBlob".to_owned(), KiwiValue::Uint(blob_idx));
                }
                gm.insert("position".to_owned(), vector_to_kiwi(g.x, g.y));
                gm.insert("fontSize".to_owned(), KiwiValue::Float(run.font_size));
                gm.insert("firstCharacter".to_owned(), KiwiValue::Uint(u16_idx as u32));
                gm.insert("advance".to_owned(), KiwiValue::Float(advance_em));
                gm.insert("rotation".to_owned(), KiwiValue::Float(0.0));
                glyphs.push(KiwiValue::Object(gm));
            }
        }

        if first_char_u16 == u32::MAX {
            first_char_u16 = 0;
        }
        if !line_x.is_finite() {
            line_x = 0.0;
        }
        let ascent = shaped
            .metrics
            .baseline
            .max(default_line_height - first_run.font_size * 0.2)
            .max(0.0);
        let mut bm = BTreeMap::new();
        bm.insert(
            "position".to_owned(),
            vector_to_kiwi(line_x, first_run.line_y + ascent),
        );
        bm.insert("width".to_owned(), KiwiValue::Float(line_width));
        bm.insert("lineY".to_owned(), KiwiValue::Float(first_run.line_y));
        bm.insert(
            "lineHeight".to_owned(),
            KiwiValue::Float(default_line_height),
        );
        bm.insert("lineAscent".to_owned(), KiwiValue::Float(ascent));
        bm.insert("firstCharacter".to_owned(), KiwiValue::Uint(first_char_u16));
        bm.insert(
            "endCharacter".to_owned(),
            KiwiValue::Uint(end_char_u16.min(u16_len as u32)),
        );
        baselines.push(KiwiValue::Object(bm));

        let mut dl = BTreeMap::new();
        dl.insert("directionality".to_owned(), KiwiValue::enum_named("LTR"));
        derived_lines.push(KiwiValue::Object(dl));
    }

    if font_meta.is_empty() {
        let mut fm = BTreeMap::new();
        fm.insert(
            "key".to_owned(),
            font_name_to_kiwi(&text.default_style.font),
        );
        fm.insert("fontLineHeight".to_owned(), KiwiValue::Float(1.2));
        fm.insert(
            "fontStyle".to_owned(),
            KiwiValue::enum_named(if text.default_style.font.italic {
                "ITALIC"
            } else {
                "NORMAL"
            }),
        );
        fm.insert(
            "fontWeight".to_owned(),
            KiwiValue::Int(i32::from(text.default_style.font.weight)),
        );
        font_meta.push(KiwiValue::Object(fm));
    }

    dt.insert("baselines".to_owned(), KiwiValue::Array(baselines));
    dt.insert("glyphs".to_owned(), KiwiValue::Array(glyphs));
    dt.insert("fontMetaData".to_owned(), KiwiValue::Array(font_meta));
    dt.insert(
        "truncationStartIndex".to_owned(),
        KiwiValue::Int(if shaped.truncated { u16_len as i32 } else { -1 }),
    );
    dt.insert(
        "truncatedHeight".to_owned(),
        KiwiValue::Float(if shaped.truncated {
            shaped.metrics.height
        } else {
            -1.0
        }),
    );
    dt.insert(
        "logicalIndexToCharacterOffsetMap".to_owned(),
        KiwiValue::Array(logical_offsets.into_iter().map(KiwiValue::Float).collect()),
    );
    dt.insert("derivedLines".to_owned(), KiwiValue::Array(derived_lines));
    Ok(KiwiValue::Object(dt))
}

fn remap_raw_paint_image_hash(paint: &mut KiwiValue, sha256_to_wire: &BTreeMap<String, String>) {
    let KiwiValue::Object(pm) = paint else {
        return;
    };
    let Some(KiwiValue::Object(img)) = pm.get_mut("image") else {
        return;
    };
    let Some(KiwiValue::Bytes(bytes)) = img.get_mut("hash") else {
        return;
    };
    let hex_key = hex::encode(&*bytes);
    if let Some(wire_key) = sha256_to_wire.get(&hex_key) {
        *bytes = hex_or_utf8_bytes(wire_key);
    }
}

fn extract_raw_override_non_solid_paints(
    raw_text_data: Option<&serde_json::Value>,
    schema: &KiwiSchema,
    sha256_to_wire: &BTreeMap<String, String>,
) -> BTreeMap<u32, Vec<(bool, KiwiValue)>> {
    let mut out = BTreeMap::new();
    let Some(table) = raw_text_data
        .and_then(|r| r.get("styleOverrideTable"))
        .and_then(serde_json::Value::as_array)
    else {
        return out;
    };
    for entry in table {
        let Some(orig_sid) = entry
            .get("styleID")
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&v| v > 0)
        else {
            continue;
        };
        let Some(paints_json) = entry
            .get("fillPaints")
            .and_then(serde_json::Value::as_array)
            .filter(|arr| !arr.is_empty())
        else {
            continue;
        };
        let has_non_solid = paints_json
            .iter()
            .any(|p| p.get("type").and_then(serde_json::Value::as_str) != Some("SOLID"));
        if !has_non_solid {
            continue;
        }
        let converted: Vec<(bool, KiwiValue)> = paints_json
            .iter()
            .filter_map(|p_json| {
                let is_solid =
                    p_json.get("type").and_then(serde_json::Value::as_str) == Some("SOLID");
                let mut val = json_to_kiwi_for_type(
                    schema,
                    &KiwiFieldType::Named("Paint".to_owned()),
                    p_json,
                    0,
                )
                .ok()?;
                remap_raw_paint_image_hash(&mut val, sha256_to_wire);
                Some((is_solid, val))
            })
            .collect();
        if !converted.is_empty() {
            out.insert(orig_sid, converted);
        }
    }
    out
}

fn build_text_data_kiwi(
    text: &TextData,
    schema: &KiwiSchema,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    sha256_to_wire: &BTreeMap<String, String>,
    raw_text_data: Option<&serde_json::Value>,
) -> KiwiValue {
    let mut td = BTreeMap::new();
    td.insert(
        "characters".to_owned(),
        KiwiValue::String(text.content.clone()),
    );

    let line_type = match text.list_style {
        ListStyle::Ordered => "ORDERED_LIST",
        ListStyle::Unordered => "UNORDERED_LIST",
        ListStyle::None => "PLAIN",
    };
    let line_count = text.content.split('\n').count().max(1);
    let mut lines = Vec::with_capacity(line_count);
    for idx in 0..line_count {
        let mut lm = BTreeMap::new();
        lm.insert("lineType".to_owned(), KiwiValue::enum_named(line_type));
        lm.insert("styleId".to_owned(), KiwiValue::Int(0));
        lm.insert("indentationLevel".to_owned(), KiwiValue::Int(0));
        lm.insert(
            "sourceDirectionality".to_owned(),
            KiwiValue::enum_named("AUTO"),
        );
        lm.insert("listStartOffset".to_owned(), KiwiValue::Int(0));
        lm.insert(
            "isFirstLineOfList".to_owned(),
            KiwiValue::Bool(idx == 0 && text.list_style != ListStyle::None),
        );
        lines.push(KiwiValue::Object(lm));
    }
    td.insert("lines".to_owned(), KiwiValue::Array(lines));

    let raw_non_solid_paints =
        extract_raw_override_non_solid_paints(raw_text_data, schema, sha256_to_wire);
    let raw_char_ids: Vec<u32> = raw_text_data
        .and_then(|r| r.get("characterStyleIDs"))
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0))
                .collect()
        })
        .unwrap_or_default();

    if !text.runs.is_empty() {
        let u16_len = text.content.encode_utf16().count();
        let mut char_ids = vec![0_u32; u16_len];
        let mut style_entries: Vec<(u32, &TextStyle, Option<u32>)> = Vec::new();
        let mut style_key_to_id: BTreeMap<(String, Option<u32>), u32> = BTreeMap::new();
        let mut next_id = 1_u32;

        for run in &text.runs {
            let u16_start = utf8_offset_to_utf16(&text.content, run.start);
            let u16_end = utf8_offset_to_utf16(&text.content, run.end).min(u16_len);
            let matched_orig_sid = raw_char_ids
                .get(u16_start)
                .copied()
                .filter(|sid| raw_non_solid_paints.contains_key(sid));
            let key = (
                serde_json::to_string(&run.style).unwrap_or_default(),
                matched_orig_sid,
            );
            let sid = *style_key_to_id.entry(key).or_insert_with(|| {
                let assigned = next_id;
                next_id += 1;
                style_entries.push((assigned, &run.style, matched_orig_sid));
                assigned
            });
            for slot in char_ids.iter_mut().take(u16_end).skip(u16_start) {
                *slot = sid;
            }
        }

        let mut override_table = Vec::with_capacity(style_entries.len());
        for (sid, style, matched_orig_sid) in style_entries {
            let mut ov = BTreeMap::new();
            ov.insert("styleID".to_owned(), KiwiValue::Uint(sid));
            ov.insert("fontName".to_owned(), font_name_to_kiwi(&style.font));
            ov.insert("fontSize".to_owned(), KiwiValue::Float(style.font_size));
            ov.insert(
                "lineHeight".to_owned(),
                line_height_to_kiwi(style.line_height),
            );
            ov.insert(
                "letterSpacing".to_owned(),
                letter_spacing_to_kiwi(style.letter_spacing),
            );
            if style.text_case != TextCase::Original {
                ov.insert(
                    "textCase".to_owned(),
                    KiwiValue::enum_named(text_case_to_wire(style.text_case)),
                );
            }
            if style.decoration != TextDecoration::None {
                ov.insert(
                    "textDecoration".to_owned(),
                    KiwiValue::enum_named(text_decoration_to_wire(style.decoration)),
                );
            }
            let solid_kiwi = style.color.map(|color| {
                let paint = Paint {
                    visible: true,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    kind: PaintKind::Solid {
                        color,
                        token_ref: style.color_token.clone(),
                    },
                };
                paint_to_kiwi(&paint, schema, resolve_var_guid, sha256_to_wire)
            });
            if let Some(orig_sid) = matched_orig_sid
                && let Some(preserved_paints) = raw_non_solid_paints.get(&orig_sid)
            {
                let mut merged = Vec::with_capacity(preserved_paints.len() + 1);
                let orig_had_solid = preserved_paints.iter().any(|(is_solid, _)| *is_solid);
                if orig_had_solid {
                    let mut updated_solid = false;
                    for (is_solid, val) in preserved_paints {
                        if *is_solid && !updated_solid {
                            updated_solid = true;
                            let mut preserved_solid = val.clone();
                            if let Some(color) = style.color
                                && let KiwiValue::Object(pm) = &mut preserved_solid
                            {
                                pm.insert("color".to_owned(), color_to_kiwi(color));
                                if let Some(tok) = style.color_token.as_deref()
                                    && let Some((vg, _)) = resolve_var_guid(tok)
                                {
                                    pm.insert(
                                        "colorVar".to_owned(),
                                        make_variable_alias_data(vg, "COLOR"),
                                    );
                                }
                            }
                            merged.push(preserved_solid);
                        } else {
                            merged.push(val.clone());
                        }
                    }
                } else {
                    if let Some(sk) = solid_kiwi
                        && style.color != text.default_style.color
                    {
                        merged.push(sk);
                    }
                    for (_, val) in preserved_paints {
                        merged.push(val.clone());
                    }
                }
                if !merged.is_empty() {
                    ov.insert("fillPaints".to_owned(), KiwiValue::Array(merged));
                }
            } else if let Some(sk) = solid_kiwi {
                ov.insert("fillPaints".to_owned(), KiwiValue::Array(vec![sk]));
            }
            emit_ot_features(&mut ov, &style.opentype_features, schema);
            override_table.push(KiwiValue::Object(ov));
        }

        td.insert(
            "characterStyleIDs".to_owned(),
            KiwiValue::Array(char_ids.into_iter().map(KiwiValue::Uint).collect()),
        );
        td.insert(
            "styleOverrideTable".to_owned(),
            KiwiValue::Array(override_table),
        );
    } else if !raw_non_solid_paints.is_empty()
        && let Some(raw_td) = raw_text_data
        && raw_td.get("characters").and_then(serde_json::Value::as_str)
            == Some(text.content.as_str())
    {
        if !raw_char_ids.is_empty() {
            td.insert(
                "characterStyleIDs".to_owned(),
                KiwiValue::Array(raw_char_ids.into_iter().map(KiwiValue::Uint).collect()),
            );
        }
        if let Some(raw_table) = raw_td.get("styleOverrideTable")
            && let Some(field) = schema.field_of("TextData", "styleOverrideTable")
            && let Ok(mut table_val) = json_to_kiwi_for_field(schema, field, raw_table)
        {
            if let KiwiValue::Array(entries) = &mut table_val {
                for entry in entries {
                    if let KiwiValue::Object(em) = entry
                        && let Some(KiwiValue::Array(paints)) = em.get_mut("fillPaints")
                    {
                        for p in paints {
                            remap_raw_paint_image_hash(p, sha256_to_wire);
                        }
                    }
                }
            }
            td.insert("styleOverrideTable".to_owned(), table_val);
        }
    }

    KiwiValue::Object(td)
}

fn variable_type_to_wire(t: VariableType) -> &'static str {
    match t {
        VariableType::Color => "COLOR",
        VariableType::Float => "FLOAT",
        VariableType::String => "STRING",
        VariableType::Boolean => "BOOLEAN",
    }
}

fn variable_value_to_kiwi(
    val: &VariableValue,
    var_type: VariableType,
    var_pair_to_guid: &BTreeMap<(String, String), WireGuid>,
) -> KiwiValue {
    let mut any_val = BTreeMap::new();
    let mut vd = BTreeMap::new();
    let resolved = variable_type_to_wire(var_type);
    match val {
        VariableValue::Color(c) => {
            any_val.insert("colorValue".to_owned(), color_to_kiwi(*c));
            vd.insert("dataType".to_owned(), KiwiValue::enum_named("COLOR"));
            vd.insert(
                "resolvedDataType".to_owned(),
                KiwiValue::enum_named("COLOR"),
            );
        }
        VariableValue::Float(f) => {
            any_val.insert("floatValue".to_owned(), KiwiValue::Float(*f));
            vd.insert("dataType".to_owned(), KiwiValue::enum_named("FLOAT"));
            vd.insert(
                "resolvedDataType".to_owned(),
                KiwiValue::enum_named("FLOAT"),
            );
        }
        VariableValue::String(s) => {
            any_val.insert("textValue".to_owned(), KiwiValue::String(s.clone()));
            vd.insert("dataType".to_owned(), KiwiValue::enum_named("STRING"));
            vd.insert(
                "resolvedDataType".to_owned(),
                KiwiValue::enum_named("STRING"),
            );
        }
        VariableValue::Boolean(b) => {
            any_val.insert("boolValue".to_owned(), KiwiValue::Bool(*b));
            vd.insert("dataType".to_owned(), KiwiValue::enum_named("BOOLEAN"));
            vd.insert(
                "resolvedDataType".to_owned(),
                KiwiValue::enum_named("BOOLEAN"),
            );
        }
        VariableValue::Alias { collection, name } => {
            if let Some(&target_guid) = var_pair_to_guid.get(&(collection.clone(), name.clone())) {
                let mut alias_obj = BTreeMap::new();
                alias_obj.insert("guid".to_owned(), guid_to_kiwi(target_guid));
                any_val.insert("alias".to_owned(), KiwiValue::Object(alias_obj));
            }
            vd.insert("dataType".to_owned(), KiwiValue::enum_named("ALIAS"));
            vd.insert(
                "resolvedDataType".to_owned(),
                KiwiValue::enum_named(resolved),
            );
        }
    }
    vd.insert("value".to_owned(), KiwiValue::Object(any_val));
    KiwiValue::Object(vd)
}

fn find_compiled_geometry<'a>(
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    prepared: Option<&'a PreparedRenderData>,
) -> Option<&'a crate::ir::CompiledGeometry> {
    let prep = prepared?;
    if let Some(geom) = prep.geometries.get(occ_id) {
        return Some(geom);
    }
    if let Some(geom) = prep.geometries.get(&OccurrenceId::new(node.id.as_str())) {
        return Some(geom);
    }
    if let Some(sid) = &node.source_id
        && let Some(geom) = prep.geometries.get(&OccurrenceId::from_source(sid))
    {
        return Some(geom);
    }
    None
}

fn raw_node_change_for(
    schema: &KiwiSchema,
    preserved: Option<&PreservedFigData>,
    guid: WireGuid,
) -> Option<KiwiValue> {
    let raw = preserved?
        .raw_node_changes
        .get(&guid)
        .and_then(primary_raw_nc)?;
    json_to_kiwi_for_type(
        schema,
        &KiwiFieldType::Named("NodeChange".to_owned()),
        raw,
        0,
    )
    .ok()
}

fn normalize_token_ref_for_match(
    tok: &str,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
) -> String {
    if let Some((vg, _)) = resolve_var_guid(tok)
        && let Some(canonical) = var_guid_to_token.get(&vg)
    {
        return canonical.clone();
    }
    tok.strip_prefix('$')
        .or_else(|| tok.strip_prefix('@'))
        .unwrap_or(tok)
        .to_owned()
}

fn normalize_paint_for_raw_match(
    paint: &mut Paint,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
) {
    match &mut paint.kind {
        PaintKind::Solid { token_ref, .. } => {
            if let Some(tok) = token_ref.as_mut() {
                *tok = normalize_token_ref_for_match(tok, resolve_var_guid, var_guid_to_token);
            }
        }
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = stop.token_ref.as_mut() {
                    *tok = normalize_token_ref_for_match(tok, resolve_var_guid, var_guid_to_token);
                }
            }
        }
        PaintKind::Image { asset_hash, .. } => {
            *asset_hash = resolve_imported_image_hash(asset_hash, wire_to_sha256);
        }
        PaintKind::Pattern { .. } | PaintKind::Video { .. } | PaintKind::Custom { .. } => {}
    }
}

fn canonicalize_node_for_raw_match(
    rec: &mut NodeRecord,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
) {
    rec.id = NodeId::default();
    rec.wire_guid = None;
    rec.parent = None;
    rec.order_key.clear();
    rec.children.clear();
    rec.is_artboard = false;

    if rec.fills.is_empty()
        && let Some(t) = &rec.text
        && let Some(color) = t.default_style.color
    {
        rec.fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color,
                token_ref: t.default_style.color_token.clone(),
            },
        });
    }
    if rec.fills.is_empty()
        && rec.kind == NodeKind::Image
        && let Some(asset_hash) = &rec.image_asset
    {
        rec.fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Image {
                asset_hash: asset_hash.clone(),
                scale_mode: ImageScaleMode::Fill,
                image_transform: None,
                scaling_factor: 1.0,
                filters: None,
            },
        });
    }

    for paint in &mut rec.fills {
        normalize_paint_for_raw_match(paint, resolve_var_guid, var_guid_to_token, wire_to_sha256);
    }
    for stroke in &mut rec.strokes {
        normalize_paint_for_raw_match(
            &mut stroke.paint,
            resolve_var_guid,
            var_guid_to_token,
            wire_to_sha256,
        );
    }
    if let Some(text) = &mut rec.text {
        if let Some(tok) = text.default_style.color_token.as_mut() {
            *tok = normalize_token_ref_for_match(tok, resolve_var_guid, var_guid_to_token);
        }
        for run in &mut text.runs {
            if let Some(tok) = run.style.color_token.as_mut() {
                *tok = normalize_token_ref_for_match(tok, resolve_var_guid, var_guid_to_token);
            }
        }
    }
    for ov in &mut rec.instance_overrides {
        if let OverrideValue::Fills(paints) = &mut ov.value {
            for paint in paints {
                normalize_paint_for_raw_match(
                    paint,
                    resolve_var_guid,
                    var_guid_to_token,
                    wire_to_sha256,
                );
            }
        }
    }
    for tok in rec.variable_bindings.fields.values_mut() {
        *tok = normalize_token_ref_for_match(tok, resolve_var_guid, var_guid_to_token);
    }
    for sref in rec.style_refs.values_mut() {
        if let Some(clean) = sref.strip_prefix('@').or_else(|| sref.strip_prefix('$')) {
            *sref = clean.to_owned();
        }
    }
    if let Some(img) = rec.image_asset.as_mut() {
        *img = resolve_imported_image_hash(img, wire_to_sha256);
    }
    rec.normalize();
}

fn strip_text_colors_for_shaping(mut td: TextData) -> TextData {
    td.default_style.color = None;
    td.default_style.color_token = None;
    for run in &mut td.runs {
        run.style.color = None;
        run.style.color_token = None;
    }
    td.normalize();
    td
}

fn text_shaping_matches_raw_nc(
    node: &NodeRecord,
    raw_nc: &KiwiValue,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
) -> bool {
    let Some(cur_text) = &node.text else {
        return false;
    };
    let Some((raw_w, raw_h)) = raw_nc.field("size").and_then(vector_from_kiwi) else {
        return false;
    };
    if (raw_w - node.width).abs() > 1e-3 || (raw_h - node.height).abs() > 1e-3 {
        return false;
    }
    let raw_text = text_data_from_nc(raw_nc, var_guid_to_token, wire_to_sha256);
    strip_text_colors_for_shaping(raw_text) == strip_text_colors_for_shaping(cur_text.clone())
}

fn document_matches_raw_nc(doc: &AkDesignDocument, raw_nc: &serde_json::Value) -> bool {
    let Some(obj) = raw_nc.as_object() else {
        return false;
    };
    let raw_profile = match obj
        .get("documentColorProfile")
        .and_then(serde_json::Value::as_str)
    {
        Some("DISPLAY_P3") => DocumentColorProfile::DisplayP3,
        _ => DocumentColorProfile::Srgb,
    };
    if doc.color_profile != raw_profile {
        return false;
    }
    let raw_name = obj
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Document");
    raw_name == "Document" || raw_name == doc.name
}

fn page_matches_raw_nc(page: &PageMeta, raw_nc: &serde_json::Value) -> bool {
    let Some(obj) = raw_nc.as_object() else {
        return false;
    };
    let raw_name = obj
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Page");
    if raw_name != page.name {
        return false;
    }
    let bg_enabled = obj
        .get("backgroundEnabled")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let raw_bg = if bg_enabled {
        obj.get("backgroundColor")
            .and_then(serde_json::Value::as_object)
            .and_then(|c| {
                Some(ColorRgba::new(
                    c.get("r")?.as_f64()? as f32,
                    c.get("g")?.as_f64()? as f32,
                    c.get("b")?.as_f64()? as f32,
                    c.get("a")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(1.0) as f32,
                ))
            })
    } else {
        None
    };
    let mut norm_page_bg = page.background;
    if let Some(bg) = &mut norm_page_bg {
        bg.normalize();
    }
    match (raw_bg, norm_page_bg) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            (a.r - b.r).abs() < 1e-5
                && (a.g - b.g).abs() < 1e-5
                && (a.b - b.b).abs() < 1e-5
                && (a.a - b.a).abs() < 1e-5
        }
        _ => false,
    }
}

fn collection_matches_raw_nc(col: &VariableCollection, raw_nc: &KiwiValue) -> bool {
    let raw_name = raw_nc
        .field("name")
        .and_then(KiwiValue::as_str)
        .unwrap_or("Variables");
    if raw_name != col.name {
        return false;
    }
    let mut raw_modes: Vec<(usize, String, String)> = Vec::new();
    if let Some(modes_arr) = raw_nc
        .field("variableSetModes")
        .and_then(KiwiValue::as_array)
    {
        for (idx, m) in modes_arr.iter().enumerate() {
            if m.field("id").and_then(guid_from_kiwi).is_none() {
                continue;
            }
            let mname = m
                .field("name")
                .and_then(KiwiValue::as_str)
                .unwrap_or("Mode")
                .to_owned();
            let sort_pos = m
                .field("sortPosition")
                .and_then(KiwiValue::as_str)
                .unwrap_or("")
                .to_owned();
            raw_modes.push((idx, sort_pos, mname));
        }
    }
    raw_modes.sort_by(|a, b| {
        let a_empty = a.1.is_empty();
        let b_empty = b.1.is_empty();
        a_empty
            .cmp(&b_empty)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    if raw_modes.len() != col.modes.len() {
        return false;
    }
    let raw_default = raw_modes
        .first()
        .map(|(_, _, n)| n.as_str())
        .unwrap_or("default");
    let current_default_matches = col
        .modes
        .iter()
        .find(|m| m.id == col.default_mode || m.name == col.default_mode)
        .map_or(col.default_mode.as_str(), |m| m.name.as_str())
        == raw_default;
    if !current_default_matches {
        return false;
    }
    raw_modes
        .iter()
        .zip(col.modes.iter())
        .all(|((_, _, rn), cm)| rn == &cm.name)
}

fn variable_matches_raw_nc(
    var_def: &VariableDef,
    raw_nc: &KiwiValue,
    expected_col_guid: WireGuid,
    mode_guid_to_id: &BTreeMap<(WireGuid, WireGuid), String>,
    var_guid_to_pair: &BTreeMap<WireGuid, (String, String)>,
) -> bool {
    let raw_col_guid = raw_nc
        .field("variableSetID")
        .and_then(|vs| vs.field("guid"))
        .and_then(guid_from_kiwi)
        .or_else(|| {
            raw_nc
                .field("parentIndex")
                .and_then(|pi| pi.field("guid"))
                .and_then(guid_from_kiwi)
        });
    if raw_col_guid != Some(expected_col_guid) {
        return false;
    }
    let raw_name = raw_nc
        .field("name")
        .and_then(KiwiValue::as_str)
        .unwrap_or("variable")
        .to_owned();
    let var_type = match raw_nc
        .field("variableResolvedType")
        .and_then(KiwiValue::as_str)
    {
        Some("FLOAT") => VariableType::Float,
        Some("STRING") => VariableType::String,
        Some("BOOLEAN") => VariableType::Boolean,
        _ => VariableType::Color,
    };
    let mut values_by_mode = BTreeMap::new();
    if let Some(entries) = raw_nc
        .field("variableDataValues")
        .and_then(|v| v.field("entries"))
        .and_then(KiwiValue::as_array)
    {
        for entry in entries {
            let Some(mode_guid) = entry.field("modeID").and_then(guid_from_kiwi) else {
                continue;
            };
            let mode_key = mode_guid_to_id
                .get(&(expected_col_guid, mode_guid))
                .cloned()
                .unwrap_or_else(|| mode_guid.to_string());
            if let Some(vd) = entry.field("variableData")
                && let Some(val) = import_variable_value(vd, var_guid_to_pair)
            {
                values_by_mode.insert(mode_key, val);
            }
        }
    }
    let description = raw_nc
        .field("description")
        .and_then(KiwiValue::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut projected = VariableDef {
        name: raw_name,
        var_type,
        values_by_mode,
        description,
    };
    projected.normalize();
    let mut current = var_def.clone();
    current.normalize();
    projected == current
}

fn style_matches_raw_nc(
    style: &SharedStyle,
    raw_nc: &KiwiValue,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
) -> bool {
    let Some(st) = raw_nc.field("styleType").and_then(KiwiValue::as_str) else {
        return false;
    };
    let kind = match st {
        "TEXT" => SharedStyleKind::Text,
        "EFFECT" => SharedStyleKind::Effect,
        "GRID" => SharedStyleKind::Grid,
        "FILL" => SharedStyleKind::Paint,
        _ => return false,
    };
    let name = raw_nc
        .field("name")
        .and_then(KiwiValue::as_str)
        .unwrap_or("Style")
        .to_owned();
    let paints = if kind == SharedStyleKind::Text {
        Vec::new()
    } else {
        raw_nc
            .field("fillPaints")
            .and_then(KiwiValue::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|p| paint_from_kiwi(p, var_guid_to_token, wire_to_sha256))
                    .collect()
            })
            .unwrap_or_default()
    };
    let text_style = if kind == SharedStyleKind::Text {
        Some(text_style_from_nc(
            raw_nc,
            &TextStyle::default(),
            var_guid_to_token,
            wire_to_sha256,
        ))
    } else {
        None
    };
    let effects = raw_nc
        .field("effects")
        .and_then(KiwiValue::as_array)
        .map(|arr| arr.iter().map(effect_from_kiwi).collect())
        .unwrap_or_default();
    let mut projected = SharedStyle {
        name,
        kind,
        paints,
        text_style,
        effects,
    };
    for p in &mut projected.paints {
        normalize_paint_for_raw_match(p, resolve_var_guid, var_guid_to_token, wire_to_sha256);
    }
    if let Some(ts) = &mut projected.text_style
        && let Some(tok) = ts.color_token.as_mut()
    {
        *tok = normalize_token_ref_for_match(tok, resolve_var_guid, var_guid_to_token);
    }
    projected.normalize();

    let mut current = style.clone();
    if current.kind == SharedStyleKind::Text {
        current.paints.clear();
    }
    for p in &mut current.paints {
        normalize_paint_for_raw_match(p, resolve_var_guid, var_guid_to_token, wire_to_sha256);
    }
    if let Some(ts) = &mut current.text_style
        && let Some(tok) = ts.color_token.as_mut()
    {
        *tok = normalize_token_ref_for_match(tok, resolve_var_guid, var_guid_to_token);
    }
    current.normalize();
    projected == current
}

fn raw_parent_guid_from_json(raw_nc: &serde_json::Value) -> Option<WireGuid> {
    let g = raw_nc.get("parentIndex")?.get("guid")?.as_object()?;
    let sid = u32::try_from(g.get("sessionID")?.as_u64()?).ok()?;
    let lid = u32::try_from(g.get("localID")?.as_u64()?).ok()?;
    Some(WireGuid::new(sid, lid))
}

fn raw_parent_pos_from_json(raw_nc: &serde_json::Value) -> Option<&str> {
    raw_nc
        .get("parentIndex")?
        .get("position")?
        .as_str()
        .filter(|s| !s.is_empty())
}

fn children_raw_positions_valid(
    child_ids: &[NodeId],
    expected_parent_guid: WireGuid,
    id_to_guid: &BTreeMap<NodeId, WireGuid>,
    preserved: Option<&PreservedFigData>,
) -> bool {
    let Some(p) = preserved else {
        return false;
    };
    let mut prev_pos: Option<&str> = None;
    for cid in child_ids {
        let Some(cguid) = id_to_guid.get(cid) else {
            return false;
        };
        let Some(raw) = p.raw_node_changes.get(cguid).and_then(primary_raw_nc) else {
            return false;
        };
        if raw_parent_guid_from_json(raw) != Some(expected_parent_guid) {
            return false;
        }
        let Some(pos) = raw_parent_pos_from_json(raw) else {
            return false;
        };
        if let Some(prev) = prev_pos
            && pos <= prev
        {
            return false;
        }
        prev_pos = Some(pos);
    }
    true
}

fn pages_raw_positions_valid(
    pages: &[PageMeta],
    doc_guid: WireGuid,
    page_id_to_guid: &BTreeMap<NodeId, WireGuid>,
    preserved: Option<&PreservedFigData>,
) -> bool {
    let Some(p) = preserved else {
        return false;
    };
    let mut prev_pos: Option<&str> = None;
    for page in pages {
        let Some(pguid) = page_id_to_guid.get(&page.id) else {
            return false;
        };
        let Some(raw) = p.raw_node_changes.get(pguid).and_then(primary_raw_nc) else {
            return false;
        };
        if raw_parent_guid_from_json(raw) != Some(doc_guid) {
            return false;
        }
        let Some(pos) = raw_parent_pos_from_json(raw) else {
            return false;
        };
        if let Some(prev) = prev_pos
            && pos <= prev
        {
            return false;
        }
        prev_pos = Some(pos);
    }
    true
}

fn set_parent_index_on_nc(nc: &mut KiwiValue, parent_guid: WireGuid, position: String) {
    if let KiwiValue::Object(map) = nc {
        let mut pi = BTreeMap::new();
        pi.insert("guid".to_owned(), guid_to_kiwi(parent_guid));
        pi.insert("position".to_owned(), KiwiValue::String(position));
        map.insert("parentIndex".to_owned(), KiwiValue::Object(pi));
    }
}

struct ExportStackItem {
    nid: NodeId,
    parent_guid: WireGuid,
    parent_node_id: Option<NodeId>,
    parent_occ: Option<OccurrenceId>,
    parent_world_origin: (f32, f32),
    parent_resized: (bool, bool),
    sibling_idx: usize,
    keep_raw_positions: bool,
}

pub fn compile_fig(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
) -> DesignResult<Vec<u8>> {
    let budget = RequestMemoryBudget::default();
    compile_fig_with_budget(doc, assets, prepared, &budget)
}

pub fn compile_fig_with_budget(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Vec<u8>> {
    let preserved = doc.preserved.as_deref();

    let owned_schema: Option<(KiwiSchema, MemoryReservation)> = if let Some(p) = preserved
        && !p.schema_blob.is_empty()
    {
        Some(decode_binary_schema_with_budget(&p.schema_blob, budget)?)
    } else {
        None
    };
    let schema_raw_bytes: &[u8] = if let Some(p) = preserved
        && !p.schema_blob.is_empty()
    {
        p.schema_blob.as_slice()
    } else {
        KIWI_SCHEMA_BIN
    };

    let container_version = preserved
        .map(|p| p.container_version)
        .filter(|&v| v > 0)
        .unwrap_or(FIG_KIWI_DEFAULT_VERSION);

    // Resolve pages (or synthesize a default page when doc.pages is empty).
    let effective_pages: Vec<PageMeta> = if doc.pages.is_empty() {
        let root_children: Vec<NodeId> = doc
            .nodes
            .values()
            .filter(|n| {
                n.parent.is_none() && !matches!(n.kind, NodeKind::Document | NodeKind::Canvas)
            })
            .map(|n| n.id.clone())
            .collect();
        vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Page 1".to_owned(),
            background: None,
            root_children,
        }]
    } else {
        doc.pages.clone()
    };

    let mut sha256_to_wire: BTreeMap<String, String> = BTreeMap::new();
    let mut sha256_to_wire_all: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Some(p) = preserved {
        for (wire_key, sha) in &p.asset_wire_to_sha256 {
            let sha_lower = sha.to_ascii_lowercase();
            let wire_lower = wire_key.to_ascii_lowercase();
            sha256_to_wire
                .entry(sha_lower.clone())
                .or_insert_with(|| wire_lower.clone());
            sha256_to_wire_all
                .entry(sha_lower)
                .or_default()
                .push(wire_lower);
        }
    }

    let (data_raw, mut export_reservation): (Vec<u8>, MemoryReservation) = {
        let schema: &KiwiSchema = match owned_schema.as_ref() {
            Some((s, _)) => s,
            None => default_fig_schema(),
        };

        let mut alloc = GuidAllocator::new();
        let doc_guid = preserved
            .and_then(|p| p.resource_guids.get("document").copied())
            .unwrap_or_else(|| WireGuid::new(0, 0));
        alloc.reserve(doc_guid);

        // Reserve all known preserved and explicit GUIDs first to prevent collisions.
        if let Some(p) = preserved {
            for &g in p.resource_guids.values() {
                alloc.reserve(g);
            }
            for &g in p.source_to_wire.values() {
                alloc.reserve(g);
            }
        }
        for node in doc.nodes.values() {
            if let Some(g) = node.wire_guid {
                alloc.reserve(g);
            }
        }

        let mut node_id_to_guid: BTreeMap<NodeId, WireGuid> = BTreeMap::new();
        for (nid, node) in &doc.nodes {
            let g = node
                .wire_guid
                .or_else(|| preserved.and_then(|p| p.source_to_wire.get(nid).copied()))
                .unwrap_or_else(|| alloc.alloc_deterministic(&format!("node:{}", nid.as_str()), 1));
            node_id_to_guid.insert(nid.clone(), g);
        }

        let mut page_id_to_guid: BTreeMap<NodeId, WireGuid> = BTreeMap::new();
        for page in &effective_pages {
            let g = preserved
                .and_then(|p| p.source_to_wire.get(&page.id).copied())
                .or_else(|| doc.nodes.get(&page.id).and_then(|n| n.wire_guid))
                .unwrap_or_else(|| {
                    alloc.alloc_deterministic(&format!("page:{}", page.id.as_str()), 1)
                });
            page_id_to_guid.insert(page.id.clone(), g);
            node_id_to_guid.entry(page.id.clone()).or_insert(g);
        }

        let needs_internal_canvas = !doc.collections.is_empty()
            || !doc.styles.is_empty()
            || preserved.is_some_and(|p| p.resource_guids.contains_key("internal_canvas"));
        let internal_canvas_guid = preserved
            .and_then(|p| p.resource_guids.get("internal_canvas").copied())
            .unwrap_or_else(|| {
                let candidate = WireGuid::new(0, 1);
                if alloc.used.insert(candidate) {
                    candidate
                } else {
                    alloc.alloc_deterministic("internal_canvas", 0)
                }
            });

        let mut col_name_to_guid: BTreeMap<String, WireGuid> = BTreeMap::new();
        let mut mode_key_to_guid: BTreeMap<(String, String), WireGuid> = BTreeMap::new();
        let mut var_pair_to_guid: BTreeMap<(String, String), WireGuid> = BTreeMap::new();
        let mut var_token_to_info: BTreeMap<String, (WireGuid, VariableType)> = BTreeMap::new();
        let mut var_short_to_info: BTreeMap<String, Option<(WireGuid, VariableType)>> =
            BTreeMap::new();
        let mut style_name_to_guid: BTreeMap<String, WireGuid> = BTreeMap::new();

        let mut col_guid_to_name: BTreeMap<WireGuid, String> = BTreeMap::new();
        let mut mode_guid_to_id: BTreeMap<(WireGuid, WireGuid), String> = BTreeMap::new();
        let mut var_guid_to_pair: BTreeMap<WireGuid, (String, String)> = BTreeMap::new();
        let mut var_guid_to_token: BTreeMap<WireGuid, String> = BTreeMap::new();
        let mut style_guid_to_name: BTreeMap<WireGuid, String> = BTreeMap::new();

        for (col_name, col) in &doc.collections {
            let cg = preserved
                .and_then(|p| {
                    p.resource_guids
                        .get(&format!("collection:{col_name}"))
                        .copied()
                })
                .unwrap_or_else(|| alloc.alloc_deterministic(&format!("collection:{col_name}"), 2));
            col_name_to_guid.insert(col_name.clone(), cg);
            col_guid_to_name.insert(cg, col_name.clone());
            for mode in &col.modes {
                let mg = preserved
                    .and_then(|p| {
                        p.resource_guids
                            .get(&format!("mode:{col_name}:{}", mode.id))
                            .copied()
                    })
                    .unwrap_or_else(|| {
                        alloc.alloc_deterministic(&format!("mode:{col_name}:{}", mode.id), 2)
                    });
                mode_key_to_guid.insert((col_name.clone(), mode.id.clone()), mg);
                mode_key_to_guid
                    .entry((col_name.clone(), mode.name.clone()))
                    .or_insert(mg);
                mode_guid_to_id.insert((cg, mg), mode.id.clone());
            }
            for (var_name, var_def) in &col.variables {
                let vg = preserved
                    .and_then(|p| {
                        p.resource_guids
                            .get(&format!("variable:{col_name}:{var_name}"))
                            .copied()
                    })
                    .unwrap_or_else(|| {
                        alloc.alloc_deterministic(&format!("variable:{col_name}:{var_name}"), 2)
                    });
                var_pair_to_guid.insert((col_name.clone(), var_name.clone()), vg);
                var_guid_to_pair.insert(vg, (col_name.clone(), var_name.clone()));
                let canonical_tok = format!("{col_name}/{var_name}");
                var_guid_to_token.insert(vg, canonical_tok.clone());
                let info = (vg, var_def.var_type);
                var_token_to_info.insert(canonical_tok, info);
                var_token_to_info.insert(format!("{col_name}.{var_name}"), info);
                if var_name.contains('/') {
                    var_token_to_info
                        .entry(format!("{col_name}.{}", var_name.replace('/', ".")))
                        .or_insert(info);
                }
                var_short_to_info
                    .entry(var_name.clone())
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(info));
            }
        }

        for style_name in doc.styles.keys() {
            let sg = preserved
                .and_then(|p| {
                    p.resource_guids
                        .get(&format!("style:{style_name}"))
                        .copied()
                })
                .unwrap_or_else(|| alloc.alloc_deterministic(&format!("style:{style_name}"), 2));
            style_name_to_guid.insert(style_name.clone(), sg);
            style_guid_to_name.insert(sg, style_name.clone());
        }

        let mut guid_to_node_id: BTreeMap<WireGuid, NodeId> = BTreeMap::new();
        for (nid, &g) in &node_id_to_guid {
            guid_to_node_id.entry(g).or_insert_with(|| nid.clone());
        }

        let mut raw_grid_parent_col_guids: BTreeMap<WireGuid, Vec<WireGuid>> = BTreeMap::new();
        let mut raw_grid_parent_row_guids: BTreeMap<WireGuid, Vec<WireGuid>> = BTreeMap::new();
        let mut raw_grid_parent_col_index: BTreeMap<WireGuid, BTreeMap<WireGuid, u32>> =
            BTreeMap::new();
        let mut raw_grid_parent_row_index: BTreeMap<WireGuid, BTreeMap<WireGuid, u32>> =
            BTreeMap::new();
        if let Some(p) = preserved {
            for (&raw_guid, raw_val) in &p.raw_node_changes {
                let Some(raw_json) = primary_raw_nc(raw_val) else {
                    continue;
                };
                let cols = extract_grid_track_guids_from_json(raw_json, "gridColumns");
                if !cols.is_empty() {
                    let idx_map: BTreeMap<WireGuid, u32> = cols
                        .iter()
                        .enumerate()
                        .map(|(i, &g)| (g, (i + 1) as u32))
                        .collect();
                    raw_grid_parent_col_index.insert(raw_guid, idx_map);
                    raw_grid_parent_col_guids.insert(raw_guid, cols);
                }
                let rows = extract_grid_track_guids_from_json(raw_json, "gridRows");
                if !rows.is_empty() {
                    let idx_map: BTreeMap<WireGuid, u32> = rows
                        .iter()
                        .enumerate()
                        .map(|(i, &g)| (g, (i + 1) as u32))
                        .collect();
                    raw_grid_parent_row_index.insert(raw_guid, idx_map);
                    raw_grid_parent_row_guids.insert(raw_guid, rows);
                }
            }
        }

        let empty_wire_to_sha256: BTreeMap<String, String> = BTreeMap::new();
        let wire_to_sha256 = preserved.map_or(&empty_wire_to_sha256, |p| &p.asset_wire_to_sha256);

        let proj_ctx = NodeProjectionCtx {
            guid_to_node_id: &guid_to_node_id,
            col_guid_to_name: &col_guid_to_name,
            mode_guid_to_id: &mode_guid_to_id,
            var_guid_to_token: &var_guid_to_token,
            style_guid_to_name: &style_guid_to_name,
            wire_to_sha256,
            grid_parent_row_index: &raw_grid_parent_row_index,
            grid_parent_col_index: &raw_grid_parent_col_index,
        };

        let resolve_var_guid = |tok: &str| -> Option<(WireGuid, VariableType)> {
            let trimmed = tok
                .strip_prefix('$')
                .or_else(|| tok.strip_prefix('@'))
                .unwrap_or(tok);
            if let Some(&info) = var_token_to_info.get(trimmed) {
                return Some(info);
            }
            if let Some((col, rest)) = trimmed.split_once('.')
                && let Some(&info) = var_token_to_info.get(&format!("{col}/{rest}"))
            {
                return Some(info);
            }
            if let Some(Some(info)) = var_short_to_info.get(trimmed) {
                return Some(*info);
            }
            if let Some((s, l)) = trimmed.split_once(':')
                && let (Ok(sid), Ok(lid)) = (s.parse::<u32>(), l.parse::<u32>())
            {
                return Some((WireGuid::new(sid, lid), VariableType::Float));
            }
            None
        };

        let (mut blobs, mut blobs_reservation) = BlobTable::new(preserved, budget)?;
        let mut node_changes: Vec<KiwiValue> = Vec::new();
        let mut emitted_guids: BTreeSet<WireGuid> = BTreeSet::new();
        let invalidated_set = prepared.map(|p| &p.invalidated_nodes);
        let empty_fonts = BTreeMap::new();
        let font_faces = prepared.map_or(&empty_fonts, |p| &p.font_faces);

        // 1. DOCUMENT NodeChange
        if let Some(p) = preserved
            && let Some(raw_json) = p.raw_node_changes.get(&doc_guid).and_then(primary_raw_nc)
            && document_matches_raw_nc(doc, raw_json)
            && let Some(raw_nc) = raw_node_change_for(schema, preserved, doc_guid)
        {
            emit_raw_records_for_guid(schema, preserved, doc_guid, raw_nc, &mut node_changes);
            emitted_guids.insert(doc_guid);
        } else {
            let mut nc = BTreeMap::new();
            nc.insert("guid".to_owned(), guid_to_kiwi(doc_guid));
            nc.insert("phase".to_owned(), KiwiValue::enum_named("CREATED"));
            nc.insert("type".to_owned(), KiwiValue::enum_named("DOCUMENT"));
            nc.insert(
                "name".to_owned(),
                KiwiValue::String(if doc.name.is_empty() {
                    "Document".to_owned()
                } else {
                    doc.name.clone()
                }),
            );
            nc.insert("visible".to_owned(), KiwiValue::Bool(true));
            nc.insert("opacity".to_owned(), KiwiValue::Float(1.0));
            nc.insert(
                "transform".to_owned(),
                matrix_to_kiwi(Transform2D::identity()),
            );
            nc.insert("strokeWeight".to_owned(), KiwiValue::Float(1.0));
            nc.insert("strokeAlign".to_owned(), KiwiValue::enum_named("CENTER"));
            nc.insert("strokeJoin".to_owned(), KiwiValue::enum_named("MITER"));
            nc.insert(
                "documentColorProfile".to_owned(),
                KiwiValue::enum_named(match doc.color_profile {
                    DocumentColorProfile::DisplayP3 => "DISPLAY_P3",
                    DocumentColorProfile::Srgb => "SRGB",
                }),
            );
            let doc_plugins = preserved
                .and_then(|p| p.plugin_data.get(&doc_guid))
                .cloned()
                .unwrap_or_default();
            emit_plugin_and_shared_data(
                &mut nc,
                doc_plugins,
                preserved.and_then(|p| p.shared_plugin_data.get(&doc_guid)),
                schema,
            );
            apply_preserved_unmodeled(&mut nc, preserved, doc_guid, false, schema);
            emit_raw_records_for_guid(
                schema,
                preserved,
                doc_guid,
                KiwiValue::Object(nc),
                &mut node_changes,
            );
            emitted_guids.insert(doc_guid);
        }

        // 2. Pages (CANVAS) and their scene subtrees.
        let keep_raw_page_positions =
            pages_raw_positions_valid(&effective_pages, doc_guid, &page_id_to_guid, preserved);
        let mut emitted_nodes: BTreeSet<NodeId> = BTreeSet::new();
        let mut grid_col_track_guids: BTreeMap<NodeId, Vec<WireGuid>> = BTreeMap::new();
        let mut grid_row_track_guids: BTreeMap<NodeId, Vec<WireGuid>> = BTreeMap::new();
        for (page_idx, page) in effective_pages.iter().enumerate() {
            let page_guid = page_id_to_guid[&page.id];
            if let Some(p) = preserved
                && let Some(raw_json) = p.raw_node_changes.get(&page_guid).and_then(primary_raw_nc)
                && page_matches_raw_nc(page, raw_json)
                && let Some(mut raw_nc) = raw_node_change_for(schema, preserved, page_guid)
            {
                if !keep_raw_page_positions {
                    set_parent_index_on_nc(&mut raw_nc, doc_guid, fractional_position(page_idx));
                }
                emit_raw_records_for_guid(schema, preserved, page_guid, raw_nc, &mut node_changes);
                emitted_guids.insert(page_guid);
            } else {
                let mut nc = BTreeMap::new();
                nc.insert("guid".to_owned(), guid_to_kiwi(page_guid));
                nc.insert("phase".to_owned(), KiwiValue::enum_named("CREATED"));
                let page_pos = if keep_raw_page_positions
                    && let Some(raw_pos) = preserved
                        .and_then(|p| p.raw_node_changes.get(&page_guid))
                        .and_then(primary_raw_nc)
                        .and_then(raw_parent_pos_from_json)
                {
                    raw_pos.to_owned()
                } else {
                    fractional_position(page_idx)
                };
                let mut pi = BTreeMap::new();
                pi.insert("guid".to_owned(), guid_to_kiwi(doc_guid));
                pi.insert("position".to_owned(), KiwiValue::String(page_pos));
                nc.insert("parentIndex".to_owned(), KiwiValue::Object(pi));
                nc.insert("type".to_owned(), KiwiValue::enum_named("CANVAS"));
                nc.insert("name".to_owned(), KiwiValue::String(page.name.clone()));
                nc.insert("visible".to_owned(), KiwiValue::Bool(true));
                nc.insert("opacity".to_owned(), KiwiValue::Float(1.0));
                nc.insert(
                    "transform".to_owned(),
                    matrix_to_kiwi(Transform2D::identity()),
                );
                nc.insert("strokeWeight".to_owned(), KiwiValue::Float(1.0));
                nc.insert("strokeAlign".to_owned(), KiwiValue::enum_named("CENTER"));
                nc.insert("strokeJoin".to_owned(), KiwiValue::enum_named("MITER"));
                if let Some(bg) = page.background {
                    nc.insert("backgroundColor".to_owned(), color_to_kiwi(bg));
                    nc.insert("backgroundOpacity".to_owned(), KiwiValue::Float(bg.a));
                    nc.insert("backgroundEnabled".to_owned(), KiwiValue::Bool(true));
                }
                let page_plugins = preserved
                    .and_then(|p| p.plugin_data.get(&page_guid))
                    .cloned()
                    .unwrap_or_default();
                emit_plugin_and_shared_data(
                    &mut nc,
                    page_plugins,
                    preserved.and_then(|p| p.shared_plugin_data.get(&page_guid)),
                    schema,
                );
                apply_preserved_unmodeled(&mut nc, preserved, page_guid, false, schema);
                if !nc.contains_key("pageType") {
                    nc.insert("pageType".to_owned(), KiwiValue::enum_named("DESIGN"));
                }
                emit_raw_records_for_guid(
                    schema,
                    preserved,
                    page_guid,
                    KiwiValue::Object(nc),
                    &mut node_changes,
                );
                emitted_guids.insert(page_guid);
            }

            let roots: Vec<NodeId> = if !page.root_children.is_empty() {
                page.root_children.clone()
            } else if let Some(page_rec) = doc.nodes.get(&page.id) {
                page_rec.children.clone()
            } else {
                Vec::new()
            };
            let keep_root_positions =
                children_raw_positions_valid(&roots, page_guid, &node_id_to_guid, preserved);

            let mut stack: Vec<ExportStackItem> = Vec::new();
            for (idx, child_id) in roots.iter().enumerate().rev() {
                stack.push(ExportStackItem {
                    nid: child_id.clone(),
                    parent_guid: page_guid,
                    parent_node_id: None,
                    parent_occ: None,
                    parent_world_origin: (0.0, 0.0),
                    parent_resized: (false, false),
                    sibling_idx: idx,
                    keep_raw_positions: keep_root_positions,
                });
            }

            while let Some(item) = stack.pop() {
                let nid = item.nid;
                let parent_guid = item.parent_guid;
                let parent_node_id = item.parent_node_id;
                let sibling_idx = item.sibling_idx;
                if !emitted_nodes.insert(nid.clone()) {
                    continue;
                }
                let Some(node) = doc.nodes.get(&nid) else {
                    continue;
                };
                if matches!(node.kind, NodeKind::Document | NodeKind::Canvas) {
                    continue;
                }
                let guid = node_id_to_guid[&nid];
                let occ_id = match &item.parent_occ {
                    Some(parent_occ) => parent_occ.child(nid.as_str()),
                    None => OccurrenceId::new(nid.as_str()),
                };
                let compiled_geom = find_compiled_geometry(&occ_id, node, prepared);
                let is_invalidated = invalidated_set.is_some_and(|set| set.contains(&nid));
                let parent_node = parent_node_id.as_ref().and_then(|pid| doc.nodes.get(pid));
                let parent_stack_mode =
                    parent_node
                        .and_then(|p| p.auto_layout.as_ref())
                        .and_then(|al| match al.mode {
                            LayoutMode::Horizontal => Some("HORIZONTAL"),
                            LayoutMode::Vertical => Some("VERTICAL"),
                            LayoutMode::Grid => Some("GRID"),
                            LayoutMode::None => None,
                        });

                let (parent_x, parent_y) = item.parent_world_origin;
                let raw_nc_opt = raw_node_change_for(schema, preserved, guid);
                let raw_size_opt = raw_nc_opt
                    .as_ref()
                    .and_then(|raw| raw.field("size").and_then(vector_from_kiwi))
                    .or_else(|| {
                        preserved
                            .and_then(|p| p.saved_geometry.get(&guid))
                            .map(|sg| (sg.size_x, sg.size_y))
                    });
                let raw_tf_opt = raw_nc_opt
                    .as_ref()
                    .and_then(|raw| raw.field("transform").and_then(matrix_from_kiwi))
                    .or_else(|| {
                        preserved
                            .and_then(|p| p.saved_geometry.get(&guid))
                            .map(|sg| sg.transform)
                    });
                let text_raw_shaping_matches = node.text.is_some()
                    && parent_stack_mode.is_none()
                    && raw_nc_opt.as_ref().is_some_and(|raw| {
                        text_shaping_matches_raw_nc(node, raw, &var_guid_to_token, wire_to_sha256)
                    });
                let compiled_layout_matches_raw = match (compiled_geom, raw_size_opt, raw_tf_opt) {
                    (Some(cg), Some((raw_w, raw_h)), Some(raw_tf)) => {
                        let (auto_w_unconstrained, auto_h_unconstrained) = if let Some(text) =
                            &node.text
                            && !node.is_artboard
                            && text_raw_shaping_matches
                        {
                            (
                                (text.auto_resize == TextAutoResize::WidthAndHeight
                                    || node.layout_sizing_h == SizingMode::Hug)
                                    && !(item.parent_resized.0
                                        && matches!(
                                            node.constraints.horizontal,
                                            ConstraintAxis::Stretch | ConstraintAxis::Scale
                                        )),
                                (matches!(
                                    text.auto_resize,
                                    TextAutoResize::WidthAndHeight | TextAutoResize::Height
                                ) || node.layout_sizing_v == SizingMode::Hug)
                                    && !(item.parent_resized.1
                                        && matches!(
                                            node.constraints.vertical,
                                            ConstraintAxis::Stretch | ConstraintAxis::Scale
                                        )),
                            )
                        } else {
                            (false, false)
                        };
                        let width_matches =
                            auto_w_unconstrained || (cg.layout.width - raw_w).abs() <= 1e-3;
                        let height_matches =
                            auto_h_unconstrained || (cg.layout.height - raw_h).abs() <= 1e-3;
                        let rel_x = cg.layout.x - parent_x;
                        let rel_y = cg.layout.y - parent_y;
                        let check_w = if auto_w_unconstrained {
                            raw_w
                        } else {
                            cg.layout.width
                        };
                        let check_h = if auto_h_unconstrained {
                            raw_h
                        } else {
                            cg.layout.height
                        };
                        let compiled_tf =
                            compose_export_transform(node, rel_x, rel_y, check_w, check_h);
                        let tf_matches = (compiled_tf.m00 - raw_tf.m00).abs() <= 1e-3
                            && (compiled_tf.m01 - raw_tf.m01).abs() <= 1e-3
                            && (compiled_tf.m02 - raw_tf.m02).abs() <= 1e-3
                            && (compiled_tf.m10 - raw_tf.m10).abs() <= 1e-3
                            && (compiled_tf.m11 - raw_tf.m11).abs() <= 1e-3
                            && (compiled_tf.m12 - raw_tf.m12).abs() <= 1e-3;
                        width_matches && height_matches && tf_matches
                    }
                    (Some(_), None, _) | (Some(_), _, None) if raw_nc_opt.is_some() => false,
                    _ => true,
                };
                let matches_raw = if !is_invalidated
                    && compiled_layout_matches_raw
                    && let Some(raw_nc) = raw_nc_opt.as_ref()
                {
                    let raw_parent_guid = raw_nc
                        .field("parentIndex")
                        .and_then(|pi| pi.field("guid"))
                        .and_then(guid_from_kiwi)
                        .or(Some(parent_guid));
                    let mut raw_match_vec_res = budget.try_reserve(0)?;
                    let mut projected = project_node_record_from_nc(
                        raw_nc,
                        guid,
                        nid.clone(),
                        parent_node_id.clone(),
                        raw_parent_guid,
                        parent_stack_mode,
                        false,
                        String::new(),
                        Vec::new(),
                        &proj_ctx,
                        BlobBytesLookup::Owned(&blobs.blobs),
                        budget,
                        &mut raw_match_vec_res,
                    )?;
                    canonicalize_node_for_raw_match(
                        &mut projected,
                        &resolve_var_guid,
                        &var_guid_to_token,
                        wire_to_sha256,
                    );
                    let mut current = node.clone();
                    canonicalize_node_for_raw_match(
                        &mut current,
                        &resolve_var_guid,
                        &var_guid_to_token,
                        wire_to_sha256,
                    );
                    projected == current
                } else {
                    false
                };
                let is_modified = is_invalidated || (raw_nc_opt.is_some() && !matches_raw);

                if matches_raw && let Some(mut raw_nc) = raw_nc_opt {
                    let raw_parent_guid = raw_nc
                        .field("parentIndex")
                        .and_then(|pi| pi.field("guid"))
                        .and_then(guid_from_kiwi);
                    if !item.keep_raw_positions || raw_parent_guid != Some(parent_guid) {
                        set_parent_index_on_nc(
                            &mut raw_nc,
                            parent_guid,
                            fractional_position(sibling_idx),
                        );
                    }
                    let old_parent_cols = raw_parent_guid
                        .and_then(|pg| raw_grid_parent_col_guids.get(&pg))
                        .map_or(&[][..], Vec::as_slice);
                    let old_parent_rows = raw_parent_guid
                        .and_then(|pg| raw_grid_parent_row_guids.get(&pg))
                        .map_or(&[][..], Vec::as_slice);
                    reconcile_grid_anchors_on_nc(
                        &mut raw_nc,
                        node,
                        parent_node_id.as_ref(),
                        &grid_col_track_guids,
                        &grid_row_track_guids,
                        old_parent_cols,
                        old_parent_rows,
                    );
                    if node
                        .auto_layout
                        .as_ref()
                        .is_some_and(|al| al.mode == LayoutMode::Grid)
                    {
                        let col_guids = extract_grid_track_guids(&raw_nc, "gridColumns");
                        if !col_guids.is_empty() {
                            grid_col_track_guids.insert(nid.clone(), col_guids);
                        }
                        let row_guids = extract_grid_track_guids(&raw_nc, "gridRows");
                        if !row_guids.is_empty() {
                            grid_row_track_guids.insert(nid.clone(), row_guids);
                        }
                    }
                    emit_raw_records_for_guid(schema, preserved, guid, raw_nc, &mut node_changes);
                    emitted_guids.insert(guid);
                    let next_parent_world_origin = match compiled_geom {
                        Some(cg) => (cg.layout.x, cg.layout.y),
                        None => (
                            item.parent_world_origin.0 + node.transform.m02,
                            item.parent_world_origin.1 + node.transform.m12,
                        ),
                    };
                    let keep_child_positions = children_raw_positions_valid(
                        &node.children,
                        guid,
                        &node_id_to_guid,
                        preserved,
                    );
                    for (cidx, child_id) in node.children.iter().enumerate().rev() {
                        stack.push(ExportStackItem {
                            nid: child_id.clone(),
                            parent_guid: guid,
                            parent_node_id: Some(nid.clone()),
                            parent_occ: Some(occ_id.clone()),
                            parent_world_origin: next_parent_world_origin,
                            parent_resized: (false, false),
                            sibling_idx: cidx,
                            keep_raw_positions: keep_child_positions,
                        });
                    }
                    continue;
                }

                let mut nc = BTreeMap::new();
                nc.insert("guid".to_owned(), guid_to_kiwi(guid));
                nc.insert("phase".to_owned(), KiwiValue::enum_named("CREATED"));

                let pos_key = if item.keep_raw_positions
                    && let Some(raw_pos) = preserved
                        .and_then(|p| p.raw_node_changes.get(&guid))
                        .and_then(primary_raw_nc)
                        .and_then(raw_parent_pos_from_json)
                {
                    raw_pos.to_owned()
                } else if item.keep_raw_positions && !node.order_key.is_empty() {
                    node.order_key.clone()
                } else {
                    fractional_position(sibling_idx)
                };
                let mut pi = BTreeMap::new();
                pi.insert("guid".to_owned(), guid_to_kiwi(parent_guid));
                pi.insert("position".to_owned(), KiwiValue::String(pos_key));
                nc.insert("parentIndex".to_owned(), KiwiValue::Object(pi));

                let wire_type = match node.kind {
                    NodeKind::Document => "DOCUMENT",
                    NodeKind::Canvas => "CANVAS",
                    NodeKind::Section => "SECTION",
                    NodeKind::Frame | NodeKind::Group | NodeKind::ComponentSet => "FRAME",
                    NodeKind::Rectangle | NodeKind::Image => "RECTANGLE",
                    NodeKind::RoundedRectangle => "ROUNDED_RECTANGLE",
                    NodeKind::Ellipse => "ELLIPSE",
                    NodeKind::Line => "LINE",
                    NodeKind::Polygon => "REGULAR_POLYGON",
                    NodeKind::Star => "STAR",
                    NodeKind::Vector | NodeKind::Icon => "VECTOR",
                    NodeKind::BooleanOperation => "BOOLEAN_OPERATION",
                    NodeKind::Text => "TEXT",
                    NodeKind::TextPath => "TEXT_PATH",
                    NodeKind::Component => "SYMBOL",
                    NodeKind::Instance => "INSTANCE",
                };
                nc.insert("type".to_owned(), KiwiValue::enum_named(wire_type));
                if node.kind == NodeKind::Group {
                    nc.insert("resizeToFit".to_owned(), KiwiValue::Bool(true));
                }
                if node.kind == NodeKind::ComponentSet {
                    nc.insert("isStateGroup".to_owned(), KiwiValue::Bool(true));
                }

                nc.insert("name".to_owned(), KiwiValue::String(node.name.clone()));
                if !node.visible || !should_omit_default(preserved, guid, is_invalidated, "visible")
                {
                    nc.insert("visible".to_owned(), KiwiValue::Bool(node.visible));
                }
                if node.locked
                    || (!is_invalidated
                        && preserved
                            .and_then(|p| p.node_field_presence.get(&guid))
                            .is_some_and(|m| m.present_fields.contains("locked")))
                {
                    nc.insert("locked".to_owned(), KiwiValue::Bool(node.locked));
                }
                if (node.opacity - 1.0).abs() > 1e-6
                    || !should_omit_default(preserved, guid, is_invalidated, "opacity")
                {
                    nc.insert("opacity".to_owned(), KiwiValue::Float(node.opacity));
                }
                if node.blend_mode != BlendMode::PassThrough
                    || (!is_invalidated
                        && preserved
                            .and_then(|p| p.node_field_presence.get(&guid))
                            .is_some_and(|m| m.present_fields.contains("blendMode")))
                {
                    nc.insert(
                        "blendMode".to_owned(),
                        KiwiValue::enum_named(blend_mode_to_wire(node.blend_mode)),
                    );
                }

                // Geometry: prefer PreparedRenderData when modified or newly authored without saved geometry.
                let text_shaping_unchanged =
                    compiled_layout_matches_raw && (!is_modified || text_raw_shaping_matches);
                let expected_transform = compose_export_transform(
                    node,
                    node.transform.m02,
                    node.transform.m12,
                    node.width,
                    node.height,
                );
                let use_compiled_geom = compiled_geom.is_some()
                    && (!compiled_layout_matches_raw
                        || (is_modified && !(node.text.is_some() && text_shaping_unchanged))
                        || preserved
                            .and_then(|p| p.saved_geometry.get(&guid))
                            .is_none());
                let (out_w, out_h, out_transform) =
                    if use_compiled_geom && let Some(cg) = compiled_geom {
                        let rel_x = cg.layout.x - parent_x;
                        let rel_y = cg.layout.y - parent_y;
                        (
                            cg.layout.width,
                            cg.layout.height,
                            compose_export_transform(
                                node,
                                rel_x,
                                rel_y,
                                cg.layout.width,
                                cg.layout.height,
                            ),
                        )
                    } else if (!is_modified || text_shaping_unchanged)
                        && let Some(saved) = preserved.and_then(|p| p.saved_geometry.get(&guid))
                        && (saved.size_x - node.width).abs() < 1e-4
                        && (saved.size_y - node.height).abs() < 1e-4
                        && transforms_approx_eq(saved.transform, expected_transform)
                    {
                        (saved.size_x, saved.size_y, saved.transform)
                    } else {
                        (node.width, node.height, expected_transform)
                    };
                nc.insert("size".to_owned(), vector_to_kiwi(out_w, out_h));
                nc.insert("transform".to_owned(), matrix_to_kiwi(out_transform));

                if node.kind != NodeKind::Vector {
                    let disabled = !node.clips_content;
                    if !disabled
                        || !should_omit_default(
                            preserved,
                            guid,
                            is_invalidated,
                            "frameMaskDisabled",
                        )
                    {
                        nc.insert("frameMaskDisabled".to_owned(), KiwiValue::Bool(disabled));
                    }
                }

                if node.is_mask {
                    nc.insert("mask".to_owned(), KiwiValue::Bool(true));
                    let mtype = match node.mask_kind.unwrap_or(MaskKind::Alpha) {
                        MaskKind::Alpha => "ALPHA",
                        MaskKind::Vector => "OUTLINE",
                        MaskKind::Luminance => "LUMINANCE",
                    };
                    nc.insert("maskType".to_owned(), KiwiValue::enum_named(mtype));
                }

                if node.constraints.horizontal != ConstraintAxis::Min {
                    nc.insert(
                        "horizontalConstraint".to_owned(),
                        KiwiValue::enum_named(constraint_to_wire(node.constraints.horizontal)),
                    );
                }
                if node.constraints.vertical != ConstraintAxis::Min {
                    nc.insert(
                        "verticalConstraint".to_owned(),
                        KiwiValue::enum_named(constraint_to_wire(node.constraints.vertical)),
                    );
                }

                // Corner radii
                let r = node.corner_radii;
                let any_r = r.top_left > 0.0
                    || r.top_right > 0.0
                    || r.bottom_right > 0.0
                    || r.bottom_left > 0.0;
                if any_r {
                    let uniform = (r.top_left - r.top_right).abs() < 1e-5
                        && (r.top_left - r.bottom_right).abs() < 1e-5
                        && (r.top_left - r.bottom_left).abs() < 1e-5;
                    nc.insert("cornerRadius".to_owned(), KiwiValue::Float(r.top_left));
                    if !uniform {
                        nc.insert(
                            "rectangleCornerRadiiIndependent".to_owned(),
                            KiwiValue::Bool(true),
                        );
                        nc.insert(
                            "rectangleTopLeftCornerRadius".to_owned(),
                            KiwiValue::Float(r.top_left),
                        );
                        nc.insert(
                            "rectangleTopRightCornerRadius".to_owned(),
                            KiwiValue::Float(r.top_right),
                        );
                        nc.insert(
                            "rectangleBottomRightCornerRadius".to_owned(),
                            KiwiValue::Float(r.bottom_right),
                        );
                        nc.insert(
                            "rectangleBottomLeftCornerRadius".to_owned(),
                            KiwiValue::Float(r.bottom_left),
                        );
                    }
                }
                if node.corner_smoothing > 0.0 {
                    nc.insert(
                        "cornerSmoothing".to_owned(),
                        KiwiValue::Float(node.corner_smoothing),
                    );
                }

                // Fills (synthesize solid paint for text default_style.color or image_asset when fills is empty)
                let mut effective_fills = node.fills.clone();
                if effective_fills.is_empty()
                    && let Some(t) = &node.text
                    && let Some(color) = t.default_style.color
                {
                    effective_fills.push(Paint {
                        visible: true,
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        kind: PaintKind::Solid {
                            color,
                            token_ref: t.default_style.color_token.clone(),
                        },
                    });
                }
                if effective_fills.is_empty()
                    && node.kind == NodeKind::Image
                    && let Some(asset_hash) = &node.image_asset
                {
                    effective_fills.push(Paint {
                        visible: true,
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        kind: PaintKind::Image {
                            asset_hash: asset_hash.clone(),
                            scale_mode: ImageScaleMode::Fill,
                            image_transform: None,
                            scaling_factor: 1.0,
                            filters: None,
                        },
                    });
                }
                if !effective_fills.is_empty() {
                    let paints: Vec<KiwiValue> = effective_fills
                        .iter()
                        .map(|p| paint_to_kiwi(p, schema, &resolve_var_guid, &sha256_to_wire))
                        .collect();
                    nc.insert("fillPaints".to_owned(), KiwiValue::Array(paints));
                }

                // Strokes
                if !node.strokes.is_empty() {
                    let first = &node.strokes[0];
                    let spaints: Vec<KiwiValue> = node
                        .strokes
                        .iter()
                        .map(|s| {
                            paint_to_kiwi(&s.paint, schema, &resolve_var_guid, &sha256_to_wire)
                        })
                        .collect();
                    nc.insert("strokePaints".to_owned(), KiwiValue::Array(spaints));
                    nc.insert("strokeWeight".to_owned(), KiwiValue::Float(first.weight));
                    nc.insert(
                        "strokeAlign".to_owned(),
                        KiwiValue::enum_named(stroke_align_to_wire(first.align)),
                    );
                    if first.cap != StrokeCap::None {
                        nc.insert(
                            "strokeCap".to_owned(),
                            KiwiValue::enum_named(stroke_cap_to_wire(first.cap)),
                        );
                    }
                    nc.insert(
                        "strokeJoin".to_owned(),
                        KiwiValue::enum_named(stroke_join_to_wire(first.join)),
                    );
                    if (first.miter_limit - 4.0).abs() > 1e-5 {
                        nc.insert("miterLimit".to_owned(), KiwiValue::Float(first.miter_limit));
                    }
                    if !first.dash_pattern.is_empty() {
                        nc.insert(
                            "dashPattern".to_owned(),
                            KiwiValue::Array(
                                first
                                    .dash_pattern
                                    .iter()
                                    .copied()
                                    .map(KiwiValue::Float)
                                    .collect(),
                            ),
                        );
                    }
                } else {
                    if !should_omit_default(preserved, guid, is_invalidated, "strokeAlign") {
                        nc.insert("strokeAlign".to_owned(), KiwiValue::enum_named("INSIDE"));
                    }
                    if !should_omit_default(preserved, guid, is_invalidated, "strokeJoin") {
                        nc.insert("strokeJoin".to_owned(), KiwiValue::enum_named("MITER"));
                    }
                }
                if let Some(sw) = node.stroke_weights {
                    nc.insert(
                        "borderStrokeWeightsIndependent".to_owned(),
                        KiwiValue::Bool(true),
                    );
                    nc.insert("borderTopWeight".to_owned(), KiwiValue::Float(sw.top));
                    nc.insert("borderRightWeight".to_owned(), KiwiValue::Float(sw.right));
                    nc.insert("borderBottomWeight".to_owned(), KiwiValue::Float(sw.bottom));
                    nc.insert("borderLeftWeight".to_owned(), KiwiValue::Float(sw.left));
                }

                // Effects
                if !node.effects.is_empty() {
                    let effs: Vec<KiwiValue> = node
                        .effects
                        .iter()
                        .map(|e| effect_to_kiwi(e, schema))
                        .collect();
                    nc.insert("effects".to_owned(), KiwiValue::Array(effs));
                }

                // Auto-layout container fields
                if let Some(al) = &node.auto_layout
                    && al.mode != LayoutMode::None
                {
                    let mode_wire = match al.mode {
                        LayoutMode::Horizontal => "HORIZONTAL",
                        LayoutMode::Vertical => "VERTICAL",
                        LayoutMode::Grid => "GRID",
                        LayoutMode::None => "NONE",
                    };
                    nc.insert("stackMode".to_owned(), KiwiValue::enum_named(mode_wire));
                    nc.insert("stackSpacing".to_owned(), KiwiValue::Float(al.gap));
                    nc.insert(
                        "stackVerticalPadding".to_owned(),
                        KiwiValue::Float(al.padding.top),
                    );
                    nc.insert(
                        "stackHorizontalPadding".to_owned(),
                        KiwiValue::Float(al.padding.left),
                    );
                    nc.insert(
                        "stackPaddingBottom".to_owned(),
                        KiwiValue::Float(al.padding.bottom),
                    );
                    nc.insert(
                        "stackPaddingRight".to_owned(),
                        KiwiValue::Float(al.padding.right),
                    );
                    let (prim_sizing, counter_sizing) = match al.mode {
                        LayoutMode::Horizontal => (node.layout_sizing_h, node.layout_sizing_v),
                        LayoutMode::Vertical => (node.layout_sizing_v, node.layout_sizing_h),
                        LayoutMode::Grid | LayoutMode::None => {
                            (SizingMode::Fixed, SizingMode::Fixed)
                        }
                    };
                    nc.insert(
                        "stackPrimarySizing".to_owned(),
                        KiwiValue::enum_named(sizing_to_wire(prim_sizing)),
                    );
                    nc.insert(
                        "stackCounterSizing".to_owned(),
                        KiwiValue::enum_named(sizing_to_wire(counter_sizing)),
                    );
                    nc.insert(
                        "stackPrimaryAlignItems".to_owned(),
                        KiwiValue::enum_named(justify_to_wire(al.justify)),
                    );
                    nc.insert(
                        "stackCounterAlignItems".to_owned(),
                        KiwiValue::enum_named(align_to_stack_align_wire(al.align_items)),
                    );
                    if al.wrap {
                        nc.insert("stackWrap".to_owned(), KiwiValue::enum_named("WRAP"));
                    }
                    if let Some(cs) = al.counter_axis_spacing {
                        nc.insert("stackCounterSpacing".to_owned(), KiwiValue::Float(cs));
                    } else if al.wrap
                        || !should_omit_default(
                            preserved,
                            guid,
                            is_invalidated,
                            "stackCounterSpacing",
                        )
                    {
                        nc.insert("stackCounterSpacing".to_owned(), KiwiValue::Float(f32::NAN));
                    }
                    if let Some(ac) = al.align_content {
                        let wire_ac = match ac {
                            Align::Stretch => "STRETCH",
                            Align::SpaceBetween => "SPACE_BETWEEN",
                            _ => "AUTO",
                        };
                        nc.insert(
                            "stackCounterAlignContent".to_owned(),
                            KiwiValue::enum_named(wire_ac),
                        );
                    }
                    if al.reverse_z_index {
                        nc.insert("stackReverseZIndex".to_owned(), KiwiValue::Bool(true));
                    }
                    if al.strokes_included_in_layout
                        || !should_omit_default(preserved, guid, is_invalidated, "bordersTakeSpace")
                    {
                        nc.insert(
                            "bordersTakeSpace".to_owned(),
                            KiwiValue::Bool(al.strokes_included_in_layout),
                        );
                    }
                    if al.mode == LayoutMode::Grid {
                        nc.insert("gridColumnGap".to_owned(), KiwiValue::Float(al.gap));
                        nc.insert(
                            "gridRowGap".to_owned(),
                            KiwiValue::Float(al.counter_axis_spacing.unwrap_or(al.gap)),
                        );
                        let existing_col_guids = raw_grid_parent_col_guids
                            .get(&guid)
                            .map_or(&[][..], Vec::as_slice);
                        let existing_row_guids = raw_grid_parent_row_guids
                            .get(&guid)
                            .map_or(&[][..], Vec::as_slice);
                        if !al.grid_columns.is_empty() {
                            let (col_guids, col_pos, col_sizing) = build_grid_tracks_kiwi(
                                &al.grid_columns,
                                "grid-col",
                                &nid,
                                existing_col_guids,
                                &mut alloc,
                            );
                            grid_col_track_guids.insert(nid.clone(), col_guids);
                            nc.insert("gridColumns".to_owned(), col_pos);
                            nc.insert("gridColumnsSizing".to_owned(), col_sizing);
                        }
                        if !al.grid_rows.is_empty() {
                            let (row_guids, row_pos, row_sizing) = build_grid_tracks_kiwi(
                                &al.grid_rows,
                                "grid-row",
                                &nid,
                                existing_row_guids,
                                &mut alloc,
                            );
                            grid_row_track_guids.insert(nid.clone(), row_guids);
                            nc.insert("gridRows".to_owned(), row_pos);
                            nc.insert("gridRowsSizing".to_owned(), row_sizing);
                        }
                    }
                }

                // Auto-layout child fields (including inherited cross-axis STRETCH from parent)
                if node.layout_positioning_absolute {
                    nc.insert(
                        "stackPositioning".to_owned(),
                        KiwiValue::enum_named("ABSOLUTE"),
                    );
                }
                let parent_al = parent_node.and_then(|p| p.auto_layout.as_ref());
                let fill_primary = parent_al.is_some_and(|pal| match pal.mode {
                    LayoutMode::Horizontal => node.layout_sizing_h == SizingMode::Fill,
                    LayoutMode::Vertical => node.layout_sizing_v == SizingMode::Fill,
                    _ => false,
                });
                let grow_val = if node.layout_grow > 0.0 {
                    node.layout_grow
                } else if fill_primary {
                    1.0
                } else {
                    0.0
                };
                if grow_val > 0.0 {
                    nc.insert(
                        "stackChildPrimaryGrow".to_owned(),
                        KiwiValue::Float(grow_val),
                    );
                }
                let fill_counter = parent_al.is_some_and(|pal| match pal.mode {
                    LayoutMode::Horizontal => node.layout_sizing_v == SizingMode::Fill,
                    LayoutMode::Vertical => node.layout_sizing_h == SizingMode::Fill,
                    _ => false,
                });
                let parent_stretches = !node.layout_positioning_absolute
                    && parent_al.is_some_and(|pal| {
                        pal.align_items == Align::Stretch
                            && matches!(pal.mode, LayoutMode::Horizontal | LayoutMode::Vertical)
                    });
                if let Some(a) = node.align_self {
                    nc.insert(
                        "stackChildAlignSelf".to_owned(),
                        KiwiValue::enum_named(align_to_child_align_self_wire(a)),
                    );
                } else if parent_stretches || (fill_counter && !node.layout_positioning_absolute) {
                    nc.insert(
                        "stackChildAlignSelf".to_owned(),
                        KiwiValue::enum_named("STRETCH"),
                    );
                }

                // Size constraints
                if node.min_width.is_some() || node.min_height.is_some() {
                    let mut ov = BTreeMap::new();
                    ov.insert(
                        "value".to_owned(),
                        vector_to_kiwi(
                            node.min_width.unwrap_or(0.0),
                            node.min_height.unwrap_or(0.0),
                        ),
                    );
                    nc.insert("minSize".to_owned(), KiwiValue::Object(ov));
                }
                if node.max_width.is_some() || node.max_height.is_some() {
                    let mut ov = BTreeMap::new();
                    ov.insert(
                        "value".to_owned(),
                        vector_to_kiwi(
                            node.max_width.unwrap_or(f32::INFINITY),
                            node.max_height.unwrap_or(f32::INFINITY),
                        ),
                    );
                    nc.insert("maxSize".to_owned(), KiwiValue::Object(ov));
                }
                if let Some(gp) = node.grid_placement {
                    nc.insert("gridRowSpan".to_owned(), KiwiValue::Uint(gp.row_span));
                    nc.insert("gridColumnSpan".to_owned(), KiwiValue::Uint(gp.col_span));
                    if let Some(row_line) = gp.row
                        && row_line >= 1
                        && let Some(parent_id) = &parent_node_id
                        && let Some(row_guids) = grid_row_track_guids.get(parent_id)
                        && let Some(&row_guid) = row_guids.get((row_line - 1) as usize)
                    {
                        nc.insert("gridRowAnchor".to_owned(), guid_to_kiwi(row_guid));
                    }
                    if let Some(col_line) = gp.col
                        && col_line >= 1
                        && let Some(parent_id) = &parent_node_id
                        && let Some(col_guids) = grid_col_track_guids.get(parent_id)
                        && let Some(&col_guid) = col_guids.get((col_line - 1) as usize)
                    {
                        nc.insert("gridColumnAnchor".to_owned(), guid_to_kiwi(col_guid));
                    }
                }

                // Shape-specific fields
                if let Some(bop) = node.boolean_op {
                    let bop_wire = match bop {
                        BooleanOp::Union => "UNION",
                        BooleanOp::Subtract => "SUBTRACT",
                        BooleanOp::Intersect => "INTERSECT",
                        BooleanOp::Exclude => "XOR",
                    };
                    nc.insert(
                        "booleanOperation".to_owned(),
                        KiwiValue::enum_named(bop_wire),
                    );
                }
                if let Some(arc) = node.ellipse_arc {
                    let mut am = BTreeMap::new();
                    am.insert(
                        "startingAngle".to_owned(),
                        KiwiValue::Float(arc.start_angle),
                    );
                    am.insert("endingAngle".to_owned(), KiwiValue::Float(arc.end_angle));
                    am.insert("innerRadius".to_owned(), KiwiValue::Float(arc.inner_radius));
                    nc.insert("arcData".to_owned(), KiwiValue::Object(am));
                }
                if let Some(sides) = node.polygon_sides {
                    nc.insert("count".to_owned(), KiwiValue::Uint(sides));
                }
                if let Some(inner) = node.star_inner_radius {
                    nc.insert("starInnerScale".to_owned(), KiwiValue::Float(inner));
                }

                // Vector geometry
                if let Some(vec_data) = &node.vector {
                    let emit_vector_network_blob = !vec_data.fill_geometry_blobs.is_empty()
                        || !vec_data.stroke_geometry_blobs.is_empty()
                        || (vec_data.path_commands.is_empty()
                            && vec_data.stroke_path_commands.is_empty()
                            && vec_data.baked_stroke_paths.is_empty());
                    if emit_vector_network_blob && let Some(net_idx) = vec_data.network_blob_index {
                        let mut vd = BTreeMap::new();
                        vd.insert("vectorNetworkBlob".to_owned(), KiwiValue::Uint(net_idx));
                        let norm_size = preserved
                            .and_then(|p| p.raw_node_changes.get(&guid))
                            .and_then(primary_raw_nc)
                            .and_then(|raw| raw.get("vectorData"))
                            .and_then(|raw_vd| raw_vd.get("normalizedSize"))
                            .and_then(|ns| {
                                let x = ns.get("x")?.as_f64()? as f32;
                                let y = ns.get("y")?.as_f64()? as f32;
                                Some((x, y))
                            })
                            .unwrap_or((out_w, out_h));
                        vd.insert(
                            "normalizedSize".to_owned(),
                            vector_to_kiwi(norm_size.0, norm_size.1),
                        );
                        nc.insert("vectorData".to_owned(), KiwiValue::Object(vd));
                    }
                    let normalize_wire_winding = |raw: &str| -> Option<&'static str> {
                        if raw.eq_ignore_ascii_case("odd") || raw.eq_ignore_ascii_case("evenodd") {
                            Some("ODD")
                        } else if raw.eq_ignore_ascii_case("nonzero") {
                            Some("NONZERO")
                        } else {
                            None
                        }
                    };
                    let winding = vec_data
                        .winding_rule
                        .as_deref()
                        .and_then(normalize_wire_winding)
                        .unwrap_or("NONZERO");
                    let rule_for_idx = |i: usize| -> &'static str {
                        vec_data
                            .path_winding_rules
                            .get(i)
                            .and_then(|w| normalize_wire_winding(w.as_str()))
                            .unwrap_or(winding)
                    };
                    let baked_stroke_rule_for_idx = |i: usize| -> &'static str {
                        vec_data
                            .baked_stroke_windings
                            .get(i)
                            .and_then(|w| normalize_wire_winding(w.as_str()))
                            .unwrap_or(winding)
                    };
                    if !vec_data.fill_geometry_blobs.is_empty() {
                        let fg: Vec<KiwiValue> = vec_data
                            .fill_geometry_blobs
                            .iter()
                            .enumerate()
                            .map(|(i, &idx)| {
                                let mut pm = BTreeMap::new();
                                pm.insert(
                                    "windingRule".to_owned(),
                                    KiwiValue::enum_named(rule_for_idx(i)),
                                );
                                pm.insert("commandsBlob".to_owned(), KiwiValue::Uint(idx));
                                KiwiValue::Object(pm)
                            })
                            .collect();
                        nc.insert("fillGeometry".to_owned(), KiwiValue::Array(fg));
                    } else if !vec_data.path_commands.is_empty() {
                        let mut fg = Vec::with_capacity(vec_data.path_commands.len());
                        for (i, cmd) in vec_data.path_commands.iter().enumerate() {
                            let idx = blobs.add(
                                encode_commands_blob(cmd),
                                budget,
                                &mut blobs_reservation,
                            )?;
                            let mut pm = BTreeMap::new();
                            pm.insert(
                                "windingRule".to_owned(),
                                KiwiValue::enum_named(rule_for_idx(i)),
                            );
                            pm.insert("commandsBlob".to_owned(), KiwiValue::Uint(idx));
                            fg.push(KiwiValue::Object(pm));
                        }
                        nc.insert("fillGeometry".to_owned(), KiwiValue::Array(fg));
                    }
                    if !vec_data.stroke_geometry_blobs.is_empty() {
                        let sg: Vec<KiwiValue> = vec_data
                            .stroke_geometry_blobs
                            .iter()
                            .enumerate()
                            .map(|(i, &idx)| {
                                let mut pm = BTreeMap::new();
                                pm.insert(
                                    "windingRule".to_owned(),
                                    KiwiValue::enum_named(baked_stroke_rule_for_idx(i)),
                                );
                                pm.insert("commandsBlob".to_owned(), KiwiValue::Uint(idx));
                                KiwiValue::Object(pm)
                            })
                            .collect();
                        nc.insert("strokeGeometry".to_owned(), KiwiValue::Array(sg));
                    } else if !vec_data.baked_stroke_paths.is_empty() {
                        let mut sg = Vec::with_capacity(vec_data.baked_stroke_paths.len());
                        for (i, cmd) in vec_data.baked_stroke_paths.iter().enumerate() {
                            let idx = blobs.add(
                                encode_commands_blob(cmd),
                                budget,
                                &mut blobs_reservation,
                            )?;
                            let mut pm = BTreeMap::new();
                            pm.insert(
                                "windingRule".to_owned(),
                                KiwiValue::enum_named(baked_stroke_rule_for_idx(i)),
                            );
                            pm.insert("commandsBlob".to_owned(), KiwiValue::Uint(idx));
                            sg.push(KiwiValue::Object(pm));
                        }
                        nc.insert("strokeGeometry".to_owned(), KiwiValue::Array(sg));
                    } else if !vec_data.stroke_path_commands.is_empty() {
                        if let Some((preserved_sg, _preserved_sg_res)) =
                            match_preserved_stroke_geometry(
                                preserved,
                                guid,
                                &blobs,
                                &vec_data.stroke_path_commands,
                                budget,
                            )?
                        {
                            let sg: Vec<KiwiValue> = preserved_sg
                                .into_iter()
                                .map(|(rule, idx)| {
                                    let mut pm = BTreeMap::new();
                                    pm.insert(
                                        "windingRule".to_owned(),
                                        KiwiValue::enum_named(
                                            normalize_wire_winding(&rule).unwrap_or(winding),
                                        ),
                                    );
                                    pm.insert("commandsBlob".to_owned(), KiwiValue::Uint(idx));
                                    KiwiValue::Object(pm)
                                })
                                .collect();
                            nc.insert("strokeGeometry".to_owned(), KiwiValue::Array(sg));
                        } else if let Some(active_stroke) = node.strokes.iter().find(|s| {
                            s.paint.visible
                                && s.paint.opacity > 0.0
                                && s.weight.is_finite()
                                && s.weight > 0.0
                        }) {
                            let mut sg = Vec::with_capacity(vec_data.stroke_path_commands.len());
                            for cmd in &vec_data.stroke_path_commands {
                                let Some(expanded_blob) =
                                    expand_stroke_centerline_to_commands_blob(
                                        cmd,
                                        active_stroke,
                                        budget,
                                    )?
                                else {
                                    continue;
                                };
                                let idx =
                                    blobs.add(expanded_blob, budget, &mut blobs_reservation)?;
                                let mut pm = BTreeMap::new();
                                pm.insert(
                                    "windingRule".to_owned(),
                                    KiwiValue::enum_named("NONZERO"),
                                );
                                pm.insert("commandsBlob".to_owned(), KiwiValue::Uint(idx));
                                sg.push(KiwiValue::Object(pm));
                            }
                            if !sg.is_empty() {
                                nc.insert("strokeGeometry".to_owned(), KiwiValue::Array(sg));
                            }
                        }
                    }
                }

                // Text fields & DerivedTextData
                if let Some(text) = &node.text {
                    nc.insert(
                        "fontSize".to_owned(),
                        KiwiValue::Float(text.default_style.font_size),
                    );
                    nc.insert(
                        "fontName".to_owned(),
                        font_name_to_kiwi(&text.default_style.font),
                    );
                    nc.insert(
                        "lineHeight".to_owned(),
                        line_height_to_kiwi(text.default_style.line_height),
                    );
                    nc.insert(
                        "letterSpacing".to_owned(),
                        letter_spacing_to_kiwi(text.default_style.letter_spacing),
                    );
                    nc.insert(
                        "textAlignHorizontal".to_owned(),
                        KiwiValue::enum_named(match text.align {
                            TextAlign::Left => "LEFT",
                            TextAlign::Center => "CENTER",
                            TextAlign::Right => "RIGHT",
                            TextAlign::Justified => "JUSTIFIED",
                        }),
                    );
                    nc.insert(
                        "textAlignVertical".to_owned(),
                        KiwiValue::enum_named(match text.align_vertical {
                            TextAlignVertical::Top => "TOP",
                            TextAlignVertical::Center => "CENTER",
                            TextAlignVertical::Bottom => "BOTTOM",
                        }),
                    );
                    match text.auto_resize {
                        TextAutoResize::None => {
                            nc.insert("textAutoResize".to_owned(), KiwiValue::enum_named("NONE"));
                        }
                        TextAutoResize::WidthAndHeight => {
                            nc.insert(
                                "textAutoResize".to_owned(),
                                KiwiValue::enum_named("WIDTH_AND_HEIGHT"),
                            );
                        }
                        TextAutoResize::Height => {
                            nc.insert("textAutoResize".to_owned(), KiwiValue::enum_named("HEIGHT"));
                        }
                        TextAutoResize::Truncate => {
                            nc.insert("textAutoResize".to_owned(), KiwiValue::enum_named("NONE"));
                            nc.insert("textTruncation".to_owned(), KiwiValue::enum_named("ENDING"));
                        }
                    }
                    if text.default_style.text_case != TextCase::Original {
                        nc.insert(
                            "textCase".to_owned(),
                            KiwiValue::enum_named(text_case_to_wire(text.default_style.text_case)),
                        );
                    }
                    if text.default_style.decoration != TextDecoration::None {
                        nc.insert(
                            "textDecoration".to_owned(),
                            KiwiValue::enum_named(text_decoration_to_wire(
                                text.default_style.decoration,
                            )),
                        );
                    }
                    if text.paragraph_spacing != 0.0 {
                        nc.insert(
                            "paragraphSpacing".to_owned(),
                            KiwiValue::Float(text.paragraph_spacing),
                        );
                    }
                    if text.paragraph_indent != 0.0 {
                        nc.insert(
                            "paragraphIndent".to_owned(),
                            KiwiValue::Float(text.paragraph_indent),
                        );
                    }
                    if let Some(ml) = text.max_lines {
                        nc.insert("maxLines".to_owned(), KiwiValue::Int(ml as i32));
                    }
                    emit_ot_features(&mut nc, &text.default_style.opentype_features, schema);
                    let raw_text_data = preserved
                        .and_then(|p| p.raw_node_changes.get(&guid))
                        .and_then(primary_raw_nc)
                        .and_then(|raw| raw.get("textData"));
                    nc.insert(
                        "textData".to_owned(),
                        build_text_data_kiwi(
                            text,
                            schema,
                            &resolve_var_guid,
                            &sha256_to_wire,
                            raw_text_data,
                        ),
                    );

                    // Reuse preserved derivedTextData verbatim when text shaping is unchanged; otherwise consume PreparedRenderData.
                    if text_shaping_unchanged
                        && let Some(snap) = preserved.and_then(|p| p.derived_text.get(&guid))
                        && let Ok(dt_val) = json_to_kiwi_for_type(
                            schema,
                            &KiwiFieldType::Named("DerivedTextData".to_owned()),
                            &snap.raw_json,
                            0,
                        )
                    {
                        nc.insert("derivedTextData".to_owned(), dt_val);
                    } else if let Some(shaped) = compiled_geom.and_then(|g| g.derived_text.as_ref())
                    {
                        nc.insert(
                            "derivedTextData".to_owned(),
                            build_derived_text_from_shaped(
                                text,
                                shaped,
                                font_faces,
                                &mut blobs,
                                budget,
                                &mut blobs_reservation,
                            )?,
                        );
                    }
                }

                // Component property definitions
                if !node.component_props.is_empty() {
                    let mut defs = Vec::with_capacity(node.component_props.len());
                    for (pidx, (pname, pdef)) in node.component_props.iter().enumerate() {
                        let pguid =
                            alloc.alloc_deterministic(&format!("prop:{}:{pname}", nid.as_str()), 3);
                        let mut pm = BTreeMap::new();
                        pm.insert("id".to_owned(), guid_to_kiwi(pguid));
                        pm.insert("name".to_owned(), KiwiValue::String(pname.clone()));
                        pm.insert(
                            "sortPosition".to_owned(),
                            KiwiValue::String(fractional_position(pidx)),
                        );
                        let ptype_wire = match pdef.prop_type {
                            ComponentPropType::Boolean => "BOOL",
                            ComponentPropType::Text => "TEXT",
                            ComponentPropType::InstanceSwap => "INSTANCE_SWAP",
                            ComponentPropType::Variant => "VARIANT",
                        };
                        pm.insert("type".to_owned(), KiwiValue::enum_named(ptype_wire));
                        let mut iv = BTreeMap::new();
                        match pdef.prop_type {
                            ComponentPropType::Boolean => {
                                iv.insert(
                                    "boolValue".to_owned(),
                                    KiwiValue::Bool(pdef.default_value.as_bool().unwrap_or(false)),
                                );
                            }
                            ComponentPropType::Text | ComponentPropType::Variant => {
                                let mut td = BTreeMap::new();
                                td.insert(
                                    "characters".to_owned(),
                                    KiwiValue::String(
                                        pdef.default_value.as_str().unwrap_or("").to_owned(),
                                    ),
                                );
                                iv.insert("textValue".to_owned(), KiwiValue::Object(td));
                            }
                            ComponentPropType::InstanceSwap => {
                                if let Some(target_str) = pdef.default_value.as_str()
                                    && let Some(&tg) = node_id_to_guid.get(&NodeId::new(target_str))
                                {
                                    iv.insert("guidValue".to_owned(), guid_to_kiwi(tg));
                                }
                            }
                        }
                        pm.insert("initialValue".to_owned(), KiwiValue::Object(iv));
                        defs.push(KiwiValue::Object(pm));
                    }
                    nc.insert("componentPropDefs".to_owned(), KiwiValue::Array(defs));
                }

                // Instance symbolData + symbolOverrides
                if node.kind == NodeKind::Instance
                    && let Some(comp_id) = &node.component_id
                    && let Some(&comp_guid) = node_id_to_guid.get(comp_id)
                {
                    let mut sd = BTreeMap::new();
                    sd.insert("symbolID".to_owned(), guid_to_kiwi(comp_guid));
                    if !node.instance_overrides.is_empty() {
                        let mut ov_list = Vec::new();
                        for ov in &node.instance_overrides {
                            let guids: Vec<KiwiValue> = ov
                                .target_path
                                .split('/')
                                .filter(|seg| !seg.is_empty())
                                .filter_map(|seg| {
                                    node_id_to_guid
                                        .get(&NodeId::new(seg))
                                        .copied()
                                        .map(guid_to_kiwi)
                                })
                                .collect();
                            if guids.is_empty() {
                                continue;
                            }
                            let mut gp = BTreeMap::new();
                            gp.insert("guids".to_owned(), KiwiValue::Array(guids));
                            let mut entry = BTreeMap::new();
                            entry.insert("guidPath".to_owned(), KiwiValue::Object(gp));
                            match &ov.value {
                                OverrideValue::Text(s) => {
                                    let mut td = BTreeMap::new();
                                    td.insert(
                                        "characters".to_owned(),
                                        KiwiValue::String(s.clone()),
                                    );
                                    entry.insert("textData".to_owned(), KiwiValue::Object(td));
                                }
                                OverrideValue::Visible(v) => {
                                    entry.insert("visible".to_owned(), KiwiValue::Bool(*v));
                                }
                                OverrideValue::Fills(paints) => {
                                    let kp: Vec<KiwiValue> = paints
                                        .iter()
                                        .map(|p| {
                                            paint_to_kiwi(
                                                p,
                                                schema,
                                                &resolve_var_guid,
                                                &sha256_to_wire,
                                            )
                                        })
                                        .collect();
                                    entry.insert("fillPaints".to_owned(), KiwiValue::Array(kp));
                                }
                                OverrideValue::Icon(_)
                                | OverrideValue::ImageAsset(_)
                                | OverrideValue::Property(_) => {}
                            }
                            ov_list.push(KiwiValue::Object(entry));
                        }
                        if !ov_list.is_empty() {
                            sd.insert("symbolOverrides".to_owned(), KiwiValue::Array(ov_list));
                        }
                    }
                    nc.insert("symbolData".to_owned(), KiwiValue::Object(sd));
                }

                // Variable bindings
                if !node.variable_bindings.fields.is_empty() {
                    let mut entries = Vec::new();
                    for (field, tok) in &node.variable_bindings.fields {
                        let Some(vf) = ir_field_to_variable_field(field) else {
                            continue;
                        };
                        let Some((vg, vtype)) = resolve_var_guid(tok) else {
                            continue;
                        };
                        let mut em = BTreeMap::new();
                        em.insert("variableField".to_owned(), KiwiValue::enum_named(vf));
                        em.insert(
                            "variableData".to_owned(),
                            make_variable_alias_data(vg, variable_type_to_wire(vtype)),
                        );
                        entries.push(KiwiValue::Object(em));
                    }
                    if !entries.is_empty() {
                        let mut vcm = BTreeMap::new();
                        vcm.insert("entries".to_owned(), KiwiValue::Array(entries.clone()));
                        nc.insert("variableConsumptionMap".to_owned(), KiwiValue::Object(vcm));
                        let mut pcm = BTreeMap::new();
                        pcm.insert("entries".to_owned(), KiwiValue::Array(entries));
                        nc.insert("parameterConsumptionMap".to_owned(), KiwiValue::Object(pcm));
                    }
                }

                // Pinned modes
                if !node.pinned_modes.is_empty() {
                    let mut entries = Vec::new();
                    for (col_name, mode_id) in &node.pinned_modes {
                        let Some(&cg) = col_name_to_guid.get(col_name) else {
                            continue;
                        };
                        let Some(&mg) = mode_key_to_guid.get(&(col_name.clone(), mode_id.clone()))
                        else {
                            continue;
                        };
                        let mut vsid = BTreeMap::new();
                        vsid.insert("guid".to_owned(), guid_to_kiwi(cg));
                        let mut em = BTreeMap::new();
                        em.insert("variableSetID".to_owned(), KiwiValue::Object(vsid));
                        em.insert("variableModeID".to_owned(), guid_to_kiwi(mg));
                        entries.push(KiwiValue::Object(em));
                    }
                    if !entries.is_empty() {
                        let mut mm = BTreeMap::new();
                        mm.insert("entries".to_owned(), KiwiValue::Array(entries));
                        nc.insert("variableModeBySetMap".to_owned(), KiwiValue::Object(mm));
                    }
                }

                // Style references
                let style_ref_slots = [
                    ("fill", "styleIdForFill"),
                    ("stroke", "styleIdForStrokeFill"),
                    ("text", "styleIdForText"),
                    ("effect", "styleIdForEffect"),
                    ("grid", "styleIdForGrid"),
                ];
                for (slot, wire_field) in style_ref_slots {
                    if let Some(sname) = node.style_refs.get(slot) {
                        let clean_sname = sname
                            .strip_prefix('@')
                            .or_else(|| sname.strip_prefix('$'))
                            .unwrap_or(sname);
                        if let Some(&sg) = style_name_to_guid.get(clean_sname) {
                            let mut sr = BTreeMap::new();
                            sr.insert("guid".to_owned(), guid_to_kiwi(sg));
                            nc.insert(wire_field.to_owned(), KiwiValue::Object(sr));
                        }
                    }
                }

                // PluginData & SharedPluginData: preserve all foreign entries verbatim even across edits/invalidations.
                let mut plugins = preserved
                    .and_then(|p| p.plugin_data.get(&guid))
                    .cloned()
                    .unwrap_or_default();
                plugins.retain(|r| r.plugin_id != AKORT_PLUGIN_ID);
                if let Some(sid) = &node.source_id {
                    upsert_akort_plugin(
                        &mut plugins,
                        AKORT_SEMANTIC_ID_KEY,
                        sid.as_str().to_owned(),
                    );
                }
                if node.kind == NodeKind::Icon {
                    upsert_akort_plugin(&mut plugins, AKORT_NODE_KIND_KEY, "icon".to_owned());
                } else if node.kind == NodeKind::Image {
                    upsert_akort_plugin(&mut plugins, AKORT_NODE_KIND_KEY, "image".to_owned());
                }
                if let Some(icon) = &node.icon_name {
                    upsert_akort_plugin(&mut plugins, AKORT_ICON_NAME_KEY, icon.clone());
                }
                if let Some(img) = &node.image_asset {
                    upsert_akort_plugin(
                        &mut plugins,
                        AKORT_IMAGE_ASSET_KEY,
                        resolve_export_image_wire_key(img, &sha256_to_wire),
                    );
                }
                if let Some(slot) = &node.slot_name {
                    upsert_akort_plugin(&mut plugins, AKORT_SLOT_NAME_KEY, slot.clone());
                }
                if !node.instance_overrides.is_empty()
                    && let Ok(ov_json) = serde_json::to_string(&node.instance_overrides)
                {
                    upsert_akort_plugin(&mut plugins, AKORT_OVERRIDES_KEY, ov_json);
                }
                if node.flip_x && node.flip_y {
                    upsert_akort_plugin(&mut plugins, AKORT_FLIP_KEY, "xy".to_owned());
                }
                emit_plugin_and_shared_data(
                    &mut nc,
                    plugins,
                    preserved.and_then(|p| p.shared_plugin_data.get(&guid)),
                    schema,
                );

                apply_preserved_unmodeled(&mut nc, preserved, guid, is_invalidated, schema);
                emit_raw_records_for_guid(
                    schema,
                    preserved,
                    guid,
                    KiwiValue::Object(nc),
                    &mut node_changes,
                );
                emitted_guids.insert(guid);

                let next_parent_world_origin = match compiled_geom {
                    Some(cg) => (cg.layout.x, cg.layout.y),
                    None => (
                        item.parent_world_origin.0 + node.transform.m02,
                        item.parent_world_origin.1 + node.transform.m12,
                    ),
                };
                let next_parent_resized = (
                    (out_w - node.width).abs() > 1e-3
                        || raw_size_opt.is_some_and(|(rw, _)| (out_w - rw).abs() > 1e-3),
                    (out_h - node.height).abs() > 1e-3
                        || raw_size_opt.is_some_and(|(_, rh)| (out_h - rh).abs() > 1e-3),
                );
                let keep_child_positions =
                    children_raw_positions_valid(&node.children, guid, &node_id_to_guid, preserved);
                for (cidx, child_id) in node.children.iter().enumerate().rev() {
                    stack.push(ExportStackItem {
                        nid: child_id.clone(),
                        parent_guid: guid,
                        parent_node_id: Some(nid.clone()),
                        parent_occ: Some(occ_id.clone()),
                        parent_world_origin: next_parent_world_origin,
                        parent_resized: next_parent_resized,
                        sibling_idx: cidx,
                        keep_raw_positions: keep_child_positions,
                    });
                }
            }
        }

        // 3. Internal canvas for VariableCollections, Variables, and SharedStyles.
        if needs_internal_canvas {
            if let Some(raw_ic) = raw_node_change_for(schema, preserved, internal_canvas_guid) {
                emit_raw_records_for_guid(
                    schema,
                    preserved,
                    internal_canvas_guid,
                    raw_ic,
                    &mut node_changes,
                );
                emitted_guids.insert(internal_canvas_guid);
            } else {
                let mut ic = BTreeMap::new();
                ic.insert("guid".to_owned(), guid_to_kiwi(internal_canvas_guid));
                ic.insert("phase".to_owned(), KiwiValue::enum_named("CREATED"));
                let mut pi = BTreeMap::new();
                pi.insert("guid".to_owned(), guid_to_kiwi(doc_guid));
                pi.insert(
                    "position".to_owned(),
                    KiwiValue::String(fractional_position(effective_pages.len())),
                );
                ic.insert("parentIndex".to_owned(), KiwiValue::Object(pi));
                ic.insert("type".to_owned(), KiwiValue::enum_named("CANVAS"));
                ic.insert(
                    "name".to_owned(),
                    KiwiValue::String("Internal Only Canvas".to_owned()),
                );
                ic.insert("visible".to_owned(), KiwiValue::Bool(true));
                ic.insert("opacity".to_owned(), KiwiValue::Float(1.0));
                ic.insert("internalOnly".to_owned(), KiwiValue::Bool(true));
                ic.insert(
                    "transform".to_owned(),
                    matrix_to_kiwi(Transform2D::identity()),
                );
                let ic_plugins = preserved
                    .and_then(|p| p.plugin_data.get(&internal_canvas_guid))
                    .cloned()
                    .unwrap_or_default();
                emit_plugin_and_shared_data(
                    &mut ic,
                    ic_plugins,
                    preserved.and_then(|p| p.shared_plugin_data.get(&internal_canvas_guid)),
                    schema,
                );
                apply_preserved_unmodeled(&mut ic, preserved, internal_canvas_guid, false, schema);
                emit_raw_records_for_guid(
                    schema,
                    preserved,
                    internal_canvas_guid,
                    KiwiValue::Object(ic),
                    &mut node_changes,
                );
                emitted_guids.insert(internal_canvas_guid);
            }

            let mut internal_idx = 0_usize;

            // Emit VARIABLE_SET and VARIABLE records
            for (col_name, col) in &doc.collections {
                let cg = col_name_to_guid[col_name];
                if let Some(raw_col) = raw_node_change_for(schema, preserved, cg)
                    && collection_matches_raw_nc(col, &raw_col)
                {
                    internal_idx += 1;
                    emit_raw_records_for_guid(schema, preserved, cg, raw_col, &mut node_changes);
                    emitted_guids.insert(cg);
                } else {
                    let mut c_nc = BTreeMap::new();
                    c_nc.insert("guid".to_owned(), guid_to_kiwi(cg));
                    c_nc.insert("phase".to_owned(), KiwiValue::enum_named("CREATED"));
                    let mut cpi = BTreeMap::new();
                    cpi.insert("guid".to_owned(), guid_to_kiwi(internal_canvas_guid));
                    cpi.insert(
                        "position".to_owned(),
                        KiwiValue::String(fractional_position(internal_idx)),
                    );
                    internal_idx += 1;
                    c_nc.insert("parentIndex".to_owned(), KiwiValue::Object(cpi));
                    c_nc.insert("type".to_owned(), KiwiValue::enum_named("VARIABLE_SET"));
                    c_nc.insert("name".to_owned(), KiwiValue::String(col.name.clone()));

                    // Always place col.default_mode first; order remaining modes by preserved.mode_order when present.
                    let mut ordered_modes: Vec<&VariableMode> = Vec::with_capacity(col.modes.len());
                    let mut seen: BTreeSet<&str> = BTreeSet::new();
                    if let Some(def) = col
                        .modes
                        .iter()
                        .find(|m| m.id == col.default_mode || m.name == col.default_mode)
                    {
                        seen.insert(def.id.as_str());
                        ordered_modes.push(def);
                    }
                    if let Some(order) = preserved.and_then(|p| p.mode_order.get(col_name)) {
                        for mid in order {
                            if let Some(m) = col.modes.iter().find(|m| &m.id == mid)
                                && seen.insert(m.id.as_str())
                            {
                                ordered_modes.push(m);
                            }
                        }
                    }
                    for m in &col.modes {
                        if seen.insert(m.id.as_str()) {
                            ordered_modes.push(m);
                        }
                    }

                    let mode_vals: Vec<KiwiValue> = ordered_modes
                        .iter()
                        .enumerate()
                        .map(|(midx, m)| {
                            let mg = mode_key_to_guid[&(col_name.clone(), m.id.clone())];
                            let mut mm = BTreeMap::new();
                            mm.insert("id".to_owned(), guid_to_kiwi(mg));
                            mm.insert("name".to_owned(), KiwiValue::String(m.name.clone()));
                            mm.insert(
                                "sortPosition".to_owned(),
                                KiwiValue::String(fractional_position(midx)),
                            );
                            KiwiValue::Object(mm)
                        })
                        .collect();
                    c_nc.insert("variableSetModes".to_owned(), KiwiValue::Array(mode_vals));
                    let col_plugins = preserved
                        .and_then(|p| p.plugin_data.get(&cg))
                        .cloned()
                        .unwrap_or_default();
                    emit_plugin_and_shared_data(
                        &mut c_nc,
                        col_plugins,
                        preserved.and_then(|p| p.shared_plugin_data.get(&cg)),
                        schema,
                    );
                    apply_preserved_unmodeled(&mut c_nc, preserved, cg, false, schema);
                    emit_raw_records_for_guid(
                        schema,
                        preserved,
                        cg,
                        KiwiValue::Object(c_nc),
                        &mut node_changes,
                    );
                    emitted_guids.insert(cg);
                }

                for (vidx, (var_name, var_def)) in col.variables.iter().enumerate() {
                    let vg = var_pair_to_guid[&(col_name.clone(), var_name.clone())];
                    if let Some(raw_var) = raw_node_change_for(schema, preserved, vg)
                        && variable_matches_raw_nc(
                            var_def,
                            &raw_var,
                            cg,
                            &mode_guid_to_id,
                            &var_guid_to_pair,
                        )
                    {
                        emit_raw_records_for_guid(
                            schema,
                            preserved,
                            vg,
                            raw_var,
                            &mut node_changes,
                        );
                        emitted_guids.insert(vg);
                        continue;
                    }
                    let mut v_nc = BTreeMap::new();
                    v_nc.insert("guid".to_owned(), guid_to_kiwi(vg));
                    v_nc.insert("phase".to_owned(), KiwiValue::enum_named("CREATED"));
                    let mut vpi = BTreeMap::new();
                    vpi.insert("guid".to_owned(), guid_to_kiwi(cg));
                    vpi.insert(
                        "position".to_owned(),
                        KiwiValue::String(fractional_position(vidx)),
                    );
                    v_nc.insert("parentIndex".to_owned(), KiwiValue::Object(vpi));
                    v_nc.insert("type".to_owned(), KiwiValue::enum_named("VARIABLE"));
                    v_nc.insert("name".to_owned(), KiwiValue::String(var_def.name.clone()));
                    if let Some(desc) = &var_def.description {
                        v_nc.insert("description".to_owned(), KiwiValue::String(desc.clone()));
                    }
                    let mut vsid = BTreeMap::new();
                    vsid.insert("guid".to_owned(), guid_to_kiwi(cg));
                    v_nc.insert("variableSetID".to_owned(), KiwiValue::Object(vsid));
                    v_nc.insert(
                        "variableResolvedType".to_owned(),
                        KiwiValue::enum_named(variable_type_to_wire(var_def.var_type)),
                    );

                    let mut entries = Vec::new();
                    for (mode_id, val) in &var_def.values_by_mode {
                        let Some(&mg) = mode_key_to_guid.get(&(col_name.clone(), mode_id.clone()))
                        else {
                            continue;
                        };
                        let mut em = BTreeMap::new();
                        em.insert("modeID".to_owned(), guid_to_kiwi(mg));
                        em.insert(
                            "variableData".to_owned(),
                            variable_value_to_kiwi(val, var_def.var_type, &var_pair_to_guid),
                        );
                        entries.push(KiwiValue::Object(em));
                    }
                    let mut vdv = BTreeMap::new();
                    vdv.insert("entries".to_owned(), KiwiValue::Array(entries));
                    v_nc.insert("variableDataValues".to_owned(), KiwiValue::Object(vdv));
                    let var_plugins = preserved
                        .and_then(|p| p.plugin_data.get(&vg))
                        .cloned()
                        .unwrap_or_default();
                    emit_plugin_and_shared_data(
                        &mut v_nc,
                        var_plugins,
                        preserved.and_then(|p| p.shared_plugin_data.get(&vg)),
                        schema,
                    );
                    apply_preserved_unmodeled(&mut v_nc, preserved, vg, false, schema);
                    emit_raw_records_for_guid(
                        schema,
                        preserved,
                        vg,
                        KiwiValue::Object(v_nc),
                        &mut node_changes,
                    );
                    emitted_guids.insert(vg);
                }
            }

            // Emit SharedStyle records
            for (style_name, style) in &doc.styles {
                let sg = style_name_to_guid[style_name];
                if let Some(raw_style) = raw_node_change_for(schema, preserved, sg)
                    && style_matches_raw_nc(
                        style,
                        &raw_style,
                        &var_guid_to_token,
                        wire_to_sha256,
                        &resolve_var_guid,
                    )
                {
                    internal_idx += 1;
                    emit_raw_records_for_guid(schema, preserved, sg, raw_style, &mut node_changes);
                    emitted_guids.insert(sg);
                    continue;
                }
                let mut s_nc = BTreeMap::new();
                s_nc.insert("guid".to_owned(), guid_to_kiwi(sg));
                s_nc.insert("phase".to_owned(), KiwiValue::enum_named("CREATED"));
                let mut spi = BTreeMap::new();
                spi.insert("guid".to_owned(), guid_to_kiwi(internal_canvas_guid));
                spi.insert(
                    "position".to_owned(),
                    KiwiValue::String(fractional_position(internal_idx)),
                );
                internal_idx += 1;
                s_nc.insert("parentIndex".to_owned(), KiwiValue::Object(spi));
                let (node_type, style_type) = match style.kind {
                    SharedStyleKind::Paint => ("RECTANGLE", "FILL"),
                    SharedStyleKind::Text => ("TEXT", "TEXT"),
                    SharedStyleKind::Effect => ("RECTANGLE", "EFFECT"),
                    SharedStyleKind::Grid => ("FRAME", "GRID"),
                };
                s_nc.insert("type".to_owned(), KiwiValue::enum_named(node_type));
                s_nc.insert("styleType".to_owned(), KiwiValue::enum_named(style_type));
                s_nc.insert("name".to_owned(), KiwiValue::String(style.name.clone()));
                s_nc.insert("internalOnly".to_owned(), KiwiValue::Bool(true));
                if !style.paints.is_empty() {
                    let kp: Vec<KiwiValue> = style
                        .paints
                        .iter()
                        .map(|p| paint_to_kiwi(p, schema, &resolve_var_guid, &sha256_to_wire))
                        .collect();
                    s_nc.insert("fillPaints".to_owned(), KiwiValue::Array(kp));
                } else if style.kind == SharedStyleKind::Text
                    && let Some(ts) = &style.text_style
                    && (ts.color.is_some() || ts.color_token.is_some())
                {
                    let synth = Paint {
                        visible: true,
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        kind: PaintKind::Solid {
                            color: ts.color.unwrap_or_default(),
                            token_ref: ts.color_token.clone(),
                        },
                    };
                    s_nc.insert(
                        "fillPaints".to_owned(),
                        KiwiValue::Array(vec![paint_to_kiwi(
                            &synth,
                            schema,
                            &resolve_var_guid,
                            &sha256_to_wire,
                        )]),
                    );
                }
                if let Some(ts) = &style.text_style {
                    s_nc.insert("fontName".to_owned(), font_name_to_kiwi(&ts.font));
                    s_nc.insert("fontSize".to_owned(), KiwiValue::Float(ts.font_size));
                    s_nc.insert("lineHeight".to_owned(), line_height_to_kiwi(ts.line_height));
                    s_nc.insert(
                        "letterSpacing".to_owned(),
                        letter_spacing_to_kiwi(ts.letter_spacing),
                    );
                    if ts.text_case != TextCase::Original {
                        s_nc.insert(
                            "textCase".to_owned(),
                            KiwiValue::enum_named(text_case_to_wire(ts.text_case)),
                        );
                    }
                    if ts.decoration != TextDecoration::None {
                        s_nc.insert(
                            "textDecoration".to_owned(),
                            KiwiValue::enum_named(text_decoration_to_wire(ts.decoration)),
                        );
                    }
                    emit_ot_features(&mut s_nc, &ts.opentype_features, schema);
                }
                if !style.effects.is_empty() {
                    let ke: Vec<KiwiValue> = style
                        .effects
                        .iter()
                        .map(|e| effect_to_kiwi(e, schema))
                        .collect();
                    s_nc.insert("effects".to_owned(), KiwiValue::Array(ke));
                }
                let style_plugins = preserved
                    .and_then(|p| p.plugin_data.get(&sg))
                    .cloned()
                    .unwrap_or_default();
                emit_plugin_and_shared_data(
                    &mut s_nc,
                    style_plugins,
                    preserved.and_then(|p| p.shared_plugin_data.get(&sg)),
                    schema,
                );
                apply_preserved_unmodeled(&mut s_nc, preserved, sg, false, schema);
                emit_raw_records_for_guid(
                    schema,
                    preserved,
                    sg,
                    KiwiValue::Object(s_nc),
                    &mut node_changes,
                );
                emitted_guids.insert(sg);
            }
        }

        // 4. Re-emit non-IR wire records (REMOVED tombstones & unrecognized internal-canvas records).
        if let Some(p) = preserved {
            let mut known_projected_guids: BTreeSet<WireGuid> = BTreeSet::new();
            known_projected_guids.extend(p.source_to_wire.values().copied());
            for (k, &g) in &p.resource_guids {
                if k == "document"
                    || k == "internal_canvas"
                    || k.starts_with("collection:")
                    || k.starts_with("variable:")
                    || k.starts_with("style:")
                {
                    known_projected_guids.insert(g);
                }
            }
            for (&raw_guid, raw_val) in &p.raw_node_changes {
                if emitted_guids.contains(&raw_guid) {
                    continue;
                }
                let mut pushed_any = false;
                for raw_json in raw_nc_records(raw_val) {
                    let is_removed = raw_json.get("phase").and_then(serde_json::Value::as_str)
                        == Some("REMOVED");
                    if !is_removed && known_projected_guids.contains(&raw_guid) {
                        continue;
                    }
                    if let Ok(raw_nc) = json_to_kiwi_for_type(
                        schema,
                        &KiwiFieldType::Named("NodeChange".to_owned()),
                        raw_json,
                        0,
                    ) {
                        node_changes.push(raw_nc);
                        pushed_any = true;
                    }
                }
                if pushed_any {
                    emitted_guids.insert(raw_guid);
                }
            }
        }

        let mut message = BTreeMap::new();
        message.insert("type".to_owned(), KiwiValue::enum_named("NODE_CHANGES"));
        message.insert("sessionID".to_owned(), KiwiValue::Uint(0));
        message.insert("ackID".to_owned(), KiwiValue::Uint(0));
        message.insert("nodeChanges".to_owned(), KiwiValue::Array(node_changes));
        if !blobs.blobs.is_empty() {
            message.insert("blobs".to_owned(), blobs.into_kiwi_array());
        }

        let message_val = KiwiValue::Object(message);
        let est_encoded = estimate_kiwi_encoded_bytes(&message_val);
        let mut export_res = budget.try_reserve(est_encoded)?;
        let encoded = encode_message(schema, "Message", &message_val)?;
        export_res.resize(encoded.len())?;
        drop(message_val);
        drop(blobs_reservation);
        (encoded, export_res)
    };
    drop(owned_schema);

    let canvas_fig = encode_fig_container_with_budget(
        FigContainerKind::Design,
        container_version,
        schema_raw_bytes,
        &data_raw,
        budget,
    )?;
    drop(data_raw);
    export_reservation.resize(canvas_fig.len())?;

    let bg = effective_pages
        .first()
        .and_then(|p| p.background)
        .unwrap_or_else(|| ColorRgba::new(0.96, 0.96, 0.96, 1.0));
    let meta_json = serde_json::json!({
        "client_meta": {
            "background_color": { "r": bg.r, "g": bg.g, "b": bg.b, "a": bg.a },
            "thumbnail_size": { "width": 1, "height": 1 },
            "render_coordinates": { "x": 0, "y": 0, "width": 0, "height": 0 }
        },
        "file_name": if doc.name.is_empty() { "Untitled" } else { doc.name.as_str() },
        "developer_related_links": [],
        "exported_at": "1980-01-01T00:00:00.000Z"
    });
    let meta_bytes = serde_json::to_vec(&meta_json)
        .map_err(|err| DesignError::Codec(format!("failed to serialize meta.json: {err}")))?;
    reserve_additional(
        budget,
        &mut export_reservation,
        meta_bytes.len().saturating_add(MINIMAL_THUMBNAIL_PNG.len()),
    )?;

    let mut zip_entries = BTreeMap::new();
    let mut min_archive_bytes = ZIP_EOCD_BYTES;
    min_archive_bytes =
        check_min_stored_zip_bytes(min_archive_bytes, &zip_entries, "canvas.fig", 0)?;
    zip_entries.insert(
        "canvas.fig".to_owned(),
        ZipWriteEntry {
            data: canvas_fig,
            deflate: true,
        },
    );
    min_archive_bytes =
        check_min_stored_zip_bytes(min_archive_bytes, &zip_entries, "meta.json", 0)?;
    zip_entries.insert(
        "meta.json".to_owned(),
        ZipWriteEntry {
            data: meta_bytes,
            deflate: true,
        },
    );
    min_archive_bytes = check_min_stored_zip_bytes(
        min_archive_bytes,
        &zip_entries,
        "thumbnail.png",
        MINIMAL_THUMBNAIL_PNG.len(),
    )?;
    zip_entries.insert(
        "thumbnail.png".to_owned(),
        ZipWriteEntry {
            data: MINIMAL_THUMBNAIL_PNG.to_vec(),
            deflate: false,
        },
    );
    for (hash, data) in &assets.blobs {
        let lower = hash.to_ascii_lowercase();
        if let Some(wire_keys) = sha256_to_wire_all.get(&lower) {
            for wire_key in wire_keys {
                let entry_name = format!("images/{wire_key}");
                min_archive_bytes = check_min_stored_zip_bytes(
                    min_archive_bytes,
                    &zip_entries,
                    &entry_name,
                    data.len(),
                )?;
                reserve_additional(budget, &mut export_reservation, data.len())?;
                zip_entries.insert(
                    entry_name,
                    ZipWriteEntry {
                        data: data.clone(),
                        deflate: false,
                    },
                );
            }
        } else {
            let entry_name = format!("images/{lower}");
            min_archive_bytes = check_min_stored_zip_bytes(
                min_archive_bytes,
                &zip_entries,
                &entry_name,
                data.len(),
            )?;
            reserve_additional(budget, &mut export_reservation, data.len())?;
            zip_entries.insert(
                entry_name,
                ZipWriteEntry {
                    data: data.clone(),
                    deflate: false,
                },
            );
        }
    }
    if let Some(p) = preserved {
        for (video_path, bytes_b64) in &p.preserved_videos {
            let min_decoded = (bytes_b64.len() / 4).saturating_mul(3).saturating_sub(2);
            let _ = check_min_stored_zip_bytes(
                min_archive_bytes,
                &zip_entries,
                video_path,
                min_decoded,
            )?;
            let est_decoded = (bytes_b64.len() / 4).saturating_mul(3).saturating_add(3);
            if est_decoded > budget.remaining_bytes() {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    actual: budget.current_bytes().saturating_add(est_decoded) as u64,
                    max: budget.limit_bytes() as u64,
                });
            }
            let bytes = BASE64_STANDARD.decode(bytes_b64).map_err(|err| {
                DesignError::Codec(format!(
                    "invalid preserved video base64 for `{video_path}`: {err}"
                ))
            })?;
            min_archive_bytes = check_min_stored_zip_bytes(
                min_archive_bytes,
                &zip_entries,
                video_path,
                bytes.len(),
            )?;
            reserve_additional(budget, &mut export_reservation, bytes.len())?;
            zip_entries.insert(
                video_path.clone(),
                ZipWriteEntry {
                    data: bytes,
                    deflate: false,
                },
            );
        }
    }
    debug_assert!(min_archive_bytes <= MAX_FIG_INPUT_BYTES);

    let zip_out =
        write_zip_archive_with_budget_and_limit(&zip_entries, budget, Some(MAX_FIG_INPUT_BYTES))?;
    drop(zip_entries);
    Ok(zip_out)
}

fn check_min_stored_zip_bytes(
    current_min_bytes: usize,
    entries: &BTreeMap<String, ZipWriteEntry>,
    name: &str,
    min_payload_len: usize,
) -> DesignResult<usize> {
    let framing = zip_entry_framing_bytes(name.len()).ok_or(DesignError::LimitExceeded {
        limit: "MAX_FIG_INPUT_BYTES",
        actual: u64::MAX,
        max: MAX_FIG_INPUT_BYTES as u64,
    })?;
    let added = framing
        .checked_add(min_payload_len)
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: u64::MAX,
            max: MAX_FIG_INPUT_BYTES as u64,
        })?;
    let existing = entries.get(name).map_or(0, |prev| {
        let prev_payload = if prev.deflate { 0 } else { prev.data.len() };
        framing.saturating_add(prev_payload)
    });
    let next = current_min_bytes
        .saturating_sub(existing)
        .checked_add(added)
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: u64::MAX,
            max: MAX_FIG_INPUT_BYTES as u64,
        })?;
    if next > MAX_FIG_INPUT_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: next as u64,
            max: MAX_FIG_INPUT_BYTES as u64,
        });
    }
    Ok(next)
}
