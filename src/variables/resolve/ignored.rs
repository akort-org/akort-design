//! Bindings and gradient settings that the renderer passes over, found in the document as it is written.

use std::collections::{BTreeSet, HashMap};

use crate::ir::binding::{BINDING_FIELD_NAMES, binding_key};
use crate::ir::{
    AkDesignDocument, HUE_METHODS, HueMethod, INTERPOLATION_SPACES, IgnoredInput, IgnoredKind,
    InterpolationSpace, NodeRecord, OverrideValue, Paint, PaintKind, SharedStyle, VariableType,
    VariableValue, VisualField, names_of,
};
use crate::text_icons::close_names;

use super::overlay::{parse_token_ref_target, resolve_alias_target, shown_ref};

const MAX_SUGGESTIONS: usize = 3;

/// The types a token can have; `mode` is `None` for the declared one.
struct TokenTypes<'a> {
    name: String,
    found: Vec<(VariableType, Option<&'a str>)>,
}

/// Looks each token up once, however many bindings use it.
struct TokenIndex<'a> {
    doc: &'a AkDesignDocument,
    by_ref: HashMap<&'a str, Option<TokenTypes<'a>>>,
}

impl<'a> TokenIndex<'a> {
    fn new(doc: &'a AkDesignDocument) -> Self {
        Self {
            doc,
            by_ref: HashMap::new(),
        }
    }

    /// The first type of `token` that is not `expected`, with the reason; an unknown token is reported elsewhere.
    fn mismatch(&mut self, token: &'a str, expected: VariableType) -> Option<String> {
        let doc = self.doc;
        let known = self
            .by_ref
            .entry(token)
            .or_insert_with(|| token_types(doc, token));
        let known = known.as_ref()?;
        let (actual, mode) = known.found.iter().find(|(found, _)| *found != expected)?;
        let mode = mode.map_or_else(String::new, |mode| format!(" in mode `{mode}`"));
        Some(format!("token `{}` is {actual:?}{mode}", known.name))
    }
}

fn token_types<'a>(doc: &'a AkDesignDocument, token: &str) -> Option<TokenTypes<'a>> {
    let (collection, name) = parse_token_ref_target(doc, token).ok()?;
    let own = doc.collections.get(&collection)?.variables.get(&name)?;
    let mut found = vec![(own.var_type, None)];
    for (mode, value) in &own.values_by_mode {
        let modes = &doc.collections[&collection].modes;
        let label = modes.iter().find(|m| m.id == *mode);
        let label = label.map_or(mode.as_str(), |m| m.name.as_str());
        let mut seen = BTreeSet::from([(collection.clone(), name.clone())]);
        let mut pending = vec![value];
        while let Some(value) = pending.pop() {
            let var_type = match value {
                VariableValue::Color(_) => VariableType::Color,
                VariableValue::Float(_) => VariableType::Float,
                VariableValue::String(_) => VariableType::String,
                VariableValue::Boolean(_) => VariableType::Boolean,
                VariableValue::Alias { collection, name } => {
                    if let Ok(target) = resolve_alias_target(doc, collection, name)
                        && !seen.contains(&target)
                        && let Some(own) = doc.collections.get(&target.0)
                        && let Some(var) = own.variables.get(&target.1)
                    {
                        pending.extend(var.values_by_mode.values());
                        seen.insert(target);
                    }
                    continue;
                }
            };
            if found.iter().all(|(known, _)| *known != var_type) {
                found.push((var_type, Some(label)));
            }
        }
    }
    Some(TokenTypes {
        name: format!("{collection}.{name}"),
        found,
    })
}

/// The token of a solid paint, or those of the stops of a gradient.
fn paint_tokens(kind: &PaintKind) -> impl Iterator<Item = &str> {
    let solid = match kind {
        PaintKind::Solid { token_ref, .. } => token_ref.as_deref(),
        _ => None,
    };
    let stops = kind.stops().iter();
    solid
        .into_iter()
        .chain(stops.filter_map(|stop| stop.token_ref.as_deref()))
}

/// Why the mixing of a gradient is not drawn as `kind` states it; `None` for the default.
fn undrawn_interpolation(kind: &PaintKind) -> Option<String> {
    let own = kind.interpolation().filter(|own| !own.is_default())?;
    let space = names_of(own.space, &INTERPOLATION_SPACES).1;
    let hue = names_of(own.hue, &HUE_METHODS).1;
    let has_hue = matches!(
        own.space,
        InterpolationSpace::Oklch | InterpolationSpace::Hsl
    );
    let stated = if own.hue == HueMethod::default() {
        format!("`interpolation={space}`")
    } else {
        format!("`interpolation={space} hue={hue}`")
    };
    let note = if own.hue != HueMethod::default() && !has_hue {
        format!("; `hue` also means nothing there, because `{space}` has no hue")
    } else {
        String::new()
    };
    Some(format!(
        "{stated} is kept for the .fig file but not drawn: the renderer mixes the stops as without it{note}"
    ))
}

struct Scan<'a, 'o> {
    tokens: TokenIndex<'a>,
    out: &'o mut IgnoredInput<'a>,
}

impl<'a> Scan<'a, '_> {
    fn binding(&mut self, node: &'a NodeRecord, field: &'a str, token: &'a str) {
        let Some(target) = binding_key(field) else {
            self.out.on_node(IgnoredKind::UnknownBindField, node, || {
                let close = close_names(field, BINDING_FIELD_NAMES.to_vec(), MAX_SUGGESTIONS);
                let hint = if close.is_empty() {
                    String::new()
                } else {
                    format!("; did you mean `{}`?", close.join("`, `"))
                };
                format!(
                    "unknown field `{field}` in `bind`; the binding to `{}` is ignored{hint}",
                    shown_ref(token)
                )
            });
            return;
        };
        self.token(node, token, target.value_type(), || field.to_owned());
    }

    fn token(
        &mut self,
        node: &'a NodeRecord,
        token: &'a str,
        expected: VariableType,
        field: impl FnOnce() -> String,
    ) {
        if let Some(actual) = self.tokens.mismatch(token, expected) {
            self.out.on_node(IgnoredKind::TokenTypeMismatch, node, || {
                let field = field();
                format!("{actual}, but `{field}` takes {expected:?}; the binding is ignored")
            });
        }
    }

    fn paint(&mut self, node: &'a NodeRecord, paint: &'a Paint, field: impl Fn() -> String) {
        for token in paint_tokens(&paint.kind) {
            self.token(node, token, VariableType::Color, &field);
        }
        if let Some(why) = undrawn_interpolation(&paint.kind) {
            let kind = IgnoredKind::GradientInterpolationNotDrawn;
            self.out
                .on_node(kind, node, || format!("gradient `{}`: {why}", field()));
        }
    }

    fn node(&mut self, node: &'a NodeRecord) {
        for (field, token) in &node.variable_bindings.fields {
            self.binding(node, field, token);
        }
        for (i, paint) in node.fills.iter().enumerate() {
            self.paint(node, paint, || format!("fills[{i}]"));
        }
        for (i, stroke) in node.strokes.iter().enumerate() {
            self.paint(node, &stroke.paint, || format!("strokes[{i}]"));
        }
        if let Some(text) = &node.text {
            if let Some(token) = &text.default_style.color_token {
                self.token(node, token, VariableType::Color, || "text.color".to_owned());
            }
            for (i, run) in text.runs.iter().enumerate() {
                if let Some(token) = &run.style.color_token {
                    let field = || format!("text.runs[{i}].color");
                    self.token(node, token, VariableType::Color, field);
                }
            }
        }
        for ov in &node.instance_overrides {
            let (list, paints) = match &ov.value {
                OverrideValue::Fills(paints) => ("fills", paints),
                OverrideValue::StrokePaints(paints) => ("strokes", paints),
                OverrideValue::Layer(layer) => {
                    let fields = layer.visual.iter().flat_map(|visual| visual.fields());
                    for entry in fields.filter_map(|field| match field {
                        VisualField::Bindings(entries) => Some(entries),
                        _ => None,
                    }) {
                        for (field, token) in entry.iter() {
                            if let Some(token) = token {
                                self.binding(node, field, token);
                            }
                        }
                    }
                    continue;
                }
                _ => continue,
            };
            for (i, paint) in paints.iter().enumerate() {
                self.paint(node, paint, || {
                    format!("override `{}` {list}[{i}]", ov.target_path)
                });
            }
        }
    }

    fn style(&mut self, key: &'a str, style: &'a SharedStyle) {
        for (i, paint) in style.paints.iter().enumerate() {
            if let Some(why) = undrawn_interpolation(&paint.kind) {
                let kind = IgnoredKind::GradientInterpolationNotDrawn;
                self.out.on_style(kind, key, || {
                    format!("gradient `fills[{i}]` of style `{}`: {why}", style.name)
                });
            }
        }
    }
}

/// Reports unknown bind fields, tokens of a wrong type and undrawn gradient settings of `nodes` and `styles`.
///
/// It reads the document and not a view, because expansion and the compiled `.fig` both lose some of this.
pub(crate) fn report_ignored_values<'a>(
    doc: &'a AkDesignDocument,
    nodes: impl Iterator<Item = &'a NodeRecord>,
    styles: impl Iterator<Item = (&'a String, &'a SharedStyle)>,
    out: &mut IgnoredInput<'a>,
) {
    let mut scan = Scan {
        tokens: TokenIndex::new(doc),
        out,
    };
    for node in nodes {
        scan.node(node);
    }
    for (key, style) in styles {
        scan.style(key, style);
    }
}
