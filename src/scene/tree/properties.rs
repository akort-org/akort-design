//! How an override calls a component property, and where that property is declared.

use crate::ir::{AkDesignDocument, NodeRecord, is_file_reference};

use super::query::ScopedOverride;

const PREFIX: &str = "@prop:";

/// The property that `target` calls on the instance itself. Its name may hold a `/`.
pub(crate) fn own_property(target: &str) -> Option<&str> {
    target.strip_prefix(PREFIX).filter(|key| !key.is_empty())
}

/// The path to the instance, empty for the one that states the override, and the property that `target` calls there.
pub(crate) fn split_property_target(target: &str) -> Option<(&str, &str)> {
    if target.starts_with(PREFIX) {
        return own_property(target).map(|key| ("", key));
    }
    let (path, _) = target.split_once("/@prop:")?;
    own_property(&target[path.len() + 1..]).map(|key| (path, key))
}

/// Where a property of `component` can be declared: on itself or on a layer around it, such as its component set.
fn owners<'a>(
    doc: &'a AkDesignDocument,
    component: &'a NodeRecord,
) -> impl Iterator<Item = &'a NodeRecord> {
    // The tree is validated, so the walk ends.
    std::iter::successors(Some(component), |own| doc.nodes.get(own.parent.as_ref()?))
}

/// The name under which `component` itself, the set around it or else `shown`, one of its variants, declares `key`.
///
/// `key` is that name, the part before its `#`, or the id after it.
pub(super) fn declared_property<'a>(
    doc: &'a AkDesignDocument,
    component: &'a NodeRecord,
    shown: impl IntoIterator<Item = &'a NodeRecord>,
    key: &str,
) -> Option<&'a str> {
    let is_called = |own: &str| {
        let parts = own.rsplit_once('#').filter(|(_, id)| is_file_reference(id));
        parts.is_some_and(|(name, id)| name == key || id == key)
    };
    owners(doc, component).chain(shown).find_map(|own| {
        let exact = own.component_props.get_key_value(key).map(|(own, _)| own);
        let mut names = own.component_props.keys();
        exact
            .or_else(|| names.find(|own| is_called(own)))
            .map(String::as_str)
    })
}

/// Adds to each override that calls a property by its name one that calls it by its id, as layers may refer to either.
pub(super) fn with_property_ids(
    doc: &AkDesignDocument,
    overrides: Vec<ScopedOverride>,
    component: &NodeRecord,
    shown: &NodeRecord,
) -> Vec<ScopedOverride> {
    let mut out = Vec::with_capacity(overrides.len());
    for ov in overrides {
        let name = own_property(&ov.target_path).filter(|name| !is_file_reference(name));
        let by_id = name.and_then(|name| {
            let declared = declared_property(doc, component, [shown], name)?;
            let id = declared.strip_prefix(name)?.strip_prefix('#')?;
            Some(ov.moved_to(&format!("{PREFIX}{id}")))
        });
        out.push(ov);
        out.extend(by_id);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::split_property_target;

    #[test]
    fn a_property_name_may_hold_a_slash() {
        for (target, expected) in [
            ("@prop:label", Some(("", "label"))),
            ("@prop:label/primary", Some(("", "label/primary"))),
            ("a/b/@prop:label/primary", Some(("a/b", "label/primary"))),
            ("a/@prop:1:5", Some(("a", "1:5"))),
            ("@prop:", None),
            ("a/@prop:", None),
            ("a/b", None),
        ] {
            assert_eq!(split_property_target(target), expected, "{target}");
        }
    }
}
