//! Turns the two modules of an extraction into source text and file writes.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    EditPlan, FilePrecondition, NodeId, ParseMode, ParsedModule, PlannedFileWrite, scoped_id,
};
use crate::lang::formatter::{MovedNodes, MovedTexts, print_moved};
use crate::limits::DesignLimits;
use crate::linker::scope::LocalizeReport;
use crate::split_io::{check_source_size_with_limit, require_existing_precondition};
use crate::traits::DesignFormatter;

/// A subtree that moves from its owner file to a component file of its own, not yet printed.
pub(crate) struct Extraction {
    pub(super) owner_rel_path: String,
    pub(super) owner_digest: FileDigest,
    pub(super) owner: ParsedModule,
    pub(super) component: ParsedModule,
    pub(super) component_name: String,
    pub(super) nodes: MovedNodes,
}

impl Extraction {
    /// The path of the owner file and the sha256 it was loaded with.
    pub(crate) fn owner_file(&self) -> (&str, &str) {
        (&self.owner_rel_path, &self.owner_digest.sha256)
    }

    /// Prints both files with every comment of `source`, the text the owner was loaded from.
    ///
    /// # Errors
    /// Returns [`DesignError::Validation`] with file and line if a comment has no place in either
    /// file, and parse or limit errors.
    pub(crate) fn into_edit_plan_with_comments(
        self,
        source: &str,
        limits: &DesignLimits,
    ) -> DesignResult<EditPlan> {
        let limits = &limits.clamped_to_hard_ceilings();
        let texts = print_moved(
            source,
            &self.owner,
            &self.component,
            &self.nodes,
            ParseMode::LosslessImport,
            limits,
        )?;
        self.into_edit_plan(texts, limits)
    }

    /// Prints both files from the modules alone, which hold no comments.
    pub(super) fn into_edit_plan_without_comments(
        self,
        formatter: &dyn DesignFormatter,
        limits: &DesignLimits,
    ) -> DesignResult<EditPlan> {
        let texts = MovedTexts {
            component: formatter.format_module(&self.component)?,
            owner: formatter.format_module(&self.owner)?,
        };
        self.into_edit_plan(texts, limits)
    }

    fn into_edit_plan(self, texts: MovedTexts, limits: &DesignLimits) -> DesignResult<EditPlan> {
        for text in [&texts.component, &texts.owner] {
            check_source_size_with_limit(text.len(), limits.max_source_bytes, "MAX_SOURCE_BYTES")?;
        }
        let target = self.component.rel_path;
        let description = format!("extract component `{}` to `{target}`", self.component_name);
        let mut writes = vec![
            PlannedFileWrite {
                rel_path: target,
                contents: texts.component.into_bytes(),
                precondition: FilePrecondition::Absent,
                stream_source: None,
            },
            PlannedFileWrite {
                rel_path: self.owner_rel_path,
                contents: texts.owner.into_bytes(),
                precondition: FilePrecondition::from_digest(&self.owner_digest),
                stream_source: None,
            },
        ];
        writes.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        Ok(EditPlan {
            description,
            writes,
            deletes: Vec::new(),
        })
    }
}

/// The digest of the owner file, which must be known.
pub(super) fn owner_digest(
    rel_path: &str,
    existing_digests: &BTreeMap<String, FileDigest>,
) -> DesignResult<FileDigest> {
    require_existing_precondition(rel_path, existing_digests)?;
    let digest = existing_digests.get(rel_path).cloned();
    digest.ok_or_else(|| DesignError::NotFound(format!("no digest of `{rel_path}`")))
}

/// Follows each id of `source`, the owner as it was parsed, to the files after the extraction.
pub(super) struct IdTrail<'a> {
    pub(super) source: &'a ParsedModule,
    pub(super) owner_rel_path: &'a str,
    pub(super) component_rel_path: &'a str,
    /// The extracted node and what holds its content now, as ids before localization.
    pub(super) root: (&'a NodeId, &'a NodeId),
    pub(super) descendants: &'a BTreeSet<NodeId>,
    /// `None` if no id of the project had to be scoped.
    pub(super) localized: Option<&'a LocalizeReport>,
}

impl IdTrail<'_> {
    pub(super) fn follow(&self) -> DesignResult<MovedNodes> {
        let (root, content) = self.root;
        let mut found_root = None;
        let mut in_owner = BTreeMap::new();
        let mut in_component = BTreeMap::new();
        let pages = self.source.document.pages.iter().map(|page| &page.id);
        for id in self.source.document.nodes.keys().chain(pages) {
            let working = self.working_id(id);
            if &working == root {
                found_root = Some(id.clone());
                let new = self.final_id(self.component_rel_path, content);
                in_component.insert(id.clone(), new);
            } else if self.descendants.contains(&working) {
                let new = self.final_id(self.component_rel_path, &working);
                in_component.insert(id.clone(), new);
                continue;
            }
            in_owner.insert(id.clone(), self.final_id(self.owner_rel_path, &working));
        }
        let root = found_root.ok_or_else(|| {
            DesignError::Internal(format!("node `{root}` has no id in its source"))
        })?;
        Ok(MovedNodes {
            root,
            in_owner,
            in_component,
        })
    }

    /// The id during the extraction: scoped by its file if another file has the same one.
    fn working_id(&self, id: &NodeId) -> NodeId {
        let scoped = scoped_id(id.as_str(), self.owner_rel_path);
        let is_scoped = self.localized.is_some_and(|report| {
            let is_in = |path| report.id_in_file(path, &scoped).is_some();
            is_in(self.owner_rel_path) || is_in(self.component_rel_path)
        });
        if is_scoped { scoped } else { id.clone() }
    }

    fn final_id(&self, rel_path: &str, working: &NodeId) -> NodeId {
        let new = self
            .localized
            .and_then(|report| report.id_in_file(rel_path, working));
        new.unwrap_or(working).clone()
    }
}
