//! Ties the outlines that nodes name by number to the envelope of their own module.

use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{ParsedModule, PreservedFigData};

/// The blobs of one envelope, by the numbers that its modules use.
#[derive(Debug, Default)]
pub(super) struct EnvelopeBlobs {
    wire_count: u32,
    extra: Vec<u32>,
    /// New numbers after the envelope joined another one; blobs that are not listed kept theirs.
    renumbered: BTreeMap<u32, u32>,
}

impl EnvelopeBlobs {
    pub(super) fn of(preserved: &PreservedFigData) -> Self {
        Self {
            wire_count: u32::try_from(preserved.wire_store.blob_count()).unwrap_or(u32::MAX),
            extra: preserved.extra_blobs.keys().copied().collect(),
            renumbered: BTreeMap::new(),
        }
    }

    pub(super) fn renumber(&mut self, renumbered: BTreeMap<u32, u32>) {
        self.renumbered = renumbered;
    }

    fn find(&self, number: u32) -> Option<u32> {
        let is_known = number < self.wire_count || self.extra.binary_search(&number).is_ok();
        is_known.then(|| self.renumbered.get(&number).copied().unwrap_or(number))
    }
}

/// `envelope` is the one that belongs to the module, if it has any.
pub(super) fn settle_module(
    module: &mut ParsedModule,
    envelope: Option<&EnvelopeBlobs>,
) -> DesignResult<()> {
    let find = |number| envelope.and_then(|blobs| blobs.find(number));
    for node in module.document.nodes.values_mut() {
        if let Some(vector) = &mut node.vector {
            vector.settle_blobs(find).map_err(|missing| {
                DesignError::Link(format!(
                    "node `{}` ({}) in `{}`: {missing}; restore the .fig-envelope.json or give the node a path",
                    node.name, node.id, module.rel_path
                ))
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{NodeId, NodeRecord, VectorData};

    fn module(path: Option<&str>) -> ParsedModule {
        let vector = VectorData {
            path_commands: path.map(str::to_owned).into_iter().collect(),
            fill_geometry_blobs: vec![1],
            ..VectorData::default()
        };
        let node = NodeRecord {
            id: NodeId::new("shape"),
            vector: Some(vector),
            ..NodeRecord::default()
        };
        let mut module = ParsedModule::default();
        module.document.nodes.insert(node.id.clone(), node);
        module
    }

    fn numbers(module: &ParsedModule) -> Vec<u32> {
        let node = &module.document.nodes[&NodeId::new("shape")];
        node.vector.as_ref().unwrap().blob_numbers().collect()
    }

    #[test]
    fn numbers_follow_the_envelope_of_their_own_module() {
        let mut blobs = EnvelopeBlobs {
            wire_count: 2,
            ..EnvelopeBlobs::default()
        };
        let mut kept = module(None);
        settle_module(&mut kept, Some(&blobs)).unwrap();
        assert_eq!(numbers(&kept), [1]);

        blobs.renumber(BTreeMap::from([(1, 40)]));
        let mut joined = module(None);
        settle_module(&mut joined, Some(&blobs)).unwrap();
        assert_eq!(numbers(&joined), [40]);

        // Another module's envelope may hold a blob 1 too, but it is not this one.
        let mut alone = module(Some("M 0 0 L 4 0 L 4 4 Z"));
        settle_module(&mut alone, None).unwrap();
        assert!(numbers(&alone).is_empty());
        assert!(settle_module(&mut module(None), None).is_err());
    }
}
