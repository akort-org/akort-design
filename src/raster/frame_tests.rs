use super::*;
use crate::ir::{BlendMode, Effect, EffectKind, NodeRecord, ResolvedView};
use crate::raster::display_list::record_boolean::test_support::{node, solid};

fn render_rect(backend: RenderBackend) -> DesignResult<RasterOutput> {
    let id = NodeId::new("rect");
    let mut doc = AkDesignDocument::default();
    doc.nodes.insert(
        id.clone(),
        NodeRecord {
            id: id.clone(),
            kind: NodeKind::Rectangle,
            name: "rect".to_owned(),
            width: 16.0,
            height: 8.0,
            ..NodeRecord::default()
        },
    );
    let resolved = ResolvedView::default();
    let assets = crate::assets::WorkspaceAssetStore::new();
    let shaper = crate::text_icons::CosmicTextShaper::new();
    let icons = crate::text_icons::LucideIconResolver::new();
    let opts = RasterOptions {
        backend,
        ..RasterOptions::default()
    };
    Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons).render_node(&id, &opts)
}

fn count(output: &RasterOutput, code: &str) -> usize {
    let found = output.diagnostics.iter().filter(|diag| diag.code == code);
    found.count()
}

#[test]
fn cpu_backend_stays_on_cpu_without_a_fallback_diagnostic() {
    let output = render_rect(RenderBackend::Cpu).unwrap();
    assert_eq!(output.backend_used, ResolvedRenderBackend::Cpu);
    assert_eq!(count(&output, "GpuFallbackToCpu"), 0);
    assert_eq!(count(&output, "CpuRenderApproximation"), 0);
}

#[test]
fn only_the_picture_is_charged_when_its_encoding_starts() {
    let mut doc = AkDesignDocument::default();
    let ids: Vec<_> = (0..500).map(|i| NodeId::new(format!("r{i}"))).collect();
    for id in &ids {
        let mut rect = node(
            id.as_str(),
            NodeKind::Rectangle,
            [0.0, 0.0, 32.0, 32.0],
            &[],
        );
        rect.fills.push(solid(0.5));
        doc.nodes.insert(id.clone(), rect);
    }
    let mut frame = node("frame", NodeKind::Frame, [0.0, 0.0, 32.0, 32.0], &[]);
    frame.children = ids;
    let id = frame.id.clone();
    doc.nodes.insert(id.clone(), frame);
    let resolved = ResolvedView::default();
    let assets = crate::assets::WorkspaceAssetStore::new();
    let shaper = crate::text_icons::CosmicTextShaper::new();
    let icons = crate::text_icons::LucideIconResolver::new();
    let opts = RasterOptions {
        backend: RenderBackend::Cpu,
        ..RasterOptions::default()
    };
    let rasterizer = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let drawn = rasterizer.draw(&id, &opts, None).unwrap();
    let picture = drawn.image.pixels.len();
    assert!(
        opts.budget.peak_bytes() > 8 * picture,
        "the list was never charged"
    );
    assert_eq!(drawn.image.budget_guard.reserved_bytes(), picture);
    assert_eq!(opts.budget.current_bytes(), picture);
}

#[test]
fn each_backend_has_its_own_most_pixels() {
    const {
        assert!(PixelLimit::CPU.max < PixelLimit::GPU.max);
    }
    let error = |limit: PixelLimit, size| limit.check(size).unwrap_err().to_string();
    assert_eq!(PixelLimit::CPU.check([8192, 4096]).unwrap(), 33_554_432);
    assert_eq!(PixelLimit::GPU.check([8192, 8192]).unwrap(), 67_108_864);
    assert!(error(PixelLimit::CPU, [8192, 4097]).contains("MAX_CPU_RENDER_PIXELS"));
    let too_large = error(PixelLimit::GPU, [8192, 8193]);
    assert!(too_large.contains("for MAX_RENDER_PIXELS: actual 67117056 > max 67108864"));
    assert!(error(PixelLimit::GPU, [16_385, 1]).contains("MAX_RENDER_EDGE"));
    assert!(error(PixelLimit::GPU, [u32::MAX; 2]).contains("MAX_RENDER_EDGE"));

    assert_eq!(pixel_limit(RenderBackend::Cpu), PixelLimit::CPU);
    let blocking_gpu = cfg!(all(feature = "gpu", not(target_arch = "wasm32")));
    let of_gpu = [PixelLimit::CPU, PixelLimit::GPU][usize::from(blocking_gpu)];
    for backend in [RenderBackend::Gpu, RenderBackend::Auto] {
        assert_eq!(pixel_limit(backend), of_gpu, "{backend}");
    }
}

#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
#[test]
fn a_failed_gpu_is_replaced_only_where_the_cpu_may_draw() {
    let failed = DesignError::Render("GPU device lost".to_owned());
    assert!(ensure_cpu_can_replace_gpu([8192, 4096], &failed).is_ok());
    let error = ensure_cpu_can_replace_gpu([8192, 4097], &failed).unwrap_err();
    let error = error.to_string();
    for part in [
        "8192x4097",
        "GPU device lost",
        "MAX_CPU_RENDER_PIXELS is 33554432",
        ", MAX_RENDER_PIXELS is 67108864",
    ] {
        assert!(error.contains(part), "{part}: {error}");
    }
}

#[test]
fn auto_backend_reports_a_fallback_exactly_when_it_lands_on_cpu() {
    let output = render_rect(RenderBackend::Auto).unwrap();
    let expected = match output.backend_used {
        ResolvedRenderBackend::Gpu => 0,
        ResolvedRenderBackend::Cpu => 1,
    };
    assert_eq!(count(&output, "GpuFallbackToCpu"), expected);
    assert_eq!((output.image.width, output.image.height), (16, 8));
}

#[cfg(not(feature = "gpu"))]
#[test]
fn gpu_backend_requires_the_crate_feature() {
    let err = render_rect(RenderBackend::Gpu).unwrap_err();
    assert!(matches!(err, DesignError::UnsupportedFeature(_)));
}

/// A tap that keeps what it saw, with its own memory for the node table.
struct Seen {
    metadata: RequestMemoryBudget,
    request: RequestMemoryBudget,
    calls: Vec<Shown>,
}

struct Shown {
    head: FrameHead,
    halo_pad: u32,
    outside: Vec<NodeCrumb>,
    nodes: Vec<NodeId>,
    has_lost_nodes: bool,
    /// Of the request, while the tap looks.
    held_bytes: usize,
}

impl Seen {
    fn new(metadata_bytes: usize, request: &RequestMemoryBudget) -> Self {
        Self {
            metadata: RequestMemoryBudget::new(metadata_bytes),
            request: request.clone(),
            calls: Vec::new(),
        }
    }
}

impl FrameTap for Seen {
    fn notes(&self) -> NodeNotes<'_> {
        NodeNotes::Details { sources: None }
    }

    fn metadata(&self) -> &RequestMemoryBudget {
        &self.metadata
    }

    fn recorded(
        &mut self,
        head: FrameHead,
        list: &DisplayList,
        halo_pad: u32,
        outside: Vec<NodeCrumb>,
    ) {
        self.calls.push(Shown {
            head,
            halo_pad,
            outside,
            nodes: list.nodes().iter().map(|row| row.node_id.clone()).collect(),
            has_lost_nodes: list.nodes_lost().is_some(),
            held_bytes: self.request.current_bytes(),
        });
    }
}

/// A page with a frame around a group around a blurred rectangle.
fn nested_doc(blur: f32) -> AkDesignDocument {
    let mut leaf = node("leaf", NodeKind::Rectangle, [6.5, 7.25, 40.0, 30.0], &[]);
    leaf.fills = vec![solid(0.8)];
    leaf.effects = vec![Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: blur },
        color_token: None,
    }];
    let mut top = node("top", NodeKind::Frame, [30.4, 20.6, 90.0, 70.0], &["group"]);
    top.fills = vec![solid(0.3)];
    let group = node("group", NodeKind::Group, [5.0, 5.0, 60.0, 50.0], &["leaf"]);
    AkDesignDocument {
        pages: vec![PageMeta {
            id: NodeId::new("page"),
            name: "First".to_owned(),
            background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            background_token: None,
            root_children: vec![NodeId::new("top")],
        }],
        nodes: [top, group, leaf]
            .into_iter()
            .map(|node| (node.id.clone(), node))
            .collect(),
        ..AkDesignDocument::default()
    }
}

fn with_rasterizer<T>(doc: &AkDesignDocument, run: impl FnOnce(&Rasterizer<'_>) -> T) -> T {
    let resolved = ResolvedView::default();
    let assets = crate::assets::WorkspaceAssetStore::new();
    let shaper = crate::text_icons::CosmicTextShaper::new();
    let icons = crate::text_icons::LucideIconResolver::new();
    run(&Rasterizer::new(doc, &resolved, &assets, &shaper, &icons))
}

fn on_cpu(budget_bytes: usize) -> RasterOptions {
    RasterOptions {
        budget: RequestMemoryBudget::new(budget_bytes),
        ..RasterOptions::default()
    }
}

const MIB: usize = 1024 * 1024;

#[test]
fn a_tap_sees_the_list_once_and_changes_neither_picture_nor_memory() {
    let doc = nested_doc(4.0);
    with_rasterizer(&doc, |raster| {
        for (target, around) in [
            ("page", vec!["page"]),
            ("top", vec!["page"]),
            ("leaf", vec!["page", "top", "group"]),
        ] {
            let id = NodeId::new(target);
            let plain_opts = on_cpu(64 * MIB);
            let plain = raster.draw(&id, &plain_opts, None).unwrap();
            for (metadata, has_lost_nodes) in [(MIB, false), (16, true)] {
                let opts = on_cpu(64 * MIB);
                let mut seen = Seen::new(metadata, &opts.budget);
                let tapped = raster.draw(&id, &opts, Some(&mut seen)).unwrap();
                assert!(tapped.image.pixels == plain.image.pixels, "{target}");
                assert_eq!(tapped.diagnostics, plain.diagnostics);
                assert!(!tapped.is_budget_bound);
                let peaks = [&opts, &plain_opts].map(|opts| opts.budget.peak_bytes());
                assert_eq!(peaks[0], peaks[1], "{target}");

                let [shown] = seen.calls.as_slice() else {
                    panic!("{target}: seen {} times", seen.calls.len());
                };
                assert_eq!(shown.has_lost_nodes, has_lost_nodes);
                assert_eq!(shown.nodes.is_empty(), has_lost_nodes);
                assert!(shown.halo_pad > 0);
                // The surface is reserved before the list is recorded.
                assert!(shown.held_bytes > tapped.image.pixels.len());
                let names: Vec<&str> = (shown.outside.iter())
                    .map(|crumb| crumb.node_id.as_str())
                    .collect();
                assert_eq!(names, around);
                assert_eq!(shown.outside[0].kind, NodeKind::Canvas);
                assert_eq!(shown.outside[0].name, "First");
                assert!(shown.outside[0].occurrence_id.is_none());
                assert!(
                    shown.outside[1..]
                        .iter()
                        .all(|crumb| crumb.occurrence_id.is_some())
                );
                if target != "leaf" {
                    assert_eq!(shown.head.size, [90.0, 70.0]);
                }
            }
        }
    });
}

#[test]
fn a_list_from_elsewhere_draws_the_same_frame() {
    let doc = nested_doc(4.0);
    with_rasterizer(&doc, |raster| {
        let (id, opts) = (NodeId::new("leaf"), on_cpu(64 * MIB));
        let mut seen = Seen::new(MIB, &opts.budget);
        let recorded = raster.draw(&id, &opts, Some(&mut seen)).unwrap();
        let shown = seen.calls.remove(0);

        let list = raster.record_node(&id, &opts).unwrap().0;
        let assets = crate::assets::WorkspaceAssetStore::new();
        let pad = || shown.halo_pad;
        let again = render_frame(shown.head, &opts, &assets, || Ok(list), &pad).unwrap();
        assert!(again.image.pixels == recorded.image.pixels);
        assert_eq!(again.scale, recorded.scale);

        let output = again
            .into_output(&opts.budget, PngCompression::default())
            .unwrap();
        assert_eq!(output, raster.render_node(&id, &opts).unwrap());
    });
}

#[test]
fn nothing_is_recorded_for_a_picture_that_cannot_be_drawn() {
    let assets = crate::assets::WorkspaceAssetStore::new();
    let refused = |size, opts: &RasterOptions| {
        let head = FrameHead {
            size,
            background: None,
        };
        let record = || panic!("recorded");
        let error = render_frame(head, opts, &assets, record, &|| panic!("walked"));
        error.unwrap_err().to_string()
    };
    for backend in [RenderBackend::Cpu, RenderBackend::Auto] {
        let opts = RasterOptions {
            backend,
            ..on_cpu(1000)
        };
        assert!(refused([20_000.0, 1.0], &opts).contains("MAX_RENDER_EDGE"));
        assert!(refused([100.0, 100.0], &opts).contains("MAX_PEAK_REQUEST_BYTES"));
        let opts = RasterOptions { scale: 0.0, ..opts };
        assert!(refused([1.0, 1.0], &opts).contains("invalid raster scale"));
    }
}

#[test]
fn a_frame_says_whether_free_memory_decided_how_it_was_drawn() {
    // 1200x900, whose bands ask for 2 MiB.
    let mut doc = nested_doc(4.0);
    let top = doc.nodes.get_mut(&NodeId::new("top")).unwrap();
    (top.width, top.height) = (1200.0, 900.0);
    with_rasterizer(&doc, |raster| {
        let draw = |budget: usize| {
            let frame = raster.draw(&NodeId::new("top"), &on_cpu(budget), None);
            let frame = frame.unwrap();
            let codes = frame.diagnostics.iter().map(|diag| diag.code.clone());
            let codes: Vec<String> = codes.collect();
            (frame.is_budget_bound, codes, frame.image.pixels.to_vec())
        };
        let canvas = 1200 * 900 * 4;
        let (is_bound, codes, ample) = draw(64 * MIB);
        assert_eq!((is_bound, codes), (false, vec![]));
        // Shorter bands change no pixel, but only because the renderer is right.
        let (is_bound, codes, shortened) = draw(canvas + 3 * MIB);
        assert_eq!((is_bound, codes), (true, vec![]));
        assert!(shortened == ample);
        let (is_bound, codes, _) = draw(canvas + MIB / 2);
        assert_eq!(codes, ["SupersampleBudgetFallback"]);
        assert!(is_bound);
        let (is_bound, codes, _) = draw(canvas + 100 * 1024);
        assert_eq!(codes, ["SupersampleBudgetFallback", "CpuPassesMerged"]);
        assert!(is_bound);
    });
}

#[test]
fn a_canvas_too_wide_for_two_texels_is_drawn_at_1x_whatever_memory_is_free() {
    let mut doc = nested_doc(1.0);
    let top = doc.nodes.get_mut(&NodeId::new("top")).unwrap();
    (top.width, top.height) = (9000.0, 20.0);
    with_rasterizer(&doc, |raster| {
        let frame = raster.draw(&NodeId::new("top"), &on_cpu(64 * MIB), None);
        let frame = frame.unwrap();
        assert_eq!(frame.diagnostics[0].code, "SupersampleEdgeLimitFallback");
        assert!(!frame.is_budget_bound);
    });
}

#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
#[test]
fn auto_passes_the_same_list_on_and_reports_what_stopped_the_gpu() {
    let doc = nested_doc(4.0);
    with_rasterizer(&doc, |raster| {
        let draw = |backend, budget| {
            let opts = RasterOptions {
                backend,
                ..on_cpu(budget)
            };
            let mut seen = Seen::new(MIB, &opts.budget);
            let frame = raster.draw(&NodeId::new("top"), &opts, Some(&mut seen));
            assert_eq!(seen.calls.len(), 1, "{backend}");
            frame
        };
        let ample = draw(RenderBackend::Auto, 64 * MIB).unwrap();
        if ample.backend_used == ResolvedRenderBackend::Cpu {
            eprintln!("SKIP auto_passes_the_same_list_on: no GPU");
            return;
        }
        assert!(!ample.is_budget_bound);
        // From too little even for the CPU to too little for 2x on the GPU.
        let budgets = (30..=100).step_by(10).map(|kib| kib * 1024);
        let limited = budgets.filter_map(|budget| draw(RenderBackend::Auto, budget).ok());
        let limited: Vec<DrawnFrame> = limited.collect();
        assert!(limited.iter().all(|frame| frame.is_budget_bound));
        for backend in [ResolvedRenderBackend::Cpu, ResolvedRenderBackend::Gpu] {
            assert!(
                limited.iter().any(|frame| frame.backend_used == backend),
                "{backend:?}"
            );
        }
    });
}
