use super::*;
use crate::ir::{
    AutoLayout, BlendMode, Effect, EffectKind, ExpandedInstance, NodeKind, NodeRecord,
};
use crate::limits::MAX_PEAK_REQUEST_BYTES;
use crate::raster::display_list::record_boolean::test_support::{record_root, solid};

fn make_rect(id: &str, effects: Vec<Effect>) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        kind: NodeKind::Rectangle,
        name: id.to_owned(),
        width: 100.0,
        height: 100.0,
        effects,
        ..NodeRecord::default()
    }
}

fn layer_blur(radius: f32) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius },
        color_token: None,
    }
}

fn bg_blur(radius: f32) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::BackgroundBlur { radius },
        color_token: None,
    }
}

/// A halo of this many pixels at 1280x800: one full 2x surface by default, 1x once the budget is too tight.
fn assert_chained_halo_plans(doc: &AkDesignDocument, resolved: &ResolvedView, halo: usize) {
    let plan = |budget: RequestMemoryBudget| {
        plan_banded_supersample(
            doc,
            resolved,
            None,
            &budget,
            1280,
            800,
            (1.0, BlurKernel::Tent),
        )
    };
    assert_eq!(
        plan(RequestMemoryBudget::default()),
        SupersamplePlan::Active(Bands {
            ss_w: 2560,
            scratch_h: 1600,
            band_h: 800,
            pad: 0,
            multi_band: false,
        })
    );
    assert_eq!(
        plan(RequestMemoryBudget::new(20 * 1024 * 1024)),
        SupersamplePlan::BudgetFallback {
            available_bytes: 10 * 1024 * 1024,
            required_bytes: 2560 * 4 * (2 * halo + 16) * 2,
        }
    );
}

#[test]
fn wide_screen_with_large_halo_gets_twice_the_minimum_band_within_the_budget() {
    let mut doc = AkDesignDocument::default();
    let rect = make_rect("blur-128", vec![layer_blur(128.0)]);
    doc.nodes.insert(rect.id.clone(), rect);
    let resolved = ResolvedView::default();
    let plan = |budget_bytes: usize| {
        let budget = RequestMemoryBudget::new(budget_bytes);
        plan_banded_supersample(
            &doc,
            &resolved,
            None,
            &budget,
            1920,
            1080,
            (1.0, BlurKernel::Tent),
        )
    };
    let banded = |scratch_h: u32, band_h: u32| {
        SupersamplePlan::Active(Bands {
            ss_w: 3840,
            scratch_h,
            band_h,
            pad: 144,
            multi_band: true,
        })
    };

    let min_band_bytes = 3840 * 4 * (2 * 144 + 16) * 2;
    assert!(min_band_bytes > SS_BASE_BAND_CAP_BYTES);
    assert_eq!(plan(MAX_PEAK_REQUEST_BYTES), banded(1216, 320));
    assert_eq!(plan(min_band_bytes * 2), banded(608, 16));

    let short_budget = min_band_bytes * 2 - 2;
    assert_eq!(
        plan(short_budget),
        SupersamplePlan::BudgetFallback {
            available_bytes: 3840 * 4 * 607,
            required_bytes: min_band_bytes,
        }
    );
}

#[test]
fn f183_uncapped_halo_for_large_blur_and_nested_chain() {
    let mut doc = AkDesignDocument::default();
    let rect = make_rect("blur-128", vec![layer_blur(128.0)]);
    doc.nodes.insert(rect.id.clone(), rect);
    let resolved = ResolvedView::default();
    let budget = RequestMemoryBudget::default();

    assert_eq!(
        compute_supersample_halo_pad(&doc, &resolved, None, (1.0, BlurKernel::Tent)),
        144
    );
    match plan_banded_supersample(
        &doc,
        &resolved,
        None,
        &budget,
        1280,
        800,
        (1.0, BlurKernel::Tent),
    ) {
        SupersamplePlan::Active(Bands {
            pad, multi_band, ..
        }) => {
            assert_eq!(pad, 144);
            assert!(multi_band);
        }
        other => panic!("expected Active banded 2x with pad=144, got {other:?}"),
    }

    let mut parent = make_rect("parent-blur", vec![layer_blur(128.0)]);
    parent.kind = NodeKind::Frame;
    parent.children = vec![NodeId::new("blur-128")];
    doc.nodes.insert(parent.id.clone(), parent);

    assert_eq!(
        compute_supersample_halo_pad(&doc, &resolved, None, (1.0, BlurKernel::Tent)),
        288
    );
    assert_chained_halo_plans(&doc, &resolved, 288);
    assert!(matches!(
        plan_banded_supersample(
            &doc,
            &resolved,
            None,
            &budget,
            128,
            128,
            (1.0, BlurKernel::Tent)
        ),
        SupersamplePlan::Active(Bands {
            pad: 0,
            multi_band: false,
            ..
        })
    ));
}

#[test]
fn f183_halo_respects_resolved_instance_overrides_and_visibility() {
    let doc = AkDesignDocument::default();
    let mut resolved = ResolvedView::default();
    let mut effective = make_rect(
        "inst-child",
        vec![Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::DropShadow {
                color: ColorRgba::new(0.0, 0.0, 0.0, 0.5),
                offset_x: 0.0,
                offset_y: 200.0,
                radius: 20.0,
                spread: 10.0,
                show_shadow_behind_node: true,
            },
            color_token: None,
        }],
    );
    resolved.instances.insert(
        OccurrenceId::new("inst/child"),
        ExpandedInstance {
            occurrence_id: OccurrenceId::new("inst/child"),
            source_node_id: NodeId::new("inst-child"),
            component_id: None,
            parent: None,
            children: Vec::new(),
            effective_node: effective.clone(),
        },
    );
    // DropShadow: blur = ceil(40 * 35 / 32 + 8) = 52, offset_y = 400, spread = 20 -> 472 / 2 = 236 output px.
    assert_eq!(
        compute_supersample_halo_pad(&doc, &resolved, None, (1.0, BlurKernel::Tent)),
        236
    );

    effective.visible = false;
    resolved
        .instances
        .get_mut(&OccurrenceId::new("inst/child"))
        .expect("instance exists")
        .effective_node = effective;
    assert_eq!(
        compute_supersample_halo_pad(&doc, &resolved, None, (1.0, BlurKernel::Tent)),
        0
    );
}

#[test]
fn f194_edge_limit_fallback_when_doubled_width_exceeds_max_render_edge() {
    let doc = AkDesignDocument::default();
    let resolved = ResolvedView::default();
    let budget = RequestMemoryBudget::default();

    let over_w = MAX_RENDER_EDGE / 2 + 1;
    assert_eq!(
        plan_banded_supersample(
            &doc,
            &resolved,
            None,
            &budget,
            over_w,
            128,
            (1.0, BlurKernel::Tent)
        ),
        SupersamplePlan::EdgeLimitFallback {
            ss_w: over_w * 2,
            max_edge: MAX_RENDER_EDGE,
        }
    );

    let exact_w = MAX_RENDER_EDGE / 2;
    assert!(matches!(
        plan_banded_supersample(
            &doc,
            &resolved,
            None,
            &budget,
            exact_w,
            128,
            (1.0, BlurKernel::Tent)
        ),
        SupersamplePlan::Active(Bands { .. })
    ));

    for scale in [2.5, 3.0, 4.0] {
        let plan = |width| {
            plan_banded_supersample(
                &doc,
                &resolved,
                None,
                &budget,
                width,
                128,
                (scale, BlurKernel::Tent),
            )
        };
        assert!(matches!(plan(exact_w), SupersamplePlan::Active(_)));
        assert!(matches!(
            plan(over_w),
            SupersamplePlan::EdgeLimitFallback { .. }
        ));
    }
}

#[test]
fn f183_chained_bg_blur_siblings_accumulate_and_respect_reverse_z_index() {
    let mut doc = AkDesignDocument::default();
    let mut root = make_rect("root", Vec::new());
    root.kind = NodeKind::Frame;
    let b1 = make_rect("b1", vec![bg_blur(128.0)]);
    let b2 = make_rect("b2", vec![bg_blur(128.0)]);
    root.children = vec![b1.id.clone(), b2.id.clone()];
    doc.nodes.insert(root.id.clone(), root);
    doc.nodes.insert(b1.id.clone(), b1);
    doc.nodes.insert(b2.id.clone(), b2);

    let resolved = ResolvedView::default();
    assert_eq!(
        compute_supersample_halo_pad(&doc, &resolved, None, (1.0, BlurKernel::Tent)),
        288
    );
    assert_chained_halo_plans(&doc, &resolved, 288);

    let mut rev_doc = AkDesignDocument::default();
    let mut rev_root = make_rect("rev-root", Vec::new());
    rev_root.kind = NodeKind::Frame;
    let bg = make_rect("bg", vec![bg_blur(128.0)]);
    let lb = make_rect("lb", vec![layer_blur(128.0)]);
    rev_root.children = vec![bg.id.clone(), lb.id.clone()];
    rev_doc.nodes.insert(rev_root.id.clone(), rev_root);
    rev_doc.nodes.insert(bg.id.clone(), bg);
    rev_doc.nodes.insert(lb.id.clone(), lb);
    assert_eq!(
        compute_supersample_halo_pad(&rev_doc, &resolved, None, (1.0, BlurKernel::Tent)),
        144
    );
    rev_doc
        .nodes
        .get_mut(&NodeId::new("rev-root"))
        .expect("rev-root exists")
        .auto_layout = Some(AutoLayout {
        reverse_z_index: true,
        ..AutoLayout::default()
    });
    assert_eq!(
        compute_supersample_halo_pad(&rev_doc, &resolved, None, (1.0, BlurKernel::Tent)),
        288
    );
}

#[test]
fn f183_blurs_add_up_through_isolated_groups_but_not_over_non_bg_siblings() {
    let resolved = ResolvedView::default();
    let budget = RequestMemoryBudget::default();

    let mut sib_lb_doc = AkDesignDocument::default();
    let mut root = make_rect("lb-root", Vec::new());
    root.kind = NodeKind::Frame;
    let l1 = make_rect("l1", vec![layer_blur(128.0)]);
    let l2 = make_rect("l2", vec![layer_blur(128.0)]);
    let l3 = make_rect("l3", vec![layer_blur(128.0)]);
    root.children = vec![l1.id.clone(), l2.id.clone(), l3.id.clone()];
    sib_lb_doc.nodes.insert(root.id.clone(), root);
    for n in [l1, l2, l3] {
        sib_lb_doc.nodes.insert(n.id.clone(), n);
    }
    assert_eq!(
        compute_supersample_halo_pad(&sib_lb_doc, &resolved, None, (1.0, BlurKernel::Tent)),
        144
    );
    assert!(matches!(
        plan_banded_supersample(
            &sib_lb_doc,
            &resolved,
            None,
            &budget,
            1280,
            800,
            (1.0, BlurKernel::Tent)
        ),
        SupersamplePlan::Active(Bands {
            pad: 144,
            multi_band: true,
            ..
        })
    ));

    let mut iso_doc = AkDesignDocument::default();
    let mut outer = make_rect("outer", Vec::new());
    outer.kind = NodeKind::Frame;
    let prev = make_rect("prev", vec![layer_blur(128.0)]);
    let mut group = make_rect("group", Vec::new());
    group.kind = NodeKind::Frame;
    let inner_bg = make_rect("inner-bg", vec![bg_blur(128.0)]);
    group.children = vec![inner_bg.id.clone()];
    outer.children = vec![prev.id.clone(), group.id.clone()];
    for n in [outer, prev, group, inner_bg] {
        iso_doc.nodes.insert(n.id.clone(), n);
    }
    assert_eq!(
        compute_supersample_halo_pad(&iso_doc, &resolved, None, (1.0, BlurKernel::Tent)),
        288
    );
    iso_doc
        .nodes
        .get_mut(&NodeId::new("group"))
        .expect("group exists")
        .blend_mode = BlendMode::Normal;
    assert_eq!(
        compute_supersample_halo_pad(&iso_doc, &resolved, None, (1.0, BlurKernel::Tent)),
        288
    );

    let multi_roots = [
        (OccurrenceId::new("r1"), NodeId::new("r1")),
        (OccurrenceId::new("r2"), NodeId::new("r2")),
    ];
    let mut root_doc = AkDesignDocument::default();
    root_doc
        .nodes
        .insert(NodeId::new("r1"), make_rect("r1", vec![bg_blur(128.0)]));
    root_doc
        .nodes
        .insert(NodeId::new("r2"), make_rect("r2", vec![bg_blur(128.0)]));
    assert_eq!(
        compute_supersample_halo_pad(
            &root_doc,
            &resolved,
            Some(&multi_roots),
            (1.0, BlurKernel::Tent)
        ),
        288
    );
}

#[test]
fn blocks_and_png_pixels_follow_the_rounding_setting() {
    // Sums of 2x2 bytes with their stored byte per mode, printed by the Python reference.
    const SUMS: [(u16, [u8; 2]); 8] = [
        (990, [248, 247]),
        (58, [15, 14]),
        (602, [151, 150]),
        (246, [62, 61]),
        (482, [121, 120]),
        (510, [127, 127]),
        (2, [0, 0]),
        (1020, [255, 255]),
    ];
    // Premultiplied pixels with their straight pixel per mode, from the same reference.
    const PIXELS: [([u8; 4], [[u8; 4]; 2]); 4] = [
        ([113, 0, 241, 241], [[119, 0, 255, 241], [120, 0, 255, 241]]),
        ([105, 224, 3, 224], [[120, 255, 3, 224], [119, 255, 3, 224]]),
        ([60, 117, 19, 177], [[86, 168, 27, 177], [86, 169, 27, 177]]),
        ([1, 0, 9, 0], [[255, 0, 255, 0], [255, 0, 255, 0]]),
    ];
    let mut band = Pixmap::new(4, 2).unwrap();
    for (index, (sum, _)) in SUMS.into_iter().enumerate() {
        let (block, channel, mut rest) = (index / 4, index % 4, sum);
        for texel in [0, 5, 1, 4] {
            let part = rest.min(255);
            band.data_mut()[4 * (2 * block + texel) + channel] = part as u8;
            rest -= part;
        }
    }
    let modes = [FigmaRounding::Export, FigmaRounding::Plugin];
    for (mode, rounding) in modes.into_iter().enumerate() {
        let mut halved = Pixmap::new(2, 1).unwrap();
        downsample_2x_band_into_canvas(&band, &mut halved, [0, 0, 1], rounding, 255);
        assert_eq!(halved.data(), SUMS.map(|(_, stored)| stored[mode]));

        let budget = RequestMemoryBudget::default();
        let (mut canvas, reservation) = alloc_budgeted_pixmap(&budget, 4, 1).unwrap();
        let premultiplied = PIXELS.map(|(pixel, _)| pixel);
        let bytes = premultiplied.as_flattened();
        canvas.data_mut().copy_from_slice(bytes);
        let image = straight_image(canvas, reservation, rounding);
        let straight = PIXELS.map(|(_, straight)| straight[mode]);
        assert_eq!(image.pixels, straight.as_flattened());
    }
}

#[test]
fn a_plan_that_is_not_short_of_memory_is_the_plan_of_unlimited_memory() {
    let sizes = [
        [1, 1],
        [90, 70],
        [1280, 800],
        [1920, 1080],
        [8192, 40],
        [8193, 40],
    ];
    let mut found = [0; 2];
    for size in sizes {
        for pad in [0, 9, 144, 4000] {
            for factor in [1, 2] {
                for shift in 10..30 {
                    let available = 3 << shift;
                    let plan = |available| plan_bands(available, size, 1.0, factor, pad);
                    let is_short = is_short_of_memory(available, size, factor, pad);
                    found[usize::from(is_short)] += 1;
                    if !is_short {
                        assert_eq!(plan(available), plan(usize::MAX), "{size:?} {factor} {pad}");
                    }
                }
            }
        }
    }
    assert!(found.iter().all(|count| *count > 0), "{found:?}");
}

#[test]
fn a_replay_that_is_set_up_apart_draws_the_texels_of_the_frame() {
    const ROW: i32 = 10;
    const PAD: u32 = 12;
    let mut rect = make_rect("rect", vec![layer_blur(3.0)]);
    (rect.transform.m02, rect.transform.m12) = (3.3, 4.7);
    (rect.width, rect.height) = (20.0, 12.0);
    rect.fills = vec![solid(0.7)];
    let recorded = || {
        let mut list = record_root(vec![rect.clone()], &ResolvedView::default(), "rect");
        list.crop_bounds = [1.25, 2.5, 30.0, 24.0];
        list
    };
    for rounding in [FigmaRounding::Export, FigmaRounding::Plugin] {
        let opts = RasterOptions {
            scale: 1.5,
            rounding,
            ..RasterOptions::default()
        };
        let (list, assets) = (recorded(), crate::assets::WorkspaceAssetStore::new());
        let mut backend = CpuTinySkiaBackend::new(&assets, opts.budget.clone());
        let (whole, eff_scale) =
            set_up_replay(&mut backend, &list, opts.scale, 2, rounding, opts.look);
        assert_eq!((eff_scale, backend.supersample), (3.0, 2));

        let mut drawn_row = Pixmap::new(45, 1).unwrap();
        for (pass, weight) in PASSES_IN_ORDER {
            let mut band = Pixmap::new(90, 2 * (2 * PAD + 1)).unwrap();
            let shift = -2.0 * (ROW - PAD as i32) as f32;
            let params = CpuReplayParams {
                viewport_ts: Transform::from_translate(0.0, shift).pre_concat(whole),
                eff_scale,
                passes: Passes::One(pass),
                band_cull_active: false,
                band_cull_pad_px: 0.0,
            };
            let mut found = Vec::new();
            let replayed = backend.replay_into_pixmap(&list, &mut band, params, &mut found);
            replayed.unwrap();
            let rows = [PAD, 0, 1];
            downsample_2x_band_into_canvas(&band, &mut drawn_row, rows, rounding, weight);
        }
        let row = straight_image(drawn_row, opts.budget.try_reserve(0).unwrap(), rounding);

        let head = FrameHead {
            size: [30.0, 24.0],
            background: None,
        };
        let frame = draw_on_cpu(head, &opts, &assets, None, || Ok(list), &|| PAD).unwrap();
        let start = ROW as usize * 45 * 4;
        assert_eq!(row.pixels[..], frame.image.pixels[start..start + 45 * 4]);
        assert!(
            row.pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] > 0)
        );
    }
}
