//! The lint of a linked file: every rule in the requested modes, then `wcag-contrast` in each other mode.

use std::collections::BTreeSet;

use crate::error::{DesignError, DesignResult};
use crate::ir::binding::{BindingField, BindingKeyTarget, binding_key};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, IgnoredKind, LintIssue, LintSeverity, OccurrenceId,
    ResolvedBindings, ResolvedTokens, ResolvedView, ThemeOverlay, VariableCollection,
    VariableValue, ViewportSpec,
};
use crate::limits::DesignLimits;
use crate::linker::LinkedProject;
use crate::lint::contrast::{ContrastByOccurrence, contrast_issues};
use crate::lint::rules::make_issue;
use crate::lint::{LintConfig, LintReport, LintScope, RULE_WCAG_CONTRAST, collect_findings};
use crate::variables::resolve::{
    build_override_map, collection_mode_ids, find_collection, page_background,
    parse_token_ref_target, resolve_alias_target, resolve_view_bindings_with_diagnostics,
};
use crate::vcs::merge3::invariants::{
    collect_node_token_refs, collect_page_token_ref, collect_style_token_refs,
};

use super::DesignEngine;

/// What the lint of a linked file looks at.
#[derive(Clone, Copy)]
pub(super) struct LintRequest<'a> {
    pub(super) linked: &'a LinkedProject,
    /// The effective overlay; a collection with a mode in it keeps that mode.
    pub(super) overlay: Option<&'a ThemeOverlay>,
    pub(super) viewport: Option<&'a ViewportSpec>,
    pub(super) config: &'a LintConfig,
    pub(super) scope: Option<&'a LintScope>,
    pub(super) limits: &'a DesignLimits,
}

/// What another mode shows.
struct Judged {
    contrast: ContrastByOccurrence,
    diagnostics: Vec<CapabilityDiagnostic>,
}

/// How far a switched mode reaches into the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    Nothing,
    /// Boxes and transforms stay as they are.
    Paint,
    Layout,
}

#[cfg(test)]
thread_local! {
    /// Bindings resolved and layouts computed for other modes.
    static WORK: std::cell::Cell<[usize; 2]> = const { std::cell::Cell::new([0; 2]) };
}

#[cfg(test)]
fn note_work(at: usize) {
    WORK.with(|work| {
        let mut counts = work.get();
        counts[at] += 1;
        work.set(counts);
    });
}

impl DesignEngine {
    /// The lint of `check`: the default modes first, with the limits of the manifest.
    pub(super) fn lint_for_check(
        &self,
        linked: &LinkedProject,
        limits: &DesignLimits,
    ) -> DesignResult<LintReport> {
        let manifest = &linked.graph.manifest.manifest;
        let config = LintConfig {
            min_duplicate_nodes: manifest.rules.min_duplicate_nodes,
            max_overlap_checks: limits.max_overlap_checks,
            max_overlap_reports: limits.max_overlap_reports,
            ..LintConfig::default()
        }
        .with_manifest(manifest)?;
        let mut view =
            self.resolve_linked_view_with_limits(&linked.document, None, None, limits)?;
        let request = LintRequest {
            linked,
            overlay: None,
            viewport: None,
            config: &config,
            scope: None,
            limits,
        };
        self.lint_in_every_mode(&request, &mut view)
    }

    /// Lints `view`, which shows the linked file with the overlay and the viewport of `request`.
    ///
    /// The view holds the values of other modes in between and is as before afterwards.
    pub(super) fn lint_in_every_mode(
        &self,
        request: &LintRequest<'_>,
        view: &mut ResolvedView,
    ) -> DesignResult<LintReport> {
        let LintRequest {
            linked,
            config,
            scope,
            ..
        } = *request;
        let (doc, index) = (&linked.document, Some(&linked.source_index));
        let mut found = collect_findings(doc, view, index, config, scope);
        if config.is_rule_enabled(RULE_WCAG_CONTRAST) {
            let other = self.contrast_in_other_modes(request, view, &found.contrast)?;
            found.issues.extend(other);
        }
        Ok(found.into_report(doc, view, index))
    }

    fn contrast_in_other_modes(
        &self,
        request: &LintRequest<'_>,
        view: &mut ResolvedView,
        base: &ContrastByOccurrence,
    ) -> DesignResult<Vec<LintIssue>> {
        let doc = &request.linked.document;
        let pinned = request.overlay.map(|overlay| &overlay.active_modes);
        let is_free = |key: &str| pinned.is_none_or(|modes| !modes.contains_key(key));
        let has_choice = |(key, col): &(&String, &VariableCollection)| {
            is_free(key) && collection_mode_ids(col).len() > 1
        };
        let mut found = Vec::new();
        if !doc.collections.iter().any(|own| has_choice(&own)) {
            return Ok(found);
        }
        let known = scoped_diagnostics(&view.diagnostics, request.scope);
        let reachable = reachable_collections(doc, request.overlay)?;
        // One collection moves at a time, so k collections of m modes cost k*(m-1) passes, not the m^k of a matrix.
        for (key, col) in doc.collections.iter().filter(has_choice) {
            if !reachable.contains(key) {
                continue;
            }
            for mode in collection_mode_ids(col) {
                if view.active_modes.get(key) == Some(&mode) {
                    continue;
                }
                let label = mode_label(doc, key, col, &mode);
                let mut overlay = request.overlay.cloned().unwrap_or_default();
                overlay.active_modes.insert(key.clone(), mode);
                match self.contrast_in_mode(request, view, &overlay) {
                    Ok(judged) => {
                        for (occ, issues) in judged.contrast {
                            // Copies of a text have equal issues, so only the same copy can repeat one.
                            let before = base.get(&occ).map_or(&[][..], Vec::as_slice);
                            let new = issues.into_iter().filter(|own| !before.contains(own));
                            found.extend(new.map(|mut issue| {
                                issue.message.push_str(&label);
                                issue
                            }));
                        }
                        let new = new_diagnostics(&judged.diagnostics, &known, request.scope);
                        found.extend(new.into_iter().map(|(code, why)| {
                            let message =
                                format!("contrast judged with a fallback: {code}: {why}{label}");
                            let severity = LintSeverity::Warning;
                            make_issue(RULE_WCAG_CONTRAST, severity, None, doc, None, message, None)
                        }));
                    }
                    // The design is wrong in this mode only, which must not hide what the others show.
                    Err(DesignError::Validation(why) | DesignError::Layout(why)) => {
                        found.push(make_issue(
                            RULE_WCAG_CONTRAST,
                            LintSeverity::Error,
                            None,
                            doc,
                            None,
                            format!("contrast not checked, because the mode does not resolve: {why}{label}"),
                            None,
                        ));
                    }
                    Err(other) => return Err(other),
                }
            }
        }
        Ok(found)
    }

    /// What `view` shows under `overlay`.
    fn contrast_in_mode(
        &self,
        request: &LintRequest<'_>,
        view: &mut ResolvedView,
        overlay: &ThemeOverlay,
    ) -> DesignResult<Judged> {
        let doc = &request.linked.document;
        let judge = |view: &ResolvedView| {
            contrast_issues(doc, view, Some(&request.linked.source_index), request.scope)
        };
        #[cfg(test)]
        note_work(0);
        let (tokens, bindings, diagnostics) =
            resolve_view_bindings_with_diagnostics(doc, &view.instances, Some(overlay))?;
        match reach(doc, view, &tokens, &bindings)? {
            Reach::Nothing => Ok(Judged {
                contrast: ContrastByOccurrence::new(),
                diagnostics,
            }),
            Reach::Paint => Ok(Judged {
                contrast: with_mode_values(view, tokens, bindings, judge),
                diagnostics,
            }),
            Reach::Layout => {
                #[cfg(test)]
                note_work(1);
                let (viewport, limits) = (request.viewport, request.limits);
                let own =
                    self.resolve_linked_view_with_limits(doc, Some(overlay), viewport, limits)?;
                Ok(Judged {
                    contrast: judge(&own),
                    diagnostics: own.diagnostics,
                })
            }
        }
    }
}

/// Runs `judge` while `view` holds the values of another mode, then puts its own back.
fn with_mode_values<T>(
    view: &mut ResolvedView,
    mut tokens: ResolvedTokens,
    mut bindings: ResolvedBindings,
    judge: impl FnOnce(&ResolvedView) -> T,
) -> T {
    let mut modes = tokens.active_modes.clone();
    let mut swap = |view: &mut ResolvedView| {
        std::mem::swap(&mut view.active_modes, &mut modes);
        std::mem::swap(&mut view.tokens, &mut tokens);
        std::mem::swap(&mut view.bindings, &mut bindings);
    };
    swap(view);
    let judged = judge(view);
    swap(view);
    judged
}

/// Code and message, which stay the same wherever a diagnostic repeats.
fn what_it_says(diagnostic: &CapabilityDiagnostic) -> (String, String) {
    (diagnostic.code.clone(), diagnostic.message.clone())
}

/// Diagnostics of `scope`, without ignored-input ones that have lint rules of their own.
fn scoped_diagnostics(
    diagnostics: &[CapabilityDiagnostic],
    scope: Option<&LintScope>,
) -> BTreeSet<(String, String)> {
    diagnostics
        .iter()
        .filter(|own| {
            scope.is_none_or(|scope| {
                own.node_id
                    .as_deref()
                    .is_some_and(|id| scope.covers(&OccurrenceId::new(id), id))
            })
        })
        .filter(|own| IgnoredKind::from_code(&own.code).is_none())
        .map(what_it_says)
        .collect()
}

/// What `diagnostics` say about `scope` that the base view does not, once each.
fn new_diagnostics(
    diagnostics: &[CapabilityDiagnostic],
    known: &BTreeSet<(String, String)>,
    scope: Option<&LintScope>,
) -> BTreeSet<(String, String)> {
    scoped_diagnostics(diagnostics, scope)
        .into_iter()
        .filter(|own| !known.contains(own))
        .collect()
}

/// ` [mode Theme=dark]`, with names that `--mode` takes.
fn mode_label(doc: &AkDesignDocument, key: &str, col: &VariableCollection, mode: &str) -> String {
    let is_unique = find_collection(doc, &col.name).is_some_and(|(found, _)| found == key);
    let collection = if is_unique { &col.name } else { key };
    let named = col.modes.iter().find(|own| own.id == mode);
    let name = named
        .map(|own| own.name.as_str())
        .filter(|name| !name.is_empty());
    format!(" [mode {collection}={}]", name.unwrap_or(mode))
}

/// The collections behind the tokens of all nodes, styles and pages, through the aliases of every mode.
fn reachable_collections(
    doc: &AkDesignDocument,
    overlay: Option<&ThemeOverlay>,
) -> DesignResult<BTreeSet<String>> {
    let mut refs = Vec::new();
    for node in doc.nodes.values() {
        collect_node_token_refs(node, &mut refs);
    }
    for style in doc.styles.values() {
        collect_style_token_refs(style, &mut refs);
    }
    for page in &doc.pages {
        collect_page_token_ref(page, &mut refs);
    }
    let overrides = overlay
        .map(|overlay| build_override_map(doc, overlay))
        .transpose()?
        .unwrap_or_default();
    // A reference to nothing reaches no collection; resolving the base view has already judged it.
    let mut open: Vec<(String, String)> = refs
        .iter()
        .filter_map(|(_, token)| parse_token_ref_target(doc, token).ok())
        .collect();
    let mut seen = BTreeSet::new();
    while let Some(variable) = open.pop() {
        if !seen.insert(variable.clone()) {
            continue;
        }
        let (collection, name) = &variable;
        let col = doc.collections.get(collection);
        let values = col
            .and_then(|col| col.variables.get(name))
            .into_iter()
            .flat_map(|own| own.values_by_mode.values());
        for value in values.chain(overrides.get(&variable)) {
            if let VariableValue::Alias { collection, name } = value {
                open.extend(resolve_alias_target(doc, collection, name));
            }
        }
    }
    Ok(seen.into_iter().map(|(collection, _)| collection).collect())
}

/// What differs between `view` and the values of another mode.
fn reach(
    doc: &AkDesignDocument,
    view: &ResolvedView,
    tokens: &ResolvedTokens,
    bindings: &ResolvedBindings,
) -> DesignResult<Reach> {
    let base = &view.bindings;
    if base.authored_sizes != bindings.authored_sizes {
        return Ok(Reach::Layout);
    }
    let occurrences: BTreeSet<&OccurrenceId> = base
        .node_values
        .keys()
        .chain(bindings.node_values.keys())
        .collect();
    let mut found = Reach::Nothing;
    for occ in occurrences {
        let [own, other] = [base, bindings].map(|from| from.node_values.get(occ));
        if own == other {
            continue;
        }
        let (Some(own), Some(other)) = (own, other) else {
            return Ok(Reach::Layout);
        };
        let is_painted = own.len() == other.len()
            && own.iter().all(|(key, value)| {
                let other = other.get(key);
                other == Some(value) || other.is_some_and(|other| only_paints(key, value, other))
            });
        if !is_painted {
            return Ok(Reach::Layout);
        }
        found = Reach::Paint;
    }
    // Styles take nothing but colours from tokens.
    if base.resolved_styles != bindings.resolved_styles {
        found = Reach::Paint;
    }
    for page in &doc.pages {
        if page_background(doc, &view.tokens, page)? != page_background(doc, tokens, page)? {
            found = Reach::Paint;
        }
    }
    Ok(found)
}

/// Whether a field with these two values looks different but takes the same place.
fn only_paints(key: &str, own: &VariableValue, other: &VariableValue) -> bool {
    match (own, other) {
        (VariableValue::Color(_), VariableValue::Color(_)) => true,
        (VariableValue::Float(a), VariableValue::Float(b)) => {
            let is_paint = |field: &BindingField| match field {
                // Crossing `0.0` toggles whether a Boolean operand contributes to layout extent.
                BindingField::Opacity => (*a > 0.0) == (*b > 0.0),
                BindingField::CornerRadiusTopLeft
                | BindingField::CornerRadiusTopRight
                | BindingField::CornerRadiusBottomRight
                | BindingField::CornerRadiusBottomLeft => true,
                _ => false,
            };
            match binding_key(key) {
                Some(BindingKeyTarget::Field(field)) => is_paint(&field),
                Some(
                    BindingKeyTarget::AxisShorthand(fields)
                    | BindingKeyTarget::AllShorthand(fields),
                ) => fields.iter().all(is_paint),
                None => false,
            }
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "lint_modes_tests.rs"]
mod tests;
