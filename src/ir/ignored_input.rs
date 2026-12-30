//! What a document states and the renderer ignores: one diagnostic per authored mistake, one per kind for imported content.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    AkDesignDocument, CapabilityDiagnostic, LintSeverity, NodeRecord, is_file_reference,
    was_imported,
};

const MAX_SAMPLES: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum IgnoredKind {
    OverrideTargetNotFound,
    OverrideTargetNotShown,
    OverridePropertyMissing,
    OverridesNotChecked,
    UnknownBindField,
    TokenTypeMismatch,
    GradientInterpolationNotDrawn,
    GlassNotDrawn,
    GlassNotChecked,
    BooleanNotScaled,
}

impl IgnoredKind {
    const ALL: [Self; 10] = [
        Self::OverrideTargetNotFound,
        Self::OverrideTargetNotShown,
        Self::OverridePropertyMissing,
        Self::OverridesNotChecked,
        Self::UnknownBindField,
        Self::TokenTypeMismatch,
        Self::GradientInterpolationNotDrawn,
        Self::GlassNotDrawn,
        Self::GlassNotChecked,
        Self::BooleanNotScaled,
    ];

    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::OverrideTargetNotFound => "OverrideTargetNotFound",
            Self::OverrideTargetNotShown => "OverrideTargetNotShown",
            Self::OverridePropertyMissing => "OverridePropertyMissing",
            Self::OverridesNotChecked => "OverridesNotChecked",
            Self::UnknownBindField => "UnknownBindField",
            Self::TokenTypeMismatch => "TokenTypeMismatch",
            Self::GradientInterpolationNotDrawn => "GradientInterpolationNotDrawn",
            Self::GlassNotDrawn => "GlassNotDrawn",
            Self::GlassNotChecked => "GlassNotChecked",
            Self::BooleanNotScaled => "BooleanNotScaled",
        }
    }

    pub(crate) fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.code() == code)
    }

    /// Severity in `check`; only a mistake on an authored layer, which names its node, is an error.
    pub(crate) fn severity(self, node_id: Option<&str>) -> LintSeverity {
        match self {
            Self::OverrideTargetNotFound
            | Self::OverridePropertyMissing
            | Self::UnknownBindField
            | Self::TokenTypeMismatch
                if node_id.is_some() =>
            {
                LintSeverity::Error
            }
            _ => LintSeverity::Warning,
        }
    }

    fn imported_message(self, count: usize, samples: &str) -> String {
        let what = match self {
            Self::OverrideTargetNotFound => {
                "instance override(s) aim at a layer or property that their component does not have and are ignored"
            }
            Self::OverrideTargetNotShown => {
                "instance override(s) aim at a layer that their instance does not show and have no effect"
            }
            Self::OverridePropertyMissing => {
                "instance override(s) set a property that no layer of their component uses and are ignored"
            }
            Self::OverridesNotChecked => "instance(s) have overrides that could not be checked",
            Self::UnknownBindField => {
                "variable binding(s) name a field that is not known here and are ignored"
            }
            Self::TokenTypeMismatch => {
                "variable binding(s) have a variable of another type than their field and are ignored"
            }
            Self::GradientInterpolationNotDrawn => {
                "gradient(s) keep their colour interpolation for the .fig file, but are drawn without it"
            }
            Self::BooleanNotScaled => {
                "boolean(s) keep their size while the layer around them is resized"
            }
            Self::GlassNotChecked => "layer(s) could not be checked for glass that is not drawn",
            Self::GlassNotDrawn => {
                "glass effect(s) on a text or an icon are kept for the .fig file, but not drawn"
            }
        };
        format!("{count} imported {what}, e.g. in {samples}")
    }
}

/// For an override that sets the unknown property `key`; the export and the view word it alike, so it is shown once.
pub(crate) fn override_property_missing(
    node: &NodeRecord,
    path: &str,
    key: &str,
) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: IgnoredKind::OverridePropertyMissing.code().to_owned(),
        node_id: Some(node.id.as_str().to_owned()),
        message: format!(
            "override `{path}` has no effect: the component there has no property `{key}`"
        ),
    }
}

#[derive(Default)]
struct Tally<'a> {
    count: usize,
    samples: BTreeSet<&'a str>,
}

/// Collects the findings of one document; imported content is recognised by its provenance.
pub(crate) struct IgnoredInput<'a> {
    doc: &'a AkDesignDocument,
    authored: Vec<CapabilityDiagnostic>,
    imported: BTreeMap<IgnoredKind, Tally<'a>>,
}

impl<'a> IgnoredInput<'a> {
    pub(crate) fn new(doc: &'a AkDesignDocument) -> Self {
        Self {
            doc,
            authored: Vec::new(),
            imported: BTreeMap::new(),
        }
    }

    /// Whether `doc` was compiled from `.akd`, so that the compile has reported everything already.
    pub(crate) fn is_reported_by_compile(doc: &AkDesignDocument) -> bool {
        let store = doc.preserved.as_deref().map(|own| &own.wire_store);
        store
            .and_then(|store| store.render_only.as_ref())
            .is_some_and(|message| message.is_compiled_from_akdesign())
    }

    pub(crate) fn is_imported(&self, node: &NodeRecord) -> bool {
        node.wire_guid.is_some()
            || is_file_reference(node.id.as_str())
            || was_imported(self.doc.preserved.as_deref(), &node.id)
    }

    /// A property called by name was written by hand, also on an imported instance, whose own overrides use ids.
    pub(crate) fn on_missing_property(
        &mut self,
        node: &'a NodeRecord,
        path: &str,
        key: &str,
        is_declared: bool,
    ) {
        if is_file_reference(key) && self.is_imported(node) {
            self.count_imported(IgnoredKind::OverridePropertyMissing, node.id.as_str());
        } else {
            let mut found = override_property_missing(node, path, key);
            if is_declared {
                found.message = format!(
                    "override `{path}` has no effect: no layer there takes this kind of change from the property `{key}` through a `prop-ref`"
                );
            }
            self.authored.push(found);
        }
    }

    /// `message` is only built for an authored `node`.
    pub(crate) fn on_node(
        &mut self,
        kind: IgnoredKind,
        node: &'a NodeRecord,
        message: impl FnOnce() -> String,
    ) {
        if self.is_imported(node) {
            self.count_imported(kind, node.id.as_str());
            return;
        }
        self.authored.push(CapabilityDiagnostic {
            code: kind.code().to_owned(),
            node_id: Some(node.id.as_str().to_owned()),
            message: message(),
        });
    }

    /// For a shared style, which has no node to name.
    pub(crate) fn on_style(
        &mut self,
        kind: IgnoredKind,
        style: &'a str,
        message: impl FnOnce() -> String,
    ) {
        if self.doc.preserved.is_some() || is_file_reference(style) {
            self.count_imported(kind, style);
            return;
        }
        self.authored.push(CapabilityDiagnostic {
            code: kind.code().to_owned(),
            node_id: None,
            message: message(),
        });
    }

    fn count_imported(&mut self, kind: IgnoredKind, sample: &'a str) {
        let tally = self.imported.entry(kind).or_default();
        tally.count += 1;
        if tally.samples.len() < MAX_SAMPLES {
            tally.samples.insert(sample);
        }
    }

    pub(crate) fn into_diagnostics(self) -> Vec<CapabilityDiagnostic> {
        let mut found = self.authored;
        found.extend(self.imported.into_iter().map(|(kind, tally)| {
            let samples: Vec<&str> = tally.samples.into_iter().collect();
            CapabilityDiagnostic {
                code: kind.code().to_owned(),
                node_id: None,
                message: kind.imported_message(tally.count, &samples.join(", ")),
            }
        }));
        found
    }
}
