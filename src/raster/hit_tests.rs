use std::collections::BTreeMap;

use super::{HitGrid, hits_at};
use crate::assets::WorkspaceAssetStore;
use crate::ir::{
    AkDesignDocument, BlendMode, BlurLook, BooleanOp, ColorRgba, CornerRadii, Effect, EffectKind,
    FigmaRounding, FontSpec, GradientInterpolation, GradientStop, ImageScaleMode, MaskKind, NodeId,
    NodeKind, NodeRecord, OccurrenceId, PageMeta, Paint, PaintKind, ResolvedView, RgbaImage,
    Stroke, StrokeAlign, StrokeCap, StrokeJoin, TextData, TextStyle, Transform2D, VectorData,
};
use crate::limits::{DesignLimits, RequestMemoryBudget, ReservationHandle};
use crate::raster::display_list::{
    DisplayList, MAX_FRAME_METADATA_BYTES, NodeNotes, PaintCmd, PathData, PathFillRule,
    ProvenanceId, RecordContext, RecordInputs, record_page_frame, record_scene,
};
use crate::raster::surface::encode_rgba_png_deterministic;
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};
use crate::traits::{AssetLookup, IconResolver};

pub(super) const MIB: usize = 1024 * 1024;
pub(super) const RED: ColorRgba = ColorRgba {
    r: 1.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};
pub(super) const GREEN: ColorRgba = ColorRgba {
    r: 0.0,
    g: 1.0,
    b: 0.0,
    a: 1.0,
};
pub(super) const BLUE: ColorRgba = ColorRgba {
    r: 0.0,
    g: 0.0,
    b: 1.0,
    a: 1.0,
};
pub(super) const WHITE: ColorRgba = ColorRgba {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 1.0,
};
pub(super) const BLACK: ColorRgba = ColorRgba {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};

struct MapAssets(BTreeMap<String, Vec<u8>>);

impl AssetLookup for MapAssets {
    fn get_asset(&self, hash: &str) -> Option<&[u8]> {
        self.0.get(hash).map(Vec::as_slice)
    }
}

struct FilledHalfIconResolver;

impl IconResolver for FilledHalfIconResolver {
    fn resolve_svg(&self, name: &str) -> Option<&'static str> {
        match name {
            "filled-half" => Some(
                "<svg xmlns='http://www.w3.org/2000/svg' width='24' height='24' viewBox='0 0 24 24'><path d='M12 0 H24 V24 H12 Z' fill='currentColor'/></svg>",
            ),
            _ => None,
        }
    }

    fn list_icons(&self) -> Vec<&'static str> {
        vec!["filled-half"]
    }
}

pub(super) fn solid(color: ColorRgba) -> Paint {
    Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color,
            token_ref: None,
        },
    }
}

pub(super) fn node(
    id: &str,
    kind: NodeKind,
    [x, y, w, h]: [f32; 4],
    children: &[&str],
) -> NodeRecord {
    let mut transform = Transform2D::identity();
    (transform.m02, transform.m12) = (x, y);
    NodeRecord {
        id: NodeId::new(id),
        name: id.to_owned(),
        kind,
        transform,
        width: w,
        height: h,
        children: children.iter().map(|c| NodeId::new(*c)).collect(),
        ..NodeRecord::default()
    }
}

pub(super) fn rect_node(id: &str, xywh: [f32; 4], color: ColorRgba) -> NodeRecord {
    let mut n = node(id, NodeKind::Rectangle, xywh, &[]);
    n.fills = vec![solid(color)];
    n
}

pub(super) fn frame_node(id: &str, xywh: [f32; 4], children: &[&str]) -> NodeRecord {
    let mut f = node(id, NodeKind::Frame, xywh, children);
    f.clips_content = false;
    f
}

pub(super) fn doc_with(nodes: Vec<NodeRecord>, roots: &[&str]) -> AkDesignDocument {
    let mut map: BTreeMap<NodeId, NodeRecord> =
        nodes.into_iter().map(|n| (n.id.clone(), n)).collect();
    let pairs: Vec<(NodeId, NodeId)> = map
        .values()
        .flat_map(|p| p.children.iter().map(move |c| (c.clone(), p.id.clone())))
        .collect();
    for (child, parent) in pairs {
        if let Some(rec) = map.get_mut(&child) {
            rec.parent = Some(parent);
        }
    }
    AkDesignDocument {
        nodes: map,
        pages: vec![PageMeta {
            id: NodeId::new("page"),
            name: "page".to_owned(),
            background: None,
            background_token: None,
            root_children: roots.iter().map(|r| NodeId::new(*r)).collect(),
        }],
        ..AkDesignDocument::default()
    }
}

pub(super) fn record_doc(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    crop: [f32; 4],
    notes: NodeNotes<'_>,
    icons: &dyn IconResolver,
) -> DisplayList {
    let shaper = CosmicTextShaper::new();
    let inputs = RecordInputs {
        doc,
        resolved,
        shaper: &shaper,
        icons,
        prepared: None,
        cosmic_shaper: Some(&shaper),
        limits: DesignLimits::default(),
        budget: RequestMemoryBudget::new(32 * MIB),
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    let roots: Vec<_> = doc.pages[0]
        .root_children
        .iter()
        .map(|id| (OccurrenceId::new(id.as_str()), id.clone()))
        .collect();
    let metadata = RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES);
    record_page_frame(inputs, &roots, crop, None, notes, &metadata)
        .unwrap()
        .0
}

pub(super) fn build_with_ctx(
    nodes: Vec<NodeRecord>,
    crop: [f32; 4],
    build: impl FnOnce(&mut RecordContext<'_>),
) -> DisplayList {
    let doc = doc_with(nodes, &[]);
    let resolved = ResolvedView::default();
    let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
    let inputs = RecordInputs {
        doc: &doc,
        resolved: &resolved,
        shaper: &shaper,
        icons: &icons,
        prepared: None,
        cosmic_shaper: None,
        limits: DesignLimits::default(),
        budget: RequestMemoryBudget::new(16 * MIB),
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    let mut ctx = RecordContext::new(inputs, crop, None).unwrap();
    build(&mut ctx);
    ctx.finish_with_diagnostics().0
}

pub(super) fn record_named(ctx: &mut RecordContext<'_>, name: &str) {
    let occ = OccurrenceId::new(name);
    let src = NodeId::new(name);
    record_scene::record_node_subtree(ctx, &occ, &src, Transform2D::identity(), None, None)
        .unwrap();
}

pub(super) fn grid(pixel: [u32; 2], size: [u32; 2]) -> HitGrid {
    HitGrid {
        pixel,
        size,
        scale: 1.0,
        rounding: FigmaRounding::Export,
        look: BlurLook::DEFAULT,
        halo_pad: 0,
    }
}

pub(super) fn hit_names(
    list: &DisplayList,
    g: HitGrid,
    limit: usize,
    assets: &dyn AssetLookup,
) -> Vec<String> {
    let budget = RequestMemoryBudget::new(16 * MIB);
    let result = hits_at(list, g, limit, assets, &budget).unwrap();
    assert_eq!(result.unproven, []);
    result
        .hits
        .into_iter()
        .map(|id| {
            list.nodes()[id.0 as usize]
                .occurrence_id
                .as_str()
                .to_owned()
        })
        .collect()
}

pub(super) fn hit_ids(list: &DisplayList, g: HitGrid, limit: usize) -> Vec<ProvenanceId> {
    let budget = RequestMemoryBudget::new(16 * MIB);
    let assets = WorkspaceAssetStore::new();
    hits_at(list, g, limit, &assets, &budget).unwrap().hits
}

fn effect(kind: EffectKind) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind,
        color_token: None,
    }
}

#[test]
fn table_2_4_shapes_strokes_booleans_and_non_hits() {
    let icons = LucideIconResolver::new();
    let assets = WorkspaceAssetStore::new();
    let crop = [0.0, 0.0, 220.0, 100.0];

    let mut rounded = rect_node("rounded", [0.0, 0.0, 30.0, 30.0], RED);
    rounded.corner_radii = CornerRadii::uniform(12.0);
    let mut ellipse = node("ellipse", NodeKind::Ellipse, [35.0, 0.0, 30.0, 30.0], &[]);
    ellipse.fills = vec![solid(GREEN)];
    let mut tri = node("triangle", NodeKind::Vector, [70.0, 0.0, 30.0, 30.0], &[]);
    tri.vector = Some(VectorData {
        path_commands: vec!["M 15 0 L 30 30 L 0 30 Z".to_owned()],
        winding_rule: Some("nonzero".to_owned()),
        ..VectorData::default()
    });
    tri.fills = vec![solid(BLUE)];
    let mut dashed = node("dashed", NodeKind::Line, [105.0, 15.0, 44.0, 0.0], &[]);
    dashed.strokes = vec![Stroke {
        paint: solid(RED),
        weight: 4.0,
        align: StrokeAlign::Center,
        cap: StrokeCap::TriangleArrow,
        join: StrokeJoin::Miter,
        dash_pattern: vec![8.0, 24.0],
        ..Stroke::default()
    }];
    let op_a = rect_node("op_a", [0.0, 0.0, 16.0, 16.0], RED);
    let op_b = rect_node("op_b", [10.0, 0.0, 16.0, 16.0], RED);
    let mut bool_node = node(
        "bool_union",
        NodeKind::BooleanOperation,
        [155.0, 5.0, 26.0, 16.0],
        &["op_a", "op_b"],
    );
    bool_node.boolean_op = Some(BooleanOp::Union);
    bool_node.fills = vec![solid(GREEN)];
    bool_node.strokes = vec![Stroke {
        paint: solid(BLUE),
        weight: 4.0,
        align: StrokeAlign::Outside,
        ..Stroke::default()
    }];
    let empty_frame = frame_node("empty_frame", [0.0, 40.0, 30.0, 30.0], &[]);
    let empty_group = node(
        "empty_group",
        NodeKind::Group,
        [35.0, 40.0, 30.0, 30.0],
        &[],
    );
    let mut hidden = rect_node("hidden", [70.0, 40.0, 30.0, 30.0], RED);
    hidden.visible = false;
    let mut zero_opacity = rect_node("zero_opacity", [105.0, 40.0, 30.0, 30.0], RED);
    zero_opacity.opacity = 0.0;
    let mut effects_only = node(
        "effects_only",
        NodeKind::Rectangle,
        [140.0, 40.0, 30.0, 30.0],
        &[],
    );
    effects_only.effects = vec![
        effect(EffectKind::DropShadow {
            color: BLACK,
            offset_x: 6.0,
            offset_y: 6.0,
            radius: 4.0,
            spread: 2.0,
            show_shadow_behind_node: true,
        }),
        effect(EffectKind::InnerShadow {
            color: BLACK,
            offset_x: 2.0,
            offset_y: 2.0,
            radius: 2.0,
            spread: 0.0,
        }),
        effect(EffectKind::BackgroundBlur { radius: 6.0 }),
    ];

    let root = frame_node(
        "root",
        crop,
        &[
            "rounded",
            "ellipse",
            "triangle",
            "dashed",
            "bool_union",
            "empty_frame",
            "empty_group",
            "hidden",
            "zero_opacity",
            "effects_only",
        ],
    );
    let doc = doc_with(
        vec![
            root,
            rounded,
            ellipse,
            tri,
            dashed,
            bool_node,
            op_a,
            op_b,
            empty_frame,
            empty_group,
            hidden,
            zero_opacity,
            effects_only,
        ],
        &["root"],
    );
    let list = record_doc(
        &doc,
        &ResolvedView::default(),
        crop,
        NodeNotes::Provenance,
        &icons,
    );
    let sz = [220, 100];

    assert_eq!(
        hit_names(&list, grid([15, 15], sz), 8, &assets),
        ["rounded"]
    );
    assert!(hit_names(&list, grid([1, 1], sz), 8, &assets).is_empty());
    assert_eq!(
        hit_names(&list, grid([50, 15], sz), 8, &assets),
        ["ellipse"]
    );
    assert!(hit_names(&list, grid([36, 1], sz), 8, &assets).is_empty());
    assert_eq!(
        hit_names(&list, grid([85, 25], sz), 8, &assets),
        ["triangle"]
    );
    assert!(hit_names(&list, grid([72, 2], sz), 8, &assets).is_empty());
    assert_eq!(
        hit_names(&list, grid([109, 15], sz), 8, &assets),
        ["dashed"]
    );
    assert!(hit_names(&list, grid([127, 15], sz), 8, &assets).is_empty());
    assert_eq!(
        hit_names(&list, grid([143, 15], sz), 8, &assets),
        ["dashed"]
    );
    assert_eq!(
        hit_names(&list, grid([165, 13], sz), 8, &assets),
        ["bool_union"]
    );
    assert_eq!(
        hit_names(&list, grid([153, 13], sz), 8, &assets),
        ["bool_union"]
    );
    for pt in [
        [15, 55],
        [50, 55],
        [85, 55],
        [120, 55],
        [155, 55],
        [173, 73],
    ] {
        assert!(hit_names(&list, grid(pt, sz), 8, &assets).is_empty());
    }
}

#[test]
fn table_2_4_transparent_image_and_fading_gradient_count_as_opaque() {
    let icons = LucideIconResolver::new();
    let crop = [0.0, 0.0, 80.0, 40.0];
    let clear_img = RgbaImage {
        width: 4,
        height: 4,
        pixels: vec![0_u8; 64],
        budget_guard: ReservationHandle::default(),
    };
    let mut asset_map = BTreeMap::new();
    asset_map.insert(
        "clear_img".to_owned(),
        encode_rgba_png_deterministic(&clear_img).unwrap(),
    );
    let assets = MapAssets(asset_map);

    let mut img_node = node("img", NodeKind::Rectangle, [0.0, 0.0, 30.0, 30.0], &[]);
    img_node.fills = vec![Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Image {
            asset_hash: "clear_img".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            rotation: 0.0,
            filters: None,
        },
    }];
    let mut grad_node = node("grad", NodeKind::Rectangle, [40.0, 0.0, 30.0, 30.0], &[]);
    grad_node.fills = vec![Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientLinear {
            stops: vec![
                GradientStop {
                    position: 0.0,
                    color: ColorRgba::new(1.0, 0.0, 0.0, 0.0),
                    token_ref: None,
                },
                GradientStop {
                    position: 1.0,
                    color: ColorRgba::new(0.0, 0.0, 1.0, 0.0),
                    token_ref: None,
                },
            ],
            transform: Transform2D::identity(),
            interpolation: GradientInterpolation::default(),
        },
    }];
    let root = frame_node("root", crop, &["img", "grad"]);
    let doc = doc_with(vec![root, img_node, grad_node], &["root"]);
    let list = record_doc(
        &doc,
        &ResolvedView::default(),
        crop,
        NodeNotes::Provenance,
        &icons,
    );
    assert_eq!(
        hit_names(&list, grid([15, 15], [80, 40]), 8, &assets),
        ["img"]
    );
    assert_eq!(
        hit_names(&list, grid([55, 15], [80, 40]), 8, &assets),
        ["grad"]
    );
}

#[test]
fn table_2_4_clips_inverted_clips_and_masks_never_hit_mask_layer() {
    let icons = LucideIconResolver::new();
    let assets = WorkspaceAssetStore::new();
    let crop = [0.0, 0.0, 120.0, 40.0];

    let mut clip_frame = frame_node("clip_frame", [0.0, 0.0, 20.0, 20.0], &["clipped"]);
    clip_frame.clips_content = true;
    let clipped = rect_node("clipped", [0.0, 0.0, 35.0, 20.0], RED);

    let mut alpha_mask = rect_node("alpha_mask", [40.0, 0.0, 15.0, 30.0], WHITE);
    alpha_mask.is_mask = true;
    alpha_mask.mask_kind = Some(MaskKind::Alpha);
    let alpha_target = rect_node("alpha_target", [40.0, 0.0, 30.0, 30.0], BLUE);
    let alpha_group = frame_node(
        "alpha_group",
        [0.0, 0.0, 120.0, 40.0],
        &["alpha_mask", "alpha_target"],
    );

    // Translucent black stays Luminance (an opaque square covering all siblings acts as Alpha in Figma).
    let mut lum_mask = rect_node(
        "lum_mask",
        [80.0, 0.0, 30.0, 30.0],
        ColorRgba::new(0.0, 0.0, 0.0, 0.5),
    );
    lum_mask.is_mask = true;
    lum_mask.mask_kind = Some(MaskKind::Luminance);
    let lum_target = rect_node("lum_target", [80.0, 0.0, 30.0, 30.0], GREEN);
    let lum_group = frame_node(
        "lum_group",
        [0.0, 0.0, 120.0, 40.0],
        &["lum_mask", "lum_target"],
    );

    let root = frame_node("root", crop, &["clip_frame", "alpha_group", "lum_group"]);
    let doc = doc_with(
        vec![
            root,
            clip_frame,
            clipped,
            alpha_group,
            alpha_mask,
            alpha_target,
            lum_group,
            lum_mask,
            lum_target,
        ],
        &["root"],
    );
    let list = record_doc(
        &doc,
        &ResolvedView::default(),
        crop,
        NodeNotes::Provenance,
        &icons,
    );
    let sz = [120, 40];
    assert_eq!(
        hit_names(&list, grid([10, 10], sz), 8, &assets),
        ["clipped"]
    );
    assert!(hit_names(&list, grid([28, 10], sz), 8, &assets).is_empty());
    assert_eq!(
        hit_names(&list, grid([47, 15], sz), 8, &assets),
        ["alpha_target"]
    );
    assert!(hit_names(&list, grid([62, 15], sz), 8, &assets).is_empty());
    assert!(hit_names(&list, grid([95, 15], sz), 8, &assets).is_empty());

    let inv_list = build_with_ctx(
        vec![rect_node("inv_target", [0.0, 0.0, 40.0, 40.0], RED)],
        [0.0, 0.0, 40.0, 40.0],
        |ctx| {
            let hole = ctx
                .builder
                .push_path(PathData::rect([10.0, 10.0, 30.0, 30.0]))
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::PushClip {
                    path: hole,
                    fill_rule: PathFillRule::NonZero,
                    transform: Transform2D::identity(),
                    inverted: true,
                })
                .unwrap();
            record_named(ctx, "inv_target");
            ctx.builder.push_cmd(PaintCmd::PopClip).unwrap();
        },
    );
    assert_eq!(
        hit_names(&inv_list, grid([5, 5], [40, 40]), 8, &assets),
        ["inv_target"]
    );
    assert!(hit_names(&inv_list, grid([20, 20], [40, 40]), 8, &assets).is_empty());
}

#[test]
fn table_2_4_closed_form_blurred_rect_and_inlined_child() {
    let icons = LucideIconResolver::new();
    let assets = WorkspaceAssetStore::new();
    let crop = [0.0, 0.0, 90.0, 50.0];

    let mut blurred = rect_node("blurred_rect", [10.0, 10.0, 20.0, 20.0], RED);
    blurred.effects = vec![effect(EffectKind::LayerBlur { radius: 8.0 })];
    let mut bare_frame = frame_node("bare_frame", [45.0, 5.0, 35.0, 35.0], &["inlined_dot"]);
    bare_frame.effects = vec![effect(EffectKind::LayerBlur { radius: 8.0 })];
    let inlined_dot = rect_node("inlined_dot", [10.0, 10.0, 14.0, 14.0], GREEN);

    let root = frame_node("root", crop, &["blurred_rect", "bare_frame"]);
    let doc = doc_with(vec![root, blurred, bare_frame, inlined_dot], &["root"]);
    let list = record_doc(
        &doc,
        &ResolvedView::default(),
        crop,
        NodeNotes::Provenance,
        &icons,
    );
    let sz = [90, 50];

    assert_eq!(
        hit_names(&list, grid([20, 20], sz), 8, &assets),
        ["blurred_rect"]
    );
    assert!(hit_names(&list, grid([6, 20], sz), 8, &assets).is_empty());
    let dot_row = list
        .nodes()
        .iter()
        .find(|r| r.occurrence_id.as_str() == "inlined_dot")
        .expect("inlined child row");
    assert!(dot_row.is_inlined);
    assert_eq!(
        hit_names(&list, grid([62, 22], sz), 8, &assets),
        ["inlined_dot"]
    );
    assert!(hit_names(&list, grid([47, 22], sz), 8, &assets).is_empty());
}

#[test]
fn gradient_text_and_filled_icon_box_hits_equal_with_and_without_details() {
    let assets = WorkspaceAssetStore::new();
    let crop = [0.0, 0.0, 120.0, 50.0];

    let mut grad_text = node("grad_text", NodeKind::Text, [5.0, 5.0, 60.0, 30.0], &[]);
    grad_text.text = Some(TextData {
        content: "I".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                ..FontSpec::default()
            },
            font_size: 14.0,
            ..TextStyle::default()
        },
        ..TextData::default()
    });
    grad_text.fills = vec![Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientLinear {
            stops: vec![
                GradientStop {
                    position: 0.0,
                    color: RED,
                    token_ref: None,
                },
                GradientStop {
                    position: 1.0,
                    color: BLUE,
                    token_ref: None,
                },
            ],
            transform: Transform2D::identity(),
            interpolation: GradientInterpolation::default(),
        },
    }];
    let mut filled_icon = node("filled_icon", NodeKind::Icon, [75.0, 5.0, 30.0, 30.0], &[]);
    filled_icon.icon_name = Some("filled-half".to_owned());
    filled_icon.fills = vec![solid(GREEN)];

    let root = frame_node("root", crop, &["grad_text", "filled_icon"]);
    let doc = doc_with(vec![root, grad_text, filled_icon], &["root"]);
    let resolved = ResolvedView::default();
    let without_details = record_doc(
        &doc,
        &resolved,
        crop,
        NodeNotes::Provenance,
        &FilledHalfIconResolver,
    );
    let with_details = record_doc(
        &doc,
        &resolved,
        crop,
        NodeNotes::Details { sources: None },
        &FilledHalfIconResolver,
    );
    assert!(without_details.node_details().is_empty());
    assert_eq!(
        with_details.node_details().len(),
        with_details.nodes().len()
    );

    let sz = [120, 50];
    for (pt, expected) in [
        ([55, 20], vec!["grad_text"]),
        ([80, 20], vec!["filled_icon"]),
        ([98, 20], vec!["filled_icon"]),
        ([70, 20], vec![]),
    ] {
        assert_eq!(
            hit_names(&without_details, grid(pt, sz), 8, &assets),
            expected
        );
        assert_eq!(hit_names(&with_details, grid(pt, sz), 8, &assets), expected);
        assert_eq!(
            hit_ids(&without_details, grid(pt, sz), 8),
            hit_ids(&with_details, grid(pt, sz), 8),
        );
    }
}
