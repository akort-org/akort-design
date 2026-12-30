use std::collections::BTreeMap;

use crate::assets::WorkspaceAssetStore;
use crate::edit::{EditOp, FillValue, apply_to_document};
use crate::engine::resolve_document_view;
use crate::ir::{
    AkDesignDocument, BlendMode, ColorRgba, CornerRadii, Effect, EffectKind, NodeDetails, NodeId,
    NodeKind, NodeRecord, OccurrenceId, PageMeta, Paint, PaintKind, ResolvedView, RgbaImage,
    Stroke, StrokeAlign, Transform2D, VectorData, ViewportSpec,
};
use crate::layout::resolve_root_occurrence;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::raster::frame::{FrameHead, render_frame};
use crate::raster::transforms::{compute_page_crop_bounds, resolve_standalone_target};
use crate::raster::{RasterOptions, RenderBackend};
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

use super::super::{
    BooleanExpr, ClipScope, DisplayList, FadingFill, GlyphRun, MAX_FRAME_METADATA_BYTES, NodeNotes,
    NodeProvenance, NodesLost, PackedGradientStop, PaintCmd, PathData, PathId, ProgressiveBlurSpec,
    RecordInputs, RoundedOutline, TextureSpec, record_node_frame, record_page_frame,
};
use super::{LivePatch, patch_display_list};

#[derive(Debug, PartialEq)]
pub(super) struct DisplayListSnapshot {
    crop_bounds: [u32; 4],
    page_origin: Option<[u32; 2]>,
    background: Option<[u32; 4]>,
    has_underlay: bool,
    is_bicubic: bool,
    paths: Vec<PathData>,
    gradient_stops: Vec<PackedGradientStop>,
    booleans: Vec<BooleanExpr>,
    commands: Vec<PaintCmd>,
    glyph_runs: Vec<GlyphRun>,
    rounded_rects: Vec<(PathId, RoundedOutline)>,
    fading_fills: Vec<(PathId, FadingFill)>,
    progressive_layer_blurs: Vec<(u32, ProgressiveBlurSpec)>,
    progressive_bg_blurs: Vec<((u32, u32), ProgressiveBlurSpec)>,
    texture_layers: Vec<(u32, TextureSpec)>,
    uses_emoji_fonts: bool,
    nodes: Vec<NodeProvenance>,
    clip_scopes: Vec<ClipScope>,
    nodes_lost: Option<NodesLost>,
    details: Vec<NodeDetails>,
    diagnostics: Vec<crate::ir::CapabilityDiagnostic>,
    reserved_bytes: usize,
}

impl DisplayListSnapshot {
    pub(super) fn of(list: &DisplayList) -> Self {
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
            glyph_runs: list.glyph_runs.clone(),
            rounded_rects: list.rounded_rects.clone(),
            fading_fills: list.fading_fills.clone(),
            progressive_layer_blurs: list.progressive_layer_blurs.clone(),
            progressive_bg_blurs: list.progressive_bg_blurs.clone(),
            texture_layers: list.texture_layers.clone(),
            uses_emoji_fonts: list.uses_emoji_fonts,
            nodes: list.nodes().to_vec(),
            clip_scopes: list.clip_scopes().to_vec(),
            nodes_lost: list.nodes_lost().cloned(),
            details: list.node_details().to_vec(),
            diagnostics: list.diagnostics.clone(),
            reserved_bytes: list.reserved_bytes(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Target<'a> {
    Node(&'a str),
    Page(&'a str),
}

pub(super) fn solid(r: f32, g: f32, b: f32, a: f32) -> Paint {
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

pub(super) fn make_node(id: &str, kind: NodeKind, rect: [f32; 4]) -> NodeRecord {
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

pub(super) fn build_doc(roots: &[&str], nodes: Vec<NodeRecord>) -> AkDesignDocument {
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
        background: Some(ColorRgba::new(0.95, 0.95, 0.95, 1.0)),
        background_token: None,
        root_children: roots.iter().map(|s| NodeId::new(*s)).collect(),
    };
    AkDesignDocument {
        name: "LiveTest".to_owned(),
        pages: vec![page],
        nodes: map,
        ..AkDesignDocument::default()
    }
}

pub(super) fn record_target(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    shaper: &CosmicTextShaper,
    icons: &LucideIconResolver,
    target: Target<'_>,
    notes: NodeNotes<'_>,
    metadata_bytes: usize,
) -> (DisplayList, FrameHead) {
    let budget = RequestMemoryBudget::new(64 * 1024 * 1024);
    let metadata = RequestMemoryBudget::new(metadata_bytes);
    let inputs = RecordInputs {
        doc,
        resolved,
        shaper,
        icons,
        prepared: None,
        cosmic_shaper: Some(shaper),
        limits: DesignLimits::default(),
        budget,
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    match target {
        Target::Node(id) => {
            let standalone = resolve_standalone_target(doc, resolved, &NodeId::new(id))
                .expect("standalone target");
            let head = FrameHead {
                size: [standalone.crop_bounds.2, standalone.crop_bounds.3],
                background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            };
            let (list, _) = record_node_frame(
                inputs,
                &standalone,
                head.background,
                Some(1.0),
                notes,
                &metadata,
            )
            .expect("record node");
            (list, head)
        }
        Target::Page(id) => {
            let page = doc
                .pages
                .iter()
                .find(|p| p.id.as_str() == id)
                .expect("page");
            let crop: [f32; 4] = compute_page_crop_bounds(doc, resolved, page).into();
            let roots: Vec<(OccurrenceId, NodeId)> = page
                .root_children
                .iter()
                .filter_map(|cid| resolve_root_occurrence(doc, resolved, cid))
                .map(|occ| (occ.occ_id, occ.source_id))
                .collect();
            let head = FrameHead {
                size: [crop[2], crop[3]],
                background: page.background,
            };
            let (list, _) =
                record_page_frame(inputs, &roots, crop, head.background, notes, &metadata)
                    .expect("record page");
            (list, head)
        }
    }
}

fn replay_cpu(
    list: DisplayList,
    head: FrameHead,
    assets: &WorkspaceAssetStore,
    scale: f32,
) -> RgbaImage {
    let opts = RasterOptions {
        scale,
        backend: RenderBackend::Cpu,
        background: head.background,
        budget: RequestMemoryBudget::new(64 * 1024 * 1024),
        ..RasterOptions::default()
    };
    let frame = render_frame(head, &opts, assets, || Ok(list), &|| 0).expect("cpu replay");
    frame.image
}

pub(super) fn assert_changed_pixels_in_dirty(
    before: &RgbaImage,
    after: &RgbaImage,
    crop: [f32; 4],
    scale: f32,
    dirty: [f32; 4],
    op: &EditOp,
) {
    assert_eq!(
        (before.width, before.height),
        (after.width, after.height),
        "dimensions changed for {op:?}"
    );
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

pub(super) struct TestEnv {
    pub(super) shaper: CosmicTextShaper,
    pub(super) icons: LucideIconResolver,
    pub(super) assets: WorkspaceAssetStore,
}

impl TestEnv {
    pub(super) fn new() -> Self {
        Self {
            shaper: CosmicTextShaper::new(),
            icons: LucideIconResolver::new(),
            assets: WorkspaceAssetStore::new(),
        }
    }
}

pub(super) fn oracle_check(
    doc: &AkDesignDocument,
    viewport: Option<&ViewportSpec>,
    target: Target<'_>,
    op: &EditOp,
) -> LivePatch {
    let env = TestEnv::new();
    oracle_check_with(&env, doc, viewport, target, op)
}

pub(super) fn oracle_check_with(
    env: &TestEnv,
    doc: &AkDesignDocument,
    viewport: Option<&ViewportSpec>,
    target: Target<'_>,
    op: &EditOp,
) -> LivePatch {
    let limits = DesignLimits::default();
    let resolved =
        resolve_document_view(doc, None, viewport, &env.shaper, &limits).expect("resolve before");

    let (mut list, head) = record_target(
        doc,
        &resolved,
        &env.shaper,
        &env.icons,
        target,
        NodeNotes::Details { sources: None },
        MAX_FRAME_METADATA_BYTES,
    );
    let before = DisplayListSnapshot::of(&list);
    let outcome = patch_display_list(&mut list, doc, &resolved, op).expect("patch_display_list");

    match outcome {
        LivePatch::NeedsFullRebuild(reason) => {
            assert_eq!(
                DisplayListSnapshot::of(&list),
                before,
                "list mutated on NeedsFullRebuild({reason:?}) for {op:?}"
            );
            outcome
        }
        LivePatch::Applied { dirty } => {
            assert!(
                dirty.iter().all(|v| v.is_finite()) && dirty[0] <= dirty[2] && dirty[1] <= dirty[3],
                "invalid dirty rect {dirty:?}"
            );
            let mut edited = doc.clone();
            apply_to_document(&mut edited, op).expect("apply_to_document must succeed for Applied");
            let edited_resolved =
                resolve_document_view(&edited, None, viewport, &env.shaper, &limits)
                    .expect("resolve after");
            let (rebuilt, rebuilt_head) = record_target(
                &edited,
                &edited_resolved,
                &env.shaper,
                &env.icons,
                target,
                NodeNotes::Details { sources: None },
                MAX_FRAME_METADATA_BYTES,
            );
            assert_eq!(rebuilt_head, head, "frame head changed for {op:?}");
            assert_eq!(
                DisplayListSnapshot::of(&list),
                DisplayListSnapshot::of(&rebuilt),
                "patched list differs from rebuild for {op:?}"
            );

            let crop = list.crop_bounds;
            for scale in [1.0_f32, 2.0_f32] {
                let (before_for_px, h0) = record_target(
                    doc,
                    &resolved,
                    &env.shaper,
                    &env.icons,
                    target,
                    NodeNotes::Details { sources: None },
                    MAX_FRAME_METADATA_BYTES,
                );
                let (mut patched_for_px, h1) = record_target(
                    doc,
                    &resolved,
                    &env.shaper,
                    &env.icons,
                    target,
                    NodeNotes::Details { sources: None },
                    MAX_FRAME_METADATA_BYTES,
                );
                let res2 =
                    patch_display_list(&mut patched_for_px, doc, &resolved, op).expect("re-patch");
                assert_eq!(res2, outcome);
                let (rebuilt_for_px, h2) = record_target(
                    &edited,
                    &edited_resolved,
                    &env.shaper,
                    &env.icons,
                    target,
                    NodeNotes::Details { sources: None },
                    MAX_FRAME_METADATA_BYTES,
                );
                let img_before = replay_cpu(before_for_px, h0, &env.assets, scale);
                let img_patched = replay_cpu(patched_for_px, h1, &env.assets, scale);
                let img_rebuilt = replay_cpu(rebuilt_for_px, h2, &env.assets, scale);
                assert_eq!(
                    img_patched.pixels, img_rebuilt.pixels,
                    "CPU pixels differ at scale {scale} for {op:?}"
                );
                assert_changed_pixels_in_dirty(&img_before, &img_patched, crop, scale, dirty, op);
            }

            let (mut prov_only, _) = record_target(
                doc,
                &resolved,
                &env.shaper,
                &env.icons,
                target,
                NodeNotes::Provenance,
                MAX_FRAME_METADATA_BYTES,
            );
            let prov_res =
                patch_display_list(&mut prov_only, doc, &resolved, op).expect("patch prov-only");
            assert_eq!(prov_res, outcome);
            let (rebuilt_prov, _) = record_target(
                &edited,
                &edited_resolved,
                &env.shaper,
                &env.icons,
                target,
                NodeNotes::Provenance,
                MAX_FRAME_METADATA_BYTES,
            );
            assert_eq!(
                DisplayListSnapshot::of(&prov_only),
                DisplayListSnapshot::of(&rebuilt_prov),
                "provenance-only patched list differs from rebuild for {op:?}"
            );

            outcome
        }
    }
}

pub(super) fn rich_scene(root_pos: [f32; 2]) -> AkDesignDocument {
    let mut root = make_node(
        "root",
        NodeKind::Frame,
        [root_pos[0], root_pos[1], 120.0, 90.0],
    );
    root.clips_content = true;
    root.fills = vec![solid(0.96, 0.97, 0.98, 1.0)];
    root.children = vec![
        NodeId::new("wrapper"),
        NodeId::new("faded_card"),
        NodeId::new("iso_card"),
        NodeId::new("oval"),
        NodeId::new("faded_leaf"),
    ];

    let mut wrapper = make_node("wrapper", NodeKind::Frame, [6.0, 4.0, 48.0, 40.0]);
    wrapper.clips_content = false;
    wrapper.fills = vec![solid(0.85, 0.88, 0.92, 1.0)];
    wrapper.children = vec![NodeId::new("sib"), NodeId::new("mover")];

    let mut sib = make_node("sib", NodeKind::Rectangle, [2.0, 2.0, 14.0, 14.0]);
    sib.fills = vec![solid(0.8, 0.2, 0.2, 1.0)];

    // Movable unclipped faded frame with a child sticking out (exercises PushPassThroughLayer ROI + unclipped ancestor cull_bounds).
    let mut mover = make_node("mover", NodeKind::Frame, [8.0, 6.0, 18.0, 16.0]);
    mover.opacity = 0.6;
    mover.fills = vec![solid(0.2, 0.6, 0.3, 1.0)];
    mover.children = vec![NodeId::new("mover_child"), NodeId::new("mover_clip")];

    let mut mover_child = make_node(
        "mover_child",
        NodeKind::RoundedRectangle,
        [10.0, 8.0, 14.0, 12.0],
    );
    mover_child.corner_radii = CornerRadii::uniform(3.0);
    mover_child.fills = vec![solid(0.15, 0.35, 0.85, 1.0)];

    let mut mover_clip = make_node("mover_clip", NodeKind::Frame, [2.0, 2.0, 10.0, 10.0]);
    mover_clip.clips_content = true;
    mover_clip.fills = vec![solid(0.9, 0.7, 0.1, 1.0)];
    mover_clip.children = vec![NodeId::new("clipped_leaf")];

    let mut clipped_leaf = make_node("clipped_leaf", NodeKind::Rectangle, [4.0, 4.0, 12.0, 12.0]);
    clipped_leaf.fills = vec![solid(0.7, 0.1, 0.5, 1.0)];

    let mut faded_card = make_node("faded_card", NodeKind::Frame, [62.0, 6.0, 36.0, 26.0]);
    faded_card.opacity = 0.5;
    faded_card.fills = vec![solid(0.2, 0.4, 0.8, 1.0)];
    faded_card.children = vec![NodeId::new("faded_inner")];

    let mut faded_inner = make_node("faded_inner", NodeKind::Rectangle, [4.0, 4.0, 14.0, 10.0]);
    faded_inner.fills = vec![solid(0.2, 0.4, 0.8, 1.0)];

    let mut iso_card = make_node("iso_card", NodeKind::Frame, [62.0, 38.0, 36.0, 26.0]);
    iso_card.opacity = 0.75;
    iso_card.blend_mode = BlendMode::Normal;
    iso_card.fills = vec![solid(0.9, 0.3, 0.2, 1.0)];
    iso_card.children = vec![NodeId::new("iso_inner")];

    let mut iso_inner = make_node("iso_inner", NodeKind::Rectangle, [4.0, 4.0, 12.0, 12.0]);
    iso_inner.fills = vec![solid(0.1, 0.1, 0.1, 1.0)];

    let mut oval = make_node("oval", NodeKind::Ellipse, [8.0, 56.0, 28.0, 22.0]);
    oval.fills = vec![
        Paint {
            visible: false,
            ..solid(0.5, 0.5, 0.5, 1.0)
        },
        solid(0.9, 0.2, 0.4, 0.8),
    ];

    let mut faded_leaf = make_node("faded_leaf", NodeKind::Rectangle, [42.0, 62.0, 16.0, 16.0]);
    faded_leaf.opacity = 0.5;
    faded_leaf.fills = vec![solid(0.3, 0.7, 0.5, 1.0)];

    build_doc(
        &["root"],
        vec![
            root,
            wrapper,
            sib,
            mover,
            mover_child,
            mover_clip,
            clipped_leaf,
            faded_card,
            faded_inner,
            iso_card,
            iso_inner,
            oval,
            faded_leaf,
        ],
    )
}

#[test]
fn live_applied_move_opacity_fill_node_and_page() {
    let env = TestEnv::new();
    for root_pos in [[0.0, 0.0], [120.0, 240.0]] {
        let doc = rich_scene(root_pos);
        for target in [Target::Node("root"), Target::Page("page")] {
            let move_out = EditOp::MoveNode {
                node: NodeId::new("mover"),
                x: 52.25,
                y: 36.5,
            };
            assert!(matches!(
                oracle_check_with(&env, &doc, None, target, &move_out),
                LivePatch::Applied { .. }
            ));

            let mut moved_doc = doc.clone();
            apply_to_document(&mut moved_doc, &move_out).unwrap();
            let move_back = EditOp::MoveNode {
                node: NodeId::new("mover"),
                x: 6.125,
                y: 4.0,
            };
            assert!(matches!(
                oracle_check_with(&env, &moved_doc, None, target, &move_back),
                LivePatch::Applied { .. }
            ));

            for (id, next_op) in [("faded_card", 0.35), ("iso_card", 0.4)] {
                let op = EditOp::SetOpacity {
                    node: NodeId::new(id),
                    opacity: next_op,
                };
                assert!(matches!(
                    oracle_check_with(&env, &doc, None, target, &op),
                    LivePatch::Applied { .. }
                ));
            }

            let fill_frame = EditOp::SetFill {
                node: NodeId::new("faded_card"),
                index: 0,
                value: FillValue::Color(ColorRgba::new(0.1, 0.85, 0.45, 1.0)),
            };
            assert!(matches!(
                oracle_check_with(&env, &doc, None, target, &fill_frame),
                LivePatch::Applied { .. }
            ));

            let fill_oval = EditOp::SetFill {
                node: NodeId::new("oval"),
                index: 1,
                value: FillValue::Color(ColorRgba::new(0.1, 0.7, 0.9, 0.8)),
            };
            assert!(matches!(
                oracle_check_with(&env, &doc, None, target, &fill_oval),
                LivePatch::Applied { .. }
            ));

            // Single faded rect where `fade_single_draw` absorbed node.opacity into FillPath.
            let fill_faded_leaf = EditOp::SetFill {
                node: NodeId::new("faded_leaf"),
                index: 0,
                value: FillValue::Color(ColorRgba::new(0.85, 0.25, 0.65, 1.0)),
            };
            assert!(matches!(
                oracle_check_with(&env, &doc, None, target, &fill_faded_leaf),
                LivePatch::Applied { .. }
            ));
        }
    }
}

#[test]
fn p0_3_dirty_encloses_overflowing_vector_stroke_shadow_and_aa() {
    let env = TestEnv::new();

    // Exact review repro: open 20x20 frame with a 10x10 vector whose path extends to x=90.
    for blend in [BlendMode::PassThrough, BlendMode::Normal] {
        let mut root = make_node("p", NodeKind::Frame, [0.0, 0.0, 256.0, 120.0]);
        root.fills = vec![solid(0.1, 0.1, 0.1, 1.0)];
        root.children = vec![NodeId::new("f")];

        let mut frame = make_node("f", NodeKind::Frame, [0.0, 0.0, 20.0, 20.0]);
        frame.opacity = 0.5;
        frame.blend_mode = blend;
        frame.children = vec![NodeId::new("t")];

        let mut vec_node = make_node("t", NodeKind::Vector, [5.0, 5.0, 10.0, 10.0]);
        vec_node.fills = vec![solid(1.0, 1.0, 1.0, 1.0)];
        vec_node.vector = Some(VectorData {
            path_commands: vec!["M 0 0 L 90 0 L 90 10 L 0 10 Z".to_owned()],
            ..VectorData::default()
        });

        let doc = build_doc(&["p"], vec![root, frame, vec_node]);
        let res = oracle_check_with(
            &env,
            &doc,
            None,
            Target::Node("p"),
            &EditOp::SetOpacity {
                node: NodeId::new("f"),
                opacity: 0.7,
            },
        );
        assert!(
            matches!(res, LivePatch::Applied { .. }),
            "{blend:?}: {res:?}"
        );
    }

    // Open frame with a stroked + drop-shadowed child whose ink reaches far outside frame bounds.
    {
        let mut root = make_node("p", NodeKind::Frame, [0.0, 0.0, 160.0, 100.0]);
        root.fills = vec![solid(1.0, 1.0, 1.0, 1.0)];
        root.children = vec![NodeId::new("f")];

        let mut frame = make_node("f", NodeKind::Frame, [10.0, 10.0, 20.0, 20.0]);
        frame.opacity = 0.5;
        frame.blend_mode = BlendMode::Normal;
        frame.children = vec![NodeId::new("c")];

        let mut child = make_node("c", NodeKind::Rectangle, [0.0, 0.0, 20.0, 20.0]);
        child.fills = vec![solid(0.2, 0.3, 0.9, 1.0)];
        child.strokes = vec![Stroke {
            paint: solid(0.9, 0.1, 0.1, 1.0),
            weight: 16.0,
            align: StrokeAlign::Outside,
            ..Stroke::default()
        }];
        child.effects = vec![Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::DropShadow {
                color: ColorRgba::new(0.0, 0.0, 0.0, 0.8),
                offset_x: 40.0,
                offset_y: 12.0,
                radius: 10.0,
                spread: 4.0,
                show_shadow_behind_node: false,
            },
            color_token: None,
        }];

        let doc = build_doc(&["p"], vec![root, frame, child]);
        let res = oracle_check_with(
            &env,
            &doc,
            None,
            Target::Node("p"),
            &EditOp::SetOpacity {
                node: NodeId::new("f"),
                opacity: 0.8,
            },
        );
        assert!(matches!(res, LivePatch::Applied { .. }), "{res:?}");
    }
}
