use akort_design::ir::{
    AkDesignDocument, BlendMode, ColorRgba, Effect, EffectKind, MaskKind, NodeId, NodeKind,
    PageMeta, ResolvedView, RgbaImage,
};
use akort_design::raster::{
    RasterOptions, Rasterizer, RequestMemoryBudget, export_svg, export_svg_with_budget,
};

use crate::common::{
    MockAssets, MockIcons, MockTextShaper, make_node, pixel_at, render_svg_to_rgba, solid_paint,
};

#[test]
fn background_blur_blurs_backdrop_under_node() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 40.0, 40.0);
    let mut left = make_node("left", NodeKind::Rectangle, 0.0, 0.0, 20.0, 40.0);
    left.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    let mut right = make_node("right", NodeKind::Rectangle, 20.0, 0.0, 20.0, 40.0);
    right.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));

    let mut glass = make_node("glass", NodeKind::Rectangle, 10.0, 10.0, 20.0, 20.0);
    glass.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::BackgroundBlur { radius: 8.0 },
    });
    glass.fills.push(solid_paint(1.0, 1.0, 1.0, 0.1));

    root.children = vec![left.id.clone(), right.id.clone(), glass.id.clone()];
    for n in [root, left, right, glass] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let out = r
        .render_node(&NodeId::new("root"), &RasterOptions::default())
        .expect("bg blur render");

    let seam_outside = (2 * 40 + 19) * 4;
    assert_eq!(out.image.pixels[seam_outside], 255);
    assert_eq!(out.image.pixels[seam_outside + 2], 0);

    let seam_inside = (20 * 40 + 19) * 4;
    assert!(out.image.pixels[seam_inside] > 40);
    assert!(out.image.pixels[seam_inside + 2] > 40);
}

#[test]
fn page_honors_top_level_sibling_mask_in_raster_and_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut mask_circle = make_node("top-mask", NodeKind::Ellipse, 0.0, 0.0, 40.0, 40.0);
    mask_circle.is_mask = true;
    mask_circle.mask_kind = Some(MaskKind::Vector);
    mask_circle.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));

    let mut target_rect = make_node("top-rect", NodeKind::Rectangle, 0.0, 0.0, 40.0, 40.0);
    target_rect.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));

    doc.pages.push(PageMeta {
        id: NodeId::new("page-mask"),
        name: "Masked Page".to_owned(),
        background: None,
        root_children: vec![mask_circle.id.clone(), target_rect.id.clone()],
    });
    doc.nodes.insert(mask_circle.id.clone(), mask_circle);
    doc.nodes.insert(target_rect.id.clone(), target_rect);

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let out = r
        .render_page(&NodeId::new("page-mask"), &RasterOptions::default())
        .expect("render masked page");
    assert_eq!(out.image.width, 40);
    assert_eq!(out.image.height, 40);

    let center = ((20 * 40 + 20) * 4) as usize;
    assert_eq!(
        &out.image.pixels[center..center + 4],
        &[255_u8, 0, 0, 255][..]
    );
    assert_eq!(&out.image.pixels[0..4], &[0_u8, 0, 0, 0][..]);

    let svg = export_svg(&doc, &NodeId::new("page-mask"), &resolved, &shaper, &icons)
        .expect("export masked page svg");
    roxmltree::Document::parse(&svg).expect("masked page svg valid xml");
    usvg::Tree::from_str(&svg, &usvg::Options::default()).expect("masked page svg valid usvg");
    assert!(svg.contains("<mask "));
    assert!(svg.contains(r#"mask="url(#mask-"#));
}

#[test]
fn pass_through_partial_opacity_blends_against_external_backdrop() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let render_with_mode = |group_mode: BlendMode| {
        let mut doc = AkDesignDocument::default();
        let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 32.0, 32.0);
        root.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));

        let mut grp = make_node("grp", NodeKind::Group, 0.0, 0.0, 32.0, 32.0);
        grp.blend_mode = group_mode;
        grp.opacity = 0.5;

        let mut child = make_node("child", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
        child.blend_mode = BlendMode::Multiply;
        child.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));

        grp.children = vec![child.id.clone()];
        root.children = vec![grp.id.clone()];
        doc.nodes.insert(root.id.clone(), root);
        doc.nodes.insert(grp.id.clone(), grp);
        doc.nodes.insert(child.id.clone(), child);

        let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
        r.render_node(&NodeId::new("root"), &RasterOptions::default())
            .expect("render blend group")
    };

    let pt = render_with_mode(BlendMode::PassThrough);
    let iso = render_with_mode(BlendMode::Normal);
    let center = ((16 * 32 + 16) * 4) as usize;
    let pt_px = &pt.image.pixels[center..center + 4];
    let iso_px = &iso.image.pixels[center..center + 4];

    assert!((i32::from(pt_px[0]) - 128).abs() <= 2);
    assert!(pt_px[2] <= 2);
    assert_eq!(pt_px[3], 255);

    assert!(iso_px[2] >= 120);
    assert_ne!(pt_px, iso_px);
}

#[test]
fn sibling_masks_alpha_luminance_vector_match_in_raster_and_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut alpha_doc = AkDesignDocument::default();
    let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 32.0, 32.0);
    let mut alpha_mask = make_node("amask", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    alpha_mask.is_mask = true;
    alpha_mask.mask_kind = Some(MaskKind::Alpha);
    alpha_mask.opacity = 0.5;
    alpha_mask.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    let mut target = make_node("target", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    target.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    root.children = vec![alpha_mask.id.clone(), target.id.clone()];
    for n in [root, alpha_mask, target] {
        alpha_doc.nodes.insert(n.id.clone(), n);
    }
    let alpha_raster = Rasterizer::new(&alpha_doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("root"), &RasterOptions::default())
        .expect("render alpha mask");
    let alpha_svg = render_svg_to_rgba(
        &export_svg(&alpha_doc, &NodeId::new("root"), &resolved, &shaper, &icons)
            .expect("export alpha mask svg"),
    );
    let ar = pixel_at(&alpha_raster.image, 16, 16);
    let asvg = pixel_at(&alpha_svg, 16, 16);
    assert!((i32::from(ar[3]) - 128).abs() <= 2);
    assert!((i32::from(asvg[3]) - 128).abs() <= 2);

    let mut lum_doc = AkDesignDocument::default();
    let mut lroot = make_node("lroot", NodeKind::Frame, 0.0, 0.0, 32.0, 32.0);
    let mut lmask = make_node("lmask", NodeKind::Frame, 0.0, 0.0, 32.0, 32.0);
    lmask.is_mask = true;
    lmask.mask_kind = Some(MaskKind::Luminance);
    let mut lblack = make_node("lblack", NodeKind::Rectangle, 0.0, 0.0, 16.0, 32.0);
    lblack.fills.push(solid_paint(0.0, 0.0, 0.0, 1.0));
    let mut lwhite = make_node("lwhite", NodeKind::Rectangle, 16.0, 0.0, 16.0, 32.0);
    lwhite.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    lmask.children = vec![lblack.id.clone(), lwhite.id.clone()];
    let mut ltarget = make_node("ltarget", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    ltarget.fills.push(solid_paint(0.0, 1.0, 0.0, 1.0));
    lroot.children = vec![lmask.id.clone(), ltarget.id.clone()];
    for n in [lroot, lmask, lblack, lwhite, ltarget] {
        lum_doc.nodes.insert(n.id.clone(), n);
    }
    let lum_raster = Rasterizer::new(&lum_doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("lroot"), &RasterOptions::default())
        .expect("render luminance mask");
    let lum_svg = render_svg_to_rgba(
        &export_svg(&lum_doc, &NodeId::new("lroot"), &resolved, &shaper, &icons)
            .expect("export luminance mask svg"),
    );
    assert_eq!(pixel_at(&lum_raster.image, 8, 16)[3], 0);
    assert_eq!(pixel_at(&lum_raster.image, 24, 16), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&lum_svg, 8, 16)[3], 0);
    assert_eq!(pixel_at(&lum_svg, 24, 16), [0, 255, 0, 255]);

    let mut vec_doc = AkDesignDocument::default();
    let mut vroot = make_node("vroot", NodeKind::Frame, 0.0, 0.0, 32.0, 32.0);
    let mut vmask = make_node("vmask", NodeKind::Ellipse, 0.0, 0.0, 32.0, 32.0);
    vmask.is_mask = true;
    vmask.mask_kind = Some(MaskKind::Vector);
    vmask.fills.push(solid_paint(1.0, 0.0, 0.0, 0.5));
    let mut vtarget = make_node("vtarget", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    vtarget.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));
    let mut zero_mask = make_node("zmask", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    zero_mask.is_mask = true;
    zero_mask.mask_kind = Some(MaskKind::Alpha);
    zero_mask.opacity = 0.0;
    zero_mask.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    let mut hidden_after = make_node("after", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    hidden_after.fills.push(solid_paint(1.0, 1.0, 0.0, 1.0));
    vroot.children = vec![
        vmask.id.clone(),
        vtarget.id.clone(),
        zero_mask.id.clone(),
        hidden_after.id.clone(),
    ];
    for n in [vroot, vmask, vtarget, zero_mask, hidden_after] {
        vec_doc.nodes.insert(n.id.clone(), n);
    }
    let vec_raster = Rasterizer::new(&vec_doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("vroot"), &RasterOptions::default())
        .expect("render vector + zero opacity mask");
    let vec_svg = render_svg_to_rgba(
        &export_svg(&vec_doc, &NodeId::new("vroot"), &resolved, &shaper, &icons)
            .expect("export vector + zero opacity mask svg"),
    );
    assert_eq!(pixel_at(&vec_raster.image, 16, 16), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&vec_raster.image, 0, 0)[3], 0);
    assert_eq!(pixel_at(&vec_svg, 16, 16), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&vec_svg, 0, 0)[3], 0);
}

#[test]
fn pass_through_layer_blur_blends_against_external_backdrop() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 32.0, 32.0);
    root.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));

    let mut grp = make_node("grp", NodeKind::Group, 0.0, 0.0, 32.0, 32.0);
    grp.blend_mode = BlendMode::PassThrough;
    grp.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 4.0 },
    });

    let mut child = make_node("child", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    child.blend_mode = BlendMode::Multiply;
    child.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));

    grp.children = vec![child.id.clone()];
    root.children = vec![grp.id.clone()];
    doc.nodes.insert(root.id.clone(), root);
    doc.nodes.insert(grp.id.clone(), grp);
    doc.nodes.insert(child.id.clone(), child);

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let out = r
        .render_node(&NodeId::new("root"), &RasterOptions::default())
        .expect("render pass-through layer blur");
    let center = pixel_at(&out.image, 16, 16);
    assert!(center[0] <= 5);
    assert!(center[1] <= 5);
    assert!(center[2] <= 5);
    assert_eq!(center[3], 255);
}

#[test]
fn pass_through_blur_preserves_external_edge_and_scales_bg_blur_with_opacity() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 48.0, 48.0);
    root.clips_content = true;
    let mut bg_left = make_node("bg-l", NodeKind::Rectangle, 0.0, 0.0, 24.0, 48.0);
    bg_left.fills.push(solid_paint(0.0, 0.0, 0.0, 1.0));
    let mut bg_right = make_node("bg-r", NodeKind::Rectangle, 24.0, 0.0, 24.0, 48.0);
    bg_right.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));

    let mut grp = make_node("grp", NodeKind::Group, 2.0, 2.0, 10.0, 10.0);
    grp.blend_mode = BlendMode::PassThrough;
    grp.opacity = 0.5;
    grp.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 4.0 },
    });
    let mut child = make_node("child", NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0);
    child.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    grp.children = vec![child.id.clone()];
    root.children = vec![bg_left.id.clone(), bg_right.id.clone(), grp.id.clone()];
    for n in [root, bg_left, bg_right, grp, child] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let out = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("root"), &RasterOptions::default())
        .expect("render pass-through layer blur beside hard edge");
    assert_eq!(pixel_at(&out.image, 23, 24), [0, 0, 0, 255]);
    assert_eq!(pixel_at(&out.image, 24, 24), [255, 255, 255, 255]);
    assert!(pixel_at(&out.image, 6, 6)[0] > 60);

    let mut white_mul_doc = AkDesignDocument::default();
    let mut wm_root = make_node("wm-root", NodeKind::Frame, 0.0, 0.0, 48.0, 48.0);
    wm_root.clips_content = true;
    let mut wm_left = make_node("wm-l", NodeKind::Rectangle, 0.0, 0.0, 24.0, 48.0);
    wm_left.fills.push(solid_paint(0.0, 0.0, 0.0, 1.0));
    let mut wm_right = make_node("wm-r", NodeKind::Rectangle, 24.0, 0.0, 24.0, 48.0);
    wm_right.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    let mut wm_grp = make_node("wm-grp", NodeKind::Group, 8.0, 8.0, 32.0, 32.0);
    wm_grp.blend_mode = BlendMode::PassThrough;
    wm_grp.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 8.0 },
    });
    let mut wm_child = make_node("wm-child", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    wm_child.blend_mode = BlendMode::Multiply;
    wm_child.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    wm_grp.children = vec![wm_child.id.clone()];
    wm_root.children = vec![wm_left.id.clone(), wm_right.id.clone(), wm_grp.id.clone()];
    for n in [wm_root, wm_left, wm_right, wm_grp, wm_child] {
        white_mul_doc.nodes.insert(n.id.clone(), n);
    }
    let wm_out = Rasterizer::new(&white_mul_doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("wm-root"), &RasterOptions::default())
        .expect("render white multiply child straddling hard edge");
    assert_eq!(pixel_at(&wm_out.image, 23, 24), [0, 0, 0, 255]);
    assert_eq!(pixel_at(&wm_out.image, 24, 24), [255, 255, 255, 255]);

    let render_bg_blur = |opacity: f32| -> RgbaImage {
        let mut bg_doc = AkDesignDocument::default();
        let mut r = make_node("r", NodeKind::Frame, 0.0, 0.0, 40.0, 40.0);
        let mut left = make_node("l", NodeKind::Rectangle, 0.0, 0.0, 20.0, 40.0);
        left.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
        let mut right = make_node("ri", NodeKind::Rectangle, 20.0, 0.0, 20.0, 40.0);
        right.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));
        let mut glass = make_node("glass", NodeKind::Frame, 10.0, 10.0, 20.0, 20.0);
        glass.blend_mode = BlendMode::PassThrough;
        glass.opacity = opacity;
        glass.fills.push(solid_paint(1.0, 1.0, 1.0, 0.01));
        glass.effects.push(Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::BackgroundBlur { radius: 8.0 },
        });
        r.children = vec![left.id.clone(), right.id.clone(), glass.id.clone()];
        for n in [r, left, right, glass] {
            bg_doc.nodes.insert(n.id.clone(), n);
        }
        Rasterizer::new(&bg_doc, &resolved, &assets, &shaper, &icons)
            .render_node(&NodeId::new("r"), &RasterOptions::default())
            .expect("render background blur pass-through")
            .image
    };

    let full_blur = render_bg_blur(1.0);
    let low_blur = render_bg_blur(0.2);
    let blue_full = pixel_at(&full_blur, 19, 20)[2];
    let blue_low = pixel_at(&low_blur, 19, 20)[2];
    assert!(blue_full > 40);
    assert!(blue_low > 0);
    assert!(u16::from(blue_low) * 2 < u16::from(blue_full));
}

#[test]
fn f57_normal_node_opacity_scales_backdrop_blur_smoothly() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let render_at = |glass_opacity: Option<f32>| {
        let mut doc = AkDesignDocument::default();
        let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 40.0, 40.0);
        let mut left = make_node("left", NodeKind::Rectangle, 0.0, 0.0, 20.0, 40.0);
        left.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
        let mut right = make_node("right", NodeKind::Rectangle, 20.0, 0.0, 20.0, 40.0);
        right.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));
        root.children = vec![left.id.clone(), right.id.clone()];
        doc.nodes.insert(left.id.clone(), left);
        doc.nodes.insert(right.id.clone(), right);

        if let Some(op) = glass_opacity {
            let mut glass = make_node("glass", NodeKind::Rectangle, 10.0, 10.0, 20.0, 20.0);
            glass.blend_mode = BlendMode::Normal;
            glass.opacity = op;
            glass.fills.push(solid_paint(1.0, 1.0, 1.0, 0.01));
            glass.effects.push(Effect {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKind::BackgroundBlur { radius: 8.0 },
            });
            root.children.push(glass.id.clone());
            doc.nodes.insert(glass.id.clone(), glass);
        }
        doc.nodes.insert(root.id.clone(), root);

        Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
            .render_node(&NodeId::new("root"), &RasterOptions::default())
            .expect("render backdrop blur opacity")
    };

    let base = render_at(None);
    let low = render_at(Some(0.01));
    let mid = render_at(Some(0.5));
    let full = render_at(Some(1.0));

    let base_px = pixel_at(&base.image, 19, 20);
    let low_px = pixel_at(&low.image, 19, 20);
    let mid_px = pixel_at(&mid.image, 19, 20);
    let full_px = pixel_at(&full.image, 19, 20);

    assert_eq!(base_px, [255, 0, 0, 255]);
    assert!(low_px[2] <= 5 && low_px[0] >= 250);
    assert!(full_px[2] >= 60);
    assert!(low_px[2] < mid_px[2] && mid_px[2] < full_px[2]);
}

#[test]
fn f63_clipped_passthrough_effect_applies_antialiased_edge_coverage_once() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let render_scene = |passthrough: bool| {
        let mut doc = AkDesignDocument::default();
        let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 64.0, 64.0);
        root.is_artboard = true;
        root.clips_content = true;
        root.fills.push(solid_paint(0.0, 0.0, 0.0, 1.0));

        let mut clip_parent = make_node("clip", NodeKind::Frame, 12.0, 12.0, 40.0, 40.0);
        clip_parent.parent = Some(root.id.clone());
        clip_parent.clips_content = true;
        clip_parent.rotation = 30.0;

        let mut child = make_node("child", NodeKind::Rectangle, 0.0, 0.0, 40.0, 40.0);
        child.parent = Some(clip_parent.id.clone());
        if passthrough {
            child.blend_mode = BlendMode::PassThrough;
            child.opacity = 0.5;
            child.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
        } else {
            child.blend_mode = BlendMode::Normal;
            child.opacity = 1.0;
            child.fills.push(solid_paint(1.0, 1.0, 1.0, 0.5));
        }

        clip_parent.children = vec![child.id.clone()];
        root.children = vec![clip_parent.id.clone()];
        for n in [root, clip_parent, child] {
            doc.nodes.insert(n.id.clone(), n);
        }

        Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
            .render_node(&NodeId::new("root"), &RasterOptions::default())
            .expect("render clipped edge scene")
    };

    let pt = render_scene(true);
    let baseline = render_scene(false);

    let mut checked_edge_pixels = 0_usize;
    for y in 0..64 {
        for x in 0..64 {
            let bpx = pixel_at(&baseline.image, x, y);
            if bpx[0] >= 20 && bpx[0] <= 110 {
                let ppx = pixel_at(&pt.image, x, y);
                let diff = (i32::from(ppx[0]) - i32::from(bpx[0])).abs();
                assert!(
                    diff <= 2,
                    "antialiased clip pixel ({x}, {y}) squared coverage: pt={ppx:?} vs baseline={bpx:?}"
                );
                checked_edge_pixels += 1;
            }
        }
    }
    assert!(checked_edge_pixels >= 20);
}

#[test]
fn f68_huge_effect_parameters_do_not_overflow_or_panic() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut board = make_node("board", NodeKind::Frame, 0.0, 0.0, 32.0, 32.0);
    board.is_artboard = true;
    board.clips_content = true;

    let mut rect = make_node("huge-fx", NodeKind::Rectangle, 4.0, 4.0, 24.0, 24.0);
    rect.parent = Some(board.id.clone());
    rect.fills.push(solid_paint(1.0, 0.2, 0.2, 1.0));
    rect.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 0.0, 0.5),
            offset_x: 1e30,
            offset_y: -1e30,
            radius: 1e30,
            spread: 1e30,
            show_shadow_behind_node: true,
        },
    });
    rect.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::InnerShadow {
            color: ColorRgba::new(1.0, 1.0, 1.0, 0.5),
            offset_x: -1e30,
            offset_y: 1e30,
            radius: 1e30,
            spread: -1e30,
        },
    });
    rect.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 1e30 },
    });
    board.children = vec![rect.id.clone()];
    doc.nodes.insert(board.id.clone(), board);
    doc.nodes.insert(rect.id.clone(), rect);

    let out = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("board"), &RasterOptions::default())
        .expect("huge effect parameters must not overflow or panic");
    assert_eq!(out.image.width, 32);
    assert_eq!(out.image.height, 32);
}

#[test]
fn svg_says_when_a_luminance_mask_is_not_opaque_grey() {
    let codes = |[r, g, b, a]: [f32; 4]| {
        let mut doc = AkDesignDocument::default();
        let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 32.0, 32.0);
        let mut mask = make_node("mask", NodeKind::Frame, 0.0, 0.0, 32.0, 32.0);
        mask.is_mask = true;
        mask.mask_kind = Some(MaskKind::Luminance);
        let mut ink = make_node("ink", NodeKind::Rectangle, 4.0, 4.0, 16.0, 16.0);
        ink.fills.push(solid_paint(r, g, b, a));
        mask.children = vec![ink.id.clone()];
        let mut target = make_node("target", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
        target.fills.push(solid_paint(0.0, 1.0, 0.0, 1.0));
        root.children = vec![mask.id.clone(), target.id.clone()];
        for n in [root, mask, ink, target] {
            doc.nodes.insert(n.id.clone(), n);
        }
        let shaper = MockTextShaper::new();
        let root = NodeId::new("root");
        let (view, assets) = (ResolvedView::default(), MockAssets::new());
        let budget = RequestMemoryBudget::default();
        let svg = export_svg_with_budget(&doc, &root, &view, &assets, &shaper, &MockIcons, &budget)
            .unwrap();
        let codes = svg.diagnostics.into_iter().map(|d| d.code);
        codes.collect::<Vec<_>>()
    };
    assert!(codes([0.5, 0.5, 0.5, 1.0]).is_empty());
    for ink in [[0.8, 0.1, 0.5, 1.0], [0.5, 0.5, 0.5, 0.4]] {
        assert_eq!(codes(ink), ["SvgLuminanceMaskApproximated"], "{ink:?}");
    }
}
