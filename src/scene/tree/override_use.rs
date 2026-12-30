//! Which overrides of an instance reach something, noted while the scene is expanded.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::rc::Rc;

use crate::ir::{
    AkDesignDocument, IgnoredInput, IgnoredKind, NodeId, NodeKind, NodeRecord, OverrideValue,
    is_file_reference,
};
use crate::limits::DesignLimits;
use crate::text_icons::close_names;

use super::expand::override_uses_alone;
use super::query::{ScopedOverride, empty_slot_override_name, slot_anchor_override_info};

const MAX_SUGGESTIONS: usize = 3;
const PROP_PREFIX: &str = "@prop:";

/// The place of one override among those of the instance that states it.
#[derive(Clone)]
pub(super) struct OverrideOrigin {
    pub(super) used: Rc<[Cell<bool>]>,
    pub(super) index: usize,
}

impl OverrideOrigin {
    pub(super) fn mark_used(&self) {
        if let Some(used) = self.used.get(self.index) {
            used.set(true);
        }
    }
}

struct InstanceUse<'a> {
    node: &'a NodeRecord,
    used: Rc<[Cell<bool>]>,
    /// Whether it was expanded without overrides from outside, which can take away what its own ones aim at.
    is_seen_alone: bool,
}

/// The overrides met in one view. Without `is_tracking` nothing is noted.
#[derive(Default)]
pub(crate) struct OverrideUses<'a> {
    is_tracking: bool,
    by_instance: BTreeMap<&'a NodeId, InstanceUse<'a>>,
}

impl<'a> OverrideUses<'a> {
    pub(crate) fn of(doc: &'a AkDesignDocument) -> Self {
        Self {
            is_tracking: !IgnoredInput::is_reported_by_compile(doc),
            by_instance: BTreeMap::new(),
        }
    }

    /// The origins of the overrides of `inst`, or `None` if they are not tracked.
    pub(super) fn open(&mut self, inst: &'a NodeRecord) -> Option<Rc<[Cell<bool>]>> {
        if !self.is_tracking || inst.instance_overrides.is_empty() {
            return None;
        }
        let entry = self.by_instance.entry(&inst.id).or_insert_with(|| {
            // Slots are filled through overrides of their own that name no layer.
            let own = inst.instance_overrides.iter().map(|ov| {
                Cell::new(
                    ov.target_path.is_empty()
                        || empty_slot_override_name(&ov.target_path, &ov.value).is_some()
                        || slot_anchor_override_info(&ov.target_path, &ov.value).is_some(),
                )
            });
            InstanceUse {
                node: inst,
                used: own.collect(),
                is_seen_alone: false,
            }
        });
        Some(Rc::clone(&entry.used))
    }

    pub(super) fn set_seen_alone(&mut self, inst: &NodeRecord) {
        if let Some(entry) = self.by_instance.get_mut(&inst.id) {
            entry.is_seen_alone = true;
        }
    }

    fn merge(&mut self, other: Self) {
        for (id, own) in other.by_instance {
            match self.by_instance.entry(id) {
                Entry::Vacant(slot) => {
                    slot.insert(own);
                }
                Entry::Occupied(mut slot) => {
                    let known = slot.get_mut();
                    known.is_seen_alone |= own.is_seen_alone;
                    for (known, used) in known.used.iter().zip(&*own.used) {
                        known.set(known.get() || used.get());
                    }
                }
            }
        }
    }

    /// Reports the overrides that reach nothing; `is_whole_view` also covers instances that no page shows.
    pub(crate) fn report(
        mut self,
        doc: &'a AkDesignDocument,
        limits: &DesignLimits,
        is_whole_view: bool,
        out: &mut IgnoredInput<'a>,
    ) {
        if !self.is_tracking {
            return;
        }
        for inst in self.unsettled(doc, is_whole_view, out) {
            let is_settled = |uses: &Self| {
                let entry = uses.by_instance.get(&inst.id);
                entry.is_some_and(|entry| entry.is_seen_alone)
            };
            if is_settled(&self) {
                continue;
            }
            match override_uses_alone(doc, inst, limits) {
                Ok(uses) => self.merge(uses),
                Err(error) => out.on_node(IgnoredKind::OverridesNotChecked, inst, || {
                    format!("the overrides of this instance could not be checked: {error}")
                }),
            }
        }
        for entry in self.by_instance.values().filter(|e| e.is_seen_alone) {
            for (ov, used) in entry.node.instance_overrides.iter().zip(&*entry.used) {
                if used.get() {
                    continue;
                }
                if let Some(key) = last_part(&ov.target_path).strip_prefix(PROP_PREFIX) {
                    let owner = holder_of_last(doc, entry.node, &ov.target_path);
                    let is_declared = owner.is_some_and(|own| declares_below(doc, own, key));
                    out.on_missing_property(entry.node, &ov.target_path, key, is_declared);
                    continue;
                }
                let is_shown_elsewhere = names_layer_of_component(doc, entry.node, &ov.target_path);
                let kind = if is_shown_elsewhere {
                    IgnoredKind::OverrideTargetNotShown
                } else {
                    IgnoredKind::OverrideTargetNotFound
                };
                let message = || message(doc, entry.node, &ov.target_path, &ov.value, kind);
                out.on_node(kind, entry.node, message);
            }
        }
    }

    /// Authored instances of which this view alone cannot tell whether their overrides reach something.
    fn unsettled(
        &self,
        doc: &'a AkDesignDocument,
        is_whole_view: bool,
        out: &IgnoredInput<'_>,
    ) -> Vec<&'a NodeRecord> {
        let has_doubt = |inst: &NodeRecord| match self.by_instance.get(&inst.id) {
            Some(entry) => !entry.is_seen_alone && entry.used.iter().any(|used| !used.get()),
            None => is_whole_view,
        };
        let is_candidate = |inst: &&NodeRecord| {
            inst.kind == NodeKind::Instance
                && !inst.instance_overrides.is_empty()
                && has_doubt(inst)
                && !out.is_imported(inst)
        };
        if is_whole_view {
            doc.nodes.values().filter(is_candidate).collect()
        } else {
            let met = self.by_instance.values().map(|entry| entry.node);
            met.filter(is_candidate).collect()
        }
    }
}

/// Adds to each override that calls a property of `components` by name one that calls it by the id after the `#`.
///
/// Layers may refer to the property either way.
pub(super) fn with_property_ids(
    overrides: Vec<ScopedOverride>,
    components: &[&NodeRecord],
) -> Vec<ScopedOverride> {
    let id_of = |ov: &ScopedOverride| {
        let name = ov.target_path.strip_prefix(PROP_PREFIX)?;
        let mut owners = components.iter().map(|comp| &comp.component_props);
        if is_file_reference(name) || owners.clone().any(|own| own.contains_key(name)) {
            return None;
        }
        owners.find_map(|own| {
            let mut keys = own.keys().filter_map(|key| key.rsplit_once('#'));
            keys.find_map(|(own, id)| (own == name && is_file_reference(id)).then_some(id))
        })
    };
    let mut out = Vec::with_capacity(overrides.len());
    for ov in overrides {
        let by_id = id_of(&ov).map(|id| ov.moved_to(&format!("{PROP_PREFIX}{id}")));
        out.push(ov);
        out.extend(by_id);
    }
    out
}

fn component_of<'a>(doc: &'a AkDesignDocument, inst: &NodeRecord) -> Option<&'a NodeRecord> {
    let shown = doc.nodes.get(inst.component_id.as_ref()?)?;
    let set = shown.parent.as_ref().and_then(|id| doc.nodes.get(id));
    Some(
        set.filter(|set| set.kind == NodeKind::ComponentSet)
            .unwrap_or(shown),
    )
}

fn is_below(doc: &AkDesignDocument, node: &NodeRecord, root: &NodeId) -> bool {
    // The tree is validated, so the walk ends.
    std::iter::successors(node.parent.as_ref(), |id| {
        doc.nodes.get(*id)?.parent.as_ref()
    })
    .any(|id| id == root)
}

/// The layer or component under which the last part of `path` is looked up, if the parts before it exist.
fn holder_of_last<'a>(
    doc: &'a AkDesignDocument,
    inst: &NodeRecord,
    path: &str,
) -> Option<&'a NodeRecord> {
    let mut holder = component_of(doc, inst)?;
    let mut parts = path.split('/');
    parts.next_back();
    for part in parts {
        let layer = doc.nodes.get(&NodeId::new(part))?;
        if !is_below(doc, layer, &holder.id) {
            return None;
        }
        holder = if layer.kind == NodeKind::Instance {
            component_of(doc, layer)?
        } else {
            layer
        };
    }
    Some(holder)
}

/// Whether `owner` or one of its variants declares the property `key`, called by its name or its id.
fn declares_below(doc: &AkDesignDocument, owner: &NodeRecord, key: &str) -> bool {
    let variants = owner.children.iter().filter_map(|id| doc.nodes.get(id));
    let mut names = std::iter::once(owner)
        .chain(variants)
        .flat_map(|own| own.component_props.keys());
    names.any(|own| {
        own == key
            || own
                .rsplit_once('#')
                .is_some_and(|(a, b)| a == key || b == key)
    })
}

fn last_part(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, last)| last)
}

/// Whether `path` leads to a layer that the component has, though this instance shows another variant or slot content.
fn names_layer_of_component(doc: &AkDesignDocument, inst: &NodeRecord, path: &str) -> bool {
    let layer = doc.nodes.get(&NodeId::new(last_part(path)));
    layer
        .zip(holder_of_last(doc, inst, path))
        .is_some_and(|(layer, holder)| {
            layer.kind != NodeKind::Component && is_below(doc, layer, &holder.id)
        })
}

fn close_layers<'a>(doc: &'a AkDesignDocument, inst: &NodeRecord, path: &str) -> Vec<&'a str> {
    let Some(holder) = holder_of_last(doc, inst, path) else {
        return Vec::new();
    };
    let wanted = last_part(path);
    let mut ids = Vec::new();
    let mut stack: Vec<&NodeId> = holder.children.iter().collect();
    while let Some(layer) = stack.pop().and_then(|id| doc.nodes.get(id)) {
        if layer.name == wanted {
            return vec![layer.id.as_str()];
        }
        ids.push(layer.id.as_str());
        stack.extend(&layer.children);
    }
    close_names(wanted, ids, MAX_SUGGESTIONS)
}

fn message(
    doc: &AkDesignDocument,
    inst: &NodeRecord,
    path: &str,
    value: &OverrideValue,
    kind: IgnoredKind,
) -> String {
    let component = component_of(doc, inst);
    let owner = component.map_or_else(
        || "its component".to_owned(),
        |comp| format!("component `{}` (`{}`)", comp.name, comp.id),
    );
    if kind == IgnoredKind::OverrideTargetNotShown {
        return format!(
            "override target `{path}` is a layer of {owner} that this instance does not show, because of its variant or a filled slot; the override has no effect"
        );
    }
    let names_root = |node: &NodeRecord| node.id.as_str() == path;
    let shown = inst.component_id.as_ref().and_then(|id| doc.nodes.get(id));
    if component.is_some_and(names_root) || shown.is_some_and(names_root) {
        return format!(
            "override target `{path}` is {owner} itself, where only `fill` has an effect; the override is ignored"
        );
    }
    let what = match value {
        OverrideValue::Property(_) => "property or layer",
        _ => "layer",
    };
    let close = close_layers(doc, inst, path);
    let hint = if close.is_empty() {
        String::new()
    } else {
        format!("; did you mean `{}`?", close.join("`, `"))
    };
    format!("override target `{path}` matches no {what} of {owner}; the override is ignored{hint}")
}
