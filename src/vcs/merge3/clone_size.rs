//! Memory estimate for the document copies a merge works on.

use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, Effect, InstanceOverride, NodeId, OverrideValue, PageMeta, Paint, Stroke,
    TextRun, VariableMode, VariableValue, VertexStyle,
};

fn mb<K, V>(m: &BTreeMap<K, V>) -> usize {
    let e = std::mem::size_of::<(K, V)>() + 64;
    usize::from(!m.is_empty()).saturating_mul(640usize.saturating_add(m.len().saturating_mul(e)))
}

/// Estimates the heap bytes a clone of `doc` takes.
pub(super) fn estimate_document_clone_bytes(doc: &AkDesignDocument) -> usize {
    use std::mem::size_of as sz;
    let opt = |o: &Option<String>| o.as_ref().map_or(0, String::len);
    let oid = |o: &Option<NodeId>| o.as_ref().map_or(0, |id| id.as_str().len());
    let nid = |v: &[NodeId]| {
        std::mem::size_of_val(v) + v.iter().map(|id| id.as_str().len()).sum::<usize>()
    };
    let sv = |a: &[String]| std::mem::size_of_val(a) + a.iter().map(String::len).sum::<usize>();
    let sm = |m: &BTreeMap<String, String>| {
        m.iter()
            .fold(mb(m), |a, (k, v)| a.saturating_add(k.len() + v.len()))
    };
    let mut t = doc.name.len() + doc.pages.len() * sz::<PageMeta>();
    let mut add = |x: usize| t = t.saturating_add(x);
    for p in &doc.pages {
        add(p.id.as_str().len() + p.name.len() + nid(&p.root_children));
    }
    add(mb(&doc.nodes) + mb(&doc.collections) + mb(&doc.styles) + mb(&doc.code_connect));
    for (id, n) in &doc.nodes {
        add(id.as_str().len() + n.id.as_str().len() + n.name.len() + n.order_key.len());
        add(nid(&n.children)
            + n.source_id.as_ref().map_or(0, |s| s.as_str().len())
            + oid(&n.parent));
        add(oid(&n.component_id) + opt(&n.icon_name) + opt(&n.image_asset) + opt(&n.slot_name));
        add(n.fills.len() * sz::<Paint>()
            + n.strokes.len() * sz::<Stroke>()
            + n.effects.len() * sz::<Effect>()
            + n.export_presets.len() * sz::<crate::ir::ExportPreset>()
            + mb(&n.component_props));
        add(n.instance_overrides.len() * sz::<InstanceOverride>()
            + sm(&n.style_refs)
            + sm(&n.variable_bindings.fields)
            + sm(&n.pinned_modes)
            + sm(&n.component_prop_refs));
        if let Some(tx) = &n.text {
            let f = &tx.default_style.font;
            add(tx.content.len()
                + f.family.len()
                + f.style.len()
                + tx.runs.len() * sz::<TextRun>());
        }
        if let Some(v) = &n.vector {
            let b = (v.fill_geometry_blobs.len() + v.stroke_geometry_blobs.len()) * 4;
            let p = sv(&v.path_commands) + sv(&v.path_winding_rules) + sv(&v.stroke_path_commands);
            add(opt(&v.winding_rule)
                + b
                + p
                + sv(&v.baked_stroke_paths)
                + sv(&v.baked_stroke_windings)
                + sv(&v.outline)
                + v.vertex_styles.len() * sz::<VertexStyle>());
        }
        for (k, p) in &n.component_props {
            add(k.len()
                + p.name.len()
                + p.default_value.estimated_heap_bytes()
                + sv(&p.variant_options));
        }
        for ov in &n.instance_overrides {
            add(ov.target_path.len());
            match &ov.value {
                OverrideValue::Text(s) | OverrideValue::Icon(s) | OverrideValue::ImageAsset(s) => {
                    add(s.len())
                }
                OverrideValue::ComponentSwap(id) => add(id.as_str().len()),
                OverrideValue::Fills(ps) | OverrideValue::StrokePaints(ps) => {
                    add(ps.len() * sz::<Paint>())
                }
                OverrideValue::Property(pv) => add(pv.estimated_heap_bytes()),
                OverrideValue::Layer(layer) => add(layer.heap_bytes()),
                OverrideValue::Visible(_)
                | OverrideValue::Opacity(_)
                | OverrideValue::Size { .. } => {}
            }
        }
    }
    for (k, col) in &doc.collections {
        add(k.len() + col.name.len() + col.default_mode.len() + mb(&col.variables));
        add(col.modes.len() * sz::<VariableMode>());
        for m in &col.modes {
            add(m.id.len() + m.name.len());
        }
        for (vk, v) in &col.variables {
            add(vk.len() + v.name.len() + opt(&v.description) + mb(&v.values_by_mode));
            for (mk, mv) in &v.values_by_mode {
                let x = match mv {
                    VariableValue::String(s) => s.len(),
                    VariableValue::Alias { collection, name } => collection.len() + name.len(),
                    _ => 0,
                };
                add(mk.len() + x);
            }
        }
    }
    for (k, s) in &doc.styles {
        let tf = s
            .text_style
            .as_ref()
            .map_or(0, |ts| ts.font.family.len() + ts.font.style.len());
        add(k.len()
            + s.name.len()
            + tf
            + s.paints.len() * sz::<Paint>()
            + s.effects.len() * sz::<Effect>());
    }
    for (k, e) in &doc.code_connect {
        add(k.len() + e.node_id.len() + e.source.len() + e.component_name.len() + sm(&e.prop_map));
    }
    if let Some(p) = &doc.provenance {
        add(opt(&p.root_manifest) + sm(&p.module_files) + mb(&p.node_sources));
        add(p
            .node_sources
            .keys()
            .map(|id| id.as_str().len())
            .sum::<usize>());
    }
    t
}
