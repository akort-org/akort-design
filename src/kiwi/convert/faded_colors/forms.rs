//! The variables that an export makes for colours with an alpha.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, DiagnosticList, ThemeOverlay, TokenAlpha, VariableDef,
    VariableValue,
};
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::variables::resolve::{MAX_ALIAS_HOPS, resolve_token_ref};

use super::loops::Loops;
use super::names::{FlatNames, name_of};
use super::{
    Faded, VarKey, alias, alias_parts, form_def, is_color, stored_forms, token_of, value_lost,
    variable,
};

/// Steps through a loop that are followed for one colour, and for all of a document.
const MAX_TURNS: usize = 256;
const MAX_ALL_TURNS: usize = 4096;

/// A way through a loop: a collection has one mode at a time, so few of the ways that the aliases show are real.
#[derive(Default)]
struct Way {
    variables: Vec<VarKey>,
    modes: BTreeMap<String, String>,
    turns: usize,
}

/// The variables that an export needs for colours with an alpha, each made once.
pub(super) struct FadedForms<'d> {
    doc: &'d AkDesignDocument,
    loops: Loops,
    by_source: BTreeMap<Faded, VarKey>,
    names: FlatNames,
    made: BTreeSet<Faded>,
    /// Steps through loops so far.
    turns: usize,
    /// Those of `made` that something in the file uses in any mode.
    asked: BTreeSet<Faded>,
    open: Vec<Faded>,
    budget: &'d RequestMemoryBudget,
    reservation: MemoryReservation,
}

impl<'d> FadedForms<'d> {
    /// `plain` are the variables of `doc` that may stand for a colour with an alpha.
    pub(super) fn new(
        doc: &'d AkDesignDocument,
        loops: Loops,
        plain: &BTreeSet<VarKey>,
        budget: &'d RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let stored = stored_forms(doc, plain).into_iter();
        Ok(Self {
            doc,
            loops,
            by_source: stored.map(|(form, source)| (source, form)).collect(),
            names: FlatNames::of(doc),
            made: BTreeSet::new(),
            turns: 0,
            asked: BTreeSet::new(),
            open: Vec::new(),
            budget,
            reservation: budget.try_reserve(0)?,
        })
    }

    fn form(&mut self, source: &Faded) -> DesignResult<VarKey> {
        if let Some(form) = self.by_source.get(source) {
            return Ok(form.clone());
        }
        let ((collection, name), alpha) = source;
        let first = name_of(name, *alpha);
        let modes = variable(self.doc, &source.0).map_or(0, |def| def.values_by_mode.len());
        let bytes = size_of::<(VarKey, VariableDef)>()
            + 4 * first.len()
            + modes * size_of::<(String, VariableValue)>();
        reserve_additional(self.budget, &mut self.reservation, bytes)?;
        let form = self.names.take(collection, &first);
        self.by_source.insert(source.clone(), form.clone());
        self.made.insert(source.clone());
        Ok(form)
    }

    /// The variable for a colour that is used in any mode.
    pub(super) fn of(&mut self, source: Faded) -> DesignResult<VarKey> {
        let form = self.form(&source)?;
        if self.made.contains(&source) && self.asked.insert(source.clone()) {
            self.open.push(source);
        }
        Ok(form)
    }

    /// Makes what the alias of `owner` in `mode` needs, which fades `target`.
    pub(super) fn follow_alias(
        &mut self,
        owner: &VarKey,
        mode: &str,
        target: Faded,
    ) -> DesignResult<()> {
        let mut way = Way::default();
        self.enter(owner, mode, target, &mut way)?;
        self.follow_open()
    }

    pub(super) fn follow_open(&mut self) -> DesignResult<()> {
        while let Some(source) = self.open.pop() {
            self.follow(&source, &mut Way::default())?;
        }
        Ok(())
    }

    /// Makes the variables that those of `source` are aliases of, as far as `way` can lead to them.
    fn follow(&mut self, source: &Faded, way: &mut Way) -> DesignResult<()> {
        let (key, alpha) = source;
        let Some(def) = variable(self.doc, key) else {
            return Ok(());
        };
        for (mode, value) in &def.values_by_mode {
            let is_other = |own: &String| own != mode && def.values_by_mode.contains_key(own);
            if way.modes.get(&key.0).is_some_and(is_other) {
                continue;
            }
            // `values` reports an alias without a target.
            if let Ok(Some((target, inner))) = self.color_alias(value) {
                self.enter(key, mode, (target, faded_by(inner, *alpha)), way)?;
            }
        }
        Ok(())
    }

    fn enter(
        &mut self,
        owner: &VarKey,
        mode: &str,
        target: Faded,
        way: &mut Way,
    ) -> DesignResult<()> {
        if !self.loops.are_one(owner, &target.0) {
            return self.of(target).map(drop);
        }
        let is_closed = target.0 == *owner || way.variables.contains(&target.0);
        let is_long = way.variables.len() >= MAX_ALIAS_HOPS || way.turns >= MAX_TURNS;
        if is_closed || is_long || self.turns >= MAX_ALL_TURNS {
            return Ok(());
        }
        self.form(&target)?;
        // One that the document has already keeps its values.
        if !self.made.contains(&target) {
            return Ok(());
        }
        way.turns += 1;
        self.turns += 1;
        way.variables.push(owner.clone());
        // A mode without a value shows the default one, so that value says nothing of the mode.
        let has_all = variable(self.doc, owner).is_some_and(|def| {
            let modes = &self.doc.collections[&owner.0].modes;
            modes
                .iter()
                .all(|mode| def.values_by_mode.contains_key(&mode.id))
        });
        let is_set = has_all && !way.modes.contains_key(&owner.0);
        if is_set {
            way.modes.insert(owner.0.clone(), mode.to_owned());
        }
        self.follow(&target, way)?;
        if is_set {
            way.modes.remove(&owner.0);
        }
        way.variables.pop();
        Ok(())
    }

    /// The colour that `value` is an alias of; `None` for a colour itself.
    fn color_alias(
        &self,
        value: &VariableValue,
    ) -> DesignResult<Option<(VarKey, Option<TokenAlpha>)>> {
        match value {
            VariableValue::Color(_) => Ok(None),
            VariableValue::Alias { collection, name } => {
                let (target, inner) = alias_parts(self.doc, collection, name)?;
                if is_color(self.doc, &target) {
                    return Ok(Some((target, inner)));
                }
                let name = token_of(&target);
                Err(DesignError::Validation(format!("`{name}` is no color")))
            }
            _ => Err(DesignError::Validation("the value is no color".to_owned())),
        }
    }

    /// What stands for an alias of `target` that `owner` has in `mode`; `outer` is the alpha of the variable that is
    /// made from `owner`.
    pub(super) fn alias_value(
        &self,
        owner: &VarKey,
        mode: &str,
        target: &Faded,
        outer: Option<TokenAlpha>,
        diagnostics: &mut DiagnosticList,
    ) -> DesignResult<VariableValue> {
        if let Some(form) = self.by_source.get(target) {
            return Ok(alias(form.clone()));
        }
        // Every turn of a loop would need one more variable, so the file gets the colour itself.
        let overlay = ThemeOverlay {
            active_modes: BTreeMap::from([(owner.0.clone(), mode.to_owned())]),
            ..ThemeOverlay::default()
        };
        let resolved = resolve_token_ref(self.doc, &token_of(owner), Some(&overlay), None)?;
        let VariableValue::Color(color) = resolved else {
            return Err(DesignError::Validation("it is no color".to_owned()));
        };
        let shown = match outer {
            Some(outer) => outer.authored(&token_of(owner)),
            None => format!("${}", token_of(owner)),
        };
        diagnostics.push(CapabilityDiagnostic {
            code: "ColorAlphaLoopNotExported".to_owned(),
            node_id: None,
            message: format!(
                "`{shown}` has a fixed color for the mode `{mode}` of the collection `{}` in the file: its alias leads back to itself, and no longer follows the modes of other collections",
                owner.0
            ),
        });
        Ok(VariableValue::Color(
            outer.map_or(color, |outer| outer.apply(color)),
        ))
    }

    /// The new variables, once every use has been followed.
    pub(super) fn finish(
        self,
        diagnostics: &mut DiagnosticList,
    ) -> DesignResult<Vec<(VarKey, VariableDef)>> {
        let mut made = Vec::new();
        for faded in &self.made {
            let (source, alpha) = faded;
            let Some(def) = variable(self.doc, source) else {
                continue;
            };
            let mut values_by_mode = BTreeMap::new();
            for (mode, value) in &def.values_by_mode {
                let own = match (value, self.color_alias(value)) {
                    (VariableValue::Color(color), _) => {
                        Ok(VariableValue::Color(alpha.apply(*color)))
                    }
                    (_, Ok(Some((target, inner)))) => {
                        let target = (target, faded_by(inner, *alpha));
                        self.alias_value(source, mode, &target, Some(*alpha), diagnostics)
                    }
                    (_, Ok(None)) => continue,
                    (_, Err(error)) => Err(error),
                };
                match own {
                    Ok(value) => {
                        values_by_mode.insert(mode.clone(), value);
                    }
                    Err(error @ DesignError::LimitExceeded { .. }) => return Err(error),
                    Err(error) => diagnostics.push(value_lost(source, mode, &error)),
                }
            }
            let form = self.by_source[faded].clone();
            let def = form_def(&form.1, (&source.1, *alpha), values_by_mode);
            made.push((form, def));
        }
        Ok(made)
    }
}

/// The alpha of a colour that an alias fades by `inner` and its owner by `outer`.
fn faded_by(inner: Option<TokenAlpha>, outer: TokenAlpha) -> TokenAlpha {
    inner.map_or(outer, |inner| inner.multiply(outer))
}
