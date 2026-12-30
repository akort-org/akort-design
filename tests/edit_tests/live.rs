use std::collections::{BTreeMap, BTreeSet};

use akort_design::assets::WorkspaceAssetStore;
use akort_design::edit::{EditOp, FillValue, apply_to_document};
use akort_design::engine::DesignEngine;
use akort_design::ir::{
    AkDesignDocument, AutoLayout, BlendMode, ColorRgba, ConstraintAxis, Constraints, CornerRadii,
    Effect, EffectKind, LayoutMode, MaskKind, NodeId, NodeKind, NodeRecord, PageMeta, Paint,
    PaintKind, ResolvedView, RgbaImage, SharedStyle, SharedStyleKind, Stroke, Transform2D,
    VariableCollection, VariableDef, VariableMode, VariableType, VariableValue, VectorData,
    ViewportSpec,
};
use akort_design::limits::RequestMemoryBudget;
use akort_design::raster::display_list::live::{LivePatch, RebuildReason, patch_display_list};
use akort_design::raster::display_list::{
    BooleanExpr, ClipScope, DisplayList, DisplayListBuilder, NodeProvenance, NodesLost,
    PackedGradientStop, PaintCmd, PathData,
};
use akort_design::raster::{RasterOptions, Rasterizer, RenderBackend};
use akort_design::text_icons::{CosmicTextShaper, LucideIconResolver};

#[derive(Debug, PartialEq)]
struct PublicListSnapshot {
    crop_bounds: [u32; 4],
    page_origin: Option<[u32; 2]>,
    background: Option<[u32; 4]>,
    has_underlay: bool,
    is_bicubic: bool,
    paths: Vec<PathData>,
    gradient_stops: Vec<PackedGradientStop>,
    booleans: Vec<BooleanExpr>,
    commands: Vec<PaintCmd>,
    nodes: Vec<NodeProvenance>,
    clip_scopes: Vec<ClipScope>,
    nodes_lost: Option<NodesLost>,
    diagnostics: Vec<akort_design::ir::CapabilityDiagnostic>,
    reserved_bytes: usize,
}

impl PublicListSnapshot {
    fn of(list: &DisplayList) -> Self {
        Self {
            crop_bounds: list.crop_bounds.map(f32::to_bits),
            page_origin: list.page_origin.map(|p| p.map(f32::to_bits)),
            background: list
                .background
                .map(|c| [c.r, c.g, c.b, c.a].map(f32::to_bits)),
            has_underlay: list.underlay.is_some(),
            is_bicubic: list.is_bicubic,
            paths: list.paths.clone(),
            gradient_stops: list.gradient_stops.clone(),
            booleans: list.booleans.clone(),
            commands: list.commands.clone(),
            nodes: list.nodes().to_vec(),
            clip_scopes: list.clip_scopes().to_vec(),
            nodes_lost: list.nodes_lost().cloned(),
            diagnostics: list.diagnostics.clone(),
            reserved_bytes: list.reserved_bytes(),
        }
    }
}

fn solid(r: f32, g: f32, b: f32, a: f32) -> Paint {
    Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color: ColorRgba::new(r, g, b, a),
            token_ref: None,
        },
    }
}

fn make_node(id: &str, kind: NodeKind, rect: [f32; 4]) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        name: id.to_owned(),
        kind,
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::PassThrough,
        transform: Transform2D {
            m02: rect[0],
            m12: rect[1],
            ..Transform2D::identity()
        },
        width: rect[2],
        height: rect[3],
        ..NodeRecord::default()
    }
}

fn build_doc(roots: &[&str], nodes: Vec<NodeRecord>) -> AkDesignDocument {
    let mut map: BTreeMap<NodeId, NodeRecord> =
        nodes.into_iter().map(|n| (n.id.clone(), n)).collect();
    let child_parents: Vec<(NodeId, NodeId)> = map
        .values()
        .flat_map(|p| p.children.iter().map(move |c| (c.clone(), p.id.clone())))
        .collect();
    for (child, parent) in child_parents {
        if let Some(node) = map.get_mut(&child) {
            node.parent = Some(parent);
        }
    }
    let page = PageMeta {
        id: NodeId::new("page"),
        name: "Page".to_owned(),
        background_token: None,
        root_children: roots.iter().map(|s| NodeId::new(*s)).collect(),
        ..PageMeta::default()
    };
    AkDesignDocument {
        name: "PublicLiveTest".to_owned(),
        pages: vec![page],
        nodes: map,
        ..AkDesignDocument::default()
    }
}

fn resolve_via_engine(doc: &AkDesignDocument, viewport: Option<&ViewportSpec>) -> ResolvedView {
    let dir = tempfile::tempdir().expect("tempdir");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    engine
        .resolve_linked_view(doc, None, viewport)
        .expect("resolve_linked_view")
}

fn record_node_public(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    node_id: &str,
) -> DisplayList {
    let assets = WorkspaceAssetStore::new();
    let shaper = CosmicTextShaper::new();
    let icons = LucideIconResolver::new();
    let opts = RasterOptions {
        scale: 1.0,
        backend: RenderBackend::Cpu,
        budget: RequestMemoryBudget::new(64 * 1024 * 1024),
        ..RasterOptions::default()
    };
    let rasterizer = Rasterizer::new_with_cosmic_shaper(doc, resolved, &assets, &shaper, &icons);
    let (list, _) = rasterizer
        .record_node(&NodeId::new(node_id), &opts)
        .expect("record_node");
    list
}

fn render_node_public(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    node_id: &str,
    scale: f32,
) -> RgbaImage {
    let assets = WorkspaceAssetStore::new();
    let shaper = CosmicTextShaper::new();
    let icons = LucideIconResolver::new();
    let opts = RasterOptions {
        scale,
        backend: RenderBackend::Cpu,
        budget: RequestMemoryBudget::new(64 * 1024 * 1024),
        ..RasterOptions::default()
    };
    let rasterizer = Rasterizer::new_with_cosmic_shaper(doc, resolved, &assets, &shaper, &icons);
    rasterizer
        .render_node(&NodeId::new(node_id), &opts)
        .expect("render_node")
        .image
}

fn assert_changed_pixels_in_dirty(
    before: &RgbaImage,
    after: &RgbaImage,
    crop: [f32; 4],
    scale: f32,
    dirty: [f32; 4],
    op: &EditOp,
) {
    assert_eq!((before.width, before.height), (after.width, after.height));
    let [crop_x, crop_y, ..] = crop;
    let px0 = ((dirty[0] - crop_x) * scale).floor() as i64;
    let py0 = ((dirty[1] - crop_y) * scale).floor() as i64;
    let px1 = ((dirty[2] - crop_x) * scale).ceil() as i64;
    let py1 = ((dirty[3] - crop_y) * scale).ceil() as i64;
    for y in 0..before.height {
        for x in 0..before.width {
            let at = ((y * before.width + x) * 4) as usize;
            if before.pixels[at..at + 4] != after.pixels[at..at + 4] {
                assert!(
                    i64::from(x) >= px0
                        && i64::from(x) < px1
                        && i64::from(y) >= py0
                        && i64::from(y) < py1,
                    "changed pixel ({x}, {y}) at scale {scale} lies outside dirty {dirty:?} \
                     (px [{px0}..{px1}, {py0}..{py1}], crop {crop:?}) for {op:?}"
                );
            }
        }
    }
}

fn check_public_oracle(
    doc: &AkDesignDocument,
    viewport: Option<&ViewportSpec>,
    root_id: &str,
    op: &EditOp,
) -> LivePatch {
    let resolved = resolve_via_engine(doc, viewport);
    let mut list = record_node_public(doc, &resolved, root_id);
    let before = PublicListSnapshot::of(&list);
    let outcome = patch_display_list(&mut list, doc, &resolved, op).expect("patch_display_list");
    match outcome {
        LivePatch::NeedsFullRebuild(reason) => {
            assert_eq!(
                PublicListSnapshot::of(&list),
                before,
                "list mutated on NeedsFullRebuild({reason:?})"
            );
        }
        LivePatch::Applied { dirty } => {
            assert!(
                dirty.iter().all(|v| v.is_finite()) && dirty[0] <= dirty[2] && dirty[1] <= dirty[3]
            );
            let mut edited = doc.clone();
            apply_to_document(&mut edited, op).expect("apply_to_document");
            let edited_resolved = resolve_via_engine(&edited, viewport);
            let rebuilt = record_node_public(&edited, &edited_resolved, root_id);
            assert_eq!(
                PublicListSnapshot::of(&list),
                PublicListSnapshot::of(&rebuilt),
                "patched list differs from fresh record_node for {op:?}"
            );
            for scale in [1.0_f32, 2.0_f32] {
                let img_before = render_node_public(doc, &resolved, root_id, scale);
                let img_after = render_node_public(&edited, &edited_resolved, root_id, scale);
                assert_changed_pixels_in_dirty(
                    &img_before,
                    &img_after,
                    list.crop_bounds,
                    scale,
                    dirty,
                    op,
                );
            }
        }
    }
    outcome
}

fn sample_doc() -> AkDesignDocument {
    let mut root = make_node("root", NodeKind::Frame, [40.0, 20.0, 300.0, 200.0]);
    root.clips_content = true;
    root.fills = vec![solid(1.0, 1.0, 1.0, 1.0)];
    root.children = vec![
        NodeId::new("box_a"),
        NodeId::new("faded"),
        NodeId::new("pill"),
    ];

    let mut box_a = make_node("box_a", NodeKind::Rectangle, [16.0, 24.0, 48.0, 32.0]);
    box_a.fills = vec![solid(0.9, 0.2, 0.2, 1.0)];

    let mut faded = make_node("faded", NodeKind::Frame, [80.0, 24.0, 90.0, 60.0]);
    faded.opacity = 0.5;
    faded.fills = vec![solid(0.2, 0.4, 0.8, 1.0)];
    faded.children = vec![NodeId::new("faded_child")];

    let mut faded_child = make_node("faded_child", NodeKind::Rectangle, [8.0, 8.0, 24.0, 24.0]);
    faded_child.fills = vec![solid(0.2, 0.4, 0.8, 1.0)];

    let mut pill = make_node(
        "pill",
        NodeKind::RoundedRectangle,
        [16.0, 100.0, 80.0, 36.0],
    );
    pill.corner_radii = CornerRadii::uniform(10.0);
    pill.fills = vec![
        Paint {
            visible: false,
            ..solid(0.1, 0.1, 0.1, 1.0)
        },
        solid(0.2, 0.7, 0.4, 0.75),
    ];

    build_doc(&["root"], vec![root, box_a, faded, faded_child, pill])
}

#[test]
fn live_public_applied_for_all_three_ops() {
    let doc = sample_doc();

    let mv = check_public_oracle(
        &doc,
        None,
        "root",
        &EditOp::MoveNode {
            node: NodeId::new("box_a"),
            x: 112.5,
            y: 64.25,
        },
    );
    assert!(matches!(mv, LivePatch::Applied { .. }));

    let op = check_public_oracle(
        &doc,
        None,
        "root",
        &EditOp::SetOpacity {
            node: NodeId::new("faded"),
            opacity: 0.3,
        },
    );
    assert!(matches!(op, LivePatch::Applied { .. }));

    let fl = check_public_oracle(
        &doc,
        None,
        "root",
        &EditOp::SetFill {
            node: NodeId::new("pill"),
            index: 1,
            value: FillValue::Color(ColorRgba::new(0.8, 0.3, 0.1, 0.75)),
        },
    );
    assert!(matches!(fl, LivePatch::Applied { .. }));

    // Open 20x20 frame containing a 10x10 vector whose path extends to x=90.
    let mut p = make_node("p", NodeKind::Frame, [0.0, 0.0, 256.0, 120.0]);
    p.fills = vec![solid(0.1, 0.1, 0.1, 1.0)];
    p.children = vec![NodeId::new("f")];
    let mut f = make_node("f", NodeKind::Frame, [0.0, 0.0, 20.0, 20.0]);
    f.opacity = 0.5;
    f.children = vec![NodeId::new("t")];
    let mut t = make_node("t", NodeKind::Vector, [5.0, 5.0, 10.0, 10.0]);
    t.fills = vec![solid(1.0, 1.0, 1.0, 1.0)];
    t.vector = Some(VectorData {
        path_commands: vec!["M 0 0 L 90 0 L 90 10 L 0 10 Z".to_owned()],
        ..VectorData::default()
    });
    let vec_doc = build_doc(&["p"], vec![p, f, t]);
    let vec_op = check_public_oracle(
        &vec_doc,
        None,
        "p",
        &EditOp::SetOpacity {
            node: NodeId::new("f"),
            opacity: 0.7,
        },
    );
    assert!(matches!(vec_op, LivePatch::Applied { .. }));
}

fn assert_rebuild(
    seen: &mut BTreeSet<RebuildReason>,
    d: &AkDesignDocument,
    vp: Option<&ViewportSpec>,
    op: &EditOp,
    reason: RebuildReason,
) {
    let got = check_public_oracle(d, vp, "root", op);
    assert_eq!(got, LivePatch::NeedsFullRebuild(reason), "op={op:?}");
    seen.insert(reason);
}

#[test]
fn live_public_all_rebuild_reasons_and_unchanged_list() {
    let doc = sample_doc();
    let mut seen: BTreeSet<RebuildReason> = BTreeSet::new();

    assert_rebuild(
        &mut seen,
        &doc,
        None,
        &EditOp::ResizeNode {
            node: NodeId::new("box_a"),
            width: 60.0,
            height: 40.0,
        },
        RebuildReason::UnsupportedEdit,
    );

    {
        let resolved = resolve_via_engine(&doc, None);
        let budget = RequestMemoryBudget::new(1024 * 1024);
        let mut empty = DisplayListBuilder::new([0.0, 0.0, 100.0, 100.0], None, budget)
            .expect("builder")
            .finish();
        let before = PublicListSnapshot::of(&empty);
        let res = patch_display_list(
            &mut empty,
            &doc,
            &resolved,
            &EditOp::MoveNode {
                node: NodeId::new("box_a"),
                x: 20.0,
                y: 20.0,
            },
        )
        .expect("patch");
        assert_eq!(res, LivePatch::NeedsFullRebuild(RebuildReason::NoNodeTable));
        assert_eq!(PublicListSnapshot::of(&empty), before);
        seen.insert(RebuildReason::NoNodeTable);
    }

    assert_rebuild(
        &mut seen,
        &doc,
        None,
        &EditOp::MoveNode {
            node: NodeId::new("does_not_exist"),
            x: 10.0,
            y: 10.0,
        },
        RebuildReason::NodeNotRecorded,
    );

    {
        let mut comp = make_node("c", NodeKind::Component, [0.0, 0.0, 30.0, 30.0]);
        comp.children = vec![NodeId::new("c_leaf")];
        let mut leaf = make_node("c_leaf", NodeKind::Rectangle, [2.0, 2.0, 10.0, 10.0]);
        leaf.fills = vec![solid(0.4, 0.4, 0.4, 1.0)];
        let mut i1 = make_node("i1", NodeKind::Instance, [0.0, 0.0, 30.0, 30.0]);
        i1.component_id = Some(NodeId::new("c"));
        let mut i2 = make_node("i2", NodeKind::Instance, [40.0, 0.0, 30.0, 30.0]);
        i2.component_id = Some(NodeId::new("c"));
        let mut root = make_node("root", NodeKind::Frame, [0.0, 0.0, 100.0, 50.0]);
        root.clips_content = true;
        root.children = vec![NodeId::new("i1"), NodeId::new("i2")];
        let mut multi = build_doc(&["root"], vec![root, i1, i2, comp, leaf]);
        multi.pages.push(PageMeta {
            id: NodeId::new("p2"),
            name: "Comps".to_owned(),
            background_token: None,
            root_children: vec![NodeId::new("c")],
            ..PageMeta::default()
        });
        assert_rebuild(
            &mut seen,
            &multi,
            None,
            &EditOp::SetFill {
                node: NodeId::new("c_leaf"),
                index: 0,
                value: FillValue::Color(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
            },
            RebuildReason::SeveralOccurrences,
        );
    }

    {
        let mut unclipped = doc.clone();
        unclipped
            .nodes
            .get_mut(&NodeId::new("root"))
            .unwrap()
            .clips_content = false;
        assert_rebuild(
            &mut seen,
            &unclipped,
            None,
            &EditOp::MoveNode {
                node: NodeId::new("box_a"),
                x: 20.0,
                y: 20.0,
            },
            RebuildReason::UnprovenScene,
        );

        let mut bg_blur = doc.clone();
        bg_blur
            .nodes
            .get_mut(&NodeId::new("box_a"))
            .unwrap()
            .effects
            .push(Effect {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKind::BackgroundBlur { radius: 8.0 },
                color_token: None,
            });
        assert_rebuild(
            &mut seen,
            &bg_blur,
            None,
            &EditOp::SetOpacity {
                node: NodeId::new("faded"),
                opacity: 0.4,
            },
            RebuildReason::UnprovenScene,
        );
    }

    {
        let mut stroked = doc.clone();
        stroked
            .nodes
            .get_mut(&NodeId::new("box_a"))
            .unwrap()
            .strokes
            .push(Stroke {
                paint: solid(0.9, 0.2, 0.2, 1.0),
                weight: 2.0,
                ..Stroke::default()
            });
        assert_rebuild(
            &mut seen,
            &stroked,
            None,
            &EditOp::SetFill {
                node: NodeId::new("box_a"),
                index: 0,
                value: FillValue::Color(ColorRgba::new(0.0, 0.8, 0.2, 1.0)),
            },
            RebuildReason::UnprovenNode,
        );

        assert_rebuild(
            &mut seen,
            &doc,
            None,
            &EditOp::SetFill {
                node: NodeId::new("pill"),
                index: 0,
                value: FillValue::Color(ColorRgba::new(0.0, 0.8, 0.2, 1.0)),
            },
            RebuildReason::UnprovenNode,
        );

        let mut styled = doc.clone();
        styled.styles.insert(
            "surface".to_owned(),
            SharedStyle {
                name: "surface".to_owned(),
                kind: SharedStyleKind::Paint,
                paints: vec![solid(0.9, 0.2, 0.2, 1.0)],
                ..SharedStyle::default()
            },
        );
        styled
            .nodes
            .get_mut(&NodeId::new("box_a"))
            .unwrap()
            .style_refs
            .insert("fill".to_owned(), "surface".to_owned());
        assert_rebuild(
            &mut seen,
            &styled,
            None,
            &EditOp::SetFill {
                node: NodeId::new("box_a"),
                index: 0,
                value: FillValue::Color(ColorRgba::new(0.0, 0.0, 1.0, 1.0)),
            },
            RebuildReason::UnprovenNode,
        );

        let mut masked = doc.clone();
        let m = masked.nodes.get_mut(&NodeId::new("box_a")).unwrap();
        m.is_mask = true;
        m.mask_kind = Some(MaskKind::Alpha);
        assert_rebuild(
            &mut seen,
            &masked,
            None,
            &EditOp::SetOpacity {
                node: NodeId::new("faded"),
                opacity: 0.4,
            },
            RebuildReason::UnprovenNode,
        );
    }

    {
        let mut scaled = doc.clone();
        scaled
            .nodes
            .get_mut(&NodeId::new("box_a"))
            .unwrap()
            .constraints = Constraints {
            horizontal: ConstraintAxis::Scale,
            vertical: ConstraintAxis::Scale,
        };
        let vp = ViewportSpec {
            name: None,
            width: 600,
            height: 400,
            scale: 1.0,
        };
        assert_rebuild(
            &mut seen,
            &scaled,
            Some(&vp),
            &EditOp::MoveNode {
                node: NodeId::new("box_a"),
                x: 20.0,
                y: 20.0,
            },
            RebuildReason::PlacedByLayout,
        );

        let mut with_matrix = doc.clone();
        with_matrix
            .nodes
            .get_mut(&NodeId::new("box_a"))
            .unwrap()
            .matrix = Some(Transform2D {
            m02: 16.0,
            m12: 24.0,
            ..Transform2D::identity()
        });
        assert_rebuild(
            &mut seen,
            &with_matrix,
            None,
            &EditOp::MoveNode {
                node: NodeId::new("box_a"),
                x: 20.0,
                y: 20.0,
            },
            RebuildReason::PlacedByLayout,
        );

        let mut auto = doc.clone();
        auto.nodes
            .get_mut(&NodeId::new("root"))
            .unwrap()
            .auto_layout = Some(AutoLayout {
            mode: LayoutMode::Vertical,
            ..AutoLayout::default()
        });
        assert_rebuild(
            &mut seen,
            &auto,
            None,
            &EditOp::MoveNode {
                node: NodeId::new("box_a"),
                x: 20.0,
                y: 20.0,
            },
            RebuildReason::PlacedByLayout,
        );
    }

    assert_rebuild(
        &mut seen,
        &doc,
        None,
        &EditOp::MoveNode {
            node: NodeId::new("box_a"),
            x: 12.3,
            y: 24.0,
        },
        RebuildReason::InexactPosition,
    );

    for op in [
        EditOp::SetOpacity {
            node: NodeId::new("faded"),
            opacity: 0.0,
        },
        EditOp::SetOpacity {
            node: NodeId::new("faded"),
            opacity: 1.0,
        },
        EditOp::SetFill {
            node: NodeId::new("box_a"),
            index: 0,
            value: FillValue::Color(ColorRgba::new(0.1, 0.2, 0.3, 0.5)),
        },
    ] {
        assert_rebuild(&mut seen, &doc, None, &op, RebuildReason::StructureChanges);
    }

    {
        let mut bound = doc.clone();
        let mut col = VariableCollection {
            name: "T".to_owned(),
            default_mode: "m".to_owned(),
            modes: vec![VariableMode {
                id: "m".to_owned(),
                name: "m".to_owned(),
            }],
            variables: BTreeMap::new(),
        };
        col.variables.insert(
            "op".to_owned(),
            VariableDef {
                name: "op".to_owned(),
                var_type: VariableType::Float,
                values_by_mode: BTreeMap::from([("m".to_owned(), VariableValue::Float(0.5))]),
                ..VariableDef::default()
            },
        );
        col.variables.insert(
            "red".to_owned(),
            VariableDef {
                name: "red".to_owned(),
                var_type: VariableType::Color,
                values_by_mode: BTreeMap::from([(
                    "m".to_owned(),
                    VariableValue::Color(ColorRgba::new(0.9, 0.2, 0.2, 1.0)),
                )]),
                ..VariableDef::default()
            },
        );
        bound.collections.insert("T".to_owned(), col);
        bound
            .nodes
            .get_mut(&NodeId::new("faded"))
            .unwrap()
            .variable_bindings
            .fields
            .insert("opacity".to_owned(), "op".to_owned());
        bound
            .nodes
            .get_mut(&NodeId::new("box_a"))
            .unwrap()
            .variable_bindings
            .fields
            .insert("fill".to_owned(), "red".to_owned());

        assert_rebuild(
            &mut seen,
            &bound,
            None,
            &EditOp::SetOpacity {
                node: NodeId::new("faded"),
                opacity: 0.7,
            },
            RebuildReason::BoundToToken,
        );
        assert_rebuild(
            &mut seen,
            &bound,
            None,
            &EditOp::SetFill {
                node: NodeId::new("box_a"),
                index: 0,
                value: FillValue::Color(ColorRgba::new(0.0, 1.0, 0.0, 1.0)),
            },
            RebuildReason::BoundToToken,
        );
    }

    assert_eq!(seen.len(), 10, "all 10 RebuildReason variants must occur");
}
