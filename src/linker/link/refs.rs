use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BindingField, BindingKeyTarget, Effect, LayoutGuide, ModuleKind, NodeId, NodeKind, NodeRecord,
    OverrideValue, Paint, PaintKind, TextStyle, TokenAlpha, VariableCollection, VariableType,
    authored_ref, binding_key, is_file_reference, join_ref, local_id, split_ref, split_scoped_id,
    was_imported,
};
use crate::linker::graph::{LoadedModule, ProjectGraph};
use crate::variables::resolve::bound_paint_slot;

/// For each module, the import aliases and the paths they stand for.
pub(crate) type AliasTables = BTreeMap<String, BTreeMap<String, String>>;

pub(crate) fn alias_tables(graph: &ProjectGraph) -> AliasTables {
    let table = |module: &LoadedModule| {
        let uses = module.parsed.uses.iter();
        uses.map(|decl| (decl.alias.clone(), decl.module_path.clone()))
            .collect()
    };
    let modules = graph.modules.iter();
    modules
        .map(|(rel_path, module)| (rel_path.clone(), table(module)))
        .collect()
}

/// The id of a record that `raw_ref` names, which the file may lack; no token or style is named like that.
///
/// The first version put the alias of the tokens in front, as if they were there.
fn file_reference<'r>(
    raw_ref: &'r str,
    module_path: &str,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> Option<&'r str> {
    let body = raw_ref.strip_prefix(['$', '@']).unwrap_or(raw_ref);
    let in_module = body.split_once('.').filter(|(alias, _)| {
        let table = alias_tables.get(module_path);
        table.is_some_and(|table| table.contains_key(*alias))
    });
    let id = in_module.map_or(body, |(_, id)| id);
    is_file_reference(id).then_some(id)
}

pub(crate) fn resolve_token_ref(
    stored_ref: &str,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<String> {
    let (base, alpha) = split_ref(stored_ref)?;
    if let Some(id) = file_reference(base, module_path, alias_tables) {
        return Ok(join_ref(id, alpha));
    }
    let found = resolve_token_ref_parts(stored_ref, module_path, graph, alias_tables)?;
    let name = format!("{}.{}", found.collection, found.name);
    Ok(join_ref(&name, found.alpha))
}

/// Like [`resolve_token_ref`], for a place that takes nothing but a colour.
pub(super) fn resolve_color_token_ref(
    stored_ref: &str,
    place: &str,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<String> {
    let linked = resolve_token_ref(stored_ref, module_path, graph, alias_tables)?;
    let (base, _) = split_ref(&linked)?;
    let var_type = base
        .split_once('.')
        .and_then(|(collection, name)| declared_type(graph, collection, name));
    match var_type.filter(|found| *found != VariableType::Color) {
        Some(found) => Err(DesignError::Link(format!(
            "token `{}` in `{module_path}` is {found:?}, but {place} takes a colour",
            authored_ref(stored_ref)
        ))),
        None => Ok(linked),
    }
}

fn declared_type(graph: &ProjectGraph, collection: &str, name: &str) -> Option<VariableType> {
    graph.modules.values().find_map(|module| {
        let own = module.parsed.document.collections.get(collection)?;
        own.variables.get(name).map(|var| var.var_type)
    })
}

/// The variable that a reference leads to, and the alpha it puts on it.
pub(super) struct LinkedToken {
    pub(super) collection: String,
    pub(super) name: String,
    pub(super) alpha: Option<TokenAlpha>,
}

pub(super) fn resolve_token_ref_parts(
    stored_ref: &str,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<LinkedToken> {
    let (base, alpha) = split_ref(stored_ref)?;
    let shown = match alpha {
        Some(_) => authored_ref(stored_ref),
        None => stored_ref.to_owned(),
    };
    let (collection, name) = find_token(base, &shown, module_path, graph, alias_tables)?;
    if alpha.is_some()
        && let Some(found) = declared_type(graph, &collection, &name)
        && found != VariableType::Color
    {
        return Err(DesignError::Link(format!(
            "token `{shown}` in `{module_path}` is {found:?}; an alpha works only on a colour"
        )));
    }
    Ok(LinkedToken {
        collection,
        name,
        alpha,
    })
}

/// `raw_ref` is the reference as messages show it, `base` the same without an alpha.
fn find_token(
    base: &str,
    raw_ref: &str,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<(String, String)> {
    let (had_sigil, body) = match base.strip_prefix('$') {
        Some(s) => (true, s),
        None => (false, base),
    };
    if body.is_empty() {
        return Err(DesignError::Link(format!(
            "invalid token reference `{raw_ref}` in `{module_path}`: empty token reference"
        )));
    }
    if let Some((prefix, rest)) = body.split_once('.') {
        if rest.is_empty() {
            return Err(DesignError::Link(format!(
                "invalid token reference `{raw_ref}` in `{module_path}`: empty token name"
            )));
        }
        if let Some(target_path) = alias_tables.get(module_path).and_then(|m| m.get(prefix)) {
            let mut visited = BTreeSet::new();
            let Some((col_key, var_key)) =
                find_token_in_module(target_path, rest, graph, &mut visited)?
            else {
                return Err(DesignError::Link(format!(
                    "unresolved token `{raw_ref}` in `{module_path}`: `{rest}` not found in `{target_path}`"
                )));
            };
            return Ok((col_key, var_key));
        }
        if !had_sigil {
            let mut visited = BTreeSet::new();
            if let Some((col_key, var_key)) =
                find_token_in_module(module_path, body, graph, &mut visited)?
            {
                return Ok((col_key, var_key));
            }
        }
        return Err(DesignError::Link(format!(
            "unknown import alias `{prefix}` in `{module_path}` for token reference `{raw_ref}`"
        )));
    }

    if !had_sigil {
        let mut visited = BTreeSet::new();
        if let Some((col_key, var_key)) =
            find_token_in_module(module_path, body, graph, &mut visited)?
        {
            return Ok((col_key, var_key));
        }
    }
    Err(DesignError::Link(format!(
        "invalid token reference `{raw_ref}` in `{module_path}`: expected `$alias.token`"
    )))
}

pub(crate) fn strip_collection_prefix<'a>(s: &'a str, col: &str) -> Option<&'a str> {
    if col.is_empty() {
        return None;
    }
    s.strip_prefix(col)
        .and_then(|tail| tail.strip_prefix('.').or_else(|| tail.strip_prefix('/')))
        .filter(|rest| !rest.is_empty())
}

fn find_token_in_module(
    target_path: &str,
    rest: &str,
    graph: &ProjectGraph,
    visited: &mut BTreeSet<String>,
) -> DesignResult<Option<(String, String)>> {
    if !visited.insert(target_path.to_owned()) {
        return Ok(None);
    }
    let Some(target_module) = graph.modules.get(target_path) else {
        return Ok(None);
    };

    let mut prefix_candidates: Vec<(usize, &str, &VariableCollection, &str)> = Vec::new();
    for (col_key, col) in &target_module.parsed.document.collections {
        if let Some(var_part) = strip_collection_prefix(rest, col_key.as_str()) {
            prefix_candidates.push((col_key.len(), col_key.as_str(), col, var_part));
        }
        if col.name != *col_key
            && let Some(var_part) = strip_collection_prefix(rest, col.name.as_str())
        {
            prefix_candidates.push((col.name.len(), col_key.as_str(), col, var_part));
        }
    }
    prefix_candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    for (_, col_key, col, var_part) in prefix_candidates {
        if col.variables.contains_key(var_part) {
            return Ok(Some((col_key.to_owned(), var_part.to_owned())));
        }
        if let Some((vk, _)) = col.variables.iter().find(|(_, v)| v.name == var_part) {
            return Ok(Some((col_key.to_owned(), vk.clone())));
        }
    }

    let mut direct_matches: Vec<(String, String)> = Vec::new();
    for (col_key, col) in &target_module.parsed.document.collections {
        if col.variables.contains_key(rest) {
            direct_matches.push((col_key.clone(), rest.to_owned()));
        } else if let Some((vk, _)) = col.variables.iter().find(|(_, v)| v.name == rest) {
            direct_matches.push((col_key.clone(), vk.clone()));
        }
    }
    if direct_matches.len() == 1 {
        return Ok(direct_matches.into_iter().next());
    }
    if direct_matches.len() > 1 {
        return Err(DesignError::Link(format!(
            "ambiguous token `{rest}` in `{target_path}` matches multiple collections"
        )));
    }

    if target_module.kind == ModuleKind::Token {
        let mut transitive_matches: Vec<(String, String)> = Vec::new();
        for use_decl in &target_module.parsed.uses {
            if let Some(found) = find_token_in_module(&use_decl.module_path, rest, graph, visited)?
            {
                transitive_matches.push(found);
            }
        }
        if transitive_matches.len() == 1 {
            return Ok(transitive_matches.into_iter().next());
        }
        if transitive_matches.len() > 1 {
            return Err(DesignError::Link(format!(
                "ambiguous re-exported token `{rest}` in `{target_path}`"
            )));
        }
    }

    Ok(None)
}

fn find_local_style_in_module(
    module_path: &str,
    style_name: &str,
    graph: &ProjectGraph,
) -> Option<String> {
    let module = graph.modules.get(module_path)?;
    if module.parsed.document.styles.contains_key(style_name) {
        return Some(style_name.to_owned());
    }
    module
        .parsed
        .document
        .styles
        .iter()
        .find(|(_, s)| s.name == style_name)
        .map(|(key, _)| key.clone())
}

fn find_style_in_module(
    target_path: &str,
    style_name: &str,
    graph: &ProjectGraph,
    visited: &mut BTreeSet<String>,
) -> DesignResult<Option<String>> {
    if !visited.insert(target_path.to_owned()) {
        return Ok(None);
    }
    let Some(target_module) = graph.modules.get(target_path) else {
        return Ok(None);
    };
    if target_module
        .parsed
        .document
        .styles
        .contains_key(style_name)
    {
        return Ok(Some(style_name.to_owned()));
    }
    if let Some((key, _)) = target_module
        .parsed
        .document
        .styles
        .iter()
        .find(|(_, s)| s.name == style_name)
    {
        return Ok(Some(key.clone()));
    }
    if target_module.kind == ModuleKind::Token {
        let mut transitive_matches: Vec<String> = Vec::new();
        for use_decl in &target_module.parsed.uses {
            if let Some(found) =
                find_style_in_module(&use_decl.module_path, style_name, graph, visited)?
            {
                transitive_matches.push(found);
            }
        }
        transitive_matches.sort();
        transitive_matches.dedup();
        if transitive_matches.len() == 1 {
            return Ok(transitive_matches.into_iter().next());
        }
        if transitive_matches.len() > 1 {
            return Err(DesignError::Link(format!(
                "ambiguous re-exported style `{style_name}` in `{target_path}`"
            )));
        }
    }
    Ok(None)
}

pub(crate) fn resolve_style_ref(
    raw_ref: &str,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<String> {
    if let Some(id) = file_reference(raw_ref, module_path, alias_tables) {
        return Ok(id.to_owned());
    }
    let (had_sigil, body) = match raw_ref.strip_prefix('@') {
        Some(s) => (true, s),
        None => (false, raw_ref),
    };
    if body.is_empty() {
        return Err(DesignError::Link(format!(
            "invalid style reference `{raw_ref}` in `{module_path}`: empty style reference"
        )));
    }
    if let Some((prefix, style_name)) = body.split_once('.') {
        if style_name.is_empty() {
            return Err(DesignError::Link(format!(
                "invalid style reference `{raw_ref}` in `{module_path}`: empty style name"
            )));
        }
        if let Some(target_path) = alias_tables.get(module_path).and_then(|m| m.get(prefix)) {
            if !graph.modules.contains_key(target_path) {
                return Err(DesignError::Link(format!(
                    "imported module `{target_path}` not loaded for style reference `{raw_ref}`"
                )));
            }
            let mut visited = BTreeSet::new();
            let Some(style_key) =
                find_style_in_module(target_path, style_name, graph, &mut visited)?
            else {
                return Err(DesignError::Link(format!(
                    "unresolved style `{raw_ref}` in `{module_path}`: `{style_name}` not found in `{target_path}`"
                )));
            };
            return Ok(style_key);
        }
        if !had_sigil && let Some(local_key) = find_local_style_in_module(module_path, body, graph)
        {
            return Ok(local_key);
        }
        return Err(DesignError::Link(format!(
            "unknown import alias `{prefix}` in `{module_path}` for style reference `{raw_ref}`"
        )));
    }

    if !had_sigil && let Some(local_key) = find_local_style_in_module(module_path, body, graph) {
        return Ok(local_key);
    }
    Err(DesignError::Link(format!(
        "invalid style reference `{raw_ref}` in `{module_path}`: expected `@alias.style`"
    )))
}

/// Whether `raw_ref` names a component that the `.fig` file of the project does not hold.
pub(super) fn is_absent_component(raw_ref: &str, module_path: &str, graph: &ProjectGraph) -> bool {
    if !is_file_reference(raw_ref) {
        return false;
    }
    let id = NodeId::new(raw_ref);
    // Nearly every reference stays within its module.
    let own = graph.modules.get(module_path).into_iter();
    let mut modules = own.chain(graph.modules.values());
    let is_here = modules.any(|module| module.parsed.document.nodes.contains_key(&id));
    // One that was deleted is a mistake like any other name that leads nowhere.
    !is_here && !was_imported(graph.preservation.as_deref(), &id)
}

pub(super) fn resolve_component_target(
    raw_ref: &str,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<(String, NodeId)> {
    if let Some((_, target_path)) = split_scoped_id(raw_ref) {
        let comp_id = find_component_in_module(&target_path, raw_ref, graph, raw_ref, module_path)?;
        return Ok((target_path, comp_id));
    }

    if let Some((alias, target)) = raw_ref.split_once("::") {
        let target_path = alias_tables
            .get(module_path)
            .and_then(|m| m.get(alias))
            .ok_or_else(|| {
                DesignError::Link(format!(
                    "unknown import alias `{alias}` in `{module_path}` for component `{raw_ref}`"
                ))
            })?;
        let comp_id = find_component_in_module(target_path, target, graph, raw_ref, module_path)?;
        return Ok((target_path.clone(), comp_id));
    }

    if let Some((prefix, target)) = raw_ref.split_once('.') {
        if let Some(target_path) = alias_tables.get(module_path).and_then(|m| m.get(prefix)) {
            let comp_id =
                find_component_in_module(target_path, target, graph, raw_ref, module_path)?;
            return Ok((target_path.clone(), comp_id));
        }
        if let Some(local_id) = try_find_component_in_module(module_path, raw_ref, graph)? {
            return Ok((module_path.to_owned(), local_id));
        }
        return Err(DesignError::Link(format!(
            "unresolved component `{raw_ref}` in `{module_path}`: unknown alias `{prefix}` and no matching local component"
        )));
    }

    let comp_id = find_component_in_module(module_path, raw_ref, graph, raw_ref, module_path)?;
    Ok((module_path.to_owned(), comp_id))
}

fn find_component_in_module(
    target_path: &str,
    target: &str,
    graph: &ProjectGraph,
    raw_ref: &str,
    caller_path: &str,
) -> DesignResult<NodeId> {
    try_find_component_in_module(target_path, target, graph)?.ok_or_else(|| {
        DesignError::Link(format!(
            "unresolved component `{raw_ref}` in `{caller_path}`: `{target}` not found in `{target_path}`"
        ))
    })
}

pub(super) fn try_find_component_in_module(
    target_path: &str,
    target: &str,
    graph: &ProjectGraph,
) -> DesignResult<Option<NodeId>> {
    let Some(module) = graph.modules.get(target_path) else {
        return Ok(None);
    };
    let nodes = &module.parsed.document.nodes;

    if let Some(node) = nodes.get(&NodeId::new(target)) {
        if !matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet) {
            return Err(DesignError::Link(format!(
                "component target `{target}` in `{target_path}` is {:?}, expected Component or ComponentSet",
                node.kind
            )));
        }
        return Ok(Some(node.id.clone()));
    }

    if let Some(node) = nodes.values().find(|n| local_id(&n.id) == target) {
        if !matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet) {
            return Err(DesignError::Link(format!(
                "component target `{target}` in `{target_path}` is {:?}, expected Component or ComponentSet",
                node.kind
            )));
        }
        return Ok(Some(node.id.clone()));
    }

    if let Some(node) = nodes
        .values()
        .find(|n| n.source_id.as_ref().is_some_and(|s| s.as_str() == target))
    {
        if !matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet) {
            return Err(DesignError::Link(format!(
                "component target `{target}` in `{target_path}` is {:?}, expected Component or ComponentSet",
                node.kind
            )));
        }
        return Ok(Some(node.id.clone()));
    }

    let name_matches: Vec<&NodeRecord> = nodes.values().filter(|n| n.name == target).collect();
    if name_matches.is_empty() {
        return Ok(None);
    }
    let comp_matches: Vec<&NodeRecord> = name_matches
        .iter()
        .copied()
        .filter(|n| matches!(n.kind, NodeKind::Component | NodeKind::ComponentSet))
        .collect();
    match comp_matches.len() {
        1 => Ok(Some(comp_matches[0].id.clone())),
        0 => Err(DesignError::Link(format!(
            "component target `{target}` in `{target_path}` is {:?}, expected Component or ComponentSet",
            name_matches[0].kind
        ))),
        _ => Err(DesignError::Link(format!(
            "ambiguous component name `{target}` in `{target_path}`"
        ))),
    }
}

pub(super) fn rewrite_node_refs(
    node: &mut NodeRecord,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<Vec<(String, NodeId)>> {
    for val in node.variable_bindings.fields.values_mut() {
        *val = resolve_token_ref(val, module_path, graph, alias_tables)?;
    }
    for paint in &mut node.fills {
        link_paint_tokens(paint, module_path, graph, alias_tables)?;
    }
    for stroke in &mut node.strokes {
        link_paint_tokens(&mut stroke.paint, module_path, graph, alias_tables)?;
    }
    let bindings = &mut node.variable_bindings.fields;
    fold_bound_opacities(&mut node.fills, |own| own, |own| own, bindings, "fills")?;
    fold_bound_opacities(
        &mut node.strokes,
        |own| &own.paint,
        |own| &mut own.paint,
        bindings,
        "strokes",
    )?;
    rewrite_effect_tokens(&mut node.effects, module_path, graph, alias_tables)?;
    if let Some(text) = &mut node.text {
        rewrite_text_style_tokens(&mut text.default_style, module_path, graph, alias_tables)?;
        for run in &mut text.runs {
            rewrite_text_style_tokens(&mut run.style, module_path, graph, alias_tables)?;
        }
    }
    if let Some(guides) = &mut node.guides {
        rewrite_guide_tokens(&mut guides.layout, module_path, graph, alias_tables)?;
    }
    let mut swapped_components = Vec::new();
    for ov in &mut node.instance_overrides {
        match &mut ov.value {
            OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) => {
                for paint in paints {
                    rewrite_paint_tokens(paint, module_path, graph, alias_tables)?;
                }
            }
            OverrideValue::ComponentSwap(comp_id) => {
                if is_absent_component(comp_id.as_str(), module_path, graph) {
                    continue;
                }
                let (comp_module_path, comp_root_id) =
                    resolve_component_target(comp_id.as_str(), module_path, graph, alias_tables)?;
                *comp_id = comp_root_id.clone();
                swapped_components.push((comp_module_path, comp_root_id));
            }
            OverrideValue::Layer(layer) => {
                if let Some(effects) = layer.visual.as_mut().and_then(|own| own.effects_mut()) {
                    rewrite_effect_tokens(effects, module_path, graph, alias_tables)?;
                }
            }
            OverrideValue::Text(_)
            | OverrideValue::Icon(_)
            | OverrideValue::ImageAsset(_)
            | OverrideValue::Visible(_)
            | OverrideValue::Property(_)
            | OverrideValue::Opacity(_)
            | OverrideValue::Size { .. } => {}
        }
    }
    for style_val in node.style_refs.values_mut() {
        *style_val = resolve_style_ref(style_val, module_path, graph, alias_tables)?;
    }
    Ok(swapped_components)
}

pub(super) fn rewrite_guide_tokens(
    guides: &mut [LayoutGuide],
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<()> {
    let tokens = guides
        .iter_mut()
        .flat_map(|guide| guide.tokens.values_mut());
    for token in tokens {
        *token = resolve_token_ref(token, module_path, graph, alias_tables)?;
    }
    Ok(())
}

/// Links the tokens of a paint that no binding can reach, and folds its opacity.
pub(super) fn rewrite_paint_tokens(
    paint: &mut Paint,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<()> {
    link_paint_tokens(paint, module_path, graph, alias_tables)?;
    if let PaintKind::Solid {
        token_ref: Some(token),
        ..
    } = &mut paint.kind
        && let Some(faded) = faded_by_opacity(token, paint.opacity)?
    {
        *token = faded;
        paint.opacity = 1.0;
    }
    Ok(())
}

fn link_paint_tokens(
    paint: &mut Paint,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<()> {
    match &mut paint.kind {
        PaintKind::Solid { token_ref, .. } => {
            if let Some(tok) = token_ref {
                *tok = resolve_token_ref(tok, module_path, graph, alias_tables)?;
            }
        }
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = &mut stop.token_ref {
                    *tok = resolve_token_ref(tok, module_path, graph, alias_tables)?;
                }
            }
        }
        PaintKind::Image { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video { .. }
        | PaintKind::Custom { .. } => {}
    }
    Ok(())
}

/// A faded reference with the opacity of its paint in it; `None` if there is nothing to fold, as a plain token replaces the opacity like in Figma.
fn faded_by_opacity(token: &str, opacity: f32) -> DesignResult<Option<String>> {
    let (base, alpha) = split_ref(token)?;
    // The colour stored beside a variable that the file lacks is drawn as it is, so its opacity stays.
    let Some(alpha) = alpha.filter(|_| opacity != 1.0 && !is_file_reference(base)) else {
        return Ok(None);
    };
    let factor = TokenAlpha::from_factor(opacity).map_err(|error| {
        DesignError::Link(format!(
            "opacity of the paint `{}`: {error}",
            authored_ref(token)
        ))
    })?;
    Ok(Some(join_ref(base, Some(alpha.multiply(factor)))))
}

/// Folds the opacity of each solid paint of `list` into the reference that colours it, which may stand in a binding.
fn fold_bound_opacities<T>(
    items: &mut [T],
    paint_of: impl Fn(&T) -> &Paint,
    paint_mut: impl Fn(&mut T) -> &mut Paint,
    bindings: &mut BTreeMap<String, String>,
    list: &str,
) -> DesignResult<()> {
    for index in 0..items.len() {
        let paint = paint_of(&items[index]);
        let PaintKind::Solid { token_ref, .. } = &paint.kind else {
            continue;
        };
        if paint.opacity == 1.0 {
            continue;
        }
        let own_key = format!("{list}[{index}].color");
        let own = token_ref.as_ref().map(|token| (&own_key, token));
        let bound = bindings
            .iter()
            .filter(|(key, _)| bound_index(key, list, items, &paint_of) == Some(index));
        // The renderer applies them in the order of their keys, and a binding before the paint under the same key.
        let winner = own
            .into_iter()
            .chain(bound)
            .filter(|(_, token)| !names_absent(token))
            .max_by_key(|(key, _)| *key);
        let Some((_, token)) = winner else { continue };
        let Some(faded) = faded_by_opacity(token, paint.opacity)? else {
            continue;
        };
        let token = token.clone();
        for (key, held) in bindings.iter_mut() {
            if *held == token && bound_index(key, list, items, &paint_of) == Some(index) {
                held.clone_from(&faded);
            }
        }
        let paint = paint_mut(&mut items[index]);
        paint.opacity = 1.0;
        if let PaintKind::Solid {
            token_ref: Some(held),
            ..
        } = &mut paint.kind
            && *held == token
        {
            *held = faded;
        }
    }
    Ok(())
}

/// The paint of `list` that a binding under `key` colours.
fn bound_index<T>(
    key: &str,
    list: &str,
    items: &[T],
    paint_of: impl Fn(&T) -> &Paint,
) -> Option<usize> {
    let Some(BindingKeyTarget::Field(field)) = binding_key(key) else {
        return None;
    };
    let of_list = match field {
        BindingField::Fill(_) => list == "fills",
        BindingField::Stroke(_) => list == "strokes",
        _ => false,
    };
    let slot = bound_paint_slot(key, field).filter(|_| of_list)?;
    slot.index_in(items, paint_of)
}

/// Whether the file lacks the variable of `token`, so that it colours nothing.
fn names_absent(token: &str) -> bool {
    split_ref(token).is_ok_and(|(base, _)| is_file_reference(base))
}

pub(super) fn rewrite_effect_tokens(
    effects: &mut [Effect],
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<()> {
    for token in effects
        .iter_mut()
        .filter_map(|own| own.color_token.as_mut())
    {
        *token = resolve_color_token_ref(token, "a shadow", module_path, graph, alias_tables)?;
    }
    Ok(())
}

pub(super) fn rewrite_text_style_tokens(
    style: &mut TextStyle,
    module_path: &str,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> DesignResult<()> {
    if let Some(tok) = &mut style.color_token {
        *tok = resolve_token_ref(tok, module_path, graph, alias_tables)?;
    }
    Ok(())
}
