//! Overrides that call a component property by its name, which a file knows only by the id of its definition.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, DiagnosticList, InstanceOverride, NodeId, NodeKind,
    NodeRecord, OverrideValue as OV, WireGuid,
};
use crate::kiwi::convert::component_props_merge::unwritable_prop_layer;
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::prop_refs::SWAP_FIELD;
use super::{ComponentPropIdMap, NODE_PAIR_ENTRY, parse_wire_guid_str, split_prop, with_map};

const UNKNOWN_NAME: &str = "OverridePropertyMissing";

/// What decides which components an override may reach; empty unless the document calls a property by its name.
#[derive(Debug, Default)]
pub(super) struct PropNames {
    /// Instances by what a path may call them, their id or their source id.
    instances: BTreeMap<String, Vec<NodeId>>,
    /// The components that some override puts into an instance.
    swaps: BTreeMap<NodeId, BTreeSet<NodeId>>,
    variants: BTreeMap<NodeId, Vec<NodeId>>,
    /// Names that a layer refers to without any definition, with every layer around such a one.
    undefined: BTreeMap<String, (WireGuid, BTreeSet<NodeId>)>,
}

fn named(ov: &InstanceOverride) -> Option<(&str, &str)> {
    split_prop(&ov.target_path).filter(|(_, key)| parse_wire_guid_str(key).is_none())
}

impl PropNames {
    pub(super) fn build(
        doc: &AkDesignDocument,
        ids: &ComponentPropIdMap,
        budget: &RequestMemoryBudget,
        res: &mut MemoryReservation,
    ) -> DesignResult<Self> {
        let mut out = Self::default();
        let mut overrides = doc.nodes.values().flat_map(|node| &node.instance_overrides);
        if !overrides.any(|ov| named(ov).is_some()) {
            return Ok(out);
        }
        let mut charge = |len: usize| reserve_additional(budget, res, NODE_PAIR_ENTRY + len);
        let mut swappable: BTreeMap<String, Vec<&NodeId>> = BTreeMap::new();
        for (id, node) in &doc.nodes {
            if node.kind == NodeKind::Instance {
                let source = node.source_id.as_ref().map(|source| source.as_str());
                let source = source.filter(|source| *source != id.as_str());
                for name in source.into_iter().chain([id.as_str()]) {
                    charge(name.len() + id.0.len())?;
                    let same = out.instances.entry(name.to_owned()).or_default();
                    same.push(id.clone());
                }
            }
            if node.kind == NodeKind::ComponentSet {
                charge(node.children.iter().map(|child| child.0.len()).sum())?;
                out.variants.insert(id.clone(), node.children.clone());
            }
            if let Some(name) = node.component_prop_refs.get(SWAP_FIELD) {
                let def = ids.walk(Some(id), name).map(|def| def.to_string());
                for key in def.into_iter().chain([name.clone()]) {
                    charge(key.len())?;
                    swappable.entry(key).or_default().push(id);
                }
            }
            for name in node.component_prop_refs.values() {
                let is_undefined =
                    parse_wire_guid_str(name).is_none() && ids.walk(Some(id), name).is_none();
                let Some(def) = is_undefined
                    .then(|| ids.resolve(None, None, name))
                    .flatten()
                else {
                    continue;
                };
                let entry = out.undefined.entry(name.clone());
                let (_, around) = entry.or_insert_with(|| (def, BTreeSet::new()));
                let mut layer = Some(id);
                while let Some(id) = layer.filter(|id| !around.contains(*id)) {
                    charge(id.0.len())?;
                    around.insert(id.clone());
                    layer = ids.node_parents.get(id);
                }
            }
        }
        for (id, node) in &doc.nodes {
            for ov in &node.instance_overrides {
                let OV::ComponentSwap(target) = &ov.value else {
                    continue;
                };
                let mut swapped: BTreeSet<NodeId> = BTreeSet::new();
                if let Some((path, key)) = split_prop(&ov.target_path) {
                    let hosts = out.hosts(id, path).into_iter();
                    let owners = hosts.filter_map(|host| ids.instance_components.get(host));
                    let defs = owners.flat_map(|owner| out.defs_of(ids, owner, key));
                    let keys = defs.map(|def| def.to_string()).chain([key.to_owned()]);
                    let found = keys.filter_map(|key| swappable.get(&key));
                    swapped.extend(found.flatten().map(|id| (*id).clone()));
                } else {
                    swapped.extend(out.hosts(id, &ov.target_path).into_iter().cloned());
                }
                for instance in swapped {
                    charge(instance.0.len() + target.0.len())?;
                    let targets = out.swaps.entry(instance).or_default();
                    targets.insert(target.clone());
                }
            }
        }
        Ok(out)
    }

    /// The instances that `path`, stated on the instance `own`, may lead to.
    fn hosts<'a>(&'a self, own: &'a NodeId, path: &'a str) -> Vec<&'a NodeId> {
        let Some(last) = path.rsplit('/').find(|segment| !segment.is_empty()) else {
            return vec![own];
        };
        self.instances.get(last).into_iter().flatten().collect()
    }

    /// The definitions that layers of the component `owner` mean by `key`.
    fn defs_of(&self, ids: &ComponentPropIdMap, owner: &NodeId, key: &str) -> Vec<WireGuid> {
        if let Some(def) = ids.walk(Some(owner), key) {
            return vec![def];
        }
        let variants = self.variants.get(owner).into_iter().flatten();
        let mut defs: Vec<_> = variants.filter_map(|id| ids.on_owner(id, key)).collect();
        let undefined = self.undefined.get(key);
        let undefined = undefined.filter(|(_, around)| around.contains(owner));
        defs.extend(undefined.map(|(def, _)| *def));
        defs
    }

    /// The definitions that `key` may mean for the instances at `path`, that of their own component first.
    fn defs(&self, ids: &ComponentPropIdMap, own: &NodeId, path: &str, key: &str) -> Vec<WireGuid> {
        let mut defs = Vec::new();
        for host in self.hosts(own, path) {
            let component = ids.instance_components.get(host).into_iter();
            let swapped = self.swaps.get(host).into_iter().flatten();
            for owner in component.chain(swapped) {
                for def in self.defs_of(ids, owner, key) {
                    // An import names the definition at the end of the chain of parents.
                    let last = ids.global_ref_ids.get(&def.to_string());
                    let def = last.copied().unwrap_or(def);
                    if !defs.contains(&def) {
                        defs.push(def);
                    }
                }
            }
        }
        defs
    }
}

/// `node` with the id of the definition for each property that its overrides call by name; `None` if there is no name.
///
/// A name is stated once for each component that a swap may put there, as each has a definition of its own.
pub(in crate::kiwi::convert) fn with_def_ids(
    node: &NodeRecord,
    diagnostics: &mut DiagnosticList,
) -> Option<NodeRecord> {
    let all = &node.instance_overrides;
    if !all.iter().any(|ov| named(ov).is_some()) {
        return None;
    }
    let mut overrides = Vec::with_capacity(all.len());
    for ov in all {
        // One that the export refuses keeps the name for the error.
        let target = named(ov).filter(|_| unwritable_prop_layer(ov, all).is_none());
        let Some((path, key)) = target else {
            overrides.push(ov.clone());
            continue;
        };
        let defs = with_map(|ids| Some(ids.names.defs(ids, &node.id, path, key)));
        let defs = defs.unwrap_or_default();
        if defs.is_empty() {
            diagnostics.push(CapabilityDiagnostic {
                code: UNKNOWN_NAME.to_owned(),
                node_id: Some(node.id.as_str().to_owned()),
                message: format!(
                    "override `{}` has no effect: the component there has no property `{key}`",
                    ov.target_path
                ),
            });
            overrides.push(ov.clone());
        }
        let at = &ov.target_path[..ov.target_path.len() - key.len()];
        overrides.extend(defs.into_iter().map(|def| InstanceOverride {
            target_path: format!("{at}{def}"),
            value: ov.value.clone(),
        }));
    }
    Some(NodeRecord {
        instance_overrides: overrides,
        ..node.clone()
    })
}
