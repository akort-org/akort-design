//! A colour reference with an alpha, such as `$brand/20%`: a Figma file needs a variable of its own for it.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, DiagnosticList, NodeId, NodeRecord,
    PreservedFigData, TokenAlpha, VariableDef, VariableType, VariableValue, authored_ref,
    encode_ref, split_ref,
};
use crate::kiwi::schema_table::KiwiValue;
use crate::variables::resolve::{parse_token_ref_target, resolve_alias_target};

use super::blob_table::rows_of;
use super::color_refs::{read, write};
use super::compile_pass::WireCtx;
use super::opacity_units::{VarKey, is_plain_record, token_of, variable};
use super::paints::solid_wire_alpha;

mod forms;
mod loops;
mod names;

use forms::FadedForms;
use loops::Loops;
use names::{FlatNames, parse_name};

/// A variable and the alpha that its colour is multiplied with.
type Faded = (VarKey, TokenAlpha);

const NODE_BYTES: usize = size_of::<NodeId>() + size_of::<NodeRecord>();

fn description_of(source: &str, alpha: TokenAlpha) -> String {
    format!(
        "`{}` as a variable, which Figma needs for a color with an alpha",
        alpha.authored(source)
    )
}

fn form_def(
    name: &str,
    (source, alpha): (&str, TokenAlpha),
    values_by_mode: BTreeMap<String, VariableValue>,
) -> VariableDef {
    VariableDef {
        name: name.to_owned(),
        var_type: VariableType::Color,
        values_by_mode,
        description: Some(description_of(source, alpha)),
        semantic: None,
        usage: None,
    }
}

fn is_color(doc: &AkDesignDocument, key: &VarKey) -> bool {
    variable(doc, key).is_some_and(|def| def.var_type == VariableType::Color)
}

/// Whether a stored variable is one that an export makes for a colour; what its values say is not looked at.
pub(super) fn is_plain_form(record: &KiwiValue) -> bool {
    let word = |owner: &KiwiValue, field: &str| {
        let word = owner.field(field).and_then(KiwiValue::as_str);
        word.map(str::to_owned)
    };
    let only = |owner: Option<&KiwiValue>, known: &[&str]| {
        let fields = owner.and_then(KiwiValue::as_object);
        fields.is_some_and(|fields| fields.keys().all(|key| known.contains(&key.as_str())))
    };
    let is_plain_value = |entry: &KiwiValue| {
        let Some(data) = entry.field("variableData") else {
            return false;
        };
        let alias = data.field("value").and_then(|value| value.field("alias"));
        let kind = if alias.is_some() { "ALIAS" } else { "COLOR" };
        word(data, "dataType").as_deref() == Some(kind)
            && word(data, "resolvedDataType").as_deref() == Some("COLOR")
            && (alias.is_none() || only(alias, &["guid"]))
    };
    word(record, "name").is_some_and(|name| parse_name(&name).is_some())
        && is_plain_record(record, "", "colorValue")
        // An export states no scopes for it, not even the default.
        && record.field("variableScopes").is_none()
        && word(record, "type").as_deref() == Some("VARIABLE")
        && word(record, "phase").as_deref() == Some("CREATED")
        && word(record, "variableResolvedType").as_deref() == Some("COLOR")
        && only(record.field("parentIndex"), &["guid", "position"])
        && only(record.field("variableSetID"), &["guid"])
        && only(record.field("variableDataValues"), &["entries"])
        && rows_of(record.field("variableDataValues"), "entries")
            .iter()
            .all(is_plain_value)
}

/// The variables of `doc` with the name of a generated one whose stored record, if any, is one that an export writes.
fn plain_forms(doc: &AkDesignDocument, stored: &WireCtx<'_>) -> DesignResult<BTreeSet<VarKey>> {
    let mut plain = BTreeSet::new();
    for (collection, own) in &doc.collections {
        for name in own
            .variables
            .keys()
            .filter(|name| parse_name(name).is_some())
        {
            let guids = stored.preserved.map(|preserved| &preserved.resource_guids);
            let guid = guids.and_then(|own| own.get(&format!("variable:{collection}:{name}")));
            let record = guid.map(|guid| stored.decode(*guid)).transpose()?.flatten();
            if record.is_none_or(|(record, _)| is_plain_form(&record)) {
                plain.insert((collection.clone(), name.clone()));
            }
        }
    }
    Ok(plain)
}

/// The alpha of `reference` and what is before it; an imported collection may have a brace in its name.
fn faded_parts(
    reference: &str,
    is_name: impl FnOnce() -> bool,
) -> DesignResult<Option<(&str, TokenAlpha)>> {
    match split_ref(reference) {
        Ok((base, alpha)) => Ok(alpha.map(|alpha| (base, alpha))),
        Err(_) if is_name() => Ok(None),
        Err(malformed) => Err(malformed.into()),
    }
}

/// The variable of an alias, and the alpha that the alias adds.
fn alias_parts(
    doc: &AkDesignDocument,
    collection: &str,
    name: &str,
) -> DesignResult<(VarKey, Option<TokenAlpha>)> {
    let is_name = || resolve_alias_target(doc, collection, name).is_ok();
    let (base, alpha) = match faded_parts(name, is_name)? {
        Some((base, alpha)) => (base, Some(alpha)),
        None => (name, None),
    };
    Ok((resolve_alias_target(doc, collection, base)?, alpha))
}

fn color_target(doc: &AkDesignDocument, reference: &str) -> DesignResult<VarKey> {
    let key = parse_token_ref_target(doc, reference)?;
    if is_color(doc, &key) {
        return Ok(key);
    }
    let name = token_of(&key);
    Err(DesignError::Validation(format!("`{name}` is no color")))
}

/// Every reference with an alpha that a layer or style has, with the first layer that has it.
fn faded_refs(doc: &AkDesignDocument) -> DesignResult<BTreeMap<String, Option<&NodeId>>> {
    let mut found = BTreeMap::new();
    let mut failed = None;
    let mut note = |reference: &String, node| {
        let is_name = || parse_token_ref_target(doc, reference).is_ok();
        match faded_parts(reference, is_name) {
            Ok(None) => {}
            Ok(Some(_)) => {
                found.entry(reference.clone()).or_insert(node);
            }
            Err(error) => failed = failed.take().or(Some(error)),
        }
    };
    for (id, node) in &doc.nodes {
        read::in_node(node, &mut |reference, _| note(reference, Some(id)));
    }
    read::in_styles(doc, &mut |reference, _| note(reference, None));
    failed.map_or(Ok(found), Err)
}

struct FadedAlias {
    owner: VarKey,
    mode: String,
    target: DesignResult<Faded>,
}

/// The values of variables that are an alias with an alpha.
fn faded_aliases(doc: &AkDesignDocument) -> DesignResult<Vec<FadedAlias>> {
    let mut found = Vec::new();
    for (own, collection) in &doc.collections {
        for (name, def) in &collection.variables {
            for (mode, value) in &def.values_by_mode {
                let VariableValue::Alias {
                    collection,
                    name: target,
                } = value
                else {
                    continue;
                };
                let is_name = || resolve_alias_target(doc, collection, target).is_ok();
                let Some((base, alpha)) = faded_parts(target, is_name)? else {
                    continue;
                };
                let owner = (own.clone(), name.clone());
                let target = resolve_alias_target(doc, collection, base).and_then(|key| {
                    if is_color(doc, &key) && is_color(doc, &owner) {
                        return Ok((key, alpha));
                    }
                    let name = token_of(&key);
                    let reason = format!("`{name}` or the variable that uses it is no color");
                    Err(DesignError::Validation(reason))
                });
                found.push(FadedAlias {
                    owner,
                    mode: mode.clone(),
                    target,
                });
            }
        }
    }
    Ok(found)
}

fn alias((collection, name): VarKey) -> VariableValue {
    VariableValue::Alias { collection, name }
}

fn value_lost(key: &VarKey, mode: &str, error: &DesignError) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "ColorAlphaValueNotExported".to_owned(),
        node_id: None,
        message: format!(
            "`{}` has no value with an alpha for the mode `{mode}` in the file: {error}",
            token_of(key)
        ),
    }
}

/// The document as Figma reads it: every colour with an alpha is a variable of its own.
pub(super) fn with_faded_variables<'d>(
    doc: Cow<'d, AkDesignDocument>,
    stored: &WireCtx<'_>,
    diagnostics: &mut DiagnosticList,
) -> DesignResult<Cow<'d, AkDesignDocument>> {
    let refs = faded_refs(&doc)?;
    let aliases = faded_aliases(&doc)?;
    if refs.is_empty() && aliases.is_empty() {
        return Ok(doc);
    }
    let budget = stored.budget;
    let _copy = budget.try_reserve(size_of_val(&*doc) + doc.nodes.len() * NODE_BYTES)?;
    let edges = aliases.iter().filter_map(|own| {
        let (target, _) = own.target.as_ref().ok()?;
        Some((&own.owner, target))
    });
    let plain = plain_forms(&doc, stored)?;
    let mut forms = FadedForms::new(&doc, Loops::of(&doc, edges), &plain, budget)?;
    let mut wanted: Vec<(Faded, String)> = Vec::new();
    let mut tokens: BTreeMap<String, String> = BTreeMap::new();
    for (reference, node) in refs {
        let Some((base, alpha)) = split_ref(&reference)
            .ok()
            .and_then(|(base, alpha)| Some((base, alpha?)))
        else {
            continue;
        };
        match color_target(&doc, base) {
            Ok(key) => wanted.push(((key, alpha), reference)),
            Err(error) => diagnostics.push(CapabilityDiagnostic {
                code: "ColorAlphaNotExported".to_owned(),
                node_id: node.map(|id| id.as_str().to_owned()),
                message: format!(
                    "`{}` is in the file as a plain color without its variable: {error}",
                    authored_ref(&reference)
                ),
            }),
        }
    }
    // The spelling of a reference must not decide which of two variables gets a name that both want.
    wanted.sort();
    for (faded, reference) in wanted {
        tokens.insert(reference, token_of(&forms.of(faded)?));
    }
    for own in &aliases {
        if let Ok(target) = &own.target {
            forms.follow_alias(&own.owner, &own.mode, target.clone())?;
        }
    }
    forms.follow_open()?;
    let mut values: Vec<(VarKey, String, VariableValue)> = Vec::new();
    for own in aliases {
        let value = own.target.and_then(|target| {
            forms.alias_value(&own.owner, &own.mode, &target, None, diagnostics)
        });
        match value {
            Ok(value) => values.push((own.owner, own.mode, value)),
            Err(error @ DesignError::LimitExceeded { .. }) => return Err(error),
            Err(error) => diagnostics.push(value_lost(&own.owner, &own.mode, &error)),
        }
    }
    let made = forms.finish(diagnostics)?;

    let mut out = doc.into_owned();
    for ((collection, name), def) in made {
        if let Some(collection) = out.collections.get_mut(&collection) {
            collection.variables.insert(name, def);
        }
    }
    for ((collection, name), mode, value) in values {
        let collection = out.collections.get_mut(&collection);
        if let Some(def) = collection.and_then(|own| own.variables.get_mut(&name)) {
            def.values_by_mode.insert(mode, value);
        }
    }
    let mut rename = |reference: &mut String, paint: Option<(&mut ColorRgba, &mut f32)>| {
        let Some(token) = tokens.get(reference) else {
            return;
        };
        reference.clone_from(token);
        // The form of the stored paint, which an unedited layer is compared with.
        if let Some((color, opacity)) = paint {
            (*color, *opacity) = solid_wire_alpha(*color, *opacity, true);
        }
    };
    for node in out.nodes.values_mut() {
        write::in_node(node, &mut rename);
    }
    write::in_styles(&mut out, &mut rename);
    Ok(Cow::Owned(out))
}

/// The generated variables among `plain` that still say the same as their source.
fn stored_forms(doc: &AkDesignDocument, plain: &BTreeSet<VarKey>) -> BTreeMap<VarKey, Faded> {
    let mut forms: BTreeMap<VarKey, Faded> = BTreeMap::new();
    let mut sources: BTreeSet<Faded> = BTreeSet::new();
    for (collection, own) in &doc.collections {
        for (name, def) in &own.variables {
            let Some((source, alpha)) = parse_name(name) else {
                continue;
            };
            let key = (collection.clone(), source.to_owned());
            let form = (collection.clone(), name.clone());
            let is_form = is_color(doc, &key)
                && *def == form_def(name, (source, alpha), def.values_by_mode.clone());
            // A second one with the same colour stays a variable of its own.
            if is_form && plain.contains(&form) && sources.insert((key.clone(), alpha)) {
                forms.insert(form, (key, alpha));
            }
        }
    }
    if !forms.is_empty() {
        // Its reference may mean the other variable.
        let names = FlatNames::of(doc);
        forms.retain(|form, _| !names.is_shared(form));
    }
    loop {
        let sources: BTreeSet<&VarKey> = forms.values().map(|(source, _)| source).collect();
        let differs = |(form, faded): (&VarKey, &Faded)| {
            let is_same = !sources.contains(form) && says_same(doc, form, faded, &forms);
            (!is_same).then(|| form.clone())
        };
        let changed: Vec<VarKey> = forms.iter().filter_map(differs).collect();
        if changed.is_empty() {
            return forms;
        }
        // What is an alias of a variable that stays is no form either.
        for form in changed {
            forms.remove(&form);
        }
    }
}

fn says_same(
    doc: &AkDesignDocument,
    form: &VarKey,
    (source, alpha): &Faded,
    forms: &BTreeMap<VarKey, Faded>,
) -> bool {
    let Some((form, source)) = variable(doc, form).zip(variable(doc, source)) else {
        return false;
    };
    // The same for `$brand/20%` and for an alias of the variable that stands for it.
    let faded_target = |collection: &str, name: &str| -> Option<(VarKey, Option<TokenAlpha>)> {
        let (key, own) = alias_parts(doc, collection, name).ok()?;
        Some(match (forms.get(&key), own) {
            (Some((source, stored)), None) => (source.clone(), Some(*stored)),
            _ => (key, own),
        })
    };
    let same_value = |form: &VariableValue, source: &VariableValue| match (form, source) {
        (VariableValue::Color(faded), VariableValue::Color(color)) => *faded == alpha.apply(*color),
        (
            VariableValue::Alias { collection, name },
            VariableValue::Alias {
                collection: source_collection,
                name: source_name,
            },
        ) => {
            let expected = faded_target(source_collection, source_name).map(|(key, own)| {
                let alpha = own.map_or(*alpha, |own| own.multiply(*alpha));
                (key, Some(alpha))
            });
            expected.is_some() && faded_target(collection, name) == expected
        }
        _ => false,
    };
    form.values_by_mode.len() == source.values_by_mode.len()
        && form.values_by_mode.iter().all(|(mode, value)| {
            let source = source.values_by_mode.get(mode);
            source.is_some_and(|source| same_value(value, source))
        })
}

/// The aliases among the values of `def`.
fn aliases_of(def: &VariableDef) -> impl Iterator<Item = VarKey> {
    def.values_by_mode.values().filter_map(|value| match value {
        VariableValue::Alias { collection, name } => Some((collection.clone(), name.clone())),
        _ => None,
    })
}

/// Those of `forms` that a layer, a style or another variable uses.
fn forms_in_use(
    doc: &AkDesignDocument,
    preserved: &PreservedFigData,
    forms: &BTreeMap<VarKey, Faded>,
) -> BTreeSet<VarKey> {
    let by_token: BTreeMap<String, &VarKey> =
        forms.keys().map(|form| (token_of(form), form)).collect();
    let mut open: Vec<VarKey> = Vec::new();
    let mut note = |reference: &String, _: Option<(&ColorRgba, &f32)>| {
        open.extend(by_token.get(reference).map(|form| (*form).clone()));
    };
    for node in doc.nodes.values() {
        read::in_node(node, &mut note);
    }
    read::in_styles(doc, &mut note);
    for text in preserved.derived_text.values() {
        read::in_rows(&text.style_overrides, &mut note);
    }
    for (collection, own) in &doc.collections {
        for (name, def) in &own.variables {
            if !forms.contains_key(&(collection.clone(), name.clone())) {
                open.extend(aliases_of(def));
            }
        }
    }
    let mut used = BTreeSet::new();
    while let Some(key) = open.pop() {
        if forms.contains_key(&key) && !used.contains(&key) {
            open.extend(variable(doc, &key).into_iter().flat_map(aliases_of));
            used.insert(key);
        }
    }
    used
}

/// Undoes [`with_faded_variables`] on an import, so the reference comes back as it was written.
///
/// `plain` are the variables that hold no more than an export writes. One that was changed in Figma, or that
/// nothing uses, stays.
pub(super) fn restore_faded(
    doc: &mut AkDesignDocument,
    preserved: &mut PreservedFigData,
    plain: &BTreeSet<VarKey>,
) {
    let mut forms = stored_forms(doc, plain);
    if forms.is_empty() {
        return;
    }
    let used = forms_in_use(doc, preserved, &forms);
    forms.retain(|form, _| used.contains(form));
    let names: BTreeMap<String, String> = forms
        .iter()
        .map(|(form, (source, alpha))| (token_of(form), encode_ref(&token_of(source), *alpha)))
        .collect();
    let mut rename = |reference: &mut String, paint: Option<(&mut ColorRgba, &mut f32)>| {
        let Some(faded) = names.get(reference) else {
            return;
        };
        reference.clone_from(faded);
        // The text multiplies an opacity beside such a reference in, so the stored one moves into the colour.
        if let Some((color, opacity)) = paint
            && color.a == 1.0
        {
            (color.a, *opacity) = (*opacity, 1.0);
        }
    };
    for node in doc.nodes.values_mut() {
        write::in_node(node, &mut rename);
    }
    write::in_styles(doc, &mut rename);
    for text in preserved.derived_text.values_mut() {
        write::in_rows(&mut text.style_overrides, &mut rename);
    }
    for (collection, own) in &mut doc.collections {
        let is_kept = |name: &String| !forms.contains_key(&(collection.clone(), name.clone()));
        own.variables.retain(|name, _| is_kept(name));
        for def in own.variables.values_mut() {
            for value in def.values_by_mode.values_mut() {
                if let VariableValue::Alias { collection, name } = value
                    && let Some((source, alpha)) = forms.get(&(collection.clone(), name.clone()))
                {
                    *value = alias((source.0.clone(), encode_ref(&source.1, *alpha)));
                }
            }
        }
    }
}
