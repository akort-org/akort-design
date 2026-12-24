//! `exportSettings` of a node.

use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    EXPORT_FORMATS, EXPORT_OPTIONS, ExportOption, ExportPreset, ExportSize, ExportValue,
    ExportValueKind, NodeRecord,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};

pub(super) const FIELD: &str = "exportSettings";
pub(super) const UNREADABLE: &str = "ExportPresetUnreadable";
pub(super) const UNREADABLE_MESSAGE: &str = "an export preset has a value that this version does not know; the presets of the node are not in the text, but stay in the .fig file";
pub(super) const OVERRIDE_IGNORED: &str = "ExportPresetOverrideIgnored";
pub(super) const OVERRIDE_IGNORED_MESSAGE: &str = "the export presets that this instance gives to a layer inside it cannot be said in the language; they stay in the file only while the instance is unchanged";

/// The presets of a node; none if one of them says something that the language cannot.
pub(super) fn presets_from_kiwi(nc: &KiwiValue) -> Option<Vec<ExportPreset>> {
    let rows = nc.field(FIELD).and_then(KiwiValue::as_array).unwrap_or(&[]);
    rows.iter().map(preset_from_kiwi).collect()
}

fn known_word(value: &KiwiValue, words: &[&str]) -> Option<String> {
    let word = value.as_str()?;
    words.contains(&word).then(|| word.to_owned())
}

fn preset_from_kiwi(row: &KiwiValue) -> Option<ExportPreset> {
    let known = |field: &String| {
        ["imageType", "constraint", "suffix"].contains(&field.as_str())
            || EXPORT_OPTIONS.iter().any(|option| option.wire == field)
    };
    if !row.as_object()?.keys().all(known) {
        return None;
    }
    let mut preset = ExportPreset::new(known_word(row.field("imageType")?, &EXPORT_FORMATS)?);
    preset.size = None;
    if let Some(constraint) = row.field("constraint") {
        let value = constraint.field("value")?.as_f32()?;
        if !value.is_finite() || value <= 0.0 {
            return None;
        }
        preset.size = Some(match constraint.field("type")?.as_str()? {
            "CONTENT_SCALE" => ExportSize::Scale(value),
            "CONTENT_WIDTH" => ExportSize::Width(value),
            "CONTENT_HEIGHT" => ExportSize::Height(value),
            _ => return None,
        });
    }
    preset.suffix = match row.field("suffix") {
        Some(suffix) => Some(suffix.as_str()?.to_owned()),
        None => None,
    };
    for option in &EXPORT_OPTIONS {
        let value = match row.field(option.wire) {
            Some(value) => option_from_kiwi(option, value)?,
            None if option.default_for(&preset.format).is_some() => ExportValue::Unset,
            None => continue,
        };
        preset.set(option, value);
    }
    Some(preset)
}

fn option_from_kiwi(option: &ExportOption, value: &KiwiValue) -> Option<ExportValue> {
    Some(match option.kind {
        ExportValueKind::Bool => ExportValue::Bool(value.as_bool()?),
        ExportValueKind::Int => ExportValue::Int(value.as_i32()?),
        ExportValueKind::Float => ExportValue::Float(value.as_f32().filter(|v| v.is_finite())?),
        ExportValueKind::Words(words) => ExportValue::Word(known_word(value, words)?),
        ExportValueKind::Ratio => {
            let part = |name| value.field(name).and_then(KiwiValue::as_u32);
            ExportValue::Ratio(part("numerator")?, part("denominator")?)
        }
    })
}

/// Writes the presets of a node with every field that Figma writes.
pub(super) fn write_presets(
    nc: &mut BTreeMap<String, KiwiValue>,
    node: &NodeRecord,
    raw: Option<&KiwiValue>,
    schema: &KiwiSchema,
) -> DesignResult<()> {
    if node.export_presets.is_empty() {
        // An empty list and one that the language cannot say are not in the text.
        let unsaid = raw.filter(|raw| presets_from_kiwi(raw).is_none_or(|found| found.is_empty()));
        if let Some(stored) = unsaid.and_then(|raw| raw.field(FIELD)) {
            nc.insert(FIELD.to_owned(), stored.clone());
        }
        return Ok(());
    }
    let presets = node.export_presets.iter();
    let rows = presets.map(|preset| preset_to_kiwi(preset, node, schema));
    let rows = rows.collect::<DesignResult<_>>()?;
    nc.insert(FIELD.to_owned(), KiwiValue::Array(rows));
    Ok(())
}

fn object<const N: usize>(fields: [(&str, KiwiValue); N]) -> KiwiValue {
    KiwiValue::Object(fields.map(|(name, value)| (name.to_owned(), value)).into())
}

fn preset_to_kiwi(
    preset: &ExportPreset,
    node: &NodeRecord,
    schema: &KiwiSchema,
) -> DesignResult<KiwiValue> {
    let format = KiwiValue::enum_named(preset.format.as_str());
    let mut row = BTreeMap::from([("imageType".to_owned(), format)]);
    if let Some(suffix) = &preset.suffix {
        row.insert("suffix".to_owned(), KiwiValue::String(suffix.clone()));
    }
    if let Some((constraint, _, value)) = preset.size.map(ExportSize::parts) {
        let constraint = object([
            ("type", KiwiValue::enum_named(constraint)),
            ("value", KiwiValue::Float(value)),
        ]);
        row.insert("constraint".to_owned(), constraint);
    }
    for option in &EXPORT_OPTIONS {
        let Some(value) = preset.get(option) else {
            continue;
        };
        if schema.field_of("ExportSettings", option.wire).is_none() {
            if preset.options.contains_key(option.wire) {
                return Err(DesignError::Codec(format!(
                    "node `{}` ({}): the .fig version of this file has no export setting `{}`",
                    node.name, node.id, option.name
                )));
            }
            continue;
        }
        let value = match value {
            ExportValue::Bool(value) => KiwiValue::Bool(value),
            ExportValue::Int(value) => KiwiValue::Int(value),
            ExportValue::Float(value) => KiwiValue::Float(value),
            ExportValue::Word(value) => KiwiValue::enum_named(value),
            ExportValue::Ratio(numerator, denominator) => object([
                ("numerator", KiwiValue::Uint(numerator)),
                ("denominator", KiwiValue::Uint(denominator)),
            ]),
            ExportValue::Unset => continue,
        };
        row.insert(option.wire.to_owned(), value);
    }
    Ok(KiwiValue::Object(row))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node_with(field: &str, value: KiwiValue) -> KiwiValue {
        let row = object([("imageType", KiwiValue::enum_named("PNG")), (field, value)]);
        object([(FIELD, KiwiValue::Array(vec![row]))])
    }

    #[test]
    fn what_the_language_cannot_say_stays_in_a_changed_node() {
        let schema = crate::kiwi::try_default_fig_schema().unwrap();
        let write = |raw: &KiwiValue| {
            let mut nc = BTreeMap::new();
            write_presets(&mut nc, &NodeRecord::default(), Some(raw), schema).unwrap();
            KiwiValue::Object(nc)
        };
        for unknown in [
            node_with("imageType", KiwiValue::enum_named("AVIF")),
            node_with("newField", KiwiValue::Bool(true)),
        ] {
            assert_eq!(presets_from_kiwi(&unknown), None);
            assert_eq!(write(&unknown), unknown);
        }
        let known = node_with("suffix", KiwiValue::String("@2x".to_owned()));
        assert_eq!(
            presets_from_kiwi(&known).unwrap()[0].suffix.as_deref(),
            Some("@2x")
        );
        assert_eq!(write(&known), object([]));
    }
}
