use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, CompiledGeometry, DiagnosticList, FontFaceData, NodeId,
    NodeKind, NodeRecord, OccurrenceId, PreparedRenderData, ResolvedView, TextData,
};
use crate::kiwi::font_style_name;
use crate::layout::materialize_node_bindings;
use crate::limits::RequestMemoryBudget;
use crate::text_icons::CosmicTextShaper;

use super::InvalidationReport;

/// Reports each font whose style name the file can only guess; Figma calls a font missing if the name is not its own.
fn report_guessed_font_names(
    text: &TextData,
    faces: &BTreeMap<String, FontFaceData>,
    node: &OccurrenceId,
    diagnostics: &mut DiagnosticList,
) {
    let runs = text.runs.iter().map(|run| &run.style.font);
    let mut reported = BTreeSet::new();
    for font in std::iter::once(&text.default_style.font).chain(runs) {
        let style = font_style_name(font, faces);
        if style.is_guess && reported.insert((&font.family, style.name.clone())) {
            diagnostics.extend([CapabilityDiagnostic {
                code: "FontStyleNameGuessed".to_owned(),
                node_id: Some(node.as_str().to_owned()),
                message: format!(
                    "the font '{}' is not here to ask how it spells its style; the file says '{}', and Figma reports a missing font if that is not the name. `font-style` states the name",
                    font.family, style.name
                ),
            }]);
        }
    }
}

pub fn build_prepared_render_data(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    invalidation: &InvalidationReport,
    shaper: &CosmicTextShaper,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<PreparedRenderData>> {
    if invalidation.is_clean_roundtrip && doc.preserved.is_some() {
        return Ok(None);
    }

    let mut prepared = PreparedRenderData {
        invalidated_nodes: invalidation.invalidated_nodes.clone(),
        ..Default::default()
    };
    let mut diagnostics = DiagnosticList::default();
    diagnostics.extend(resolved.diagnostics.iter().cloned());

    for (occ_id, layout_box) in &resolved.layout {
        let (src_id, effective_node) = if let Some(exp) = resolved.instances.get(occ_id) {
            let src_id = &exp.source_node_id;
            let node =
                materialize_node_bindings(&exp.effective_node, occ_id, Some(src_id), resolved);
            (src_id, node)
        } else {
            let Some(raw_node) = lookup_node_for_occurrence(doc, occ_id) else {
                continue;
            };
            let src_id = &raw_node.id;
            let node = materialize_node_bindings(raw_node, occ_id, Some(src_id), resolved);
            (src_id, node)
        };

        if !should_populate_geometry(doc, resolved, invalidation, occ_id, src_id) {
            continue;
        }

        let derived_text = if matches!(effective_node.kind, NodeKind::Text | NodeKind::TextPath)
            && let Some(text_data) = effective_node.text.as_ref()
        {
            let shaped = shaper.shape_text_with_budget(
                text_data,
                Some(layout_box.width),
                Some(layout_box.height),
                budget,
            )?;
            for run in &shaped.runs {
                if !prepared.font_faces.contains_key(&run.face_id)
                    && let Some((face, res)) = shaper.font_face_with_budget(&run.face_id, budget)?
                {
                    prepared.font_faces.insert(run.face_id.clone(), face);
                    prepared.budget_guard.push(res);
                }
            }
            report_guessed_font_names(text_data, &prepared.font_faces, occ_id, &mut diagnostics);
            diagnostics.extend(shaped.diagnostics.iter().map(|diag| {
                let mut diag = diag.clone();
                if diag.node_id.is_none() {
                    diag.node_id = Some(occ_id.as_str().to_owned());
                }
                diag
            }));
            // ReservationHandle wraps Arc<MemoryReservation>, so cloning shares the existing budget charge.
            prepared.budget_guard.extend(shaped.budget_guard.clone());
            Some(shaped)
        } else {
            None
        };

        prepared.geometries.insert(
            occ_id.clone(),
            CompiledGeometry {
                node_id: occ_id.clone(),
                layout: *layout_box,
                derived_text,
            },
        );
    }

    prepared.diagnostics = diagnostics.into_vec();
    prepared.normalize();
    Ok(Some(prepared))
}

fn lookup_node_for_occurrence<'a>(
    doc: &'a AkDesignDocument,
    occ_id: &OccurrenceId,
) -> Option<&'a NodeRecord> {
    let direct = NodeId::new(occ_id.as_str());
    if let Some(node) = doc.nodes.get(&direct) {
        return Some(node);
    }
    if let Some(node) = doc.nodes.values().find(|n| {
        n.source_id
            .as_ref()
            .is_some_and(|s| s.as_str() == occ_id.as_str())
    }) {
        return Some(node);
    }
    let seg = occ_id.as_str().rsplit('/').next()?;
    if seg != occ_id.as_str() {
        let seg_id = NodeId::new(seg);
        if let Some(node) = doc.nodes.get(&seg_id) {
            return Some(node);
        }
        return doc
            .nodes
            .values()
            .find(|n| n.source_id.as_ref().is_some_and(|s| s.as_str() == seg));
    }
    None
}

fn should_populate_geometry(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    invalidation: &InvalidationReport,
    occ_id: &OccurrenceId,
    src_id: &NodeId,
) -> bool {
    if doc.preserved.is_none() || invalidation.invalidated_nodes.contains(src_id) {
        return true;
    }
    let Some(exp) = resolved.instances.get(occ_id) else {
        return false;
    };
    if let Some(comp_id) = &exp.component_id
        && invalidation.invalidated_nodes.contains(comp_id)
    {
        return true;
    }
    let is_instanced_occ = exp.component_id.is_some() || occ_id.as_str().contains('/');
    if !is_instanced_occ {
        return false;
    }

    let mut seen: BTreeSet<&OccurrenceId> = BTreeSet::new();
    seen.insert(occ_id);
    let mut cur_parent = exp.parent.as_ref();
    while let Some(parent_occ) = cur_parent {
        if !seen.insert(parent_occ) {
            break;
        }
        if let Some(parent_exp) = resolved.instances.get(parent_occ) {
            let is_inst_ancestor = parent_exp.effective_node.kind == NodeKind::Instance
                || parent_exp.component_id.is_some();
            if is_inst_ancestor
                && (invalidation
                    .invalidated_nodes
                    .contains(&parent_exp.source_node_id)
                    || parent_exp
                        .component_id
                        .as_ref()
                        .is_some_and(|cid| invalidation.invalidated_nodes.contains(cid)))
            {
                return true;
            }
            if !is_inst_ancestor {
                break;
            }
            cur_parent = parent_exp.parent.as_ref();
        } else {
            let parent_nid = NodeId::new(parent_occ.as_str());
            if doc
                .nodes
                .get(&parent_nid)
                .is_some_and(|n| n.kind == NodeKind::Instance)
                && invalidation.invalidated_nodes.contains(&parent_nid)
            {
                return true;
            }
            break;
        }
    }
    false
}
