#![forbid(unsafe_code)]

#[cfg(feature = "gpu")]
#[allow(dead_code)]
#[path = "../support/gradient_angle.rs"]
mod angled;
#[cfg(feature = "gpu")]
mod backend_contract;
#[cfg(feature = "gpu")]
mod blend_cells;
#[cfg(feature = "gpu")]
mod blends_gradients;
#[cfg(feature = "gpu")]
#[allow(dead_code)]
#[path = "../support/boolean_scaling.rs"]
mod boolean_cases;
#[cfg(feature = "gpu")]
mod boolean_scaling;
#[cfg(feature = "gpu")]
mod closed_form;
#[cfg(feature = "gpu")]
mod constant_gradients;
#[cfg(feature = "gpu")]
mod effects_masks;
#[cfg(feature = "gpu")]
mod extreme_numbers;
#[cfg(feature = "gpu")]
mod glass_edges;
#[cfg(feature = "gpu")]
mod glass_effect;
#[cfg(feature = "gpu")]
mod glass_review;
#[cfg(feature = "gpu")]
mod glass_shapes;
#[cfg(feature = "gpu")]
mod gradient_angle;
#[cfg(feature = "gpu")]
mod large_edges;
#[cfg(feature = "gpu")]
mod list_cache;
#[cfg(feature = "gpu")]
mod looks;
#[cfg(feature = "gpu")]
mod noise_limits_and_e1;
#[cfg(feature = "gpu")]
mod noise_oracle_compare;
#[cfg(feature = "gpu")]
mod noise_rtx4090_probe;
#[cfg(feature = "gpu")]
mod noise_texture;
#[cfg(feature = "gpu")]
mod o4_groups;
#[cfg(feature = "gpu")]
mod primitives;
#[cfg(feature = "gpu")]
mod progressive_blur;
#[cfg(feature = "gpu")]
mod scales;
#[path = "../support/skip.rs"]
mod skip;
#[cfg(feature = "gpu")]
mod texture_effect;
#[cfg(feature = "gpu")]
mod tight_work;
#[cfg(feature = "gpu")]
mod token_alpha;
#[cfg(feature = "gpu")]
#[allow(dead_code)]
#[path = "../support/token_alpha.rs"]
mod token_alpha_fixtures;
#[cfg(feature = "gpu")]
mod variable_width;
#[cfg(feature = "gpu")]
mod wavering;

#[cfg(feature = "gpu")]
use harness::*;

#[cfg(not(feature = "gpu"))]
#[test]
fn gpu_parity_needs_the_gpu_feature() {
    skip::without_gpu("gpu_parity_tests", "built without the `gpu` crate feature");
}

#[cfg(feature = "gpu")]
mod harness {
    use std::collections::BTreeMap;
    use std::fmt;
    use std::sync::OnceLock;

    use akort_design::error::{DesignError, DesignResult};
    use akort_design::ir::{
        AkDesignDocument, BlendMode, BlurLook, CapabilityDiagnostic, ColorRgba, Effect, EffectKind,
        FigmaRounding, NodeId, NodeKind, NodeRecord, Paint, PaintKind, ResolvedView, RgbaImage,
        Transform2D,
    };
    use akort_design::limits::ReservationHandle;
    use akort_design::raster::display_list::DisplayList;
    use akort_design::raster::gpu::device::GpuContext;
    use akort_design::raster::gpu::render_display_list_blocking;
    use akort_design::raster::gpu::replay::GpuReplayTarget;
    use akort_design::raster::{
        RasterOptions, RasterOutput, Rasterizer, RenderBackend, RequestMemoryBudget,
        ResolvedRenderBackend,
    };
    use akort_design::text_icons::{CosmicTextShaper, LucideIconResolver};
    use akort_design::traits::{AssetLookup, IconResolver};

    use super::skip::{notice, without_gpu};

    fn probe_hardware_gpu() -> Result<(), String> {
        match GpuContext::new_headless_blocking() {
            Ok(ctx) if ctx.is_software_adapter() => Err(format!(
                "`{}` is only a software adapter",
                ctx.adapter_info.name
            )),
            Ok(_) => Ok(()),
            Err(DesignError::UnsupportedFeature(reason)) => Err(reason),
            Err(error) => panic!("GPU adapter found but initialization failed: {error}"),
        }
    }

    /// False after a visible notice; panics instead when `AKORT_REQUIRE_GPU=1`.
    pub(crate) fn require_gpu_or_skip(test: &str) -> bool {
        static PROBE: OnceLock<Result<(), String>> = OnceLock::new();
        match PROBE.get_or_init(probe_hardware_gpu) {
            Ok(()) => true,
            Err(reason) => {
                without_gpu(test, reason);
                false
            }
        }
    }

    #[derive(Default)]
    pub(crate) struct TestAssets(pub(crate) BTreeMap<String, Vec<u8>>);

    impl AssetLookup for TestAssets {
        fn get_asset(&self, hash: &str) -> Option<&[u8]> {
            self.0.get(hash).map(Vec::as_slice)
        }
    }

    pub(crate) struct Scene {
        pub(crate) doc: AkDesignDocument,
        pub(crate) resolved: ResolvedView,
        pub(crate) root: NodeId,
        pub(crate) assets: TestAssets,
        pub(crate) icons: Box<dyn IconResolver>,
        pub(crate) scale: f32,
        pub(crate) background: Option<ColorRgba>,
        pub(crate) rounding: FigmaRounding,
        pub(crate) look: BlurLook,
    }

    impl Scene {
        /// The board is pass-through, so its children blend with the background.
        pub(crate) fn board(w: f32, h: f32, nodes: Vec<NodeRecord>) -> Self {
            let mut board = node("board", NodeKind::Frame, [0.0, 0.0, w, h]);
            board.is_artboard = true;
            board.blend_mode = BlendMode::PassThrough;
            board.children = nodes.iter().map(|child| child.id.clone()).collect();
            let root = board.id.clone();
            let mut doc = AkDesignDocument::default();
            doc.nodes.insert(root.clone(), board);
            let scene = Self {
                doc,
                resolved: ResolvedView::default(),
                root,
                assets: TestAssets::default(),
                icons: Box::new(LucideIconResolver::new()),
                scale: 1.0,
                background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
                rounding: FigmaRounding::DEFAULT,
                look: BlurLook::DEFAULT,
            };
            scene.with_nodes(nodes)
        }

        pub(crate) fn with_nodes(mut self, nodes: Vec<NodeRecord>) -> Self {
            for record in nodes {
                let id = record.id.clone();
                let replaced = self.doc.nodes.insert(id.clone(), record);
                assert!(replaced.is_none(), "duplicate node id `{id}` in the scene");
            }
            self
        }

        pub(crate) fn try_render(&self, backend: RenderBackend) -> DesignResult<RasterOutput> {
            static SHAPER: OnceLock<CosmicTextShaper> = OnceLock::new();
            let shaper = SHAPER.get_or_init(CosmicTextShaper::new);
            let opts = RasterOptions {
                scale: self.scale,
                background: self.background,
                backend,
                rounding: self.rounding,
                look: self.look,
                ..RasterOptions::default()
            };
            Rasterizer::new_with_cosmic_shaper(
                &self.doc,
                &self.resolved,
                &self.assets,
                shaper,
                self.icons.as_ref(),
            )
            .render_node(&self.root, &opts)
        }

        /// Rejects every fallback, because it would compare 1x with 2x or a backend with itself.
        pub(crate) fn render(&self, backend: RenderBackend) -> RasterOutput {
            let (expected, fallbacks) = match backend {
                RenderBackend::Cpu => (
                    ResolvedRenderBackend::Cpu,
                    ["SupersampleBudgetFallback", "SupersampleEdgeLimitFallback"],
                ),
                RenderBackend::Gpu => (
                    ResolvedRenderBackend::Gpu,
                    ["GpuFallbackToCpu", "GpuSupersampleFallback"],
                ),
                RenderBackend::Auto => panic!("Scene::render needs an explicit backend"),
            };
            let out = self
                .try_render(backend)
                .unwrap_or_else(|error| panic!("{backend} render failed: {error}"));
            assert_eq!(out.backend_used, expected);
            for code in fallbacks {
                assert!(!has_diag(&out, code), "{backend}: {:?}", out.diagnostics);
            }
            out
        }
    }

    #[derive(Debug, Clone, Copy)]
    pub(crate) struct PixelDiff {
        pub(crate) changed_px: u64,
        pub(crate) total_pixels: u64,
        pub(crate) max_delta: u8,
        pub(crate) first_worst: (u32, u32),
        /// Over pixels whose clamped 3x3 neighbourhood is one identical colour in `want`.
        pub(crate) flat_max_delta: u8,
        pub(crate) flat_px: u64,
    }

    impl fmt::Display for PixelDiff {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            let (x, y) = self.first_worst;
            write!(
                f,
                "changed_px / total_pixels = {} / {}, max channel delta {} at ({x},{y}), flat max delta {} over {} flat px",
                self.changed_px,
                self.total_pixels,
                self.max_delta,
                self.flat_max_delta,
                self.flat_px
            )
        }
    }

    fn premultiplied([r, g, b, a]: [u8; 4]) -> [u8; 4] {
        let scale = |c: u8| ((u32::from(c) * u32::from(a) + 127) / 255) as u8;
        [scale(r), scale(g), scale(b), a]
    }

    fn max_channel_delta(a: [u8; 4], b: [u8; 4]) -> u8 {
        let deltas = a.into_iter().zip(b).map(|(a, b)| a.abs_diff(b));
        deltas.max().unwrap_or(0)
    }

    /// Fails unless both pictures have the same straight bytes, those of clear pixels included.
    pub(crate) fn assert_same_bytes(name: &str, got: &RgbaImage, want: &RgbaImage) {
        let size = (want.width, want.height);
        assert_eq!((got.width, got.height), size, "{name}: image dimensions");
        let pairs = got
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(want.pixels.as_chunks::<4>().0);
        let mut wrong = (0..).zip(pairs).filter(|(_, (got, want))| got != want);
        let Some((at, (first, wanted))) = wrong.next() else {
            assert_eq!(got.pixels.len(), want.pixels.len(), "{name}: bytes");
            return;
        };
        let (x, y) = (at % want.width, at / want.width);
        let (mut count, mut clear) = (1_u64, u64::from(first[3] == 0 && wanted[3] == 0));
        for (_, (got, want)) in wrong {
            count += 1;
            clear += u64::from(got[3] == 0 && want[3] == 0);
        }
        panic!(
            "{name}: {count} pixels differ, {clear} of them clear in both; at ({x},{y}) {first:?} instead of {wanted:?}"
        );
    }

    /// Compares premultiplied bytes, because straight colour is noise at low alpha; only for pictures that are not equal byte for byte.
    pub(crate) fn pixel_diff(got: &RgbaImage, want: &RgbaImage) -> PixelDiff {
        let (width, height) = (want.width, want.height);
        assert_eq!((got.width, got.height), (width, height), "image dimensions");
        let mut diff = PixelDiff {
            changed_px: 0,
            total_pixels: u64::from(width) * u64::from(height),
            max_delta: 0,
            first_worst: (0, 0),
            flat_max_delta: 0,
            flat_px: 0,
        };
        for (x, y) in (0..height).flat_map(|y| (0..width).map(move |x| (x, y))) {
            let wanted = premultiplied(pixel_at(want, x, y));
            let delta = max_channel_delta(premultiplied(pixel_at(got, x, y)), wanted);
            diff.changed_px += u64::from(delta > 0);
            if delta > diff.max_delta {
                (diff.max_delta, diff.first_worst) = (delta, (x, y));
            }
            let rows = y.saturating_sub(1)..=(y + 1).min(height - 1);
            let flat = rows
                .flat_map(|ny| {
                    (x.saturating_sub(1)..=(x + 1).min(width - 1)).map(move |nx| (nx, ny))
                })
                .all(|(nx, ny)| premultiplied(pixel_at(want, nx, ny)) == wanted);
            if flat {
                diff.flat_px += 1;
                diff.flat_max_delta = diff.flat_max_delta.max(delta);
            }
        }
        diff
    }

    /// Two pictures that show something different are more than this many levels apart somewhere.
    pub(crate) const MIN_CHANGE: u8 = 6;
    /// Icons that resvg draws are only close to Figma's, which the CPU says of itself.
    const APPROXIMATE: &str = "CpuRenderApproximation";

    fn sorted_codes(out: &RasterOutput) -> Vec<&str> {
        let mut codes: Vec<&str> = out.diagnostics.iter().map(|d| d.code.as_str()).collect();
        codes.sort_unstable();
        codes
    }

    /// Whether some pixel differs from the background by more than a rounding step.
    fn paints_something(image: &RgbaImage, background: Option<ColorRgba>) -> bool {
        let clear = background.map_or([0; 4], |c| {
            [c.r, c.g, c.b, c.a].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
        });
        let clear = premultiplied(clear);
        (0..image.height).any(|y| {
            (0..image.width)
                .any(|x| max_channel_delta(premultiplied(pixel_at(image, x, y)), clear) > 1)
        })
    }

    /// Both backends must draw the same pixels. Returns `(gpu, cpu)`.
    pub(crate) fn assert_parity(name: &str, scene: &Scene) -> (RasterOutput, RasterOutput) {
        let cpu = scene.render(RenderBackend::Cpu);
        let gpu = scene.render(RenderBackend::Gpu);
        let diff = pixel_diff(&gpu.image, &cpu.image);
        notice(&format!("{name}: {diff}"));
        assert!(
            paints_something(&cpu.image, scene.background),
            "{name}: the CPU painted nothing but the background"
        );
        assert_same_bytes(name, &gpu.image, &cpu.image);
        let mut of_cpu = sorted_codes(&cpu);
        of_cpu.retain(|code| *code != APPROXIMATE);
        assert_eq!(
            sorted_codes(&gpu),
            of_cpu,
            "{name}: diagnostic codes of GPU (left) and CPU (right)"
        );
        (gpu, cpu)
    }

    pub(crate) fn node(id: &str, kind: NodeKind, [x, y, w, h]: [f32; 4]) -> NodeRecord {
        let mut record = NodeRecord {
            id: NodeId::new(id),
            kind,
            name: id.to_owned(),
            blend_mode: BlendMode::Normal,
            width: w,
            height: h,
            ..NodeRecord::default()
        };
        (record.transform.m02, record.transform.m12) = (x, y);
        record
    }

    pub(crate) fn solid([r, g, b, a]: [f32; 4]) -> Paint {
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

    pub(crate) fn filled(id: &str, kind: NodeKind, xywh: [f32; 4], rgba: [f32; 4]) -> NodeRecord {
        let mut record = node(id, kind, xywh);
        record.fills.push(solid(rgba));
        record
    }

    pub(crate) fn effect(kind: EffectKind) -> Effect {
        Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind,
            color_token: None,
        }
    }

    /// Straight-alpha bytes.
    pub(crate) fn pixel_at(image: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
        assert!(x < image.width && y < image.height, "({x},{y}) is outside");
        let at = (y as usize * image.width as usize + x as usize) * 4;
        let px = &image.pixels[at..at + 4];
        [px[0], px[1], px[2], px[3]]
    }

    pub(crate) fn has_diag(out: &RasterOutput, code: &str) -> bool {
        out.diagnostics.iter().any(|d| d.code == code)
    }

    /// Renders a hand-built list on the GPU only.
    pub(crate) fn render_list(
        dl: &DisplayList,
        size: [u32; 2],
        eff_scale: f32,
    ) -> DesignResult<(RgbaImage, Vec<CapabilityDiagnostic>)> {
        let target = GpuReplayTarget {
            viewport_ts: Transform2D::identity(),
            eff_scale,
            target_size: size,
            background: None,
            rounding: FigmaRounding::DEFAULT,
            look: BlurLook::DEFAULT,
        };
        let (assets, budget) = (TestAssets::default(), RequestMemoryBudget::default());
        let mut diagnostics = Vec::new();
        let (pixels, reservation) =
            render_display_list_blocking(dl, target, &assets, &budget, &mut diagnostics)?;
        let [width, height] = size;
        let image = RgbaImage {
            width,
            height,
            pixels,
            budget_guard: ReservationHandle::from_reservation(reservation),
        };
        Ok((image, diagnostics))
    }
}

/// Needs no GPU.
#[cfg(feature = "gpu")]
#[test]
fn equal_bytes_are_told_apart_from_colours_that_look_the_same() {
    use akort_design::limits::ReservationHandle;

    let picture = |px: [u8; 4]| akort_design::ir::RgbaImage {
        width: 2,
        height: 1,
        pixels: [[9, 8, 7, 255], px].concat(),
        budget_guard: ReservationHandle::default(),
    };
    assert_same_bytes("same", &picture([127, 0, 0, 1]), &picture([127, 0, 0, 1]));
    for [got, want] in [[[0, 0, 0, 1], [127, 0, 0, 1]], [[1, 0, 0, 0], [0; 4]]] {
        let (got, want) = (picture(got), picture(want));
        // They look the same.
        assert_eq!(pixel_diff(&got, &want).changed_px, 0);
        let compare = || assert_same_bytes("other", &got, &want);
        let compared = std::panic::catch_unwind(std::panic::AssertUnwindSafe(compare));
        assert!(compared.is_err());
    }
}
