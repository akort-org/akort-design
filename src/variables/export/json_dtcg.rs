use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ColorRgba, ResolvedTokens, VariableType, VariableValue, normalize_f32,
};
use crate::variables::resolve::collection_mode_ids;

use super::{
    TokenMeta, channel_to_u8, is_dimension_token, is_duration_token, is_font_family_token,
    reject_faded_alias, round_channel, split_token_meta,
};

#[derive(Serialize)]
struct JsonTokensExport {
    active_modes: BTreeMap<String, String>,
    collections: BTreeMap<String, JsonCollectionExport>,
    values: BTreeMap<String, JsonTokenValue>,
}

// Fields stay in exact alphabetical order to match BTreeMap JSON serialization.
#[derive(Serialize)]
struct JsonCollectionExport {
    active_mode: String,
    default_mode: String,
    modes: Vec<String>,
    name: String,
}

#[derive(Serialize)]
#[serde(untagged)]
enum JsonTokenValue {
    String(String),
    Number(f64),
    Bool(bool),
}

#[derive(Serialize)]
#[serde(transparent)]
struct DtcgRoot(BTreeMap<String, DtcgNode>);

#[derive(Serialize)]
#[serde(untagged)]
enum DtcgNode {
    Object(BTreeMap<String, DtcgNode>),
    Value(DtcgValue),
    Bool(bool),
}

#[derive(Default)]
struct DtcgToken {
    description: Option<String>,
    extensions: Option<DtcgTokenExtensions>,
    token_type: Option<&'static str>,
    value: Option<DtcgValue>,
}

impl DtcgToken {
    fn into_object(self) -> BTreeMap<String, DtcgNode> {
        let mut map = BTreeMap::new();
        if let Some(description) = self.description {
            map.insert(
                "$description".to_owned(),
                DtcgNode::Value(DtcgValue::String(description)),
            );
        }
        if let Some(extensions) = self.extensions {
            let mut vendor = BTreeMap::new();
            vendor.insert(
                "rawType".to_owned(),
                DtcgNode::Value(DtcgValue::String(extensions.vendor.raw_type.to_owned())),
            );
            let ext_value = match extensions.vendor.value {
                DtcgExtValue::String(s) => DtcgNode::Value(DtcgValue::String(s)),
                DtcgExtValue::Bool(b) => DtcgNode::Bool(b),
            };
            vendor.insert("value".to_owned(), ext_value);
            let mut ext_map = BTreeMap::new();
            ext_map.insert("com.akort.design".to_owned(), DtcgNode::Object(vendor));
            map.insert("$extensions".to_owned(), DtcgNode::Object(ext_map));
        }
        if let Some(token_type) = self.token_type {
            map.insert(
                "$type".to_owned(),
                DtcgNode::Value(DtcgValue::String(token_type.to_owned())),
            );
        }
        if let Some(value) = self.value {
            map.insert("$value".to_owned(), DtcgNode::Value(value));
        }
        map
    }
}

struct DtcgTokenExtensions {
    vendor: DtcgVendorExt,
}

struct DtcgVendorExt {
    raw_type: &'static str,
    value: DtcgExtValue,
}

enum DtcgExtValue {
    String(String),
    Bool(bool),
}

#[derive(Serialize)]
#[serde(untagged)]
enum DtcgValue {
    Color(DtcgColorValue),
    UnitValue(DtcgUnitValue),
    Number(f64),
    String(String),
}

// Fields stay in exact alphabetical order to match BTreeMap JSON serialization.
#[derive(Serialize)]
struct DtcgColorValue {
    #[serde(skip_serializing_if = "Option::is_none")]
    alpha: Option<f64>,
    #[serde(rename = "colorSpace")]
    color_space: &'static str,
    components: [f64; 3],
    hex: String,
}

#[derive(Serialize)]
struct DtcgUnitValue {
    unit: &'static str,
    value: f64,
}

pub(super) fn export_json(
    doc: &AkDesignDocument,
    resolved: &ResolvedTokens,
    allowed_collections: Option<&BTreeSet<String>>,
) -> DesignResult<String> {
    let mut active_modes = BTreeMap::new();
    for (col, mode) in &resolved.active_modes {
        if allowed_collections.is_some_and(|cols| !cols.contains(col)) {
            continue;
        }
        active_modes.insert(col.clone(), mode.clone());
    }

    let mut collections = BTreeMap::new();
    for (col_key, col) in &doc.collections {
        if allowed_collections.is_some_and(|cols| !cols.contains(col_key)) {
            continue;
        }
        let active_mode = resolved
            .active_modes
            .get(col_key)
            .cloned()
            .unwrap_or_else(|| col.default_mode.clone());
        collections.insert(
            col_key.clone(),
            JsonCollectionExport {
                active_mode,
                default_mode: col.default_mode.clone(),
                modes: collection_mode_ids(col),
                name: col.name.clone(),
            },
        );
    }

    let mut values = BTreeMap::new();
    for (key, val) in &resolved.values {
        values.insert(key.clone(), json_token_value(val)?);
    }

    let root = JsonTokensExport {
        active_modes,
        collections,
        values,
    };

    let mut json = serde_json::to_string_pretty(&root)
        .map_err(|err| DesignError::Internal(format!("failed to serialize tokens JSON: {err}")))?;
    json.push('\n');
    Ok(json)
}

pub(super) fn export_dtcg(
    doc: &AkDesignDocument,
    resolved: &ResolvedTokens,
    allowed_collections: Option<&BTreeSet<String>>,
) -> DesignResult<String> {
    let mut root = BTreeMap::new();
    let mut active_modes = BTreeMap::new();
    for (col, mode) in &resolved.active_modes {
        if allowed_collections.is_some_and(|cols| !cols.contains(col)) {
            continue;
        }
        active_modes.insert(
            col.clone(),
            DtcgNode::Value(DtcgValue::String(mode.clone())),
        );
    }
    if !active_modes.is_empty() {
        let mut ext_vendor = BTreeMap::new();
        ext_vendor.insert("activeModes".to_owned(), DtcgNode::Object(active_modes));
        let mut extensions = BTreeMap::new();
        extensions.insert("com.akort.design".to_owned(), DtcgNode::Object(ext_vendor));
        root.insert("$extensions".to_owned(), DtcgNode::Object(extensions));
    }

    for (key, val) in &resolved.values {
        let meta = split_token_meta(doc, key);
        let mut segments = Vec::new();
        segments.extend(split_path_segments(&meta.collection));
        segments.extend(split_path_segments(&meta.name));
        if segments.is_empty() {
            return Err(DesignError::Validation(format!(
                "cannot export empty token path `{key}` to DTCG"
            )));
        }

        let token = dtcg_token_object(&meta, val)?;
        insert_dtcg_node(
            &mut root,
            &segments,
            DtcgNode::Object(token.into_object()),
            key,
        )?;
    }

    let mut json = serde_json::to_string_pretty(&DtcgRoot(root))
        .map_err(|err| DesignError::Internal(format!("failed to serialize DTCG JSON: {err}")))?;
    json.push('\n');
    Ok(json)
}

fn json_token_value(val: &VariableValue) -> DesignResult<JsonTokenValue> {
    match val {
        VariableValue::Color(c) => Ok(JsonTokenValue::String(c.to_hex_string())),
        VariableValue::Float(v) => Ok(JsonTokenValue::Number(clean_json_f64(f64::from(
            normalize_f32(*v),
        ))?)),
        VariableValue::String(s) => Ok(JsonTokenValue::String(s.clone())),
        VariableValue::Boolean(b) => Ok(JsonTokenValue::Bool(*b)),
        VariableValue::Alias { collection, name } => {
            reject_faded_alias(collection, name)?;
            Ok(JsonTokenValue::String(format!("{{{collection}.{name}}}")))
        }
    }
}

fn dtcg_extension_metadata(raw_type: &'static str, value: DtcgExtValue) -> DtcgTokenExtensions {
    DtcgTokenExtensions {
        vendor: DtcgVendorExt { raw_type, value },
    }
}

fn dtcg_token_object(meta: &TokenMeta<'_>, val: &VariableValue) -> DesignResult<DtcgToken> {
    let mut token = DtcgToken::default();
    match val {
        VariableValue::Color(c) => {
            token.token_type = Some("color");
            token.value = Some(DtcgValue::Color(dtcg_color_value(*c)?));
        }
        VariableValue::Float(v) => {
            let num = clean_json_f64(f64::from(normalize_f32(*v)))?;
            if is_duration_token(&meta.name) {
                token.token_type = Some("duration");
                token.value = Some(DtcgValue::UnitValue(DtcgUnitValue {
                    unit: "ms",
                    value: num,
                }));
            } else if is_dimension_token(&meta.name) {
                token.token_type = Some("dimension");
                token.value = Some(DtcgValue::UnitValue(DtcgUnitValue {
                    unit: "px",
                    value: num,
                }));
            } else {
                token.token_type = Some("number");
                token.value = Some(DtcgValue::Number(num));
            }
        }
        VariableValue::String(s) => {
            if is_font_family_token(&meta.name) {
                token.token_type = Some("fontFamily");
                token.value = Some(DtcgValue::String(s.clone()));
            } else {
                token.extensions = Some(dtcg_extension_metadata(
                    "string",
                    DtcgExtValue::String(s.clone()),
                ));
            }
        }
        VariableValue::Boolean(b) => {
            token.extensions = Some(dtcg_extension_metadata("boolean", DtcgExtValue::Bool(*b)));
        }
        VariableValue::Alias { collection, name } => {
            reject_faded_alias(collection, name)?;
            let alias_val = format!("{{{collection}.{name}}}");
            match meta.def.map(|d| d.var_type) {
                Some(VariableType::Color) => {
                    token.token_type = Some("color");
                    token.value = Some(DtcgValue::String(alias_val));
                }
                Some(VariableType::Float) if is_duration_token(&meta.name) => {
                    token.token_type = Some("duration");
                    token.value = Some(DtcgValue::String(alias_val));
                }
                Some(VariableType::Float) if is_dimension_token(&meta.name) => {
                    token.token_type = Some("dimension");
                    token.value = Some(DtcgValue::String(alias_val));
                }
                Some(VariableType::Float) => {
                    token.token_type = Some("number");
                    token.value = Some(DtcgValue::String(alias_val));
                }
                Some(VariableType::String) if is_font_family_token(&meta.name) => {
                    token.token_type = Some("fontFamily");
                    token.value = Some(DtcgValue::String(alias_val));
                }
                Some(VariableType::String) => {
                    token.extensions = Some(dtcg_extension_metadata(
                        "string",
                        DtcgExtValue::String(alias_val),
                    ));
                }
                Some(VariableType::Boolean) => {
                    token.extensions = Some(dtcg_extension_metadata(
                        "boolean",
                        DtcgExtValue::String(alias_val),
                    ));
                }
                None => {
                    token.value = Some(DtcgValue::String(alias_val));
                }
            }
        }
    }
    if let Some(desc) = meta.def.and_then(|d| d.description.as_deref())
        && !desc.is_empty()
    {
        token.description = Some(desc.to_owned());
    }
    Ok(token)
}

fn dtcg_color_value(c: ColorRgba) -> DesignResult<DtcgColorValue> {
    let r = clean_json_f64(round_channel(c.r))?;
    let g = clean_json_f64(round_channel(c.g))?;
    let b = clean_json_f64(round_channel(c.b))?;
    let a = round_channel(c.a);
    let alpha = if a < 1.0 {
        Some(clean_json_f64(a)?)
    } else {
        None
    };
    let hex = format!(
        "#{:02x}{:02x}{:02x}",
        channel_to_u8(c.r),
        channel_to_u8(c.g),
        channel_to_u8(c.b)
    );
    Ok(DtcgColorValue {
        alpha,
        color_space: "srgb",
        components: [r, g, b],
        hex,
    })
}

fn insert_dtcg_node(
    root: &mut BTreeMap<String, DtcgNode>,
    segments: &[String],
    leaf: DtcgNode,
    full_key: &str,
) -> DesignResult<()> {
    let mut current = root;
    for seg in &segments[..segments.len() - 1] {
        let entry = current
            .entry(seg.clone())
            .or_insert_with(|| DtcgNode::Object(BTreeMap::new()));
        let DtcgNode::Object(map) = entry else {
            return Err(DesignError::Validation(format!(
                "DTCG group conflict at segment `{seg}` while exporting `{full_key}`"
            )));
        };
        if map.contains_key("$value") {
            return Err(DesignError::Validation(format!(
                "DTCG token/group conflict at segment `{seg}` while exporting `{full_key}`"
            )));
        }
        current = map;
    }
    let last = &segments[segments.len() - 1];
    if current.contains_key(last) {
        return Err(DesignError::Validation(format!(
            "DTCG duplicate token or group collision at `{last}` while exporting `{full_key}`"
        )));
    }
    current.insert(last.clone(), leaf);
    Ok(())
}

fn split_path_segments(raw: &str) -> Vec<String> {
    raw.split(['.', '/'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn clean_json_f64(v: f64) -> DesignResult<f64> {
    if !v.is_finite() {
        return Err(DesignError::Validation(format!(
            "cannot encode non-finite number `{v}` as JSON"
        )));
    }
    Ok(if v == 0.0 { 0.0 } else { v })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolved_with(modes: &[(&str, &str)], values: &[(&str, VariableValue)]) -> ResolvedTokens {
        ResolvedTokens {
            active_modes: modes
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            values: values
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
        }
    }

    #[test]
    fn dtcg_bang_collection_sorts_before_extensions() {
        let doc = AkDesignDocument::default();
        let resolved = resolved_with(
            &[("!Brand", "default")],
            &[("!Brand.scale", VariableValue::Float(2.0))],
        );
        let json = export_dtcg(&doc, &resolved, None).expect("dtcg export");
        let brand_pos = json.find("\"!Brand\"").expect("brand key");
        let ext_pos = json.find("\"$extensions\"").expect("extensions key");
        assert!(brand_pos < ext_pos, "{json}");
    }

    #[test]
    fn dtcg_allows_children_under_extensions_and_extension_only_tokens() {
        let doc = AkDesignDocument::default();
        let resolved = resolved_with(
            &[("Theme", "light")],
            &[
                ("$$extensions.custom", VariableValue::Float(1.0)),
                ("Flags.enabled", VariableValue::Boolean(true)),
                ("Flags.enabled.sub", VariableValue::Float(2.0)),
            ],
        );
        let json = export_dtcg(&doc, &resolved, None).expect("dtcg export");
        assert!(json.contains("\"custom\""), "{json}");
        assert!(json.contains("\"com.akort.design\""), "{json}");
        assert!(json.contains("\"sub\""), "{json}");
    }

    #[test]
    fn dtcg_rejects_traversal_through_group_containing_value_key() {
        let doc = AkDesignDocument::default();
        let resolved = resolved_with(
            &[],
            &[
                ("Grp.$value", VariableValue::Float(1.0)),
                ("Grp.child.leaf", VariableValue::Float(2.0)),
            ],
        );
        let err = export_dtcg(&doc, &resolved, None).expect_err("must reject $value group");
        assert!(
            err.to_string().contains("DTCG token/group conflict"),
            "{err}"
        );
    }

    #[test]
    fn dtcg_validates_non_finite_before_extensions_duplicate_collision() {
        let doc = AkDesignDocument::default();
        let resolved = resolved_with(
            &[("Theme", "light")],
            &[("$$extensions", VariableValue::Float(f32::NAN))],
        );
        let err = export_dtcg(&doc, &resolved, None).expect_err("must reject non-finite");
        assert!(err.to_string().contains("non-finite"), "{err}");
    }
}
