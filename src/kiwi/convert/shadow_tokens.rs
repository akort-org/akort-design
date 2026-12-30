//! The variable that gives a shadow its colour.

use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, DiagnosticList, Effect, EffectKind, NodeId,
    VariableType, WireGuid, authored_ref,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};

use super::utf::guid_from_kiwi;
use super::variables::make_variable_alias_data;

const FIELD: &str = "colorVar";

/// The variable of a reference, and its type.
pub(super) type ResolveVariable<'r> = &'r dyn Fn(&str) -> Option<(WireGuid, VariableType)>;

/// The colour of a shadow; other effects have none that a variable can give.
pub(super) fn shadow_color(kind: &EffectKind) -> Option<ColorRgba> {
    match kind {
        EffectKind::DropShadow { color, .. } | EffectKind::InnerShadow { color, .. } => {
            Some(ColorRgba::new(color.r, color.g, color.b, color.a))
        }
        _ => None,
    }
}

/// The token of the stored shadow `effect`; an expression is more than its variable, so the stored colour stands for it.
pub(super) fn read(effect: &KiwiValue, tokens: &BTreeMap<WireGuid, String>) -> Option<String> {
    let value = effect.field(FIELD)?.field("value")?;
    let guid = guid_from_kiwi(value.field("alias")?.field("guid")?)?;
    let token = tokens.get(&guid).cloned();
    Some(token.unwrap_or_else(|| guid.to_string()))
}

fn can_bind(schema: &KiwiSchema) -> bool {
    schema.field_of("Effect", FIELD).is_some()
}

/// The field that binds `effect`; [`report_unbound`] names every shadow that gets none.
pub(super) fn to_wire(
    effect: &Effect,
    schema: &KiwiSchema,
    resolve: ResolveVariable<'_>,
) -> Option<(String, KiwiValue)> {
    let token = effect.color_token.as_deref()?;
    shadow_color(&effect.kind).filter(|_| can_bind(schema))?;
    let (guid, _) = resolve(token)?;
    Some((FIELD.to_owned(), make_variable_alias_data(guid, "COLOR")))
}

/// Says which shadows are in the file with their colour alone.
pub(super) fn report_unbound(
    doc: &AkDesignDocument,
    schema: &KiwiSchema,
    resolve: ResolveVariable<'_>,
    diagnostics: &mut DiagnosticList,
) {
    let can_bind = can_bind(schema);
    let mut check = |effect: &Effect, node: Option<&NodeId>, place: &str| {
        let Some(token) = effect.color_token.as_deref() else {
            return;
        };
        let name = authored_ref(token);
        let (code, reason) = if shadow_color(&effect.kind).is_none() {
            (
                "EffectTokenIgnored",
                "only shadows take the color of a variable",
            )
        } else if !can_bind {
            (
                "ShadowTokenNotInSchema",
                "the .fig version of this file has no variables on shadows",
            )
        } else if resolve(token).is_none() {
            ("ShadowTokenNotExported", "the file has no such variable")
        } else {
            return;
        };
        diagnostics.push(CapabilityDiagnostic {
            code: code.to_owned(),
            node_id: node.map(|id| id.as_str().to_owned()),
            message: format!("{place} is in the file without its variable `{name}`: {reason}"),
        });
    };
    for (id, node) in &doc.nodes {
        for effect in &node.effects {
            check(effect, Some(id), "an effect of the layer");
        }
    }
    for (name, style) in &doc.styles {
        for effect in &style.effects {
            check(effect, None, &format!("an effect of the style `{name}`"));
        }
    }
}
