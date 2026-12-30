use std::collections::BTreeMap;

use crate::engine::resolve::resolve_document_view;
use crate::ir::{
    AkDesignDocument, BlendMode, ColorRgba, EmojiSource, FoundNode, NodeId, NodeKind, NodeRecord,
    PageMeta, Paint, PaintKind, SourceId, SourceSpan, scoped_id,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::raster::display_list::{
    MAX_FRAME_METADATA_BYTES, NodeNotes, RecordInputs, record_node_frame,
};
use crate::raster::resolve_standalone_target;
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

#[test]
fn scoped_ids_without_provenance_resolve_and_record_exact_source_spans() {
    // Mirrors post-kiwi `.fig` import: scoped NodeIds + local source_ids + provenance: None.
    let home_id = scoped_id("header", "screens/home.akd");
    let settings_id = scoped_id("header", "screens/settings.akd");
    let page_id = NodeId::new("page.main");

    let make_rect = |id: &NodeId, r: f32, g: f32| NodeRecord {
        id: id.clone(),
        source_id: Some(SourceId::new("header").expect("sid")),
        kind: NodeKind::Rectangle,
        name: "Header".to_owned(),
        width: 100.0,
        height: 50.0,
        fills: vec![Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: ColorRgba {
                    r,
                    g,
                    b: 0.0,
                    a: 1.0,
                },
                token_ref: None,
            },
        }],
        ..NodeRecord::default()
    };

    let mut nodes = BTreeMap::new();
    nodes.insert(home_id.clone(), make_rect(&home_id, 1.0, 0.0));
    nodes.insert(settings_id.clone(), make_rect(&settings_id, 0.0, 1.0));
    let doc = AkDesignDocument {
        pages: vec![PageMeta {
            id: page_id,
            name: "Main".to_owned(),
            root_children: vec![home_id.clone(), settings_id.clone()],
            ..PageMeta::default()
        }],
        nodes,
        provenance: None,
        ..AkDesignDocument::default()
    };

    assert_eq!(
        doc.find_node("screens/home.akd#header"),
        FoundNode::One(home_id.clone())
    );
    assert_eq!(
        doc.find_node("screens/settings.akd#header"),
        FoundNode::One(settings_id.clone())
    );
    assert_eq!(
        doc.find_node("header"),
        FoundNode::Many(vec![
            "screens/home.akd#header".to_owned(),
            "screens/settings.akd#header".to_owned(),
        ])
    );

    let shaper = CosmicTextShaper::new();
    let limits = DesignLimits::default();
    let resolved = resolve_document_view(&doc, None, None, &shaper, &limits).expect("resolve");

    let mut linked_sources = BTreeMap::new();
    linked_sources.insert(
        home_id.clone(),
        SourceSpan {
            file: "screens/home.akd".to_owned(),
            start_byte: 10,
            end_byte: 50,
            line: 5,
            col: 5,
        },
    );
    linked_sources.insert(
        settings_id.clone(),
        SourceSpan {
            file: "screens/settings.akd".to_owned(),
            start_byte: 20,
            end_byte: 60,
            line: 9,
            col: 5,
        },
    );

    let icons = LucideIconResolver::new();
    let notes = NodeNotes::Details {
        sources: Some(&linked_sources),
    };
    let budget = RequestMemoryBudget::default();
    let metadata = RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES);
    let make_inputs = || RecordInputs {
        doc: &doc,
        resolved: &resolved,
        shaper: &shaper,
        icons: &icons,
        prepared: None,
        cosmic_shaper: Some(&shaper),
        limits,
        budget: budget.clone(),
        emoji: EmojiSource::default(),
        font_dirs: &[],
    };

    let home_target = resolve_standalone_target(&doc, &resolved, &home_id).expect("home target");
    let (home_list, _) =
        record_node_frame(make_inputs(), &home_target, None, None, notes, &metadata)
            .expect("record home");
    assert_eq!(home_list.nodes()[0].node_id, home_id);
    assert_eq!(
        home_list.node_details()[0].source.as_ref(),
        linked_sources.get(&home_id)
    );

    let settings_target =
        resolve_standalone_target(&doc, &resolved, &settings_id).expect("settings target");
    let (settings_list, _) = record_node_frame(
        make_inputs(),
        &settings_target,
        None,
        None,
        notes,
        &metadata,
    )
    .expect("record settings");
    assert_eq!(settings_list.nodes()[0].node_id, settings_id);
    assert_eq!(
        settings_list.node_details()[0].source.as_ref(),
        linked_sources.get(&settings_id)
    );
}
