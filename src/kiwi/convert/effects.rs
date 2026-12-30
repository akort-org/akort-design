use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{
    BlendMode, ColorRgba, DecodedGlass, Effect, EffectKind, EffectWord, GlassEffect, NoiseEffect,
    NoiseEffectKind, Paint, PreservedFigData, ProgressiveBlur, TextureEffect, UnknownEffectRaw,
    WireGuid, token_name_from_fig,
};
use crate::kiwi::schema_table::{
    KiwiSchema, KiwiValue, decode_binary_schema, encode_message, kiwi_to_property,
    try_default_fig_schema,
};
use crate::kiwi::stream::WireStoreReader;
use crate::limits::{DesignLimits, RequestMemoryBudget};

use super::import_pass::ImportPurpose;
use super::paints::{decode_unknown_raw, paint_from_kiwi, unknown_kind_enum};
use super::shadow_tokens::{self, ResolveVariable};
use super::utf::{
    blend_mode_from_wire, blend_mode_to_wire, color_from_kiwi, color_to_kiwi, guid_from_kiwi,
    vector_from_kiwi, vector_to_kiwi,
};
use super::variables::extract_alias_guid;

fn encode_unknown_effect_raw(schema: &KiwiSchema, e: &KiwiValue) -> UnknownEffectRaw {
    match encode_message(schema, "Effect", e) {
        Ok(kiwi_bytes) => UnknownEffectRaw::from_kiwi_bytes(kiwi_bytes),
        Err(_) => UnknownEffectRaw::from_metadata(kiwi_to_property(e)),
    }
}

fn decode_unknown_effect_raw(
    schema: &KiwiSchema,
    raw: &UnknownEffectRaw,
) -> DesignResult<Option<BTreeMap<String, KiwiValue>>> {
    decode_unknown_raw(schema, "Effect", &raw.kiwi_bytes, raw.metadata.as_ref())
}

impl GlassEffect {
    /// Decodes a raw `GLASS` effect from Kiwi wire bytes or metadata, recording any malformed defaulted fields.
    pub(crate) fn from_raw_checked(
        schema: &KiwiSchema,
        raw: &UnknownEffectRaw,
    ) -> DesignResult<Option<DecodedGlass>> {
        let Some(fields) = decode_unknown_effect_raw(schema, raw)? else {
            return Ok(None);
        };
        let obj = KiwiValue::Object(fields);
        let mut defaulted_fields = Vec::new();
        let mut get = |wire: &'static str, default: f32| match obj.field(wire) {
            None => default,
            Some(val) => match val.as_f32().filter(|v| v.is_finite()) {
                Some(v) => v,
                None => {
                    defaulted_fields.push(wire);
                    default
                }
            },
        };
        let d = Self::default();
        Ok(Some(DecodedGlass {
            effect: Self {
                depth: get("refractionRadius", d.depth),
                refraction: get("refractionIntensity", d.refraction),
                light: get("specularIntensity", d.light),
                angle_deg: get("specularAngle", d.angle_deg),
                dispersion: get("chromaticAberration", d.dispersion),
                frost: get("radius", d.frost),
                bevel: get("bevelSize", d.bevel),
                reflection: get("reflectionDistance", d.reflection),
            },
            defaulted_fields,
        }))
    }

    /// Decodes a raw `GLASS` effect from its Kiwi wire bytes or metadata.
    pub(crate) fn from_raw(
        schema: &KiwiSchema,
        raw: &UnknownEffectRaw,
    ) -> DesignResult<Option<Self>> {
        Ok(Self::from_raw_checked(schema, raw)?.map(|decoded| decoded.effect))
    }
}

impl NoiseEffect {
    fn from_kiwi(obj: &KiwiValue) -> Option<Self> {
        let kind = match obj.field("noiseType").and_then(KiwiValue::as_str)? {
            "MONOTONE" => NoiseEffectKind::Monotone,
            "DUOTONE" => NoiseEffectKind::Duotone,
            "MULTITONE" => NoiseEffectKind::Multitone,
            _ => return None,
        };
        let size = obj
            .field("noiseSize")
            .and_then(vector_from_kiwi)
            .map_or([1.0, 1.0], |(x, y)| [x, y]);
        let density = obj
            .field("density")
            .and_then(KiwiValue::as_f32)
            .unwrap_or(0.5);
        let color = obj
            .field("color")
            .and_then(color_from_kiwi)
            .unwrap_or_else(|| ColorRgba::new(0.0, 0.0, 0.0, 1.0));
        let secondary_color = obj
            .field("secondaryColor")
            .and_then(color_from_kiwi)
            .unwrap_or_else(|| ColorRgba::new(1.0, 0.0, 0.0, 1.0));
        let opacity = obj
            .field("opacity")
            .and_then(KiwiValue::as_f32)
            .unwrap_or(1.0);
        let (seed, seed_adjusted) = decode_kiwi_seed(obj.field("seed"));
        Some(Self {
            kind,
            size,
            density,
            color,
            secondary_color,
            opacity,
            seed,
            seed_adjusted,
        })
    }

    pub(crate) fn from_raw(
        schema: &KiwiSchema,
        raw: &UnknownEffectRaw,
    ) -> DesignResult<Option<Self>> {
        let Some(fields) = decode_unknown_effect_raw(schema, raw)? else {
            return Ok(None);
        };
        Ok(Self::from_kiwi(&KiwiValue::Object(fields)))
    }
}

impl TextureEffect {
    fn from_kiwi(obj: &KiwiValue) -> Self {
        let size = obj
            .field("noiseSize")
            .and_then(vector_from_kiwi)
            .map_or([1.0, 1.0], |(x, y)| [x, y]);
        let radius = obj
            .field("radius")
            .and_then(KiwiValue::as_f32)
            .unwrap_or(4.0);
        let clip_to_shape = obj
            .field("clipToShape")
            .and_then(KiwiValue::as_bool)
            .unwrap_or(true);
        let (seed, seed_adjusted) = decode_kiwi_seed(obj.field("seed"));
        Self {
            size,
            radius,
            clip_to_shape,
            seed,
            seed_adjusted,
        }
    }

    pub(crate) fn from_raw(
        schema: &KiwiSchema,
        raw: &UnknownEffectRaw,
    ) -> DesignResult<Option<Self>> {
        let Some(fields) = decode_unknown_effect_raw(schema, raw)? else {
            return Ok(None);
        };
        Ok(Some(Self::from_kiwi(&KiwiValue::Object(fields))))
    }
}

fn decode_kiwi_seed(val: Option<&KiwiValue>) -> (Option<u32>, bool) {
    let Some(v) = val else {
        return (None, false);
    };
    let (seed, adjusted) = match v {
        KiwiValue::Uint(n) => (*n, false),
        KiwiValue::Int(n) => crate::ir::effect_words::decode_seed_i64(i64::from(*n)),
        KiwiValue::Float(n) => crate::ir::effect_words::decode_seed_f64(f64::from(*n)),
        _ => (0, true),
    };
    (Some(seed), adjusted)
}

fn is_progressive(effect: &KiwiValue) -> bool {
    effect.field("blurOpType").and_then(KiwiValue::as_str) == Some("PROGRESSIVE")
}

/// An effect without a type of its own: in words if the language has them for all of it, else as its bytes.
fn raw_effect(kind: &str, effect: &KiwiValue, schema: &KiwiSchema) -> EffectKind {
    if let Some(fields) = effect.as_object() {
        let mut own = fields.clone();
        for common in ["type", "visible", "blendMode"] {
            own.remove(common);
        }
        let said = UnknownEffectRaw::from_metadata(kiwi_to_property(&KiwiValue::Object(own)));
        if let Some((word, values)) = EffectWord::of(kind, &said) {
            return word.effect(&values);
        }
    }
    EffectKind::Exotic {
        kind: kind.to_owned(),
        raw: encode_unknown_effect_raw(schema, effect),
    }
}

/// [`effect_from_kiwi`] for this import. A render-only one decodes progressive blur metadata so renderers can draw it directly.
pub(super) fn effect_for(
    effect: &KiwiValue,
    schema: &KiwiSchema,
    tokens: &BTreeMap<WireGuid, String>,
    purpose: ImportPurpose,
) -> Effect {
    let read = effect_from_kiwi(effect, schema, tokens);
    if purpose != ImportPurpose::RenderOnly {
        return read;
    }
    if crate::raster::exact::noise_field::noise_and_texture_enabled() {
        match effect.field("type").and_then(KiwiValue::as_str) {
            Some("NOISE") => {
                if let Some(noise) = NoiseEffect::from_kiwi(effect)
                    && !noise.seed_adjusted
                {
                    return Effect {
                        kind: noise.into_effect(),
                        ..read
                    };
                }
            }
            Some("GRAIN") => {
                let tex = TextureEffect::from_kiwi(effect);
                if !tex.seed_adjusted {
                    return Effect {
                        kind: tex.into_effect(),
                        ..read
                    };
                }
            }
            _ => {}
        }
    }
    if !is_progressive(effect) {
        return read;
    }
    let radius = effect
        .field("radius")
        .and_then(KiwiValue::as_f32)
        .unwrap_or(0.0);
    let start_radius = effect
        .field("startRadius")
        .and_then(KiwiValue::as_f32)
        .unwrap_or(0.0);
    let start_offset = effect
        .field("startOffset")
        .and_then(vector_from_kiwi)
        .map_or([0.5, 0.0], |(x, y)| [x, y]);
    let end_offset = effect
        .field("endOffset")
        .and_then(vector_from_kiwi)
        .map_or([0.5, 1.0], |(x, y)| [x, y]);
    match effect.field("type").and_then(KiwiValue::as_str) {
        Some("FOREGROUND_BLUR" | "BACKGROUND_BLUR") => {
            let is_background =
                effect.field("type").and_then(KiwiValue::as_str) == Some("BACKGROUND_BLUR");
            let kind = ProgressiveBlur {
                is_background,
                start_radius,
                end_radius: radius,
                start_offset,
                end_offset,
            }
            .into_effect();
            Effect { kind, ..read }
        }
        _ => read,
    }
}

pub(super) fn effect_from_kiwi(
    e: &KiwiValue,
    schema: &KiwiSchema,
    tokens: &BTreeMap<WireGuid, String>,
) -> Effect {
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
        "FOREGROUND_BLUR" | "BACKGROUND_BLUR" if is_progressive(e) => raw_effect(etype, e, schema),
        "FOREGROUND_BLUR" | "LAYER_BLUR" => EffectKind::LayerBlur { radius },
        "BACKGROUND_BLUR" => EffectKind::BackgroundBlur { radius },
        other => raw_effect(other, e, schema),
    };

    let color_token =
        shadow_tokens::shadow_color(&kind).and_then(|_| shadow_tokens::read(e, tokens));
    Effect {
        visible,
        blend_mode,
        kind,
        color_token,
    }
}

pub(super) fn effect_to_kiwi(
    effect: &Effect,
    schema: &KiwiSchema,
    resolve_var_guid: ResolveVariable<'_>,
) -> DesignResult<KiwiValue> {
    let mut map = BTreeMap::new();
    map.extend(shadow_tokens::to_wire(effect, schema, resolve_var_guid));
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
            if let Some(raw_map) = decode_unknown_effect_raw(schema, raw)? {
                map.extend(raw_map);
            }
            map.insert(
                "type".to_owned(),
                unknown_kind_enum(schema, "EffectType", kind),
            );
            map.insert("visible".to_owned(), KiwiValue::Bool(effect.visible));
            map.insert(
                "blendMode".to_owned(),
                KiwiValue::enum_named(blend_mode_to_wire(effect.blend_mode)),
            );
        }
    }
    Ok(KiwiValue::Object(map))
}

struct StyleWireState {
    schema: Cow<'static, KiwiSchema>,
    reader: WireStoreReader,
    budget: RequestMemoryBudget,
    limits: DesignLimits,
}

pub(crate) struct RawStylePaintDecoder<'a> {
    preserved: &'a PreservedFigData,
    wire: OnceCell<Option<StyleWireState>>,
    fallback_var_tokens: OnceCell<BTreeMap<WireGuid, String>>,
}

impl<'a> RawStylePaintDecoder<'a> {
    pub(crate) fn new(preserved: &'a PreservedFigData) -> Self {
        Self {
            preserved,
            wire: OnceCell::new(),
            fallback_var_tokens: OnceCell::new(),
        }
    }

    fn wire_state(&self) -> Option<&StyleWireState> {
        self.wire
            .get_or_init(|| {
                let limits = DesignLimits::default();
                let budget = RequestMemoryBudget::default();
                let schema = if !self.preserved.schema_blob.is_empty() {
                    match decode_binary_schema(&self.preserved.schema_blob) {
                        Ok(schema) => Cow::Owned(schema),
                        Err(_) => Cow::Borrowed(try_default_fig_schema().ok()?),
                    }
                } else {
                    Cow::Borrowed(try_default_fig_schema().ok()?)
                };
                let reader =
                    WireStoreReader::open(&schema, &self.preserved.wire_store, &budget, &limits)
                        .ok()?;
                Some(StyleWireState {
                    schema,
                    reader,
                    budget,
                    limits,
                })
            })
            .as_ref()
    }

    fn fallback_var_tokens(&self) -> &BTreeMap<WireGuid, String> {
        self.fallback_var_tokens.get_or_init(|| {
            let mut known_cols: Vec<&str> = self
                .preserved
                .resource_guids
                .keys()
                .filter_map(|k| k.strip_prefix("collection:"))
                .collect();
            known_cols.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
            known_cols.dedup();
            let mut map = BTreeMap::new();
            for (k, &vg) in &self.preserved.resource_guids {
                if map.contains_key(&vg) {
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
                    map.insert(vg, token);
                }
            }
            map
        })
    }

    fn resolve_var_token_from_wire(
        &self,
        state: &StyleWireState,
        var_guid: WireGuid,
        col_names: &mut BTreeMap<WireGuid, Option<String>>,
    ) -> Option<String> {
        let (var_nc, _res) = state
            .reader
            .decode_primary_node_change(
                &state.schema,
                &self.preserved.wire_store,
                var_guid,
                &state.budget,
                &state.limits,
            )
            .ok()??;
        if var_nc.field("type").and_then(KiwiValue::as_str) != Some("VARIABLE") {
            return None;
        }
        let col_guid = var_nc
            .field("variableSetID")
            .and_then(|vs| vs.field("guid"))
            .and_then(guid_from_kiwi)
            .or_else(|| {
                var_nc
                    .field("parentIndex")
                    .and_then(|pi| pi.field("guid"))
                    .and_then(guid_from_kiwi)
            })?;
        let col_name = col_names.entry(col_guid).or_insert_with(|| {
            let (col_nc, _cres) = state
                .reader
                .decode_primary_node_change(
                    &state.schema,
                    &self.preserved.wire_store,
                    col_guid,
                    &state.budget,
                    &state.limits,
                )
                .ok()??;
            if col_nc.field("type").and_then(KiwiValue::as_str) != Some("VARIABLE_SET") {
                return None;
            }
            Some(
                col_nc
                    .field("name")
                    .and_then(KiwiValue::as_str)
                    .unwrap_or("Variables")
                    .to_owned(),
            )
        });
        let col_name = col_name.as_deref()?;
        let var_name = var_nc
            .field("name")
            .and_then(KiwiValue::as_str)
            .unwrap_or("variable");
        let var_name = token_name_from_fig(var_name);
        Some(format!("{col_name}/{var_name}"))
    }

    fn resolve_paint_var_tokens(
        &self,
        state: &StyleWireState,
        paints: &[KiwiValue],
    ) -> BTreeMap<WireGuid, String> {
        let mut alias_guids = BTreeSet::new();
        for p in paints {
            if let Some(g) = p.field("colorVar").and_then(extract_alias_guid) {
                alias_guids.insert(g);
            }
            if let Some(stops_var) = p.field("stopsVar").and_then(KiwiValue::as_array) {
                for sv in stops_var {
                    if let Some(g) = sv.field("colorVar").and_then(extract_alias_guid) {
                        alias_guids.insert(g);
                    }
                }
            }
        }
        if alias_guids.is_empty() {
            return BTreeMap::new();
        }
        let mut col_names = BTreeMap::new();
        let mut resolved = BTreeMap::new();
        for vg in alias_guids {
            if let Some(tok) = self
                .resolve_var_token_from_wire(state, vg, &mut col_names)
                .or_else(|| self.fallback_var_tokens().get(&vg).cloned())
            {
                resolved.insert(vg, tok);
            }
        }
        resolved
    }

    pub(crate) fn decode_fill_paints(&self, style_name: &str) -> Option<Vec<Paint>> {
        let &guid = self
            .preserved
            .resource_guids
            .get(&format!("style:{style_name}"))?;
        if !self.preserved.wire_store.has_node(guid) {
            return None;
        }
        let state = self.wire_state()?;
        let (nc, _res) = state
            .reader
            .decode_primary_node_change(
                &state.schema,
                &self.preserved.wire_store,
                guid,
                &state.budget,
                &state.limits,
            )
            .ok()??;
        let Some(raw_paints) = nc
            .field("fillPaints")
            .filter(|v| !matches!(v, KiwiValue::Null))
        else {
            return Some(Vec::new());
        };
        let items = raw_paints.as_array()?;
        let var_guid_to_token = self.resolve_paint_var_tokens(state, items);
        let paints = items
            .iter()
            .map(|p| {
                paint_from_kiwi(
                    p,
                    &state.schema,
                    &var_guid_to_token,
                    &self.preserved.asset_wire_to_sha256,
                )
            })
            .collect();
        Some(paints)
    }
}
