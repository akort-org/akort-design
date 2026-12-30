//! A variable bound to opacity holds percent in Figma, but the language binds the fraction itself.
//!
//! A variable may drive other fields too, so an export gives it a percent form instead of a new value.
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, BindingField, CapabilityDiagnostic, DiagnosticList, LayerVisualOverride,
    NodeId, NodeRecord, OPACITY_PERCENT_KEY, OverrideValue, VariableDef, VariableType,
    VariableUsage, VariableValue, VisualField, WireGuid, binding_covers_field, normalize_f32,
};
use crate::kiwi::schema_table::KiwiValue;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::variables::resolve::{parse_token_ref_target, resolve_alias_target};

use super::blob_table::rows_of;
use super::older_import::read_records;
use super::variables::extract_alias_guid;

/// Collection and name of a variable.
pub(super) type VarKey = (String, String);

const NAME_SUFFIX: &str = "-opacity-percent";

pub(super) fn token_of(key: &VarKey) -> String {
    format!("{}/{}", key.0, key.1)
}

fn description_of(source: &str) -> String {
    format!("Percent form of `{source}`, which Figma needs for opacity")
}

/// Moves the point of the decimal number, so that 0.007 gives 0.7 and not the 0.70000005 of a product.
fn percent_of(fraction: f32) -> f32 {
    let percent: f32 = format!("{fraction}e2").parse().unwrap_or(fraction);
    normalize_f32(percent.clamp(f32::MIN, f32::MAX))
}

pub(super) fn variable<'d>(doc: &'d AkDesignDocument, key: &VarKey) -> Option<&'d VariableDef> {
    doc.collections.get(&key.0)?.variables.get(&key.1)
}

/// The token of the binding that drives opacity, if that binding is one of the fraction.
fn fraction_token(fields: &BTreeMap<String, String>) -> Option<&str> {
    let mut keys = fields.iter().rev();
    let (key, token) = keys.find(|(key, _)| binding_covers_field(key, BindingField::Opacity))?;
    (key != OPACITY_PERCENT_KEY).then_some(token.as_str())
}

/// Whether a stored record binds its opacity to a variable.
fn binds_opacity(record: &KiwiValue) -> bool {
    ["variableConsumptionMap", "parameterConsumptionMap"]
        .into_iter()
        .filter_map(|map| record.field(map))
        .flat_map(|map| rows_of(Some(map), "entries"))
        .any(|entry| {
            entry.field("variableField").and_then(KiwiValue::as_str) == Some("OPACITY")
                && entry
                    .field("variableData")
                    .and_then(extract_alias_guid)
                    .is_some()
        })
}

fn bind_percent(fields: &mut BTreeMap<String, String>, token: String) {
    fields.retain(|key, _| !binding_covers_field(key, BindingField::Opacity));
    fields.insert(OPACITY_PERCENT_KEY.to_owned(), token);
}

/// Texts below this level name the percentage of a Figma file with the key of the fraction.
pub(super) const PERCENT_KEY_LEVEL: u32 = 13;

/// Gives the bindings that an older text took from a Figma file the key for percent; others were added by hand.
///
/// `older` are the nodes of texts below [`PERCENT_KEY_LEVEL`].
pub(super) fn name_stored_percent(
    doc: &mut AkDesignDocument,
    older: &BTreeSet<NodeId>,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let Some(preserved) = doc.preserved.as_ref().filter(|p| !p.wire_store.is_empty()) else {
        return Ok(());
    };
    let guid_of = |id: &NodeId| {
        let node = doc.nodes.get(id)?;
        fraction_token(&node.variable_bindings.fields)?;
        let guid = node.wire_guid;
        let guid = guid.or_else(|| preserved.source_to_wire.get(id).copied())?;
        Some((guid, id.clone()))
    };
    let bound: Vec<(WireGuid, NodeId)> = older.iter().filter_map(guid_of).collect();
    if bound.is_empty() {
        return Ok(());
    }
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    let mut stored = Vec::new();
    read_records(preserved, bound, &budget, limits, |id, record| {
        if binds_opacity(record) {
            stored.push(id);
        }
    })?;
    for id in stored {
        if let Some(node) = doc.nodes.get_mut(&id) {
            let fields = &mut node.variable_bindings.fields;
            if let Some(token) = fraction_token(fields).map(str::to_owned) {
                bind_percent(fields, token);
            }
        }
    }
    Ok(())
}

/// The document as Figma reads it: every opacity binding names a variable that holds percent.
pub(super) fn with_percent_variables<'d>(
    doc: &'d AkDesignDocument,
    budget: &RequestMemoryBudget,
    diagnostics: &mut DiagnosticList,
) -> DesignResult<Cow<'d, AkDesignDocument>> {
    let mut bound = doc
        .nodes
        .iter()
        .filter_map(|(id, node)| Some((id, fraction_token(&node.variable_bindings.fields)?)))
        .peekable();
    if bound.peek().is_none() {
        return Ok(Cow::Borrowed(doc));
    }
    let _copy = budget.try_reserve(size_of_val(doc) + doc.nodes.len() * NODE_BYTES)?;
    let mut forms = PercentForms::new(doc);
    let mut tokens: Vec<(&NodeId, String)> = Vec::new();
    for (id, token) in bound {
        // A token without a number, a `TokenTypeMismatch`, still hides the opacity of a component.
        let kept = match parse_token_ref_target(doc, token) {
            Ok(key)
                if variable(doc, &key).is_some_and(|def| def.var_type == VariableType::Float) =>
            {
                token_of(&forms.of(key))
            }
            Ok(_) => token.to_owned(),
            Err(error) => {
                diagnostics.push(CapabilityDiagnostic {
                    code: "OpacityBindingNotExported".to_owned(),
                    node_id: Some(id.as_str().to_owned()),
                    message: format!("the opacity token has no percent form for the file: {error}"),
                });
                token.to_owned()
            }
        };
        tokens.push((id, kept));
    }
    let made = forms.finish(diagnostics);
    let mut out = doc.clone();
    for ((collection, name), def) in made {
        if let Some(collection) = out.collections.get_mut(&collection) {
            collection.variables.insert(name, def);
        }
    }
    for (id, token) in tokens {
        if let Some(node) = out.nodes.get_mut(id) {
            bind_percent(&mut node.variable_bindings.fields, token);
        }
    }
    Ok(Cow::Owned(out))
}

const NODE_BYTES: usize = size_of::<NodeId>() + size_of::<NodeRecord>();

fn form_def(
    name: &str,
    source: &str,
    values_by_mode: BTreeMap<String, VariableValue>,
) -> VariableDef {
    VariableDef {
        name: name.to_owned(),
        var_type: VariableType::Float,
        values_by_mode,
        description: Some(description_of(source)),
        semantic: None,
        usage: Some(Box::new(VariableUsage {
            scopes: Some(vec!["OPACITY".to_owned()]),
            ..VariableUsage::default()
        })),
    }
}

/// Every field that an export gives the record of a percent form.
const FORM_FIELDS: [&str; 11] = [
    "description",
    "guid",
    "name",
    "parentIndex",
    "phase",
    "symbolDescription",
    "type",
    "variableDataValues",
    "variableResolvedType",
    "variableScopes",
    "variableSetID",
];

/// Whether a stored variable holds nothing that a percent form lacks; what its values say is not looked at.
pub(super) fn is_plain_form(record: &KiwiValue) -> bool {
    is_plain_record(record, NAME_SUFFIX, "floatValue")
}

/// Whether the record of a variable that an export named with `marker` holds no more than that export wrote.
pub(super) fn is_plain_record(record: &KiwiValue, marker: &str, value_field: &str) -> bool {
    let only = |value: &KiwiValue, known: &[&str]| {
        let fields = value.as_object();
        fields.is_some_and(|fields| fields.keys().all(|key| known.contains(&key.as_str())))
    };
    let is_plain_value = |entry: &KiwiValue| {
        let data = entry.field("variableData");
        only(entry, &["modeID", "variableData"])
            && data.is_some_and(|data| {
                only(data, &["dataType", "resolvedDataType", "value"])
                    && data
                        .field("value")
                        .is_some_and(|value| only(value, &[value_field]) || only(value, &["alias"]))
            })
    };
    let name = record.field("name").and_then(KiwiValue::as_str);
    name.is_some_and(|name| name.contains(marker))
        && only(record, &FORM_FIELDS)
        && record.field("symbolDescription") == record.field("description")
        && rows_of(record.field("variableDataValues"), "entries")
            .iter()
            .all(is_plain_value)
}

/// The percent forms that an export needs, each made once.
struct PercentForms<'d> {
    doc: &'d AkDesignDocument,
    /// Percent form of each variable that has one.
    by_source: BTreeMap<VarKey, VarKey>,
    taken: BTreeSet<VarKey>,
    /// Variables whose new percent form has no values yet.
    open: Vec<VarKey>,
}

impl<'d> PercentForms<'d> {
    fn new(doc: &'d AkDesignDocument) -> Self {
        let stored = stored_forms(doc, |_| true).into_iter();
        Self {
            doc,
            by_source: stored.map(|(form, source)| (source, form)).collect(),
            taken: BTreeSet::new(),
            open: Vec::new(),
        }
    }

    fn of(&mut self, source: VarKey) -> VarKey {
        if let Some(form) = self.by_source.get(&source) {
            return form.clone();
        }
        let first = format!("{}{NAME_SUFFIX}", source.1);
        let mut form = (source.0.clone(), first.clone());
        let mut number = 2_usize;
        while self.taken.contains(&form) || variable(self.doc, &form).is_some() {
            form.1 = format!("{first}-{number}");
            number += 1;
        }
        self.taken.insert(form.clone());
        self.by_source.insert(source.clone(), form.clone());
        self.open.push(source);
        form
    }

    /// The new variables, with the forms that their aliases need.
    fn finish(mut self, diagnostics: &mut DiagnosticList) -> Vec<(VarKey, VariableDef)> {
        let mut made = Vec::new();
        while let Some(source) = self.open.pop() {
            let Some(def) = variable(self.doc, &source) else {
                continue;
            };
            let form = self.of(source.clone());
            let mut values_by_mode = BTreeMap::new();
            for (mode, value) in &def.values_by_mode {
                let value = match value {
                    VariableValue::Float(fraction) => VariableValue::Float(percent_of(*fraction)),
                    VariableValue::Alias { collection, name } => {
                        match resolve_alias_target(self.doc, collection, name) {
                            Ok(target) => {
                                let (collection, name) = self.of(target);
                                VariableValue::Alias { collection, name }
                            }
                            Err(error) => {
                                diagnostics.push(CapabilityDiagnostic {
                                    code: "OpacityValueNotExported".to_owned(),
                                    node_id: None,
                                    message: format!(
                                        "the percent form of `{}` has no value for the mode `{mode}`: {error}",
                                        token_of(&source)
                                    ),
                                });
                                continue;
                            }
                        }
                    }
                    other => other.clone(),
                };
                values_by_mode.insert(mode.clone(), value);
            }
            let def = form_def(&form.1, &source.1, values_by_mode);
            made.push((form, def));
        }
        made
    }
}

/// The percent forms in `doc` that still say the same as their variable, with that variable.
fn stored_forms(
    doc: &AkDesignDocument,
    may_be_form: impl Fn(&VarKey) -> bool,
) -> BTreeMap<VarKey, VarKey> {
    let mut forms: BTreeMap<VarKey, VarKey> = BTreeMap::new();
    let mut sources: BTreeSet<VarKey> = BTreeSet::new();
    for (collection, own) in &doc.collections {
        for (name, def) in &own.variables {
            let Some((source, _)) = name.rsplit_once(NAME_SUFFIX) else {
                continue;
            };
            let key = (collection.clone(), source.to_owned());
            let is_form = *def == form_def(name, source, def.values_by_mode.clone())
                && variable(doc, &key).is_some_and(|of| of.var_type == VariableType::Float);
            let form = (collection.clone(), name.clone());
            // A second form of one variable stays a variable of its own.
            if is_form && may_be_form(&form) && sources.insert(key.clone()) {
                forms.insert(form, key);
            }
        }
    }
    loop {
        let differs = |(form, source): (&VarKey, &VarKey)| {
            let same = variable(doc, form)
                .zip(variable(doc, source))
                .is_some_and(|(form, source)| says_same(form, source, &forms));
            (!same).then(|| form.clone())
        };
        let changed: Vec<VarKey> = forms.iter().filter_map(differs).collect();
        if changed.is_empty() {
            return forms;
        }
        // What is an alias of a form that was changed is no form either.
        for form in changed {
            forms.remove(&form);
        }
    }
}

fn says_same(form: &VariableDef, source: &VariableDef, forms: &BTreeMap<VarKey, VarKey>) -> bool {
    let same_value = |form: &VariableValue, source: &VariableValue| match (form, source) {
        (VariableValue::Float(percent), VariableValue::Float(fraction)) => {
            *percent == percent_of(*fraction)
        }
        (
            VariableValue::Alias { collection, name },
            VariableValue::Alias {
                collection: source_collection,
                name: source_name,
            },
        ) => forms
            .get(&(collection.clone(), name.clone()))
            .is_some_and(|(of, own)| of == source_collection && own == source_name),
        _ => false,
    };
    form.values_by_mode.len() == source.values_by_mode.len()
        && form.values_by_mode.iter().all(|(mode, value)| {
            let source = source.values_by_mode.get(mode);
            source.is_some_and(|source| same_value(value, source))
        })
}

/// Undoes [`with_percent_variables`] on an import, so the fraction comes back exactly as it was written.
///
/// `plain` are the variables that hold no more than an export writes. A percent form that was changed
/// in Figma, or that something else uses, stays.
pub(super) fn restore_fractions(doc: &mut AkDesignDocument, plain: &BTreeSet<VarKey>) {
    let forms = stored_forms(doc, |form| plain.contains(form));
    if forms.is_empty() {
        return;
    }
    let sources: BTreeMap<String, String> = forms
        .iter()
        .map(|(form, source)| (token_of(form), token_of(source)))
        .collect();
    for node in doc.nodes.values_mut() {
        let fields = &mut node.variable_bindings.fields;
        if let Some(source) = fields.get(OPACITY_PERCENT_KEY).and_then(|t| sources.get(t)) {
            fields.remove(OPACITY_PERCENT_KEY);
            fields.insert("opacity".to_owned(), source.clone());
        }
        for own in &mut node.instance_overrides {
            if let OverrideValue::Layer(layer) = &mut own.value
                && let Some(visual) = &mut layer.visual
                && let Some(restored) = restored_override(visual, &sources)
            {
                **visual = restored;
            }
        }
    }
    let kept = forms_in_use(doc, &forms);
    for form in forms.keys().filter(|form| !kept.contains(*form)) {
        if let Some(collection) = doc.collections.get_mut(&form.0) {
            collection.variables.remove(&form.1);
        }
    }
}

/// `None` if no field of `visual` names a percent form for opacity.
fn restored_override(
    visual: &LayerVisualOverride,
    sources: &BTreeMap<String, String>,
) -> Option<LayerVisualOverride> {
    let mut changed = false;
    let mut fields = visual.fields().to_vec();
    for field in &mut fields {
        let VisualField::Bindings(entries) = field else {
            continue;
        };
        for (key, token) in entries.iter_mut() {
            if &**key == OPACITY_PERCENT_KEY
                && let Some(source) = token.as_deref().and_then(|token| sources.get(token))
            {
                (*key, *token) = ("opacity".into(), Some(source.as_str().into()));
                changed = true;
            }
        }
    }
    changed.then(|| LayerVisualOverride::new(fields))
}

/// The percent forms that a binding, a layout guide or another variable still names.
fn forms_in_use(doc: &AkDesignDocument, forms: &BTreeMap<VarKey, VarKey>) -> BTreeSet<VarKey> {
    let mut named: BTreeSet<&str> = BTreeSet::new();
    for node in doc.nodes.values() {
        named.extend(node.variable_bindings.fields.values().map(String::as_str));
        let guides = node.guides.iter().flat_map(|guides| &guides.layout);
        named.extend(guides.flat_map(|guide| guide.tokens.values().map(String::as_str)));
        for own in &node.instance_overrides {
            let OverrideValue::Layer(layer) = &own.value else {
                continue;
            };
            for field in layer.visual.iter().flat_map(|visual| visual.fields()) {
                if let VisualField::Bindings(entries) = field {
                    named.extend(entries.iter().filter_map(|(_, token)| token.as_deref()));
                }
            }
        }
    }
    let guides = doc.styles.values().flat_map(|style| &style.guides);
    named.extend(guides.flat_map(|guide| guide.tokens.values().map(String::as_str)));

    let aliases_of = |def: &VariableDef| {
        let values = def.values_by_mode.values();
        let aliases = values.filter_map(|value| match value {
            VariableValue::Alias { collection, name } => Some((collection.clone(), name.clone())),
            _ => None,
        });
        aliases.collect::<Vec<VarKey>>()
    };
    let is_named = |form: &&VarKey| named.contains(token_of(form).as_str());
    let mut open: Vec<VarKey> = forms.keys().filter(is_named).cloned().collect();
    for (collection, own) in &doc.collections {
        for (name, def) in &own.variables {
            if !forms.contains_key(&(collection.clone(), name.clone())) {
                open.extend(aliases_of(def));
            }
        }
    }
    let mut kept = BTreeSet::new();
    while let Some(key) = open.pop() {
        if forms.contains_key(&key) && !kept.contains(&key) {
            open.extend(variable(doc, &key).map(aliases_of).unwrap_or_default());
            kept.insert(key);
        }
    }
    kept
}
