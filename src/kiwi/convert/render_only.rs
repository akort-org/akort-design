//! Import that serves rendering alone: only the records in scope, no baseline digests and no export data.
use std::ops::Deref;

use crate::error::DesignResult;
use crate::ir::{AkDesignDocument, AssetStore};
use crate::kiwi::render_scan::RenderScope;
use crate::limits::{DesignLimits, RequestMemoryBudget};

use super::import_media::FigImportSource;
use super::import_pass::import_fig_inner;

/// A document nothing can edit, which is why its stored geometry needs no proof against baselines.
///
/// It only lends the document out; the mark in its wire store stops a clone from being exported.
#[derive(Debug)]
pub(crate) struct RenderOnlyDocument(AkDesignDocument);

impl RenderOnlyDocument {
    /// Marks a render-only import that came from compiling `.akd` so layout runs through the engine.
    pub(crate) fn mark_compiled_from_akdesign(&mut self) {
        if let Some(preserved) = self.0.preserved.as_mut()
            && let Some(render_only) = preserved.wire_store.render_only.as_mut()
        {
            render_only.mark_compiled_from_akdesign();
        }
    }
}

impl Deref for RenderOnlyDocument {
    type Target = AkDesignDocument;

    fn deref(&self) -> &AkDesignDocument {
        &self.0
    }
}

/// Loads what `scope` draws and depends on; other nodes of the file are absent from the document.
///
/// A target without a place under a page root loads the whole file and is reported as `RenderTargetUnplaced`.
pub(crate) fn import_fig_for_render(
    source: FigImportSource<'_>,
    scope: RenderScope<'_>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(RenderOnlyDocument, AssetStore)> {
    let limits = limits.clamped_to_hard_ceilings();
    let effective_budget = budget.with_effective_cap(limits.max_peak_request_bytes);
    let (doc, assets) = import_fig_inner(source, Some(scope), &effective_budget, &limits)?;
    Ok((RenderOnlyDocument(doc), assets))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use tempfile::TempDir;

    use super::*;
    use crate::fs::{JailedFs, WorkspaceFs};
    use crate::ir::{NodeId, ParseMode, SourceId, scoped_id};
    use crate::kiwi::convert::{compile_fig, import_fig};
    use crate::lang::AkDesignParser;
    use crate::linker::{MANIFEST_FILE, link_project, load_project_graph};

    fn link_three_file_scoped_project() -> AkDesignDocument {
        let dir = TempDir::new().expect("temp dir");
        let fs = JailedFs::new(dir.path()).expect("jailed fs");
        fs.write_atomic(
            MANIFEST_FILE,
            b"name = \"scoped-render\"\n\n[rules]\nstrict_ids = true\nrequire_tokens = false\n",
        )
        .expect("write manifest");
        fs.write_atomic(
            "components/card.akd",
            br#"
component "Card" id="header" w=200 h=80 {
    text "Default Card" id="title"
}
"#,
        )
        .expect("write card");
        fs.write_atomic(
            "screens/home.akd",
            br#"
use "components/card.akd" as card

page "Home Page" id="main" {
    artboard "Home" id="header" w=390 h=844 {
        text "Home Title" id="title"
        instance "Home Card" id="card-inst" component="card.header" {
            override "title" text="Home Card Title"
        }
    }
}
"#,
        )
        .expect("write home");
        fs.write_atomic(
            "screens/settings.akd",
            br#"
use "components/card.akd" as card

page "Settings Page" id="main" {
    artboard "Settings" id="header" w=390 h=844 {
        text "Settings Title" id="title"
        instance "Settings Card" id="card-inst" component="card.header" {
            override "title" text="Settings Card Title"
        }
    }
}
"#,
        )
        .expect("write settings");
        link_project(
            load_project_graph(&fs, &AkDesignParser, MANIFEST_FILE, ParseMode::Strict)
                .expect("load project"),
        )
        .expect("link project")
        .document
    }

    #[test]
    fn render_only_import_agrees_with_full_import_on_scoped_ids_and_pages() {
        let linked = link_three_file_scoped_project();
        let fig = compile_fig(&linked, &AssetStore::new(), None).expect("compile fig");
        let (full, _) = import_fig(&fig).expect("full import");

        let budget = RequestMemoryBudget::default();
        let limits = DesignLimits::default();
        let (render_doc, _) = import_fig_for_render(
            FigImportSource::Bytes(&fig),
            RenderScope::Document,
            &budget,
            &limits,
        )
        .expect("render-only document import");

        let full_pages: Vec<&NodeId> = full.pages.iter().map(|p| &p.id).collect();
        let render_pages: Vec<&NodeId> = render_doc.pages.iter().map(|p| &p.id).collect();
        assert_eq!(render_pages, full_pages);
        assert!(full_pages.contains(&&scoped_id("main", "screens/home.akd")));
        assert!(full_pages.contains(&&scoped_id("main", "screens/settings.akd")));

        let full_ids: BTreeMap<&NodeId, Option<&SourceId>> = full
            .nodes
            .iter()
            .map(|(id, n)| (id, n.source_id.as_ref()))
            .collect();
        let render_ids: BTreeMap<&NodeId, Option<&SourceId>> = render_doc
            .nodes
            .iter()
            .map(|(id, n)| (id, n.source_id.as_ref()))
            .collect();
        assert_eq!(render_ids, full_ids);

        let target_home = scoped_id("header", "screens/home.akd");
        let targets = [target_home.as_str()];
        let (targeted, _) = import_fig_for_render(
            FigImportSource::Bytes(&fig),
            RenderScope::Targets {
                targets: &targets,
                whole_pages: false,
                scale: Some(1.0),
            },
            &budget,
            &limits,
        )
        .expect("render-only targeted import");

        assert!(targeted.nodes.contains_key(&target_home));
        assert!(
            targeted
                .nodes
                .contains_key(&scoped_id("title", "screens/home.akd"))
        );
        assert!(
            targeted
                .nodes
                .contains_key(&scoped_id("header", "components/card.akd"))
        );
        assert!(
            targeted
                .nodes
                .contains_key(&scoped_id("title", "components/card.akd"))
        );
        for (id, node) in &targeted.nodes {
            assert_eq!(
                node.source_id, full.nodes[id].source_id,
                "targeted render-only source_id must match full import for `{id}`"
            );
        }
    }
}
