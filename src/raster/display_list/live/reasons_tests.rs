use std::collections::{BTreeMap, BTreeSet};

use crate::edit::{EditOp, FillValue};
use crate::engine::resolve_document_view;
use crate::ir::{
    AkDesignDocument, AutoLayout, BlendMode, ColorRgba, ConstraintAxis, Constraints, Effect,
    EffectKind, LayoutMode, MaskKind, NodeId, NodeKind, PageMeta, SharedStyle, SharedStyleKind,
    Stroke, Transform2D, VariableCollection, VariableDef, VariableMode, VariableType,
    VariableValue, ViewportSpec,
};
use crate::limits::DesignLimits;
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

use super::super::{MAX_FRAME_METADATA_BYTES, NodeNotes};
use super::tests::{
    DisplayListSnapshot, Target, build_doc, make_node, oracle_check, record_target, rich_scene,
    solid,
};
use super::{LivePatch, RebuildReason, patch_display_list};

fn assert_rebuild(
    seen: &mut BTreeSet<RebuildReason>,
    doc: &AkDesignDocument,
    vp: Option<&ViewportSpec>,
    target: Target<'_>,
    op: &EditOp,
    expected: RebuildReason,
) {
    let got = oracle_check(doc, vp, target, op);
    assert_eq!(got, LivePatch::NeedsFullRebuild(expected), "op={op:?}");
    seen.insert(expected);
}

#[test]
fn live_every_rebuild_reason_and_regressions() {
    let mut seen: BTreeSet<RebuildReason> = BTreeSet::new();
    let base = rich_scene([0.0, 0.0]);

    for op in [
        EditOp::ResizeNode {
            node: NodeId::new("sib"),
            width: 50.0,
            height: 50.0,
        },
        EditOp::SetText {
            node: NodeId::new("sib"),
            content: "hi".to_owned(),
        },
        EditOp::SetFill {
            node: NodeId::new("sib"),
            index: 0,
            value: FillValue::Token("brand".to_owned()),
        },
        EditOp::SetOpacity {
            node: NodeId::new("faded_card"),
            opacity: f32::NAN,
        },
    ] {
        assert_rebuild(
            &mut seen,
            &base,
            None,
            Target::Node("root"),
            &op,
            RebuildReason::UnsupportedEdit,
        );
    }

    {
        let shaper = CosmicTextShaper::new();
        let icons = LucideIconResolver::new();
        let resolved = resolve_document_view(&base, None, None, &shaper, &DesignLimits::default())
            .expect("resolve");
        for (notes, meta) in [
            (NodeNotes::Off, MAX_FRAME_METADATA_BYTES),
            (NodeNotes::Details { sources: None }, 16),
        ] {
            let (mut list, _) = record_target(
                &base,
                &resolved,
                &shaper,
                &icons,
                Target::Node("root"),
                notes,
                meta,
            );
            let before = DisplayListSnapshot::of(&list);
            let op = EditOp::MoveNode {
                node: NodeId::new("sib"),
                x: 8.0,
                y: 8.0,
            };
            let res = patch_display_list(&mut list, &base, &resolved, &op).unwrap();
            assert_eq!(res, LivePatch::NeedsFullRebuild(RebuildReason::NoNodeTable));
            assert_eq!(DisplayListSnapshot::of(&list), before);
            seen.insert(RebuildReason::NoNodeTable);
        }
    }

    assert_rebuild(
        &mut seen,
        &base,
        None,
        Target::Node("root"),
        &EditOp::MoveNode {
            node: NodeId::new("missing"),
            x: 10.0,
            y: 10.0,
        },
        RebuildReason::NodeNotRecorded,
    );

    {
        let mut comp = make_node("comp", NodeKind::Component, [0.0, 0.0, 40.0, 40.0]);
        comp.children = vec![NodeId::new("comp_rect")];
        let mut comp_rect = make_node("comp_rect", NodeKind::Rectangle, [4.0, 4.0, 20.0, 20.0]);
        comp_rect.fills = vec![solid(0.2, 0.6, 0.9, 1.0)];
        let mut i1 = make_node("i1", NodeKind::Instance, [10.0, 10.0, 40.0, 40.0]);
        i1.component_id = Some(NodeId::new("comp"));
        let mut i2 = make_node("i2", NodeKind::Instance, [60.0, 10.0, 40.0, 40.0]);
        i2.component_id = Some(NodeId::new("comp"));
        let mut root = make_node("root", NodeKind::Frame, [0.0, 0.0, 160.0, 80.0]);
        root.clips_content = true;
        root.children = vec![NodeId::new("i1"), NodeId::new("i2")];
        let mut doc = build_doc(&["root"], vec![root, i1, i2, comp, comp_rect]);
        doc.pages.push(PageMeta {
            id: NodeId::new("comps"),
            name: "Comps".to_owned(),
            background_token: None,
            root_children: vec![NodeId::new("comp")],
            ..PageMeta::default()
        });
        assert_rebuild(
            &mut seen,
            &doc,
            None,
            Target::Node("root"),
            &EditOp::SetFill {
                node: NodeId::new("comp_rect"),
                index: 0,
                value: FillValue::Color(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
            },
            RebuildReason::SeveralOccurrences,
        );
    }

    {
        let mut r1 = make_node("r1", NodeKind::Frame, [0.0, 0.0, 80.0, 80.0]);
        r1.clips_content = true;
        r1.children = vec![NodeId::new("b1")];
        let mut b1 = make_node("b1", NodeKind::Rectangle, [10.0, 10.0, 20.0, 20.0]);
        b1.fills = vec![solid(1.0, 0.0, 0.0, 1.0)];
        let mut r2 = make_node("r2", NodeKind::Frame, [100.0, 0.0, 80.0, 80.0]);
        r2.clips_content = true;
        r2.fills = vec![solid(0.0, 0.0, 1.0, 1.0)];
        let two_roots = build_doc(&["r1", "r2"], vec![r1, b1, r2]);
        assert_rebuild(
            &mut seen,
            &two_roots,
            None,
            Target::Page("page"),
            &EditOp::MoveNode {
                node: NodeId::new("b1"),
                x: 20.0,
                y: 20.0,
            },
            RebuildReason::UnprovenScene,
        );

        let mut unclipped = base.clone();
        unclipped
            .nodes
            .get_mut(&NodeId::new("root"))
            .unwrap()
            .clips_content = false;
        assert_rebuild(
            &mut seen,
            &unclipped,
            None,
            Target::Node("root"),
            &EditOp::MoveNode {
                node: NodeId::new("sib"),
                x: 10.0,
                y: 10.0,
            },
            RebuildReason::UnprovenScene,
        );

        let mut blurred = base.clone();
        blurred
            .nodes
            .get_mut(&NodeId::new("sib"))
            .unwrap()
            .effects
            .push(Effect {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKind::LayerBlur { radius: 8.0 },
                color_token: None,
            });
        assert_rebuild(
            &mut seen,
            &blurred,
            None,
            Target::Node("root"),
            &EditOp::SetFill {
                node: NodeId::new("oval"),
                index: 1,
                value: FillValue::Color(ColorRgba::new(0.2, 0.2, 0.2, 0.8)),
            },
            RebuildReason::UnprovenScene,
        );
    }

    {
        let mut stroked = base.clone();
        stroked
            .nodes
            .get_mut(&NodeId::new("sib"))
            .unwrap()
            .strokes
            .push(Stroke {
                paint: solid(0.8, 0.2, 0.2, 1.0),
                weight: 2.0,
                ..Stroke::default()
            });
        assert_rebuild(
            &mut seen,
            &stroked,
            None,
            Target::Node("root"),
            &EditOp::SetFill {
                node: NodeId::new("sib"),
                index: 0,
                value: FillValue::Color(ColorRgba::new(0.0, 1.0, 0.0, 1.0)),
            },
            RebuildReason::UnprovenNode,
        );

        assert_rebuild(
            &mut seen,
            &base,
            None,
            Target::Node("root"),
            &EditOp::SetFill {
                node: NodeId::new("oval"),
                index: 0,
                value: FillValue::Color(ColorRgba::new(0.0, 1.0, 0.0, 1.0)),
            },
            RebuildReason::UnprovenNode,
        );

        let mut two_fills = base.clone();
        two_fills
            .nodes
            .get_mut(&NodeId::new("sib"))
            .unwrap()
            .fills
            .push(solid(0.8, 0.2, 0.2, 1.0));
        assert_rebuild(
            &mut seen,
            &two_fills,
            None,
            Target::Node("root"),
            &EditOp::SetFill {
                node: NodeId::new("sib"),
                index: 0,
                value: FillValue::Color(ColorRgba::new(0.0, 1.0, 0.0, 1.0)),
            },
            RebuildReason::UnprovenNode,
        );

        let mut styled = base.clone();
        styled.styles.insert(
            "brand".to_owned(),
            SharedStyle {
                name: "brand".to_owned(),
                kind: SharedStyleKind::Paint,
                paints: vec![solid(0.8, 0.2, 0.2, 1.0)],
                ..SharedStyle::default()
            },
        );
        styled
            .nodes
            .get_mut(&NodeId::new("sib"))
            .unwrap()
            .style_refs
            .insert("fill".to_owned(), "brand".to_owned());
        assert_rebuild(
            &mut seen,
            &styled,
            None,
            Target::Node("root"),
            &EditOp::SetFill {
                node: NodeId::new("sib"),
                index: 0,
                value: FillValue::Color(ColorRgba::new(0.0, 0.5, 0.9, 1.0)),
            },
            RebuildReason::UnprovenNode,
        );

        let mut masked = base.clone();
        let m = masked.nodes.get_mut(&NodeId::new("sib")).unwrap();
        m.is_mask = true;
        m.mask_kind = Some(MaskKind::Alpha);
        assert_rebuild(
            &mut seen,
            &masked,
            None,
            Target::Node("root"),
            &EditOp::MoveNode {
                node: NodeId::new("mover"),
                x: 40.0,
                y: 40.0,
            },
            RebuildReason::UnprovenNode,
        );
    }

    {
        let mut scaled = base.clone();
        scaled
            .nodes
            .get_mut(&NodeId::new("sib"))
            .unwrap()
            .constraints = Constraints {
            horizontal: ConstraintAxis::Scale,
            vertical: ConstraintAxis::Scale,
        };
        let vp = ViewportSpec {
            name: None,
            width: 640,
            height: 480,
            scale: 1.0,
        };
        assert_rebuild(
            &mut seen,
            &scaled,
            Some(&vp),
            Target::Node("root"),
            &EditOp::MoveNode {
                node: NodeId::new("sib"),
                x: 16.0,
                y: 16.0,
            },
            RebuildReason::PlacedByLayout,
        );

        let mut with_matrix = base.clone();
        with_matrix
            .nodes
            .get_mut(&NodeId::new("sib"))
            .unwrap()
            .matrix = Some(Transform2D {
            m02: 4.0,
            m12: 4.0,
            ..Transform2D::identity()
        });
        assert_rebuild(
            &mut seen,
            &with_matrix,
            None,
            Target::Node("root"),
            &EditOp::MoveNode {
                node: NodeId::new("sib"),
                x: 12.0,
                y: 12.0,
            },
            RebuildReason::PlacedByLayout,
        );

        let mut auto_anc = base.clone();
        auto_anc
            .nodes
            .get_mut(&NodeId::new("wrapper"))
            .unwrap()
            .auto_layout = Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            ..AutoLayout::default()
        });
        assert_rebuild(
            &mut seen,
            &auto_anc,
            None,
            Target::Node("root"),
            &EditOp::MoveNode {
                node: NodeId::new("sib"),
                x: 12.0,
                y: 12.0,
            },
            RebuildReason::PlacedByLayout,
        );

        assert_rebuild(
            &mut seen,
            &base,
            None,
            Target::Node("root"),
            &EditOp::MoveNode {
                node: NodeId::new("root"),
                x: 10.0,
                y: 10.0,
            },
            RebuildReason::PlacedByLayout,
        );
    }

    for (x, y) in [(10.1, 10.0), (40_000.0, 10.0), (f32::NAN, 0.0)] {
        assert_rebuild(
            &mut seen,
            &base,
            None,
            Target::Node("root"),
            &EditOp::MoveNode {
                node: NodeId::new("sib"),
                x,
                y,
            },
            RebuildReason::InexactPosition,
        );
    }

    for op in [
        EditOp::SetOpacity {
            node: NodeId::new("faded_card"),
            opacity: 0.0,
        },
        EditOp::SetOpacity {
            node: NodeId::new("faded_card"),
            opacity: 1.0,
        },
        EditOp::SetOpacity {
            node: NodeId::new("faded_card"),
            opacity: 1.0 - 5e-5,
        },
        EditOp::SetOpacity {
            node: NodeId::new("sib"),
            opacity: 0.5,
        },
        EditOp::SetOpacity {
            node: NodeId::new("faded_leaf"),
            opacity: 0.7,
        },
        EditOp::SetFill {
            node: NodeId::new("sib"),
            index: 0,
            value: FillValue::Color(ColorRgba::new(0.1, 0.2, 0.3, 0.5)),
        },
    ] {
        assert_rebuild(
            &mut seen,
            &base,
            None,
            Target::Node("root"),
            &op,
            RebuildReason::StructureChanges,
        );
    }

    {
        let mut bound_doc = base.clone();
        let mut col = VariableCollection {
            name: "Theme".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "default".to_owned(),
                name: "default".to_owned(),
            }],
            variables: BTreeMap::new(),
        };
        col.variables.insert(
            "dim".to_owned(),
            VariableDef {
                name: "dim".to_owned(),
                var_type: VariableType::Float,
                values_by_mode: BTreeMap::from([("default".to_owned(), VariableValue::Float(0.5))]),
                ..VariableDef::default()
            },
        );
        col.variables.insert(
            "accent".to_owned(),
            VariableDef {
                name: "accent".to_owned(),
                var_type: VariableType::Color,
                values_by_mode: BTreeMap::from([(
                    "default".to_owned(),
                    VariableValue::Color(ColorRgba::new(0.8, 0.2, 0.2, 1.0)),
                )]),
                ..VariableDef::default()
            },
        );
        bound_doc.collections.insert("Theme".to_owned(), col);
        bound_doc
            .nodes
            .get_mut(&NodeId::new("faded_card"))
            .unwrap()
            .variable_bindings
            .fields
            .insert("opacity".to_owned(), "dim".to_owned());
        bound_doc
            .nodes
            .get_mut(&NodeId::new("sib"))
            .unwrap()
            .variable_bindings
            .fields
            .insert("fill".to_owned(), "accent".to_owned());

        assert_rebuild(
            &mut seen,
            &bound_doc,
            None,
            Target::Node("root"),
            &EditOp::SetOpacity {
                node: NodeId::new("faded_card"),
                opacity: 0.7,
            },
            RebuildReason::BoundToToken,
        );
        assert_rebuild(
            &mut seen,
            &bound_doc,
            None,
            Target::Node("root"),
            &EditOp::SetFill {
                node: NodeId::new("sib"),
                index: 0,
                value: FillValue::Color(ColorRgba::new(0.0, 1.0, 0.0, 1.0)),
            },
            RebuildReason::BoundToToken,
        );
    }

    assert_eq!(seen.len(), 10, "all 10 RebuildReason variants must occur");
}
