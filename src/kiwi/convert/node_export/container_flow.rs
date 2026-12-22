use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{AkDesignDocument, Align, LayoutMode, NodeId, NodeKind, NodeRecord};
use crate::limits::DesignLimits;
use crate::scene::expand_subtree_with_limits;

/// Mode and cross-axis alignment of the container a node is laid out in.
pub(super) type ContainerFlow = Option<(LayoutMode, Align)>;

pub(super) fn flow_of(container: &NodeRecord) -> ContainerFlow {
    let layout = container.auto_layout.as_ref()?;
    Some((layout.mode, layout.align_items))
}

/// Real layout containers of the children authored inside instances, expanded once per instance.
#[derive(Default)]
pub(super) struct InstanceChildFlows(BTreeMap<NodeId, ContainerFlow>);

impl InstanceChildFlows {
    pub(super) fn resolve(
        &mut self,
        doc: &AkDesignDocument,
        child: &NodeId,
        parent: Option<&NodeRecord>,
        limits: &DesignLimits,
    ) -> DesignResult<ContainerFlow> {
        let Some(parent) = parent else {
            return Ok(None);
        };
        if parent.kind != NodeKind::Instance || parent.component_id.is_none() {
            return Ok(flow_of(parent));
        }
        if !self.0.contains_key(child) {
            let occurrences = expand_subtree_with_limits(doc, &parent.id, limits)?;
            for occ in occurrences.values() {
                let source = doc.nodes.get(&occ.source_node_id);
                if source.and_then(|n| n.parent.as_ref()) == Some(&parent.id)
                    && let Some(container) = occ.parent.as_ref().and_then(|p| occurrences.get(p))
                {
                    let flow = flow_of(&container.effective_node);
                    self.0.entry(occ.source_node_id.clone()).or_insert(flow);
                }
            }
        }
        self.0.get(child).copied().ok_or_else(|| {
            DesignError::Internal(format!(
                "child `{child}` of instance `{}` has no layout container",
                parent.id
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::DesignEngine;
    use crate::ir::SizingMode;
    use crate::kiwi::import_fig;

    struct Built {
        dir: tempfile::TempDir,
        doc: AkDesignDocument,
    }

    /// Compiles `body` and imports the resulting `.fig`.
    fn build(body: &str) -> Built {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = format!("design \"D\" version=1 {{\n{body}\n}}\n");
        std::fs::write(dir.path().join("doc.akdesign"), source).expect("write");
        let engine = DesignEngine::new(dir.path()).expect("engine");
        let artifact = engine
            .compile_to_fig("doc.akdesign", None, None)
            .expect("compile");
        let bytes = std::fs::read(dir.path().join(artifact.path)).expect("artifact");
        let doc = import_fig(&bytes).expect("import").0;
        Built { dir, doc }
    }

    fn node<'a>(built: &'a Built, id: &str) -> &'a NodeRecord {
        &built.doc.nodes[&NodeId::new(id)]
    }

    fn flow(built: &Built, child: &str) -> ContainerFlow {
        let child = NodeId::new(child);
        let parent = built.doc.nodes[&child].parent.as_ref();
        InstanceChildFlows::default()
            .resolve(
                &built.doc,
                &child,
                parent.and_then(|id| built.doc.nodes.get(id)),
                &DesignLimits::default(),
            )
            .expect("resolve")
    }

    #[test]
    fn slot_fill_takes_axis_and_alignment_from_the_slot_container() {
        let built = build(
            r##"  component "Card" id="card" w=200 h=120 layout=column items=stretch p=8 {
    frame "Row" id="row" w=fill h=80 layout=row items=center {
      slot "body"
    }
  }
  artboard "S" id="s" w=400 h=300 {
    instance id="c" component="card" {
      slot "body" {
        frame "Hug" id="hug" w=hug h=hug layout=row p=6
        rect "Wide" id="wide" w=fill h=20
        rect "Tall" id="tall" w=10 h=fill
      }
    }
  }"##,
        );
        let row = Some((LayoutMode::Horizontal, Align::Center));
        for id in ["hug", "wide", "tall"] {
            assert_eq!(flow(&built, id), row, "{id}");
        }
        let hug = node(&built, "hug");
        assert_eq!((hug.layout_grow, hug.align_self), (0.0, None));
        let wide = node(&built, "wide");
        assert_eq!((wide.layout_grow, wide.align_self), (1.0, None));
        assert_eq!(wide.layout_sizing_v, SizingMode::Fixed);
        assert_eq!(wide.height, 20.0);
        let tall = node(&built, "tall");
        assert_eq!(
            (tall.layout_grow, tall.align_self),
            (0.0, Some(Align::Stretch))
        );
    }

    #[test]
    fn child_without_a_slot_is_laid_out_in_the_instance() {
        let built = build(
            r##"  component "Card" id="card" w=200 h=120 layout=column items=center {
    frame "Row" id="row" w=fill h=80 layout=row items=stretch {
      slot "body"
    }
  }
  artboard "S" id="s" w=400 h=300 {
    instance id="c" component="card" {
      rect "Wide" id="wide" w=fill h=20
      rect "Tall" id="tall" w=10 h=fill
    }
  }"##,
        );
        let column = Some((LayoutMode::Vertical, Align::Center));
        assert_eq!(flow(&built, "wide"), column);
        assert_eq!(flow(&built, "tall"), column);
        assert_eq!(node(&built, "wide").align_self, Some(Align::Stretch));
        assert_eq!(node(&built, "wide").layout_grow, 0.0);
        assert_eq!(node(&built, "tall").layout_grow, 1.0);
        assert_eq!(node(&built, "tall").align_self, None);
    }

    #[test]
    fn slot_container_follows_the_chosen_variant() {
        let built = build(
            r##"  component-set "Set" id="set" {
    component "dir=row" id="set.row" w=200 h=80 layout=column {
      frame "In" id="in.row" w=fill h=60 layout=row items=end { slot "body" }
    }
    component "dir=col" id="set.col" w=200 h=80 layout=row {
      frame "In" id="in.col" w=100 h=60 layout=column items=stretch { slot "body" }
    }
  }
  artboard "S" id="s" w=400 h=300 {
    instance id="r" component="set" { slot "body" { rect "R" id="in-row" w=fill h=5 } }
    instance id="c" component="set" {
      override "dir" = "col"
      slot "body" { rect "R" id="in-col" w=9 h=5 }
    }
  }"##,
        );
        assert_eq!(
            flow(&built, "in-row"),
            Some((LayoutMode::Horizontal, Align::End))
        );
        assert_eq!(
            flow(&built, "in-col").map(|(mode, _)| mode),
            Some(LayoutMode::Vertical)
        );
        assert_eq!(node(&built, "in-row").layout_grow, 1.0);
        // The wire states a stretching container on each child instead.
        assert_eq!(node(&built, "in-row").align_self, None);
        assert_eq!(node(&built, "in-col").align_self, Some(Align::Stretch));
        assert_eq!(node(&built, "in-col").layout_grow, 0.0);
    }

    #[test]
    fn imported_slot_fills_still_match_their_raw_records() {
        let built = build(
            r##"  component "Card" id="card" w=200 h=120 layout=column {
    frame "Row" id="row" w=fill h=80 layout=row { slot "body" }
  }
  artboard "S" id="s" w=400 h=300 {
    instance id="c" component="card" {
      slot "body" { rect "Wide" id="wide" w=fill h=20 }
    }
  }"##,
        );
        let assets = crate::ir::AssetStore::default();
        let fig = crate::kiwi::compile_fig(&built.doc, &assets, None).expect("recompile");
        let again = import_fig(&fig).expect("reimport").0;
        let id = NodeId::new("wide");
        assert_eq!(again.nodes[&id], built.doc.nodes[&id]);
        assert!(built.dir.path().exists());
    }
}
