use akort_design::ir::{NodeId, NodeKind, NodeRecord, SourceId};

pub(crate) fn make_node(id: &str, kind: NodeKind, name: &str) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        source_id: SourceId::new(id).ok(),
        kind,
        name: name.to_owned(),
        ..NodeRecord::default()
    }
}
