//! LRU cache of decoded images, inline images and rasterized fallback SVG icons as GPU textures.

use std::collections::BTreeMap;
use std::sync::Arc;

use sha2::{Digest as _, Sha256};
use tiny_skia::{Pixmap, Transform};

use self::alpha::ImageAlpha;
use super::device::{GpuContext, GpuVramBudget, PoolTextureFormat, TextureKey, VramReservation};
#[cfg(not(target_arch = "wasm32"))]
use super::readback::wait_for_submission;
use super::readback::{RowLayout, StagingCharge, ensure_buffer_size, ensure_healthy};
use crate::error::{DesignError, DesignResult};
use crate::ir::{CapabilityDiagnostic, Transform2D};
use crate::limits::{MemoryReservation, MemoryWindow, RequestMemoryBudget};
use crate::raster::coverage::Passes;
use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend, DecodedAsset, ImageVariant};
use crate::raster::display_list::{DisplayListBuilder, InlineImage, PaintCmd};
use crate::raster::{alloc_budgeted_pixmap, push_diagnostic_dedup_into};
use crate::traits::AssetLookup;

pub(super) mod alpha;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ImageKey {
    Asset(ImageVariant),
    Svg {
        digest: [u8; 32],
        width: u32,
        height: u32,
    },
    Inline {
        digest: [u8; 32],
        width: u32,
        height: u32,
    },
}

impl ImageKey {
    fn inline(image: &InlineImage) -> Self {
        Self::Inline {
            digest: Sha256::digest(image.rgba()).into(),
            width: image.width(),
            height: image.height(),
        }
    }

    fn svg(tinted_svg: &str, (width, height): (u32, u32)) -> Self {
        Self::Svg {
            digest: Sha256::digest(tinted_svg.as_bytes()).into(),
            width,
            height,
        }
    }
}

/// A premultiplied `Rgba8Unorm` texture; hold the `Arc` until every submission using it retires.
#[derive(Debug)]
pub struct GpuImage {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    alpha: ImageAlpha,
    diagnostics: Vec<CapabilityDiagnostic>,
    vram: Arc<VramReservation>,
    /// The most host memory that decoding and uploading it took at one time.
    #[cfg(not(target_arch = "wasm32"))]
    upload_host_bytes: usize,
    #[cfg(not(target_arch = "wasm32"))]
    upload_staging_vram: u64,
}

impl GpuImage {
    pub fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// Which alpha its texels have.
    pub(super) fn alpha(&self) -> ImageAlpha {
        self.alpha
    }

    /// Size of the texture, which is smaller than the source of a reduced image.
    pub fn size(&self) -> (u32, u32) {
        (self.texture.width(), self.texture.height())
    }
}

/// A cached value whose upload shares its charge for as long as it is in flight.
trait Charged {
    fn charge(&self) -> &Arc<VramReservation>;
}

impl Charged for GpuImage {
    fn charge(&self) -> &Arc<VramReservation> {
        &self.vram
    }
}

#[derive(Debug)]
struct LruEntry<T> {
    value: Arc<T>,
    last_used: u64,
    #[cfg(not(target_arch = "wasm32"))]
    request_epoch: u64,
}

/// GPU-independent LRU; entries still held by a caller or being uploaded are never evicted.
#[derive(Debug)]
struct ImageLru<T> {
    entries: BTreeMap<ImageKey, LruEntry<T>>,
    clock: u64,
    vram: GpuVramBudget,
}

impl<T: Charged> ImageLru<T> {
    fn new(vram: GpuVramBudget) -> Self {
        Self {
            entries: BTreeMap::new(),
            clock: 0,
            vram,
        }
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    #[cfg(any(test, target_arch = "wasm32"))]
    fn get(&mut self, key: &ImageKey) -> Option<Arc<T>> {
        let now = self.tick();
        let entry = self.entries.get_mut(key)?;
        entry.last_used = now;
        Some(Arc::clone(&entry.value))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn get_with_epoch(&mut self, key: &ImageKey, current_epoch: u64) -> Option<(Arc<T>, bool)> {
        let now = self.tick();
        let entry = self.entries.get_mut(key)?;
        entry.last_used = now;
        let from_earlier = current_epoch == 0 || entry.request_epoch != current_epoch;
        if current_epoch != 0 {
            entry.request_epoch = current_epoch;
        }
        Some((Arc::clone(&entry.value), from_earlier))
    }

    fn insert(&mut self, key: ImageKey, value: T, request_epoch: u64) -> Arc<T> {
        let value = Arc::new(value);
        let last_used = self.tick();
        #[cfg(target_arch = "wasm32")]
        let _ = request_epoch;
        let entry = LruEntry {
            value: Arc::clone(&value),
            last_used,
            #[cfg(not(target_arch = "wasm32"))]
            request_epoch,
        };
        self.entries.insert(key, entry);
        value
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn evictable_bytes(&self) -> u64 {
        self.entries
            .values()
            .filter(|entry| {
                Arc::strong_count(&entry.value) == 1
                    && Arc::strong_count(T::charge(&entry.value)) == 1
            })
            .map(|entry| T::charge(&entry.value).bytes())
            .sum()
    }

    fn evict_oldest(&mut self) -> bool {
        let oldest = self
            .entries
            .iter()
            .filter(|(_, entry)| {
                Arc::strong_count(&entry.value) == 1
                    && Arc::strong_count(T::charge(&entry.value)) == 1
            })
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(key, _)| key.clone());
        oldest.is_some_and(|key| self.entries.remove(&key).is_some())
    }

    fn reserve_evicting(&mut self, bytes: u64) -> DesignResult<VramReservation> {
        let original = match self.vram.try_reserve(bytes) {
            Ok(reservation) => return Ok(reservation),
            Err(error) => error,
        };
        while bytes <= self.vram.limit_bytes() && self.evict_oldest() {
            if let Ok(reservation) = self.vram.try_reserve(bytes) {
                return Ok(reservation);
            }
        }
        Err(original)
    }
}

/// Uploads images once and keeps them until VRAM pressure evicts the least recently used.
#[derive(Debug)]
pub struct GpuImageCache {
    lru: ImageLru<GpuImage>,
    // Every upload in flight holds one clone, so the count needs no separate bookkeeping.
    upload_token: Arc<()>,
    #[cfg(not(target_arch = "wasm32"))]
    request_epoch: u64,
    #[cfg(not(target_arch = "wasm32"))]
    reuse_limit: Option<&'static str>,
}

impl GpuImageCache {
    pub fn new(ctx: &GpuContext) -> Self {
        Self {
            lru: ImageLru::new(ctx.vram_budget().clone()),
            upload_token: Arc::new(()),
            #[cfg(not(target_arch = "wasm32"))]
            request_epoch: 0,
            #[cfg(not(target_arch = "wasm32"))]
            reuse_limit: None,
        }
    }

    /// Starts a new render request so textures from earlier requests are checked against its budget.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn begin_request(&mut self) {
        self.request_epoch = self.request_epoch.wrapping_add(1).max(1);
        self.reuse_limit = None;
    }

    /// Returns the memory limit name if a reused texture from an earlier request exceeded this request's budget.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn take_reuse_limit(&mut self) -> Option<&'static str> {
        self.reuse_limit.take()
    }

    fn get_cached(
        &mut self,
        key: &ImageKey,
        budget: &RequestMemoryBudget,
    ) -> Option<Arc<GpuImage>> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (cached, from_earlier) = self.lru.get_with_epoch(key, self.request_epoch)?;
            if from_earlier {
                self.check_reuse_budget(budget, &cached);
            }
            Some(cached)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = budget;
            self.lru.get(key)
        }
    }

    fn insert_cached(&mut self, key: ImageKey, image: GpuImage) -> Arc<GpuImage> {
        #[cfg(not(target_arch = "wasm32"))]
        let epoch = self.request_epoch;
        #[cfg(target_arch = "wasm32")]
        let epoch = 0;
        self.lru.insert(key, image, epoch)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn check_reuse_budget(&mut self, budget: &RequestMemoryBudget, image: &GpuImage) {
        if let Some(limit) = host_limit(budget, image.upload_host_bytes) {
            self.reuse_limit.get_or_insert(limit);
        }
        match self.lru.vram.try_reserve(image.upload_staging_vram) {
            Ok(reservation) => drop(reservation),
            Err(DesignError::LimitExceeded { limit, .. }) => {
                let evictable = self.lru.evictable_bytes();
                let active = self.lru.vram.current_bytes().saturating_sub(evictable);
                if active.saturating_add(image.upload_staging_vram) > self.lru.vram.limit_bytes() {
                    self.reuse_limit.get_or_insert(limit);
                }
            }
            Err(_) => {}
        }
    }

    pub fn len(&self) -> usize {
        self.lru.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lru.entries.is_empty()
    }

    /// Uploads whose staging memory is still charged.
    pub fn pending_uploads(&self) -> usize {
        Arc::strong_count(&self.upload_token) - 1
    }

    /// Releases finished uploads without blocking; browsers also do so from their event loop.
    pub fn retire_uploads(&self, ctx: &GpuContext) -> DesignResult<usize> {
        let polled = ctx.device.poll(wgpu::PollType::Poll);
        ensure_healthy(ctx)?;
        polled.map_err(|error| DesignError::Render(format!("GPU poll failed: {error}")))?;
        Ok(self.pending_uploads())
    }

    /// Uploads one level of an asset; `None` after a diagnostic when it is missing or not a supported image.
    pub(super) fn image(
        &mut self,
        ctx: &GpuContext,
        budget: &RequestMemoryBudget,
        assets: &dyn AssetLookup,
        variant: &ImageVariant,
        node_id: &str,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
    ) -> DesignResult<Option<Arc<GpuImage>>> {
        let key = ImageKey::Asset(variant.clone());
        if let Some(cached) = self.get_cached(&key, budget) {
            return Ok(Some(cached));
        }
        let uploaded = self.retry_after_uploads(ctx, |cache| {
            let window = budget.open_window();
            let asset = match decode_asset(budget, assets, variant, node_id)? {
                Ok(asset) => asset,
                Err(diagnostic) => return Ok(Err(diagnostic)),
            };
            let size = (asset.pixmap.width(), asset.pixmap.height());
            let image = cache.upload(ctx, budget, &window, size, asset.pixmap.data())?;
            Ok(Ok(image))
        })?;
        match uploaded {
            Ok(image) => Ok(Some(self.insert_cached(key, image))),
            Err(diagnostic) => {
                push_diagnostic_dedup_into(diagnostics, diagnostic);
                Ok(None)
            }
        }
    }

    /// Rasterizes an icon to exactly `px_size` pixels with the CPU backend's SVG renderer.
    pub fn svg_icon(
        &mut self,
        ctx: &GpuContext,
        budget: &RequestMemoryBudget,
        tinted_svg: &str,
        svg_size: [f32; 2],
        px_size: (u32, u32),
        diagnostics: &mut Vec<CapabilityDiagnostic>,
    ) -> DesignResult<Arc<GpuImage>> {
        let key = ImageKey::svg(tinted_svg, px_size);
        let image = match self.get_cached(&key, budget) {
            Some(cached) => cached,
            None => {
                let uploaded = self.retry_after_uploads(ctx, |cache| {
                    let window = budget.open_window();
                    let (pixmap, _pixmap_res, found) =
                        rasterize_svg(budget, tinted_svg, svg_size, px_size)?;
                    let mut image = cache.upload(ctx, budget, &window, px_size, pixmap.data())?;
                    image.diagnostics = found;
                    Ok(image)
                })?;
                self.insert_cached(key, uploaded)
            }
        };
        // Cache hits must report the same degradations as the first rasterization.
        for diagnostic in &image.diagnostics {
            push_diagnostic_dedup_into(diagnostics, diagnostic.clone());
        }
        Ok(image)
    }

    /// Uploads the pixels of `image` unchanged and at their own size.
    pub fn inline_image(
        &mut self,
        ctx: &GpuContext,
        budget: &RequestMemoryBudget,
        image: &InlineImage,
    ) -> DesignResult<Arc<GpuImage>> {
        let key = ImageKey::inline(image);
        if let Some(cached) = self.get_cached(&key, budget) {
            return Ok(cached);
        }
        let size = (image.width(), image.height());
        let uploaded = self.retry_after_uploads(ctx, |cache| {
            cache.upload(ctx, budget, &budget.open_window(), size, image.rgba())
        })?;
        Ok(self.insert_cached(key, uploaded))
    }

    // Uploads in flight hold host and staging memory, so native waits for them before giving up.
    fn retry_after_uploads<T>(
        &mut self,
        ctx: &GpuContext,
        mut op: impl FnMut(&mut Self) -> DesignResult<T>,
    ) -> DesignResult<T> {
        ensure_healthy(ctx)?;
        let result = op(self);
        #[cfg(not(target_arch = "wasm32"))]
        if self.pending_uploads() > 0
            && matches!(
                result,
                Err(DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES" | "MAX_GPU_VRAM_BYTES",
                    ..
                })
            )
        {
            wait_for_submission(ctx, None)?;
            return op(self);
        }
        result
    }

    /// Uploads premultiplied RGBA8 `pixels` in tight rows; `window` was opened before they were made.
    fn upload(
        &mut self,
        ctx: &GpuContext,
        budget: &RequestMemoryBudget,
        window: &MemoryWindow,
        (width, height): (u32, u32),
        pixels: &[u8],
    ) -> DesignResult<GpuImage> {
        let key = TextureKey {
            width,
            height,
            format: PoolTextureFormat::Rgba8Unorm,
            sample_count: 1,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
        };
        key.validate(ctx.limits.max_texture_dimension_2d)?;
        let layout = RowLayout::new(key.width, key.height)?;
        ensure_buffer_size(ctx, &layout)?;
        let host = StagingCharge::reserve_host(budget, &layout)?;
        #[cfg(not(target_arch = "wasm32"))]
        let upload_host_bytes = window.growth_bytes();
        #[cfg(target_arch = "wasm32")]
        let _ = window;
        let texture_res = Arc::new(self.lru.reserve_evicting(layout.tight_bytes as u64)?);
        let staging_res = self.lru.reserve_evicting(layout.staging_bytes)?;
        let charge = StagingCharge::new(host, staging_res);

        let _upload_span = crate::perf::span(crate::perf::Stage::GpuUpload);
        crate::perf::count(crate::perf::Counter::TexturesUploaded, 1);
        crate::perf::count(
            crate::perf::Counter::TextureUploadBytes,
            layout.tight_bytes as u64,
        );
        let staging = ctx.memory().create_buffer(&wgpu::BufferDescriptor {
            label: Some("akort-image-upload"),
            size: layout.staging_bytes,
            usage: wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        });
        // Mapping a refused buffer fails too, but its error would hide the reason.
        ensure_healthy(ctx)?;
        let mut view = staging.slice(..).get_mapped_range_mut().map_err(|error| {
            DesignError::Render(format!("GPU image upload mapping failed: {error}"))
        })?;
        for (offset, row) in padded_rows(&layout, pixels) {
            view.slice(offset..offset + row.len()).copy_from_slice(row);
        }
        drop(view);
        staging.unmap();

        let size = wgpu::Extent3d {
            width: key.width,
            height: key.height,
            depth_or_array_layers: 1,
        };
        let texture = ctx.memory().create_texture("akort-cached-image", key);
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("akort-image-upload"),
            });
        encoder.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: layout.copy_layout(key.height),
            },
            texture.as_image_copy(),
            size,
        );
        ctx.submit([encoder.finish()]);
        drop(staging);
        // The callback shares the charges, so they outlive the copy even if this cache is dropped.
        let in_flight = (
            charge,
            Arc::clone(&texture_res),
            Arc::clone(&self.upload_token),
        );
        ctx.queue.on_submitted_work_done(move || drop(in_flight));
        ensure_healthy(ctx)?;

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Ok(GpuImage {
            texture,
            view,
            alpha: ImageAlpha::of(pixels),
            diagnostics: Vec::new(),
            vram: texture_res,
            #[cfg(not(target_arch = "wasm32"))]
            upload_host_bytes,
            #[cfg(not(target_arch = "wasm32"))]
            upload_staging_vram: layout.staging_bytes,
        })
    }
}

/// The limit that making a texture anew under `budget` would exceed.
#[cfg(not(target_arch = "wasm32"))]
fn host_limit(budget: &RequestMemoryBudget, upload_host_bytes: usize) -> Option<&'static str> {
    match budget.try_reserve(upload_host_bytes) {
        Err(DesignError::LimitExceeded { limit, .. }) => Some(limit),
        Ok(_) | Err(_) => None,
    }
}

/// Yields each tight row with its byte offset in the 256-byte-aligned staging buffer.
fn padded_rows<'p>(
    layout: &RowLayout,
    pixels: &'p [u8],
) -> impl Iterator<Item = (usize, &'p [u8])> + use<'p> {
    let pitch = layout.padded_bpr as usize;
    pixels
        .chunks_exact(layout.row_bytes)
        .enumerate()
        .map(move |(row, bytes)| (row * pitch, bytes))
}

/// Decodes with the CPU backend, so both backends accept and reject the same assets.
fn decode_asset(
    budget: &RequestMemoryBudget,
    assets: &dyn AssetLookup,
    variant: &ImageVariant,
    node_id: &str,
) -> DesignResult<Result<DecodedAsset, CapabilityDiagnostic>> {
    CpuTinySkiaBackend::new(assets, budget.clone()).decode_variant(variant, node_id)
}

struct NoAssets;

impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

// Replays through the CPU backend because this resvg build silently skips raster `<image>` nodes.
fn rasterize_svg(
    budget: &RequestMemoryBudget,
    tinted_svg: &str,
    svg_size: [f32; 2],
    (width, height): (u32, u32),
) -> DesignResult<(Pixmap, MemoryReservation, Vec<CapabilityDiagnostic>)> {
    let (mut pixmap, reservation) = alloc_budgeted_pixmap(budget, width, height)?;
    let node_size = [width as f32, height as f32];
    let bounds = [0.0, 0.0, node_size[0], node_size[1]];
    let mut builder = DisplayListBuilder::new(bounds, None, budget.clone())?;
    builder.push_cmd(PaintCmd::DrawSvgIcon {
        tinted_svg: tinted_svg.to_owned(),
        transform: Transform2D::identity(),
        svg_size,
        node_size,
    })?;
    let params = CpuReplayParams {
        viewport_ts: Transform::identity(),
        eff_scale: 1.0,
        passes: Passes::Mean,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    let mut diagnostics = Vec::new();
    CpuTinySkiaBackend::new(&NoAssets, budget.clone()).replay_into_pixmap(
        &builder.finish(),
        &mut pixmap,
        params,
        &mut diagnostics,
    )?;
    Ok((pixmap, reservation, diagnostics))
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use usvg::fontdb::{Family, Query};

    use super::*;
    use crate::raster::cpu::test_assets::failing_assets;
    use crate::raster::display_list::record_icons::icon_usvg_options;
    use crate::raster::gpu::readback::tight_rows;

    const MIB: usize = 1024 * 1024;

    struct OneAsset(Vec<u8>);

    impl AssetLookup for OneAsset {
        fn get_asset(&self, hash: &str) -> Option<&[u8]> {
            (hash == "asset").then_some(self.0.as_slice())
        }
    }

    fn png(width: u32, height: u32, pixel: [u8; 4]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(width, height, image::Rgba(pixel))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn key(name: &str) -> ImageKey {
        ImageKey::Asset(ImageVariant::full(name))
    }

    struct Uploaded(Arc<VramReservation>);

    impl Charged for Uploaded {
        fn charge(&self) -> &Arc<VramReservation> {
            &self.0
        }
    }

    fn cached(lru: &mut ImageLru<Uploaded>, name: &str, bytes: u64) -> Arc<Uploaded> {
        let reservation = lru.reserve_evicting(bytes).unwrap();
        lru.insert(key(name), Uploaded(Arc::new(reservation)), 0)
    }

    #[test]
    fn upload_rows_of_width_37_start_at_256_byte_offsets() {
        let layout = RowLayout::new(37, 3).unwrap();
        let pixels: Vec<u8> = (0..layout.tight_bytes).map(|i| (i % 251) as u8).collect();
        let offsets: Vec<_> = padded_rows(&layout, &pixels)
            .map(|(offset, row)| (offset, row.len()))
            .collect();
        assert_eq!(offsets, [(0, 148), (256, 148), (512, 148)]);

        let mut staging = vec![0; 768];
        for (offset, row) in padded_rows(&layout, &pixels) {
            staging[offset..offset + row.len()].copy_from_slice(row);
        }
        assert_eq!(tight_rows(&staging, 37, 3, 256).unwrap(), pixels);
    }

    #[test]
    fn every_generic_family_resolves_and_renders_text() {
        let options = icon_usvg_options();
        for (family, css, expected) in [
            (Family::SansSerif, "sans-serif", "Inter"),
            (Family::Serif, "serif", "Inter"),
            (Family::Cursive, "cursive", "Inter"),
            (Family::Fantasy, "fantasy", "Inter"),
            (Family::Monospace, "monospace", "JetBrains Mono"),
        ] {
            let query = Query {
                families: &[family],
                ..Query::default()
            };
            let id = options.fontdb.query(&query).unwrap();
            let face = options.fontdb.face(id).unwrap();
            assert!(
                face.families.iter().any(|(name, _)| name == expected),
                "{css} resolved to {:?}",
                face.families
            );

            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><text x="2" y="16" font-family="{css}" font-size="16">Ag</text></svg>"#
            );
            let budget = RequestMemoryBudget::new(8 * MIB);
            let (pixmap, _res, diagnostics) =
                rasterize_svg(&budget, &svg, [40.0, 20.0], (40, 20)).unwrap();
            assert!(diagnostics.is_empty(), "{css}: {diagnostics:?}");
            assert!(pixmap.pixels().iter().any(|p| p.alpha() > 0), "{css}");
        }
    }

    #[test]
    fn embedded_raster_images_are_drawn_and_memory_is_released() {
        let data = base64::engine::general_purpose::STANDARD.encode(png(4, 4, [255, 0, 0, 255]));
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><image width="8" height="8" href="data:image/png;base64,{data}"/></svg>"#
        );
        let budget = RequestMemoryBudget::new(8 * MIB);
        let (pixmap, reservation, diagnostics) =
            rasterize_svg(&budget, &svg, [8.0, 8.0], (16, 16)).unwrap();
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let px = pixmap.pixel(8, 8).unwrap();
        assert_eq!((px.red(), px.green(), px.alpha()), (255, 0, 255));
        assert_eq!(budget.current_bytes(), reservation.bytes());
        drop(reservation);
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn unparsable_svg_reports_a_diagnostic() {
        let budget = RequestMemoryBudget::new(MIB);
        let (_, _, diagnostics) = rasterize_svg(&budget, "<svg", [8.0, 8.0], (8, 8)).unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, "IconRenderFallback");
    }

    #[test]
    fn assets_decode_premultiplied_and_rejections_name_the_node() {
        let budget = RequestMemoryBudget::new(8 * MIB);
        let assets = OneAsset(png(3, 2, [255, 128, 0, 128]));
        let decode = |assets: &OneAsset, hash| {
            decode_asset(&budget, assets, &ImageVariant::full(hash), "n1").unwrap()
        };
        let DecodedAsset {
            pixmap,
            reservation,
        } = decode(&assets, "asset").unwrap();
        let expected = tiny_skia::ColorU8::from_rgba(255, 128, 0, 128).premultiply();
        assert_eq!((pixmap.width(), pixmap.height()), (3, 2));
        assert!(pixmap.pixels().iter().all(|&p| p == expected));
        assert_eq!(budget.current_bytes(), reservation.bytes());

        let garbage = OneAsset(b"not an image".to_vec());
        for (assets, hash, code) in [
            (&assets, "absent", "MissingImageAsset"),
            (&garbage, "asset", "UnsupportedImageFormat"),
        ] {
            let diagnostic = decode(assets, hash).unwrap_err();
            assert_eq!(diagnostic.code, code);
            assert_eq!(diagnostic.node_id.as_deref(), Some("n1"));
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_decode_peak_of_a_reduced_image_does_not_depend_on_earlier_use() {
        let jpeg = include_bytes!("../../../tests/fixtures/progressive_1024.jpg");
        let assets = OneAsset(jpeg.to_vec());
        let variant = ImageVariant {
            level: 1,
            ..ImageVariant::full("asset")
        };
        let needed = |earlier: usize| {
            let budget = RequestMemoryBudget::new(64 * MIB);
            budget.try_reserve(earlier).unwrap().release();
            let window = budget.open_window();
            let asset = decode_asset(&budget, &assets, &variant, "n1")
                .unwrap()
                .unwrap();
            assert_eq!((asset.pixmap.width(), asset.pixmap.height()), (512, 512));
            window.growth_bytes()
        };
        let bytes = needed(24 * MIB);
        assert_eq!(bytes, needed(0));
        assert!(bytes > 12 * MIB, "{bytes}");
        let tight = RequestMemoryBudget::new(6 * MIB);
        assert_eq!(host_limit(&tight, bytes), Some("MAX_PEAK_REQUEST_BYTES"));
        let roomy = RequestMemoryBudget::new(32 * MIB);
        assert_eq!(host_limit(&roomy, bytes), None);
    }

    #[test]
    fn failing_reads_are_errors_and_release_their_memory() {
        let budget = RequestMemoryBudget::new(8 * MIB);
        for assets in failing_assets() {
            let result = decode_asset(&budget, &assets, &ImageVariant::full("asset"), "n1");
            assert!(
                matches!(result, Err(DesignError::Io(_))),
                "{:?}: {result:?}",
                assets.served
            );
            assert_eq!(budget.current_bytes(), 0);
        }
    }

    #[test]
    fn inline_keys_depend_on_pixels_and_dimensions() {
        let key = |width, height, value| {
            let image = InlineImage::new(width, height, vec![value; 8]).unwrap();
            ImageKey::inline(&image)
        };
        assert_eq!(key(2, 1, 7), key(2, 1, 7));
        assert_ne!(key(2, 1, 7), key(1, 2, 7));
        assert_ne!(key(2, 1, 7), key(2, 1, 8));
    }

    #[test]
    fn svg_keys_depend_on_content_and_pixel_size() {
        let base = ImageKey::svg("<svg/>", (24, 24));
        assert_eq!(base, ImageKey::svg("<svg/>", (24, 24)));
        assert_ne!(base, ImageKey::svg("<svg />", (24, 24)));
        assert_ne!(base, ImageKey::svg("<svg/>", (24, 48)));
        assert_ne!(base, ImageKey::svg("<svg/>", (48, 24)));
    }

    #[test]
    fn vram_cap_evicts_the_least_recently_used_entry() {
        let vram = GpuVramBudget::new(100);
        let mut lru = ImageLru::new(vram.clone());
        for name in ["a", "b", "c"] {
            drop(cached(&mut lru, name, 30));
        }
        assert!(lru.get(&key("a")).is_some());
        drop(cached(&mut lru, "d", 40));
        assert!(lru.get(&key("b")).is_none());
        for name in ["a", "c", "d"] {
            assert!(lru.get(&key(name)).is_some(), "{name}");
        }
        assert_eq!((vram.current_bytes(), vram.peak_bytes()), (100, 100));
    }

    #[test]
    fn eviction_skips_images_in_use_and_oversized_requests() {
        let vram = GpuVramBudget::new(100);
        let mut lru = ImageLru::new(vram.clone());
        let held = cached(&mut lru, "held", 60);
        drop(cached(&mut lru, "idle", 30));

        assert!(matches!(
            lru.reserve_evicting(101),
            Err(DesignError::LimitExceeded { .. })
        ));
        assert_eq!(lru.entries.len(), 2);
        match lru.reserve_evicting(50) {
            Err(DesignError::LimitExceeded { limit, actual, max }) => {
                assert_eq!((limit, actual, max), ("MAX_GPU_VRAM_BYTES", 140, 100));
            }
            other => panic!("expected LimitExceeded, got {other:?}"),
        }
        assert!(lru.get(&key("held")).is_some());
        assert_eq!(vram.current_bytes(), 60);
        drop(held);
        assert_eq!(lru.reserve_evicting(50).unwrap().bytes(), 50);
        assert_eq!(vram.current_bytes(), 0);
    }

    #[test]
    fn eviction_skips_images_whose_upload_is_in_flight() {
        let vram = GpuVramBudget::new(100);
        let mut lru = ImageLru::new(vram.clone());
        let in_flight = Arc::clone(&cached(&mut lru, "uploading", 60).0);
        drop(cached(&mut lru, "idle", 30));
        assert!(lru.reserve_evicting(50).is_err());
        assert!(lru.get(&key("uploading")).is_some());
        assert_eq!((lru.entries.len(), vram.current_bytes()), (1, 60));
        drop(in_flight);
        assert_eq!(lru.reserve_evicting(50).unwrap().bytes(), 50);
        assert!(lru.entries.is_empty());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn gpu_upload_round_trips_and_retires_its_staging_charge() {
        use crate::raster::gpu::readback::{gpu_or_skip, readback_texture_rgba_blocking};

        let Some(ctx) = gpu_or_skip("gpu_upload_round_trips") else {
            return;
        };
        let budget = RequestMemoryBudget::new(8 * MIB);
        let assets = OneAsset(png(37, 5, [200, 100, 50, 128]));
        let variant = ImageVariant::full("asset");
        let mut cache = GpuImageCache::new(&ctx);
        let mut diagnostics = Vec::new();
        let image = cache
            .image(&ctx, &budget, &assets, &variant, "n1", &mut diagnostics)
            .unwrap()
            .unwrap();
        let again = cache
            .image(&ctx, &budget, &assets, &variant, "n1", &mut diagnostics)
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&image, &again) && diagnostics.is_empty());
        wait_for_submission(&ctx, None).unwrap();
        assert_eq!((cache.pending_uploads(), budget.current_bytes()), (0, 0));
        assert_eq!(ctx.vram_budget().current_bytes(), 37 * 5 * 4);

        let (bytes, _res) = readback_texture_rgba_blocking(
            &ctx,
            ctx.vram_budget(),
            &budget,
            image.texture(),
            37,
            5,
            None,
        )
        .unwrap();
        let px = tiny_skia::ColorU8::from_rgba(200, 100, 50, 128).premultiply();
        let expected = [px.red(), px.green(), px.blue(), px.alpha()].repeat(37 * 5);
        assert_eq!(bytes, expected);

        for _ in 0..2 {
            let mut found = Vec::new();
            cache
                .svg_icon(&ctx, &budget, "<svg", [8.0, 8.0], (8, 8), &mut found)
                .unwrap();
            assert_eq!(found.len(), 1, "cache hits must repeat the diagnostic");
        }
        assert_eq!(cache.len(), 2);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn gpu_inline_image_round_trips_and_is_cached() {
        use crate::raster::gpu::readback::{gpu_or_skip, readback_texture_rgba_blocking};

        let Some(ctx) = gpu_or_skip("gpu_inline_image_round_trips") else {
            return;
        };
        let budget = RequestMemoryBudget::new(8 * MIB);
        let pixels: Vec<u8> = (0..37 * 5_u8).flat_map(|v| [v / 2, 0, v / 3, v]).collect();
        let source = InlineImage::new(37, 5, pixels.clone()).unwrap();
        let mut cache = GpuImageCache::new(&ctx);
        let image = cache.inline_image(&ctx, &budget, &source).unwrap();
        let same_pixels = InlineImage::new(37, 5, pixels.clone()).unwrap();
        let again = cache.inline_image(&ctx, &budget, &same_pixels).unwrap();
        assert!(Arc::ptr_eq(&image, &again));
        assert_eq!((cache.len(), image.size()), (1, (37, 5)));
        wait_for_submission(&ctx, None).unwrap();
        assert_eq!((cache.pending_uploads(), budget.current_bytes()), (0, 0));

        let (bytes, _res) = readback_texture_rgba_blocking(
            &ctx,
            ctx.vram_budget(),
            &budget,
            image.texture(),
            37,
            5,
            None,
        )
        .unwrap();
        assert_eq!(bytes, pixels);
    }
}
