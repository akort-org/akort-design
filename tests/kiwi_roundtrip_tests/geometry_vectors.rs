use std::collections::BTreeSet;

use akort_design::ir::{
    AkDesignDocument, AssetStore, AutoLayout, CompiledGeometry, GridPlacement, GridTrack,
    LayoutBox, LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId, PageMeta,
    PreparedRenderData, SourceId, Transform2D,
};
use akort_design::kiwi::KiwiFigCompiler;
use akort_design::layout::transform_point_2d;
use akort_design::traits::FigCompiler;

use crate::common::{
    assert_corners_match_wire_and_layout, decode_fig_message_parts, extract_wire_transform,
};

#[test]
fn edited_geometry_parent_relative_transforms_flips_and_grid_roundtrip() {
    let compiler = KiwiFigCompiler::new();
    let page_id = NodeId::new("page-geom");
    let parent_id = NodeId::new("frame.parent");
    let mid_id = NodeId::new("frame.mid");
    let child_id = NodeId::new("frame.child");
    let sparse_gc_id = NodeId::new("frame.sparse-gc");
    let flip_x_only_id = NodeId::new("shape.flip-x");
    let flip_y_only_id = NodeId::new("shape.flip-y");
    let both_flips_id = NodeId::new("shape.both-flips");
    let rot_fx_id = NodeId::new("shape.rot-fx");
    let rot_fy_id = NodeId::new("shape.rot-fy");
    let grid_id = NodeId::new("grid.board");
    let grid_item_id = NodeId::new("grid.item");

    let mut doc = AkDesignDocument {
        name: "Geometry and Grid".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background: None,
            root_children: vec![
                parent_id.clone(),
                flip_x_only_id.clone(),
                flip_y_only_id.clone(),
                both_flips_id.clone(),
                rot_fx_id.clone(),
                rot_fy_id.clone(),
                grid_id.clone(),
            ],
        }],
        ..Default::default()
    };

    doc.nodes.insert(
        parent_id.clone(),
        NodeRecord {
            id: parent_id.clone(),
            source_id: Some(SourceId::new("frame.parent").expect("sid")),
            parent: Some(page_id.clone()),
            children: vec![child_id.clone(), mid_id.clone()],
            kind: NodeKind::Frame,
            name: "Parent".to_owned(),
            width: 300.0,
            height: 200.0,
            ..Default::default()
        },
    );
    doc.nodes.insert(
        child_id.clone(),
        NodeRecord {
            id: child_id.clone(),
            source_id: Some(SourceId::new("frame.child").expect("sid")),
            parent: Some(parent_id.clone()),
            kind: NodeKind::Rectangle,
            name: "Child".to_owned(),
            width: 80.0,
            height: 40.0,
            ..Default::default()
        },
    );
    doc.nodes.insert(
        mid_id.clone(),
        NodeRecord {
            id: mid_id.clone(),
            source_id: Some(SourceId::new("frame.mid").expect("sid")),
            parent: Some(parent_id.clone()),
            children: vec![sparse_gc_id.clone()],
            kind: NodeKind::Frame,
            name: "Mid".to_owned(),
            width: 150.0,
            height: 100.0,
            transform: Transform2D {
                m02: 20.0,
                m12: 10.0,
                ..Transform2D::identity()
            },
            ..Default::default()
        },
    );
    doc.nodes.insert(
        sparse_gc_id.clone(),
        NodeRecord {
            id: sparse_gc_id.clone(),
            source_id: Some(SourceId::new("frame.sparse-gc").expect("sid")),
            parent: Some(mid_id.clone()),
            kind: NodeKind::Rectangle,
            name: "SparseGrandchild".to_owned(),
            width: 40.0,
            height: 20.0,
            ..Default::default()
        },
    );
    let flip_x_node = NodeRecord {
        id: flip_x_only_id.clone(),
        source_id: Some(SourceId::new("shape.flip-x").expect("sid")),
        parent: Some(page_id.clone()),
        kind: NodeKind::Rectangle,
        name: "FlipXOnly".to_owned(),
        width: 60.0,
        height: 40.0,
        transform: Transform2D {
            m02: 20.0,
            m12: 30.0,
            ..Transform2D::identity()
        },
        rotation: 0.0,
        flip_x: true,
        flip_y: false,
        ..Default::default()
    };
    let flip_y_node = NodeRecord {
        id: flip_y_only_id.clone(),
        source_id: Some(SourceId::new("shape.flip-y").expect("sid")),
        parent: Some(page_id.clone()),
        kind: NodeKind::Rectangle,
        name: "FlipYOnly".to_owned(),
        width: 60.0,
        height: 40.0,
        transform: Transform2D {
            m02: 20.0,
            m12: 30.0,
            ..Transform2D::identity()
        },
        rotation: 0.0,
        flip_x: false,
        flip_y: true,
        ..Default::default()
    };
    let both_flips_node = NodeRecord {
        id: both_flips_id.clone(),
        source_id: Some(SourceId::new("shape.both-flips").expect("sid")),
        parent: Some(page_id.clone()),
        kind: NodeKind::Rectangle,
        name: "BothFlipsRot".to_owned(),
        width: 60.0,
        height: 40.0,
        transform: Transform2D {
            m02: 50.0,
            m12: 60.0,
            ..Transform2D::identity()
        },
        rotation: 15.0,
        flip_x: true,
        flip_y: true,
        ..Default::default()
    };
    let rot_fx_node = NodeRecord {
        id: rot_fx_id.clone(),
        source_id: Some(SourceId::new("shape.rot-fx").expect("sid")),
        parent: Some(page_id.clone()),
        kind: NodeKind::Rectangle,
        name: "RotFlipX".to_owned(),
        width: 60.0,
        height: 40.0,
        transform: Transform2D {
            m02: 15.0,
            m12: 25.0,
            ..Transform2D::identity()
        },
        rotation: 30.0,
        flip_x: true,
        flip_y: false,
        ..Default::default()
    };
    let rot_fy_node = NodeRecord {
        id: rot_fy_id.clone(),
        source_id: Some(SourceId::new("shape.rot-fy").expect("sid")),
        parent: Some(page_id.clone()),
        kind: NodeKind::Rectangle,
        name: "RotFlipY".to_owned(),
        width: 60.0,
        height: 40.0,
        transform: Transform2D {
            m02: 90.0,
            m12: 45.0,
            ..Transform2D::identity()
        },
        rotation: 20.0,
        flip_x: false,
        flip_y: true,
        ..Default::default()
    };
    doc.nodes
        .insert(flip_x_only_id.clone(), flip_x_node.clone());
    doc.nodes
        .insert(flip_y_only_id.clone(), flip_y_node.clone());
    doc.nodes
        .insert(both_flips_id.clone(), both_flips_node.clone());
    doc.nodes.insert(rot_fx_id.clone(), rot_fx_node.clone());
    doc.nodes.insert(rot_fy_id.clone(), rot_fy_node.clone());
    doc.nodes.insert(
        grid_id.clone(),
        NodeRecord {
            id: grid_id.clone(),
            source_id: Some(SourceId::new("grid.board").expect("sid")),
            parent: Some(page_id),
            children: vec![grid_item_id.clone()],
            kind: NodeKind::Frame,
            name: "GridBoard".to_owned(),
            width: 400.0,
            height: 200.0,
            auto_layout: Some(AutoLayout {
                mode: LayoutMode::Grid,
                gap: 12.0,
                counter_axis_spacing: Some(20.0),
                grid_columns: vec![
                    GridTrack::Fixed(120.0),
                    GridTrack::Fr(1.0),
                    GridTrack::Auto,
                    GridTrack::Hug,
                ],
                grid_rows: vec![GridTrack::Fixed(48.0), GridTrack::Fr(2.0)],
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    doc.nodes.insert(
        grid_item_id.clone(),
        NodeRecord {
            id: grid_item_id.clone(),
            source_id: Some(SourceId::new("grid.item").expect("sid")),
            parent: Some(grid_id.clone()),
            kind: NodeKind::Rectangle,
            name: "GridItem".to_owned(),
            width: 100.0,
            height: 48.0,
            grid_placement: Some(GridPlacement {
                row: Some(2),
                col: Some(3),
                row_span: 1,
                col_span: 2,
                ..GridPlacement::default()
            }),
            ..Default::default()
        },
    );

    let parent_occ = OccurrenceId::new(parent_id.as_str());
    let child_occ = parent_occ.child(child_id.as_str());
    let mid_occ = parent_occ.child(mid_id.as_str());
    let sparse_gc_occ = mid_occ.child(sparse_gc_id.as_str());
    // Intentionally omit `mid_occ` from `prepared.geometries` to verify sparse parent origin accumulation.
    let mut prepared = PreparedRenderData {
        invalidated_nodes: BTreeSet::from([
            parent_id.clone(),
            child_id.clone(),
            sparse_gc_id.clone(),
        ]),
        ..Default::default()
    };
    prepared.geometries.insert(
        parent_occ.clone(),
        CompiledGeometry {
            node_id: parent_occ,
            layout: LayoutBox {
                x: 100.0,
                y: 50.0,
                width: 300.0,
                height: 200.0,
                render_x: 100.0,
                render_y: 50.0,
                render_width: 300.0,
                render_height: 200.0,
            },
            derived_text: None,
        },
    );
    prepared.geometries.insert(
        child_occ.clone(),
        CompiledGeometry {
            node_id: child_occ,
            layout: LayoutBox {
                x: 130.0,
                y: 85.0,
                width: 80.0,
                height: 40.0,
                render_x: 130.0,
                render_y: 85.0,
                render_width: 80.0,
                render_height: 40.0,
            },
            derived_text: None,
        },
    );
    prepared.geometries.insert(
        sparse_gc_occ.clone(),
        CompiledGeometry {
            node_id: sparse_gc_occ,
            layout: LayoutBox {
                x: 135.0,
                y: 80.0,
                width: 40.0,
                height: 20.0,
                render_x: 135.0,
                render_y: 80.0,
                render_width: 40.0,
                render_height: 20.0,
            },
            derived_text: None,
        },
    );

    let fig1 = compiler
        .compile_fig(&doc, &AssetStore::new(), Some(&prepared))
        .expect("compile geometry & grid");
    let (wire_ncs, _) = decode_fig_message_parts(&fig1);
    let (mut rt1, _) = compiler.import_fig(&fig1).expect("import geometry & grid");

    // 1. Parent-relative coordinates (direct and sparse PreparedRenderData ancestor accumulation)
    let rt_parent = &rt1.nodes[&parent_id];
    let rt_child = &rt1.nodes[&child_id];
    let rt_sparse_gc = &rt1.nodes[&sparse_gc_id];
    assert!((rt_parent.transform.m02 - 100.0).abs() < 1e-3);
    assert!((rt_parent.transform.m12 - 50.0).abs() < 1e-3);
    assert!((rt_child.transform.m02 - 30.0).abs() < 1e-3);
    assert!((rt_child.transform.m12 - 35.0).abs() < 1e-3);
    assert!(
        (rt_sparse_gc.transform.m02 - 15.0).abs() < 1e-3
            && (rt_sparse_gc.transform.m12 - 20.0).abs() < 1e-3,
        "sparse PreparedRenderData must accumulate intermediate parent origin (100+20, 50+10)"
    );

    // 2. Transform/rotation/flip 4-corner alignment across wire, bounds.rs, and raster semantics
    let wire_by_name = |name: &str| {
        let nc = wire_ncs
            .values()
            .flatten()
            .find(|nc| nc.get("name").and_then(serde_json::Value::as_str) == Some(name))
            .unwrap_or_else(|| panic!("missing wire NC `{name}`"));
        extract_wire_transform(nc)
    };
    let wire_fx_only = wire_by_name("FlipXOnly");
    let wire_fy_only = wire_by_name("FlipYOnly");
    // Pure horizontal flip must keep box over [20, 80], not [-40, 20].
    let (fx0_x, fx0_y) = transform_point_2d(wire_fx_only, 0.0, 0.0);
    let (fx1_x, fx1_y) = transform_point_2d(wire_fx_only, 60.0, 40.0);
    assert!((fx0_x - 80.0).abs() < 1e-3 && (fx0_y - 30.0).abs() < 1e-3);
    assert!((fx1_x - 20.0).abs() < 1e-3 && (fx1_y - 70.0).abs() < 1e-3);
    // Pure vertical flip must keep box over [30, 70], not [-10, 30].
    let (fy0_x, fy0_y) = transform_point_2d(wire_fy_only, 0.0, 0.0);
    let (fy1_x, fy1_y) = transform_point_2d(wire_fy_only, 60.0, 40.0);
    assert!((fy0_x - 20.0).abs() < 1e-3 && (fy0_y - 70.0).abs() < 1e-3);
    assert!((fy1_x - 80.0).abs() < 1e-3 && (fy1_y - 30.0).abs() < 1e-3);

    assert_corners_match_wire_and_layout(&flip_x_node, &rt1.nodes[&flip_x_only_id], wire_fx_only);
    assert_corners_match_wire_and_layout(&flip_y_node, &rt1.nodes[&flip_y_only_id], wire_fy_only);
    let rt_both = &rt1.nodes[&both_flips_id];
    assert!(
        rt_both.flip_x && rt_both.flip_y,
        "authored flip_x && flip_y must round-trip without collapsing into pure rotation"
    );
    assert!((rt_both.rotation - 15.0).abs() < 1e-3);
    assert!((rt_both.transform.m02 - 50.0).abs() < 1e-3);
    assert!((rt_both.transform.m12 - 60.0).abs() < 1e-3);
    assert_corners_match_wire_and_layout(&both_flips_node, rt_both, wire_by_name("BothFlipsRot"));
    assert_corners_match_wire_and_layout(
        &rot_fx_node,
        &rt1.nodes[&rot_fx_id],
        wire_by_name("RotFlipX"),
    );
    assert_corners_match_wire_and_layout(
        &rot_fy_node,
        &rt1.nodes[&rot_fy_id],
        wire_by_name("RotFlipY"),
    );

    // 3. CSS Grid tracks, gaps, and child placement round-trip
    let rt_grid_al = rt1.nodes[&grid_id]
        .auto_layout
        .as_ref()
        .expect("grid auto_layout");
    assert_eq!(rt_grid_al.mode, LayoutMode::Grid);
    assert!((rt_grid_al.gap - 12.0).abs() < 1e-3);
    assert_eq!(rt_grid_al.counter_axis_spacing, Some(20.0));
    assert_eq!(
        rt_grid_al.grid_columns,
        vec![
            GridTrack::Fixed(120.0),
            GridTrack::Fr(1.0),
            GridTrack::Auto,
            GridTrack::Hug,
        ]
    );
    assert_eq!(
        rt_grid_al.grid_rows,
        vec![GridTrack::Fixed(48.0), GridTrack::Fr(2.0)]
    );
    assert_eq!(
        rt1.nodes[&grid_item_id].grid_placement,
        Some(GridPlacement {
            row: Some(2),
            col: Some(3),
            row_span: 1,
            col_span: 2,
            ..GridPlacement::default()
        })
    );

    // 4. Saved geometry guard when prepared == None: editing translation/rotation bypasses stale saved_geometry
    {
        let child = rt1.nodes.get_mut(&child_id).expect("child");
        child.transform.m02 = 77.0;
        child.transform.m12 = 66.0;
        child.rotation = 45.0;
        // Also edit opacity on rot_fx_id and both_flips_id so they take the synthesized path without double-rotating.
        rt1.nodes.get_mut(&rot_fx_id).expect("rot_fx").opacity = 0.5;
        rt1.nodes
            .get_mut(&both_flips_id)
            .expect("both_flips")
            .opacity = 0.6;
    }
    let fig2 = compiler
        .compile_fig(&rt1, &AssetStore::new(), None)
        .expect("compile edited translation/rotation without prepared");
    let (wire_ncs2, _) = decode_fig_message_parts(&fig2);
    let (rt2, _) = compiler.import_fig(&fig2).expect("reimport edited");
    let rt2_child = &rt2.nodes[&child_id];
    assert!((rt2_child.transform.m02 - 77.0).abs() < 1e-3);
    assert!((rt2_child.transform.m12 - 66.0).abs() < 1e-3);
    assert!((rt2_child.rotation - 45.0).abs() < 1e-3);
    let wire_rot_fx2 = extract_wire_transform(
        wire_ncs2
            .values()
            .flatten()
            .find(|nc| nc.get("name").and_then(serde_json::Value::as_str) == Some("RotFlipX"))
            .expect("RotFlipX wire NC 2"),
    );
    assert_corners_match_wire_and_layout(&rot_fx_node, &rt2.nodes[&rot_fx_id], wire_rot_fx2);
    let rt2_both = &rt2.nodes[&both_flips_id];
    assert!(rt2_both.flip_x && rt2_both.flip_y);
    assert!((rt2_both.rotation - 15.0).abs() < 1e-3);
    let wire_both2 = extract_wire_transform(
        wire_ncs2
            .values()
            .flatten()
            .find(|nc| nc.get("name").and_then(serde_json::Value::as_str) == Some("BothFlipsRot"))
            .expect("BothFlipsRot wire NC 2"),
    );
    assert_corners_match_wire_and_layout(&both_flips_node, rt2_both, wire_both2);
}
