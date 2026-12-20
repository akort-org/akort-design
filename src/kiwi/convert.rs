use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fixtures::KIWI_SCHEMA_BIN;
use crate::ir::{
    AkDesignDocument, Align, AssetSnapshot, AssetStore, AutoLayout, BlendMode, BooleanOp,
    ColorRgba, ComponentPropDef, ComponentPropType, ConstraintAxis, Constraints, CornerRadii,
    DerivedTextSnapshot, DocumentColorProfile, Effect, EffectKind, EllipseArc, FieldPresenceMask,
    FontFaceData, FontSpec, GradientStop, GridPlacement, ImageFilters, ImageScaleMode,
    InstanceOverride, Justify, LayoutMode, LetterSpacing, LineHeight, ListStyle, MaskKind, NodeId,
    NodeKind, NodeRecord, OccurrenceId, OverrideValue, Padding, PageMeta, Paint, PaintKind,
    PluginDataRecord, PreparedRenderData, PreservedFigData, RawBlobRef, SavedLayoutGeometry,
    ShapedText, SharedStyle, SharedStyleKind, SizingMode, SourceId, Stroke, StrokeAlign, StrokeCap,
    StrokeJoin, StrokeWeights, TextAlign, TextAlignVertical, TextAutoResize, TextCase, TextData,
    TextDecoration, TextRun, TextStyle, Transform2D, VariableBindings, VariableCollection,
    VariableDef, VariableMode, VariableType, VariableValue, VectorData, WireGuid,
};
use crate::kiwi::schema_table::{
    KiwiFieldType, KiwiSchema, KiwiValue, decode_binary_schema, decode_message, default_fig_schema,
    encode_message, json_to_kiwi_for_field, json_to_kiwi_for_type, kiwi_to_json,
};
use crate::kiwi::wire::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, ZipWriteEntry, decode_fig_container,
    encode_fig_container, is_zip_archive, read_zip_archive, write_zip_archive,
};
use crate::limits::{MAX_FIG_INPUT_BYTES, MAX_NODE_CHANGES};

const AKORT_PLUGIN_ID: &str = "akort.design";
const AKORT_SEMANTIC_ID_KEY: &str = "semantic_id";
const AKORT_NODE_KIND_KEY: &str = "node_kind";
const AKORT_ICON_NAME_KEY: &str = "icon_name";
const AKORT_IMAGE_ASSET_KEY: &str = "image_asset";
const AKORT_SLOT_NAME_KEY: &str = "slot_name";
const AKORT_OVERRIDES_KEY: &str = "instance_overrides";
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
        Align::Start | Align::Stretch => "MIN",
        Align::Center => "CENTER",
        Align::End => "MAX",
        Align::Baseline => "BASELINE",
    }
}

fn align_to_child_align_self_wire(a: Align) -> &'static str {
    match a {
        Align::Start => "MIN",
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
    let lower = style.to_ascii_lowercase();
    let italic = lower.contains("italic") || lower.contains("oblique");
    let weight = if lower.contains("thin") || lower.contains("hairline") {
        100
    } else if lower.contains("extralight") || lower.contains("ultralight") {
        200
    } else if lower.contains("light") {
        300
    } else if lower.contains("medium") {
        500
    } else if lower.contains("semibold") || lower.contains("demibold") {
        600
    } else if lower.contains("extrabold") || lower.contains("ultrabold") {
        800
    } else if lower.contains("bold") {
        700
    } else if lower.contains("black") || lower.contains("heavy") {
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

fn decode_commands_blob(blob: &[u8]) -> Option<String> {
    let mut pos = 0_usize;
    let mut parts = Vec::new();
    let read_f32 = |buf: &[u8], off: &mut usize| -> Option<f32> {
        let slice = buf.get(*off..(*off + 4))?;
        *off += 4;
        Some(f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    };
    while pos < blob.len() {
        let cmd = blob[pos];
        pos += 1;
        match cmd {
            0 => parts.push("Z".to_owned()),
            1 => {
                let x = read_f32(blob, &mut pos)?;
                let y = read_f32(blob, &mut pos)?;
                parts.push(format!("M {x} {y}"));
            }
            2 => {
                let x = read_f32(blob, &mut pos)?;
                let y = read_f32(blob, &mut pos)?;
                parts.push(format!("L {x} {y}"));
            }
            3 => {
                let x1 = read_f32(blob, &mut pos)?;
                let y1 = read_f32(blob, &mut pos)?;
                let x = read_f32(blob, &mut pos)?;
                let y = read_f32(blob, &mut pos)?;
                parts.push(format!("Q {x1} {y1} {x} {y}"));
            }
            4 => {
                let x1 = read_f32(blob, &mut pos)?;
                let y1 = read_f32(blob, &mut pos)?;
                let x2 = read_f32(blob, &mut pos)?;
                let y2 = read_f32(blob, &mut pos)?;
                let x = read_f32(blob, &mut pos)?;
                let y = read_f32(blob, &mut pos)?;
                parts.push(format!("C {x1} {y1} {x2} {y2} {x} {y}"));
            }
            _ => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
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

fn paint_from_kiwi(p: &KiwiValue, var_guid_to_token: &BTreeMap<WireGuid, String>) -> Paint {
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
                .map(hex::encode)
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
                .map(hex::encode);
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
            let mut img = BTreeMap::new();
            img.insert(
                "hash".to_owned(),
                KiwiValue::Bytes(hex_or_utf8_bytes(asset_hash)),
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
                let mut img = BTreeMap::new();
                img.insert(
                    "hash".to_owned(),
                    KiwiValue::Bytes(hex_or_utf8_bytes(poster)),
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
        let converted = paint_from_kiwi(first, var_guid_to_token);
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

fn text_data_from_nc(nc: &KiwiValue, var_guid_to_token: &BTreeMap<WireGuid, String>) -> TextData {
    let default_style = text_style_from_nc(nc, &TextStyle::default(), var_guid_to_token);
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
                text_style_from_nc(entry, &default_style, var_guid_to_token),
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
    let Some(items) = nc.field("pluginData").and_then(KiwiValue::as_array) else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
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
        let triple = (plugin_id.clone(), key.clone(), value.clone());
        if seen.insert(triple) {
            out.push(PluginDataRecord {
                plugin_id,
                key,
                value,
            });
        }
    }
    out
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

fn capture_preserved_fields(nc: &KiwiValue, guid: WireGuid, preserved: &mut PreservedFigData) {
    let Some(obj) = nc.as_object() else {
        return;
    };
    let modeled_set: BTreeSet<&str> = MODELED_NODE_CHANGE_FIELDS.iter().copied().collect();
    let mut present_fields = BTreeSet::new();
    let mut unmodeled = BTreeMap::new();
    for (k, v) in obj {
        present_fields.insert(k.clone());
        if !modeled_set.contains(k.as_str()) {
            unmodeled.insert(k.clone(), kiwi_to_json(v));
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
        preserved.derived_text.insert(
            guid,
            DerivedTextSnapshot {
                raw_json: kiwi_to_json(dt),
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
    let plugins = plugin_data_from_nc(nc);
    if !plugins.is_empty() {
        preserved.plugin_data.insert(guid, plugins);
    }
}

fn find_canvas_entry(entries: &BTreeMap<String, Vec<u8>>) -> Option<&[u8]> {
    if let Some(data) = entries.get("canvas.fig") {
        return Some(data.as_slice());
    }
    if let Some(data) = entries.get("canvas") {
        return Some(data.as_slice());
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
        })
        .max_by_key(|(_, data)| data.len())
        .map(|(_, data)| data.as_slice())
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

pub fn import_fig(fig_bytes: &[u8]) -> DesignResult<(AkDesignDocument, AssetStore)> {
    if fig_bytes.len() > MAX_FIG_INPUT_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: fig_bytes.len() as u64,
            max: MAX_FIG_INPUT_BYTES as u64,
        });
    }

    let mut assets = AssetStore::new();
    let mut meta_file_name: Option<String> = None;

    let canvas_owned: Vec<u8>;
    let canvas_bytes: &[u8] = if is_zip_archive(fig_bytes) {
        let entries = read_zip_archive(fig_bytes)?;
        if let Some(meta_raw) = entries.get("meta.json")
            && let Ok(meta_json) = serde_json::from_slice::<serde_json::Value>(meta_raw)
        {
            meta_file_name = meta_json
                .get("file_name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
        }
        for (name, data) in &entries {
            if let Some(hash_key) = name.strip_prefix("images/")
                && !hash_key.is_empty()
            {
                let key = hash_key.to_ascii_lowercase();
                let snapshot = AssetSnapshot {
                    sha256: sha256_hex(data),
                    ext: detect_image_ext(data).to_owned(),
                    width: None,
                    height: None,
                    byte_len: data.len(),
                };
                assets.insert(key, data.clone(), snapshot);
            }
        }
        canvas_owned = find_canvas_entry(&entries)
            .ok_or_else(|| {
                DesignError::Codec("no canvas entry found in .fig ZIP archive".to_owned())
            })?
            .to_vec();
        &canvas_owned
    } else if FigContainerKind::from_magic(fig_bytes).is_some() {
        fig_bytes
    } else {
        return Err(DesignError::Codec(
            "input is neither a ZIP .fig archive nor a fig-kiwi container".to_owned(),
        ));
    };

    let container = decode_fig_container(canvas_bytes)?;
    let schema = decode_binary_schema(&container.schema_raw)?;
    let message = decode_message(&schema, "Message", &container.data_raw)?;

    let mut preserved = PreservedFigData {
        schema_blob: container.schema_raw,
        container_version: container.version,
        ..Default::default()
    };

    let mut raw_blobs: Vec<Vec<u8>> = Vec::new();
    if let Some(blobs_arr) = message.field("blobs").and_then(KiwiValue::as_array) {
        for (idx, blob_val) in blobs_arr.iter().enumerate() {
            let bytes = blob_val
                .field("bytes")
                .and_then(KiwiValue::as_bytes)
                .map(ToOwned::to_owned)
                .unwrap_or_default();
            let u32_idx = u32::try_from(idx)
                .map_err(|_| DesignError::Codec("blob index exceeds u32::MAX".to_owned()))?;
            preserved.blobs.insert(
                u32_idx,
                RawBlobRef {
                    index: u32_idx,
                    sha256: sha256_hex(&bytes),
                    bytes_b64: BASE64_STANDARD.encode(&bytes),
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

    let active_ncs: Vec<&KiwiValue> = node_changes
        .iter()
        .filter(|nc| nc.field("phase").and_then(KiwiValue::as_str) != Some("REMOVED"))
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
                capture_preserved_fields(nc, guid, &mut preserved);
            }
            "CANVAS" if nc.field("internalOnly").and_then(KiwiValue::as_bool) == Some(true) => {
                internal_canvas_guids.insert(guid);
                preserved
                    .resource_guids
                    .insert("internal_canvas".to_owned(), guid);
                capture_preserved_fields(nc, guid, &mut preserved);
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
                capture_preserved_fields(nc, guid, &mut preserved);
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
            capture_preserved_fields(nc, guid, &mut preserved);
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
            let paints = nc
                .field("fillPaints")
                .and_then(KiwiValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|p| paint_from_kiwi(p, &var_guid_to_token))
                        .collect()
                })
                .unwrap_or_default();
            let text_style = if kind == SharedStyleKind::Text {
                Some(text_style_from_nc(
                    nc,
                    &TextStyle::default(),
                    &var_guid_to_token,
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
            capture_preserved_fields(nc, guid, &mut preserved);
        }
    }

    // Pass 4: assign NodeIds for canvases and scene nodes, and index parent->children ordering.
    let mut guid_to_node_id: BTreeMap<WireGuid, NodeId> = BTreeMap::new();
    let mut guid_to_nc: BTreeMap<WireGuid, &KiwiValue> = BTreeMap::new();
    let mut used_node_ids: BTreeSet<NodeId> = BTreeSet::new();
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
        let candidate_id = semantic_id.as_ref().map_or_else(
            || NodeId::new(guid.to_string()),
            |sid| NodeId::from(sid.clone()),
        );
        let node_id = if used_node_ids.insert(candidate_id.clone()) {
            candidate_id
        } else {
            let fallback = NodeId::new(guid.to_string());
            used_node_ids.insert(fallback.clone());
            fallback
        };

        guid_to_node_id.insert(guid, node_id.clone());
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
            capture_preserved_fields(nc, guid, &mut preserved);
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

    // Pass 5: build NodeRecords for all non-canvas scene nodes.
    for (&guid, &nc) in &guid_to_nc {
        if canvas_guid_set.contains(&guid) {
            continue;
        }
        let Some(node_id) = guid_to_node_id.get(&guid).cloned() else {
            continue;
        };
        let plugins = plugin_data_from_nc(nc);
        let source_id =
            read_akort_plugin(&plugins, AKORT_SEMANTIC_ID_KEY).and_then(|s| SourceId::new(s).ok());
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

        let parent_is_canvas_or_section = parent_guid.is_some_and(|pg| {
            canvas_guid_set.contains(&pg)
                || guid_to_nc
                    .get(&pg)
                    .and_then(|pnc| pnc.field("type"))
                    .and_then(KiwiValue::as_str)
                    == Some("SECTION")
        });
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
        let transform = nc
            .field("transform")
            .and_then(matrix_from_kiwi)
            .unwrap_or_default();
        let det = transform.m00 * transform.m11 - transform.m01 * transform.m10;
        let flip_x = det < 0.0;
        let rotation = transform
            .m10
            .atan2(if flip_x { transform.m11 } else { transform.m00 })
            .to_degrees();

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
                    .map(|p| paint_from_kiwi(p, &var_guid_to_token))
                    .collect()
            })
            .unwrap_or_default();

        let stroke_weight = nc
            .field("strokeWeight")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(1.0);
        let stroke_align =
            stroke_align_from_wire(nc.field("strokeAlign").and_then(KiwiValue::as_str));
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
                        paint: paint_from_kiwi(p, &var_guid_to_token),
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

        // Auto-layout mapping.
        let layout_mode = match stack_mode_str {
            Some("HORIZONTAL") => LayoutMode::Horizontal,
            Some("VERTICAL") => LayoutMode::Vertical,
            Some("GRID") => LayoutMode::Grid,
            _ => LayoutMode::None,
        };
        let (auto_layout, mut layout_sizing_h, mut layout_sizing_v) =
            if layout_mode != LayoutMode::None {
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

                let counter_axis_spacing = nc
                    .field("stackCounterSpacing")
                    .and_then(KiwiValue::as_f32)
                    .and_then(|v| v.is_finite().then_some(v));
                let align_content = match nc
                    .field("stackCounterAlignContent")
                    .and_then(KiwiValue::as_str)
                {
                    Some("STRETCH") => Some(Align::Stretch),
                    Some("SPACE_BETWEEN") => Some(Align::Center),
                    _ => None,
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
                    gap: nc
                        .field("stackSpacing")
                        .and_then(KiwiValue::as_f32)
                        .filter(|v| v.is_finite())
                        .unwrap_or(0.0),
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
                    grid_columns: Vec::new(),
                    grid_rows: Vec::new(),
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

        // Reflect child Fill sizing when parent is an auto-layout container.
        if let Some(pnc) = parent_guid.and_then(|pg| guid_to_nc.get(&pg).copied()) {
            match pnc.field("stackMode").and_then(KiwiValue::as_str) {
                Some("HORIZONTAL") if layout_grow > 0.0 && layout_sizing_h == SizingMode::Fixed => {
                    layout_sizing_h = SizingMode::Fill;
                }
                Some("VERTICAL") if layout_grow > 0.0 && layout_sizing_v == SizingMode::Fixed => {
                    layout_sizing_v = SizingMode::Fill;
                }
                _ => {}
            }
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

        let grid_placement =
            if nc.field("gridRowSpan").is_some() || nc.field("gridColumnSpan").is_some() {
                Some(GridPlacement {
                    row: None,
                    col: None,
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

        let text = if matches!(kind, NodeKind::Text | NodeKind::TextPath)
            || nc.field("textData").is_some()
        {
            Some(text_data_from_nc(nc, &var_guid_to_token))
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
            let mut fill_geometry_blobs = Vec::new();
            if let Some(fg) = nc.field("fillGeometry").and_then(KiwiValue::as_array) {
                for p in fg {
                    if winding_rule.is_none() {
                        winding_rule = p
                            .field("windingRule")
                            .and_then(KiwiValue::as_str)
                            .map(str::to_owned);
                    }
                    if let Some(bidx) = p.field("commandsBlob").and_then(KiwiValue::as_u32) {
                        fill_geometry_blobs.push(bidx);
                        if let Some(blob) = raw_blobs.get(bidx as usize)
                            && let Some(cmd) = decode_commands_blob(blob)
                        {
                            path_commands.push(cmd);
                        }
                    }
                }
            }
            let stroke_geometry_blobs: Vec<u32> = nc
                .field("strokeGeometry")
                .and_then(KiwiValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|p| p.field("commandsBlob").and_then(KiwiValue::as_u32))
                        .collect()
                })
                .unwrap_or_default();
            Some(VectorData {
                winding_rule,
                path_commands,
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

        let clips_content = nc.field("frameMaskDisabled").and_then(KiwiValue::as_bool)
            == Some(false)
            && !resize_to_fit;

        let component_id = nc
            .field("symbolData")
            .and_then(|sd| sd.field("symbolID"))
            .and_then(guid_from_kiwi)
            .filter(|g| !is_unset_guid(*g))
            .map(|g| {
                guid_to_node_id
                    .get(&g)
                    .cloned()
                    .unwrap_or_else(|| NodeId::new(g.to_string()))
            });

        let component_props = component_prop_defs_from_nc(nc);

        let mut instance_overrides = Vec::new();
        if let Some(ov_json) = read_akort_plugin(&plugins, AKORT_OVERRIDES_KEY)
            && let Ok(parsed) = serde_json::from_str::<Vec<InstanceOverride>>(ov_json)
        {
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
                                guid_to_node_id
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
                        .map(|p| paint_from_kiwi(p, &var_guid_to_token))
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
                        let tok = var_guid_to_token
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
                let col_key = col_guid_to_name
                    .get(&cg)
                    .cloned()
                    .unwrap_or_else(|| cg.to_string());
                let mode_val = mode_guid_to_id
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
                let sname = style_guid_to_name
                    .get(&sg)
                    .cloned()
                    .unwrap_or_else(|| sg.to_string());
                style_refs.insert(slot.to_owned(), sname);
            }
        }

        let icon_name = read_akort_plugin(&plugins, AKORT_ICON_NAME_KEY).map(str::to_owned);
        let image_asset = read_akort_plugin(&plugins, AKORT_IMAGE_ASSET_KEY)
            .map(str::to_owned)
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

        let record = NodeRecord {
            id: node_id.clone(),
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
            rotation: if rotation.is_finite() { rotation } else { 0.0 },
            flip_x,
            flip_y: false,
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
        };

        capture_preserved_fields(nc, guid, &mut preserved);
        doc.nodes.insert(node_id, record);
    }

    doc.preserved = Some(preserved);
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
    fn new(preserved: Option<&PreservedFigData>) -> DesignResult<Self> {
        let mut blobs = Vec::new();
        let mut by_hash = BTreeMap::new();
        if let Some(p) = preserved
            && !p.blobs.is_empty()
        {
            let max_idx = *p.blobs.keys().next_back().unwrap_or(&0) as usize;
            blobs.resize_with(max_idx + 1, Vec::new);
            for (&idx, raw_ref) in &p.blobs {
                let bytes = BASE64_STANDARD.decode(&raw_ref.bytes_b64).map_err(|err| {
                    DesignError::Codec(format!("invalid preserved blob base64: {err}"))
                })?;
                let hash = sha256_hex(&bytes);
                by_hash.entry(hash).or_insert(idx);
                blobs[idx as usize] = bytes;
            }
        }
        Ok(Self { blobs, by_hash })
    }

    fn add(&mut self, bytes: Vec<u8>) -> u32 {
        let hash = sha256_hex(&bytes);
        if let Some(&idx) = self.by_hash.get(&hash) {
            return idx;
        }
        let idx = self.blobs.len() as u32;
        self.by_hash.insert(hash, idx);
        self.blobs.push(bytes);
        idx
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

fn apply_preserved_unmodeled(
    map: &mut BTreeMap<String, KiwiValue>,
    preserved: Option<&PreservedFigData>,
    guid: WireGuid,
    invalidated: bool,
    schema: &KiwiSchema,
) {
    if invalidated {
        return;
    }
    let Some(unmodeled) = preserved.and_then(|p| p.node_unmodeled_fields.get(&guid)) else {
        return;
    };
    for (field_name, json_val) in unmodeled {
        if map.contains_key(field_name) {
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
) -> KiwiValue {
    let mut dt = BTreeMap::new();
    dt.insert(
        "layoutSize".to_owned(),
        vector_to_kiwi(shaped.metrics.width, shaped.metrics.height),
    );

    let empty_glyph_blob = blobs.add(vec![0_u8]);
    let u16_len = text.content.encode_utf16().count();
    let mut logical_offsets = vec![0.0_f32; u16_len];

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

            let font_key = (
                run.font_family.clone(),
                run.font_weight,
                run.font_italic,
                run.face_id.clone(),
            );
            if seen_fonts.insert(font_key) {
                let spec = FontSpec {
                    family: run.font_family.clone(),
                    style: String::new(),
                    weight: run.font_weight,
                    italic: run.font_italic,
                };
                let mut fm = BTreeMap::new();
                fm.insert("key".to_owned(), font_name_to_kiwi(&spec));
                fm.insert("fontLineHeight".to_owned(), KiwiValue::Float(1.2));
                if let Some(face) = font_faces.get(&run.face_id) {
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
                let mut gm = BTreeMap::new();
                gm.insert("commandsBlob".to_owned(), KiwiValue::Uint(empty_glyph_blob));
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
    KiwiValue::Object(dt)
}

fn build_text_data_kiwi(
    text: &TextData,
    schema: &KiwiSchema,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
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

    if !text.runs.is_empty() {
        let u16_len = text.content.encode_utf16().count();
        let mut char_ids = vec![0_u32; u16_len];
        let mut style_entries: Vec<(u32, &TextStyle)> = Vec::new();
        let mut style_key_to_id: BTreeMap<String, u32> = BTreeMap::new();
        let mut next_id = 1_u32;

        for run in &text.runs {
            let key = serde_json::to_string(&run.style).unwrap_or_default();
            let sid = *style_key_to_id.entry(key).or_insert_with(|| {
                let assigned = next_id;
                next_id += 1;
                style_entries.push((assigned, &run.style));
                assigned
            });
            let u16_start = utf8_offset_to_utf16(&text.content, run.start);
            let u16_end = utf8_offset_to_utf16(&text.content, run.end).min(u16_len);
            for slot in char_ids.iter_mut().take(u16_end).skip(u16_start) {
                *slot = sid;
            }
        }

        let mut override_table = Vec::with_capacity(style_entries.len());
        for (sid, style) in style_entries {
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
            if let Some(color) = style.color {
                let paint = Paint {
                    visible: true,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    kind: PaintKind::Solid {
                        color,
                        token_ref: style.color_token.clone(),
                    },
                };
                ov.insert(
                    "fillPaints".to_owned(),
                    KiwiValue::Array(vec![paint_to_kiwi(&paint, schema, resolve_var_guid)]),
                );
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
    node: &NodeRecord,
    prepared: Option<&'a PreparedRenderData>,
) -> Option<&'a crate::ir::CompiledGeometry> {
    let prep = prepared?;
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

pub fn compile_fig(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
) -> DesignResult<Vec<u8>> {
    let preserved = doc.preserved.as_ref();

    let owned_schema = if let Some(p) = preserved
        && !p.schema_blob.is_empty()
    {
        Some(decode_binary_schema(&p.schema_blob)?)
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
    let schema: &KiwiSchema = match owned_schema.as_ref() {
        Some(s) => s,
        None => default_fig_schema(),
    };

    let container_version = preserved
        .map(|p| p.container_version)
        .filter(|&v| v > 0)
        .unwrap_or(FIG_KIWI_DEFAULT_VERSION);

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

    let mut page_id_to_guid: BTreeMap<NodeId, WireGuid> = BTreeMap::new();
    for page in &effective_pages {
        let g = preserved
            .and_then(|p| p.source_to_wire.get(&page.id).copied())
            .or_else(|| doc.nodes.get(&page.id).and_then(|n| n.wire_guid))
            .unwrap_or_else(|| alloc.alloc_deterministic(&format!("page:{}", page.id.as_str()), 1));
        page_id_to_guid.insert(page.id.clone(), g);
        node_id_to_guid.entry(page.id.clone()).or_insert(g);
    }

    let needs_internal_canvas = !doc.collections.is_empty() || !doc.styles.is_empty();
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
    let mut var_short_to_info: BTreeMap<String, (WireGuid, VariableType)> = BTreeMap::new();
    let mut style_name_to_guid: BTreeMap<String, WireGuid> = BTreeMap::new();

    for (col_name, col) in &doc.collections {
        let cg = preserved
            .and_then(|p| {
                p.resource_guids
                    .get(&format!("collection:{col_name}"))
                    .copied()
            })
            .unwrap_or_else(|| alloc.alloc_deterministic(&format!("collection:{col_name}"), 2));
        col_name_to_guid.insert(col_name.clone(), cg);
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
            let full = format!("{col_name}/{var_name}");
            var_token_to_info.insert(full, (vg, var_def.var_type));
            var_short_to_info
                .entry(var_name.clone())
                .or_insert((vg, var_def.var_type));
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
    }

    let resolve_var_guid = |tok: &str| -> Option<(WireGuid, VariableType)> {
        let trimmed = tok.strip_prefix('$').unwrap_or(tok);
        if let Some(&info) = var_token_to_info.get(trimmed) {
            return Some(info);
        }
        if let Some(&info) = var_short_to_info.get(trimmed) {
            return Some(info);
        }
        if let Some((s, l)) = trimmed.split_once(':')
            && let (Ok(sid), Ok(lid)) = (s.parse::<u32>(), l.parse::<u32>())
        {
            return Some((WireGuid::new(sid, lid), VariableType::Float));
        }
        None
    };

    let mut blobs = BlobTable::new(preserved)?;
    let mut node_changes: Vec<KiwiValue> = Vec::new();
    let invalidated_set = prepared.map(|p| &p.invalidated_nodes);
    let empty_fonts = BTreeMap::new();
    let font_faces = prepared.map_or(&empty_fonts, |p| &p.font_faces);

    // 1. DOCUMENT NodeChange
    {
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
        if let Some(plugins) = preserved.and_then(|p| p.plugin_data.get(&doc_guid))
            && !plugins.is_empty()
        {
            nc.insert("pluginData".to_owned(), plugin_data_to_kiwi(plugins));
        }
        apply_preserved_unmodeled(&mut nc, preserved, doc_guid, false, schema);
        node_changes.push(KiwiValue::Object(nc));
    }

    // 2. Pages (CANVAS) and their scene subtrees.
    let mut emitted_nodes: BTreeSet<NodeId> = BTreeSet::new();
    for (page_idx, page) in effective_pages.iter().enumerate() {
        let page_guid = page_id_to_guid[&page.id];
        let mut nc = BTreeMap::new();
        nc.insert("guid".to_owned(), guid_to_kiwi(page_guid));
        nc.insert("phase".to_owned(), KiwiValue::enum_named("CREATED"));
        let mut pi = BTreeMap::new();
        pi.insert("guid".to_owned(), guid_to_kiwi(doc_guid));
        pi.insert(
            "position".to_owned(),
            KiwiValue::String(fractional_position(page_idx)),
        );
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
        if let Some(plugins) = preserved.and_then(|p| p.plugin_data.get(&page_guid))
            && !plugins.is_empty()
        {
            nc.insert("pluginData".to_owned(), plugin_data_to_kiwi(plugins));
        }
        apply_preserved_unmodeled(&mut nc, preserved, page_guid, false, schema);
        if !nc.contains_key("pageType") {
            nc.insert("pageType".to_owned(), KiwiValue::enum_named("DESIGN"));
        }
        node_changes.push(KiwiValue::Object(nc));

        let roots: Vec<NodeId> = if !page.root_children.is_empty() {
            page.root_children.clone()
        } else if let Some(page_rec) = doc.nodes.get(&page.id) {
            page_rec.children.clone()
        } else {
            Vec::new()
        };

        let mut stack: Vec<(NodeId, WireGuid, Option<NodeId>, usize)> = Vec::new();
        for (idx, child_id) in roots.iter().enumerate().rev() {
            stack.push((child_id.clone(), page_guid, None, idx));
        }

        while let Some((nid, parent_guid, parent_node_id, sibling_idx)) = stack.pop() {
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
            let is_invalidated = invalidated_set.is_some_and(|set| set.contains(&nid));
            let parent_node = parent_node_id.as_ref().and_then(|pid| doc.nodes.get(pid));
            let compiled_geom = find_compiled_geometry(node, prepared);

            let mut nc = BTreeMap::new();
            nc.insert("guid".to_owned(), guid_to_kiwi(guid));
            nc.insert("phase".to_owned(), KiwiValue::enum_named("CREATED"));

            let pos_key = if !node.order_key.is_empty() {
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
            if !node.visible || !should_omit_default(preserved, guid, is_invalidated, "visible") {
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

            // Geometry: prefer PreparedRenderData when invalidated or newly authored without saved geometry.
            let (out_w, out_h, out_transform) = if let Some(cg) = compiled_geom
                && (is_invalidated
                    || preserved
                        .and_then(|p| p.saved_geometry.get(&guid))
                        .is_none())
            {
                let mut t = node.transform;
                t.m02 = cg.layout.x;
                t.m12 = cg.layout.y;
                (cg.layout.width, cg.layout.height, t)
            } else if !is_invalidated
                && let Some(saved) = preserved.and_then(|p| p.saved_geometry.get(&guid))
                && (saved.size_x - node.width).abs() < 1e-4
                && (saved.size_y - node.height).abs() < 1e-4
            {
                (saved.size_x, saved.size_y, saved.transform)
            } else {
                (node.width, node.height, node.transform)
            };
            nc.insert("size".to_owned(), vector_to_kiwi(out_w, out_h));
            nc.insert("transform".to_owned(), matrix_to_kiwi(out_transform));

            if node.kind != NodeKind::Vector {
                let disabled = !node.clips_content;
                if !disabled
                    || !should_omit_default(preserved, guid, is_invalidated, "frameMaskDisabled")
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
                    .map(|p| paint_to_kiwi(p, schema, &resolve_var_guid))
                    .collect();
                nc.insert("fillPaints".to_owned(), KiwiValue::Array(paints));
            }

            // Strokes
            if !node.strokes.is_empty() {
                let first = &node.strokes[0];
                let spaints: Vec<KiwiValue> = node
                    .strokes
                    .iter()
                    .map(|s| paint_to_kiwi(&s.paint, schema, &resolve_var_guid))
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
                    LayoutMode::Grid | LayoutMode::None => (SizingMode::Fixed, SizingMode::Fixed),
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
                    || !should_omit_default(preserved, guid, is_invalidated, "stackCounterSpacing")
                {
                    nc.insert("stackCounterSpacing".to_owned(), KiwiValue::Float(f32::NAN));
                }
                if let Some(ac) = al.align_content {
                    let wire_ac = match ac {
                        Align::Stretch => "STRETCH",
                        Align::Center => "SPACE_BETWEEN",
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
                if let Some(net_idx) = vec_data.network_blob_index {
                    let mut vd = BTreeMap::new();
                    vd.insert("vectorNetworkBlob".to_owned(), KiwiValue::Uint(net_idx));
                    vd.insert("normalizedSize".to_owned(), vector_to_kiwi(out_w, out_h));
                    nc.insert("vectorData".to_owned(), KiwiValue::Object(vd));
                }
                let winding = vec_data
                    .winding_rule
                    .as_deref()
                    .filter(|w| *w == "ODD" || *w == "NONZERO")
                    .unwrap_or("NONZERO");
                if !vec_data.fill_geometry_blobs.is_empty() {
                    let fg: Vec<KiwiValue> = vec_data
                        .fill_geometry_blobs
                        .iter()
                        .map(|&idx| {
                            let mut pm = BTreeMap::new();
                            pm.insert("windingRule".to_owned(), KiwiValue::enum_named(winding));
                            pm.insert("commandsBlob".to_owned(), KiwiValue::Uint(idx));
                            KiwiValue::Object(pm)
                        })
                        .collect();
                    nc.insert("fillGeometry".to_owned(), KiwiValue::Array(fg));
                } else if !vec_data.path_commands.is_empty() {
                    let fg: Vec<KiwiValue> = vec_data
                        .path_commands
                        .iter()
                        .map(|cmd| {
                            let idx = blobs.add(encode_commands_blob(cmd));
                            let mut pm = BTreeMap::new();
                            pm.insert("windingRule".to_owned(), KiwiValue::enum_named(winding));
                            pm.insert("commandsBlob".to_owned(), KiwiValue::Uint(idx));
                            KiwiValue::Object(pm)
                        })
                        .collect();
                    nc.insert("fillGeometry".to_owned(), KiwiValue::Array(fg));
                }
                if !vec_data.stroke_geometry_blobs.is_empty() {
                    let sg: Vec<KiwiValue> = vec_data
                        .stroke_geometry_blobs
                        .iter()
                        .map(|&idx| {
                            let mut pm = BTreeMap::new();
                            pm.insert("windingRule".to_owned(), KiwiValue::enum_named(winding));
                            pm.insert("commandsBlob".to_owned(), KiwiValue::Uint(idx));
                            KiwiValue::Object(pm)
                        })
                        .collect();
                    nc.insert("strokeGeometry".to_owned(), KiwiValue::Array(sg));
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
                nc.insert(
                    "textData".to_owned(),
                    build_text_data_kiwi(text, schema, &resolve_var_guid),
                );

                // Reuse preserved derivedTextData verbatim for untouched nodes; otherwise consume PreparedRenderData.
                if !is_invalidated
                    && let Some(snap) = preserved.and_then(|p| p.derived_text.get(&guid))
                    && let Ok(dt_val) = json_to_kiwi_for_type(
                        schema,
                        &KiwiFieldType::Named("DerivedTextData".to_owned()),
                        &snap.raw_json,
                        0,
                    )
                {
                    nc.insert("derivedTextData".to_owned(), dt_val);
                } else if let Some(shaped) = compiled_geom.and_then(|g| g.derived_text.as_ref()) {
                    nc.insert(
                        "derivedTextData".to_owned(),
                        build_derived_text_from_shaped(text, shaped, font_faces, &mut blobs),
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
                                td.insert("characters".to_owned(), KiwiValue::String(s.clone()));
                                entry.insert("textData".to_owned(), KiwiValue::Object(td));
                            }
                            OverrideValue::Visible(v) => {
                                entry.insert("visible".to_owned(), KiwiValue::Bool(*v));
                            }
                            OverrideValue::Fills(paints) => {
                                let kp: Vec<KiwiValue> = paints
                                    .iter()
                                    .map(|p| paint_to_kiwi(p, schema, &resolve_var_guid))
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
                if let Some(sname) = node.style_refs.get(slot)
                    && let Some(&sg) = style_name_to_guid.get(sname)
                {
                    let mut sr = BTreeMap::new();
                    sr.insert("guid".to_owned(), guid_to_kiwi(sg));
                    nc.insert(wire_field.to_owned(), KiwiValue::Object(sr));
                }
            }

            // PluginData: preserve all foreign entries verbatim, upsert akort.design semantic_id & hints.
            let mut plugins = preserved
                .and_then(|p| p.plugin_data.get(&guid))
                .cloned()
                .unwrap_or_default();
            if let Some(sid) = &node.source_id {
                upsert_akort_plugin(&mut plugins, AKORT_SEMANTIC_ID_KEY, sid.as_str().to_owned());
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
                upsert_akort_plugin(&mut plugins, AKORT_IMAGE_ASSET_KEY, img.clone());
            }
            if let Some(slot) = &node.slot_name {
                upsert_akort_plugin(&mut plugins, AKORT_SLOT_NAME_KEY, slot.clone());
            }
            if !node.instance_overrides.is_empty()
                && let Ok(ov_json) = serde_json::to_string(&node.instance_overrides)
            {
                upsert_akort_plugin(&mut plugins, AKORT_OVERRIDES_KEY, ov_json);
            }
            if !plugins.is_empty() {
                nc.insert("pluginData".to_owned(), plugin_data_to_kiwi(&plugins));
            }

            apply_preserved_unmodeled(&mut nc, preserved, guid, is_invalidated, schema);
            node_changes.push(KiwiValue::Object(nc));

            for (cidx, child_id) in node.children.iter().enumerate().rev() {
                stack.push((child_id.clone(), guid, Some(nid.clone()), cidx));
            }
        }
    }

    // 3. Internal canvas for VariableCollections, Variables, and SharedStyles.
    if needs_internal_canvas {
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
        apply_preserved_unmodeled(&mut ic, preserved, internal_canvas_guid, false, schema);
        node_changes.push(KiwiValue::Object(ic));

        let mut internal_idx = 0_usize;

        // Emit VARIABLE_SET and VARIABLE records
        for (col_name, col) in &doc.collections {
            let cg = col_name_to_guid[col_name];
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

            // Order modes by preserved.mode_order when present, else default_mode first then remaining modes.
            let ordered_modes: Vec<&VariableMode> =
                if let Some(order) = preserved.and_then(|p| p.mode_order.get(col_name)) {
                    let mut list = Vec::new();
                    let mut seen = BTreeSet::new();
                    for mid in order {
                        if let Some(m) = col.modes.iter().find(|m| &m.id == mid) {
                            seen.insert(m.id.as_str());
                            list.push(m);
                        }
                    }
                    for m in &col.modes {
                        if !seen.contains(m.id.as_str()) {
                            list.push(m);
                        }
                    }
                    list
                } else {
                    let mut list = Vec::with_capacity(col.modes.len());
                    if let Some(def) = col.modes.iter().find(|m| m.id == col.default_mode) {
                        list.push(def);
                    }
                    for m in &col.modes {
                        if m.id != col.default_mode {
                            list.push(m);
                        }
                    }
                    list
                };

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
            apply_preserved_unmodeled(&mut c_nc, preserved, cg, false, schema);
            node_changes.push(KiwiValue::Object(c_nc));

            for (vidx, (var_name, var_def)) in col.variables.iter().enumerate() {
                let vg = var_pair_to_guid[&(col_name.clone(), var_name.clone())];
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
                apply_preserved_unmodeled(&mut v_nc, preserved, vg, false, schema);
                node_changes.push(KiwiValue::Object(v_nc));
            }
        }

        // Emit SharedStyle records
        for (style_name, style) in &doc.styles {
            let sg = style_name_to_guid[style_name];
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
                    .map(|p| paint_to_kiwi(p, schema, &resolve_var_guid))
                    .collect();
                s_nc.insert("fillPaints".to_owned(), KiwiValue::Array(kp));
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
            apply_preserved_unmodeled(&mut s_nc, preserved, sg, false, schema);
            node_changes.push(KiwiValue::Object(s_nc));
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

    let data_raw = encode_message(schema, "Message", &KiwiValue::Object(message))?;
    let canvas_fig = encode_fig_container(
        FigContainerKind::Design,
        container_version,
        schema_raw_bytes,
        &data_raw,
    )?;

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

    let mut zip_entries = BTreeMap::new();
    zip_entries.insert(
        "canvas.fig".to_owned(),
        ZipWriteEntry {
            data: canvas_fig,
            deflate: true,
        },
    );
    zip_entries.insert(
        "meta.json".to_owned(),
        ZipWriteEntry {
            data: meta_bytes,
            deflate: true,
        },
    );
    zip_entries.insert(
        "thumbnail.png".to_owned(),
        ZipWriteEntry {
            data: MINIMAL_THUMBNAIL_PNG.to_vec(),
            deflate: false,
        },
    );
    for (hash, data) in &assets.blobs {
        let key = format!("images/{}", hash.to_ascii_lowercase());
        zip_entries.insert(
            key,
            ZipWriteEntry {
                data: data.clone(),
                deflate: false,
            },
        );
    }

    write_zip_archive(&zip_entries)
}
