//! The key of a render request in the display-list cache.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use sha2::{Digest as _, Sha256};

use crate::engine::cache::COMPILER_VERSION;
use crate::engine::{DesignEngineConfig, RenderRequest};
use crate::ir::{
    BlurKernel, BlurLook, CapabilityDiagnostic, ColorRgba, EmojiSource, FigmaRounding,
    RenderBackend, ThemeOverlay, VariableValue, ViewportSpec,
};
use crate::limits::DesignLimits;
use crate::linker::PeekedManifestSnapshot;
use crate::raster::display_list::codec::DL_CACHE_FORMAT_VERSION;
use crate::raster::exact::noise_field::noise_and_texture_enabled;
use crate::text_icons::shaper::FontState;

const KEY_DOMAIN: &[u8] = b"akort-design:dl-request-key:v1\0";
#[cfg(not(target_arch = "wasm32"))]
const PROGRAM_IDENTITY_DOMAIN: &[u8] = b"akort-design:program-identity:v1\0";

/// Every request, limit, build, and font input that determines a cached display list.
#[derive(Debug, Clone)]
pub(crate) struct ListKeyInput<'a> {
    pub(crate) compiler_version: &'a str,
    pub(crate) format_version: u32,
    pub(crate) gpu_feature: bool,
    pub(crate) program_identity: &'a [u8; 32],
    pub(crate) file: &'a str,
    pub(crate) node_id: Option<&'a str>,
    pub(crate) request: &'a RenderRequest,
    pub(crate) limits: &'a DesignLimits,
    pub(crate) budget_cap: usize,
    pub(crate) raised_limits: Option<&'a CapabilityDiagnostic>,
    pub(crate) manifest_sha256: Option<&'a str>,
    pub(crate) font_state: &'a FontState,
    /// What the request asks for, or else the engine.
    pub(crate) emoji: &'a EmojiSource,
    /// Extra directories of the engine, which diagnostics name.
    pub(crate) font_dirs: &'a [PathBuf],
    pub(crate) noise_and_texture_enabled: bool,
}

impl<'a> ListKeyInput<'a> {
    /// Populates build constants, manifest snapshot fields, and the active noise/texture switch.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_peeked(
        program_identity: &'a [u8; 32],
        file: &'a str,
        node_id: Option<&'a str>,
        request: &'a RenderRequest,
        peeked: &'a PeekedManifestSnapshot,
        budget_cap: usize,
        font_state: &'a FontState,
        config: &'a DesignEngineConfig,
    ) -> Self {
        Self {
            compiler_version: COMPILER_VERSION,
            format_version: DL_CACHE_FORMAT_VERSION,
            gpu_feature: cfg!(feature = "gpu"),
            program_identity,
            file,
            node_id,
            request,
            limits: &peeked.effective_limits,
            budget_cap,
            raised_limits: peeked.raised_limits.as_ref(),
            manifest_sha256: peeked.manifest_sha256.as_deref(),
            font_state,
            emoji: request.emoji.as_ref().unwrap_or(&config.emoji),
            font_dirs: &config.font_dirs,
            noise_and_texture_enabled: noise_and_texture_enabled(),
        }
    }
}

/// Lowercase hex encoding of a 32-byte display-list cache key.
pub(crate) fn key_hex(key: &[u8; 32]) -> String {
    hex::encode(key)
}

static IDENTITY: OnceLock<Result<[u8; 32], String>> = OnceLock::new();
#[cfg(test)]
static ENGINE_INIT_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Process-wide identity of the running executable, hashed once from its inode and timestamps.
pub(crate) fn build_identity() -> Result<[u8; 32], String> {
    IDENTITY.get_or_init(compute_build_identity).clone()
}

/// Captures program identity at first engine construction outside Linux without failing the constructor.
pub(crate) fn init_build_identity_for_engine() {
    #[cfg(test)]
    ENGINE_INIT_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(target_os = "linux"))]
    {
        // Replacing the program between process start and first engine construction with a build of the same version remains open.
        let _ = build_identity();
    }
}

#[cfg(target_os = "linux")]
fn compute_build_identity() -> Result<[u8; 32], String> {
    // Stat `/proc/self/exe` rather than `current_exe()` so a rebuild replacing the path cannot alias the running binary.
    let meta = std::fs::metadata("/proc/self/exe")
        .map_err(|err| format!("failed to stat `/proc/self/exe`: {err}"))?;
    Ok(hash_unix_exe_metadata(&meta))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn compute_build_identity() -> Result<[u8; 32], String> {
    // Taken at first engine construction; replacing the binary between process start and first engine with the same version remains open.
    let exe = std::env::current_exe()
        .map_err(|err| format!("failed to resolve current executable: {err}"))?;
    let meta = std::fs::metadata(&exe)
        .map_err(|err| format!("failed to stat `{}`: {err}", exe.display()))?;
    Ok(hash_unix_exe_metadata(&meta))
}

#[cfg(unix)]
fn hash_unix_exe_metadata(meta: &std::fs::Metadata) -> [u8; 32] {
    use std::os::unix::fs::MetadataExt as _;

    let mut hasher = Sha256::new();
    hasher.update(PROGRAM_IDENTITY_DOMAIN);
    hasher.update(meta.dev().to_le_bytes());
    hasher.update(meta.ino().to_le_bytes());
    hasher.update(meta.len().to_le_bytes());
    hasher.update(meta.mtime().to_le_bytes());
    hasher.update(meta.mtime_nsec().to_le_bytes());
    hasher.update(meta.ctime().to_le_bytes());
    hasher.update(meta.ctime_nsec().to_le_bytes());
    hasher.finalize().into()
}

#[cfg(all(not(unix), not(target_arch = "wasm32")))]
fn compute_build_identity() -> Result<[u8; 32], String> {
    // Taken at first engine construction; replacing the binary between process start and first engine with the same version remains open.
    let exe = std::env::current_exe()
        .map_err(|err| format!("failed to resolve current executable: {err}"))?;
    let meta = std::fs::metadata(&exe)
        .map_err(|err| format!("failed to stat `{}`: {err}", exe.display()))?;
    let modified = meta
        .modified()
        .map_err(|err| format!("failed to read mtime for `{}`: {err}", exe.display()))?;
    let nanos: i128 = match modified.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => after.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    };
    let mut hasher = Sha256::new();
    hasher.update(PROGRAM_IDENTITY_DOMAIN);
    let path_str = exe.to_string_lossy();
    hasher.update((path_str.len() as u64).to_le_bytes());
    hasher.update(path_str.as_bytes());
    hasher.update(meta.len().to_le_bytes());
    hasher.update(nanos.to_le_bytes());
    Ok(hasher.finalize().into())
}

#[cfg(target_arch = "wasm32")]
fn compute_build_identity() -> Result<[u8; 32], String> {
    Err("program identity is unavailable on wasm32".to_owned())
}

struct KeyHasher(Sha256);

impl KeyHasher {
    fn new() -> Self {
        let mut h = Sha256::new();
        h.update(KEY_DOMAIN);
        Self(h)
    }

    fn u8(&mut self, v: u8) {
        self.0.update([v]);
    }

    fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }

    fn u32(&mut self, v: u32) {
        self.0.update(v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.0.update(v.to_le_bytes());
    }

    fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }

    fn f32(&mut self, v: f32) {
        self.u32(v.to_bits());
    }

    fn fixed(&mut self, bytes: &[u8; 32]) {
        self.0.update(bytes);
    }

    fn str(&mut self, s: &str) {
        self.usize(s.len());
        self.0.update(s.as_bytes());
    }

    fn opt<T>(&mut self, opt: Option<T>, f: impl FnOnce(&mut Self, T)) {
        match opt {
            None => self.u8(0),
            Some(v) => {
                self.u8(1);
                f(self, v);
            }
        }
    }

    fn color(&mut self, color: &ColorRgba) {
        let ColorRgba { r, g, b, a } = *color;
        self.f32(r);
        self.f32(g);
        self.f32(b);
        self.f32(a);
    }

    fn variable_value(&mut self, value: &VariableValue) {
        match value {
            VariableValue::Color(c) => {
                self.u8(0);
                self.color(c);
            }
            VariableValue::Float(v) => {
                self.u8(1);
                self.f32(*v);
            }
            VariableValue::String(s) => {
                self.u8(2);
                self.str(s);
            }
            VariableValue::Boolean(b) => {
                self.u8(3);
                self.bool(*b);
            }
            VariableValue::Alias { collection, name } => {
                self.u8(4);
                self.str(collection);
                self.str(name);
            }
        }
    }

    fn theme_overlay(&mut self, overlay: &ThemeOverlay) {
        let ThemeOverlay {
            active_modes,
            token_overrides,
            theme_file,
        } = overlay;
        self.usize(active_modes.len());
        for (k, v) in active_modes {
            self.str(k);
            self.str(v);
        }
        self.usize(token_overrides.len());
        for (k, v) in token_overrides {
            self.str(k);
            self.variable_value(v);
        }
        self.opt(theme_file.as_deref(), Self::str);
    }

    fn viewport(&mut self, viewport: &ViewportSpec) {
        let ViewportSpec {
            name,
            width,
            height,
            scale,
        } = viewport;
        self.opt(name.as_deref(), Self::str);
        self.u32(*width);
        self.u32(*height);
        self.f32(*scale);
    }

    fn blur_look(&mut self, look: &BlurLook) {
        let BlurLook { kernel, dither } = *look;
        let kernel_tag = match kernel {
            BlurKernel::Tent => 0,
            BlurKernel::Gaussian => 1,
        };
        self.u8(kernel_tag);
        self.bool(dither);
    }

    fn request(&mut self, req: &RenderRequest) {
        let RenderRequest {
            overlay,
            viewport,
            scale,
            max_edge,
            background,
            backend,
            rounding,
            look,
            emoji: _, // `ListKeyInput::emoji` holds the one in effect.
            list_cache: _,
        } = req;
        self.opt(overlay.as_ref(), Self::theme_overlay);
        self.opt(viewport.as_ref(), Self::viewport);
        self.f32(*scale);
        self.opt(*max_edge, Self::u32);
        self.opt(background.as_ref(), Self::color);
        let backend_tag = match backend {
            RenderBackend::Cpu => 0,
            RenderBackend::Auto => 1,
            RenderBackend::Gpu => 2,
        };
        self.u8(backend_tag);
        let rounding_tag = match rounding {
            FigmaRounding::Export => 0,
            FigmaRounding::Plugin => 1,
        };
        self.u8(rounding_tag);
        self.blur_look(look);
    }

    fn limits(&mut self, limits: &DesignLimits) {
        let DesignLimits {
            max_fig_input_bytes,
            max_zip_uncompressed_bytes,
            max_zip_entries,
            max_kiwi_decompressed_bytes,
            max_zstd_window_bytes,
            max_schema_defs,
            max_node_changes,
            max_source_bytes,
            max_ast_depth,
            max_nodes,
            max_artboards,
            max_project_files,
            max_project_total_bytes,
            max_image_edge,
            max_image_decoded_bytes,
            max_expanded_instances,
            max_instance_depth,
            max_render_edge,
            max_render_pixels,
            max_peak_request_bytes,
            max_overlap_checks,
            max_overlap_reports,
            default_max_matrix,
            max_mcp_request_bytes,
            max_mcp_response_bytes,
            max_inspector_json_bytes,
            max_inspector_depth,
            max_fig_container_bytes,
            max_kiwi_scan_bytes,
            max_kiwi_scan_records,
        } = *limits;
        self.usize(max_fig_input_bytes);
        self.usize(max_zip_uncompressed_bytes);
        self.usize(max_zip_entries);
        self.usize(max_kiwi_decompressed_bytes);
        self.usize(max_zstd_window_bytes);
        self.usize(max_schema_defs);
        self.usize(max_node_changes);
        self.usize(max_source_bytes);
        self.usize(max_ast_depth);
        self.usize(max_nodes);
        self.usize(max_artboards);
        self.usize(max_project_files);
        self.usize(max_project_total_bytes);
        self.u32(max_image_edge);
        self.usize(max_image_decoded_bytes);
        self.usize(max_expanded_instances);
        self.usize(max_instance_depth);
        self.u32(max_render_edge);
        self.u64(max_render_pixels);
        self.usize(max_peak_request_bytes);
        self.usize(max_overlap_checks);
        self.usize(max_overlap_reports);
        self.usize(default_max_matrix);
        self.usize(max_mcp_request_bytes);
        self.usize(max_mcp_response_bytes);
        self.usize(max_inspector_json_bytes);
        self.usize(max_inspector_depth);
        self.opt(max_fig_container_bytes, Self::u64);
        self.usize(max_kiwi_scan_bytes);
        self.usize(max_kiwi_scan_records);
    }

    fn diagnostic(&mut self, diag: &CapabilityDiagnostic) {
        let CapabilityDiagnostic {
            code,
            node_id,
            message,
        } = diag;
        self.str(code);
        self.opt(node_id.as_deref(), Self::str);
        self.str(message);
    }

    fn font_state(&mut self, state: &FontState) {
        let FontState { generation, digest } = state;
        self.u64(*generation);
        self.str(digest);
    }

    fn path(&mut self, path: &Path) {
        let bytes = path.as_os_str().as_encoded_bytes();
        self.usize(bytes.len());
        self.0.update(bytes);
    }

    fn emoji(&mut self, source: &EmojiSource) {
        match source {
            EmojiSource::Auto => self.u8(0),
            EmojiSource::Apple => self.u8(1),
            EmojiSource::Noto => self.u8(2),
            EmojiSource::FontFile(path) => {
                self.u8(3);
                self.path(path);
            }
        }
    }

    fn finish(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}

/// SHA-256 over the canonical bytes of every key input.
pub(crate) fn list_request_key(input: &ListKeyInput<'_>) -> [u8; 32] {
    let ListKeyInput {
        compiler_version,
        format_version,
        gpu_feature,
        program_identity,
        file,
        node_id,
        request,
        limits,
        budget_cap,
        raised_limits,
        manifest_sha256,
        font_state,
        emoji,
        font_dirs,
        noise_and_texture_enabled,
    } = input;

    let mut h = KeyHasher::new();
    h.str(compiler_version);
    h.u32(*format_version);
    h.bool(*gpu_feature);
    h.fixed(program_identity);
    h.str(file);
    h.opt(*node_id, KeyHasher::str);
    h.request(request);
    h.limits(limits);
    h.usize(*budget_cap);
    h.opt(*raised_limits, KeyHasher::diagnostic);
    h.opt(*manifest_sha256, KeyHasher::str);
    h.font_state(font_state);
    h.emoji(emoji);
    h.usize(font_dirs.len());
    for dir in *font_dirs {
        h.path(dir);
    }
    h.bool(*noise_and_texture_enabled);
    h.finish()
}

#[cfg(test)]
#[path = "list_key_tests.rs"]
mod tests;
