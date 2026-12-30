//! Stored token references outside the resolver: their base for lookups, and the form that a person reads.

use crate::ir::{
    DiffValue, Effect, LayerOverride, PropertyValue, VisualField, authored_ref, split_ref,
};

/// The reference without its alpha; a malformed one stays whole, so that no lookup finds it.
pub(crate) fn ref_base(reference: &str) -> &str {
    split_ref(reference).map_or(reference, |(base, _)| base)
}

/// A plain reference as it is stored, and a faded one as its author writes it.
pub(crate) fn shown_ref(reference: &str) -> String {
    match split_ref(reference) {
        Ok((_, Some(_))) => authored_ref(reference),
        Ok((_, None)) | Err(_) => reference.to_owned(),
    }
}

/// The name of an alias target, which stands beside its collection and so has no `$`.
fn shown_alias_name(name: &str) -> String {
    match split_ref(name) {
        Ok((base, Some(alpha))) => format!("{base}/{alpha}"),
        Ok((_, None)) | Err(_) => name.to_owned(),
    }
}

/// The target `collection.name` of an alias, with a faded one as its author writes it.
pub(crate) fn shown_alias(collection: &str, name: &str) -> String {
    format!("{collection}.{}", shown_alias_name(name))
}

/// The effects that an override states for its layer.
pub(crate) fn layer_effects(layer: &LayerOverride) -> impl Iterator<Item = &Effect> {
    let fields = layer.visual.iter().flat_map(|visual| visual.fields());
    let effects = fields.filter_map(|field| match field {
        VisualField::Effects(effects) => Some(effects),
        _ => None,
    });
    effects.flatten()
}

/// Rewrites every faded reference in a value of `property` to its authored form.
pub(super) fn show_refs(property: &str, value: &mut DiffValue) {
    let key = if property.starts_with("variable_bindings.") {
        "token_ref"
    } else {
        property.rsplit('.').next().unwrap_or(property)
    };
    match value {
        DiffValue::String(text) if is_ref_key(key) => *text = shown_ref(text),
        DiffValue::Property(own) => show_refs_in(key, own),
        _ => {}
    }
}

fn is_ref_key(key: &str) -> bool {
    matches!(key, "token_ref" | "color_token" | "background_token")
}

fn show_refs_in(key: &str, value: &mut PropertyValue) {
    match value {
        PropertyValue::String(text) if is_ref_key(key) => *text = shown_ref(text),
        PropertyValue::Array(items) if key == "Bindings" => {
            let pairs = items.iter_mut().filter_map(|item| match item {
                PropertyValue::Array(pair) => pair.get_mut(1),
                _ => None,
            });
            pairs.for_each(|token| show_refs_in("token_ref", token));
        }
        PropertyValue::Array(items) => items.iter_mut().for_each(|item| show_refs_in(key, item)),
        PropertyValue::Object(own) if key == "Alias" => {
            if let Some(PropertyValue::String(name)) = own.get_mut("name") {
                *name = shown_alias_name(name);
            }
        }
        PropertyValue::Object(own) => {
            let is_text_color = own.contains_key("color");
            for (name, item) in own {
                let is_ref = key == "fields" || (name == "token" && is_text_color);
                show_refs_in(if is_ref { "token_ref" } else { name }, item);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{
        LayerVisualOverride, VariableBindings, VariableValue, VisualField, encode_ref,
    };
    use crate::ir::{TextRunColor, TextRunOverride, TokenAlpha};
    use std::collections::BTreeMap;

    fn faded() -> String {
        encode_ref("t.brand", TokenAlpha::parse_modifier("12.5%").unwrap())
    }

    fn shown<T: serde::Serialize>(property: &str, value: &T) -> String {
        let mut value = DiffValue::from_serializable(value);
        show_refs(property, &mut value);
        value.to_compact_string()
    }

    #[test]
    fn every_place_of_a_reference_shows_its_authored_form() {
        let bindings = VariableBindings {
            fields: BTreeMap::from([("fill".to_owned(), faded())]),
        };
        assert_eq!(
            shown("variable_bindings", &bindings),
            r#"{"fields":{"fill":"$t.brand/12.5%"}}"#
        );
        assert_eq!(
            shown("variable_bindings.fill", &faded()),
            r#""$t.brand/12.5%""#
        );
        assert_eq!(shown("name", &faded()), r#""t.brand{12.5%}""#);
        let alias = VariableValue::Alias {
            collection: "t".to_owned(),
            name: "brand{20%}".to_owned(),
        };
        assert!(shown("mode.light", &alias).contains(r#""brand/20%""#));

        let run = TextRunOverride {
            color: Some(TextRunColor {
                color: Default::default(),
                token: Some(faded()),
            }),
            ..TextRunOverride::default()
        };
        let bindings = [("fill".into(), Some(faded().into()))].into();
        let layer = LayerVisualOverride::new(vec![
            VisualField::Bindings(bindings),
            VisualField::TextRuns([run].into()),
        ]);
        let text = shown("instance_overrides", &layer);
        assert_eq!(text.matches("$t.brand/12.5%").count(), 2, "{text}");
        assert!(!text.contains("%}"), "{text}");
    }
}
