mod thumbnail;

use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BindingField, BlendMode, ColorRgba, GradientInterpolation, GradientStop,
    HUE_METHODS, HueMethod, INTERPOLATION_SPACES, ImageFilters, ImageScaleMode, InterpolationSpace,
    NodeKind, NodeRecord, Paint, PaintKind, PatternAlignment, PatternPaint, PatternTileType,
    PreservedFigData, PropertyValue, StrokeCap, TextPaintSource, ThemeOverlay, Transform2D,
    UnknownPaintRaw, VariableType, VariableValue, WireGuid, effective_binding, has_visible_stroke,
    names_of, text_paint_source,
};
use crate::kiwi::schema_table::{
    KiwiFieldType, KiwiSchema, KiwiValue, decode_message_exact, encode_message, kiwi_to_property,
    property_to_kiwi_for_type,
};
use crate::variables::resolve::{find_collection, resolve_token_ref};

use super::PAINT_FILTER_CONTRAST_SCALE;
pub(crate) use super::effects::RawStylePaintDecoder;
pub(super) use super::effects::{effect_for, effect_from_kiwi, effect_to_kiwi};
use super::utf::{
    blend_mode_from_wire, blend_mode_to_wire, color_from_kiwi, color_to_kiwi, guid_from_kiwi,
    hex_or_utf8_bytes, is_unset_guid, matrix_from_kiwi, matrix_to_kiwi, should_omit_default,
    stroke_align_to_wire, stroke_cap_to_wire, stroke_join_to_wire, vector_from_kiwi,
};
use super::variables::{extract_alias_guid, make_variable_alias_data};
use super::wire_images::WireImages;
pub(super) use thumbnail::{
    remap_raw_paint_image_hash, resolve_export_image_wire_key, resolve_imported_image_hash,
};

fn encode_unknown_paint_raw(schema: &KiwiSchema, p: &KiwiValue) -> UnknownPaintRaw {
    match encode_message(schema, "Paint", p) {
        Ok(kiwi_bytes) => UnknownPaintRaw::from_kiwi_bytes(kiwi_bytes),
        Err(_) => UnknownPaintRaw::from_metadata(kiwi_to_property(p)),
    }
}

pub(super) fn decode_unknown_raw(
    schema: &KiwiSchema,
    type_name: &str,
    kiwi_bytes: &[u8],
    metadata: Option<&PropertyValue>,
) -> DesignResult<Option<BTreeMap<String, KiwiValue>>> {
    let from_meta = |meta: &PropertyValue| match property_to_kiwi_for_type(
        schema,
        &KiwiFieldType::Named(type_name.to_owned()),
        meta,
        0,
    ) {
        Ok(KiwiValue::Object(m)) => Ok(Some(m)),
        Ok(other) => Err(DesignError::Codec(format!(
            "invalid {type_name} metadata: expected object, got {other:?}"
        ))),
        Err(err) => Err(DesignError::Codec(format!(
            "invalid {type_name} metadata: {err}"
        ))),
    };
    if !kiwi_bytes.is_empty() {
        return match decode_message_exact(schema, type_name, kiwi_bytes) {
            Ok(KiwiValue::Object(m)) => Ok(Some(m)),
            Ok(other) => Err(DesignError::Codec(format!(
                "invalid {type_name} kiwi_bytes: expected object, got {other:?}"
            ))),
            Err(decode_err) => {
                if let Some(meta) = metadata
                    && !matches!(meta, PropertyValue::Null)
                    && let Ok(Some(m)) = from_meta(meta)
                {
                    return Ok(Some(m));
                }
                Err(DesignError::Codec(format!(
                    "invalid {type_name} kiwi_bytes: {decode_err}"
                )))
            }
        };
    }
    match metadata {
        None | Some(PropertyValue::Null) => Ok(None),
        Some(meta) => from_meta(meta),
    }
}

fn decode_unknown_paint_raw(
    schema: &KiwiSchema,
    raw: &UnknownPaintRaw,
) -> DesignResult<Option<BTreeMap<String, KiwiValue>>> {
    decode_unknown_raw(schema, "Paint", &raw.kiwi_bytes, raw.metadata.as_ref())
}

impl PatternPaint {
    /// Decodes the raw bytes of a pattern paint; `None` when it holds nothing at all.
    ///
    /// `schema` is the one of the document, which encoded the bytes.
    pub(crate) fn from_raw(
        schema: &KiwiSchema,
        raw: &UnknownPaintRaw,
    ) -> DesignResult<Option<Self>> {
        decode_unknown_paint_raw(schema, raw)?
            .map(|fields| Self::from_kiwi(&KiwiValue::Object(fields)))
            .transpose()
    }

    fn from_kiwi(paint: &KiwiValue) -> DesignResult<Self> {
        let text = |field: &str| paint.field(field).and_then(KiwiValue::as_str);
        let number = |field: &str| paint.field(field).and_then(KiwiValue::as_f32);
        let unknown = |field: &str, value: &str| {
            DesignError::Codec(format!("unknown pattern {field} `{value}`"))
        };
        let alignment = |field: &str| match text(field) {
            None | Some("START") => Ok(PatternAlignment::Start),
            Some("CENTER") => Ok(PatternAlignment::Center),
            Some("END") => Ok(PatternAlignment::End),
            Some(other) => Err(unknown(field, other)),
        };
        let tile_type = match text("patternTileType") {
            None | Some("RECTANGULAR") => PatternTileType::Rectangular,
            Some("HORIZONTAL_HEXAGONAL") => PatternTileType::HorizontalHexagonal,
            Some("VERTICAL_HEXAGONAL") => PatternTileType::VerticalHexagonal,
            Some(other) => return Err(unknown("patternTileType", other)),
        };
        // `spacing` is the older field with one value for both axes.
        let spacing = match paint.field("patternSpacing").and_then(vector_from_kiwi) {
            Some((x, y)) => [x, y],
            None => [number("spacing").unwrap_or(0.0); 2],
        };
        let is_moved = paint
            .field("transform")
            .and_then(matrix_from_kiwi)
            .is_some_and(|matrix| matrix != Transform2D::identity());
        Ok(Self {
            source: paint
                .field("sourceNodeId")
                .and_then(guid_from_kiwi)
                .filter(|guid| !is_unset_guid(*guid)),
            tile_type,
            scaling_factor: number("scale").unwrap_or(1.0),
            spacing,
            horizontal_alignment: alignment("horizontalAlignment")?,
            vertical_alignment: alignment("verticalAlignment")?,
            has_transform: is_moved || number("rotation").is_some_and(|angle| angle != 0.0),
        })
    }
}

pub(super) fn unknown_kind_enum(schema: &KiwiSchema, enum_name: &str, kind: &str) -> KiwiValue {
    if schema.enum_value(enum_name, kind).is_some() {
        KiwiValue::enum_named(kind)
    } else if let Some(num) = kind
        .strip_prefix("UNKNOWN_")
        .and_then(|s| s.parse::<u32>().ok())
    {
        KiwiValue::Enum(kind.to_owned(), num)
    } else {
        KiwiValue::enum_named("CUSTOM")
    }
}

pub(super) fn paint_from_kiwi(
    p: &KiwiValue,
    schema: &KiwiSchema,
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

    let mut kind = match paint_type {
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
            interpolation: Default::default(),
        },
        "GRADIENT_RADIAL" => PaintKind::GradientRadial {
            stops: parse_stops(),
            transform: p
                .field("transform")
                .and_then(matrix_from_kiwi)
                .unwrap_or_default(),
            interpolation: Default::default(),
        },
        "GRADIENT_ANGULAR" => PaintKind::GradientAngular {
            stops: parse_stops(),
            transform: p
                .field("transform")
                .and_then(matrix_from_kiwi)
                .unwrap_or_default(),
            interpolation: Default::default(),
        },
        "GRADIENT_DIAMOND" => PaintKind::GradientDiamond {
            stops: parse_stops(),
            transform: p
                .field("transform")
                .and_then(matrix_from_kiwi)
                .unwrap_or_default(),
            interpolation: Default::default(),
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
            // Figma always writes one; the identity shows the whole image, as no transform does.
            let image_transform = p
                .field("transform")
                .and_then(matrix_from_kiwi)
                .filter(|&placed| placed != Transform2D::identity());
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
            let rotation = p.field("rotation").and_then(KiwiValue::as_f32);
            PaintKind::Image {
                asset_hash,
                scale_mode,
                image_transform,
                scaling_factor,
                filters,
                rotation: rotation.filter(|v| v.is_finite()).unwrap_or(0.0),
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
            raw: encode_unknown_paint_raw(schema, p),
        },
        other => PaintKind::Custom {
            kind: other.to_owned(),
            raw: encode_unknown_paint_raw(schema, p),
        },
    };

    if let Some(interpolation) = kind.interpolation_mut() {
        *interpolation = interpolation_from_kiwi(p);
    }

    Paint {
        visible,
        opacity,
        blend_mode,
        kind,
    }
}

/// Without a space of its own a gradient has no use for the way of its hue, which files state all the same.
fn interpolation_from_kiwi(paint: &KiwiValue) -> GradientInterpolation {
    let word = |field: &str| paint.field(field).and_then(KiwiValue::as_str);
    let space = INTERPOLATION_SPACES
        .iter()
        .find(|(_, wire, _)| word("interpolationColorSpace") == Some(*wire));
    match space {
        None | Some((InterpolationSpace::Default, ..)) => GradientInterpolation::default(),
        Some((space, ..)) => {
            let mut hues = HUE_METHODS.iter();
            let hue = hues.find(|(_, wire, _)| word("interpolationHueMethod") == Some(*wire));
            GradientInterpolation {
                space: *space,
                hue: hue.map_or(HueMethod::default(), |(hue, ..)| *hue),
            }
        }
    }
}

/// Moves solid alpha into paint opacity; a token's alpha replaces `opacity` because the bake keeps both.
pub(super) fn solid_wire_alpha(
    color: ColorRgba,
    opacity: f32,
    has_token: bool,
) -> (ColorRgba, f32) {
    if color.a < 1.0 {
        let alpha = if has_token {
            color.a
        } else {
            opacity * color.a
        };
        (ColorRgba { a: 1.0, ..color }, alpha.clamp(0.0, 1.0))
    } else {
        (color, opacity)
    }
}

/// The fields that name an image; the schema of an older file may lack some of them.
fn known_image_fields(
    asset_hash: &str,
    schema: &KiwiSchema,
    images: &WireImages,
) -> DesignResult<impl Iterator<Item = (String, KiwiValue)>> {
    let fields = images.paint_fields(asset_hash)?.into_iter();
    let known = fields.filter(|(field, _)| schema.field_of("Paint", field).is_some());
    Ok(known.map(|(field, value)| (field.to_owned(), value)))
}

pub(super) fn paint_to_kiwi(
    paint: &Paint,
    schema: &KiwiSchema,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    sha256_to_wire: &WireImages,
) -> DesignResult<KiwiValue> {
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

    if let Some(own) = paint.kind.interpolation().filter(|own| !own.is_default()) {
        for (field, word) in [
            (
                "interpolationColorSpace",
                names_of(own.space, &INTERPOLATION_SPACES).0,
            ),
            ("interpolationHueMethod", names_of(own.hue, &HUE_METHODS).0),
        ] {
            if schema.field_of("Paint", field).is_none() {
                return Err(DesignError::Codec(format!(
                    "the .fig version of this file has no gradients that mix in {}",
                    names_of(own.space, &INTERPOLATION_SPACES).1
                )));
            }
            map.insert(field.to_owned(), KiwiValue::enum_named(word));
        }
    }

    match &paint.kind {
        PaintKind::Solid { color, token_ref } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("SOLID"));
            let (color, opacity) = solid_wire_alpha(*color, paint.opacity, token_ref.is_some());
            map.insert("color".to_owned(), color_to_kiwi(color));
            map.insert("opacity".to_owned(), KiwiValue::Float(opacity));
            if let Some(tok) = token_ref
                && let Some((vg, _)) = resolve_var_guid(tok)
            {
                map.insert("colorVar".to_owned(), make_variable_alias_data(vg, "COLOR"));
            }
        }
        PaintKind::GradientLinear {
            stops, transform, ..
        } => {
            emit_gradient(&mut map, "GRADIENT_LINEAR", stops, *transform);
        }
        PaintKind::GradientRadial {
            stops, transform, ..
        } => {
            emit_gradient(&mut map, "GRADIENT_RADIAL", stops, *transform);
        }
        PaintKind::GradientAngular {
            stops, transform, ..
        } => {
            emit_gradient(&mut map, "GRADIENT_ANGULAR", stops, *transform);
        }
        PaintKind::GradientDiamond {
            stops, transform, ..
        } => {
            emit_gradient(&mut map, "GRADIENT_DIAMOND", stops, *transform);
        }
        PaintKind::Image {
            asset_hash,
            scale_mode,
            image_transform,
            scaling_factor,
            filters,
            rotation,
        } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("IMAGE"));
            map.extend(known_image_fields(asset_hash, schema, sha256_to_wire)?);
            map.insert("rotation".to_owned(), KiwiValue::Float(*rotation));
            let mode_str = match scale_mode {
                ImageScaleMode::Fill => "FILL",
                ImageScaleMode::Fit => "FIT",
                ImageScaleMode::Crop => "STRETCH",
                ImageScaleMode::Tile => "TILE",
            };
            map.insert("imageScaleMode".to_owned(), KiwiValue::enum_named(mode_str));
            let placed = image_transform.unwrap_or_else(Transform2D::identity);
            map.insert("transform".to_owned(), matrix_to_kiwi(placed));
            map.insert("scale".to_owned(), KiwiValue::Float(*scaling_factor));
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
                map.extend(known_image_fields(poster, schema, sha256_to_wire)?);
            }
        }
        PaintKind::Pattern { raw } => {
            if let Some(raw_map) = decode_unknown_paint_raw(schema, raw)? {
                map.extend(raw_map);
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
            if let Some(raw_map) = decode_unknown_paint_raw(schema, raw)? {
                map.extend(raw_map);
            }
            map.insert(
                "type".to_owned(),
                unknown_kind_enum(schema, "PaintType", kind),
            );
            map.insert("opacity".to_owned(), KiwiValue::Float(paint.opacity));
            map.insert("visible".to_owned(), KiwiValue::Bool(paint.visible));
            map.insert(
                "blendMode".to_owned(),
                KiwiValue::enum_named(blend_mode_to_wire(paint.blend_mode)),
            );
        }
    }

    Ok(KiwiValue::Object(map))
}

pub(super) fn extract_raw_override_non_solid_paints(
    raw_text_data: Option<&KiwiValue>,
    sha256_to_wire: &WireImages,
) -> BTreeMap<u32, Vec<(bool, KiwiValue)>> {
    let mut out = BTreeMap::new();
    let Some(table) = raw_text_data
        .and_then(|r| r.field("styleOverrideTable"))
        .and_then(KiwiValue::as_array)
    else {
        return out;
    };
    for entry in table {
        let Some(orig_sid) = entry
            .field("styleID")
            .and_then(KiwiValue::as_u32)
            .filter(|&v| v > 0)
        else {
            continue;
        };
        let Some(paints) = entry
            .field("fillPaints")
            .and_then(KiwiValue::as_array)
            .filter(|arr| !arr.is_empty())
        else {
            continue;
        };
        let has_non_solid = paints
            .iter()
            .any(|p| p.field("type").and_then(KiwiValue::as_str) != Some("SOLID"));
        if !has_non_solid {
            continue;
        }
        let converted: Vec<(bool, KiwiValue)> = paints
            .iter()
            .map(|p| {
                let is_solid = p.field("type").and_then(KiwiValue::as_str) == Some("SOLID");
                let mut val = p.clone();
                remap_raw_paint_image_hash(&mut val, sha256_to_wire);
                (is_solid, val)
            })
            .collect();
        if !converted.is_empty() {
            out.insert(orig_sid, converted);
        }
    }
    out
}

fn pinned_mode_overlay(doc: &AkDesignDocument, node: &NodeRecord) -> DesignResult<ThemeOverlay> {
    let mut chain = vec![node];
    let mut seen = BTreeSet::from([&node.id]);
    let mut cursor = node.parent.as_ref();
    while let Some(id) = cursor
        && let Some(parent) = doc.nodes.get(id)
    {
        if !seen.insert(id) {
            return Err(DesignError::Validation(format!(
                "node parent cycle detected involving `{id}`"
            )));
        }
        chain.push(parent);
        cursor = parent.parent.as_ref();
    }
    let mut overlay = ThemeOverlay::default();
    for ancestor in chain.into_iter().rev() {
        for (collection, mode) in &ancestor.pinned_modes {
            if let Some((key, _)) = find_collection(doc, collection) {
                overlay.active_modes.insert(key.to_owned(), mode.clone());
            }
        }
    }
    Ok(overlay)
}

/// Concrete colour of `token` under the modes pinned on `node` and its ancestors.
pub(super) fn resolve_token_color(
    doc: &AkDesignDocument,
    node: Option<&NodeRecord>,
    token: &str,
) -> DesignResult<ColorRgba> {
    let fail = |reason: String| {
        let owner = node.map_or_else(|| "document".to_owned(), |n| format!("node `{}`", n.id));
        DesignError::Validation(format!(
            "{owner}: cannot resolve colour token `{token}`: {reason}"
        ))
    };
    let overlay = node
        .map(|n| pinned_mode_overlay(doc, n))
        .transpose()
        .map_err(|err| fail(err.to_string()))?
        .unwrap_or_default();
    match resolve_token_ref(doc, token, Some(&overlay), None) {
        Ok(VariableValue::Color(color)) => Ok(color),
        Ok(other) => Err(fail(format!("expected a colour, got {other:?}"))),
        Err(err) => Err(fail(err.to_string())),
    }
}

/// Opaque solid for a text colour; a token is resolved only when `color` is absent.
pub(super) fn text_color_paint(
    doc: &AkDesignDocument,
    node: Option<&NodeRecord>,
    color: Option<ColorRgba>,
    token: Option<&str>,
) -> DesignResult<Option<Paint>> {
    let color = match (color, token) {
        (Some(color), _) => color,
        (None, Some(token)) => resolve_token_color(doc, node, token)?,
        (None, None) => return Ok(None),
    };
    Ok(Some(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color,
            token_ref: token.map(str::to_owned),
        },
    }))
}

/// Paints a text node exports by default, which its spans inherit.
pub(super) fn text_default_paints(
    doc: &AkDesignDocument,
    node: &NodeRecord,
) -> DesignResult<Vec<Paint>> {
    if !node.fills.is_empty() {
        return Ok(node.fills.clone());
    }
    if node.text.is_none() {
        return Ok(Vec::new());
    }
    let (color, token) = match text_paint_source(doc, node) {
        TextPaintSource::Fills(paints) => return Ok(paints.to_vec()),
        TextPaintSource::FillStyle { paints, .. } => {
            let mut paints = paints.to_vec();
            if let Some(bound) =
                effective_binding(&node.variable_bindings.fields, BindingField::Fill(0))
                && let Some((color, token_ref)) =
                    paints.iter_mut().find_map(|paint| match &mut paint.kind {
                        PaintKind::Solid { color, token_ref } => Some((color, token_ref)),
                        _ => None,
                    })
            {
                *color = resolve_token_color(doc, Some(node), bound)?;
                *token_ref = Some(bound.to_owned());
            }
            return Ok(paints);
        }
        TextPaintSource::Color(color) => (Some(color), None),
        TextPaintSource::ColorWithToken { color, token } => (Some(color), Some(token)),
        TextPaintSource::ColorToken(token) | TextPaintSource::FillToken(token) => {
            (None, Some(token))
        }
        TextPaintSource::StyleRef(style_ref) => {
            let name = style_ref.strip_prefix('@').unwrap_or(style_ref);
            let text_style = doc
                .styles
                .get(name)
                .or_else(|| doc.styles.values().find(|style| style.name == name))
                .and_then(|style| style.text_style.as_ref())
                .ok_or_else(|| {
                    DesignError::Validation(format!(
                        "node `{}`: text style `{name}` not found",
                        node.id
                    ))
                })?;
            (text_style.color, text_style.color_token.as_deref())
        }
        TextPaintSource::NoFill => (None, None),
        TextPaintSource::DefaultBlack if has_visible_stroke(node) => (None, None),
        // Figma draws a text without a paint as nothing.
        TextPaintSource::DefaultBlack => (Some(ColorRgba::default()), None),
    };
    Ok(text_color_paint(doc, Some(node), color, token)?
        .into_iter()
        .collect())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn export_node_fills_strokes_effects(
    nc: &mut BTreeMap<String, KiwiValue>,
    doc: &AkDesignDocument,
    node: &NodeRecord,
    guid: WireGuid,
    is_invalidated: bool,
    preserved: Option<&PreservedFigData>,
    schema: &KiwiSchema,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    sha256_to_wire: &WireImages,
) -> DesignResult<()> {
    let mut effective_fills = text_default_paints(doc, node)?;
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
                rotation: 0.0,
            },
        });
    }
    if !effective_fills.is_empty() {
        let paints: Vec<KiwiValue> = effective_fills
            .iter()
            .map(|p| paint_to_kiwi(p, schema, resolve_var_guid, sha256_to_wire))
            .collect::<DesignResult<_>>()?;
        nc.insert("fillPaints".to_owned(), KiwiValue::Array(paints));
    }

    if !node.strokes.is_empty() {
        let first = &node.strokes[0];
        let spaints: Vec<KiwiValue> = node
            .strokes
            .iter()
            .map(|s| paint_to_kiwi(&s.paint, schema, resolve_var_guid, sha256_to_wire))
            .collect::<DesignResult<_>>()?;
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

    if !node.effects.is_empty() {
        let effs: Vec<KiwiValue> = node
            .effects
            .iter()
            .map(|e| effect_to_kiwi(e, schema, resolve_var_guid))
            .collect::<DesignResult<_>>()?;
        nc.insert("effects".to_owned(), KiwiValue::Array(effs));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kiwi::schema_table::try_default_fig_schema;

    fn object<const N: usize>(entries: [(&str, KiwiValue); N]) -> KiwiValue {
        KiwiValue::Object(entries.map(|(key, value)| (key.to_owned(), value)).into())
    }

    fn import(paint: &KiwiValue) -> Paint {
        let schema = try_default_fig_schema().unwrap();
        paint_from_kiwi(paint, schema, &BTreeMap::new(), &BTreeMap::new())
    }

    fn typed(paint: &Paint) -> DesignResult<Option<PatternPaint>> {
        let PaintKind::Pattern { raw } = &paint.kind else {
            panic!("expected a pattern, got {:?}", paint.kind);
        };
        PatternPaint::from_raw(try_default_fig_schema().unwrap(), raw)
    }

    /// The paint of `15:12` in the Umcode file.
    fn pattern() -> KiwiValue {
        let source = object([
            ("sessionID", KiwiValue::Uint(15)),
            ("localID", KiwiValue::Uint(13)),
        ]);
        let gap = KiwiValue::Float(6.333_333_5);
        object([
            ("type", KiwiValue::enum_named("PATTERN")),
            ("opacity", KiwiValue::Float(0.5)),
            ("scale", KiwiValue::Float(1.0)),
            ("sourceNodeId", source),
            ("spacing", KiwiValue::Float(0.0)),
            ("patternSpacing", object([("x", gap.clone()), ("y", gap)])),
            ("patternTileType", KiwiValue::enum_named("RECTANGULAR")),
            ("verticalAlignment", KiwiValue::enum_named("START")),
            ("horizontalAlignment", KiwiValue::enum_named("START")),
        ])
    }

    #[test]
    fn a_pattern_is_typed_on_demand_and_keeps_its_wire_fields() {
        let paint = import(&pattern());
        assert_eq!(paint.opacity, 0.5);
        let expected = PatternPaint {
            source: Some(WireGuid::new(15, 13)),
            tile_type: PatternTileType::Rectangular,
            scaling_factor: 1.0,
            spacing: [6.333_333_5; 2],
            horizontal_alignment: PatternAlignment::Start,
            vertical_alignment: PatternAlignment::Start,
            has_transform: false,
        };
        assert_eq!(typed(&paint).unwrap(), Some(expected));

        let schema = try_default_fig_schema().unwrap();
        let exported = paint_to_kiwi(&paint, schema, &|_| None, &WireImages::default()).unwrap();
        assert_eq!(typed(&import(&exported)).unwrap(), Some(expected));
        for field in ["sourceNodeId", "patternSpacing", "spacing", "scale"] {
            assert_eq!(exported.field(field), pattern().field(field), "{field}");
        }
    }

    #[test]
    fn solid_wire_alpha_rows() {
        let rgba = |a| ColorRgba::new(0.1, 0.2, 0.3, a);
        for (alpha, opacity, has_token, want_alpha, want_opacity) in [
            (1.0, 0.5, false, 1.0, 0.5),
            (1.0, 0.5, true, 1.0, 0.5),
            (0.5, 0.5, false, 1.0, 0.25),
            (0.5, 0.25, true, 1.0, 0.5),
            (-0.5, 1.0, false, 1.0, 0.0),
            (-0.5, 1.0, true, 1.0, 0.0),
        ] {
            assert_eq!(
                solid_wire_alpha(rgba(alpha), opacity, has_token),
                (rgba(want_alpha), want_opacity),
                "alpha={alpha} opacity={opacity} has_token={has_token}"
            );
        }
        let (color, opacity) = solid_wire_alpha(rgba(f32::NAN), 0.5, false);
        assert!(color.a.is_nan());
        assert_eq!(opacity, 0.5);
    }
}
