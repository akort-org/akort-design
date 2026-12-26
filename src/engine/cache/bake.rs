//! Bakes resolved variable values and inherited instance layout into the document that is exported.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, AutoLayout, BindingField, BindingKeyTarget, CapabilityDiagnostic,
    ExpandedInstance, GradientStop, LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId,
    OverrideValue, Paint, PaintKind, ResolvedBindings, ResolvedView, SharedStyle, TextPaintSource,
    ThemeOverlay, VariableValue, binding_covers_field, binding_key, effective_binding,
    text_paint_source,
};
use crate::layout::materialize_node_bindings;
use crate::scene::tree::{is_fill_binding_field, is_stroke_binding_field};
use crate::variables::resolve::resolve_view_bindings_with_diagnostics;
use crate::variables::resolve_shared_style;

use super::{
    InvalidationReport, find_style, is_auto_layout, is_container, is_internal_page, is_master,
    page_roots, strip_token_sigil,
};

pub(in crate::engine) struct BakeContext<'a> {
    /// The document as `resolved` saw it, before the effective theme was applied.
    pub(in crate::engine) source: &'a AkDesignDocument,
    pub(in crate::engine) resolved: &'a ResolvedView,
    pub(in crate::engine) invalidation: &'a InvalidationReport,
    pub(in crate::engine) overlay: Option<&'a ThemeOverlay>,
}

type Definitions<'a> = BTreeMap<&'a NodeId, (&'a OccurrenceId, &'a ExpandedInstance)>;

/// Writes literals for every invalidated node and style into `doc`; variable links stay in place.
pub(in crate::engine) fn bake_document(
    doc: &mut Cow<'_, AkDesignDocument>,
    ctx: &BakeContext<'_>,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<()> {
    let styles = bake_styles(doc, ctx, diagnostics)?;
    let nodes = bake_nodes(doc, ctx, diagnostics)?;
    if styles.is_empty() && nodes.is_empty() {
        return Ok(());
    }
    let target = doc.to_mut();
    target.styles.extend(styles);
    target.nodes.extend(nodes);
    Ok(())
}

/// Resolving drops the id of a variable that the document lacks; the file still names it beside the stored colour.
fn keep_absent_tokens(own: &mut PaintKind, stated: &PaintKind) {
    if let (
        PaintKind::Solid { token_ref: own, .. },
        PaintKind::Solid {
            token_ref: stated, ..
        },
    ) = (&mut *own, stated)
        && own.is_none()
    {
        own.clone_from(stated);
    }
    for (own, stated) in own.stops_mut().iter_mut().zip(stated.stops()) {
        if own.token_ref.is_none() {
            own.token_ref.clone_from(&stated.token_ref);
        }
    }
}

fn bake_styles(
    doc: &AkDesignDocument,
    ctx: &BakeContext<'_>,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<Vec<(String, SharedStyle)>> {
    let mut out = Vec::new();
    for (key, style) in &doc.styles {
        let dirty =
            doc.preserved.is_none() || ctx.invalidation.invalidated_styles.contains(key.as_str());
        let has_token = style.paints.iter().any(paint_has_token)
            || style
                .text_style
                .as_ref()
                .is_some_and(|text| text.color_token.is_some());
        if !dirty || !has_token {
            continue;
        }
        let resolved = match resolve_shared_style(doc, key, ctx.overlay, None) {
            Ok(resolved) => resolved,
            // An unused style with a dangling token renders nowhere, so it must not block the export.
            Err(DesignError::Validation(reason)) => {
                diagnostics.push(CapabilityDiagnostic {
                    code: "StyleTokenUnresolved".to_owned(),
                    node_id: None,
                    message: format!("style `{key}` keeps its stored colours: {reason}"),
                });
                continue;
            }
            Err(err) => return Err(err),
        };
        let mut baked = style.clone();
        baked.paints = resolved.paints;
        for (own, stated) in baked.paints.iter_mut().zip(&style.paints) {
            keep_absent_tokens(&mut own.kind, &stated.kind);
        }
        if let (Some(own), Some(text)) = (&mut baked.text_style, resolved.text_style) {
            own.color = text.color;
        }
        out.push((key.clone(), baked));
    }
    Ok(out)
}

fn bake_nodes(
    doc: &AkDesignDocument,
    ctx: &BakeContext<'_>,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<Vec<(NodeId, NodeRecord)>> {
    let definitions = definition_occurrences(ctx);
    let mut flat = BTreeMap::new();
    for id in &ctx.invalidation.invalidated_nodes {
        if let Some(node) = doc.nodes.get(id) {
            let component = definitions
                .get(id)
                .and_then(|(_, inst)| inst.component_id.as_ref())
                .or(node.component_id.as_ref());
            push_flat_occurrences(node, component, &mut flat);
        }
    }
    // The view reports what is absent; a layer that was edited keeps the values stored beside it.
    let (_, mut bindings, _) = resolve_view_bindings_with_diagnostics(doc, &flat, ctx.overlay)?;

    let mut out = Vec::new();
    for id in &ctx.invalidation.invalidated_nodes {
        let (Some(raw), Some(node)) = (ctx.source.nodes.get(id), doc.nodes.get(id)) else {
            continue;
        };
        let mut baked = materialize_alone(node, &OccurrenceId::new(id.as_str()), &mut bindings);
        keep_text_style_token(ctx.source, raw, &mut baked);
        bake_override_paints(node, &flat, &mut bindings, &mut baked);
        if raw.kind == NodeKind::Instance {
            match definitions.get(id) {
                Some((occ, inst)) => {
                    adopt_definition(raw, &mut baked, &effective_node(ctx.resolved, occ, inst));
                }
                None if inherits_layout(ctx.source, raw) && is_exported(ctx.source, raw) => {
                    diagnostics.push(CapabilityDiagnostic {
                        code: "InstanceLayoutNotBaked".to_owned(),
                        node_id: Some(id.as_str().to_owned()),
                        message: format!(
                            "instance `{id}` is never laid out on its own, so the exported `.fig` keeps its size but not the auto-layout it inherits from its component"
                        ),
                    });
                }
                None => {}
            }
        }
        if let Cow::Owned(record) = baked {
            out.push((id.clone(), record));
        }
    }
    Ok(out)
}

/// First occurrence of each invalidated instance that no foreign instance can override.
fn definition_occurrences<'a>(ctx: &BakeContext<'a>) -> Definitions<'a> {
    let instances = &ctx.resolved.instances;
    let mut out = Definitions::new();
    for (occ, inst) in instances {
        let id = &inst.source_node_id;
        if inst.effective_node.kind != NodeKind::Instance
            || out.contains_key(id)
            || !ctx.invalidation.invalidated_nodes.contains(id)
        {
            continue;
        }
        let mut cursor = inst.parent.as_ref().and_then(|p| instances.get(p));
        let mut own = true;
        while let Some(outer) = cursor {
            if outer.effective_node.kind == NodeKind::Instance
                && !is_doc_ancestor(ctx.source, &outer.source_node_id, id)
            {
                own = false;
                break;
            }
            cursor = outer.parent.as_ref().and_then(|p| instances.get(p));
        }
        if own {
            out.insert(id, (occ, inst));
        }
    }
    out
}

fn is_doc_ancestor(doc: &AkDesignDocument, ancestor: &NodeId, id: &NodeId) -> bool {
    let mut cursor = doc.nodes.get(id).and_then(|n| n.parent.as_ref());
    while let Some(parent) = cursor {
        if parent == ancestor {
            return true;
        }
        cursor = doc.nodes.get(parent).and_then(|n| n.parent.as_ref());
    }
    false
}

/// Whether the exporter writes this node: it hangs below a page root or an unplaced component.
fn is_exported(doc: &AkDesignDocument, node: &NodeRecord) -> bool {
    let mut root = node;
    while let Some(parent) = root.parent.as_ref().and_then(|id| doc.nodes.get(id))
        && !is_container(parent.kind)
    {
        root = parent;
    }
    is_master(root.kind)
        || doc.pages.iter().all(is_internal_page)
        || doc
            .pages
            .iter()
            .any(|page| page_roots(doc, page).contains(&root.id))
}

fn states_no_layout_mode(node: &NodeRecord) -> bool {
    // Only an all-default `AutoLayout` with no explicit partial override fields is an opt-out (`layout=none`).
    node.auto_layout.as_ref().is_none_or(|al| {
        al.mode == LayoutMode::None
            && (node.explicit_layout.has_partial_fields() || *al != AutoLayout::default())
    })
}

fn inherits_layout(doc: &AkDesignDocument, inst: &NodeRecord) -> bool {
    states_no_layout_mode(inst)
        && inst
            .component_id
            .as_ref()
            .and_then(|id| doc.nodes.get(id))
            .is_some_and(|comp| comp.kind == NodeKind::ComponentSet || is_auto_layout(comp))
}

fn paint_stops(paint: &Paint) -> &[GradientStop] {
    match &paint.kind {
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => stops,
        _ => &[],
    }
}

fn solid_token(paint: &Paint) -> Option<&str> {
    match &paint.kind {
        PaintKind::Solid { token_ref, .. } => token_ref.as_deref(),
        _ => None,
    }
}

fn paint_has_token(paint: &Paint) -> bool {
    solid_token(paint).is_some() || paint_stops(paint).iter().any(|s| s.token_ref.is_some())
}

fn needs_resolution(node: &NodeRecord) -> bool {
    !node.variable_bindings.fields.is_empty()
        || !node.style_refs.is_empty()
        || node.fills.iter().any(paint_has_token)
        || node.strokes.iter().any(|s| paint_has_token(&s.paint))
        || node.text.as_ref().is_some_and(|text| {
            text.default_style.color_token.is_some()
                || text.runs.iter().any(|run| run.style.color_token.is_some())
        })
}

fn override_paints(value: &OverrideValue) -> Option<&Vec<Paint>> {
    match value {
        OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints)
            if paints.iter().any(paint_has_token) =>
        {
            Some(paints)
        }
        _ => None,
    }
}

/// NUL cannot occur in a parsed id, so an override never shadows a real child occurrence.
fn override_occurrence(id: &NodeId, index: usize) -> OccurrenceId {
    OccurrenceId::new(format!("{id}\0override{index}"))
}

fn push_flat_occurrences(
    node: &NodeRecord,
    component: Option<&NodeId>,
    flat: &mut BTreeMap<OccurrenceId, ExpandedInstance>,
) {
    let occ = OccurrenceId::new(node.id.as_str());
    let mut entry = |occurrence_id: OccurrenceId, parent, component_id, effective_node| {
        let inst = ExpandedInstance {
            occurrence_id: occurrence_id.clone(),
            source_node_id: node.id.clone(),
            component_id,
            parent,
            children: Vec::new(),
            effective_node,
        };
        flat.insert(occurrence_id, inst);
    };
    let mut has_overrides = false;
    for (index, ov) in node.instance_overrides.iter().enumerate() {
        if let Some(paints) = override_paints(&ov.value) {
            has_overrides = true;
            let holder = NodeRecord {
                fills: paints.clone(),
                ..NodeRecord::default()
            };
            let child = override_occurrence(&node.id, index);
            entry(child, Some(occ.clone()), None, holder);
        }
    }
    if has_overrides || needs_resolution(node) {
        // Only what binding resolution reads; vector data and overrides stay out of the copy.
        let slim = NodeRecord {
            id: node.id.clone(),
            kind: node.kind,
            component_id: node.component_id.clone(),
            fills: node.fills.clone(),
            strokes: node.strokes.clone(),
            text: node.text.clone(),
            variable_bindings: node.variable_bindings.clone(),
            pinned_modes: node.pinned_modes.clone(),
            style_refs: node.style_refs.clone(),
            ..NodeRecord::default()
        };
        entry(occ, None, component.cloned(), slim);
    }
}

/// Applies only `occ`'s own values, so the fallback keys of `materialize_node_bindings` cannot match another node.
fn materialize_alone<'a>(
    node: &'a NodeRecord,
    occ: &OccurrenceId,
    bindings: &mut ResolvedBindings,
) -> Cow<'a, NodeRecord> {
    let values = bindings.node_values.remove(occ).unwrap_or_default();
    let styles = bindings.resolved_styles.remove(occ).unwrap_or_default();
    let mut scratch = ResolvedView::default();
    if !styles.is_empty() {
        scratch.bindings.resolved_styles.insert(occ.clone(), styles);
    }
    if !values.is_empty() {
        scratch.bindings.node_values.insert(occ.clone(), values);
    }
    let mut out = materialize_node_bindings(node, occ, None, &scratch);
    for (key, value) in scratch.bindings.node_values.values().flatten() {
        if matches!(value, VariableValue::Color(_))
            && let Some(BindingKeyTarget::Field(field)) = binding_key(key)
            && let Some(token) = colour_token(node, key, field)
        {
            link_token(out.to_mut(), key, field, token);
        }
    }
    out
}

/// Token behind a resolved colour: the winning binding for text colour aliases, else the binding
/// stored under `key`, else the one on the paint itself.
fn colour_token<'a>(node: &'a NodeRecord, key: &str, field: BindingField) -> Option<&'a str> {
    if matches!(
        field,
        BindingField::TextColor | BindingField::TextRunColor(_)
    ) && let Some(token) = effective_binding(&node.variable_bindings.fields, field)
    {
        return Some(token);
    }
    if let Some(token) = node.variable_bindings.fields.get(key) {
        return Some(token);
    }
    let stop_token =
        |paint: &'a Paint, stop: usize| paint_stops(paint).get(stop)?.token_ref.as_deref();
    match field {
        BindingField::Fill(i) => solid_token(node.fills.get(i)?),
        BindingField::Stroke(i) => solid_token(&node.strokes.get(i)?.paint),
        BindingField::FillStop { paint, stop } => stop_token(node.fills.get(paint)?, stop),
        BindingField::StrokeStop { paint, stop } => {
            stop_token(&node.strokes.get(paint)?.paint, stop)
        }
        BindingField::TextColor => node.text.as_ref()?.default_style.color_token.as_deref(),
        BindingField::TextRunColor(i) => {
            let run = node.text.as_ref()?.runs.get(i)?;
            run.style.color_token.as_deref()
        }
        _ => None,
    }
}

/// Stores `token` on the paint `apply_color` wrote; keys must address paints exactly as it does.
fn link_token(node: &mut NodeRecord, key: &str, field: BindingField, token: &str) {
    let indexed = |prefix: &str| key.strip_prefix(prefix).is_some_and(|r| !r.is_empty());
    let link = Some(token.to_owned());
    let is_solid = |paint: &Paint| matches!(paint.kind, PaintKind::Solid { .. });
    match field {
        BindingField::Fill(i) => {
            let paint = if indexed("fills") {
                node.fills.get_mut(i)
            } else {
                node.fills.iter_mut().find(|paint| is_solid(paint))
            };
            set_solid_token(paint, link);
        }
        BindingField::Stroke(i) => {
            let mut paints = node.strokes.iter_mut().map(|stroke| &mut stroke.paint);
            let paint = if indexed("strokes") {
                paints.nth(i)
            } else {
                paints.find(|paint| is_solid(paint))
            };
            set_solid_token(paint, link);
        }
        BindingField::FillStop { paint, stop } => {
            set_stop_token(node.fills.get_mut(paint), stop, link);
        }
        BindingField::StrokeStop { paint, stop } => {
            let stroke = node.strokes.get_mut(paint);
            set_stop_token(stroke.map(|s| &mut s.paint), stop, link);
        }
        BindingField::TextColor => {
            if let Some(text) = &mut node.text {
                text.default_style.color_token = link;
            }
        }
        BindingField::TextRunColor(i) => {
            if let Some(run) = node.text.as_mut().and_then(|text| text.runs.get_mut(i)) {
                run.style.color_token = link;
            }
        }
        _ => {}
    }
}

fn set_solid_token(paint: Option<&mut Paint>, link: Option<String>) {
    if let Some(PaintKind::Solid { token_ref, .. }) = paint.map(|paint| &mut paint.kind) {
        *token_ref = link;
    }
}

fn set_stop_token(paint: Option<&mut Paint>, stop: usize, link: Option<String>) {
    if let Some(
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. },
    ) = paint.map(|paint| &mut paint.kind)
        && let Some(stop) = stops.get_mut(stop)
    {
        stop.token_ref = link;
    }
}

/// Materializing a text style copies its colour but not its token.
fn keep_text_style_token(
    source: &AkDesignDocument,
    raw: &NodeRecord,
    baked: &mut Cow<'_, NodeRecord>,
) {
    if let TextPaintSource::StyleRef(style_ref) = text_paint_source(source, raw)
        && let Some((_, style)) = find_style(source, strip_token_sigil(style_ref))
        && let Some(token) = style
            .text_style
            .as_ref()
            .and_then(|t| t.color_token.as_ref())
        && let Some(text) = &mut baked.to_mut().text
    {
        text.default_style.color_token = Some(token.clone());
    }
}

fn bake_override_paints(
    node: &NodeRecord,
    flat: &BTreeMap<OccurrenceId, ExpandedInstance>,
    bindings: &mut ResolvedBindings,
    baked: &mut Cow<'_, NodeRecord>,
) {
    for index in 0..node.instance_overrides.len() {
        let occ = override_occurrence(&node.id, index);
        let Some(holder) = flat.get(&occ) else {
            continue;
        };
        let resolved = materialize_alone(&holder.effective_node, &occ, bindings).into_owned();
        if let OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) =
            &mut baked.to_mut().instance_overrides[index].value
        {
            *paints = resolved.fills;
        }
    }
}

fn effective_node(view: &ResolvedView, occ: &OccurrenceId, inst: &ExpandedInstance) -> NodeRecord {
    let mut own = ResolvedBindings::default();
    if let Some(values) = view.bindings.node_values.get(occ) {
        own.node_values.insert(occ.clone(), values.clone());
    }
    if let Some(styles) = view.bindings.resolved_styles.get(occ) {
        own.resolved_styles.insert(occ.clone(), styles.clone());
    }
    materialize_alone(&inst.effective_node, occ, &mut own).into_owned()
}

fn drives_auto_layout(key: &str) -> bool {
    use BindingField as F;
    let gaps = [
        F::Gap,
        F::CounterAxisSpacing,
        F::GridRowGap,
        F::GridColumnGap,
    ];
    let sides = [
        F::PaddingTop,
        F::PaddingRight,
        F::PaddingBottom,
        F::PaddingLeft,
    ];
    let mut fields = gaps.into_iter().chain(sides);
    fields.any(|field| binding_covers_field(key, field))
}

fn drives_corners(key: &str) -> bool {
    use BindingField as F;
    let corners = [
        F::CornerRadiusTopLeft,
        F::CornerRadiusTopRight,
        F::CornerRadiusBottomRight,
        F::CornerRadiusBottomLeft,
    ];
    corners
        .iter()
        .any(|field| binding_covers_field(key, *field))
}

fn drives_stroke_weight(key: &str) -> bool {
    use BindingField as F;
    let weights = [
        F::StrokeWeight,
        F::BorderTopWeight,
        F::BorderRightWeight,
        F::BorderBottomWeight,
        F::BorderLeftWeight,
    ];
    weights
        .iter()
        .any(|field| binding_covers_field(key, *field))
}

/// A value copied from the component keeps its token, or it would read as the instance's own literal.
fn copy_tokens(out: &mut NodeRecord, effective: &NodeRecord, drives: fn(&str) -> bool) {
    let bound = effective.variable_bindings.fields.iter();
    for (key, token) in bound.filter(|(key, _)| drives(key)) {
        let fields = &mut out.variable_bindings.fields;
        fields.entry(key.clone()).or_insert_with(|| token.clone());
    }
}

/// Completes a baked instance from its rendered definition: values its own bindings touched, and auto-layout.
fn adopt_definition(raw: &NodeRecord, baked: &mut Cow<'_, NodeRecord>, effective: &NodeRecord) {
    let binds = |covers: fn(&str) -> bool| raw.variable_bindings.fields.keys().any(|k| covers(k));
    // One bound corner or paint must not turn the untouched rest into literals that hide the component's.
    if baked.corner_radii != raw.corner_radii {
        let out = baked.to_mut();
        out.corner_radii = effective.corner_radii;
        copy_tokens(out, effective, drives_corners);
    }
    if raw.fills.is_empty() && (!baked.fills.is_empty() || binds(is_fill_binding_field)) {
        baked.to_mut().fills.clone_from(&effective.fills);
    }
    if raw.strokes.is_empty() && (!baked.strokes.is_empty() || binds(is_stroke_binding_field)) {
        let out = baked.to_mut();
        out.strokes.clone_from(&effective.strokes);
        out.stroke_weights = effective.stroke_weights;
        copy_tokens(out, effective, drives_stroke_weight);
    }

    if !is_auto_layout(effective) {
        return;
    }
    let out = baked.to_mut();
    out.layout_sizing_h = effective.layout_sizing_h;
    out.layout_sizing_v = effective.layout_sizing_v;
    if !states_no_layout_mode(raw) {
        return;
    }
    out.auto_layout.clone_from(&effective.auto_layout);
    copy_tokens(out, effective, drives_auto_layout);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::engine::cache::{
        compute_invalidation_closure, view_covers_roots, with_transient_components,
    };
    use crate::engine::{DesignEngine, resolve_document_view};
    use crate::ir::{ColorRgba, ParseMode, SizingMode, SourceId};
    use crate::kiwi::import_fig;
    use crate::lang::AkDesignParser;
    use crate::limits::DesignLimits;
    use crate::linker::{link_project, load_project_graph};
    use crate::text_icons::CosmicTextShaper;

    const TOKENS: &str = r##"  tokens "T" modes=[light, dark] {
    color ink = #ff0000 dark=#00ff00
    space pad = 12
    radius r = 20
  }
"##;

    struct Case {
        dir: tempfile::TempDir,
        doc: AkDesignDocument,
    }

    fn case(body: &str) -> Case {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = format!("design \"D\" version=1 {{\n{TOKENS}{body}\n}}\n");
        std::fs::write(dir.path().join("doc.akdesign"), source).expect("write");
        let engine = DesignEngine::new(dir.path()).expect("engine");
        let parser = AkDesignParser::new();
        let graph = load_project_graph(
            engine.fs(),
            &parser,
            "doc.akdesign",
            ParseMode::LosslessImport,
        )
        .expect("graph");
        let doc = link_project(graph).expect("link").document;
        Case { dir, doc }
    }

    fn view(doc: &AkDesignDocument) -> ResolvedView {
        let shaper = CosmicTextShaper::new();
        resolve_document_view(doc, None, None, &shaper, &DesignLimits::default()).expect("resolve")
    }

    fn bake(doc: &AkDesignDocument) -> (AkDesignDocument, Vec<CapabilityDiagnostic>) {
        let invalidation = compute_invalidation_closure(doc, None, None);
        let (source, _) = with_transient_components(doc, &invalidation);
        let resolved = view(&source);
        let mut out = Cow::Borrowed(source.as_ref());
        let mut diagnostics = Vec::new();
        let ctx = BakeContext {
            source: &source,
            resolved: &resolved,
            invalidation: &invalidation,
            overlay: None,
        };
        bake_document(&mut out, &ctx, &mut diagnostics).expect("bake");
        (out.into_owned(), diagnostics)
    }

    fn reimport(case: &Case) -> AkDesignDocument {
        let engine = DesignEngine::new(case.dir.path()).expect("engine");
        let artifact = engine
            .compile_to_fig("doc.akdesign", None, None)
            .expect("compile");
        let bytes = std::fs::read(case.dir.path().join(artifact.path)).expect("artifact");
        import_fig(&bytes).expect("import").0
    }

    fn by_source<'a>(doc: &'a AkDesignDocument, id: &str) -> &'a NodeRecord {
        let source = SourceId::new(id).expect("source id");
        doc.nodes
            .get(&NodeId::new(id))
            .or_else(|| {
                doc.nodes
                    .values()
                    .find(|n| n.source_id.as_ref() == Some(&source))
            })
            .unwrap_or_else(|| panic!("no node `{id}`"))
    }

    fn rgb(hex: &str) -> ColorRgba {
        ColorRgba::from_hex(hex).expect("hex")
    }

    fn assert_solid(paint: &Paint, hex: &str, token: &str) {
        let PaintKind::Solid { color, token_ref } = &paint.kind else {
            panic!("not solid: {paint:?}");
        };
        assert_eq!(*color, rgb(hex));
        assert!(
            token_ref.as_deref().is_some_and(|t| t.ends_with(token)),
            "{token_ref:?}"
        );
    }

    #[test]
    fn literal_instance_radius_beats_component_token() {
        let case = case(
            r##"  component "C" id="c" w=80 h=40 radius=$r fill=#0000ff
  artboard "S" id="s" w=300 h=200 {
    instance id="sharp" component="c" radius=8
    instance id="round" component="c"
  }"##,
        );
        let (baked, _) = bake(&case.doc);
        assert_eq!(by_source(&baked, "c").corner_radii.top_left, 20.0);
        assert_eq!(by_source(&baked, "sharp").corner_radii.top_left, 8.0);
        assert_eq!(by_source(&baked, "round").corner_radii.top_left, 0.0);
    }

    #[test]
    fn partly_bound_instance_keeps_the_component_corners_and_paint_list() {
        let case = case(
            r##"  component "C" id="c" w=80 h=40 radius=6 stroke=#0000ff stroke-width=3 {
    fill linear(#ffffff 0, #000000 1)
    fill #0000ff
  }
  artboard "S" id="s" w=300 h=200 {
    instance id="i" component="c" {
      bind top_left_radius $r
      bind fill $ink
      bind stroke $ink
    }
  }"##,
        );
        let (baked, _) = bake(&case.doc);
        let inst = by_source(&baked, "i");
        let r = inst.corner_radii;
        assert_eq!([r.top_left, r.top_right, r.bottom_left], [20.0, 6.0, 6.0]);
        assert_eq!(inst.fills.len(), 2, "{:?}", inst.fills);
        assert_solid(&inst.fills[1], "#ff0000", "ink");
        assert_eq!(inst.strokes[0].weight, 3.0);
        assert_solid(&inst.strokes[0].paint, "#ff0000", "ink");
    }

    #[test]
    fn baked_paints_keep_their_token() {
        let case = case(
            r##"  styles {
    paint brand fill=$ink
    text body font="Inter" size=18 color=$ink
  }
  component "C" id="c" w=80 h=40 fill=#0000ff {
    rect "R" id="c.r" w=10 h=10 fill=#0000ff
  }
  artboard "S" id="s" w=300 h=200 {
    text "a" id="bound" { bind fill $ink }
    text "b" id="colored" color=$ink
    text "c" id="filled" fill=$ink
    text "d" id="styled" fill=@brand
    text "e" id="typed" style=@body
    rect "R" id="rect" w=10 h=10 fill=$ink
    instance id="i" component="c" {
      override "c.r" fill=$ink
    }
  }"##,
        );
        let (baked, diagnostics) = bake(&case.doc);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        for id in ["bound", "filled", "styled", "rect"] {
            assert_solid(&by_source(&baked, id).fills[0], "#ff0000", "ink");
        }
        for id in ["colored", "typed"] {
            let style = &by_source(&baked, id)
                .text
                .as_ref()
                .expect("text")
                .default_style;
            assert_eq!(style.color, Some(rgb("#ff0000")), "{id}");
            assert!(
                style
                    .color_token
                    .as_deref()
                    .is_some_and(|t| t.ends_with("ink"))
            );
        }
        let OverrideValue::Fills(paints) = &by_source(&baked, "i").instance_overrides[0].value
        else {
            panic!("fills override expected");
        };
        assert_solid(&paints[0], "#ff0000", "ink");
        assert_solid(&baked.styles["brand"].paints[0], "#ff0000", "ink");

        let imported = reimport(&case);
        for id in ["bound", "colored", "filled", "styled", "typed"] {
            let node = by_source(&imported, id);
            assert_solid(&node.fills[0], "#ff0000", "ink");
            crate::ir::check_text_fill_color_conflict(&imported, node).expect("no disagreement");
        }
    }

    #[test]
    fn slot_fill_and_nested_instances_adopt_their_definition_layout() {
        let case = case(
            r##"  component "Chip" id="chip" w=hug h=hug layout=row p=$pad {
    rect "R" id="chip.r" w=30 h=10 fill=#0000ff
  }
  component "Holder" id="holder" w=hug h=hug layout=column p=5 {
    instance id="inner" component="chip"
    slot "body"
  }
  artboard "S" id="s" w=300 h=200 {
    instance id="outer" component="holder" {
      override "inner" size=[200, 100]
      slot "body" {
        instance id="fill" component="chip"
      }
    }
  }"##,
        );
        let (baked, diagnostics) = bake(&case.doc);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let fill = by_source(&baked, "fill");
        let layout = fill.auto_layout.as_ref().expect("layout");
        assert_eq!(
            (layout.mode, layout.padding.left),
            (LayoutMode::Horizontal, 12.0)
        );
        assert_eq!(fill.layout_sizing_h, SizingMode::Hug);
        assert!(fill.variable_bindings.fields.contains_key("padding"));
        let inner = by_source(&baked, "inner");
        assert_eq!((inner.layout_sizing_h, inner.width), (SizingMode::Hug, 0.0));
        let outer = by_source(&baked, "outer")
            .auto_layout
            .as_ref()
            .expect("layout");
        assert_eq!(
            (outer.mode, outer.padding.left),
            (LayoutMode::Vertical, 5.0)
        );
    }

    #[test]
    fn variant_layout_partial_layout_and_explicit_none() {
        let case = case(
            r##"  component-set "Btn" id="btn" {
    component "size=sm" id="sm" w=hug h=hug layout=row p=4 {
      rect "R" id="sm.r" w=30 h=10 fill=#0000ff
    }
    component "size=lg" id="lg" w=hug h=hug layout=column p=24 {
      rect "R" id="lg.r" w=30 h=10 fill=#0000ff
    }
  }
  artboard "S" id="s" w=300 h=200 {
    instance id="large" component="btn" { override "size" = "lg" }
    instance id="small" component="btn" pl=9
    instance id="none" component="btn" layout=none
  }"##,
        );
        let (baked, _) = bake(&case.doc);
        let layout = |id: &str| by_source(&baked, id).auto_layout.clone().expect("layout");
        assert_eq!(layout("large").mode, LayoutMode::Vertical);
        assert_eq!(layout("large").padding.left, 24.0);
        let small = layout("small");
        assert_eq!(small.mode, LayoutMode::Horizontal);
        assert_eq!((small.padding.left, small.padding.right), (9.0, 4.0));
        assert_eq!(layout("none"), AutoLayout::default());

        let imported = reimport(&case);
        let large = by_source(&imported, "large");
        assert_eq!(large.layout_sizing_v, SizingMode::Hug);
        assert_eq!(
            large.auto_layout.as_ref().expect("layout").padding.top,
            24.0
        );
    }

    #[test]
    fn untouched_preserved_nodes_are_not_baked() {
        let case = case(
            r##"  component "C" id="c" w=hug h=hug layout=row p=$pad {
    rect "R" id="c.r" w=30 h=10 fill=$ink
  }
  page "P" id="p" {
    artboard "S" id="s" w=300 h=200 {
      rect "Near" id="near" w=10 h=10 fill=$ink
      rect "Far" id="far" w=10 h=10 fill=$ink
    }
  }"##,
        );
        let mut doc = reimport(&case);
        // A colour no bake would write shows which nodes were touched.
        for node in doc.nodes.values_mut() {
            for paint in &mut node.fills {
                if let PaintKind::Solid { color, .. } = &mut paint.kind {
                    *color = rgb("#123456");
                }
            }
        }
        let near = by_source(&doc, "near").id.clone();
        let invalidation = InvalidationReport {
            invalidated_nodes: BTreeSet::from([near.clone()]),
            ..InvalidationReport::default()
        };
        let (source, roots) = with_transient_components(&doc, &invalidation);
        assert!(roots.is_empty(), "untouched master was laid out: {roots:?}");
        assert!(matches!(source, Cow::Borrowed(_)));
        let resolved = view(&doc);
        let ctx = BakeContext {
            source: &doc,
            resolved: &resolved,
            invalidation: &invalidation,
            overlay: None,
        };
        let mut out = Cow::Borrowed(&doc);
        bake_document(&mut out, &ctx, &mut Vec::new()).expect("bake");
        assert_solid(&out.nodes[&near].fills[0], "#ff0000", "ink");
        for (id, node) in &doc.nodes {
            assert!(*id == near || out.nodes[id] == *node, "`{id}` was modified");
        }
        assert_eq!(out.styles, doc.styles);

        let master = by_source(&doc, "c.r").id.clone();
        let edited = InvalidationReport {
            invalidated_nodes: BTreeSet::from([master]),
            ..InvalidationReport::default()
        };
        let (_, roots) = with_transient_components(&doc, &edited);
        assert_eq!(roots, [by_source(&doc, "c").id.clone()]);
    }

    #[test]
    fn unplaced_roots_exclude_placed_masters_and_never_repeat() {
        let case = case(
            r##"  component "Loose" id="loose" w=10 h=10
  component-set "Set" id="set" {
    component "a=1" id="set.a" w=10 h=10
  }
  page "P" id="p" {
    artboard "S" id="s" w=300 h=200 {
      component "Placed" id="placed" w=10 h=10
    }
  }"##,
        );
        let invalidation = compute_invalidation_closure(&case.doc, None, None);
        let (once, roots) = with_transient_components(&case.doc, &invalidation);
        let mut ids: Vec<&str> = roots.iter().map(NodeId::as_str).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["loose", "set"]);
        assert!(!view_covers_roots(&view(&case.doc), &roots));
        assert!(view_covers_roots(&view(&once), &roots));

        let (twice, added) = with_transient_components(&once, &invalidation);
        assert!(added.is_empty());
        assert_eq!(
            twice.pages.iter().filter(|p| is_internal_page(p)).count(),
            1
        );

        let mut pageless = case.doc.clone();
        pageless.pages.clear();
        assert!(
            with_transient_components(&pageless, &invalidation)
                .1
                .is_empty()
        );
    }

    #[test]
    fn instance_without_definition_occurrence_is_reported() {
        let case = case(
            r##"  component "C" id="c" w=hug h=hug layout=row p=4
  artboard "S" id="s" w=300 h=200 {
    instance id="i" component="c"
  }"##,
        );
        let invalidation = compute_invalidation_closure(&case.doc, None, None);
        let resolved = ResolvedView::default();
        let ctx = BakeContext {
            source: &case.doc,
            resolved: &resolved,
            invalidation: &invalidation,
            overlay: None,
        };
        let mut diagnostics = Vec::new();
        bake_document(&mut Cow::Borrowed(&case.doc), &ctx, &mut diagnostics).expect("bake");
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(diagnostics[0].code, "InstanceLayoutNotBaked");
        assert_eq!(diagnostics[0].node_id.as_deref(), Some("i"));
    }
}
