use super::super::{EmptyAssets, export_svg_with_budget};
use super::*;
use crate::ir::{
    AkDesignDocument, BlendMode, ColorRgba, CornerRadii, Paint, PaintKind, ResolvedView, Stroke,
    StrokeLook, VectorData, WidthPoint,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::{RasterOptions, Rasterizer, RenderBackend};
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

fn node(id: &str, kind: NodeKind, [x, y, w, h]: [f32; 4], children: &[&str]) -> NodeRecord {
    let mut transform = Transform2D::identity();
    (transform.m02, transform.m12) = (x, y);
    NodeRecord {
        id: NodeId::new(id),
        kind,
        transform,
        width: w,
        height: h,
        children: children.iter().map(|c| NodeId::new(*c)).collect(),
        ..NodeRecord::default()
    }
}

/// Alpha at `points` of a red square behind the outline mask `mask`, the SVG, and the codes of both.
fn masked_by(
    mut mask: NodeRecord,
    outlines: Vec<NodeRecord>,
    points: &[(usize, usize)],
) -> (Vec<u8>, String, [Vec<String>; 2]) {
    (mask.is_mask, mask.mask_kind) = (true, Some(MaskKind::Vector));
    let mut content = node("red", NodeKind::Rectangle, [0.0, 0.0, 40.0, 40.0], &[]);
    content.fills = vec![red()];
    let size = [0.0, 0.0, 40.0, 40.0];
    let root = node("root", NodeKind::Frame, size, &["mask", "red"]);
    let nodes = [root, mask, content].into_iter().chain(outlines);
    let doc = AkDesignDocument {
        nodes: nodes.map(|n| (n.id.clone(), n)).collect(),
        ..AkDesignDocument::default()
    };
    let (resolved, id) = (ResolvedView::default(), NodeId::new("root"));
    let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
    let opts = RasterOptions {
        backend: RenderBackend::Cpu,
        ..RasterOptions::default()
    };
    let png = Rasterizer::new(&doc, &resolved, &EmptyAssets, &shaper, &icons)
        .render_node(&id, &opts)
        .unwrap();
    let budget = RequestMemoryBudget::default();
    let svg = export_svg_with_budget(&doc, &id, &resolved, &EmptyAssets, &shaper, &icons, &budget)
        .unwrap();
    let width = png.image.width as usize;
    let alphas = points
        .iter()
        .map(|(x, y)| png.image.pixels[(y * width + x) * 4 + 3])
        .collect();
    let codes = [png.diagnostics, svg.diagnostics]
        .map(|diags| diags.into_iter().map(|d| d.code).collect::<Vec<_>>());
    (alphas, svg.svg, codes)
}

fn red() -> Paint {
    Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
            token_ref: None,
        },
    }
}

#[test]
fn a_group_outline_mask_is_the_union_of_its_child_outlines() {
    let mut round = node("round", NodeKind::Rectangle, [0.0, 0.0, 16.0, 40.0], &[]);
    round.corner_radii = CornerRadii {
        top_left: 8.0,
        top_right: 8.0,
        bottom_right: 8.0,
        bottom_left: 8.0,
    };
    let inner = node("inner", NodeKind::Group, [24.0, 0.0, 16.0, 40.0], &["dot"]);
    let dot = node("dot", NodeKind::Ellipse, [0.0, 0.0, 16.0, 16.0], &[]);
    let mut hidden = node("hidden", NodeKind::Rectangle, [0.0, 0.0, 40.0, 40.0], &[]);
    hidden.visible = false;
    let points = [(8, 20), (0, 0), (20, 20), (32, 8), (24, 0), (32, 30)];
    let children = ["round", "inner", "hidden"];
    let mask = node("mask", NodeKind::Group, [0.0, 0.0, 40.0, 40.0], &children);
    let (alphas, svg, codes) = masked_by(mask, vec![round, inner, dot, hidden], &points);
    assert_eq!(alphas, [255, 0, 0, 255, 0, 0]);
    assert!(
        svg.contains(r#"rx="8""#) && svg.contains("<ellipse"),
        "{svg}"
    );
    assert_eq!(codes, [Vec::<String>::new(), Vec::new()]);
}

#[test]
fn a_group_outline_mask_without_outlines_hides_its_content_and_says_so() {
    let text = node("text", NodeKind::Text, [0.0, 0.0, 40.0, 40.0], &[]);
    let mask = node("mask", NodeKind::Group, [0.0, 0.0, 40.0, 40.0], &["text"]);
    let (alphas, _, codes) = masked_by(mask, vec![text], &[(20, 20)]);
    assert_eq!(alphas, [0]);
    for codes in codes {
        assert_eq!(codes, [MISSING_MASK_OUTLINE.0, EMPTY_OUTLINE_MASK.0]);
    }
}

#[test]
fn a_subtract_outline_mask_keeps_the_ring_and_drops_the_hole() {
    let mut mask = node(
        "mask",
        NodeKind::BooleanOperation,
        [4.0, 4.0, 32.0, 32.0],
        &["outer", "hole"],
    );
    mask.boolean_op = Some(BooleanOp::Subtract);
    let outer = node("outer", NodeKind::Ellipse, [0.0, 0.0, 32.0, 32.0], &[]);
    let hole = node("hole", NodeKind::Ellipse, [8.0, 8.0, 16.0, 16.0], &[]);
    let points = [(8, 20), (32, 20), (20, 8), (20, 20), (5, 5), (1, 20)];
    let (alphas, svg, codes) = masked_by(mask, vec![outer, hole], &points);
    assert_eq!(alphas, [255, 255, 255, 0, 0, 0]);

    let tree = usvg::Tree::from_str(&svg, &usvg::Options::default()).unwrap();
    let mut pixmap = tiny_skia::Pixmap::new(40, 40).unwrap();
    let identity = tiny_skia::Transform::identity();
    resvg::render(&tree, identity, &mut pixmap.as_mut());
    let shown = points.map(|(x, y)| pixmap.pixels()[y * 40 + x].alpha() > 127);
    assert_eq!(shown, [true, true, true, false, false, false], "{svg}");
    assert_eq!(codes, [Vec::<String>::new(), Vec::new()]);
}

#[test]
fn what_the_svg_leaves_out_of_texts_and_booleans_is_reported() {
    let size = [0.0, 0.0, 40.0, 40.0];
    let mut text = node("text", NodeKind::Text, size, &[]);
    let mut boolean = node("bool", NodeKind::BooleanOperation, size, &["text", "outer"]);
    boolean.boolean_op = Some(BooleanOp::Union);
    let outer = node("outer", NodeKind::Ellipse, size, &[]);
    let (_, _, [_, codes]) = masked_by(
        node("mask", NodeKind::Group, size, &["bool"]),
        vec![boolean, text.clone(), outer],
        &[],
    );
    assert_eq!(codes, ["MissingBooleanOperand"]);

    text.strokes = vec![Stroke {
        paint: red(),
        weight: 2.0,
        ..Stroke::default()
    }];
    let root = node("root", NodeKind::Frame, size, &["text"]);
    let doc = AkDesignDocument {
        nodes: [root, text].map(|n| (n.id.clone(), n)).into(),
        ..AkDesignDocument::default()
    };
    let svg = export_svg_with_budget(
        &doc,
        &NodeId::new("root"),
        &ResolvedView::default(),
        &EmptyAssets,
        &CosmicTextShaper::new(),
        &LucideIconResolver::new(),
        &RequestMemoryBudget::default(),
    )
    .unwrap();
    let found = svg
        .diagnostics
        .iter()
        .map(|d| (d.code.as_str(), d.node_id.as_deref()));
    assert!(
        found.eq([("UndrawnStroke", Some("text"))]),
        "{:?}",
        svg.diagnostics
    );
}

#[test]
fn outline_masks_on_kinds_without_an_outline_say_so() {
    for kind in [NodeKind::Text, NodeKind::TextPath, NodeKind::Icon] {
        let mask = node("mask", kind, [0.0, 0.0, 40.0, 40.0], &[]);
        let (alphas, _, codes) = masked_by(mask, Vec::new(), &[(20, 20)]);
        assert_eq!(alphas, [0], "{kind:?}");
        for codes in codes {
            let missing = [MISSING_MASK_OUTLINE.0, EMPTY_OUTLINE_MASK.0];
            assert!(
                codes
                    .iter()
                    .map(String::as_str)
                    .skip_while(|c| *c == "TextPathFallback")
                    .eq(missing),
                "{codes:?}"
            );
        }
    }
}

#[test]
fn empty_boolean_with_stored_vector_path_exports_nothing_in_svg() {
    let size = [0.0, 0.0, 40.0, 40.0];
    let stored_vec = Some(VectorData {
        path_commands: vec!["M 0 0 L 40 0 L 40 40 L 0 40 Z".to_owned()],
        ..VectorData::default()
    });
    let mut zero_stroke_rect = node("zero", NodeKind::Rectangle, size, &[]);
    zero_stroke_rect.strokes = vec![Stroke {
        paint: red(),
        weight: 4.0,
        ..Stroke::default()
    }];
    zero_stroke_rect.stroke_look = Some(Box::new(StrokeLook {
        width_points: vec![
            WidthPoint {
                position: 0.0,
                ascent: 0.0,
                descent: 0.0,
                segment: 0,
            },
            WidthPoint {
                position: 1.0,
                ascent: 0.0,
                descent: 0.0,
                segment: 0,
            },
        ],
        dynamic: None,
        stroke_seed: None,
    }));
    let mut solid_rect = node("solid", NodeKind::Rectangle, size, &[]);
    solid_rect.fills = vec![red()];

    let render_svg_alpha = |op: BooleanOp, children: &[&str]| -> usize {
        let mut boolean = node("bool", NodeKind::BooleanOperation, size, children);
        boolean.boolean_op = Some(op);
        boolean.fills = vec![red()];
        boolean.vector = stored_vec.clone();
        let root = node("root", NodeKind::Frame, size, &["bool"]);
        let mut nodes = vec![root, boolean];
        if children.contains(&"zero") {
            nodes.push(zero_stroke_rect.clone());
        }
        if children.contains(&"solid") {
            nodes.push(solid_rect.clone());
        }
        let doc = AkDesignDocument {
            nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
            ..AkDesignDocument::default()
        };
        let svg = export_svg_with_budget(
            &doc,
            &NodeId::new("root"),
            &ResolvedView::default(),
            &EmptyAssets,
            &CosmicTextShaper::new(),
            &LucideIconResolver::new(),
            &RequestMemoryBudget::default(),
        )
        .unwrap()
        .svg;
        let tree = usvg::Tree::from_str(&svg, &usvg::Options::default()).unwrap();
        let mut pixmap = tiny_skia::Pixmap::new(40, 40).unwrap();
        resvg::render(
            &tree,
            tiny_skia::Transform::identity(),
            &mut pixmap.as_mut(),
        );
        pixmap.pixels().iter().filter(|p| p.alpha() > 0).count()
    };

    // Union of an empty stroke operand and Subtract with an empty first operand must draw nothing,
    // even when the Boolean carries a stored vector path.
    assert_eq!(
        render_svg_alpha(BooleanOp::Union, &["zero"]),
        0,
        "SVG fell back to stored path on empty Union"
    );
    assert_eq!(
        render_svg_alpha(BooleanOp::Subtract, &["zero", "solid"]),
        0,
        "SVG fell back to stored path on empty Subtract"
    );
    assert_eq!(
        render_svg_alpha(BooleanOp::Intersect, &["zero", "solid"]),
        0,
        "SVG fell back to stored path on empty Intersect"
    );
    assert_eq!(
        render_svg_alpha(BooleanOp::Exclude, &["zero"]),
        0,
        "SVG fell back to stored path on empty Exclude"
    );
    // A childless Boolean still falls back to its stored vector path.
    assert_eq!(
        render_svg_alpha(BooleanOp::Union, &[]),
        1600,
        "childless Boolean must keep its stored path"
    );
}

#[test]
fn raster_boolean_distinguishes_unevaluable_and_incomplete_from_empty() {
    let size = [0.0, 0.0, 40.0, 40.0];
    let stored_vec = Some(VectorData {
        path_commands: vec!["M 0 0 L 40 0 L 40 40 L 0 40 Z".to_owned()],
        ..VectorData::default()
    });
    let run = |children: Vec<NodeRecord>| -> (usize, Vec<String>) {
        let child_ids: Vec<NodeId> = children.iter().map(|n| n.id.clone()).collect();
        let mut boolean = node("bool", NodeKind::BooleanOperation, size, &[]);
        boolean.children = child_ids;
        boolean.boolean_op = Some(BooleanOp::Union);
        boolean.fills = vec![red()];
        boolean.vector = stored_vec.clone();
        let root = node("root", NodeKind::Frame, size, &["bool"]);
        let mut nodes = vec![root, boolean];
        nodes.extend(children);
        let doc = AkDesignDocument {
            nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
            ..AkDesignDocument::default()
        };
        let out = export_svg_with_budget(
            &doc,
            &NodeId::new("root"),
            &ResolvedView::default(),
            &EmptyAssets,
            &CosmicTextShaper::new(),
            &LucideIconResolver::new(),
            &RequestMemoryBudget::default(),
        )
        .unwrap();
        let tree = usvg::Tree::from_str(&out.svg, &usvg::Options::default()).unwrap();
        let mut pixmap = tiny_skia::Pixmap::new(40, 40).unwrap();
        resvg::render(
            &tree,
            tiny_skia::Transform::identity(),
            &mut pixmap.as_mut(),
        );
        let alpha = pixmap.pixels().iter().filter(|p| p.alpha() > 0).count();
        let codes = out.diagnostics.into_iter().map(|d| d.code).collect();
        (alpha, codes)
    };
    let make_zero_stroke = |id: String| {
        let mut r = node(&id, NodeKind::Rectangle, size, &[]);
        r.strokes = vec![Stroke {
            paint: red(),
            weight: 4.0,
            ..Stroke::default()
        }];
        r.stroke_look = Some(Box::new(StrokeLook {
            width_points: vec![
                WidthPoint {
                    position: 0.0,
                    ascent: 0.0,
                    descent: 0.0,
                    segment: 0,
                },
                WidthPoint {
                    position: 1.0,
                    ascent: 0.0,
                    descent: 0.0,
                    segment: 0,
                },
            ],
            dynamic: None,
            stroke_seed: None,
        }));
        r
    };

    // 1. 17 visible unstroked text operands -> unevaluable: must use stored path + emit diagnostic.
    let all_text: Vec<_> = (0..17)
        .map(|i| node(&format!("t{i}"), NodeKind::Text, size, &[]))
        .collect();
    let (px, codes) = run(all_text);
    assert_eq!(px, 1600, "17 text operands dropped stored Boolean path");
    assert!(
        codes.iter().any(|c| c == "BooleanMaskUnevaluable"),
        "expected BooleanMaskUnevaluable diagnostic, got {codes:?}"
    );

    // 2. 16 filled rects + 1 visible unstroked text -> incomplete: must NOT pass silently.
    let mut partial: Vec<_> = (0..16)
        .map(|i| {
            let mut r = node(
                &format!("r{i}"),
                NodeKind::Rectangle,
                [0.0, 0.0, 10.0, 10.0],
                &[],
            );
            r.fills = vec![red()];
            r
        })
        .collect();
    partial.push(node("t0", NodeKind::Text, size, &[]));
    let (px, codes) = run(partial);
    assert!(px > 0, "partial mask should still render evaluated rects");
    assert!(
        codes.iter().any(|c| c == "BooleanMaskIncomplete"),
        "partial raster mask passed silently without BooleanMaskIncomplete: {codes:?}"
    );

    // 3. 16 zero-width strokes + 1 visible unstroked text -> incomplete with zero coverage:
    //    must emit BooleanMaskIncomplete and fall back to stored path rather than silently Empty.
    let mut partial_zero: Vec<_> = (0..16).map(|i| make_zero_stroke(format!("z{i}"))).collect();
    partial_zero.push(node("t0", NodeKind::Text, size, &[]));
    let (px, codes) = run(partial_zero);
    assert_eq!(
        px, 1600,
        "incomplete empty raster mask dropped stored Boolean path"
    );
    assert!(
        codes.iter().any(|c| c == "BooleanMaskIncomplete"),
        "expected BooleanMaskIncomplete diagnostic, got {codes:?}"
    );

    // 4. 17 zero-width stroked rects -> evaluated cleanly and empty: draws nothing, no fallback.
    let all_zero: Vec<_> = (0..17).map(|i| make_zero_stroke(format!("z{i}"))).collect();
    let (px, codes) = run(all_zero);
    assert_eq!(px, 0, "17 empty stroke operands must evaluate to empty");
    assert!(
        !codes
            .iter()
            .any(|c| c == "BooleanMaskUnevaluable" || c == "BooleanMaskIncomplete"),
        "unexpected unevaluable/incomplete diagnostic on clean empty Boolean: {codes:?}"
    );
}

/// Alpha pixels and diagnostic codes of a Boolean with a stored 40 x 40 outline over `parts`.
fn stored_boolean(op: BooleanOp, top: &[&str], parts: Vec<NodeRecord>) -> (usize, Vec<String>) {
    let size = [0.0, 0.0, 40.0, 40.0];
    let mut boolean = node("bool", NodeKind::BooleanOperation, size, top);
    boolean.boolean_op = Some(op);
    boolean.fills = vec![red()];
    boolean.vector = Some(VectorData {
        path_commands: vec!["M 0 0 L 40 0 L 40 40 L 0 40 Z".to_owned()],
        ..VectorData::default()
    });
    let mut nodes = vec![node("root", NodeKind::Frame, size, &["bool"]), boolean];
    nodes.extend(parts);
    let doc = AkDesignDocument {
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        ..AkDesignDocument::default()
    };
    let out = export_svg_with_budget(
        &doc,
        &NodeId::new("root"),
        &ResolvedView::default(),
        &EmptyAssets,
        &CosmicTextShaper::new(),
        &LucideIconResolver::new(),
        &RequestMemoryBudget::default(),
    )
    .unwrap();
    let tree = usvg::Tree::from_str(&out.svg, &usvg::Options::default()).unwrap();
    let mut pixmap = tiny_skia::Pixmap::new(40, 40).unwrap();
    let ts = tiny_skia::Transform::identity();
    resvg::render(&tree, ts, &mut pixmap.as_mut());
    let alpha = pixmap.pixels().iter().filter(|p| p.alpha() > 0).count();
    (alpha, out.diagnostics.into_iter().map(|d| d.code).collect())
}

#[test]
fn a_small_boolean_says_which_operands_it_left_out() {
    let box_at = |id: &str, bx: [f32; 4]| {
        let mut r = node(id, NodeKind::Rectangle, bx, &[]);
        r.fills = vec![red()];
        r
    };
    for op in [BooleanOp::Union, BooleanOp::Subtract, BooleanOp::Exclude] {
        let parts = vec![
            box_at("r", [0.0, 0.0, 10.0, 10.0]),
            node("t", NodeKind::Text, [0.0, 0.0, 40.0, 40.0], &[]),
        ];
        let (px, codes) = stored_boolean(op, &["r", "t"], parts);
        assert_eq!(px, 100, "{op:?}");
        let said = codes.iter().any(|c| c == "MissingBooleanOperand");
        assert!(said, "{op:?} left a text out silently: {codes:?}");
    }
}

#[test]
fn an_empty_boolean_inside_a_boolean_is_empty_and_not_unknown() {
    let size = [0.0, 0.0, 40.0, 40.0];
    for op in [
        BooleanOp::Union,
        BooleanOp::Subtract,
        BooleanOp::Intersect,
        BooleanOp::Exclude,
    ] {
        let mut stroked = node("z", NodeKind::Rectangle, size, &[]);
        stroked.strokes = vec![Stroke {
            paint: red(),
            weight: 4.0,
            ..Stroke::default()
        }];
        let end = |position| WidthPoint {
            position,
            ascent: 0.0,
            descent: 0.0,
            segment: 0,
        };
        stroked.stroke_look = Some(Box::new(StrokeLook {
            width_points: vec![end(0.0), end(1.0)],
            dynamic: None,
            stroke_seed: None,
        }));
        let mut inner = node("inner", NodeKind::BooleanOperation, size, &["z"]);
        inner.boolean_op = Some(BooleanOp::Union);
        let (px, codes) = stored_boolean(op, &["inner"], vec![inner, stroked]);
        assert_eq!(px, 0, "{op:?} brought the stored outline back: {codes:?}");
        let unknown = codes.iter().any(|c| c.starts_with("BooleanMask"));
        assert!(!unknown, "{op:?}: {codes:?}");
    }
}

#[test]
fn vector_mask_svg_diagnostic_names_only_present_extras_including_texture() {
    use crate::ir::{Effect, EffectKind, PropertyValue, UnknownEffectRaw};

    let svg_mask_messages = |mut mask: NodeRecord| -> Vec<String> {
        (mask.is_mask, mask.mask_kind) = (true, Some(MaskKind::Vector));
        let mut content = node("red", NodeKind::Rectangle, [0.0, 0.0, 40.0, 40.0], &[]);
        content.fills = vec![red()];
        let root = node(
            "root",
            NodeKind::Frame,
            [0.0, 0.0, 40.0, 40.0],
            &["mask", "red"],
        );
        let doc = AkDesignDocument {
            nodes: [root, mask, content]
                .into_iter()
                .map(|n| (n.id.clone(), n))
                .collect(),
            ..AkDesignDocument::default()
        };
        let (resolved, id) = (ResolvedView::default(), NodeId::new("root"));
        let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
        let svg = export_svg_with_budget(
            &doc,
            &id,
            &resolved,
            &EmptyAssets,
            &shaper,
            &icons,
            &RequestMemoryBudget::default(),
        )
        .unwrap();
        svg.diagnostics
            .into_iter()
            .filter(|d| d.code == "VectorMaskStrokeIgnored")
            .map(|d| d.message)
            .collect()
    };

    // Unclipped texture alone: must name texture and must NOT claim strokes, shadows or blur.
    let mut tex_fields = BTreeMap::new();
    tex_fields.insert("radius".to_owned(), PropertyValue::Float(6.0));
    tex_fields.insert("clipToShape".to_owned(), PropertyValue::Bool(false));
    let mut tex_mask = node("mask", NodeKind::Rectangle, [8.0, 8.0, 24.0, 24.0], &[]);
    tex_mask.fills = vec![red()];
    tex_mask.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: "GRAIN".to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(tex_fields)),
        },
        color_token: None,
    });
    let tex_msgs = svg_mask_messages(tex_mask);
    assert_eq!(tex_msgs.len(), 1, "expected 1 diagnostic, got {tex_msgs:?}");
    assert!(
        tex_msgs[0].contains("texture")
            && !tex_msgs[0].contains("stroke")
            && !tex_msgs[0].contains("shadow")
            && !tex_msgs[0].contains("blur"),
        "unexpected texture-only mask message: {:?}",
        tex_msgs[0]
    );

    // Stroke + layer blur: must name strokes and blur, NOT shadows or texture.
    let mut sb_mask = node("mask", NodeKind::Rectangle, [8.0, 8.0, 24.0, 24.0], &[]);
    sb_mask.fills = vec![red()];
    sb_mask.strokes.push(Stroke {
        paint: red(),
        weight: 4.0,
        align: crate::ir::StrokeAlign::Outside,
        ..Stroke::default()
    });
    sb_mask.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 4.0 },
        color_token: None,
    });
    let sb_msgs = svg_mask_messages(sb_mask);
    assert_eq!(sb_msgs.len(), 1, "expected 1 diagnostic, got {sb_msgs:?}");
    assert!(
        sb_msgs[0].contains("strokes")
            && sb_msgs[0].contains("blur")
            && !sb_msgs[0].contains("shadow")
            && !sb_msgs[0].contains("texture"),
        "unexpected stroke+blur mask message: {:?}",
        sb_msgs[0]
    );
}
