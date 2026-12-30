//! Browser API that renders designs with WebGPU and presents them on an `HtmlCanvasElement`.

use std::cell::{Cell, RefCell, RefMut};
use std::collections::VecDeque;
use std::future::{Future, poll_fn};
use std::task::{Context, Poll, Waker};

use js_sys::{Array, Object, Reflect, Uint8Array};
use wasm_bindgen::JsValue;
use wasm_bindgen::prelude::wasm_bindgen;

use super::device::{BudgetedBuffer, GpuContext, PooledTexture, TexturePool, create_instance};
use super::images::GpuImageCache;
use super::pack::{ByteWriter, COMPOSITE_MODE_PRESENT, CompositeUniform};
use super::pipelines::GpuPipelines;
use super::replay::{
    GpuReplayResources, GpuReplayTarget, render_display_list_to_rgba_async,
    render_display_list_to_texture_async,
};
use crate::assets::WorkspaceAssetStore;
use crate::engine::{
    RenderRequest, enforce_render_limits_before_raster, resolve_document_view,
    resolve_target_node_id,
};
use crate::error::{DesignError, DesignResult};
use crate::fs::{DirEntryMeta, FileDigest, WorkspaceFs};
use crate::ir::{
    AkDesignDocument, AssetStore, BlendMode, BlurLook, CapabilityDiagnostic, FigmaRounding,
    ParseMode, Transform2D,
};
use crate::kiwi::import_fig_with_budget_and_limits;
use crate::lang::AkDesignParser;
use crate::layout::resolve_root_occurrence;
use crate::limits::{DesignLimits, MAX_PEAK_REQUEST_BYTES, RequestMemoryBudget};
use crate::linker::{link_project_with_limits, load_project_graph_with_limits, sha256_hex};
use crate::raster::display_list::{
    DisplayList, record_node_display_list, record_page_display_list,
};
use crate::raster::surface::compute_surface_size;
use crate::raster::{
    RasterOptions, Rasterizer, compute_page_crop_bounds, push_diagnostic_dedup_into,
    resolve_standalone_target,
};
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};
use crate::variables::resolve::page_background;

const INLINE_ENTRYPOINT: &str = "inline.akd";

/// Rejection reason; JS receives an `Error` with a `code` and the message `[code] message`.
#[derive(Debug)]
struct JsFailure {
    code: String,
    message: String,
}

impl JsFailure {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
        }
    }

    fn surface(message: impl Into<String>) -> Self {
        Self::new("GpuSurfaceError", message)
    }

    /// Keeps this failure as the root cause and appends one that it probably led to.
    fn followed_by(mut self, later: Self) -> Self {
        self.message = format!(
            "{}; followed by [{}] {}",
            self.message, later.code, later.message
        );
        self
    }
}

impl From<DesignError> for JsFailure {
    fn from(error: DesignError) -> Self {
        Self::new(&format!("{:?}", error.code()), error.to_string())
    }
}

impl From<wgpu::Error> for JsFailure {
    fn from(error: wgpu::Error) -> Self {
        match error {
            wgpu::Error::OutOfMemory { source } => {
                Self::new("GpuOutOfMemory", format!("GPU allocation failed: {source}"))
            }
            wgpu::Error::Validation { description, .. } => {
                Self::new("GpuValidationError", description)
            }
            wgpu::Error::Internal { description, .. } => Self::new("GpuInternalError", description),
        }
    }
}

impl From<JsFailure> for JsValue {
    fn from(failure: JsFailure) -> Self {
        let error = js_sys::Error::new(&format!("[{}] {}", failure.code, failure.message));
        let code = JsValue::from_str(&failure.code);
        match Reflect::set(&error, &JsValue::from_str("code"), &code) {
            Ok(_) => error.into(),
            Err(thrown) => thrown,
        }
    }
}

fn js_object(fields: &[(&str, JsValue)]) -> Result<JsValue, JsValue> {
    let object = Object::new();
    for (key, value) in fields {
        Reflect::set(&object, &JsValue::from_str(key), value)?;
    }
    Ok(object.into())
}

/// `rgba` is only present for calls that read the pixels back.
fn frame_report(
    [width, height]: [u32; 2],
    diagnostics: &[CapabilityDiagnostic],
    rgba: Option<Uint8Array>,
) -> Result<JsValue, JsValue> {
    let entries = Array::new();
    for diagnostic in diagnostics {
        let node_id = diagnostic.node_id.as_deref();
        entries.push(&js_object(&[
            ("code", JsValue::from_str(&diagnostic.code)),
            ("nodeId", node_id.map_or(JsValue::NULL, JsValue::from_str)),
            ("message", JsValue::from_str(&diagnostic.message)),
        ])?);
    }
    let mut fields = vec![
        ("width", JsValue::from(width)),
        ("height", JsValue::from(height)),
        ("backendUsed", JsValue::from_str("gpu")),
        ("diagnostics", entries.into()),
    ];
    fields.extend(rgba.map(|pixels| ("rgba", pixels.into())));
    js_object(&fields)
}

/// First-come-first-served turns, so that overlapping Promises never interleave error scopes.
#[derive(Default)]
struct TurnQueue {
    members: RefCell<VecDeque<(u64, Option<Waker>)>>,
    next_id: Cell<u64>,
}

/// A place in the queue; dropping it leaves the queue and wakes the new front member.
struct Turn<'a> {
    queue: &'a TurnQueue,
    id: u64,
}

impl TurnQueue {
    fn join(&self) -> Turn<'_> {
        let id = self.next_id.get();
        self.next_id.set(id.wrapping_add(1));
        self.members.borrow_mut().push_back((id, None));
        Turn { queue: self, id }
    }

    async fn wait(&self) -> Turn<'_> {
        let turn = self.join();
        poll_fn(|cx| turn.poll_front(cx)).await;
        turn
    }
}

impl Turn<'_> {
    fn poll_front(&self, cx: &Context<'_>) -> Poll<()> {
        let mut members = self.queue.members.borrow_mut();
        if members.front().is_some_and(|(id, _)| *id == self.id) {
            return Poll::Ready(());
        }
        if let Some((_, waker)) = members.iter_mut().find(|(id, _)| *id == self.id) {
            *waker = Some(cx.waker().clone());
        }
        Poll::Pending
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let next = {
            let mut members = self.queue.members.borrow_mut();
            members.retain(|(id, _)| *id != self.id);
            members.front_mut().and_then(|(_, waker)| waker.take())
        };
        if let Some(waker) = next {
            waker.wake();
        }
    }
}

fn ensure_device_alive(ctx: &GpuContext) -> Result<(), JsFailure> {
    match ctx.device_lost_reason() {
        Some(reason) => Err(JsFailure::new("GpuDeviceLost", reason)),
        None => Ok(()),
    }
}

/// Runs `work` inside all three error scopes; callers must hold a turn because scopes form one stack.
async fn run_with_error_scopes<T>(
    ctx: &GpuContext,
    work: impl Future<Output = Result<T, JsFailure>>,
) -> Result<T, JsFailure> {
    let device = &ctx.device;
    // Separate locals, because an unwinding guard must drop in reverse push order.
    let val_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let int_scope = device.push_error_scope(wgpu::ErrorFilter::Internal);

    let outcome = work.await;

    // Every pop starts before the first await, so later work never lands in these scopes.
    let int_fut = int_scope.pop();
    let oom_fut = oom_scope.pop();
    let val_fut = val_scope.pop();
    let int_err = int_fut.await;
    let oom_err = oom_fut.await;
    let val_err = val_fut.await;

    // A pop on a lost device resolves to no error, so the loss must be checked separately.
    ensure_device_alive(ctx)?;
    // Allocation and pipeline failures come first because they cause follow-up validation errors.
    let captured = [oom_err, int_err, val_err]
        .into_iter()
        .flatten()
        .map(JsFailure::from)
        .reduce(JsFailure::followed_by);
    match (captured, outcome) {
        (None, outcome) => outcome,
        (Some(failure), Ok(_)) => Err(failure),
        (Some(failure), Err(later)) => Err(failure.followed_by(later)),
    }
}

/// Exposes one source string as a single-file project, so linking follows the native path.
struct InlineSource(String);

impl InlineSource {
    fn lookup(&self, rel_path: &str) -> DesignResult<&str> {
        if rel_path == INLINE_ENTRYPOINT {
            return Ok(&self.0);
        }
        Err(DesignError::NotFound(format!(
            "`{rel_path}`: an in-browser .akd source cannot reference other files"
        )))
    }
}

impl WorkspaceFs for InlineSource {
    fn root_display(&self) -> String {
        "<inline>".to_owned()
    }

    fn read_bytes(&self, rel_path: &str, max_bytes: usize) -> DesignResult<Vec<u8>> {
        self.read_to_string(rel_path, max_bytes)
            .map(String::into_bytes)
    }

    fn read_to_string(&self, rel_path: &str, max_bytes: usize) -> DesignResult<String> {
        let source = self.lookup(rel_path)?;
        if source.len() > max_bytes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_SOURCE_BYTES",
                actual: source.len() as u64,
                max: max_bytes as u64,
            });
        }
        Ok(source.to_owned())
    }

    fn exists(&self, rel_path: &str) -> DesignResult<bool> {
        Ok(rel_path == INLINE_ENTRYPOINT)
    }

    fn list_dir(&self, rel_path: &str) -> DesignResult<Vec<DirEntryMeta>> {
        Err(DesignError::NotFound(format!(
            "`{rel_path}`: an in-browser .akd source has no directories"
        )))
    }

    fn write_atomic(&self, rel_path: &str, _contents: &[u8]) -> DesignResult<()> {
        Err(DesignError::ReadOnlyViolation(format!(
            "cannot write `{rel_path}` next to an in-browser .akd source"
        )))
    }

    fn stat_digest(&self, rel_path: &str) -> DesignResult<FileDigest> {
        let source = self.lookup(rel_path)?;
        Ok(FileDigest {
            len: source.len() as u64,
            mtime_nanos: 0,
            sha256: sha256_hex(source.as_bytes()),
        })
    }
}

enum SceneSource {
    AkDesign(String),
    Fig(Vec<u8>),
}

impl SceneSource {
    fn load(
        self,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<(AkDesignDocument, AssetStore)> {
        match self {
            Self::AkDesign(source) => {
                let _charge = budget.try_reserve(source.len())?;
                let graph = load_project_graph_with_limits(
                    &InlineSource(source),
                    &AkDesignParser::new(),
                    INLINE_ENTRYPOINT,
                    ParseMode::LosslessImport,
                    Some(budget),
                    limits,
                    None,
                )?;
                let linked = link_project_with_limits(graph, limits)?;
                Ok((linked.document, AssetStore::new()))
            }
            Self::Fig(bytes) => {
                let _charge = budget.try_reserve(bytes.len())?;
                import_fig_with_budget_and_limits(&bytes, budget, limits)
            }
        }
    }
}

/// A recorded frame with everything its replay borrows.
struct Scene {
    list: DisplayList,
    target: GpuReplayTarget,
    assets: WorkspaceAssetStore,
    budget: RequestMemoryBudget,
}

/// GPU state that is reused between frames and only touched while holding a turn.
struct FrameCaches {
    pool: TexturePool,
    images: GpuImageCache,
    /// Made inside the error scopes of the frame that first needs them, because they allocate.
    pipes: Option<GpuPipelines>,
}

impl FrameCaches {
    fn new(ctx: &GpuContext) -> Self {
        Self {
            pool: TexturePool::new(ctx),
            images: GpuImageCache::new(ctx),
            pipes: None,
        }
    }

    fn pipes(&mut self, ctx: &GpuContext) -> &mut GpuPipelines {
        self.pipes
            .get_or_insert_with(|| GpuPipelines::new(&ctx.device))
    }
}

/// Exclusive use of the GPU; the caches are released before the turn passes on.
struct FrameGuard<'a> {
    caches: RefMut<'a, FrameCaches>,
    _turn: Turn<'a>,
}

fn bind_entry(binding: u32, resource: wgpu::BindingResource<'_>) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry { binding, resource }
}

/// WebGPU renderer bound to one canvas; its async calls run strictly one after another.
#[wasm_bindgen]
pub struct WasmGpuRenderer {
    ctx: GpuContext,
    surface: wgpu::Surface<'static>,
    surface_format: wgpu::TextureFormat,
    present_pipeline: wgpu::RenderPipeline,
    present_params: BudgetedBuffer,
    caches: RefCell<FrameCaches>,
    turns: TurnQueue,
    shaper: CosmicTextShaper,
    icons: LucideIconResolver,
}

#[wasm_bindgen]
impl WasmGpuRenderer {
    /// Resolves to a renderer that owns the WebGPU context of `canvas`.
    pub async fn create(canvas: web_sys::HtmlCanvasElement) -> Result<WasmGpuRenderer, JsValue> {
        Self::init(canvas).await.map_err(JsValue::from)
    }

    /// Renders a single-file `.akd` source to the canvas, which is resized to the frame.
    pub async fn render_akdesign_str(
        &self,
        source: String,
        node_id: Option<String>,
        scale: f32,
    ) -> Result<JsValue, JsValue> {
        self.render_to_canvas(SceneSource::AkDesign(source), node_id, scale)
            .await
    }

    /// Renders `.fig` bytes to the canvas, which is resized to the frame.
    pub async fn render_fig_bytes(
        &self,
        bytes: Vec<u8>,
        node_id: Option<String>,
        scale: f32,
    ) -> Result<JsValue, JsValue> {
        self.render_to_canvas(SceneSource::Fig(bytes), node_id, scale)
            .await
    }

    /// Renders to straight-alpha RGBA bytes and leaves the canvas untouched.
    pub async fn render_akdesign_to_rgba(
        &self,
        source: String,
        node_id: Option<String>,
        scale: f32,
    ) -> Result<JsValue, JsValue> {
        let source = SceneSource::AkDesign(source);
        let mut frame = self.begin_frame().await?;
        let scene = self.record(source, node_id.as_deref(), scale)?;
        let mut diagnostics = self.adapter_diagnostics();
        let outcome = run_with_error_scopes(&self.ctx, async {
            let resources = self.resources(&mut frame.caches, &scene);
            let (pixels, _charge) = render_display_list_to_rgba_async(
                resources,
                &scene.list,
                scene.target,
                &mut diagnostics,
            )
            .await?;
            Ok::<_, JsFailure>(Uint8Array::from(pixels.as_slice()))
        })
        .await;
        let rgba = self.reset_on_failure(&mut frame.caches, outcome)?;
        frame_report(scene.target.target_size, &diagnostics, Some(rgba))
    }

    /// Always rejects: with `[GpuValidationError]` when the error scopes work as intended.
    pub async fn probe_validation_error_scope(&self) -> Result<JsValue, JsValue> {
        let _frame = self.begin_frame().await?;
        let device = &self.ctx.device;
        run_with_error_scopes(&self.ctx, async {
            let too_wide = device.limits().max_texture_dimension_2d.saturating_add(1);
            drop(device.create_texture(&wgpu::TextureDescriptor {
                label: Some("akort-validation-probe"),
                size: wgpu::Extent3d {
                    width: too_wide,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
                texture_binding_view_dimension: None,
            }));
            Ok::<_, JsFailure>(())
        })
        .await?;
        Err(JsFailure::new(
            "GpuProbeUndetected",
            "an oversized texture raised no error in the validation scope",
        )
        .into())
    }

    /// `{ name, backend, deviceType }`; browsers may leave `name` empty for privacy.
    pub fn adapter_info(&self) -> Result<JsValue, JsValue> {
        let info = &self.ctx.adapter_info;
        js_object(&[
            ("name", JsValue::from_str(&info.name)),
            ("backend", JsValue::from_str(&format!("{:?}", info.backend))),
            (
                "deviceType",
                JsValue::from_str(&format!("{:?}", info.device_type)),
            ),
        ])
    }
}

impl WasmGpuRenderer {
    async fn init(canvas: web_sys::HtmlCanvasElement) -> Result<Self, JsFailure> {
        let instance = create_instance()?;
        let surface = instance
            .create_surface(wgpu::SurfaceTarget::Canvas(canvas))
            .map_err(|error| JsFailure::surface(format!("no WebGPU canvas context: {error}")))?;
        let ctx = GpuContext::new_for_surface_async(instance, &surface).await?;
        let formats = surface.get_capabilities(&ctx.adapter).formats;
        // An sRGB format would encode the already encoded bytes a second time.
        let surface_format = formats
            .iter()
            .copied()
            .find(|format| {
                matches!(
                    format,
                    wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Bgra8Unorm
                )
            })
            .ok_or_else(|| {
                JsFailure::surface(format!("no 8-bit unorm canvas format among {formats:?}"))
            })?;
        let (caches, present_pipeline, present_params) = run_with_error_scopes(&ctx, async {
            let mut caches = FrameCaches::new(&ctx);
            let present_pipeline = caches.pipes(&ctx).create_present_pipeline(surface_format)?;
            let present_params = ctx.create_buffer(&wgpu::BufferDescriptor {
                label: Some("akort-present-params"),
                size: CompositeUniform::SIZE as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })?;
            Ok::<_, JsFailure>((caches, present_pipeline, present_params))
        })
        .await?;
        Ok(Self {
            caches: RefCell::new(caches),
            ctx,
            surface,
            surface_format,
            present_pipeline,
            present_params,
            turns: TurnQueue::default(),
            shaper: CosmicTextShaper::new(),
            icons: LucideIconResolver::new(),
        })
    }

    /// Waits for exclusive GPU use and rejects both now and after the wait when the device is lost.
    async fn begin_frame(&self) -> Result<FrameGuard<'_>, JsFailure> {
        ensure_device_alive(&self.ctx)?;
        let turn = self.turns.wait().await;
        ensure_device_alive(&self.ctx)?;
        Ok(FrameGuard {
            caches: self.caches.borrow_mut(),
            _turn: turn,
        })
    }

    async fn render_to_canvas(
        &self,
        source: SceneSource,
        node_id: Option<String>,
        scale: f32,
    ) -> Result<JsValue, JsValue> {
        let mut frame = self.begin_frame().await?;
        let scene = self.record(source, node_id.as_deref(), scale)?;
        let mut diagnostics = self.adapter_diagnostics();
        let outcome = run_with_error_scopes(&self.ctx, async {
            let resources = self.resources(&mut frame.caches, &scene);
            let image = render_display_list_to_texture_async(
                resources,
                &scene.list,
                scene.target,
                &mut diagnostics,
            )
            .await?;
            self.present(
                frame.caches.pipes(&self.ctx),
                &image,
                &scene,
                &mut diagnostics,
            )
        })
        .await;
        self.reset_on_failure(&mut frame.caches, outcome)?;
        frame_report(scene.target.target_size, &diagnostics, None)
    }

    fn adapter_diagnostics(&self) -> Vec<CapabilityDiagnostic> {
        self.ctx.software_adapter_diagnostic().into_iter().collect()
    }

    fn resources<'a>(
        &'a self,
        caches: &'a mut FrameCaches,
        scene: &'a Scene,
    ) -> GpuReplayResources<'a> {
        GpuReplayResources {
            ctx: &self.ctx,
            pipes: caches
                .pipes
                .get_or_insert_with(|| GpuPipelines::new(&self.ctx.device)),
            pool: &mut caches.pool,
            images: &mut caches.images,
            assets: &scene.assets,
            budget: &scene.budget,
        }
    }

    /// Drops the caches after a failure, because they may hold textures and pipelines the browser made invalid.
    fn reset_on_failure<T>(
        &self,
        caches: &mut FrameCaches,
        outcome: Result<T, JsFailure>,
    ) -> Result<T, JsFailure> {
        if outcome.is_err() {
            *caches = FrameCaches::new(&self.ctx);
        }
        outcome
    }

    /// Compiles `source` and records the requested node, or the first page, like the CPU renderer.
    fn record(
        &self,
        source: SceneSource,
        node_id: Option<&str>,
        scale: f32,
    ) -> Result<Scene, JsFailure> {
        let budget = RequestMemoryBudget::new(MAX_PEAK_REQUEST_BYTES);
        let limits = DesignLimits::default();
        let (doc, assets) = source.load(&budget, &limits)?;
        let resolved = resolve_document_view(&doc, None, None, &self.shaper, &limits)?;
        let request = RenderRequest {
            scale,
            ..RenderRequest::default()
        };
        enforce_render_limits_before_raster(&doc, &resolved, &assets, node_id, &request, &limits)?;

        let assets = WorkspaceAssetStore::from_asset_store(assets);
        let inputs =
            Rasterizer::new_with_cosmic_shaper(&doc, &resolved, &assets, &self.shaper, &self.icons)
                .with_limits(limits);
        let inputs = inputs.record_inputs(budget.clone());
        let target_id = match (node_id, doc.pages.first()) {
            (Some(raw), _) => resolve_target_node_id(&doc, &resolved, raw)?,
            (None, Some(page)) => page.id.clone(),
            (None, None) => {
                return Err(DesignError::NotFound(
                    "document contains no pages to render".to_owned(),
                )
                .into());
            }
        };
        let options = RasterOptions {
            scale,
            budget: budget.clone(),
            ..RasterOptions::default()
        };
        let page = doc.pages.iter().find(|page| page.id == target_id);
        let (crop, background, (list, _)) = if let Some(page) = page {
            let crop = compute_page_crop_bounds(&doc, &resolved, page);
            let roots: Vec<_> = page
                .root_children
                .iter()
                .filter_map(|child| resolve_root_occurrence(&doc, &resolved, child))
                .map(|occ| (occ.occ_id, occ.source_id))
                .collect();
            let background = page_background(&doc, &resolved.tokens, page)?;
            let recorded = record_page_display_list(inputs, &roots, crop.into(), background)?;
            (crop, background, recorded)
        } else {
            let node = resolve_standalone_target(&doc, &resolved, &target_id)
                .ok_or_else(|| DesignError::NotFound(format!("node `{target_id}` not found")))?;
            let (_, _, crop_w, crop_h) = node.crop_bounds;
            let export_scale = compute_surface_size(crop_w.max(1.0), crop_h.max(1.0), &options)
                .ok()
                .map(|(_, _, s)| s);
            let recorded = record_node_display_list(inputs, &node, None, export_scale)?;
            (node.crop_bounds, None, recorded)
        };

        let (_, _, crop_w, crop_h) = crop;
        // A node list is recorded relative to another origin than `crop`.
        let [crop_x, crop_y, ..] = list.crop_bounds;
        let (width, height, scale) =
            compute_surface_size(crop_w.max(1.0), crop_h.max(1.0), &options)?;
        let target = GpuReplayTarget {
            viewport_ts: Transform2D {
                m00: scale,
                m01: 0.0,
                m02: -crop_x * scale,
                m10: 0.0,
                m11: scale,
                m12: -crop_y * scale,
            },
            eff_scale: scale,
            target_size: [width, height],
            background,
            rounding: FigmaRounding::DEFAULT,
            look: BlurLook::DEFAULT,
        };
        Ok(Scene {
            list,
            target,
            assets,
            budget,
        })
    }

    /// Must run without awaiting, because the browser expires the canvas texture after this task.
    fn present(
        &self,
        pipes: &GpuPipelines,
        image: &PooledTexture,
        scene: &Scene,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
    ) -> Result<(), JsFailure> {
        let (device, queue) = (&self.ctx.device, &self.ctx.queue);
        let [width, height] = scene.target.target_size;
        let extent = [width as f32, height as f32];
        let mut params = ByteWriter::with_capacity(&scene.budget, CompositeUniform::SIZE)?;
        CompositeUniform {
            color: [0.0; 4],
            opacity: 1.0,
            offset: [0.0; 2],
            src_size: extent,
            dst_size: extent,
            mode: COMPOSITE_MODE_PRESENT,
            blend_mode: BlendMode::Normal,
            flags: 0,
        }
        .write(&mut params)?;

        // Configuring every frame also repairs a canvas that the page resized in between.
        self.surface.configure(
            device,
            &wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format: self.surface_format,
                color_space: wgpu::SurfaceColorSpace::Auto,
                width,
                height,
                present_mode: wgpu::PresentMode::AutoVsync,
                desired_maximum_frame_latency: 2,
                alpha_mode: wgpu::CompositeAlphaMode::PreMultiplied,
                view_formats: Vec::new(),
            },
        );
        let canvas = self.acquire_canvas_texture(diagnostics)?;

        let (layouts, dummies) = (&pipes.layouts, &pipes.dummies);
        let source = image.texture().create_view(&Default::default());
        let output = canvas.texture.create_view(&Default::default());
        let uniforms = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("canvas-present-params"),
            layout: &layouts.composite_bg0_bgl,
            entries: &[bind_entry(
                0,
                self.present_params.buffer().as_entire_binding(),
            )],
        });
        let textures = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("canvas-present-textures"),
            layout: &layouts.composite_bg1_bgl,
            entries: &[
                bind_entry(0, wgpu::BindingResource::TextureView(&source)),
                bind_entry(
                    1,
                    wgpu::BindingResource::TextureView(&dummies.dummy_rgba_1x),
                ),
                bind_entry(
                    2,
                    wgpu::BindingResource::TextureView(&dummies.dummy_msaa_4x_rgba),
                ),
                bind_entry(
                    3,
                    wgpu::BindingResource::Sampler(&pipes.linear_clamp_sampler),
                ),
            ],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("canvas-present"),
        });
        {
            let ts = super::pass_timer::next("canvas-present");
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("canvas-present"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &output,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                timestamp_writes: ts.writes(),
                ..Default::default()
            });
            pass.set_pipeline(&self.present_pipeline);
            pass.set_bind_group(0, &uniforms, &[]);
            pass.set_bind_group(1, &textures, &[]);
            pass.draw(0..3, 0..1);
        }
        // Nothing can fail between the write and its submission, so writes never pile up.
        {
            let _span = crate::perf::span(crate::perf::Stage::GpuUpload);
            crate::perf::count(
                crate::perf::Counter::BufferUploadBytes,
                params.as_slice().len() as u64,
            );
            queue.write_buffer(self.present_params.buffer(), 0, params.as_slice());
        }
        self.ctx.submit([encoder.finish()]);
        queue.present(canvas);
        Ok(())
    }

    fn acquire_canvas_texture(
        &self,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
    ) -> Result<wgpu::SurfaceTexture, JsFailure> {
        use wgpu::CurrentSurfaceTexture as Current;

        let reason = match self.surface.get_current_texture() {
            Current::Success(texture) => return Ok(texture),
            Current::Suboptimal(texture) => {
                let diagnostic = CapabilityDiagnostic {
                    code: "GpuSurfaceSuboptimal".to_owned(),
                    node_id: None,
                    message: "the canvas no longer matches its surface configuration".to_owned(),
                };
                push_diagnostic_dedup_into(diagnostics, diagnostic);
                return Ok(texture);
            }
            Current::Timeout => "acquiring the canvas texture timed out",
            Current::Occluded => "the canvas is occluded",
            Current::Outdated => "the canvas configuration is outdated",
            Current::Lost => "the canvas context is lost or rejected its configuration",
            Current::Validation => "acquiring the canvas texture failed validation",
        };
        Err(JsFailure::surface(reason))
    }
}
